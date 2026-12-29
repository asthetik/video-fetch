# 第三方组件声明

Video Fetch（影取）在发版包中捆绑以下独立可执行文件与字体文件，供下载、音视频合并与界面渲染使用。本应用源码采用 Apache-2.0 许可证；下列组件各有独立许可证，使用者须一并遵守。

上述二进制由 `scripts/fetch_sidecars.py` 在构建前下载，不入库；版本固定——yt-dlp 固定于 `scripts/requirements-sidecars.txt`（Dependabot 自动升级），ffmpeg 固定于 `scripts/fetch_sidecars.py` 的 `FFMPEG_VERSION`、`FFMPEG_BTBN_TAG` 与 `FFMPEG_MACOS_BUILD`（手动升级），Deno 固定于同一脚本的 `DENO_VERSION`（手动升级）。每个下载产物在解压前都按 SHA-256 校验，摘要表存于 `scripts/sidecar_pins.json`（含 yt-dlp、BtbN、martin-riedl 与 Deno 的官方校验文件交叉核对，升级流程见 `fetch_sidecars.py` 模块文档）。实际随包版本以应用「关于」页显示为准。

---

## yt-dlp

| 项目 | 说明 |
|------|------|
| **用途** | 解析视频元数据、执行下载 |
| **上游仓库** | https://github.com/yt-dlp/yt-dlp |
| **许可证** | [The Unlicense](https://github.com/yt-dlp/yt-dlp/blob/master/LICENSE)（公有领域 dedication） |
| **本仓库获取方式** | GitHub Releases 固定版本构建（版本固定于 `scripts/requirements-sidecars.txt`，由 Dependabot 自动升级；`scripts/fetch_sidecars.py` 按宿主机选择资产）：<br>• macOS：`yt-dlp_macos`<br>• Linux x86_64：`yt-dlp_linux`<br>• Linux arm64：`yt-dlp_linux_aarch64`<br>• Windows x64：`yt-dlp.exe`<br>• Windows arm64：`yt-dlp_arm64.exe` |

---

## Deno

| 项目 | 说明 |
|------|------|
| **用途** | yt-dlp 解析 YouTube 时执行 JavaScript challenge 求解脚本（EJS）的运行时 |
| **上游仓库** | https://github.com/denoland/deno |
| **许可证** | [MIT](https://github.com/denoland/deno/blob/main/LICENSE.md) |
| **本仓库获取方式** | GitHub Releases 固定版本（版本固定于 `scripts/fetch_sidecars.py` 的 `DENO_VERSION`，手动升级；按需求下载完整 `deno` 可执行文件，而非 `denort`；仅随包分发以下五个目标平台）：<br>• macOS arm64：`deno-aarch64-apple-darwin.zip`<br>• Linux x86_64：`deno-x86_64-unknown-linux-gnu.zip`<br>• Linux arm64：`deno-aarch64-unknown-linux-gnu.zip`<br>• Windows x64：`deno-x86_64-pc-windows-msvc.zip`<br>• Windows arm64：`deno-aarch64-pc-windows-msvc.zip` |

---

## ffmpeg

| 项目 | 说明 |
|------|------|
| **用途** | 合并 DASH 等分离的音视频流 |
| **上游项目** | https://ffmpeg.org/ |
| **许可证** | FFmpeg 上游以 **LGPL v2.1+** 为主；部分静态构建启用 GPL 组件，此时以 **GPL** 为准。详见上游 [LICENSE](https://git.ffmpeg.org/ffmpeg.git/tree/LICENSE.md) 与各构建说明。 |
| **本仓库获取方式** | 按平台选用第三方静态构建（版本固定于 `scripts/fetch_sidecars.py` 的 `FFMPEG_VERSION`、`FFMPEG_BTBN_TAG` 与 `FFMPEG_MACOS_BUILD`，手动升级；当前取值见下方「已固定构建」块）：<br>• **macOS（Apple 芯片）**：https://ffmpeg.martin-riedl.de/ — arm64 构建固定到不可变构建号（URL 绝不走 `/redirect/latest/`），Developer ID 签名；`scripts/verify_macos_ffmpeg.py` 可离线复核该包<br>• **Linux / Windows**：https://github.com/BtbN/FFmpeg-Builds — 固定于不可变的 autobuild 快照标签，按宿主架构选择 `-gpl-` 静态构建；具体文件名与 SHA-256 摘要见 `scripts/sidecar_pins.json` |

### 已固定构建

下表是上述常量的当前取值。这一块由 `scripts/fetch_sidecars.py --update-pins` 生成并保持同步，请勿手工编辑——手工副本曾经漂移过一次（BtbN 快照标签晚了一个版本），因此改为生成。

<!-- ffmpeg-pins:start — 由 scripts/fetch_sidecars.py --update-pins 生成，勿手工编辑 -->

| 常量 | 当前取值 |
|------|---------|
| `FFMPEG_VERSION` | `9.1` |
| `FFMPEG_BTBN_TAG` | `autobuild-2026-12-25-12-42` |
| `FFMPEG_MACOS_BUILD` | `1795207104_9.1` |
| `FFMPEG_MACOS_SIGNER` | `Martin Riedl` |
| `FFMPEG_MACOS_TEAM_ID` | `KU3N25YGLU` |
| `DENO_VERSION` | `2.9.10` |

<!-- ffmpeg-pins:end -->

BtbN 构建文件名含 `gpl`，表示包含 GPL 许可组件；若需严格 LGPL 链路，请自行替换为符合要求的 ffmpeg 构建并在设置中使用系统路径。

---

## 字体

应用随安装包分发以下字体（不随包分发界面字体，界面正文使用系统字体栈）：

| 项目 | 说明 |
|------|------|
| **JetBrains Mono** | **用途**：数据等宽字体（清晰度、体积、速度等数字）。<br>**上游**：https://www.jetbrains.com/lp/mono/<br>**许可证**：[SIL Open Font License 1.1](https://github.com/JetBrains/JetBrainsMono/blob/master/OFL.txt)<br>**本仓库获取方式**：npm 包 `@fontsource/jetbrains-mono`（400/500/600 字重，随构建打包）。 |

界面正文使用系统字体栈（不随包分发界面字体）；仅数据等宽字体 JetBrains Mono 随构建打包。

---

## 内嵌源码：danmu2ass（B 站弹幕转 ASS）

| 项目 | 说明 |
|------|------|
| **用途** | 将 B 站弹幕 XML 转换为 ASS 字幕（B 站离线包） |
| **上游仓库** | https://github.com/gwy15/danmu2ass |
| **许可证** | [MIT](https://github.com/gwy15/danmu2ass/blob/master/LICENSE) |
| **本仓库使用方式** | 将 0.2.1 的弹幕布局算法、ASS 样式与事件模板移植到 `src-tauri/src/danmaku.rs`（仅调整 XML 解析与错误处理，行为与默认参数保持一致）；许可原文如下。 |

```
MIT License

Copyright (c) 2022 gwy15

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

---

## 说明

- Video Fetch**不**修改上述上游源码；仅随应用分发其官方或社区提供的二进制。
- 许可证全文以上游仓库为准；如有冲突，以上游为准。
- 问题反馈：yt-dlp / ffmpeg 行为请参阅各自文档；Video Fetch 集成问题请在本仓库提交 Issue。
