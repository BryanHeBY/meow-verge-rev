<h1 align="center">
  <img src="./src-tauri/icons/sources/cat-yellow.svg" alt="" width="128" />
  <br />
  MeowZ Verge Reg
</h1>

[English](./docs/README_en.md) · [Español](./docs/README_es.md) · [فارسی](./docs/README_fa.md) · [日本語](./docs/README_ja.md) · [한국어](./docs/README_ko.md) · [Português](./docs/README_pt.md) · [Русский](./docs/README_ru.md)

MeowZ Verge Reg（`meowz-verge-rev`）是基于 [Clash Verge Rev](https://github.com/clash-verge-rev/clash-verge-rev) （CVR）的 Tauri 桌面代理客户端分支。它保留 Verge 的界面布局，以 [MeowZ](https://github.com/BryanHeBY/MeowZ) 作为唯一内核，沿用 Clash/Mihomo 配置与控制 API 的约定。

订阅请求仍保留原版默认的 `clash-verge/v<版本>` User-Agent，以兼容按客户端标识返回配置的订阅服务。界面与系统通知统一使用 MeowZ Verge Reg。

新安装默认使用混合代理端口 `7890`。升级不会改写已有配置中明确设置的端口。

## 下载与更新

桌面安装包发布在 [MeowZ Verge Reg Releases](https://github.com/BryanHeBY/meowz-verge-rev/releases)。桌面端和 MeowZ 内核各自编号。构建时从 [MeowZ Releases](https://github.com/BryanHeBY/MeowZ/releases) 下载最新稳定版的对应平台资产。

普通模式可在内核设置中检查和安装更新。特权 TUN 内核随可信系统安装包更新。应用使用独立的标识、数据目录和 Meow 服务。

如果装过 `2.6.0` 开发包，安装器可能把首个正式版 `v1.0.0` 视为降级。替换安装前请退出应用并备份配置。

## 本地构建与内核测试

准备 Node.js、pnpm、Rust、Git、CMake、C/C++ 工具链和系统原生依赖（Linux 需要 GTK 3 和 WebKitGTK 4.1 开发文件）。在仓库根目录运行：

```sh
pnpm install --frozen-lockfile
pnpm prebuild
pnpm build
```

只准备内核可用 `pnpm prebuild:core`。发布资产与目标平台见[内核构建说明](./docs/meow-sidecar.md)。可使用仓库中的脚本进行独立的回环测试：

```sh
python3 scripts/smoke-meow-sidecar.py /path/to/verge-meow
```

## 致谢与许可证

本客户端基于 [Clash Verge Rev](https://github.com/clash-verge-rev/clash-verge-rev)，该项目延续了 [Clash Verge](https://github.com/zzzgydi/clash-verge)。桌面客户端使用 [GPL-3.0-only](./LICENSE)；内核来自 [MeowZ](https://github.com/BryanHeBY/MeowZ)，按上游许可证分发。
