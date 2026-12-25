<h1 align="center">Video Fetch · 影取</h1>

<p align="center">
  <img src="docs/images/icon.png" alt="Video Fetch icon" width="96" />
</p>

<p align="center">
  <strong>A lightweight, open-source desktop video downloader</strong><br />
  for videos, playlists, and channels on Bilibili and YouTube
</p>

<p align="center">
  <strong>English</strong> · <a href="README.md">简体中文</a>
</p>

<p align="center"><sub>The app UI is currently in Chinese; Chinese labels appear in parentheses so you can match them on screen.</sub></p>

<p align="center">
  <a href="https://github.com/asthetik/video-fetch/releases/latest"><img src="https://img.shields.io/github/v/release/asthetik/video-fetch?style=flat-square" alt="Latest release" /></a>
  <a href="https://github.com/asthetik/video-fetch/releases"><img src="https://img.shields.io/github/downloads/asthetik/video-fetch/total?style=flat-square&label=downloads" alt="Downloads" /></a>
  <a href="https://github.com/asthetik/video-fetch/stargazers"><img src="https://img.shields.io/github/stars/asthetik/video-fetch?style=flat-square" alt="Stars" /></a>
  <a href="https://github.com/asthetik/video-fetch/actions/workflows/ci.yml"><img src="https://github.com/asthetik/video-fetch/actions/workflows/ci.yml/badge.svg?branch=main" alt="CI" /></a>
  <a href="./LICENSE"><img src="https://img.shields.io/github/license/asthetik/video-fetch?style=flat-square" alt="License" /></a>
  <img src="https://img.shields.io/badge/platform-Windows%20%7C%20macOS%20%28Apple%20Silicon%29%20%7C%20Linux-555?style=flat-square" alt="Platforms" />
</p>

<p align="center">
  <a href="https://github.com/asthetik/video-fetch/releases/latest"><b>⬇ Download the latest release</b></a>
  &nbsp;·&nbsp; <a href="#quick-start">Quick start</a>
</p>

<p align="center">
  <img src="docs/images/home.png" alt="Video Fetch main window: paste a video link, pick a quality and episodes, and add them to the download queue" width="820" />
</p>

<p align="center"><sub>App preview · sample data</sub></p>

> **Video Fetch (影取)** is a lightweight, open-source desktop video downloader: paste a Bilibili or YouTube link, pick a quality, and save the video, playlist, or selected items from a channel to your computer.

## Highlights

- 🎯 **Paste and go** — automatic title, thumbnail, and quality discovery; pick one and download.
- 📚 **Batch downloads** — multi-part videos, creator pages, favorites, Watch Later, YouTube playlists, and channels all support cross-page selection.
- 🎬 **Video or audio only** — choose quality, audio tier, and output format: m4a, mp3, and FLAC.
- 🗂️ **Under control** — a download queue with pause, resume, cancel, and retry; a searchable, filterable download history.
- 🔒 **Local-first** — sign-in cookies, download history, and settings all stay on your machine.

## Features

### Bilibili

- **Single videos**: paste a video link and get the title, cover, and available qualities automatically.
- **Multi-part videos**: pick the episodes you want and add them all to the queue at once.
- **Creator pages**: paste a creator page link to list all uploads, with search, sorting, and cross-page selection.
- **Favorites and Watch Later**: after signing in to Bilibili, browse your favorite folders (including the default and private folders) and Watch Later; sorting, keyword search, and cross-page batch downloads, up to 500 items per batch.
- **Bilibili Premium qualities (大会员)**: sign in to download Bilibili Premium (大会员) qualities, or import a `cookies.txt` file manually.

### YouTube

- **Single videos**: supports common link forms such as `youtube.com/watch?v=`, `youtu.be/`, `/shorts/`, `/embed/`, `/live/`, and `/v/` (including the `m.` / `music.` subdomains and `youtube-nocookie.com`).
- **Playlists**: paste a playlist link to load videos page by page and select across pages for batch download.
- **Channels**: supports `@handle`, `/channel/UC…`, `/c/…`, and `/user/…` links. The channel view has four tabs — Videos / Shorts / Live / Playlists (视频 / Shorts / 直播 / 播放列表) — and playlists can be opened to drill into their videos.
- Anonymous public content only: sign-in-only, private, members-only, currently live, and upcoming content are not supported yet (finished live replays are downloadable).

### Video / audio only

- **Video mode**: choose any available quality; multi-part Bilibili videos also let you pick episodes.
- **Audio only**: Bilibili offers 64 / 132 / 192 kbps AAC, Hi-Res lossless, and m4a / mp3 / FLAC output; YouTube offers AAC / Opus tiers in m4a / mp3 (no FLAC).

### Downloads and management

- **Download queue**: adjust concurrency in Settings → Download (设置 → 下载); pause, resume, cancel, and retry; batch tasks are grouped automatically.
- **Download history**: review past downloads at any time, with search, status filters, and bulk management.
- **File naming**: custom filename templates with a live preview.
- **Auto-update**: enable it under Settings → About (设置 → 关于) — off by default.
- **Works out of the box**: yt-dlp, ffmpeg, and Deno are bundled; nothing extra to install.

## Screenshots

<p align="center">
  <img src="docs/images/demo.gif" alt="Video Fetch tour: main window, YouTube channel, and download history" width="720" />
</p>

<table>
  <tr>
    <td align="center" width="50%">
      <img src="docs/images/youtube.png" alt="Video Fetch YouTube channel view: Videos / Shorts / Live / Playlists tabs and cross-page selection" width="100%" />
      <br /><sub>YouTube channel · four tabs and cross-page selection</sub>
    </td>
    <td align="center" width="50%">
      <img src="docs/images/history.png" alt="Video Fetch download history: search, status filters, and bulk management" width="100%" />
      <br /><sub>Download history · search, filters, and bulk management</sub>
    </td>
  </tr>
</table>

## Install

Download the installer for your system from the [Releases](https://github.com/asthetik/video-fetch/releases/latest) page:

| System | Architecture | Installer |
| --- | --- | --- |
| macOS | Apple silicon | `Video-Fetch-v*-macOS.dmg` |
| Windows | x64 | `Video-Fetch-v*-Windows-x64.msi` / `.exe` |
| Windows | arm64 | `Video-Fetch-v*-Windows-arm64.msi` / `.exe` |
| Linux | x86_64 | `Video-Fetch-v*-Linux-x86_64.AppImage` / `.deb` |
| Linux | arm64 | `Video-Fetch-v*-Linux-arm64.AppImage` / `.deb` |

Once installed, open the app and you are ready to go. You can enable auto-update under Settings → About (设置 → 关于; off by default): new versions download in the background and prompt you to restart and install. In-app updates support Windows (MSI / exe), macOS, and Linux AppImage; Linux `.deb` installs update through the system package manager or a fresh download.

<details>
<summary><b>First launch blocked by your system?</b></summary>

The installers are **not code-signed**, so your system shows a warning the first time you open the app. Here is what to do.

**macOS**: if you see “Video Fetch.app is damaged and can’t be opened”, drag the app into Applications and run this in Terminal:

```bash
xattr -cr "/Applications/Video Fetch.app"
```

Then open it again.

**Windows**: if SmartScreen shows “Unknown publisher”, click “Run anyway”.

**Linux**: a `.AppImage` usually runs as-is; if it complains about missing execute permission, run:

```bash
chmod +x Video-Fetch-*-Linux-*.AppImage
```

</details>

<details>
<summary><b>Verify the installer (optional)</b></summary>

Since v0.4.3, every release ships a `SHA256SUMS` file listing the SHA-256 digest of every installer. You can check what you downloaded before installing (the examples below use x64 installers; substitute your own filename):

```bash
# macOS
shasum -a 256 Video-Fetch-v*-macOS.dmg

# Linux
sha256sum Video-Fetch-v*-Linux-x86_64.AppImage
```

Windows (PowerShell):

```powershell
Get-FileHash .\Video-Fetch-v*-Windows-x64.msi -Algorithm SHA256
```

Compare the printed SHA-256 with the line for the same filename in `SHA256SUMS`; if they match, you can install. The file and the installer come from the same release, so it only proves the download was not modified in transit, not that the publisher is trustworthy. If the digests do not match, do not install. `xattr -cr` bypasses the system block on unsigned apps — use it at your own discretion.

</details>

## Quick start

1. **Paste a link**: open the app and paste a video link into the input box. Paste a creator page, YouTube playlist, or channel link to get a video list to choose from.
2. **Pick a quality**: choose a quality, and the episodes for a multi-part video if it has them. Switch to 「仅音频」 (Audio only) to pick the audio tier and output format.
3. **Click download**: the task enters the download queue below, where you can watch progress and pause, resume, or cancel it.

By default, files are saved to your system Downloads folder. Change it in Settings → Download → Save folder (设置 → 下载 → 保存目录); if the system Downloads folder cannot be resolved, downloads fall back to `downloads/` in the app data folder.

## Data and privacy

- The app records your actions (resolving, downloading, settings) in local logs; the Logs (日志) page lets you view the logs, open the log directory, and clear them.
- Sign-in cookies are stored in a local file (owner-only permissions on macOS and Linux).
- Download history and settings live in the same folder.

| System | App data folder |
| --- | --- |
| macOS | `~/Library/Application Support/app.videofetch.desktop/` |
| Windows | `%APPDATA%\app.videofetch.desktop\` |
| Linux | `~/.local/share/app.videofetch.desktop/` |

## Development

<details>
<summary><b>Tech stack, local setup, and common commands</b></summary>

### Tech stack

- Desktop framework: Tauri 2 — Rust backend (edition 2024, minimum 1.101), React 19 + TypeScript + Vite frontend
- Download engine: yt-dlp + ffmpeg plus the Deno JavaScript runtime used by yt-dlp for YouTube, shipped as sidecar subprocesses inside the installers
- Local storage: SQLite (download history and queue) plus log files

### Local environment

- Node.js 24
- Rust 1.101 or newer
- Python 3.14 (pinned in `.python-version`, used to fetch the sidecars)
- Linux also needs the Tauri system dependencies (Ubuntu / Debian): libwebkit2gtk-4.1-dev, libappindicator3-dev, librsvg2-dev, patchelf, xdg-utils

### Quick start

```bash
npm install
python3 scripts/fetch_sidecars.py
npm run tauri dev
```

Don’t skip the second step: it downloads the yt-dlp, ffmpeg, and deno binaries for your platform into `src-tauri/binaries/`, which is where the dev build loads them from. If you already have system copies you’d rather use, point `YT_DLP_PATH` / `FFMPEG_PATH` / `DENO_PATH` at them.

### Common commands

| Command | What it does |
| --- | --- |
| `npm run tauri dev` | Launch the desktop app (dev mode) |
| `npm run tauri -- build --no-sign` | Build local installers (skips updater artifact signing) |
| `npm run build` | Type-check and build the frontend |
| `npm run test` | Frontend unit tests |
| `cargo test --manifest-path src-tauri/Cargo.toml` | Backend tests |
| `cargo fmt --manifest-path src-tauri/Cargo.toml --all` | Format the backend code |
| `cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings` | Lint the backend |

Local builds need `--no-sign`: with updater artifacts enabled, plain `tauri build` expects `TAURI_SIGNING_PRIVATE_KEY` (and its password) to sign them; release builds inject the signing key from repository secrets.

### Integration / stress tests (fetch the sidecars first)

```bash
# Deterministic regression suite (serial; run before pushing engine changes)
cargo test --manifest-path src-tauri/Cargo.toml --features test-utils --test regression -- --test-threads=1

# Long soak test (local, 5 minutes by default; SOAK_SEED reproduces the operation sequence)
SOAK_MINUTES=10 cargo test --manifest-path src-tauri/Cargo.toml --features test-utils --test soak -- --ignored --nocapture
```

### Pre-push checks

After touching the download engine, run the following gates locally before pushing: fmt + clippy (default and with `--features test-utils`) + unit tests + the regression suite (serial).

```bash
cargo fmt --manifest-path src-tauri/Cargo.toml --all -- --check
cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings
cargo clippy --manifest-path src-tauri/Cargo.toml --features test-utils --all-targets -- -D warnings
cargo test --manifest-path src-tauri/Cargo.toml
cargo test --manifest-path src-tauri/Cargo.toml --features test-utils --test regression -- --test-threads=1
```

### Project layout

```
src/                    Frontend: pages / components / lib
src-tauri/src/          Backend: commands, download, ytdlp, wbi, settings, activity_log, ...
src-tauri/binaries/     Dev-mode sidecars (not committed)
scripts/                Sidecar fetch/verification and release helper scripts
.github/workflows/      CI and release workflows
```

</details>

If Video Fetch helps you, give it a ⭐ Star or share it with a friend.

## License

[Apache-2.0](./LICENSE) © Video Fetch contributors. Third-party components: [`THIRD_PARTY.md`](./THIRD_PARTY.md). Release notes: [`CHANGELOG.md`](./CHANGELOG.md).
