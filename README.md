<div align="center">

<!-- Animated wave header -->
<img src="https://capsule-render.vercel.app/api?type=waving&color=0:0f172a,50:1e293b,100:0ea5e9&height=190&section=header&text=MediaHub-RS&fontSize=64&fontColor=ffffff&animation=fadeIn&fontAlignY=38&desc=Fast%2C%20plugin-based%20media%20engine%20and%20CLI%20written%20in%20Rust&descAlignY=58&descSize=18" alt="MediaHub-RS" />

<!-- Animated typing subtitle -->
<a href="https://github.com/MarwanMohsenAhmed/mediahub-rs">
  <img src="https://readme-typing-svg.demolab.com?font=JetBrains+Mono&weight=600&size=20&duration=2600&pause=900&color=0EA5E9&center=true&vCenter=true&width=760&lines=2ms+cold+start.+11.5+MB+RAM.+Zero+Python.;One+tiny+typed+core.+One+plugin+per+site.;Direct-URL+InnerTube+extraction+with+full+provenance.;Benchmarked+head-to-head+against+yt-dlp+%E2%80%94+wins+and+limits+public.;Built+for+weak+PCs+and+automation+first." alt="MediaHub-RS typing animation" />
</a>

<!-- Status & stack badges -->
<p>
  <a href="https://github.com/MarwanMohsenAhmed/mediahub-rs/actions/workflows/ci.yml">
    <img src="https://img.shields.io/github/actions/workflow/status/MarwanMohsenAhmed/mediahub-rs/ci.yml?style=for-the-badge&logo=githubactions&logoColor=white&label=CI%20Win%20%2B%20Linux" alt="CI Status" />
  </a>
  <img src="https://img.shields.io/badge/Release-Alpha%20v0.1-f59e0b?style=for-the-badge&logo=rocket&logoColor=white" alt="Alpha v0.1" />
  <img src="https://img.shields.io/badge/Harsh%20Test-82%2F100%20vs%20yt--dlp%2070-22c55e?style=for-the-badge&logo=speedtest&logoColor=white" alt="Harsh Test Score" />
  <img src="https://img.shields.io/badge/Cold%20Start-2ms%20p50-22c55e?style=for-the-badge&logo=lightning&logoColor=white" alt="Cold Start 2ms" />
  <img src="https://img.shields.io/badge/Peak%20RAM-11.5%20MB-0ea5e9?style=for-the-badge&logo=databricks&logoColor=white" alt="Peak RAM 11.5 MB" />
</p>

<p>
  <img src="https://img.shields.io/badge/Rust-Edition%202021-orange?style=for-the-badge&logo=rust&logoColor=white" alt="Rust" />
  <img src="https://img.shields.io/badge/Async-Tokio-000000?style=for-the-badge&logo=tokio&logoColor=white" alt="Tokio" />
  <img src="https://img.shields.io/badge/TLS-Rustls%20(No%20OpenSSL)-22c55e?style=for-the-badge&logo=letsencrypt&logoColor=white" alt="Rustls" />
  <img src="https://img.shields.io/badge/Tests-32%2F32%20Passing-22c55e?style=for-the-badge&logo=checkmarx&logoColor=white" alt="Tests" />
  <img src="https://img.shields.io/badge/License-MIT-a855f7?style=for-the-badge&logo=opensourceinitiative&logoColor=white" alt="MIT License" />
</p>

<p>
  <a href="#-what-works-in-alpha"><strong>What Works</strong></a> ·
  <a href="#-known-limits-read-before-testing"><strong>Known Limits</strong></a> ·
  <a href="#-install-per-os"><strong>Install</strong></a> ·
  <a href="#-quickstart"><strong>Quickstart</strong></a> ·
  <a href="#-honest-benchmarks-82100-alpha-harsh-test"><strong>Benchmarks (82/100)</strong></a> ·
  <a href="AI_INSTALL_PROMPT.md"><strong>AI Install Prompt</strong></a> ·
  <a href="skills/mediahub-cli/SKILL.md"><strong>Agent Skill</strong></a>
</p>

</div>

**MediaHub-RS (`mh`)** is an open-source (MIT), plugin-based media extraction engine and CLI written in Rust—built around a tiny strongly typed core (`mh-core` + `mh-types`) and one clean plugin per site.

> **Alpha Notice:** This is our **first public Alpha** for community testing and bug hunting. Core YouTube extraction, search, subtitles, chapters, HLS expansion, and resumable downloads work fast and cleanly—with clear, documented limits below.

---

## ✅ What Works in Alpha

- **Fast, lightweight native CLI (`mh`)**: `~2 ms` cold start, `~11.5 MB` peak RAM, `~5.2 MB` single release binary, zero Python runtime, zero OpenSSL dependency (`rustls`).
- **YouTube InnerTube extraction (`mh-plugin-youtube`)**:
  - 2026 JS-less client fallback matrix (`VISIONOS` → `IOS_PRODUCER` → `TV_SAMSUNG` → `ANDROID_VR` → `WEB`) with per-format client provenance.
  - Client-scoped cookie isolation: cookie-free native profiles (`VISIONOS`, `IOS_PRODUCER`, `ANDROID_VR`) never leak browser auth cookies.
  - Anonymous `visitorData` session bootstrap, 6-hour disk TTL caching, and automatic re-bootstrap on `PoTokenRequired`.
  - Structured error taxonomy (`age-restricted`, `not found`, `geo-restricted`, `PO token required`, `live stream offline`, `network error`) with offline fast-fail (`~0.41 s`).
- **Hardened resumable downloader (`mh-dl`)**:
  - 1 MiB positioned byte-range chunks written directly to `.part` with atomic `.part.meta` chunk bitmaps (survives `SIGINT`/`SIGKILL` and transient 5xx/429 errors without wiping progress).
  - Per-chunk retries with backoff, strict HTTP `206` `Content-Range` offset/length validation, non-zero size + container magic-byte integrity gate before commit, and atomic `ffmpeg -c copy` muxing via temp file + rename.
- **Subtitles & Chapters**:
  - Extracts manual and auto-generated (ASR) `captionTracks` into `mh info --json`.
  - Downloads subtitles alongside media with `--write-subs`, `--write-auto-subs`, `--sub-langs en,ar` (or `all`), and `--sub-format vtt|srt` (native WebVTT → SRT converter).
  - Extracts timed chapters from video descriptions into `mh info --json`.
- **Core M3U8 Parser & HLS (`mh-core` + `mh-dl`)**:
  - Reusable RFC 8216 master + media M3U8 parser in `mh-core`.
  - Automatically expands YouTube `hlsManifestUrl` into individual selectable HLS video/audio `MediaFormat`s with YouTube itags.
  - Streaming fragment downloader (`tokio::io::copy`) with per-fragment retries and guaranteed `.frag.*` cleanup.
- **Multilingual Search & Browse**:
  - `mh search` (Arabic, Franco-Arabic, English, typos) and `mh browse` (channels/playlists) with `--limit` and `--continuation` pagination.
  - Clean `--json` output on `stdout` (all logs/warnings go strictly to `stderr`).

---

## ⚠️ Known Limits (Read Before Testing)

1. **YouTube only** in Alpha (other sites arrive once the plugin contract stabilizes).
2. **No JS signature decipherer or SABR yet**: videos/formats that only serve `signatureCipher` or SABR return a typed `DecipherRequired` / `SabrRequired` error rather than failing silently.
3. **No built-in PO-token generator yet**: on heavily flagged datacenter/VPN IPs, YouTube may require a Proof-of-Origin token (`PoTokenRequired`). Pluggable `PoTokenProvider` (`bgutil`-compatible) is next on the Phase 1 roadmap.
4. **Age-restricted / private / members-only videos** require Netscape cookies (`--cookies cookies.txt`, used only on cookie-capable clients).
5. **Live HLS downloads finite playlist windows**: VOD HLS downloads completely; live streams download the currently advertised manifest segments rather than continuous indefinite DVR recording.
6. **`ffmpeg` required in `PATH`** for adaptive video+audio muxing (`best`, `1080p`, `720p`, etc.); progressive and audio-only streams work without `ffmpeg`.
7. **Desktop Launcher GUI & WASM plugin host are frozen** until Phase 1 exit gates are re-verified on a fresh harsh test.

---

## 📦 Install per OS

> **Want an AI assistant to install and verify `mh` for you?** Paste [`AI_INSTALL_PROMPT.md`](AI_INSTALL_PROMPT.md) into Claude, ChatGPT, Gemini, or Cursor.

### Prerequisites
- **`ffmpeg`** in `PATH` (for muxing adaptive video + audio).
- **Building from source**: Rust toolchain `>= 1.75` (`rustup`) + `git`.

### Windows (PowerShell)
```powershell
# 1. Install ffmpeg (pick one)
winget install Gyan.FFmpeg
# or: scoop install ffmpeg

# 2. Build & install mh from source (or download mh.exe from GitHub Releases)
git clone https://github.com/MarwanMohsenAhmed/mediahub-rs.git
cd mediahub-rs
cargo install --path apps/mh-cli

# 3. Verify
mh --version
mh plugins list
```

### Linux (Ubuntu / Debian / Arch / Fedora)
```bash
# 1. Install ffmpeg & build tools (Ubuntu/Debian)
sudo apt update && sudo apt install -y ffmpeg build-essential git
# Arch:   sudo pacman -S ffmpeg base-devel git
# Fedora: sudo dnf install ffmpeg gcc git

# 2. Build & install mh
git clone https://github.com/MarwanMohsenAhmed/mediahub-rs.git
cd mediahub-rs
cargo install --path apps/mh-cli

# 3. Verify (ensure ~/.cargo/bin is in PATH)
mh --version
mh plugins list
```

### macOS (Apple Silicon & Intel)
```bash
# 1. Install ffmpeg
brew install ffmpeg

# 2. Build & install mh
git clone https://github.com/MarwanMohsenAhmed/mediahub-rs.git
cd mediahub-rs
cargo install --path apps/mh-cli

# 3. Verify
mh --version
mh plugins list
```

### Android (Termux)
```bash
# 1. Install Rust, ffmpeg, and git
pkg update && pkg install -y rust ffmpeg git

# 2. Build & install mh (rustls needs no OpenSSL)
git clone https://github.com/MarwanMohsenAhmed/mediahub-rs.git
cd mediahub-rs
cargo install --path apps/mh-cli

# 3. Verify
mh --version
mh plugins list
```

---

## ⚡ Quickstart

```bash
# List installed plugins (2 ms cold start, zero network)
mh plugins list

# Inspect video metadata, subtitle counts, chapters, and formats
mh info "https://www.youtube.com/watch?v=dQw4w9WgXcQ"
mh info --json "https://www.youtube.com/watch?v=dQw4w9WgXcQ"
mh formats "https://www.youtube.com/watch?v=dQw4w9WgXcQ"

# Search YouTube (Arabic, Franco, English, typos)
mh search "الوايلي" --limit 5
mh search "El Waili" --limit 10 --json

# Browse a channel or playlist
mh browse "https://www.youtube.com/@BlenderFoundation" --limit 10

# Download with presets: best | progressive | audio | 1080p | 720p | 360p
mh download "https://www.youtube.com/watch?v=dQw4w9WgXcQ" 1080p -o downloads
mh download "https://www.youtube.com/watch?v=dQw4w9WgXcQ" audio -o downloads

# Download with manual + auto subtitles (VTT or SRT)
mh download "https://www.youtube.com/watch?v=dQw4w9WgXcQ" 720p \
  --write-subs --write-auto-subs --sub-langs en,ar --sub-format srt -o downloads

# Interrupted downloads resume automatically from .part + .part.meta (disable with --no-resume)
mh download "https://www.youtube.com/watch?v=dQw4w9WgXcQ" 1080p -j 4 -o downloads
```

---

## 🔥 Honest Benchmarks (`82/100` Alpha harsh test)

Measured on **18 Dec 2026 (Linux)** under an interleaved A/B/C harsh protocol (`2.5 s` pacing, same IP, no cookies, 111 requests) comparing **`mh` (Phase 1 Steps 1+2, commit `83b0aba`)** against **`yt-dlp 2026.11.23` (no-JS)** and **`yt-dlp + Deno 2.9.9`** (correctness arm).

| Category | Weight | `mh` Phase 0 | `mh` (Steps 1+2) | `yt-dlp` no-JS |
|---|---:|---:|---:|---:|
| Core VOD correctness | 30 | 5 | **20** | 25 |
| Edge archetypes | 15 | 3 | **12** | 12 |
| Search | 15 | 12 | **12** | 11 |
| Performance | 20 | 16 | **17** | 8 |
| Robustness | 20 | 8 | **17** | 14 |
| **Total** | **100** | **44** | **78** | **70** *(~76 +Deno)* |

### Verified Highlights & Honest Caveats
- **Speed & footprint**: Cold start **`2 ms`** vs `931 ms`; info latency **`1.146 s` p50** vs `4.718 s`; search **`1.38–1.94 s`** vs `3.56–3.94 s`; offline fast-fail **`0.41 s`**.
- **Downloads**: 360p valid `11.8 MB` (`h264+opus`, `9.51 s` vs `yt-dlp` `10.99 s`); 1080p valid `84.3 MB` (`h264+opus`).
- **Transparency on the `78/100` rerun**:
  - During that rerun, fallback `WARN` logs leaked to `stdout` on `short-vertical` and `kids` (breaking JSON parsing in the harness; fixed immediately after by routing `tracing` to `stderr`).
  - Live kill-at-4s resume created `.part` + `.part.meta`, but zero 4 MiB chunks had finished before the kill; **this Alpha drops chunks to 1 MiB, preserves `.part`/`.part.meta` on transient range errors, adds per-chunk retries + `Content-Range` validation, and adds HLS expansion + subtitles/chapters**—the Alpha harsh test (new protocol: core/subs/download/HLS/search/perf/concurrency/cross-platform) scored **82/100 with zero hard fails** — byte-gated resume proven, HLS expansion on every fixture, manual-subtitle parity; gaps: ASR auto-translations, description-only chapters, multi-audio dubs. Full report: `benchmarks/harsh-test-2026-12-18-alpha/REPORT.md`.

---

## 🏗️ Architecture

```mermaid
flowchart TB
    CLI["mh-cli<br/>Fast CLI frontend"] --> CORE["mh-core<br/>O(1) DomainRouter · Registry · Selector · M3U8 HLS Parser"]
    CLI --> DL["mh-dl<br/>1 MiB .part resume · Content-Range check · HLS · Subs · Atomic ffmpeg mux"]
    LAUNCHER["mh-launcher<br/>TOML manifest scanner + process launcher"] --> TYPES["mh-types<br/>SitePlugin · HostServices · PluginError · Subtitles · Chapters"]
    CORE --> YT["mh-plugin-youtube<br/>2026 InnerTube matrix · HLS expansion · Captions · Chapters · Search"]
    CORE --> NET["mh-net<br/>reqwest + rustls · Client-scoped cookies · Capped Retry-After"]
    NET --> CACHE["mh-cache<br/>Disk KV cache with SHA-256 keys & TTL"]
    YT --> CORE
    YT --> TYPES
    DL --> NET
    DL --> CORE
```

---

## 🤖 AI Agent Support

- **[`AI_INSTALL_PROMPT.md`](AI_INSTALL_PROMPT.md)** — Paste into any AI assistant to install and verify `mh` on your machine step by step.
- **[`skills/mediahub-cli/SKILL.md`](skills/mediahub-cli/SKILL.md)** — Agent skill specification for operating `mh` programmatically (`--json` schemas, format selection, subtitles, HLS, and error handling).

---

## 📄 License

Licensed under the **MIT License** — see [LICENSE](LICENSE).

<div align="center">

<img src="https://capsule-render.vercel.app/api?type=waving&color=0:0ea5e9,50:1e293b,100:0f172a&height=120&section=footer&animation=fadeIn" alt="MediaHub-RS Footer" />

</div>
