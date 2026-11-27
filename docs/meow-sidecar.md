# Meow desktop sidecar

Meow Verge Rev has one kernel, `verge-meow`. The build never downloads or
falls back to a Mihomo executable. Run `pnpm prebuild [target]` before building
the app; `pnpm prebuild:core [target]` prepares only the kernel. CI requires an
explicit Rust target triple and builds the pinned BryanHeBY/meow-rs source with
the matching kernel toolchain, locked dependencies and the `full` feature set.

For local development, `MEOW_SOURCE_DIR` may point to a clean checkout of the
exact pinned revision. `MEOW_TARGET_DIR` can select an existing Cargo artifact
directory. To use a prebuilt native Meow executable locally, pass its absolute
path via `MEOW_BINARY`; the script runs `--version` before copying it. The
override does not attest the commit and is rejected in CI. Rust build tools,
Git, CMake, a suitable C/C++ toolchain and target-specific native dependencies
must be available on the build host.

The fork uses a different application ID and user-data directory. Its bundles
do not install, stop or migrate the original Clash Verge privileged service.
TUN and service mode are outside this initial integration. Upstream
application auto-updates are disabled so an update cannot restore upstream
Mihomo binaries or overwrite the fork.
