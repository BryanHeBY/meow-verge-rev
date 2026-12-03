<h1 align="center">
  <img src="../src-tauri/icons/sources/cat-yellow.svg" alt="" width="128" />
  <br />
  MeowZ Verge Reg
</h1>

[简体中文](../README.md) · [Español](./README_es.md) · [فارسی](./README_fa.md) · [日本語](./README_ja.md) · [한국어](./README_ko.md) · [Português](./README_pt.md) · [Русский](./README_ru.md)

MeowZ Verge Reg (`meowz-verge-rev`) is a Tauri desktop proxy client forked from [Clash Verge Rev](https://github.com/clash-verge-rev/clash-verge-rev) (CVR). It keeps the Verge layout and uses [MeowZ](https://github.com/BryanHeBY/MeowZ) as its only kernel.

Subscription requests keep the inherited `clash-verge/v<version>` User-Agent for providers that select a profile by client identity. The interface and system notifications use MeowZ Verge Reg branding.

Fresh installations use mixed proxy port `7890` by default. Upgrades do not change explicitly configured ports.

## Download and update

Download desktop installers from [MeowZ Verge Reg Releases](https://github.com/BryanHeBY/meowz-verge-rev/releases). The desktop app and MeowZ engine have independent versions. Each build downloads the latest stable asset for its platform from [MeowZ Releases](https://github.com/BryanHeBY/MeowZ/releases).

Use Core Settings to check for and install updates in unprivileged sidecar mode. Trusted system packages deliver updates for the privileged TUN core. The app uses its own application ID, data directory, and Meow service.

If you installed a `2.6.0` development build, your installer may treat the first stable desktop version, `v1.0.0`, as a downgrade. Quit the app and back up your configuration before replacing it.

## Build and test locally

Install Node.js, pnpm, Rust, Git, CMake, a C/C++ toolchain, and your platform's native dependencies. Linux needs the GTK 3 and WebKitGTK 4.1 development files. From the repository root:

```sh
pnpm install --frozen-lockfile
pnpm prebuild
pnpm build
```

Use `pnpm prebuild:core` to prepare only the kernel. See [sidecar build notes](./meow-sidecar.md) for release assets and target selection. Run the isolated loopback check with:

```sh
python3 scripts/smoke-meow-sidecar.py /path/to/verge-meow
```

## Credits and license

This desktop client builds on [Clash Verge Rev](https://github.com/clash-verge-rev/clash-verge-rev), which continues the original [Clash Verge](https://github.com/zzzgydi/clash-verge) project. The desktop client is [GPL-3.0-only](../LICENSE). The bundled kernel comes from [MeowZ](https://github.com/BryanHeBY/MeowZ) and is distributed under its own license.
