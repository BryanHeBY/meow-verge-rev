"""Hook contract tests; never install a package or use the host service filesystem."""
import io
import os
from pathlib import Path
import subprocess
import tarfile
import tempfile
import unittest

from repack import arch_install, package_postinst, verify_control_entries

POSTINST = package_postinst()


class InstallHooks(unittest.TestCase):
    def run_hook(self, distro, call, state="old", helper="success"):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            files = {
                "/etc/systemd/system/meow-verge-service.service": "unit; not enabled or started",
                "/var/lib/meow-verge-service/install/meow-verge-service": "existing daemon",
                "/usr/bin/verge-meow": "new packaged core",
            }
            if state == "absent":
                files.pop("/etc/systemd/system/meow-verge-service.service")
            for name, contents in files.items():
                path = root / name[1:]
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(contents)
                path.chmod(0o755)
            unit_path = root / "etc/systemd/system/meow-verge-service.service"
            if state == "untrusted":
                unit_path.chmod(0o777)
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
            for name in [*files, "/etc/init.d/meow-verge-service",
                         "/etc/systemd/system/meow-verge-service.service",
                         "/usr/bin/meow-verge-service-install"]:
                script = script.replace("=" + name + "\n", "=" + str(root / name[1:]) + "\n")
            # For an unprivileged fixture, only substitute owner/group literals. Path,
            # mode, argv, stamp absence and package hook entry behavior remain real.
            script = script.replace("0:0:", f"{os.getuid()}:{os.getgid()}:")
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
                approved, invoked, notice = self.run_hook(distro, upgrade, "untrusted")
                self.assertEqual((approved, invoked), ("old approved core", False))
                self.assertIn("not trusted", notice)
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


if __name__ == "__main__":
    unittest.main()
