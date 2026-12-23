<div align="center">

<!-- Animated Wave Header -->
<img src="https://capsule-render.vercel.app/api?type=waving&amp;color=0:0f172a,50:1e293b,100:0ea5e9&amp;height=210&amp;section=header&amp;text=MediaHub-RS&amp;fontSize=64&amp;fontColor=ffffff&amp;animation=fadeIn&amp;fontAlignY=38&amp;desc=Fast%2C%20plugin-based%20media%20engine%20and%20CLI%20written%20in%20Rust&amp;descAlignY=58&amp;descSize=18" alt="MediaHub-RS" width="100%" />

<!-- Animated Typing Subtitle -->
<a href="https://github.com/MarwanMohsenAhmed/mediahub-rs">
  <img src="https://readme-typing-svg.demolab.com?font=JetBrains+Mono&amp;weight=600&amp;size=19&amp;duration=2600&amp;pause=900&amp;color=0EA5E9&amp;center=true&amp;vCenter=true&amp;width=780&amp;lines=3.5ms+cold+start.+8.48+MiB+Linux+binary.+Zero+Python.;One+tiny+typed+core.+One+plugin+per+site.;Direct-URL+InnerTube+extraction+with+full+provenance.;Benchmarked+head-to-head+against+yt-dlp+%E2%80%94+wins+and+limits+public.;Built+for+weak+PCs+and+automation+first." alt="MediaHub-RS typing animation" />
</a>

<br />

<!-- Status & Benchmark Badges -->
<p>
  <a href="https://github.com/MarwanMohsenAhmed/mediahub-rs/actions/workflows/ci.yml">
    <img src="https://img.shields.io/github/actions/workflow/status/MarwanMohsenAhmed/mediahub-rs/ci.yml?style=for-the-badge&amp;logo=githubactions&amp;logoColor=white&amp;label=CI%20Win%20%2B%20Linux" alt="CI Status" />
  </a>
  <img src="https://img.shields.io/badge/Release-v0.2.0--beta.2-f59e0b?style=for-the-badge&amp;logo=rocket&amp;logoColor=white" alt="v0.2.0-beta.2" />
  <img src="https://img.shields.io/badge/Cold%20Start-3.5ms%20p50-22c55e?style=for-the-badge&amp;logo=lightning&amp;logoColor=white" alt="Cold Start 3.5ms p50" />
  <img src="https://img.shields.io/badge/Binary-8.48%20MiB%20Linux%20Single%20File-0ea5e9?style=for-the-badge&amp;logo=rust&amp;logoColor=white" alt="8.48 MiB Linux Binary" />
</p>

<!-- Stack & Quality Badges -->
<p>
  <img src="https://img.shields.io/badge/Rust-Edition%202021-orange?style=for-the-badge&amp;logo=rust&amp;logoColor=white" alt="Rust Edition 2021" />
  <img src="https://img.shields.io/badge/Async-Tokio-000000?style=for-the-badge&amp;logo=tokio&amp;logoColor=white" alt="Tokio" />
  <img src="https://img.shields.io/badge/TLS-Rustls%20(No%20OpenSSL)-22c55e?style=for-the-badge&amp;logo=letsencrypt&amp;logoColor=white" alt="Rustls" />
  <img src="https://img.shields.io/badge/Tests-226%20Linux%20%7C%20228%20Win%20Passing-22c55e?style=for-the-badge&amp;logo=checkmarx&amp;logoColor=white" alt="226 Linux / 228 Windows Tests Passing" />
  <img src="https://img.shields.io/badge/License-MIT-a855f7?style=for-the-badge&amp;logo=opensourceinitiative&amp;logoColor=white" alt="MIT License" />
</p>

<!-- Quick-Jump Navigation -->
<p>
  <a href="#what-works"><strong>What Works</strong></a> &nbsp;·&nbsp;
  <a href="#known-limits-read-before-testing"><strong>Known Limits</strong></a> &nbsp;·&nbsp;
  <a href="#install-per-os"><strong>Install</strong></a> &nbsp;·&nbsp;
  <a href="#quickstart"><strong>Quickstart</strong></a> &nbsp;·&nbsp;
  <a href="#honest-benchmarks--alpha-progression"><strong>Benchmarks</strong></a> &nbsp;·&nbsp;
  <a href="#architecture"><strong>Architecture</strong></a> &nbsp;·&nbsp;
  <a href="AI_INSTALL_PROMPT.md"><strong>AI Install Prompt</strong></a> &nbsp;·&nbsp;
  <a href="skills/mediahub-cli/SKILL.md"><strong>Agent Skill</strong></a>
</p>

</div>

---

**MediaHub-RS (`mh`)** is an open-source (MIT), plugin-based media extraction engine and CLI written in Rust—built around a tiny strongly typed core (`mh-core` + `mh-types`) and one clean plugin per site.

<div align="center">

| Cold Start (`p50`, Linux) | Info Latency (`p50`) | Release Binary (Linux x86_64) | Native Muxing | Test Suite |
| :---: | :---: | :---: | :---: | :---: |
| **`~3.5 ms`** | **`1.58 s`** | **`8.48 MiB`** | **MP4/fMP4 + WebM** | **`226` Linux · `228` Win** |
| zero network | vs `yt-dlp` `4.86 s` | single binary · `rustls` + bundled SQLite | pure Rust (`mh-mux`) | default features (`+8` w/ `js-decipher`) |

Cold start, release binary size (`8.48 MiB` / `8,890,416 B` stripped Linux x86_64), and default workspace tests (`226` passed on Linux; Windows adds `2` DPAPI browser-cookie tests for `228` total, including `19` `mh-tui` tests) are measured on the current tree with default features (experimental QuickJS deciphering is opt-in via `--features js-decipher`). Windows PE startup is slower (~30 ms) due to PE loading and Defender scanning.

</div>

> [!IMPORTANT]
> **Latest release: Public Beta (`v0.2.0-beta.2`).** Core YouTube extraction, search, manual + auto-translated subtitles (~155 languages), `/next` + description chapters, multi-audio/DRC selection, playlist batch downloads with archive skip, subtitle/chapter embedding, `--audio-lang`, a pluggable PO-token provider, HLS expansion, and resumable downloads work fast and cleanly—with clear, documented limits below.
>
> **Alpha.4 hardening (shipped in Beta).** Dash-leading video-ID handling, explicit ASR subtitle warnings instead of silent drops, a lazy progressive-format probe, per-second download progress logging with ETA, adaptive range-download concurrency that backs off under googlevideo throttling, and P0 downloader hardening: `--merge-format <auto|mp4|mkv|webm>` (real MP4 with AAC verified live), `--audio-codec <copy|opus|aac|mp3|flac>`, exact `--download-sections` clip cuts, `--hl ar --gl EG` Arabic/Egypt locale, URL refresh on 403/410 mid-download with byte-offset resume, dynamic throttling-aware chunk planning (1MB→32MB), and subtitle hardening (JSON3 timedtext, `--all-subs`, `ar-orig` naming, empty-output rejection). See [`benchmarks/alpha4/REPORT.md`](benchmarks/alpha4/REPORT.md) · [`benchmarks/beta-final-gauntlet/REPORT.md`](benchmarks/beta-final-gauntlet/REPORT.md).
>
> **Beta (`v0.2.0-beta.2`)** builds on `v0.2.0-beta.1` (`--batch-file` downloads, `mh update` self-update with SHA256SUMS + `.old` rollback and rate-limit/cache degradation, human-friendly errors, `--weak-pc` low-memory mode, and a hot-updatable YouTube client matrix) as the Neon audit hardening release. **Beta Final Gauntlet: 98/100** (gate ≥88, zero hard fails; daily 23/25, technical 25/25, advanced 25/25, performance 15/15, vs yt-dlp 10/10) — see [`benchmarks/beta-final-gauntlet/REPORT.md`](benchmarks/beta-final-gauntlet/REPORT.md). Not covered yet: real Termux device, live-stream recording, members/age-gated cookies, live PO-token provider, ASR 4-language download.
>
> **Reliability architecture hardening (post-beta.2, on `main`).** Download resume is now keyed on a stable content identity (`MediaFormat::resume_key` + `.part.meta` v3) instead of the signed URL, so a 403/410 URL refresh or CDN host rotation preserves the chunk bitmap and byte offset; data is flushed before the bitmap marks a chunk complete; single-stream downloads retry from the persisted offset. All streaming requests (ranges, single-stream, HLS playlists/fragments, subtitles) go through one validated `NetClient::stream_get` policy enforcing initial-URL SSRF checks, per-source cookie scoping (subtitles included), and bounded response bodies. Media/API URLs are redacted in logs (no `expire`/`sig`/`ip`/`pot` query strings).
>
> **yt-dlp compatibility additions (on `main`).** `-f` accepts yt-dlp selector expressions (`bestvideo[height<=720]+bestaudio/best`, filters, `all`, `id+id`) and `-S/--format-sort`; `--cookies-from-browser chrome|edge|brave|firefox[:profile]` imports browser cookies (Firefox SQLite + Chromium Windows DPAPI v10; v20 App-Bound skipped with an actionable error); `mh search` supports `--sort`, `--upload-date`, `--duration`, `--type`, `--features` with multi-page pagination honoring `--limit` and enriched cards (views/duration/channel/live/Shorts); encrypted HLS `AES-128-CBC` streams decrypt natively (SAMPLE-AES stays typed `Unavailable`); output templates (`-o "%(title)s [%(id)s].%(ext)s"`), `--print`, `--simulate`/`--skip-download`, `--write-info-json`, `--write-thumbnail`, `--write-description`, `--restrict-filenames`, `--windows-filenames`, `--trim-filenames`; resumable HLS fragment staging across interrupted runs; `--proxy`, `--socket-timeout`, `--retries`, `--limit-rate`, `--sleep-interval` network/pacing controls; and an **experimental, opt-in** QuickJS player-JS signature/`nsig` solver (`--features js-decipher`, off by default to avoid dead binary weight while current YouTube `player_es6` obfuscation breaks regex extraction). SSRF protection (`block_private_ips: true`) is enabled by default in `NetConfig`/`mh-cli`, with literal-loopback exemptions only for explicit user-configured local endpoints (`MH_PO_TOKEN_URL`, `--proxy`). A scheduled live canary workflow (`.github/workflows/canary.yml`) exercises extraction, search, simulate, and a tiny download daily. `mh update --sync-clients`/`--clients-only` verifies a detached Ed25519 signature (`<matrix-url>.sig`, pinned release key or `MEDIAHUB_CLIENTS_PUBKEY`) whenever published; for the pinned official HTTPS URL when `.sig` is not yet published (HTTP 404), it syncs over HTTPS transport with an explicit notice (`--require-signed-clients` enforces strict Ed25519; custom `--matrix-url` always requires a signature unless `--allow-unsigned-clients` is passed). Live HLS media playlists (no `#EXT-X-ENDLIST`) record continuously with `#EXT-X-BYTERANGE` + `#EXT-X-MAP:BYTERANGE` support, strict HTTP `206 Partial Content` validation on ranged fetches, configurable stall timeout, and 403/410 URL refresh until `#EXT-X-ENDLIST`, Ctrl-C, or `--live-duration <SECS>`. Adaptive WebM video + Opus audio merges (with `Duration`, `Cues`, and `SeekHead` for seeking) and both non-fragmented and fragmented DASH MP4/M4A (`moof`/`trun`) video + audio merges use the pure-Rust `mh-mux` crate (writing faststart `ftyp`+`moov`+`mdat` MP4s without `ffmpeg`); encrypted streams, MKV, laced WebM, or transcode/clip/embed extras fall back to `ffmpeg` automatically. PO-token bindings follow the bgutil/YouTube protocol: `Player` (`serviceIntegrityDimensions.poToken`) binds to `video_id`, while `Gvs` (URL `pot`) binds to `visitorData` (uncached if `visitorData` is absent), with separate disk-cache entries per context and refresh after `visitorData` re-bootstrap. Test suite: 206 passing on Linux (208 on Windows; +8 with `--features js-decipher`).

---

## What Works

<table>
  <tr>
    <td width="50%" valign="top">
      <h3>⚡ Native Rust CLI (<code>mh</code>)</h3>
      <ul>
        <li><code>~3.5 ms</code> p50 cold start (Linux x86_64) and a single <code>8.48 MiB</code> (<code>8,890,416 B</code>) default Linux x86_64 release binary (<code>rustls</code> + bundled SQLite; optional <code>--features js-decipher</code> adds embedded QuickJS).</li>
        <li>Zero Python runtime and zero OpenSSL dependency (<code>rustls</code>, with <code>SSL_CERT_FILE</code> support).</li>
        <li>Clean <code>--json</code> output on <code>stdout</code> for <code>info</code>, <code>formats</code>, <code>search</code>, <code>browse</code>, and <code>download</code> with all logs and progress routed strictly to <code>stderr</code>.</li>
        <li>Accepts full URLs, schemeless URLs (<code>youtube.com/watch?v=...</code>), and bare 11-character YouTube video IDs—including IDs that start with a dash.</li>
      </ul>
    </td>
    <td width="50%" valign="top">
      <h3>📺 YouTube InnerTube (<code>mh-plugin-youtube</code>)</h3>
      <ul>
        <li>2026 JS-less client fallback matrix (<code>VISIONOS</code> → <code>IOS_PRODUCER</code> → <code>TVHTML5</code> → <code>WEB</code>; stale <code>ANDROID_VR</code> excluded) with per-format client provenance, plus a lazy progressive-format probe when the primary client returns adaptive-only streams.</li>
        <li>End-to-end cookie isolation: cookie-free native profiles never leak browser cookies during extraction <em>or</em> media/HLS/subtitle download.</li>
        <li>Multi-audio &amp; DRC format IDs (<code>-drc</code>, <code>-0</code>/<code>-1</code> disambiguation), default-audio selector priority, and explicit <code>-f &lt;id&gt;</code> / <code>&lt;vid&gt;+&lt;aid&gt;</code> selection.</li>
        <li>Anonymous <code>visitorData</code> session bootstrap, 6-hour disk TTL caching, and structured error taxonomy with offline fast-fail (<code>~0.21–0.41 s</code>).</li>
      </ul>
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <h3>🛡️ Hardened Resumable Downloader (<code>mh-dl</code>)</h3>
      <ul>
        <li>1 MiB positioned byte-range chunks written directly to <code>.part</code> with atomic <code>.part.meta</code> chunk bitmaps (survives <code>SIGINT</code>/<code>SIGKILL</code> and transient 5xx/429 errors without wiping progress).</li>
        <li>Content-keyed resume: <code>.part.meta</code> v3 stores a URL-independent <code>resume_key</code> (video ID + itag + track + MIME), so a 403/410 URL refresh or CDN host rotation preserves the bitmap instead of restarting from byte zero; legacy v1/v2 sidecars still resume. Chunk data is flushed with <code>sync_data()</code> before the bitmap marks it complete.</li>
        <li>Sibling resume skip: re-running an interrupted adaptive download skips already-completed video/audio siblings or finished outputs.</li>
        <li>Per-chunk and single-stream retries with backoff, strict HTTP <code>206</code> <code>Content-Range</code> validation, container magic-byte integrity gate, Windows reserved-name sanitization, and atomic <code>ffmpeg -c copy</code> muxing. Adaptive concurrency (small files start single-connection, parallelism halves on resets) with resume-from-offset retries, so progress never rolls backward under googlevideo throttling.</li>
      </ul>
    </td>
    <td width="50%" valign="top">
      <h3>💬 Subtitles &amp; Chapters</h3>
      <ul>
        <li>Extracts manual captions, native ASR tracks, and ~155 YouTube auto-translated <code>tlang</code> subtitle tracks when <code>isTranslatable</code> is set.</li>
        <li>Downloads subtitles with retry backoff, atomic writes, empty-SRT protection, <code>--write-subs</code>, <code>--write-auto-subs</code>, <code>--sub-langs en,ar</code> (or <code>all</code>), and <code>--sub-format vtt|srt</code>; embeds subtitles/chapters into the output container, and reports dropped ASR tracks as explicit warnings instead of silently omitting them. Subtitle fetches inherit the extracting client's cookie policy and are size-capped.</li>
        <li>Extracts structured chapters from <code>/youtubei/v1/next</code> (run in parallel with HLS expansion) with an emoji-safe description timestamp fallback.</li>
      </ul>
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <h3>📡 Core M3U8 Parser &amp; HLS (<code>mh-core</code> + <code>mh-dl</code>)</h3>
      <ul>
        <li>Reusable RFC 8216 master + media M3U8 parser in <code>mh-core</code> with <code>#EXT-X-MAP</code> fMP4 support and typed <code>#EXT-X-KEY</code> encrypted-stream detection.</li>
        <li>Automatically expands YouTube <code>hlsManifestUrl</code> into individual selectable HLS video/audio <code>MediaFormat</code>s preserving multi-audio dubs and YouTube itags.</li>
        <li>Streaming fragment downloader (<code>tokio::io::copy</code>) with per-fragment retries and guaranteed <code>.frag.*</code> cleanup.</li>
      </ul>
    </td>
    <td width="50%" valign="top">
      <h3>🌍 Multilingual Search &amp; Browse</h3>
      <ul>
        <li><code>mh search</code> supports Arabic, Franco-Arabic, English, and typos, with proper <code>lockupViewModel</code> video/playlist/channel classification.</li>
        <li><code>mh browse</code> handles channels and playlists with <code>--limit</code> and <code>--continuation</code> pagination.</li>
        <li>Clean <code>--json</code> output on <code>stdout</code> (all logs/warnings go strictly to <code>stderr</code>).</li>
      </ul>
    </td>
  </tr>
</table>

---

## Known Limits (Read Before Testing)

> [!WARNING]
> Review these documented limits before filing issues or deploying `mh` in automated pipelines.

| # | Scope | Current Limit |
| :---: | :--- | :--- |
| **1** | **Site Coverage** | **YouTube only** currently (other sites arrive once the plugin contract stabilizes). |
| **2** | **JS Decipher & SABR** | **SABR is not supported yet** (`SabrRequired`). **Player-JS deciphering is off by default**: current YouTube `player_es6` obfuscation breaks regex-based extraction, so QuickJS deciphering is opt-in (`--features js-decipher`) and experimental. Default builds rely on JS-less InnerTube clients (`VISIONOS`, `IOS_PRODUCER`, `TVHTML5`) and return a typed `DecipherRequired` error on cipher-only formats. |
| **3** | **PO-Token Generation** | **No built-in PO-token generator**: on heavily flagged datacenter/VPN IPs, YouTube may require a Proof-of-Origin token (`PoTokenRequired`). `mh` ships a pluggable `PoTokenProvider` (static `--po-token` and `bgutil`-compatible HTTP provider) with bgutil-compatible context bindings (`Player` bound to `video_id`, `Gvs` bound to `visitorData`); a real provider is still required on flagged IPs. |
| **4** | **Restricted Content** | **Age-restricted / private / members-only videos** require cookies (`--cookies cookies.txt` or `--cookies-from-browser chrome|edge|brave|firefox[:profile]`, used only on cookie-capable clients). |
| **5** | **Live & Encrypted HLS** | **Live HLS is recorded continuously** for single media playlists: `mh` polls the playlist, appends newly published segments in order (deduplicated by media sequence), and finalizes on `#EXT-X-ENDLIST`, Ctrl-C, or `--live-duration <SECS>`; live streams with demuxed audio renditions are not supported yet. `#EXT-X-KEY:METHOD=AES-128` streams are decrypted natively; `SAMPLE-AES`/other methods return a typed `Unavailable` error. |
| **6** | **Adaptive Muxing** | **`ffmpeg` required in `PATH`** for MKV output and transcode/clip/embed extras; **WebM video + WebM audio (with `Duration`, `Cues`, and `SeekHead`) and MP4/M4A video + audio (including fragmented DASH `moof`/`trun` streams) copy-merge natively in Rust** (`mh-mux` crate, no `ffmpeg`; automatic fallback to `ffmpeg` for encrypted streams or laced WebM). Progressive and audio-only streams work without `ffmpeg`. |
| **7** | **Frozen Components** | **Desktop Launcher GUI & WASM plugin host are frozen** until Phase 1 exit gates are re-verified on a fresh harsh test. |

---

## Install per OS

> [!TIP]
> **Want an AI assistant to install and verify `mh` for you?** Paste [`AI_INSTALL_PROMPT.md`](AI_INSTALL_PROMPT.md) into Claude, ChatGPT, Gemini, or Cursor.

**Prerequisites**
- **`ffmpeg`** in `PATH` (for muxing adaptive video + audio).
- **Building from source**: Rust toolchain `>= 1.75` (`rustup`) + `git`.

<details open>
<summary><strong>🪟 Windows (PowerShell)</strong></summary>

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

</details>

<details open>
<summary><strong>🐧 Linux (Ubuntu / Debian / Arch / Fedora)</strong></summary>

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

</details>

<details>
<summary><strong>🍎 macOS (Apple Silicon &amp; Intel)</strong></summary>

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

</details>

<details>
<summary><strong>🤖 Android (Termux)</strong></summary>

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

</details>

---

## Quickstart

### Inspect, Search & Browse

```bash
# List installed plugins (3.5 ms p50 cold start, zero network)
mh plugins list

# Inspect video metadata, subtitle counts, chapters, and formats (accepts bare IDs too)
mh info "dQw4w9WgXcQ"
mh info --json "https://www.youtube.com/watch?v=dQw4w9WgXcQ"
mh formats "https://www.youtube.com/watch?v=dQw4w9WgXcQ"

# Search YouTube (Arabic, Franco, English, typos)
mh search "الوايلي" --limit 5
mh search "El Waili" --limit 10 --json

# Browse a channel or playlist
mh browse "https://www.youtube.com/@BlenderFoundation" --limit 10
```

### Download, Format Selection, Subtitles & Automatic Resume

Available presets: `best` · `progressive` · `audio` · `1080p` · `720p` · `360p` · or explicit `-f <id>` / `-f <vid>+<aid>`

```bash
# Download with presets or explicit format IDs
mh download "https://www.youtube.com/watch?v=dQw4w9WgXcQ" 1080p -o downloads
mh download "https://www.youtube.com/watch?v=dQw4w9WgXcQ" -f "137+140" -o downloads
mh download "dQw4w9WgXcQ" audio --json -o downloads

# Download with manual + auto-translated subtitles (VTT or SRT)
mh download "https://www.youtube.com/watch?v=dQw4w9WgXcQ" 720p \
  --write-subs --write-auto-subs --sub-langs en,ar --sub-format srt -o downloads

# Choose container/audio codec, cut an exact clip, or search in Arabic/Egypt locale
mh download dQw4w9WgXcQ 360p --merge-format mp4
mh download dQw4w9WgXcQ 720p --download-sections "*00:10-00:25" -o downloads
mh download dQw4w9WgXcQ audio --audio-codec mp3 -o downloads
mh --hl ar --gl EG search "الوايلي" --limit 5

# Beta: batch file, weak-PC mode, self-update
mh download --batch-file urls.txt 720p --ignore-errors -o downloads
mh download dQw4w9WgXcQ 720p --weak-pc -o downloads
mh update --check-only
mh update --apply

# Interrupted downloads resume automatically from .part + .part.meta (disable with --no-resume)
mh download "https://www.youtube.com/watch?v=dQw4w9WgXcQ" 1080p -j 4 -o downloads

# yt-dlp-style selectors, sort, templates, automate/inspect modes
mh download dQw4w9WgXcQ -f "bestvideo[height<=720]+bestaudio/best" -S res,fps -o downloads
mh download dQw4w9WgXcQ -o "clips/%(uploader)s/%(title)s [%(id)s].%(ext)s"
mh download dQw4w9WgXcQ --simulate --print "%(id)s | %(title)s | %(duration_string)s" -f 251
mh download dQw4w9WgXcQ audio --write-info-json --write-thumbnail --write-description --restrict-filenames -o downloads

# Search filters/sort + paginated limits; import cookies straight from a browser profile
mh search "lofi hip hop" --limit 30 --sort date --type video --duration long --features hd,subtitles
mh --cookies-from-browser chrome:Default download dQw4w9WgXcQ 1080p -o downloads
```

### Interactive Terminal UI (`mh-tui`)

`mh-tui` is a separate workspace binary (`ratatui` + `crossterm`, leaving `mh` unchanged at `9.31 MiB` Windows / `8.48 MiB` Linux) with a modern dark layered pill UI, skippable animated splash intro, full mouse + keyboard controls, native **HD Sixel** thumbnails (auto-detected on Windows Terminal / WezTerm / iTerm2 / foot with `Lanczos3` half-block fallback), and optional pure-Rust **Arabic glyph shaping + BiDi RTL** reordering.

```bash
# Run from source (or install with: cargo install --path apps/mh-tui)
cargo run --release -p mh-tui -- -o downloads

# Useful flags: skip splash intro, low-end PC mode, ASCII fallback, cookies, locale
mh-tui --no-intro -o downloads
mh-tui --weak-pc --ascii --cookies-from-browser firefox -o downloads
mh-tui --hl ar --gl EG -j 4 -o downloads
```

**Highlights & Controls**
- **5 tabs** (`1`–`5` / `Tab` / click): **Search/URL** · **Info** (with Views, Likes from `/next`, Upload Date & thumbnail) · **SQ (Setup Queue / Chain Install)** · **Queue** (animated shimmer progress bars) · **Settings**.
- **Search & editing:** `/` or click input box for queries, video URLs/IDs, or `@channel`/playlists; `[ Go ]`, `[Undo]` (`Ctrl-Z`), `[Redo]` (`Ctrl-Y`), `[Clear]` (`Ctrl-U`), `Ctrl-W` delete word, bracketed paste, `Up`/`Down` query history, and `[< Back]`/`[>]` navigation; live Arabic shaping while typing.
- **Filtering & pagination:** instant client-side `[s]ort` (`relevance`/`views`/`newest`/`duration` — preserves loaded pages and marked items), server-side `[u]p` upload-date filter (`hour`/`today`/`week`/`month`/`year`), configurable **`Search fetch count`** (`20`–`100`) in Settings, and **`[n] Load More Results`** continuation bar.
- **Chain Install (SQ):** mark videos (`Space`, click checkbox, or `a` for all) and press `Shift-D` / click **`[+SQ]`** to stage multiple videos and **multiple formats per video**, apply bulk presets, toggle per-item subtitles, reorder (`Shift-J`/`K`), inspect in Info, and press **`Enter` / `[> Start]`** to download **1-by-1** (default) or `2x`/`3x` parallel.
- **Thumbnails & Arabic:** toggle `Thumbnail quality` (`auto` / `sixel (HD)` / `halfblock` / `off`, `p` to hide/show preview pane) and `Arabic shaping / RTL` (default **on** on Windows) inside **5 Settings**. Press `?` for the full keybinding/mouse overlay, or `q` / `Ctrl-C` to quit.

---

## Honest Benchmarks — Alpha Progression

> [!NOTE]
> Measured on **18 Dec 2026 (Linux)**, same IP, no cookies, paced requests. Three different rubrics were used over the project's life — they are **not** interchangeable, so each is reported separately. Scores can dip between alphas when a rubric gets harder or search/info latency drifts; the progression table shows every published number, not just the best one.
>
> **Full Reports:** [`benchmarks/beta-gauntlet-v3-alpha3/REPORT.md`](benchmarks/beta-gauntlet-v3-alpha3/REPORT.md) · [`benchmarks/harsh-test-alpha3/REPORT.md`](benchmarks/harsh-test-alpha3/REPORT.md) · [`benchmarks/harsh-test-alpha3-oldprotocol/REPORT.md`](benchmarks/harsh-test-alpha3-oldprotocol/REPORT.md) · [`benchmarks/alpha4/REPORT.md`](benchmarks/alpha4/REPORT.md) · [`benchmarks/beta-final-gauntlet/REPORT.md`](benchmarks/beta-final-gauntlet/REPORT.md)

### Score Progression — Alpha.1 → Beta (Final Gauntlet 98/100)

| Rubric | Alpha.1 | Alpha.2 | Alpha.3 | `yt-dlp` no-JS | Beta (`v0.2.0-beta.2`) |
| :--- | ---: | ---: | ---: | ---: | :--- |
| Beta Final Gauntlet (newest rubric) | — | — | — | — | **98** *(zero hard fails)* |
| Beta-Gauntlet v3 (hardest: live, PO/cookies, playlists/batch, embed, hostile) | — | 73 | **82** | 78 *(79 vs Alpha.2)* | not re-run |
| Alpha Harsh Rubric | 82 | **89** | 88 | 86 *(+Deno 83)* | not re-run |
| Original Harsh Protocol (trend only: `44 → 78 → 85 → 84`) | 85 | — | 84 | 70 *(~76 +Deno)* | not re-run |

Zero hard fails for `mh` in every Alpha.3 run and in the Beta Final Gauntlet (no silent corruption, no stdout pollution, no panic, no hang, no path traversal). Alpha.3 beats `yt-dlp` no-JS on all three Alpha rubrics. The Alpha.4 candidate's full three-harness rerun was aborted on a rate-limited network (ASR timedtext HTTP 429, info p50 gate not met in that environment), so Alpha.3 remains the last verified score on the older rubrics; Beta was scored on the new **Beta Final Gauntlet** rubric (daily 23/25, technical 25/25, advanced 25/25, performance 15/15, vs yt-dlp 10/10; gate ≥88, zero hard fails; measured at `cbdfc16` with 93/93 pre-run tests). The rubrics are **not** interchangeable. Post-`cbdfc16` architectural fixes and the `mh-tui` frontend bring the default test suite to 226 passing on Linux (228 on Windows; 234 with `--features js-decipher`); the live gauntlet was not re-run on the current tree, so the historical 98/100 score applies strictly to `cbdfc16`.

### Alpha Harsh Rubric Detail (Alpha.1 Run) — `mh` Alpha.1 **82** vs `yt-dlp` no-JS **86** / +Deno **83**

| Category | Weight | `mh` Alpha.1 | `yt-dlp` no-JS | `yt-dlp` +Deno |
| :--- | ---: | ---: | ---: | ---: |
| Core extraction | 22 | 19 | **21** | **21** |
| Subtitles & chapters | 12 | 7 | **12** | **12** |
| Download & resume | 16 | **15** | **15** | **15** |
| HLS | 10 | **8** | **8** | **8** |
| Search | 10 | 8 | **9** | **9** |
| Performance | 12 | **10** | 5 | 4 |
| Concurrency / soak / hostile | 10 | **9** | 8 | 7 |
| Cross-platform | 8 | 6 | **8** | 7 |
| **Total** | **100** | **82** | **86** | **83** |

Alpha.2 improved this rubric to **89** and Alpha.3 scored **88** (search overlap and info latency drifted slightly; see the Alpha.3 report linked above).

### Old Protocol (For Trend Only) — `mh` Alpha.1 **85** (`44 → 78 → 85`) vs `yt-dlp` **70** / `~76` +Deno

| Category | Weight | `mh` Phase 0 | `mh` Steps 1+2 | `mh` Alpha.1 | `yt-dlp` no-JS |
| :--- | ---: | ---: | ---: | ---: | ---: |
| Core VOD correctness | 30 | 5 | 20 | **26** | 25 |
| Edge archetypes | 15 | 3 | 12 | **13** | 12 |
| Search | 15 | 12 | 12 | **13** | 11 |
| Performance | 20 | 16 | 17 | 16 | 8 |
| Robustness | 20 | 8 | 17 | **17** | 14 |
| **Total** | **100** | **44** | **78** | **85** | **70** *(~76 +Deno)* |

### Verified Highlights & Beta Status

<table>
  <tr>
    <td width="50%" valign="top">
      <h4>✅ Verified Highlights (Alpha.1–Alpha.3)</h4>
      <ul>
        <li><strong>Speed &amp; footprint:</strong> Cold start <strong><code>3.5 ms</code> p50</strong> (<code>2 ms</code> min) vs <code>954 ms</code>; info latency <strong><code>1.58 s</code> p50</strong> (alpha) / <strong><code>1.83 s</code> p50</strong> (old protocol) vs <code>yt-dlp</code> <code>4.86 s</code>; offline fast-fail <strong><code>0.21 s</code></strong>; current default Linux x86_64 release binary is <strong><code>8.48 MiB</code></strong> (<code>8,890,416 B</code>, without QuickJS).</li>
        <li><strong>Downloads:</strong> 360p + subtitles valid <code>11.8 MB</code> MKV + <code>en.vtt</code>; byte-gated resume kill → exact <code>84,319,649 B</code> valid 1080p (<code>h264+opus</code>).</li>
      </ul>
    </td>
    <td width="50%" valign="top">
      <h4>🎯 Closed in Alpha.2–Beta</h4>
      <ul>
        <li><strong>Alpha.2:</strong> ~155 YouTube <code>tlang</code> ASR auto-translations, structured <code>/youtubei/v1/next</code> chapters (35/35 and 7/7 verified) + emoji-safe description fallback, multi-audio &amp; DRC format IDs with explicit <code>-f</code> selection, end-to-end <code>mh-dl</code> cookie isolation, HLS fMP4 + <code>#EXT-X-KEY</code> handling, sibling resume skip.</li>
        <li><strong>Alpha.3:</strong> playlist/channel batch downloads with <code>--playlist-items</code>, ignore-errors and archive skip; subtitle/chapter embedding (ffprobe-verified MKV); <code>--audio-lang</code> dub selection; pluggable PO-token provider (static + <code>bgutil</code> HTTP); clean typed <code>DiskLimit</code> error instead of a SIGXFSZ kill at file-size limits.</li>
        <li><strong>Beta (<code>v0.2.0-beta.2</code>):</strong> batch-file downloads, signed self-update with <code>.old</code> rollback, friendly errors, <code>--weak-pc</code> low-memory mode, hot-updatable YouTube client matrix, and the Alpha.4 hardening set: dash-leading video IDs, explicit ASR-drop warnings in JSON/stderr, lazy progressive-format probe with a clear error when no true progressive stream exists, per-second progress log with ETA on stderr, adaptive range-download concurrency with resume-from-offset retries, and P0 hardening (<code>--merge-format</code>, <code>--audio-codec</code>, <code>--download-sections</code>, <code>--hl/--gl</code>, 403/410 URL refresh, dynamic chunk planning, subtitle hardening).</li>
        <li><strong>Post-beta.2 reliability hardening (on <code>main</code>):</strong> content-keyed <code>.part.meta</code> v3 resume (survives 403/410 refresh and CDN host rotation), <code>sync_data()</code> before bitmap commit, single-stream byte-offset retry parity, unified <code>NetClient::stream_get</code> streaming policy (initial-URL SSRF check, subtitle cookie scoping, bounded bodies), and redacted URL logging.</li>
      </ul>
    </td>
  </tr>
</table>

---

## Architecture

```mermaid
flowchart TB
    subgraph Apps["Frontends"]
        CLI["mh-cli<br/>Fast CLI frontend"]
        TUI["mh-tui<br/>Interactive ratatui TUI"]
        LAUNCHER["mh-launcher<br/>TOML manifest scanner + process launcher"]
    end

    subgraph Engine["Core Engine & Contracts"]
        CORE["mh-core<br/>O(1) DomainRouter · Registry · Selector · M3U8 HLS Parser"]
        TYPES["mh-types<br/>SitePlugin · HostServices · PluginError · Subtitles · Chapters"]
    end

    subgraph Runtime["Plugins, Downloader & Transport"]
        YT["mh-plugin-youtube<br/>2026 InnerTube matrix · HLS expansion · Captions · Chapters · Search"]
        DL["mh-dl<br/>Content-keyed .part resume · Content-Range check · HLS · Subs · Atomic ffmpeg mux"]
        NET["mh-net<br/>reqwest + rustls · Validated streaming policy (SSRF/cookies) · Redacted logs"]
        CACHE["mh-cache<br/>Disk KV cache with SHA-256 keys & TTL"]
    end

    CLI --> CORE
    CLI --> DL
    TUI --> CORE
    TUI --> DL
    LAUNCHER --> TYPES
    CORE --> YT
    CORE --> NET
    NET --> CACHE
    YT --> CORE
    YT --> TYPES
    DL --> NET
    DL --> CORE

    classDef app fill:#0f172a,stroke:#38bdf8,stroke-width:2px,color:#f8fafc
    classDef core fill:#1e293b,stroke:#22c55e,stroke-width:2px,color:#f8fafc
    classDef plugin fill:#1e293b,stroke:#f59e0b,stroke-width:2px,color:#f8fafc
    classDef infra fill:#0f172a,stroke:#a855f7,stroke-width:2px,color:#f8fafc

    class CLI,TUI,LAUNCHER app
    class CORE,TYPES core
    class YT,DL plugin
    class NET,CACHE infra
```

| Crate | Responsibility |
| :--- | :--- |
| `mh-cli` | Fast CLI frontend (`info`, `formats`, `download`, `search`, `browse`, `plugins`) |
| `mh-tui` | Modern interactive TUI (`ratatui` + `crossterm`) with splash intro, HD Sixel/halfblock thumbnails, Arabic shaping/BiDi, SQ chain-install, live shimmer queue, mouse & keyboard controls |
| `mh-launcher` | TOML manifest scanner + process launcher |
| `mh-core` | O(1) DomainRouter + URL normalization · Registry · Selector · M3U8 HLS Parser |
| `mh-types` | SitePlugin · HostServices · PluginError · Subtitles · Chapters |
| `mh-plugin-youtube` | 2026 InnerTube matrix · Parallel HLS + `/next` chapters · Captions · Search |
| `mh-dl` | Content-keyed `.part` v3 resume · `sync_data` before bitmap commit · Content-Range check · HLS fMP4/`#EXT-X-BYTERANGE`/live · Subs · Atomic `ffmpeg` + native mux |
| `mh-mux` | Pure-Rust zero-dependency WebM (EBML w/ `Duration`, `Cues`, `SeekHead`) &amp; MP4/fMP4 (`moof`/`trun` → faststart ISO-BMFF) copy-merger with automatic `ffmpeg` fallback |
| `mh-net` | `reqwest` + `rustls` + `SSL_CERT_FILE` · Validated streaming policy (`stream_get`: SSRF + cookie scoping + bounded bodies) · Redacted URL logs · Capped `Retry-After` |
| `mh-cache` | Disk KV cache with SHA-256 keys & TTL |

---

## AI Agent Support

<table>
  <tr>
    <td width="50%" valign="top">
      <h3>🤖 <a href="AI_INSTALL_PROMPT.md"><code>AI_INSTALL_PROMPT.md</code></a></h3>
      <p>Paste into any AI assistant to install and verify <code>mh</code> on your machine step by step.</p>
    </td>
    <td width="50%" valign="top">
      <h3>🧩 <a href="skills/mediahub-cli/SKILL.md"><code>skills/mediahub-cli/SKILL.md</code></a></h3>
      <p>Agent skill specification for operating <code>mh</code> programmatically (<code>--json</code> schemas, format selection, subtitles, HLS, and error handling).</p>
    </td>
  </tr>
</table>

---

## License

Licensed under the **MIT License** — see [LICENSE](LICENSE).

<div align="center">

<!-- Animated Wave Footer -->
<img src="https://capsule-render.vercel.app/api?type=waving&amp;color=0:0ea5e9,50:1e293b,100:0f172a&amp;height=120&amp;section=footer&amp;animation=fadeIn" alt="MediaHub-RS Footer" width="100%" />

</div>
