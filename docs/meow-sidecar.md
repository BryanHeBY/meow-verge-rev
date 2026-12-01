# Meow desktop sidecar

Meow Verge Rev builds one kernel from the Git submodule `vendor/meow-rs`.
The repository's gitlink is the sole pin; development, CI, and packages are
built from that same clean checkout. There is no executable override, download
fallback, or kernel selector. The app can still restart its bundled core.

```sh
git submodule update --init --recursive
pnpm prebuild
pnpm build
```

`pnpm prebuild` builds the release kernel and prepares the bundled resources.
Run `pnpm prebuild:core [target]` to build only the release kernel, or
`pnpm prebuild:core --dev` for a debug kernel. Tauri's build and development
hooks build the sidecar before use. The runtime executes the one bundled
`verge-meow` sidecar as a separate process. The kernel's MIT notice is
copied into the bundle resources.

CI uses the checked-out gitlink, the kernel's pinned Rust toolchain, locked
dependencies, and the `full` feature set. An optional `MEOW_TARGET_DIR`
only selects a Cargo build cache; it cannot supply source or an executable.
Rust build tools, Git, CMake, a suitable C/C++ toolchain, and target-specific
native dependencies must be available on the build host.

The fork uses a different application ID and user-data directory. Its bundles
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
Use the default protected Program Files path. Close the old Meow Verge app and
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
