# MediaHub-RS — Phase 1 Plan (Reliability & YouTube Hardening)

**Goal:** Eliminate all 4 Phase 0 hard failures and lift `mh` on the head-to-head harsh test protocol from **`44/100` → `≥ 80/100`** (`≥ 8/9` archetypes, `≥ 18/20` info calls, `0` silent corruptions, proven `.part` resume, `< 3 s` offline fast-fail) while keeping cold start (`2 ms`), RAM (`11.5 MB`), and search wins intact.

**Scope discipline:** Freeze `mh-launcher`, GPUI/Qt UI, WASM Component Model host, JS decipherer (`mh-js`), SABR, and any Rust native muxer until Phase 1 exit gates are green.

---

## Ordered Milestones

### Step 1 — Download Integrity Gate, Real `.part` Lifecycle & CLI Fixes (~300 LOC · Days 1–4)
- **Files:** `crates/mh-types/src/error.rs`, `crates/mh-dl/src/downloader.rs`, `apps/mh-cli/src/main.rs`
- **Fixes:**
  - Hard integrity gate before committing `.part` → final path: require `len > 0`, `len == expected_len` (when known), and container magic-byte verification (`ftyp`/`styp`/`moov`/`mdat` for MP4/M4A, EBML `1A 45 DF A3` for WebM/MKV, `0x47` for TS). Delete corrupt `.part` and return `PluginError::CorruptDownload`.
  - Filter `Content-Length: 0` out of `probe_range_support()`; validate `Content-Range` on HTTP `416`.
  - Replace `.chunk.N` RAM-buffered temp files with immediate pre-allocated `.part` + positioned streaming writes + atomic `.part.meta` chunk-completion bitmap so `SIGINT`/`SIGKILL` at any second leaves resumable state on disk.
  - Download adaptive video + audio concurrently via `tokio::try_join!`.
  - Honor `--limit` before `--json` serialization in `mh search` and `mh browse`; fix UTF-8 byte-slice panic in `truncate()` and char-based truncation in `sanitize_filename()`.
  - Add local-TCP-server CI tests in `mh-dl` for 0-byte rejection, single-stream resume, and concurrent-range `.part.meta` resume.
- **Exit gate:** `0` silent 0-byte commits, 360p & 1080p pass `ffprobe`, SIGINT at `4 s` leaves `.part` + `.part.meta` and resumes without full re-download, CI tests green.

### Step 2 — 2026 Client Matrix, `visitorData` Session Persistence, Playability Taxonomy & Offline Fast-Fail (~400 LOC · Days 5–9)
- **Files:** `crates/mh-types/src/{error,plugin}.rs`, `crates/mh-net/src/client.rs`, `plugins/mh-plugin-youtube/src/{clients,player}.rs`
- **Fixes:**
  - Enable `reqwest` `.cookie_store(true)` and preserve multi-value response headers (`multi_headers` / `set_cookies()`).
  - Fast-fail transport/connect errors (`1` retry / `200 ms`, `Network { status: None }` aborts client cascade) to drop offline failure from `12.1 s` to `< 3 s`.
  - Update `PLAYER_CLIENT_MATRIX` to 2026 JS-less order: `VISIONOS (101)` → `IOS_PRODUCER (92)` → `TV_SAMSUNG (7)` → `ANDROID_VR (28)` → `WEB (1)`. Strip `Origin`/`Referer` on native clients, fix `osName: "iPhone"`, remove hardcoded `gl: "US"`.
  - Bootstrap anonymous `visitorData` via `/youtubei/v1/visitor_id`, persist in `DiskCache` (6h TTL), inject into `context.client.visitorData` + `X-Goog-Visitor-Id`, and invalidate on `PoTokenRequired`.
  - Fix `classify_playability()`: check age-gate first (`desktopLegacyAgeGateReason`, `AGE_CHECK_REQUIRED`, `AGE_VERIFICATION_REQUIRED`, `"confirm your age"`), match bot-check explicitly (`"not a bot"`, `"confirm you're not"`, `"confirm you’re not"`), keep `UNPLAYABLE` client-scoped (`Unavailable`, retryable), and select final error by precedence instead of overwriting with `WEB`.
- **Exit gate:** Re-run harsh test protocol → `≥ 8/9` archetypes, `≥ 18/20` info calls, `0` misclassified errors, offline fail `< 3 s`.

### Step 3 — Pluggable `PoTokenProvider` Seam (~220 LOC · Days 10–12)
- **Files:** `crates/mh-types/src/plugin.rs`, `crates/mh-net/src/po_token.rs`, `plugins/mh-plugin-youtube/src/player.rs`, `apps/mh-cli/src/main.rs`
- **Deliverables:**
  - Define `PoTokenContext { Player, Gvs, Subs }` and `PoTokenProvider` trait.
  - Add `--po-token <client.context+TOKEN>` CLI override and optional HTTP provider client compatible with `bgutil-ytdlp-pot-provider` (anonymous, cookie-free).
  - Inject `serviceIntegrityDimensions.poToken` on player payloads and `&pot=` on GVS format URLs.

### Step 4 — Subtitles, Auto-Captions & Chapters (~300 LOC · Days 13–16)
- **Files:** `crates/mh-types/src/media.rs`, `plugins/mh-plugin-youtube/src/player.rs`, `crates/mh-dl/src/downloader.rs`
- **Deliverables:**
  - Extract manual subtitles and ASR auto-captions from `captions.playerCaptionsTracklistRenderer.captionTracks` (`vtt`/`srt`/`json3`).
  - Extract chapters via description timestamp parsing + optional `/youtubei/v1/next` `macroMarkersListRenderer`.

### Step 5 — Core M3U8 Parser & Live/VOD HLS (~350 LOC · Days 17–21)
- **Files:** `crates/mh-core/src/hls.rs`, `plugins/mh-plugin-youtube/src/player.rs`, `crates/mh-core/src/selector.rs`, `crates/mh-dl/src/downloader.rs`
- **Deliverables:**
  - Implement master + media M3U8 parsing inside `mh-core` (reusable across future site plugins).
  - Expand `hlsManifestUrl` into individual selectable `MediaFormat`s (lifting itag recall from `0.542` toward `≥ 0.80`).
  - Wire `download_fragments()` for VOD HLS and rolling live HLS streams.

---

## Bot-Flagging Policy (Cookie-Free, Zero Account Risk)
- **Do:** Keep client profiles fresh (`VISIONOS`/`IOS_PRODUCER`), persist anonymous `visitorData` + session cookies in `DiskCache`, send client-coherent headers without hardcoded `gl`, cache metadata bounded by URL `expire=`, and plug in an external anonymous PO-token HTTP provider when an IP is hard-flagged.
- **Do not:** Implement TLS/JA3/JA4 impersonation (`boringssl`/`rquest`), randomize User-Agents, or attach browser `Origin`/`Referer` headers to native clients.

## Explicit Phase 2+ Deferrals
- Pure-Rust MP4/MKV muxer (`ffmpeg -c copy` is I/O-bound at `~0.2–0.4 s` on 84 MB, not the bottleneck).
- External JS challenge/decipher runner (`mh-js` via Deno/QuickJS).
- SABR streaming protocol.
- WASM Component Model plugin host (defer until `≥ 2` site plugins validate `SitePlugin` & `HostServices`).
- Desktop launcher GUI (GPUI/Qt) and per-site apps.