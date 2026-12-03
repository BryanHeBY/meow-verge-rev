#!/usr/bin/env python3
import argparse, hashlib, os, re, shutil, stat, subprocess, sys, tarfile, tempfile
from pathlib import Path, PurePosixPath

def run(*args):
    return subprocess.check_output(args, text=True, env={**os.environ, "LC_ALL": "C"})

def sha(p):
    with p.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()

def member(deb, prefix, dst):
    names = run("ar", "t", str(deb)).splitlines()
    hit = [n for n in names if re.fullmatch(prefix + r"\.tar(?:\.(gz|xz|zst|bz2))?", n)]
    if len(hit) != 1 or names.count("debian-binary") != 1 or run("ar", "p", str(deb), "debian-binary") != "2.0\n":
        raise ValueError("invalid Debian archive members")
    with dst.open("wb") as f:
        subprocess.run(["ar", "p", str(deb), hit[0]], check=True, stdout=f)

BINARIES = (
    "meow-verge-rev",
    "verge-meow",
    "meow-verge-service",
    "meow-verge-service-install",
    "meow-verge-service-uninstall",
)

def validate_payload_entries(tar, out=None):
    seen = set()
    binaries = {PurePosixPath("usr/bin") / binary for binary in BINARIES}
    for entry in tar:
        name = PurePosixPath(entry.name)
        if entry.isdir() and not name.parts:
            continue
        parts = name.parts
        if not parts or parts[0] != "usr" or ".." in parts or name.is_absolute():
            raise ValueError(f"out-of-scope payload path: {entry.name}")
        if len(parts) == 1 and not entry.isdir():
            raise ValueError("invalid usr entry")
        low = entry.name.lower().replace(" ", "-")
        if any(s in low for s in (
            "mihomo", "clash-verge", "verge-clash", "systemd", "polkit-1", ".service",
            "/init.d/", "/autostart/", "/tmpfiles.d/", "/sysusers.d/", "/dbus-1/system-services/",
        )):
            raise ValueError(f"stock/privileged payload path: {entry.name}")
        if (entry.mode & 0o7022 or not (entry.isfile() or entry.isdir()) or name in seen
            or any("security.capability" in key for key in entry.pax_headers)):
            raise ValueError(f"duplicate, special, or privileged payload entry: {entry.name}")
        if (entry.isfile() and name.name in BINARIES) or (parts[:2] == ("usr", "bin") and len(parts) > 2):
            if (name not in binaries or not entry.isfile() or entry.mode != 0o755
                or entry.uid != 0 or entry.gid != 0):
                raise ValueError(f"unexpected binary path, type, owner, or mode: {entry.name}")
        seen.add(name)
        if out is not None:
            dest = out.joinpath(*parts)
            if entry.isdir():
                dest.mkdir(parents=True, exist_ok=True)
            else:
                dest.parent.mkdir(parents=True, exist_ok=True)
                with dest.open("xb") as f:
                    shutil.copyfileobj(tar.extractfile(entry), f)
                dest.chmod(entry.mode & 0o777)
    if not binaries <= seen:
        raise ValueError(f"missing package binaries: {sorted(map(str, binaries - seen))}")
    for license in ("meow-rs-LICENSE.txt", "meow-verge-service-LICENSE.txt"):
        if sum(name.name == license for name in seen) != 1:
            raise ValueError(f"missing or duplicate license {license}")
    return seen

def package_postinst():
    local = Path(__file__).resolve().with_name("meow-postinst.sh")
    if local.is_file():  # Same reviewed script supplied inside the Arch chroot.
        return local.read_bytes()
    return (Path(__file__).resolve().parents[2] / "src-tauri/packages/linux/meow-postinst.sh").read_bytes()

def arch_install(postinst):
    body, marker, _ = postinst.partition(b"\n# Package manager post-install entry point\n")
    if not marker:
        # Existing Debian artifacts written before the shared RPM entry.
        body, marker, _ = postinst.partition(b"\n# Debian maintainer-script entry point\n")
    if not marker:
        raise ValueError("missing package post-install dispatch boundary")
    return body + b"\n\npost_upgrade() {\n    meow_stage_installed_core\n}\n"

def verify_control_entries(tar):
    allowed = {"control", "md5sums", "postinst"}
    seen = set()
    for entry in tar:
        path = PurePosixPath(entry.name)
        if entry.isdir() and not path.parts:
            continue
        if (not entry.isfile() or len(path.parts) != 1 or path.name not in allowed
            or path.name in seen or entry.uid != 0 or entry.gid != 0
            or (entry.mode != 0o755 if path.name == "postinst" else entry.mode & 0o7133)):
            raise ValueError(f"unexpected control payload or package install hook: {entry.name}")
        if path.name == "postinst":
            expected = package_postinst()
            if entry.size != len(expected) or tar.extractfile(entry).read() != expected:
                raise ValueError("unexpected Debian postinst contents")
        seen.add(path.name)
    if not {"control", "postinst"} <= seen:
        raise ValueError("missing Debian control metadata or reviewed postinst")

def verify_deb(deb):
    for option, validate in (("--ctrl-tarfile", verify_control_entries),
                             ("--fsys-tarfile", validate_payload_entries)):
        with subprocess.Popen(["dpkg-deb", option, str(deb)], stdout=subprocess.PIPE) as process:
            with tarfile.open(fileobj=process.stdout, mode="r|") as tar:
                validate(tar)
            # tarfile stops at the tar end marker, dpkg still needs to drain its pipe.
            while process.stdout.read(65536):
                pass
            if process.wait():
                raise ValueError(f"dpkg-deb failed to read {option}")

def metadata_field(metadata, key):
    m = re.findall("^" + key + r":\s*(.+)$", metadata, re.MULTILINE)
    if len(m) != 1:
        raise ValueError(f"invalid Debian field: {key}")
    return m[0]

def sonames(binary):
    header = run("readelf", "-hW", str(binary))
    if not all(re.search(r"^\s*" + expect, header, re.MULTILINE) for expect in
               ("Class:\\s*ELF64", "Data:.*little endian", "Machine:\\s*AArch64\\s*$")):
        raise ValueError(f"not an AArch64 little-endian ELF64: {binary}")
    loader = re.findall(r"Requesting program interpreter: ([^\]]+)", run("readelf", "-lW", str(binary)))
    if loader and loader != ["/lib/ld-linux-aarch64.so.1"]:
        raise ValueError(f"unexpected dynamic loader: {loader}")
    dyn = run("readelf", "-dW", str(binary))
    if re.search(r"\((?:RPATH|RUNPATH)\)", dyn):
        raise ValueError(f"unexpected custom loader search path: {binary}")
    needed = set(re.findall(r"\(NEEDED\).*?\[([^\]]+)\]", dyn))
    if needed and not loader:
        raise ValueError(f"missing program interpreter: {binary}")
    versions = [tuple(map(int, v.split("."))) for v in re.findall(
        r"\bGLIBC_([0-9]+(?:\.[0-9]+)+)\b", run("readelf", "-VW", str(binary)))
    ]
    return needed, max(versions, default=(0,))

PATTERNS = {
    "glibc": r"(?:lib(?:c|m|dl|pthread|rt|resolv|util|anl)\.so\.[0-9]+|ld-linux-aarch64\.so\.1)",
    "dbus": r"libdbus-1\.so\.3",
    "libgcc": r"libgcc_s\.so\.1",
    "libstdc++": r"libstdc\+\+\.so\.6",
    "libatomic": r"libatomic\.so\.1",
    "webkit2gtk-4.1": r"lib(?:webkit2gtk|javascriptcoregtk)-4\.1\.so\.0",
    "gtk3": r"lib(?:gtk|gdk)-3\.so\.0",
    "libayatana-appindicator": r"libayatana-appindicator3\.so\.1",
    "openssl": r"lib(?:ssl|crypto)\.so\.4",
    "openssl-3": r"lib(?:ssl|crypto)\.so\.3",
    "glib2": r"lib(?:glib|gobject|gio|gmodule|gthread)-2\.0\.so\.0",
    "gdk-pixbuf2": r"libgdk_pixbuf-2\.0\.so\.0",
    "libsoup3": r"libsoup-3\.0\.so\.0",
    "cairo": r"libcairo(?:-gobject)?\.so\.2",
    "pango": r"libpango(?:cairo|ft2)?-1\.0\.so\.0",
    "at-spi2-core": r"lib(?:atk-1\.0|atk-bridge-2\.0)\.so\.0",
    "zlib": r"libz\.so\.1",
    "libx11": r"libX11(?:-xcb)?\.so\.(?:1|6)",
    "xdotool": r"libxdo\.so\.4",
    "libxcb": r"libxcb(?:-[a-z]+)?\.so\.1",
    "libdbusmenu-glib": r"libdbusmenu-glib\.so\.4",
}

def arch_archive_members(tar, files, install_hook):
    metadata = {PurePosixPath(n) for n in (".PKGINFO", ".BUILDINFO", ".MTREE", ".INSTALL")}
    provenance = PurePosixPath("usr/share/doc/meow-verge-rev-bin/BUILD-PROVENANCE")
    expected = files | {provenance} | {p for p in provenance.parents if p.parts}
    packaged = {}
    for entry in tar:
        path = PurePosixPath(entry.name)
        if (path in packaged or path not in expected | metadata
            or not (entry.isfile() or entry.isdir()) or entry.uid != 0 or entry.gid != 0
            or entry.mode & 0o7022
            or any("security.capability" in key for key in entry.pax_headers)
            or (path in metadata and (not entry.isfile() or entry.mode != 0o644))):
            raise ValueError(f"unexpected, duplicate, or privileged Arch archive entry: {entry.name}")
        packaged[path] = entry
    install = packaged.get(PurePosixPath(".INSTALL"))
    if (not (expected | metadata) <= packaged.keys()
        or install.size != len(install_hook) or tar.extractfile(install).read() != install_hook):
        raise ValueError("payload or reviewed Arch install script unexpectedly changed")
    return packaged


def build(deb, receipt, app, meow_release, meow_core_sha256, destination, revision=None):
    if revision is not None and not re.fullmatch(r'[0-9]+(?:\.[0-9]+){2}', revision):
        raise ValueError('expected a numeric CI revision (timestamp.run.attempt)')
    if not re.fullmatch(r"[a-f0-9]{64}", receipt):
        raise ValueError("expected verified SHA256")
    if not re.fullmatch(r"[a-f0-9]{40}", app):
        raise ValueError("expected a full app Git SHA")
    if not re.fullmatch(r"v[0-9]+\.[0-9]+\.[0-9]+", meow_release) or not re.fullmatch(r"[a-f0-9]{64}", meow_core_sha256):
        raise ValueError("expected a stable MeowZ tag and core SHA-256")
    destination.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="mvr-pkg-", dir=destination) as tmp:
        work = Path(tmp)
        archive = work / "original.deb"
        shutil.copyfile(deb, archive)
        if sha(archive) != receipt:
            raise ValueError("Debian artifact SHA256 mismatch")
        control, data = work / "control.tar", work / "data.tar"
        member(archive, "control", control)
        member(archive, "data", data)
        with tarfile.open(control, "r:*") as tf:
            verify_control_entries(tf)
        with tarfile.open(control, "r:*") as tf:
            fields = [ent for ent in tf if PurePosixPath(ent.name) == PurePosixPath("control") and ent.isfile()]
            if len(fields) != 1 or fields[0].size > 65536:
                raise ValueError("missing or invalid Debian control metadata")
            metadata = tf.extractfile(fields[0]).read().decode()
        if metadata_field(metadata, "Architecture") != "arm64" or metadata_field(metadata, "Package") != "meow-verge-rev":
            raise ValueError("unexpected Debian package name or architecture")
        version = metadata_field(metadata, "Version").replace("-", ".").replace("~", ".")
        if not re.fullmatch(r"[0-9][A-Za-z0-9.+_]*", version):
            raise ValueError("invalid package version")
        payload = work / "payload"
        with tarfile.open(data, "r:*") as tar:
            files = validate_payload_entries(tar, payload)
        binaries = [payload / "usr/bin" / n for n in BINARIES]
        if sha(payload / "usr/bin/verge-meow") != meow_core_sha256:
            raise ValueError("Debian sidecar does not match the MeowZ receipt")
        desktops = list((payload / "usr/share/applications").glob("*.desktop"))
        if len(desktops) != 1:
            raise ValueError("expected one desktop entry")
        entry = desktops[0].read_text()
        if "Name=MeowZ Verge Reg" not in entry.splitlines() or not re.search(
            r"(?m)^Exec=(?:/usr/bin/)?meow-verge-rev(?:[ \t]+[^\n]*)?$", entry
        ):
            raise ValueError("unexpected MeowZ Verge Reg desktop name or executable")
        if not any(path.is_file() for path in (payload / "usr/share/icons").rglob("*")):
            raise ValueError("missing desktop icons")

        deps = {"gtk3", "webkit2gtk-4.1", "libayatana-appindicator", "polkit"}
        needed, glibc = set(), (0,)
        for binary in binaries:
            son, floor = sonames(binary)
            needed.update(son)
            glibc = max(glibc, floor)
        for soname in needed:
            packages = [p for p, pattern in PATTERNS.items() if re.fullmatch(pattern, soname)]
            if len(packages) != 1:
                raise ValueError(f"unmapped or ambiguous SONAME: {soname}")
            deps.add(packages[0])
        if glibc != (0,):
            deps.discard("glibc")
            deps.add("glibc>=" + ".".join(map(str, glibc)))
        doc = payload / "usr/share/doc/meow-verge-rev-bin/BUILD-PROVENANCE"
        doc.parent.mkdir(parents=True)
        doc.write_text(f"deb_sha256={receipt}\napp_commit={app}\nmeow_release={meow_release}\nmeow_core_sha256={meow_core_sha256}\n"
                       + "needed=" + " ".join(sorted(needed)) + "\n", encoding="ascii")
        dependency_list = " ".join("'" + p + "'" for p in sorted(deps))
        install_hook = arch_install(package_postinst())
        (work / "meow-verge-rev.install").write_bytes(install_hook)
        (work / "PKGBUILD").write_text(f"""pkgname=meow-verge-rev-bin
pkgver={version}.r{revision + '.' if revision else ''}{app[:8]}
pkgrel=1
install=meow-verge-rev.install
pkgdesc='MeowZ Verge Reg desktop client with the MeowZ sidecar and opt-in service'
arch=('aarch64')
url='https://github.com/BryanHeBY/meowz-verge-rev'
license=('GPL-3.0-only' 'MIT')
depends=({dependency_list})
options=('!strip' '!debug' '!purge' '!zipman' '!libtool' 'staticlibs' 'docs' 'emptydirs')
package() {{
    cp -a -- "$startdir/payload/usr" "$pkgdir/"
}}
""", encoding="ascii")
        conf = work / "makepkg.conf"
        conf.write_text("source /etc/makepkg.conf\nCARCH=aarch64\nPKGEXT=.pkg.tar.zst\n")
        env = {**os.environ, "PKGDEST": str(work), "BUILDDIR": str(work)}
        subprocess.run(["makepkg", "--config", str(conf), "--nodeps", "--noconfirm"],
                       cwd=work, env=env, check=True)
        packages = list(work.glob("meow-verge-rev-bin-*-aarch64.pkg.tar.zst"))
        if len(packages) != 1:
            raise ValueError("makepkg did not emit exactly one aarch64 package")
        package = packages[0]
        with tarfile.open(package, "r:*") as tf:
            packaged = arch_archive_members(tf, files, install_hook)
            pkginfo = tf.extractfile(packaged[PurePosixPath(".PKGINFO")]).read().decode()
            if "arch = aarch64\n" not in pkginfo or "pkgname = meow-verge-rev-bin\n" not in pkginfo:
                raise ValueError("unexpected package identity")
            for rel in files:
                original = payload.joinpath(*rel.parts)
                item = packaged[rel]
                if item.isdir() != original.is_dir():
                    raise ValueError(f"packaged file type changed: {rel}")
                if original.is_file() and (
                    item.mode != stat.S_IMODE(original.stat().st_mode)
                    or hashlib.file_digest(tf.extractfile(item), "sha256").hexdigest() != sha(original)
                ):
                    raise ValueError(f"packaged file changed: {rel}")
        output = destination / package.name
        if output.exists():
            raise FileExistsError(output)
        shutil.move(package, output)
        print(f"{sha(output)}  {output}")

if __name__ == "__main__":
    if len(sys.argv) == 3 and sys.argv[1] == "--verify-deb":
        verify_deb(Path(sys.argv[2]).resolve(strict=True))
        sys.exit(0)
    parser = argparse.ArgumentParser(description="Repack a verified ARM64 MeowZ Verge Reg Debian artifact without installing it")
    parser.add_argument("deb", type=Path)
    parser.add_argument("sha256")
    parser.add_argument("app_commit")
    parser.add_argument("meow_release")
    parser.add_argument("meow_core_sha256")
    parser.add_argument("output", type=Path)
    parser.add_argument("--revision", help="numeric CI version suffix: timestamp.run.attempt")
    args = parser.parse_args()
    build(args.deb.resolve(strict=True), args.sha256, args.app_commit, args.meow_release, args.meow_core_sha256, args.output.resolve(), args.revision)
