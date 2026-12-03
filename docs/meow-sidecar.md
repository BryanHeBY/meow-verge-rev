# MeowZ Verge Reg core and service

MeowZ Verge Reg uses the latest stable release from [MeowZ](https://github.com/BryanHeBY/MeowZ/releases).
The build reads `version.txt` from the latest release, uses the tagged archive for
its Rust target triple, and checks the accompanying `.sha256` file before
packaging the engine as the `verge-meow` sidecar. The release record includes
the tag and hashes of the archive and extracted engine. The bundle includes
the upstream MIT license.

```sh
pnpm prebuild
pnpm build
```

`pnpm prebuild` prepares the kernel and the other desktop resources.
`pnpm prebuild:core [target]` prepares only the MeowZ sidecar. Both Tauri
development and deployment use the published release build. CI reuses its
verified sidecar for each package, including the bytes used to build its
service helpers.

Core Settings offers an upgrade button while the unprivileged sidecar is
running. It uses the same release version and checksum files as the build.
An update checks the current configuration against the downloaded engine
before restarting it. The update is stored in user app data. A new
package with a different bundled core takes precedence over an earlier
sidecar update. System-wide package upgrades deliver the privileged service
core, including during TUN use.

The desktop client uses an application ID and data directory distinct from
Clash Verge Rev. Linux packages retain their existing package name so package
manager upgrades can stage the service core. The desktop launcher and window
use the current display name. Its bundles
do not install, stop, or migrate the original Clash Verge privileged service.
Upstream application auto-updates are disabled so an update cannot overwrite
the fork.

Windows Full builds embed the official Wintun DLL. The Windows TUN tab is visible
in all install modes, but activation requires a trusted, machine-wide package
and the separate Meow Verge service. The existing current-user NSIS package is
unchanged as an installation mode; it continues to run the unprivileged Meow
core. It never migrates itself or elevates a user-writable helper.

Build the opt-in system-wide x64 installer on Windows with
`pnpm tauri build --target x86_64-pc-windows-msvc --bundles nsis --config src-tauri/tauri.windows-native-tun.conf.json`.
Use the default protected Program Files path. Close the running MeowZ Verge Reg app and
back up its user configuration before changing installation modes; remove the
old current-user app separately if desired. Preserve its user data, and do not
uninstall Clash Verge or its service. Starting the new package does not install
its privileged service; the TUN screen prompts for an explicit install.

Before distributing the Windows installer, check the official Wintun notice,
packaged Meow helper identities, and the x64 install path in an isolated Windows
VM: fresh install, current-user app present, declined or accepted UAC,
install/enable/disable/reinstall/remove, clean upgrade, and retained settings.
Check that both the virtual adapter and owned routes disappear on disable or
failure, and that the original Clash Verge service is untouched.
