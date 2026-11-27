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
TUN and service mode are outside this initial integration. Upstream application
auto-updates are disabled so an update cannot overwrite the fork.

Windows Full builds embed the official Wintun DLL even though the desktop TUN
UI is disabled. Before distributing a Windows installer, verify the official
prebuilt Wintun notice and the package layout; source and private build
validation are not distribution approval.
