<h1 align="center">
  <img src="./src-tauri/icons/icon.png" alt="" width="128" />
  <br />
  Meow Verge Rev
</h1>

[English](./docs/README_en.md) · [Español](./docs/README_es.md) · [فارسی](./docs/README_fa.md) · [日本語](./docs/README_ja.md) · [한국어](./docs/README_ko.md) · [Português](./docs/README_pt.md) · [Русский](./docs/README_ru.md)

Meow Verge Rev 是基于 [Clash Verge Rev](https://github.com/clash-verge-rev/clash-verge-rev) 和 Tauri 的桌面代理客户端分支，保留 Verge 的界面布局，以 Meow 作为唯一内核。内置的 `verge-meow` 使用 [BryanHeBY/meow-rs](https://github.com/BryanHeBY/meow-rs/tree/c77bfd0d) 的 0.30.0 Full 构建，固定在 `c77bfd0d`，不会下载或回退到 Mihomo。客户端沿用 Clash/Mihomo 配置与控制 API 的约定，但不承诺全部功能兼容。

## 当前进度

- 已在 Linux 回环环境使用固定版本内核验证：配置校验、控制端鉴权、节点切换、提供者刷新、规则查询、混合代理流量和配置重载。HTTP 和 Unix socket 均通过测试。
- 完整桌面应用仍未验证：本次构建受锁定的 GitHub 依赖拉取失败阻塞，不能将内核验证视为 GUI 或安装包验证。
- 本分支使用独立的应用标识和数据目录，不安装或修改原版 Clash Verge 的特权服务。TUN 与服务模式暂不开放，原版应用和内核更新功能均已禁用。

订阅请求仍保留原版默认的 `clash-verge/v<版本>` User-Agent，以兼容按客户端标识返回配置的订阅服务。界面与系统通知统一使用 Meow Verge Rev。

新安装默认使用混合代理端口 `7890`。升级不会改写已有配置中明确设置的端口。

## 本地构建与内核测试

准备 Node.js、pnpm、Rust、Git、CMake、C/C++ 工具链和系统原生依赖（Linux 需要 GTK 3 和 WebKitGTK 4.1 开发文件）。在仓库根目录运行：

```sh
pnpm install --frozen-lockfile
git submodule update --init --recursive
pnpm prebuild
pnpm build
```

只准备内核可用 `pnpm prebuild:core`。固定子模块源码与目标平台见[内核构建说明](./docs/meow-sidecar.md)。可使用仓库中的脚本进行独立的回环测试：

```sh
python3 scripts/smoke-meow-sidecar.py /path/to/verge-meow
```

## 致谢与许可证

本客户端基于 [Clash Verge Rev](https://github.com/clash-verge-rev/clash-verge-rev)，该项目延续了 [Clash Verge](https://github.com/zzzgydi/clash-verge)。桌面客户端使用 [GPL-3.0-only](./LICENSE)；内核来自 [meow-rs](https://github.com/BryanHeBY/meow-rs)，按上游许可证分发。
