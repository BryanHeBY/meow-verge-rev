"""Hook contract tests; never install a package or use the host service filesystem."""
import io
import os
import re
from pathlib import Path, PurePosixPath
import subprocess
import tarfile
import tempfile
import unittest

from repack import arch_archive_members, arch_install, package_postinst, verify_control_entries

POSTINST = package_postinst()
SERVICE = "/var/lib/meow-verge-service/install/meow-verge-service"
UNIT = "/etc/systemd/system/meow-verge-service.service"
OPENRC = "/etc/init.d/meow-verge-service"
TEMPLATES = Path(__file__).resolve().parents[2] / "vendor/meow-verge-service-ipc/resources"
SYSTEMD_TEXT = (TEMPLATES / "systemd_service_unit.tmpl").read_text().format(
    exec_start=SERVICE, group="root", runtime_directory="meow-verge-service")
OPENRC_TEXT = (TEMPLATES / "openrc_service.tmpl").read_text().format(exec_start=SERVICE, group="root")


class InstallHooks(unittest.TestCase):
    def run_hook(self, distro, call, state="old", helper="success"):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            files = {
                UNIT: SYSTEMD_TEXT,
                "/var/lib/meow-verge-service/install/meow-verge-service": "existing daemon",
                "/usr/bin/verge-meow": "new packaged core",
            }
            if state in ("absent", "openrc", "openrc-override"):
                files.pop(UNIT)
            if state in ("openrc", "openrc-override"):
                files[OPENRC] = OPENRC_TEXT
            if state == "custom":
                files[UNIT] = SYSTEMD_TEXT.replace("ExecStart=" + SERVICE, "ExecStart=/bin/true")
            if state == "dropin":
                files["/etc/systemd/system/meow-verge-service.service.d/local.conf"] = "[Service]"
            if state == "early-shadow":
                files["/run/systemd/generator.early/meow-verge-service.service"] = "[Service]"
            if state == "transient-shadow":
                files["/run/systemd/transient/meow-verge-service.service"] = "[Service]"
            if state == "control-shadow":
                files["/etc/systemd/system.control/meow-verge-service.service"] = "[Service]"
            if state == "late-dropin":
                files["/run/systemd/generator.late/meow-verge-.service.d/local.conf"] = "[Service]"
            if state == "openrc-override":
                files["/etc/conf.d/meow-verge-service"] = "command=/bin/true"
            for name, contents in files.items():
                path = root / name[1:]
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(contents)
                path.chmod(0o755)
            unit_path = root / "etc/systemd/system/meow-verge-service.service"
            if state == "untrusted":
                unit_path.chmod(0o777)
            if state == "unsafe-parent":
                (root / "usr/bin").chmod(0o777)
            if state == "symlink-parent":
                (root / "usr/bin").rename(root / "usr/actual")
                (root / "usr/bin").symlink_to(root / "usr/actual")
            core_path = root / "usr/bin/verge-meow"
            approved = root / "approved"
            approved.write_text("old approved core")
            invoked = root / "invoked"
            installer = root / "usr/bin/meow-verge-service-install"
            installer.write_text(f"""#!/bin/sh
set -eu
test "$#" = 4
test "$1" = --install-core
test "$2" = "{core_path}"
test "$3" = --sha256
printf '%s  %s\\n' "$4" "$2" | /usr/bin/sha256sum -c -
echo invoked > "{invoked}"
{"exit 17" if helper == "failure" else f'cp "$2" "{approved}.new"; mv "{approved}.new" "{approved}"'}
""")
            installer.chmod(0o755)
            hook = POSTINST if distro == "deb" else arch_install(POSTINST)
            script = hook.decode()
            for variable, name in (("unit", UNIT), ("openrc", OPENRC), ("service", SERVICE),
                                   ("core", "/usr/bin/verge-meow"),
                                   ("installer", "/usr/bin/meow-verge-service-install")):
                script = script.replace(variable + "=" + name + "\n",
                                        variable + "=" + str(root / name[1:]) + "\n")
            # For an unprivileged fixture, only substitute owner/group literals. Path,
            # mode, argv, stamp absence and package hook entry behavior remain real.
            script = script.replace("0:0:", f"{os.getuid()}:{os.getgid()}:")
            script = script.replace("0:[0-7]", f"{os.getuid()}:[0-7]")
            script = script.replace('[ "$parent" != / ]', f'[ "$parent" != "{root}" ]')
            start = script.index("        for directory in ")
            end = script.index('                alternate=$directory/', start)
            roots = re.sub(r"(?<!\S)/(?:etc|run|usr|lib)[^\s;]+",
                           lambda match: str(root) + match[0], script[start:end])
            script = script[:start] + roots + script[end:]
            script = script.replace('override=/etc/conf.d/', f'override={root}/etc/conf.d/')
            target = root / "hook"
            target.write_text(script)
            if distro == "deb":
                command = ["sh", str(target), *call]
            else:
                command = ["sh", "-c", '. "$1"; if command -v "$2" >/dev/null; then "$2" 2 1; fi',
                           "arch-install-fixture", str(target), *call]
            result = subprocess.run(command, capture_output=True, text=True, check=True)
            return approved.read_text(), invoked.exists(), result.stderr

    def test_package_lifecycle(self):
        for distro, upgrade, fresh in [("deb", ["configure", "1"], ["configure", ""]),
                                      ("arch", ["post_upgrade"], ["post_install"])]:
            with self.subTest(distro=distro):
                self.assertEqual(self.run_hook(distro, upgrade), ("new packaged core", True, ""))
                self.assertEqual(self.run_hook(distro, fresh), ("old approved core", False, ""))
                self.assertEqual(self.run_hook(distro, upgrade, "absent"), ("old approved core", False, ""))
                self.assertEqual(self.run_hook(distro, upgrade, "openrc"), ("new packaged core", True, ""))
                for unsafe in ("untrusted", "unsafe-parent", "symlink-parent", "custom", "dropin", "openrc-override",
                               "early-shadow", "transient-shadow", "control-shadow", "late-dropin"):
                    approved, invoked, notice = self.run_hook(distro, upgrade, unsafe)
                    self.assertEqual((approved, invoked), ("old approved core", False), unsafe)
                    self.assertIn("not trusted", notice, unsafe)
                approved, invoked, notice = self.run_hook(distro, upgrade, helper="failure")
                self.assertEqual((approved, invoked), ("old approved core", True))
                self.assertIn("core staging failed", notice)
        self.assertEqual(self.run_hook("deb", ["abort-upgrade", "1"]), ("old approved core", False, ""))

    def test_deb_control_accepts_only_exact_reviewed_hook(self):
        def fixture(*entries):
            archive = io.BytesIO()
            with tarfile.open(fileobj=archive, mode="w") as tar:
                for name, mode, data in [("control", 0o644, b"Package: test\n"), *entries]:
                    entry = tarfile.TarInfo(name)
                    entry.mode = mode
                    entry.size = len(data)
                    tar.addfile(entry, io.BytesIO(data))
            archive.seek(0)
            with tarfile.open(fileobj=archive, mode="r|") as tar:
                verify_control_entries(tar)

        fixture(("postinst", 0o755, POSTINST))
        for entries in [(), (("postinst", 0o777, POSTINST),), (("postinst", 0o755, b"foreign"),),
                        (("postinst", 0o755, POSTINST), ("prerm", 0o755, b"foreign"))]:
            with self.subTest(entries=entries), self.assertRaises(ValueError):
                fixture(*entries)

    def test_arch_metadata_requires_unique_expected_entries(self):
        install = arch_install(POSTINST)
        metadata = {".PKGINFO": b"info", ".BUILDINFO": b"build", ".MTREE": b"tree", ".INSTALL": install}
        files = {"usr", "usr/share", "usr/share/doc", "usr/share/doc/meow-verge-rev-bin"}
        provenance = "usr/share/doc/meow-verge-rev-bin/BUILD-PROVENANCE"

        def fixture(*extra):
            archive = io.BytesIO()
            with tarfile.open(fileobj=archive, mode="w") as tar:
                for name in files:
                    entry = tarfile.TarInfo(name)
                    entry.type, entry.mode = tarfile.DIRTYPE, 0o755
                    tar.addfile(entry)
                for name, data, mode in [(k, v, 0o644) for k, v in metadata.items()] + [
                    (provenance, b"source", 0o644), *extra,
                ]:
                    entry = tarfile.TarInfo(name)
                    entry.size, entry.mode = len(data), mode
                    tar.addfile(entry, io.BytesIO(data))
            archive.seek(0)
            with tarfile.open(fileobj=archive, mode="r:") as tar:
                arch_archive_members(tar, set(map(PurePosixPath, files)), install)

        fixture()
        for unexpected in [(".INSTALL", install, 0o644), (".CHANGELOG", b"unknown", 0o644),
                           ("usr/lib/systemd/system/test.service", b"unit", 0o644),
                           ("./.PKGINFO", b"duplicate", 0o644), ("/.INSTALL", install, 0o644)]:
            with self.subTest(path=unexpected[0]), self.assertRaises(ValueError):
                fixture(unexpected)


if __name__ == "__main__":
    unittest.main()
