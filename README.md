<div align="center">

<!-- Animated Wave Header -->
<img src="https://capsule-render.vercel.app/api?type=waving&amp;color=0:0f172a,50:1e293b,100:0ea5e9&amp;height=210&amp;section=header&amp;text=MediaHub-RS&amp;fontSize=64&amp;fontColor=ffffff&amp;animation=fadeIn&amp;fontAlignY=38&amp;desc=Fast%2C%20plugin-based%20media%20engine%20and%20CLI%20written%20in%20Rust&amp;descAlignY=58&amp;descSize=18" alt="MediaHub-RS" width="100%" />

<!-- Animated Typing Subtitle -->
<a href="https://github.com/MarwanMohsenAhmed/mediahub-rs">
  <img src="https://readme-typing-svg.demolab.com?font=JetBrains+Mono&amp;weight=600&amp;size=19&amp;duration=2600&amp;pause=900&amp;color=0EA5E9&amp;center=true&amp;vCenter=true&amp;width=780&amp;lines=2ms+cold+start.+11.5+MB+RAM.+Zero+Python.;One+tiny+typed+core.+One+plugin+per+site.;Direct-URL+InnerTube+extraction+with+full+provenance.;Benchmarked+head-to-head+against+yt-dlp+%E2%80%94+wins+and+limits+public.;Built+for+weak+PCs+and+automation+first." alt="MediaHub-RS typing animation" />
</a>

<br />

<!-- Status & Benchmark Badges -->
<p>
  <a href="https://github.com/MarwanMohsenAhmed/mediahub-rs/actions/workflows/ci.yml">
    <img src="https://img.shields.io/github/actions/workflow/status/MarwanMohsenAhmed/mediahub-rs/ci.yml?style=for-the-badge&amp;logo=githubactions&amp;logoColor=white&amp;label=CI%20Win%20%2B%20Linux" alt="CI Status" />
  </a>
  <img src="https://img.shields.io/badge/Release-Alpha%20v0.1-f59e0b?style=for-the-badge&amp;logo=rocket&amp;logoColor=white" alt="Alpha v0.1" />
  <img src="https://img.shields.io/badge/Harsh%20Test-82%2F100%20vs%20yt--dlp%2086-f59e0b?style=for-the-badge&amp;logo=speedtest&amp;logoColor=white" alt="Harsh Test Score" />
  <img src="https://img.shields.io/badge/Cold%20Start-2ms%20p50-22c55e?style=for-the-badge&amp;logo=lightning&amp;logoColor=white" alt="Cold Start 2ms" />
  <img src="https://img.shields.io/badge/Peak%20RAM-11.5%20MB-0ea5e9?style=for-the-badge&amp;logo=databricks&amp;logoColor=white" alt="Peak RAM 11.5 MB" />
</p>

<!-- Stack & Quality Badges -->
<p>
  <img src="https://img.shields.io/badge/Rust-Edition%202021-orange?style=for-the-badge&amp;logo=rust&amp;logoColor=white" alt="Rust Edition 2021" />
  <img src="https://img.shields.io/badge/Async-Tokio-000000?style=for-the-badge&amp;logo=tokio&amp;logoColor=white" alt="Tokio" />
  <img src="https://img.shields.io/badge/TLS-Rustls%20(No%20OpenSSL)-22c55e?style=for-the-badge&amp;logo=letsencrypt&amp;logoColor=white" alt="Rustls" />
  <img src="https://img.shields.io/badge/Tests-32%2F32%20Passing-22c55e?style=for-the-badge&amp;logo=checkmarx&amp;logoColor=white" alt="32/32 Tests Passing" />
  <img src="https://img.shields.io/badge/License-MIT-a855f7?style=for-the-badge&amp;logo=opensourceinitiative&amp;logoColor=white" alt="MIT License" />
</p>

<!-- Quick-Jump Navigation -->
<p>
  <a href="#what-works-in-alpha"><strong>What Works</strong></a> &nbsp;·&nbsp;
  <a href="#known-limits-read-before-testing"><strong>Known Limits</strong></a> &nbsp;·&nbsp;
  <a href="#install-per-os"><strong>Install</strong></a> &nbsp;·&nbsp;
  <a href="#quickstart"><strong>Quickstart</strong></a> &nbsp;·&nbsp;
  <a href="#honest-benchmarks-82100-alpha-harsh-test"><strong>Benchmarks (82/100)</strong></a> &nbsp;·&nbsp;
  <a href="#architecture"><strong>Architecture</strong></a> &nbsp;·&nbsp;
  <a href="AI_INSTALL_PROMPT.md"><strong>AI Install Prompt</strong></a> &nbsp;·&nbsp;
  <a href="skills/mediahub-cli/SKILL.md"><strong>Agent Skill</strong></a>
</p>

</div>

---

**MediaHub-RS (`mh`)** is an open-source (MIT), plugin-based media extraction engine and CLI written in Rust—built around a tiny strongly typed core (`mh-core` + `mh-types`) and one clean plugin per site.

<div align="center">

| Cold Start | Peak RAM | Release Binary | Harsh Test Score | Test Suite |
| :---: | :---: | :---: | :---: | :---: |
| **`~2 ms`** | **`~11.5 MB`** | **`~5.2 MB`** | **`82 / 100`** | **`32 / 32`** |
| `p50` · zero network | zero Python runtime | single binary · `rustls` | vs `yt-dlp` 86 / +Deno 83 | passing · zero hard fails |

</div>

> [!IMPORTANT]
> **First Public Alpha:** This release is built for community testing and bug hunting. Core YouTube extraction, search, subtitles, chapters, HLS expansion, and resumable downloads work fast and cleanly—with clear, documented limits below.

---

## What Works in Alpha

<table>
  <tr>
    <td width="50%" valign="top">
      <h3>⚡ Native Rust CLI (<code>mh</code>)</h3>
      <ul>
        <li><code>~2 ms</code> cold start, <code>~11.5 MB</code> peak RAM, and a <code>~5.2 MB</code> single release binary.</li>
        <li>Zero Python runtime and zero OpenSSL dependency (<code>rustls</code>).</li>
        <li>Clean <code>--json</code> output on <code>stdout</code> with all logs and warnings routed strictly to <code>stderr</code>.</li>
      </ul>
    </td>
    <td width="50%" valign="top">
      <h3>📺 YouTube InnerTube (<code>mh-plugin-youtube</code>)</h3>
      <ul>
        <li>2026 JS-less client fallback matrix (<code>VISIONOS</code> → <code>IOS_PRODUCER</code> → <code>TV_SAMSUNG</code> → <code>ANDROID_VR</code> → <code>WEB</code>) with per-format client provenance.</li>
        <li>Client-scoped cookie isolation: cookie-free native profiles (<code>VISIONOS</code>, <code>IOS_PRODUCER</code>, <code>ANDROID_VR</code>) never leak browser auth cookies.</li>
        <li>Anonymous <code>visitorData</code> session bootstrap, 6-hour disk TTL caching, and automatic re-bootstrap on <code>PoTokenRequired</code>.</li>
        <li>Structured error taxonomy (<code>age-restricted</code>, <code>not found</code>, <code>geo-restricted</code>, <code>PO token required</code>, <code>live stream offline</code>, <code>network error</code>) with offline fast-fail (<code>~0.41 s</code>).</li>
      </ul>
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <h3>🛡️ Hardened Resumable Downloader (<code>mh-dl</code>)</h3>
      <ul>
        <li>1 MiB positioned byte-range chunks written directly to <code>.part</code> with atomic <code>.part.meta</code> chunk bitmaps (survives <code>SIGINT</code>/<code>SIGKILL</code> and transient 5xx/429 errors without wiping progress).</li>
        <li>Per-chunk retries with backoff and strict HTTP <code>206</code> <code>Content-Range</code> offset/length validation.</li>
        <li>Non-zero size + container magic-byte integrity gate before commit, plus atomic <code>ffmpeg -c copy</code> muxing via temp file + rename.</li>
      </ul>
    </td>
    <td width="50%" valign="top">
      <h3>💬 Subtitles &amp; Chapters</h3>
      <ul>
        <li>Extracts manual and auto-generated (ASR) <code>captionTracks</code> into <code>mh info --json</code>.</li>
        <li>Downloads subtitles alongside media with <code>--write-subs</code>, <code>--write-auto-subs</code>, <code>--sub-langs en,ar</code> (or <code>all</code>), and <code>--sub-format vtt|srt</code> (native WebVTT → SRT converter).</li>
        <li>Extracts timed chapters from video descriptions into <code>mh info --json</code>.</li>
      </ul>
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <h3>📡 Core M3U8 Parser &amp; HLS (<code>mh-core</code> + <code>mh-dl</code>)</h3>
      <ul>
        <li>Reusable RFC 8216 master + media M3U8 parser in <code>mh-core</code>.</li>
        <li>Automatically expands YouTube <code>hlsManifestUrl</code> into individual selectable HLS video/audio <code>MediaFormat</code>s with YouTube itags.</li>
        <li>Streaming fragment downloader (<code>tokio::io::copy</code>) with per-fragment retries and guaranteed <code>.frag.*</code> cleanup.</li>
      </ul>
    </td>
    <td width="50%" valign="top">
      <h3>🌍 Multilingual Search &amp; Browse</h3>
      <ul>
        <li><code>mh search</code> supports Arabic, Franco-Arabic, English, and typos.</li>
        <li><code>mh browse</code> handles channels and playlists with <code>--limit</code> and <code>--continuation</code> pagination.</li>
        <li>Clean <code>--json</code> output on <code>stdout</code> (all logs/warnings go strictly to <code>stderr</code>).</li>
      </ul>
    </td>
  </tr>
</table>

---

## Known Limits (Read Before Testing)

> [!WARNING]
> Review these documented Alpha boundaries before filing issues or deploying `mh` in automated pipelines.

| # | Scope | Current Alpha Limit |
| :---: | :--- | :--- |
| **1** | **Site Coverage** | **YouTube only** in Alpha (other sites arrive once the plugin contract stabilizes). |
| **2** | **JS Decipher & SABR** | **No JS signature decipherer or SABR yet**: videos/formats that only serve `signatureCipher` or SABR return a typed `DecipherRequired` / `SabrRequired` error rather than failing silently. |
| **3** | **PO-Token Generation** | **No built-in PO-token generator yet**: on heavily flagged datacenter/VPN IPs, YouTube may require a Proof-of-Origin token (`PoTokenRequired`). Pluggable `PoTokenProvider` (`bgutil`-compatible) is next on the Phase 1 roadmap. |
| **4** | **Restricted Content** | **Age-restricted / private / members-only videos** require Netscape cookies (`--cookies cookies.txt`, used only on cookie-capable clients). |
| **5** | **Live HLS Windows** | **Live HLS downloads finite playlist windows**: VOD HLS downloads completely; live streams download the currently advertised manifest segments rather than continuous indefinite DVR recording. |
| **6** | **Adaptive Muxing** | **`ffmpeg` required in `PATH`** for adaptive video+audio muxing (`best`, `1080p`, `720p`, etc.); progressive and audio-only streams work without `ffmpeg`. |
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
```

### Download, Subtitles & Automatic Resume

Available presets: `best` · `progressive` · `audio` · `1080p` · `720p` · `360p`

```bash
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

## Honest Benchmarks (`82/100` Alpha Harsh Test)

> [!NOTE]
> Measured on **18 Dec 2026 (Linux)**, same IP, no cookies, paced requests. Two different rubrics were used over the project's life — they are **not** interchangeable, so both are reported separately below.
>
> **Full Reports:** [`benchmarks/harsh-test-2026-12-18-alpha/REPORT.md`](benchmarks/harsh-test-2026-12-18-alpha/REPORT.md) · [`benchmarks/harsh-test-2026-12-18-alpha-oldprotocol/REPORT.md`](benchmarks/harsh-test-2026-12-18-alpha-oldprotocol/REPORT.md)

### Alpha Harsh Rubric (Current, Harsher) — `mh` **82** vs `yt-dlp` no-JS **86** / +Deno **83**

| Category | Weight | `mh` Alpha | `yt-dlp` no-JS | `yt-dlp` +Deno |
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

Zero hard fails for `mh` (no silent corruption, no stdout pollution, no panic, no hang, no path traversal). `yt-dlp` leads on ASR auto-translations (~160 languages), complete chapters, and cross-platform maturity; `mh` leads decisively on performance.

### Old Protocol (For Trend Only) — `mh` **85** (`44 → 78 → 85`) vs `yt-dlp` **70** / `~76` +Deno

| Category | Weight | `mh` Phase 0 | `mh` Steps 1+2 | `mh` Alpha | `yt-dlp` no-JS |
| :--- | ---: | ---: | ---: | ---: | ---: |
| Core VOD correctness | 30 | 5 | 20 | **26** | 25 |
| Edge archetypes | 15 | 3 | 12 | **13** | 12 |
| Search | 15 | 12 | 12 | **13** | 11 |
| Performance | 20 | 16 | 17 | 16 | 8 |
| Robustness | 20 | 8 | 17 | **17** | 14 |
| **Total** | **100** | **44** | **78** | **85** | **70** *(~76 +Deno)* |

### Verified Highlights & Honest Caveats

<table>
  <tr>
    <td width="50%" valign="top">
      <h4>✅ Verified Highlights</h4>
      <ul>
        <li><strong>Speed &amp; footprint:</strong> Cold start <strong><code>3.5 ms</code></strong> vs <code>954 ms</code>; info latency <strong><code>1.831 s</code> p50</strong> (old-protocol rerun; HLS expansion trades ~0.7 s for format recall 0.80–0.94) vs <code>yt-dlp</code> <code>4.860 s</code>; offline fast-fail <strong><code>0.21 s</code></strong>.</li>
        <li><strong>Downloads:</strong> 360p + subtitles valid <code>11.8 MB</code> MKV + <code>en.vtt</code>; byte-gated resume kill → exact <code>84,319,649 B</code> valid 1080p (<code>h264+opus</code>).</li>
      </ul>
    </td>
    <td width="50%" valign="top">
      <h4>⚠️ Known Gaps Behind the 82</h4>
      <ul>
        <li>ASR auto-translations missing (~160 languages in <code>yt-dlp</code> vs 1).</li>
        <li>Description-only chapters (0/35 on a long-course fixture).</li>
        <li>Multi-audio dubbed-format recall.</li>
        <li>Termux not yet device-tested; macOS binary unsigned.</li>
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
        LAUNCHER["mh-launcher<br/>TOML manifest scanner + process launcher"]
    end

    subgraph Engine["Core Engine & Contracts"]
        CORE["mh-core<br/>O(1) DomainRouter · Registry · Selector · M3U8 HLS Parser"]
        TYPES["mh-types<br/>SitePlugin · HostServices · PluginError · Subtitles · Chapters"]
    end

    subgraph Runtime["Plugins, Downloader & Transport"]
        YT["mh-plugin-youtube<br/>2026 InnerTube matrix · HLS expansion · Captions · Chapters · Search"]
        DL["mh-dl<br/>1 MiB .part resume · Content-Range check · HLS · Subs · Atomic ffmpeg mux"]
        NET["mh-net<br/>reqwest + rustls · Client-scoped cookies · Capped Retry-After"]
        CACHE["mh-cache<br/>Disk KV cache with SHA-256 keys & TTL"]
    end

    CLI --> CORE
    CLI --> DL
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

    class CLI,LAUNCHER app
    class CORE,TYPES core
    class YT,DL plugin
    class NET,CACHE infra
```

| Crate | Responsibility |
| :--- | :--- |
| `mh-cli` | Fast CLI frontend |
| `mh-launcher` | TOML manifest scanner + process launcher |
| `mh-core` | O(1) DomainRouter · Registry · Selector · M3U8 HLS Parser |
| `mh-types` | SitePlugin · HostServices · PluginError · Subtitles · Chapters |
| `mh-plugin-youtube` | 2026 InnerTube matrix · HLS expansion · Captions · Chapters · Search |
| `mh-dl` | 1 MiB `.part` resume · Content-Range check · HLS · Subs · Atomic `ffmpeg` mux |
| `mh-net` | `reqwest` + `rustls` · Client-scoped cookies · Capped `Retry-After` |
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
