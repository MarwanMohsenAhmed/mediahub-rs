<div align="center">

<!-- Animated wave header -->
<img src="https://capsule-render.vercel.app/api?type=waving&color=0:0f172a,50:1e293b,100:0ea5e9&height=190&section=header&text=MediaHub-RS&fontSize=64&fontColor=ffffff&animation=fadeIn&fontAlignY=38&desc=Fast%2C%20plugin-based%20media%20engine%20and%20CLI%20written%20in%20Rust&descAlignY=58&descSize=18" alt="MediaHub-RS" />

<!-- Animated typing subtitle -->
<a href="https://github.com/MarwanMohsenAhmed/mediahub-rs">
  <img src="https://readme-typing-svg.demolab.com?font=JetBrains+Mono&weight=600&size=20&duration=2600&pause=900&color=0EA5E9&center=true&vCenter=true&width=760&lines=2ms+cold+start.+11.5+MB+RAM.+Zero+Python.;One+tiny+typed+core.+One+plugin+per+site.;Direct-URL+InnerTube+extraction+with+full+provenance.;Benchmarked+brutally+against+yt-dlp+%E2%80%94+wins+and+failures+public.;Built+for+weak+PCs+first.;FUCK+YOU+PYTHON+%F0%9F%96%95" alt="MediaHub-RS typing animation" />
</a>

<!-- Status & stack badges -->
<p>
  <a href="https://github.com/MarwanMohsenAhmed/mediahub-rs/actions/workflows/ci.yml">
    <img src="https://img.shields.io/github/actions/workflow/status/MarwanMohsenAhmed/mediahub-rs/ci.yml?style=for-the-badge&logo=githubactions&logoColor=white&label=CI%20Win%20%2B%20Linux" alt="CI Status" />
  </a>
  <img src="https://img.shields.io/badge/Phase-1%20Steps%201%2B2-22c55e?style=for-the-badge&logo=rocket&logoColor=white" alt="Phase 0" />
  <img src="https://img.shields.io/badge/Harsh%20Test-78%2F100%20vs%20yt--dlp%2070-22c55e?style=for-the-badge&logo=speedtest&logoColor=white" alt="Harsh Test Score" />
  <img src="https://img.shields.io/badge/Cold%20Start-2ms%20p50-22c55e?style=for-the-badge&logo=lightning&logoColor=white" alt="Cold Start 2ms" />
  <img src="https://img.shields.io/badge/Peak%20RAM-11.5%20MB-0ea5e9?style=for-the-badge&logo=databricks&logoColor=white" alt="Peak RAM 11.5 MB" />
</p>

<p>
  <img src="https://img.shields.io/badge/Rust-Edition%202021-orange?style=for-the-badge&logo=rust&logoColor=white" alt="Rust" />
  <img src="https://img.shields.io/badge/Async-Tokio-000000?style=for-the-badge&logo=tokio&logoColor=white" alt="Tokio" />
  <img src="https://img.shields.io/badge/TLS-Rustls%20(No%20OpenSSL)-22c55e?style=for-the-badge" alt="Rustls" />
  <img src="https://img.shields.io/badge/Binary-5.00%20MB-3b82f6?style=for-the-badge" alt="Binary Size" />
  <img src="https://img.shields.io/badge/License-MIT-a855f7?style=for-the-badge" alt="MIT License" />
</p>

<p>
  <a href="#-harsh-head-to-head-vs-yt-dlp"><strong>Benchmarks</strong></a> ·
  <a href="#-architecture"><strong>Architecture</strong></a> ·
  <a href="#-current-status-phase-0"><strong>Phase 0 Status</strong></a> ·
  <a href="#-phase-1-roadmap"><strong>Phase 1 Roadmap</strong></a> ·
  <a href="#-quickstart"><strong>Quickstart</strong></a>
</p>

</div>

**MediaHub-RS** is an open-source (MIT), plugin-based media extraction engine and CLI written in Rust—designed as a tiny, strongly typed core plus one plugin per site, paving the way for a lightweight desktop launcher and small per-site apps.

> **Performance is the product. Honesty is the engineering bar.**
> Native startup in `2 ms`, `11.5 MB` peak RAM, `O(1)` domain routing, and zero Python/GC overhead—paired with an unforgiving head-to-head benchmark suite against `yt-dlp` where every failure is published in the open.

---

## 🎯 Project Goal

- **Beat web UIs and script-based extractors on raw speed and footprint**: single native binary (`5.00 MB`), millisecond cold start, low memory, weak-PC friendly.
- **Modular by design, not a monolith**: tiny typed core (`mh-core` + `mh-types`) + first-party plugins as static Rust crates (`mh-plugin-youtube`), with third-party sandboxed WASM plugins planned for Phase 2.
- **Clean-room Rust YouTube architecture**: reimplements proven InnerTube extraction theory (client matrix, playability fallback cascade, format provenance, defensive JSON walking) directly in Rust—never embedding or forking Python.
- **Pluggable seams for the arms race**: JS deciphering, PO-token providers, and SABR live behind typed error variants and trait seams rather than polluting the fast path.

---

## 🏗️ Architecture

```mermaid
flowchart TB
    CLI["mh-cli (454 LOC)<br/>Fast CLI frontend"] --> CORE["mh-core (554 LOC)<br/>O(1) DomainRouter · PluginRegistry · Dispatcher · FormatSelector"]
    CLI --> DL["mh-dl (708 LOC)<br/>.part resume · byte ranges · progress · ffmpeg mux"]
    LAUNCHER["mh-launcher (224 LOC)<br/>TOML manifest scanner + process launcher"] --> TYPES["mh-types (467 LOC)<br/>SitePlugin · HostServices · PluginError · Provenance"]
    CORE --> YT["mh-plugin-youtube (1,339 LOC)<br/>InnerTube matrix · search · browse · defensive JSON"]
    CORE --> NET["mh-net (427 LOC)<br/>reqwest + rustls · Netscape cookies · retry/backoff"]
    NET --> CACHE["mh-cache (237 LOC)<br/>Disk KV cache with SHA-256 keys & TTL"]
    YT --> TYPES
    DL --> NET
    DL --> CORE
```

<details>
<summary><strong>📦 Workspace Breakdown (8 crates · 4,410 LOC total)</strong></summary>

| Crate / App | LOC | Role | Highlights |
|---|---:|---|---|
| `crates/mh-types` | 467 | Plugin contract | `SitePlugin` + `HostServices` traits, typed `PluginError`, `FormatProvenance`, manifests |
| `crates/mh-cache` | 237 | Disk KV cache | SHA-256 filenames, per-entry TTL, atomic replace, corruption recovery |
| `crates/mh-net` | 427 | Networking | `reqwest` + `rustls` (no OpenSSL), Netscape `cookies.txt`, exponential backoff |
| `crates/mh-core` | 554 | Core engine | `O(1)` domain router, plugin registry, format selection presets (`best`, `360p`, `1080p`, `audio`) |
| `crates/mh-dl` | 708 | Downloader | Concurrent byte ranges, `.part` resume path, progress channel, `ffmpeg -c copy` mux |
| `plugins/mh-plugin-youtube` | 1,339 | YouTube plugin | InnerTube client matrix, playability classifier, search + browse continuation pagination |
| `apps/mh-cli` | 454 | `mh` CLI | `info` · `formats` · `search` · `browse` · `download` · `plugins list` |
| `apps/mh-launcher` | 224 | Launcher core | TOML manifest scan/list/launch + built-in plugin listing |

</details>

---

## 🔥 Harsh Head-to-Head vs `yt-dlp`

<div align="center">
  <img src="https://readme-typing-svg.demolab.com?font=JetBrains+Mono&weight=700&size=16&duration=3000&pause=1200&color=F59E0B&center=true&vCenter=true&width=760&lines=Phase+1+rerun%3A+mh+78+vs+yt-dlp+70.+Speed%2C+RAM%2C+search+%26+resume+fixed.;No+cherry-picking.+Interleaved+A%2FB%2FC.+Same+IP.+No+cookies.+111+requests." alt="Benchmark Verdict Ticker" />
</div>

Tested **18 Dec 2026 (Linux)** · Arms: `mh` (`c7c5312`, release) · `yt-dlp 2026.11.23` (no-JS) · `yt-dlp + Deno 2.9.9` (correctness arm only). Interleaved A/B/C per URL, `2.5 s` pacing, `~115` metadata requests, no cookies.

### 🏆 Weighted Scoreboard (100-Point Protocol)

| Arm | Overall Score | Visual Bar | Status |
|---|---:|---|---|
| **`mh` (Phase 1 Steps 1+2)** | **78 / 100** | `🟩🟩🟩🟩🟩🟩🟩🟨⬜⬜` **`78%`** | ⚡ Fastest engine · ✅ 8/8 archetypes, resume proven (was 44) |
| **`yt-dlp` (no-JS)** | **70 / 100** | `🟩🟩🟩🟩🟩🟩🟩⬜⬜⬜` **`70%`** | ✅ Strong correctness · 🐢 Slow cold start & high RAM |
| **`yt-dlp + Deno 2.9.9`** | **~76 / 100** *(extrapolated)* | `🟩🟩🟩🟩🟩🟩🟩🟨⬜⬜` **`~76%`** | ✅ Best correctness (`8/9` archetypes) · 🐢 Heaviest |

```mermaid
xychart-beta
    title "Category Scores: mh (Phase 1 rerun) vs yt-dlp (no-JS)"
    x-axis ["VOD Core (30)", "Edge Cases (15)", "Search (15)", "Perf (20)", "Robustness (20)"]
    y-axis "Score" 0 --> 30
    bar [20, 12, 12, 17, 17]
    bar [25, 12, 11, 8, 14]
```

> 🟦 **Bar 1:** `mh` Phase 1 rerun (`78/100`, was `44/100`) · 🟧 **Bar 2:** `yt-dlp` no-JS (`70/100`)

### ✅ Where `mh` Won

| Category / Metric | `mh` (Phase 0) | `yt-dlp` (no-JS) | Delta | Result |
|---|---:|---:|---:|:---:|
| **Cold start p50 / p95** (`×20 --version`) | **`2 ms / 3 ms`** | `933 ms / 952 ms` | **~466× faster** | 🟢 **WIN** |
| **Peak RAM (`info`)** | **`11.5 MB`** | `70.0 MB` | **~6.1× lower** | 🟢 **WIN** |
| **Peak RAM (`--version`)** | **`11.5 MB`** | `51.8 MB` | **~4.5× lower** | 🟢 **WIN** |
| **Info latency (on success, standard)** | **`0.74–0.88 s`** | `6.62 s` | **~7× faster** | 🟢 **WIN** |
| **Search speed (9 queries, AR/Franco/typos)** | **`1.47–1.85 s`** | `3.54–4.07 s` | **~2.2× faster** | 🟢 **WIN** |
| **Search quality** | **`7.0/10` overlap@10 · `0` dupes** | `0` dupes | Score **`12/15` vs `11/15`** | 🟢 **WIN** |
| **Performance category score** | **`16 / 20`** | `8 / 20` | **+8 pts** | 🟢 **WIN** |
| **Malformed URLs (8 inputs)** | **`8/8` rejected in `≤ 12 ms`, `0` panics** | `6/8` rejected in `1.9–7.4 s` | Zero panics | 🟢 **WIN** |

### ❌ Where `mh` Failed Hard in Phase 0 — ✅ Fixed in Phase 1 Steps 1+2 (rerun evidence)

| # | Severity | Failure | Observed Evidence |
|---:|:---:|---|---|
| **1** | 🔴 **CRITICAL** | **Silent 0-byte download corruption** | `mh download <url> 360p` (progressive `itag 18`) exits `0`, prints `"Saved:"`, writes **`0` bytes** (`2/2` repro: `2.15 s` & `1.45 s`). `yt-dlp` wrote valid `9,101,400` bytes (`av1 360p + opus`). |
| **2** | 🔴 **HIGH** | **Bot / PO-token enforcement** | **`1/9`** correctness archetypes and **`4/20`** perf info calls succeeded vs `yt-dlp` no-JS **`7/9`** and **`17/20`** (`yt-dlp+Deno` **`8/9`**). Stale client profiles + zero `visitorData`/session persistence. |
| **3** | 🟠 **HIGH** | **Resume unproven on kill/SIGINT** | Killing `1080p` download at `4 s` left **`0` `.part` files**; rerun took `45.63 s` full re-download (`84,319,649` bytes, valid `h264 1080p + opus` mux). |
| **4** | 🟡 **MEDIUM** | **Error misclassification + `--limit` bug** | Age-restricted (`Emn143O0H1Y`) mislabeled as PO-token; Short (`KUwRvvyc-n0`) & Kids (`XqZsoesa55w`) mislabeled `"not available"`; `--limit 10` ignored in `--json` mode (`19–20` cards returned). |

<details>
<summary><strong>📊 Full Archetype Correctness Matrix (Click to expand)</strong></summary>

| Archetype | Video ID | `mh` (Phase 0) | `yt-dlp` no-JS | `yt-dlp + Deno` | Notes |
|---|---|---:|---:|---:|---|
| Standard | `dQw4w9WgXcQ` | ✅ `0.88 s` (`27` fmts, `2160p`) | ✅ `6.62 s` (`48` fmts, `2160p`) | ✅ `10.74 s` (`49` fmts) | Itag recall `0.542`, maxH parity `2160p`, duration Δ `0 s` |
| 4K60 | `aqz-KE-bpKQ` | ❌ bot/PO `1.52 s` | ✅ `6.74 s` (`52` fmts) | ✅ `10.57 s` (`60` fmts) | Needs 2026 client matrix + `visitorData` |
| Topic | `dSUTw8uQTqI` | ❌ bot/PO `1.62 s` | ✅ `6.45 s` (`41` fmts) | ✅ `10.31 s` (`42` fmts) | Same |
| Short / Vertical | `KUwRvvyc-n0` | ❌ `"not available"` `0.61 s` | ✅ `9.44 s` (`17` fmts) | ✅ `14.24 s` (`43` fmts) | Aborted on client #1 `NotFound` |
| Very long (10h) | `cdKop6aixVE` | ❌ bot/PO `1.41 s` | ✅ `6.23 s` (`52` fmts) | ✅ `10.26 s` (`53` fmts) | Same |
| Live / Replay | `rFZHOHl-L8A` | ❌ bot/PO `1.60 s` | ✅ `6.32 s` (`8` fmts) | ✅ `7.37 s` (`8` fmts) | True live not covered (behaved as replay) |
| Kids | `XqZsoesa55w` | ❌ `"not available"` `1.11 s` | ✅ `6.96 s` (`16` fmts) | ✅ `14.79 s` (`41` fmts) | `ANDROID_VR` rejects Kids; aborted cascade |
| Music | `kJQP7kiw5Fk` | ❌ bot/PO `1.67 s` | ❌ bot `4.21 s` | ✅ `7.15 s` (`43` fmts) | Hard PO/JS gate |
| Age-restricted | `Emn143O0H1Y` | ❌ mislabeled PO-token `1.63 s` | ❌ typed age error `6.73 s` | ❌ typed age error `7.53 s` | Substring `"confirm you"` matched `"confirm your age"` |
| Fake / Private | `00000000000` | ❌ typed unavailable `1.63 s` | ❌ unavailable `3.42 s` | ❌ unavailable `4.22 s` | Clean exit `1`, no panic |

*Skipped in Phase 0 test run: 45-min soak, disk-full, huge playlist, concurrent downloads, premiere/members/region-blocked. Offline (dead proxy): `mh` failed typed in `12.1 s`.*

</details>

---

## 📍 Current Status: Phase 0

```
Phase 0 (Foundation & Live Proof)  ██████████ 100%  ✅ Done (commits c7c5312, 377379d)
Phase 1 (Reliability & YouTube)    ░░░░░░░░░░   0%  🚧 Next Up (Target: ≥ 80/100 on harsh test)
Phase 2 (WASM Plugins & JS/SABR)   ░░░░░░░░░░   0%  ⏳ Deferred
Phase 3 (Launcher & Per-Site UI)   ░░░░░░░░░░   0%  ⏳ Deferred
```

- ✅ **Workspace green**: `8` crates, `4,410` LOC, `12/12` unit tests passing, strict `clippy` clean (`unwrap_used = "deny"`), CI green on **Windows + Linux**.
- ✅ **Live proof verified**: YouTube search (`El Waili`, `5` results in `1.41 s`), video info (`27` formats up to `2160p` in `0.81 s`), adaptive `1080p` download + `ffmpeg` mux verified via `ffprobe`.
- ⚠️ **Not production-ready yet**: Phase 0 is a benchmarked foundation. Use `mh` for testing and hacking; wait for Phase 1 before relying on it for daily downloads.

---

## 🗺️ Phase 1 Roadmap (Ordered Hardening Plan)

Phase 1 is laser-focused on **eliminating all 4 hard failures** and pushing the harsh-test score from **`44/100` → `≥ 80/100`** (`≥ 8/9` archetypes, `≥ 18/20` info calls, `0` silent corruptions, proven resume) before touching UI, WASM, or additional sites.

| Step | Milestone | Scope & Key Deliverables | Target Metric |
|:---:|---|---|---|
| **1** | 🛡️ **Download Integrity Gate + Real `.part` Lifecycle** | Reject `0`-byte & truncated downloads before rename; magic-byte container sniff (`ftyp`/EBML/TS); pre-allocated `.part` with positioned streaming writes + `.part.meta` range bitmap; `SIGINT` flush; CI local-server resume test; fix `--limit` in `--json` & UTF-8 `truncate()`. | `0` silent corruptions · proven resume |
| **2** | 🔄 **2026 Client Matrix + `visitorData` + Playability Taxonomy** | Update JS-less matrix (`VISIONOS` → `IOS_PRODUCER` → `TV_SAMSUNG` → `WEB`); enable `reqwest` session cookies + `DiskCache`-persisted `visitorData` (`X-Goog-Visitor-Id`); fix age-gate vs bot-check & client-scoped `UNPLAYABLE` fallback; fast-fail offline (`< 3 s`). | `≥ 8/9` archetypes · `≥ 18/20` info |
| **3** | 🧩 **`PoTokenProvider` Trait Seam** | Typed `PoTokenProvider` (`Player`/`Gvs`/`Subs`) + `--po-token` flag + optional `bgutil`-compatible HTTP provider bridge for anonymous, cookie-free PO tokens on flagged IPs. | Clean escape hatch on hard-gated IPs |
| **4** | 📝 **Subtitles, Auto-Captions & Chapters** | Extract manual & ASR `captionTracks` (`vtt`/`srt`/`json3`) and video chapters (description timestamps + `/next` markers). | Parity on subs & chapters |
| **5** | 📡 **Core M3U8 Parser + Live/VOD HLS** | Parse HLS manifests in `mh-core`, expand `hlsManifestUrl` into selectable `MediaFormat`s (lifting itag recall from `0.542` → `≥ 0.80`), wire `download_fragments()` for VOD & live HLS. | Live HLS + `≥ 0.80` itag recall |

> **Intentionally deferred to Phase 2+**: pure-Rust muxer (keep `ffmpeg -c copy`—it is I/O-bound, not the bottleneck), JS decipherer (`mh-js`), SABR protocol, WASM Component Model host, and GPUI/Qt desktop launcher UI.

---

## ⚡ Quickstart

```bash
# Build release binary (5.00 MB)
cargo build --release

# Verify formatting, strict Clippy, and all tests
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
cargo test

# List registered plugins (2 ms cold start, zero network)
cargo run --release -p mh-cli -- plugins list

# Search YouTube (Arabic, Franco, and typos supported)
cargo run --release -p mh-cli -- search "El Waili" --limit 5

# Inspect video metadata & formats with client provenance
cargo run --release -p mh-cli -- info "https://www.youtube.com/watch?v=dQw4w9WgXcQ"
cargo run --release -p mh-cli -- formats "https://www.youtube.com/watch?v=dQw4w9WgXcQ"

# Download using a preset: best | progressive | audio | 1080p | 720p
cargo run --release -p mh-cli -- download "https://www.youtube.com/watch?v=dQw4w9WgXcQ" 1080p -o downloads
```

<details>
<summary><strong>🔌 Writing a Site Plugin & Launcher CLI</strong></summary>

Implement `SitePlugin`; the core handles `O(1)` domain routing, `reqwest` + `rustls` networking, cookies, caching, format selection, and downloading:

```rust
use async_trait::async_trait;
use mh_types::{
    ExtractResult, FeedPage, HostServices, PluginManifest, PluginResult, SitePlugin,
};

pub struct MySitePlugin {
    manifest: PluginManifest,
}

#[async_trait]
impl SitePlugin for MySitePlugin {
    fn manifest(&self) -> &PluginManifest { &self.manifest }
    fn can_handle(&self, url: &str) -> bool { url.contains("example.com") }

    async fn extract(&self, url: &str, host: &dyn HostServices) -> PluginResult<ExtractResult> {
        todo!("Fetch via host.http(...), parse defensively, return typed MediaItem")
    }

    async fn search(&self, query: &str, cont: Option<&str>, host: &dyn HostServices) -> PluginResult<FeedPage> {
        todo!()
    }

    async fn browse(&self, url_or_id: &str, cont: Option<&str>, host: &dyn HostServices) -> PluginResult<FeedPage> {
        todo!()
    }
}
```

```bash
# Launcher CLI (Phase 0 stub)
cargo run -p mh-launcher -- init-sample
cargo run -p mh-launcher -- scan
cargo run -p mh-launcher -- list
cargo run -p mh-launcher -- launch mh-cli
```

</details>

---

## 🖥️ Platforms

The workspace contains zero OS-specific code, and CI builds, tests, and
lints it on **Windows, Linux, and macOS** on every push. Each green CI run
uploads ready-to-run `mh` + `mh-launcher` binaries as workflow artifacts
(`mediahub-rs-ubuntu-latest`, `mediahub-rs-windows-latest`,
`mediahub-rs-macos-latest`) — grab them from the
[Actions tab](https://github.com/MarwanMohsenAhmed/mediahub-rs/actions)
instead of building from source.

- **Windows / Linux / macOS**: download the artifact for your OS, or
  `cargo build --release`. macOS binaries are not yet code-signed or
  notarized, so Gatekeeper may ask you to allow them on first run.
- **Termux (Android)**: build natively inside Termux:

  ```bash
  pkg install rust ffmpeg git
  git clone https://github.com/MarwanMohsenAhmed/mediahub-rs
  cd mediahub-rs
  cargo build --release
  ./target/release/mh plugins list
  ```

  TLS root certificates are bundled into the binary (Mozilla's store via
  `webpki-roots`), so HTTPS works in Termux with no system cert setup.

**ffmpeg note**: `ffmpeg` must be on `PATH` only for muxing separate
adaptive audio+video streams. Progressive single-file downloads and all
metadata/search commands work without it.

---

## 📄 License

Licensed under the **MIT License** — see [LICENSE](LICENSE).

<div align="center">

<!-- Animated wave footer -->
<img src="https://capsule-render.vercel.app/api?type=waving&color=0:0ea5e9,50:1e293b,100:0f172a&height=120&section=footer&animation=fadeIn" alt="MediaHub-RS Footer" />


</div>
