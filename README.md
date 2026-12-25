<h1 align="center">Video Fetch · 影取</h1>

<p align="center">
  <img src="docs/images/icon.png" alt="Video Fetch 图标" width="96" />
</p>

<p align="center">
  <strong>轻量、开源的桌面视频下载器</strong><br />
  支持哔哩哔哩（B 站）与 YouTube 的视频、播放列表和频道
</p>

<p align="center">
  <a href="README.en.md">English</a> · <strong>简体中文</strong>
</p>

<p align="center">
  <a href="https://github.com/asthetik/video-fetch/releases/latest"><img src="https://img.shields.io/github/v/release/asthetik/video-fetch?style=flat-square" alt="最新版本" /></a>
  <a href="https://github.com/asthetik/video-fetch/releases"><img src="https://img.shields.io/github/downloads/asthetik/video-fetch/total?style=flat-square&label=downloads" alt="下载量" /></a>
  <a href="https://github.com/asthetik/video-fetch/stargazers"><img src="https://img.shields.io/github/stars/asthetik/video-fetch?style=flat-square" alt="Stars" /></a>
  <a href="https://github.com/asthetik/video-fetch/actions/workflows/ci.yml"><img src="https://github.com/asthetik/video-fetch/actions/workflows/ci.yml/badge.svg?branch=main" alt="CI" /></a>
  <a href="./LICENSE"><img src="https://img.shields.io/github/license/asthetik/video-fetch?style=flat-square" alt="许可证" /></a>
  <img src="https://img.shields.io/badge/platform-Windows%20%7C%20macOS%20%28Apple%20Silicon%29%20%7C%20Linux-555?style=flat-square" alt="支持平台" />
</p>

<p align="center">
  <a href="https://github.com/asthetik/video-fetch/releases/latest"><b>⬇ 下载最新版本</b></a>
  &nbsp;·&nbsp; <a href="#快速上手">快速上手</a>
</p>

<p align="center">
  <img src="docs/images/home.png" alt="Video Fetch 主界面：粘贴视频链接后选择清晰度与分 P，一键加入下载队列" width="820" />
</p>

<p align="center"><sub>界面预览 · 示例数据</sub></p>

> **Video Fetch（影取）** 是一款轻量、开源的桌面视频下载器：把哔哩哔哩（B 站）或 YouTube 的链接粘贴进来，选好清晰度，就能把视频、播放列表或频道里选中的内容下载到本地。

## 亮点

- 🎯 **粘贴即用**：自动解析标题、封面与可用清晰度，选好就能下载。
- 📚 **批量下载**：多 P 视频、UP 主投稿、收藏夹、稍后再看、YouTube 播放列表与频道都能跨页勾选。
- 🎬 **视频 / 仅音频**：清晰度、音质与输出格式可选，支持 m4a、mp3、FLAC。
- 🗂️ **队列可控**：下载队列可暂停、继续、取消、重试；下载历史可搜索、筛选。
- 🔒 **本地优先**：登录 Cookie、下载历史与设置都只保存在本机。

## 功能一览

### B站（哔哩哔哩）

- **单视频**：粘贴视频链接，自动解析标题、封面与清晰度。
- **多 P 视频**：勾选想下载的集数，一次全部加入队列。
- **UP 主空间**：粘贴空间链接，列出全部投稿；支持搜索、排序与跨页勾选。
- **收藏夹与稍后再看**：登录 B 站后，可浏览自己的收藏夹（含默认与私密收藏夹）和稍后再看；支持排序、关键词搜索与跨页批量下载，单次最多 500 项。
- **大会员清晰度**：登录 B 站后可下载大会员专属清晰度，也可以手动导入 `cookies.txt`。

### YouTube

- **单视频**：支持 `youtube.com/watch?v=`、`youtu.be/`、`/shorts/`、`/embed/`、`/live/`、`/v/` 等常见链接（含 `m.` / `music.` 子域与 `youtube-nocookie.com`）。
- **播放列表**：粘贴播放列表链接，逐页加载视频并跨页勾选批量下载。
- **频道**：支持 `@handle`、`/channel/UC…`、`/c/…`、`/user/…` 链接；频道视图有「视频 / Shorts / 直播 / 播放列表」四个页签，播放列表可点开下钻。
- 仅支持匿名公开内容；需要登录、私有、会员与正在直播、尚未开始首播的内容暂不支持（已结束的直播回放可以下载）。

### 视频 / 仅音频

- **视频模式**：任意选择清晰度；B 站多 P 视频还可勾选集数。
- **仅音频**：B 站可选 64 / 132 / 192 kbps AAC、Hi-Res 无损与 m4a / mp3 / FLAC；YouTube 可选 AAC / Opus 档位与 m4a / mp3（无 FLAC）。

### 下载与管理

- **下载队列**：并发数可在「设置 → 下载」调整；支持暂停、继续、取消、重试，批量任务自动分组。
- **下载历史**：随时回看，支持搜索、按状态筛选与批量管理。
- **文件命名**：支持自定义文件名模板，并可实时预览。
- **自动更新**：可在「设置 → 关于」开启（默认关闭）。
- **开箱即用**：yt-dlp、ffmpeg 与 Deno 随安装包提供，无需额外配置。

## 界面预览

<p align="center">
  <img src="docs/images/demo.gif" alt="Video Fetch 功能导览：主界面、YouTube 频道与下载历史" width="720" />
</p>

<table>
  <tr>
    <td align="center" width="50%">
      <img src="docs/images/youtube.png" alt="Video Fetch YouTube 频道视图：视频 / Shorts / 直播 / 播放列表页签与跨页勾选" width="100%" />
      <br /><sub>YouTube 频道 · 四个页签与跨页勾选</sub>
    </td>
    <td align="center" width="50%">
      <img src="docs/images/history.png" alt="Video Fetch 下载历史：搜索、状态筛选与批量管理" width="100%" />
      <br /><sub>下载历史 · 搜索、筛选与批量管理</sub>
    </td>
  </tr>
</table>

## 安装

到 [Releases](https://github.com/asthetik/video-fetch/releases/latest) 页面下载对应系统的安装包：

| 系统 | 架构 | 安装包 |
| --- | --- | --- |
| macOS | Apple 芯片 | `Video-Fetch-v*-macOS.dmg` |
| Windows | x64 | `Video-Fetch-v*-Windows-x64.msi` / `.exe` |
| Windows | arm64 | `Video-Fetch-v*-Windows-arm64.msi` / `.exe` |
| Linux | x86_64 | `Video-Fetch-v*-Linux-x86_64.AppImage` / `.deb` |
| Linux | arm64 | `Video-Fetch-v*-Linux-arm64.AppImage` / `.deb` |

安装完成后打开即可使用。可在「设置 → 关于」开启自动更新（默认关闭）：新版本会在后台下载，下载完成后提示重启安装。Windows 的 MSI / exe、macOS 与 Linux 的 AppImage 支持应用内更新；Linux `.deb` 请通过系统包管理器或重新下载安装包更新。

<details>
<summary><b>首次打开遇到系统安全提示？</b></summary>

安装包**没有做官方签名**，首次打开时系统会给出提示，按下面操作即可。

**macOS**：如果提示「Video Fetch.app is damaged and can’t be opened」，把 App 拖到「应用程序」后，在终端执行：

```bash
xattr -cr "/Applications/Video Fetch.app"
```

然后重新打开。

**Windows**：如果出现 SmartScreen「未知发布者」提示，点击「仍要运行」即可。

**Linux**：`.AppImage` 一般可以直接运行；如果提示没有执行权限，执行：

```bash
chmod +x Video-Fetch-*-Linux-*.AppImage
```

</details>

<details>
<summary><b>校验安装包（可选）</b></summary>

自 v0.4.3 起，每个 Release 都附带 `SHA256SUMS`，列出全部安装包的 SHA-256 摘要。安装前可以对照（以下以 x64 包为例，其他架构请替换文件名）：

```bash
# macOS
shasum -a 256 Video-Fetch-v*-macOS.dmg

# Linux
sha256sum Video-Fetch-v*-Linux-x86_64.AppImage
```

Windows（PowerShell）：

```powershell
Get-FileHash .\Video-Fetch-v*-Windows-x64.msi -Algorithm SHA256
```

把输出的 SHA-256 与 `SHA256SUMS` 中同一文件名的行对照，一致即可安装。摘要与安装包出自同一份发布，只能证明下载途中未被改动，不能证明发布者本身可信；对不上时请勿安装。`xattr -cr` 会绕过系统对未签名应用的拦截，是否执行请自行判断。

</details>

## 快速上手

1. **粘贴链接**：打开应用，在输入框粘贴视频链接。粘贴 UP 主空间、YouTube 播放列表或频道链接时，会列出视频列表供你选择。
2. **选择清晰度**：选择清晰度；多 P 视频还能勾选集数。切到「仅音频」可选音质和输出格式。
3. **点击下载**：任务会进入下载队列，可在下方查看进度、暂停、继续或取消。

下载的文件默认保存到系统「下载」文件夹，可以在「设置 → 下载 → 保存目录」修改；取不到系统下载文件夹时，会退回应用数据文件夹下的 `downloads/`。

## 数据与隐私

- 应用会把你的操作（解析、下载、设置等）记录成本地日志；「日志」页可以查看日志、打开日志目录、清空日志。
- 登录信息以 cookies 形式保存在本地文件里（macOS 和 Linux 上会限制为仅本人可读）。
- 下载记录和设置也保存在同一个文件夹里。

| 系统 | 应用数据文件夹 |
| --- | --- |
| macOS | `~/Library/Application Support/app.videofetch.desktop/` |
| Windows | `%APPDATA%\app.videofetch.desktop\` |
| Linux | `~/.local/share/app.videofetch.desktop/` |

## 开发

<details>
<summary><b>技术栈、本地运行与常用命令</b></summary>

### 技术栈

- 桌面框架 Tauri 2：后端 Rust（edition 2024，最低 1.101），前端 React 19 + TypeScript + Vite
- 下载内核 yt-dlp + ffmpeg，以及供 yt-dlp 解析 YouTube 使用的 Deno JavaScript 运行时，作为 sidecar 子进程随安装包分发（sidecar：随应用打包的外部程序）
- 本地存储 SQLite（下载历史与队列）与日志文件

### 本地环境

- Node.js 24
- Rust 1.101 或更高版本
- Python 3.14（版本钉在 `.python-version`，用于拉取 sidecar）
- Linux 还需要 Tauri 的系统依赖（Ubuntu / Debian）：libwebkit2gtk-4.1-dev、libappindicator3-dev、librsvg2-dev、patchelf、xdg-utils

### 快速开始

```bash
npm install
python3 scripts/fetch_sidecars.py
npm run tauri dev
```

第二步不能省：它把当前平台需要的 yt-dlp、ffmpeg 与 deno 下载到 `src-tauri/binaries/`，开发态从这里加载。已经装了系统版本想直接复用，可以用 `YT_DLP_PATH` / `FFMPEG_PATH` / `DENO_PATH` 指向它们。

### 常用命令

| 命令 | 作用 |
| --- | --- |
| `npm run tauri dev` | 启动桌面应用（开发模式） |
| `npm run tauri -- build --no-sign` | 本地打包安装包（跳过更新包签名） |
| `npm run build` | 类型检查并构建前端 |
| `npm run test` | 前端单元测试 |
| `cargo test --manifest-path src-tauri/Cargo.toml` | 后端测试 |
| `cargo fmt --manifest-path src-tauri/Cargo.toml --all` | 格式化后端代码 |
| `cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings` | 后端静态检查 |

本地打包需加 `--no-sign`：发版启用更新产物签名后，直接 `tauri build` 会要求提供 `TAURI_SIGNING_PRIVATE_KEY`（及密码）来签出更新包；发版由 CI 注入仓库 secrets 完成签名。

### 集成 / 压力测试（需要先拉 sidecar）

```bash
# 确定性回归套件（串行执行；改动下载引擎时推送前跑一遍）
cargo test --manifest-path src-tauri/Cargo.toml --features test-utils --test regression -- --test-threads=1

# 长压测（本地，默认 5 分钟；SOAK_SEED 可复现操作序列）
SOAK_MINUTES=10 cargo test --manifest-path src-tauri/Cargo.toml --features test-utils --test soak -- --ignored --nocapture
```

### 推送前门禁

改动下载引擎后推送前，本地跑一遍以下门禁：fmt + clippy（默认与 `--features test-utils` 两种配置）+ 单测 + 回归套件（串行执行）。

```bash
cargo fmt --manifest-path src-tauri/Cargo.toml --all -- --check
cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings
cargo clippy --manifest-path src-tauri/Cargo.toml --features test-utils --all-targets -- -D warnings
cargo test --manifest-path src-tauri/Cargo.toml
cargo test --manifest-path src-tauri/Cargo.toml --features test-utils --test regression -- --test-threads=1
```

### 项目结构

```
src/                    前端：pages / components / lib
src-tauri/src/          后端：commands、download、ytdlp、wbi、settings、activity_log 等
src-tauri/binaries/     开发态 sidecar（不入库）
scripts/                sidecar 拉取与校验、发版辅助脚本
.github/workflows/      CI 与发版流程
```

</details>

如果 Video Fetch 对你有帮助，欢迎给个 ⭐ Star，或把它分享给更多朋友。

## 许可证

[Apache-2.0](./LICENSE) © Video Fetch 贡献者。第三方组件见 [`THIRD_PARTY.md`](./THIRD_PARTY.md)，版本变更见 [`CHANGELOG.md`](./CHANGELOG.md)。
