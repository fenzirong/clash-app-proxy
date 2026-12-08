# Clash App Proxy

<p align="center">
  <b>Tauri v2 · Rust · React · TypeScript · Tailwind CSS · Mihomo (Clash.Meta)</b><br />
  面向 Windows / Linux / Android 的 Clash 图形客户端，核心卖点是
  <b>规则模式下的「按应用分流」</b>。
</p>

<p align="center">
  <img alt="platform" src="https://img.shields.io/badge/platform-Windows%20%7C%20Linux%20%7C%20Android-2563eb?style=flat-square" />
  <img alt="tauri" src="https://img.shields.io/badge/Tauri-v2-24c8db?style=flat-square" />
  <img alt="core" src="https://img.shields.io/badge/core-Mihomo%20(Clash.Meta)-16a34a?style=flat-square" />
  <img alt="license" src="https://img.shields.io/badge/license-MIT-64748b?style=flat-square" />
</p>

---

## 中文

### 1. 这是什么

Clash App Proxy 是一个跨平台的 Mihomo（Clash.Meta）图形前端。它不像大多数客户端那样只让你在「全局 / 规则 / 直连」三档之间切换，而是把 **进程** 变成一等公民：

> 你可以精确指定「Chrome 走代理、Steam 直连、某个后台 Agent 直接拒绝」，
> 其它流量继续按订阅里那套上万行规则跑。

界面参考 **Clash Verge Rev** / **Clash Nyanpasu** 的克制风格：桌面侧边栏、移动端底部导航（由壳层提供），页面内部只用一套中性卡片、药丸标签与状态色。

### 2. 核心特性

| 能力 | 说明 |
| --- | --- |
| 🎯 规则模式按应用分流 | `PROCESS-NAME` / `PROCESS-PATH` 规则注入到规则链**最前**，热重载立即生效 |
| ⚡ 连接页一键分流 | 在实时连接列表里点「代理此应用 / 直连此应用」，直接写入持久规则 |
| 🧩 三种分流策略 | `override` 按应用覆盖 · `whitelist` 仅选中应用代理 · `blacklist` 选中应用直连 |
| 🛰️ 代理与测速 | 策略组切换、单节点/整组测速、延迟分档配色、名称/协议搜索与排序 |
| 📚 配置管理 | 订阅链接导入、粘贴 YAML、原始配置编辑、合并后运行时配置预览 |
| 📋 规则审计 | 应用分流规则置顶高亮，确认「我的规则真的生效了」 |
| 📈 实时观测 | 连接列表（2s 轮询、暂停、按应用操作）与日志流（级别/关键词过滤、自动滚动） |
| ⚙️ 完整设置 | 端口、局域网、IPv6、系统代理、TUN 栈、主题/语言、内核启停与路径提示 |
| 🖥️ 三平台 CI | GitHub Actions 并行产出 NSIS 安装包、deb/AppImage、aarch64 APK，打 tag 自动发版 |

### 3. 规则模式应用分流（旗舰功能）

Mihomo 本身支持 `PROCESS-NAME` / `PROCESS-PATH` 规则，但手写它们既繁琐又容易写错位置。本应用的做法是：

1. 读取 `AppProxyConfig`（开关、模式、默认代理组、应用规则表）。
2. 生成 `runtime-config.yaml` 时，把应用规则**插入 `rules:` 列表头部**，并确保 `find-process-mode: always`。
3. 通过 `PUT /configs?force=true` 热重载内核——无需断开现有连接。

注入结果大致如下（`runtime-config.yaml`）：

```yaml
find-process-mode: always
rules:
  # —— 应用分流（自动注入，优先级最高）——
  - PROCESS-NAME,chrome.exe,PROXY
  - PROCESS-NAME,steam.exe,DIRECT
  - PROCESS-PATH,C:\Tools\agent\agent.exe,REJECT
  # —— 订阅自带规则 ——
  - DOMAIN-SUFFIX,google.com,PROXY
  - GEOIP,CN,DIRECT
  - MATCH,PROXY
```

三种模式的区别：

| 模式 (`AppProxyMode`) | 界面文案 | 选中的应用 | 未列出的应用 |
| --- | --- | --- | --- |
| `override` | 按应用覆盖 | 按各自 `action`：`proxy` / `direct` / `reject` / `rule`（跟随订阅规则） | 走订阅规则 |
| `whitelist` | 仅选中应用代理 | 按各自 `action`，并在注入块末尾追加 `MATCH,DIRECT` | 全部 `DIRECT` |
| `blacklist` | 选中应用直连 | 一律 `DIRECT`（忽略其存储的 action） | 走订阅规则 |

> 想自己核对？打开 **配置 → 查看合并后运行时配置（含应用分流规则）**，页面直接展示内核真正加载的 YAML。

### 4. 页面一览

| 页面 | 文件 | 作用 |
| --- | --- | --- |
| 代理 | `src/pages/Proxies.tsx` | 策略组标签、节点卡片网格、单点/整组测速、选中高亮 |
| 配置 | `src/pages/Profiles.tsx` | 订阅/本地配置列表、激活、编辑 YAML、删除、运行时配置查看 |
| 规则 | `src/pages/Rules.tsx` | 规则检索与类型筛选，`PROCESS-*` 规则置顶并标「应用分流」 |
| 连接 | `src/pages/Connections.tsx` | 实时连接、按进程一键代理/直连、单条关闭、全部断开 |
| 日志 | `src/pages/Logs.tsx` | 内核事件与规则命中日志，级别筛选、搜索、清空、自动滚动 |
| 设置 | `src/pages/Settings.tsx` | 端口、网络、TUN、外观、内核状态与启停 |

壳层、仪表盘与「应用分流」编辑页由 `src/components/`、`src/pages/Dashboard.tsx`、`src/pages/AppProxy.tsx` 提供（见 `ARCHITECTURE.md` 的目录归属表）。六个页面均为默认导出的自包含组件，只依赖 `tauriApi`、`types/clash` 与 `index.css` 的公共类。

### 5. 架构

```
clash-app-proxy/
├─ src/                         # 前端（React + TS + Tailwind）
│  ├─ pages/                    # 六个页面
│  ├─ services/tauriApi.ts      # 唯一 IPC 出口：命令封装 + 浏览器 mock
│  ├─ types/clash.ts            # 与 Rust models.rs 一对一的数据契约
│  ├─ stores/                   # zustand 全局状态（壳层）
│  └─ index.css                 # 设计令牌与 .card/.btn/.input/.badge 原语
├─ src-tauri/
│  ├─ src/core/                 # 内核进程、配置生成、应用分流注入、系统代理
│  ├─ src/apps/                 # 进程发现（Windows / Linux / Android）
│  ├─ src/commands/             # #[tauri::command] 实现
│  └─ tauri.conf.json           # 打包配置（bundle.resources 用于捆绑 mihomo）
├─ .github/workflows/build.yml  # 三平台并行构建 + tag 发版
└─ ARCHITECTURE.md              # 接口契约与并行开发归属
```

几个刻意的设计：

- **所有 IPC 走 `tauriApi`**，页面从不直接 `invoke()`；浏览器里 `pnpm dev` 也能跑（自动切到内存 mock，URL 加 `?mock` 可强制）。
- **变更广播**：任何写操作后派发 `window.dispatchEvent(new Event('clash-state-changed'))`，壳层据此刷新状态与流量。
- **日志不依赖 SSE**：`/logs` 是 SSE 流，`invoke` 桥接不适合订阅，因此日志页用「连接差异 + 内核状态轮询」重建规则命中与生命周期日志，并额外监听 `clash-log` 自定义事件，Rust 侧想转发原始日志随时可以推。

### 6. 本地开发

**环境要求**

| 依赖 | 版本 | 备注 |
| --- | --- | --- |
| Node.js | ≥ 20 | 与 CI 保持一致 |
| pnpm | 9 / 10 | 仓库使用 `pnpm-lock.yaml`（lockfileVersion 9.0） |
| Rust | ≥ 1.77.2 | Android 需 `rustup target add aarch64-linux-android` |
| Mihomo | 最新稳定版 | 见第 8 节；未放置也能启动 GUI，只是连不上内核 |
| 系统依赖 | 见下 | Windows 需 WebView2；Linux 需 `libwebkit2gtk-4.1-dev` 等 |

```bash
pnpm install

# 桌面调试（Vite dev server: http://localhost:1420）
pnpm tauri dev

# 只跑前端（浏览器预览，数据来自 tauriApi 的内置 mock）
pnpm dev
# 打开 http://localhost:1420/?mock

# 类型检查 / 前端构建
pnpm typecheck
pnpm build
```

**Linux 依赖（Ubuntu / Debian）**

```bash
sudo apt-get install -y libwebkit2gtk-4.1-dev libgtk-3-dev librsvg2-dev \
  patchelf libssl-dev libayatana-appindicator3-dev build-essential
```

### 7. 构建与打包

```bash
# Windows：NSIS 安装包（产物在 src-tauri/target/release/bundle/nsis/）
pnpm tauri build --bundles nsis

# Linux：deb / AppImage
pnpm tauri build --bundles deb
APPIMAGE_EXTRACT_AND_RUN=1 pnpm tauri build --bundles appimage

# Android：初始化一次，然后打 aarch64 APK
pnpm tauri android init
pnpm tauri android build --apk --target aarch64
# 产物：src-tauri/gen/android/app/build/outputs/apk/**/app-*.apk
```

### 8. Mihomo 内核

从 [MetaCubeX/mihomo releases](https://github.com/MetaCubeX/mihomo/releases) 下载对应平台文件，然后放到任意一个被识别的路径（应用按以下顺序查找，设置页会显示最终命中的路径）：

1. 应用数据目录 `cores/mihomo.exe`（Windows）或 `cores/mihomo`
2. 打包资源目录 `resources/mihomo(.exe)`（安装包内的位置）
3. 环境变量 `MIHOMO_PATH` 指向的绝对路径
4. 与 GUI 可执行文件同目录

CI 会尝试自动下载并捆绑内核；若 GitHub API 触发限流，构建会**继续执行**，只是安装包里不带内核（安装后按上面的方式自行放置即可）。

### 9. GitHub Actions 多平台构建

工作流文件：`.github/workflows/build.yml`

- **触发**：推送到 `main`、推送 `v*` 标签、手动 `workflow_dispatch`
- **并发**：同一 ref 只保留最新一次运行（`cancel-in-progress`）

| Job | Runner | 关键步骤 | 产物 |
| --- | --- | --- | --- |
| `build-windows` | `windows-latest` | Node 20 + pnpm 9 + Rust stable；下载 `mihomo-windows-amd64` zip → `src-tauri/resources/mihomo.exe`；`pnpm tauri build --bundles nsis`；额外打便携 zip（exe + mihomo.exe） | `windows-build`：NSIS `*.exe`、`*-windows-portable.zip` |
| `build-linux` | `ubuntu-latest` | 安装 Tauri v2 依赖（`libwebkit2gtk-4.1-dev`、`librsvg2-dev`、`patchelf`…）；下载 `mihomo-linux-amd64` → `resources/mihomo`；`pnpm tauri build --bundles deb`；可选 AppImage（`APPIMAGE_EXTRACT_AND_RUN=1`） | `linux-build`：`*.deb`、`*.AppImage` |
| `build-android` | `ubuntu-latest` | Node 20 + pnpm + Java 17（temurin）+ Rust `aarch64-linux-android`；从 runner 预装 SDK 推导 `ANDROID_HOME` / `NDK_HOME`；`pnpm tauri android init --ci`；生成调试签名并写入 `keystore.properties`；`pnpm tauri android build --apk --target aarch64` | `android-apk`：`*.apk` |
| `release` | `ubuntu-latest` | 仅在 `v*` 标签、三个构建 job 结束后运行；收集全部 artifact 发布 Release | GitHub Release 附件 |

所有 `actions/*` 使用 v4 系列，Rust 缓存使用 `Swatinem/rust-cache@v2`。

### 10. 常见问题

**Q：策略组是空的 / 全部显示「超时」？**
先确认内核在运行（设置 → 内核），再确认已激活包含节点的配置（配置 → 激活），最后回代理页刷新。

**Q：点了「代理此应用」但规则页没有出现 `PROCESS-*`？**
检查三点：分流总开关是否开启（连接页会顺手打开）、代理模式是否为「规则」、订阅配置是否覆盖 `find-process-mode`（本应用会在运行时强制 `always`）。

**Q：Linux 上 TUN 起不来？**
需要 root 或 `CAP_NET_ADMIN`，并确认系统已有 TUN 设备（`/dev/net/tun`）。

**Q：浏览器预览里为什么有数据？**
`tauriApi` 在非 Tauri 环境（或 URL 带 `?mock`）返回内存 mock，方便纯前端调试，不会触碰真实内核。

### 11. English Summary

**Clash App Proxy** is a cross-platform Clash/Mihomo GUI built with Tauri v2, Rust, React and Tailwind CSS. Its flagship feature is **rule-mode per-app routing**: instead of only switching between *rule / global / direct*, you decide per process whether traffic goes through a proxy group, `DIRECT`, `REJECT`, or follows the subscription rules.

- **Rule injection engine** — injects `PROCESS-NAME` / `PROCESS-PATH` rules at the top of `rules:` in the generated `runtime-config.yaml`, forces `find-process-mode: always`, and hot-reloads the core (`PUT /configs?force=true`).
- **Three strategies** — `override` (per-app action), `whitelist` (only listed apps are proxied, everything else `DIRECT`), `blacklist` (listed apps bypass the proxy).
- **One-click from the connection list** — every live connection row exposes *Proxy this app* / *Direct this app*, which upserts a persistent process rule.
- **Six pages** — Proxies (groups, search, sorting, latency probes), Profiles (subscription/YAML import, raw editing, merged runtime-config viewer), Rules (search + type filters, per-app rules pinned with a badge), Connections (2 s polling, pause, per-app actions), Logs (level/search filters, auto-scroll), Settings (ports, LAN/IPv6, system proxy, TUN, theme/language, core start/stop/restart).
- **Architecture** — every IPC call goes through `src/services/tauriApi.ts`, which also provides an in-memory mock so the whole UI runs in a normal browser (`?mock`); pages dispatch `clash-state-changed` after mutations so the shell can refresh.
- **CI/CD** — `.github/workflows/build.yml` builds Windows (NSIS + portable zip), Linux (deb + optional AppImage) and Android (aarch64 APK) in parallel, bundles the latest Mihomo core when the GitHub API allows it, and publishes a GitHub Release on `v*` tags.

**Quick start**

```bash
pnpm install
pnpm tauri dev      # desktop
pnpm dev            # browser preview with mock data
```

Requirements: Node ≥ 20, pnpm 9/10, Rust ≥ 1.77.2, and a Mihomo binary (auto-bundled in CI, or placed in `cores/`, `resources/`, `MIHOMO_PATH`, or next to the executable).

### 12. 免责声明

本项目是本地网络调试与代理管理工具，自身不提供任何订阅、节点或服务器。请遵守你所在地区的法律法规以及所使用服务商的条款；内核（Mihomo）以其上游许可证分发。

**License**: MIT
