<h1 align="center">
  <img src="../src-tauri/icons/icon.png" alt="" width="128" />
  <br />
  Meow Verge Rev
</h1>

[简体中文](../README.md) · [Español](./README_es.md) · [فارسی](./README_fa.md) · [日本語](./README_ja.md) · [한국어](./README_ko.md) · [Português](./README_pt.md) · [Русский](./README_ru.md)

Meow Verge Rev is a Tauri desktop proxy client forked from [Clash Verge Rev](https://github.com/clash-verge-rev/clash-verge-rev). It keeps the Verge layout and bundles one kernel, `verge-meow`, built from the [BryanHeBY/meow-rs](https://github.com/BryanHeBY/meow-rs/tree/c77bfd0d) 0.30.0 Full source at revision `c77bfd0d`. It does not download or fall back to Mihomo. Clash/Mihomo configuration and control API conventions remain relevant, but not every feature is supported.

## Verification and limits

- Linux loopback tests passed with the pinned kernel over HTTP and Unix sockets: configuration validation, controller authentication, proxy selection, provider refresh, rule queries, mixed proxy traffic, and configuration reload.
- The full desktop build was blocked by unavailable pinned GitHub dependencies. The kernel tests do not verify the desktop UI or installers.
- This fork has separate application IDs and data directories. It does not install or modify the upstream privileged service. TUN and service mode are not available in this integration, and upstream app and kernel updates are disabled.

Subscription requests keep the inherited `clash-verge/v<version>` User-Agent for providers that select a profile by client identity. The interface and system notifications use Meow Verge Rev branding.

Fresh installations use mixed proxy port `7890` by default. Upgrades do not change explicitly configured ports.

## Build and test locally

Install Node.js, pnpm, Rust, Git, CMake, a C/C++ toolchain, and your platform's native dependencies. Linux needs the GTK 3 and WebKitGTK 4.1 development files. From the repository root:

```sh
pnpm install --frozen-lockfile
git submodule update --init --recursive
pnpm prebuild
pnpm build
```

Use `pnpm prebuild:core` to prepare only the kernel. See [sidecar build notes](./meow-sidecar.md) for the pinned submodule source and target selection. Run the isolated loopback check with:

```sh
python3 scripts/smoke-meow-sidecar.py /path/to/verge-meow
```

## Credits and license

This desktop client builds on [Clash Verge Rev](https://github.com/clash-verge-rev/clash-verge-rev), which continues the original [Clash Verge](https://github.com/zzzgydi/clash-verge) project. The desktop client is [GPL-3.0-only](../LICENSE). The bundled kernel comes from [meow-rs](https://github.com/BryanHeBY/meow-rs) and is distributed under its own license.
