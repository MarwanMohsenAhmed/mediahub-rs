# MediaHub-RS Critical Fixes — Architectural Plan

Repo: `C:\Users\Mark\Desktop\mediahub-rs` (origin: `https://github.com/MarwanMohsenAhmed/mediahub-rs`)
Base commit: `0c0f3c4` (`fix(mh-cli): satisfy rustfmt and clippy in cmd_download tests`)
Status: **planned — not yet implemented. Do not push until the user says so.**

---

## Diagnosis: two root causes behind four critical issues

The four critical findings from the deep analysis are symptoms, not independent bugs:

1. **Resource identity is derived from the transport URL instead of the content.**
   Resume state is keyed on `host:path` of a signed `googlevideo.com` URL
   (`crates/mh-dl/src/downloader/range.rs:917`). Signed URLs rotate hosts on refresh /
   re-extraction, so the completed-chunk bitmap is silently discarded and the file
   re-downloads from zero — contradicting the "403 URL refresh with resume from byte
   offset" claim. The single-stream path also lacks retry parity with the range path.

2. **Outbound request policy is scattered.**
   `NetClient` owns SSRF validation, cookie policy, response-size caps, and logging, but
   every streaming path (`range.rs`, `hls.rs`, `subtitles.rs`) reaches past it for raw
   `reqwest::Client` instances and re-implements headers/cookies. This is what causes:
   - subtitle requests always attaching the cookie jar (`subtitles.rs:279-280`)
     regardless of the source client's `supports_cookies` (violates cookie isolation);
   - streaming downloads skipping initial-URL `validate_request_url` (SSRF gap);
   - unbounded `resp.text()` in the subtitle fetch (bypasses `max_response_bytes`);
   - signed media URLs + client IP logged at WARN (`client.rs:365,452`).

The fix is two small architectural seams plus cleanup — not four spot patches.

---

## Phase 1 — Stable resource identity & downloader resume architecture

**Crates/files:** `crates/mh-types/src/media.rs`, `crates/mh-core/src/selector.rs` (test fixtures),
`plugins/mh-plugin-youtube/src/player/{mod.rs,formats.rs,subtitles.rs}`,
`crates/mh-dl/src/downloader/{mod.rs,range.rs,part_meta.rs,tests.rs}`,
`crates/mh-dl/src/mux.rs` (test fixtures), `apps/mh-cli` fixtures if needed.

### 1.1 Content identity on formats

- Add `pub resume_key: Option<String>` to `MediaFormat` (`mh-types/src/media.rs`).
  Serde `#[serde(default)]` for compatibility.
- YouTube plugin populates it in `player/formats.rs::build_format` and
  `expand_hls_manifest` from stable fields only:
  `video_id : itag : mime : audio_track_id/language : is_drc : audio_codec`.
  `video_id` is available in `fetch_with_client`; thread it into `parse_formats`
  (or fill in a post-pass in `fetch_with_client`).
- HLS-expanded audio/video entries get deterministic keys from the same fields
  (`hls:video:<itag>`, `hls:audio:<itag>:<name/lang>`).
- Contract: the key must be identical across re-extractions, client fallbacks,
  and CDN host rotation, and distinct across formats with the same `itag` but different
  audio track / DRC / codec.
- Tests: same format extracted from two different signed URLs / hosts yields identical
  `resume_key`; different dubs/DRC yield distinct keys.

### 1.2 PartMeta v3 schema

- `PartMeta` gains `resume_key: Option<String>` (schema `v3`).
- Layout: `v3\n<total_len>\n<chunk_size>\n<resume_key>\n<bits>\n`.
- `parse` accepts `v1`, `v2`, `v3`; `serialize` emits `v3` when a key exists,
  otherwise `v1` (no synthetic URL fingerprint anymore).
- `matches_resume(total_len, resume_key)`:
  - `total_len` must match;
  - if both sides have a key → keys must match;
  - legacy v2 meta (fingerprint) is accepted by length only when the new side has no key
    (one-time migration; never mix a v2 fingerprint with a v3 key);
  - no URL-derived fingerprint stored or compared anywhere.
- Delete `canonical_resource_fingerprint` (`range.rs:917`) and all callers.
- Tests: v1/v2/v3 round-trip; v3 rejects different key; v3 rejects different length;
  legacy v2 loads and resumes; malformed bitmaps rejected.

### 1.3 Resume identity threaded through the download lifecycle

- Introduce a small `ResumeIdentity` (total_len + optional key) computed **once** from the
  `MediaFormat` in `download_format_with_refresher`, not from the URL.
- `download_concurrent_ranges` takes `identity: &ResumeIdentity` and `existing_meta`
  and never recomputes identity from `url`.
- Refresher loop keeps the same identity across `UrlRefresher::refresh` iterations:
  a 403 refresh with a new host/path preserves the bitmap and downloads only remaining
  chunks. (This is also true for `DispatcherUrlRefresher` in `mh-cli`.)
- Tests:
  - **Regression for the original bug:** refresh `/expired` → a *different host/path*
    (`/fresh`), record every request's `Range` header, assert the completed chunk is
    never requested again and `refresh_calls == 1`.
  - Cross-run resume: interrupted download resumed with a rotated CDN host still reuses
    completed chunks.
  - Format identity change (different `resume_key`) correctly restarts instead of mixing bytes.

### 1.4 Durability ordering (data before bitmap)

- When a chunk (or split sub-range) finishes, flush + `sync_data()` the `.part` handle
  (via `spawn_blocking` on the shared `std::fs::File`) **before** marking
  `meta.completed[idx] = true` and saving `.part.meta`.
- The meta write itself already goes through atomic write + fsync (`io.rs`); the gap is
  only the data file.
- Tests: unit-level assertion that the completion path calls sync before meta persist
  (factor into a helper so it is testable without fsync mocking); keep existing resume tests green.

### 1.5 Single-stream retry parity

- `download_single_stream` gains a bounded retry loop (same retry budget/backoff policy as
  ranges) that re-opens the existing `.part`, resumes from its current byte length
  (`Range: bytes=<len>-`), validates 206/Content-Range, and treats 403 as the existing
  refresh signal.
- Non-retryable errors (disk limits, 4xx except 403/416) still fail immediately and
  preserve `.part`.
- Tests: mid-stream reset on a single-stream download retries and resumes from the current
  offset without re-fetching earlier bytes; transient 503 retries; 403 still triggers refresh.

---

## Phase 2 — Unified outbound request policy

**Crates/files:** `crates/mh-net/src/{client.rs,lib.rs}`,
`crates/mh-types/src/media.rs`, `plugins/mh-plugin-youtube/src/player/{mod.rs,subtitles.rs}`,
`crates/mh-dl/src/downloader/{mod.rs,range.rs,hls.rs,subtitles.rs,io.rs,tests.rs}`.

### 2.1 `mh-net`: one validated streaming entry point

Add to `NetClient` (replacing raw `reqwest_client()` / `cookieless_client()` exposure for
download paths):

- `pub fn validate_url(&self, raw: &str) -> PluginResult<Url>` — parses and calls
  `validate_request_url(&url, self.config.block_private_ips)`.
- `pub fn stream_get(&self, raw_url: &str, headers: &HeaderMap, send_cookies: bool)
  -> PluginResult<reqwest::RequestBuilder>` — validates the initial URL, selects the
  cookie-enabled or cookie-free client, attaches the jar cookie only when `send_cookies`
  is true and no caller `Cookie` header is present, and strips caller `Cookie` headers
  when `send_cookies` is false. Redirects stay protected by the existing
  `safe_redirect_policy`.
- `pub fn read_body_bounded(resp: reqwest::Response, max_bytes: usize)
  -> PluginResult<Vec<u8>>` — shared bounded body reader (used by subtitles and any future
  buffered download path) honoring `max_response_bytes`.
- Keep `execute()` as-is internally but route it through the same validation/cookie helpers
  so there is a single policy implementation.

### 2.2 `mh-dl`: route every network request through the policy

- Remove `Downloader::client_for()` and ad-hoc cookie injection from `build_headers`.
- Replace all direct `client_for(...).get(url)` / `client.get(url)` calls with
  `self.net.stream_get(url, &headers, send_cookies)?` in:
  - `range.rs` (`probe_range_support`, `download_concurrent_ranges`,
    `download_single_stream`);
  - `hls.rs` (playlist/manifest fetch and fragment fetch);
  - `subtitles.rs` (`fetch_subtitle_text`).
- This closes the SSRF initial-URL gap and the cookie-policy inconsistencies by
  construction: no download path can bypass validation or cookie scoping anymore.
- Subtitle fetch uses `read_body_bounded` (cap = `max_response_bytes`, 16 MiB default) and
  the shared retry helper/backoff family instead of unbounded `resp.text()`.

### 2.3 Subtitle cookie policy

- Add `#[serde(default)] pub send_cookies: bool` to `SubtitleTrack` (`mh-types`).
- YouTube plugin sets it from `client.supports_cookies` when parsing subtitles
  (thread the flag into `parse_subtitles` or post-process in `fetch_with_client`).
- `download_subtitles_with_warnings` / `fetch_subtitle_text` pass `track.send_cookies`
  into `stream_get` — no unconditional `cookie_header_for`.
- Tests: cookie-free client → no `Cookie` header on subtitle requests (mirroring the
  existing media cookie-leak test); cookie-capable client → cookie attached; oversized
  subtitle body rejected; `SubtitleTrack` JSON default is `false`.

### 2.4 SSRF test coverage across every streaming entry point

- Tests asserting `http://169.254.169.254/...` (and `metadata.google.internal`) initial URLs
  are rejected for: range download, single-stream download, HLS playlist fetch, HLS
  fragment fetch, subtitle fetch.
- Existing redirect-zone tests remain.

---

## Phase 3 — Log redaction (no signed URLs or IPs in logs)

**Crates/files:** `crates/mh-net/src/client.rs`, `crates/mh-dl/src/downloader/{mod.rs,hls.rs,range.rs}`,
`crates/mh-core/src/registry.rs`.

- Add `RedactedUrl` (Display wrapper) + `redact_url(&str) -> String` in `mh-net`:
  keep `scheme://host/path`, strip query, fragment, and userinfo; fall back to
  `<invalid-url>` on parse failure.
- Replace every `url = %...` trace field that can carry media/API URLs:
  - `client.rs:348,365,452`;
  - `downloader/mod.rs:499,560`;
  - `downloader/hls.rs:101` (playlist URLs are signed too);
  - `registry.rs` dispatch lines (normalize via the same wrapper).
- Tests: rendering logs for googlevideo URLs containing `expire`, `sig`, `ip`, `pot`,
  `tamper` never exposes those values; host/path preserved for debuggability.

---

## Phase 4 — Documentation reconciliation

**Files:** `README.md` (possibly `benchmarks/beta-final-gauntlet/REPORT.md` left as historical artifact).

- Headline table/badge: stop mixing the beta.2 release with the Alpha.3 gauntlet score
  (show the current beta gauntlet score in the headline, keep Alpha.3 progression table as
  history).
- Remove/rewrite the stale "Alpha.4 is a candidate on `main`, not a release yet" paragraph
  now that beta.2 has shipped the Alpha.4 changes.
- Qualify performance claims (`3.5 ms` cold start, `5.19 MiB` binary) as Linux x86_64, or
  update with measured current numbers.
- Update the test count to the final post-change count.

---

## Verification (run after the last edit of each phase, and once more at the end)

1. `cargo fmt --all --check`
2. `cargo clippy --workspace --all-targets -- -D warnings`
3. `cargo test --workspace` (target: all existing 116 tests + new tests green)
4. `cargo build --release`
5. Smoke-run local release binary: `mh.exe plugins list`, `--version`; optional live
   `mh info <video> --json` if network allows (not a gate).
6. Re-check every new regression test fails against the pre-fix behavior where practical
   (e.g. confirm the host-changing refresh test would fail on `0c0f3c4`).

---

## Delivery rules

- Work locally in `C:\Users\Mark\Desktop\mediahub-rs`.
- Atomic commits per phase (or per logical step), conventional commit messages with
  What changed / Why / How verified.
- **Do not `git push` until the user explicitly says so.**

## Explicitly out of scope (non-critical polish)

- Unsigned remote client-matrix sync (data-only, validated; binary self-update is signed).
- Self-update 16 MiB download cap vs 64 MiB extraction cap mismatch.
- HLS fragment staging 2× peak disk usage.
- Plugin trait shape (`search`/`browse` required on all plugins).
- Coalescing per-buffer `spawn_blocking` positioned writes.
- `--limit` pagination semantics on search/browse.

## Progress checklist

- [x] Phase 1.1 `MediaFormat::resume_key` + YouTube population + tests
- [x] Phase 1.2 PartMeta v3 + legacy compat + tests
- [x] Phase 1.3 Thread `ResumeIdentity` through refresh loop + regression test
- [x] Phase 1.4 `sync_data` before bitmap commit
- [x] Phase 1.5 Single-stream retry parity + tests
- [x] Phase 2.1 `mh-net` validated `stream_get` + `read_body_bounded`
- [x] Phase 2.2 `mh-dl` routed through policy (remove `client_for` / raw clients)
- [x] Phase 2.3 `SubtitleTrack::send_cookies` + subtitle cookie/size tests
- [x] Phase 2.4 SSRF initial-URL tests on all streaming entry points
- [x] Phase 3 `RedactedUrl` + replace log sites + tests
- [x] Phase 4 README reconciliation
- [x] Final verification + local release build
- [ ] Await user go-ahead to push

## Verification record

- `cargo fmt --all --check`: exit 0
- `cargo clippy --workspace --all-targets -- -D warnings`: exit 0
- `cargo test --workspace`: 127 passed, 0 failed (11 new regression tests)
- `cargo build --release`: exit 0, `mh.exe` 6.93 MiB (Windows x86_64)
- Live CLI smoke (release binary): `formats jNQXAC9IVRw` (24 formats, `resume_key` populated),
  `download -f 249 --json` (112,596 B WebM, EBML magic valid, ~110 KiB data), and
  `download -f 249 --write-subs --sub-langs en` (existing media skipped, 440 B VTT saved).
