# Alpha Harsh Test — 2026-12-18

Protocol: Neon new-chat harsher design (chat 8884d6283c7224f7), feasible subset.
50 live/engine requests, 2s+jitter pacing. Harness fixes vs previous rerun:
UC channel IDs filtered from search overlap, resume kill byte-gated on the
`.part.meta` bitmap (>=2 completed 1 MiB chunks; killed at 4), strict JSON
stdout parsing on every `--json` call, short/kids verified parsed.
Per-process RSS not measured (`/usr/bin/time` absent in sandbox) — skipped.

## Score: 82/100 (previous protocol: 78/100; alpha gate >=82, zero hard fails — MET)

| Category | Max | Score | Evidence |
|---|---:|---:|---|
| Core extraction | 22 | 19 | 10/10 playable fixtures rc=0 strict JSON; age/fake correctly rejected; live fixture failed on BOTH mh and yt-dlp (stream ended). Recall vs yt-dlp 0.79–0.94 on standard/4K/HDR/8K/short/kids; low on multi-audio (0.157, yt lists 204 dubbed variants) and subs-chapters (0.316, yt includes storyboards/DRC) |
| Subtitles & chapters | 12 | 7 | Manual subs parity (31 vs 30, 14 vs 14, 6 vs 5); chapters 12/12 on aircAruvnKk but 0/35 long-course and 0/7 multi-audio; ASR auto-translations missing (yt ~160 langs vs mh 1) |
| Download & resume | 16 | 15 | 360p+subs: 11,797,212 B valid MKV + 4,263 B en.vtt; byte-gated kill at 4 chunks -> resume -> 84,319,649 B valid 1080p h264+opus, exact byte count; mock adversarial unit tests pass (503 retry preserving .part, bad Content-Range rejected, zero-byte rejected) |
| HLS | 10 | 8 | HLS expansion on every fixture (+8..25 formats; standard 44 total vs 28 pre-HLS); HLS playlist download + selector fallback unit-tested; live HLS untested (fixture stream ended) |
| Search | 10 | 8 | 5 queries incl Arabic/Franco/typo, all 10 results, 0 dupes, overlap@10 avg 6.0, 1.27–1.67s |
| Performance | 12 | 10 | Cold start p50 3.5ms vs yt-dlp 954ms; info 1.33–1.93s; binary 5.2MB |
| Concurrency/Soak/Hostile | 10 | 9 | 3 parallel info 3/3 in 2.26s; soak 6/6 searches; hostile 10/10 rejected <=10ms, no panic/hang (bare ID + schemeless URL also rejected — usability gap); offline fail 0.21s |
| Cross-platform | 8 | 6 | CI green Win/Linux/macOS with artifacts (prev commit); Termux documented, not device-tested; macOS unsigned |
| **Total** | **100** | **82** | Hard fails: **none** (no silent corruption, no stdout pollution, no panic, no hang, no traversal) |

## Skipped (with reasons)
- Resume kills at 1.5MiB/37%/95% points: one byte-gated kill done; three
  points would triple 84MB downloads on a throttled link.
- Mock adversarial 429: covered by Retry-After cap unit test; live mock
  server can't be targeted through the YouTube-only CLI.
- Per-process RSS: no `/usr/bin/time` in sandbox.
- Cookie scoping: unit test `suppresses_cookies_when_send_cookies_is_false`
  + cookieless client pool for VISIONOS/IOS_PRODUCER (code-verified).

## Surprises
- Neon zips were based on pre-cross-platform code and silently dropped
  `SSL_CERT_FILE` root support; live info failed TLS behind the sandbox
  proxy until restored into both client pools.
- `jfKfPfyJRdk` lofi live has ended; both engines fail it identically.
- Harness results-overwrite bug lost fixtures/search rows mid-run;
  reconstructed verbatim from harness stdout, harness now persists.

## yt-dlp scored on the same alpha rubric (added 2026-12-18)

yt-dlp 2026.11.23, two arms run on the same fixtures with 2 s pacing:
no-JS (`--no-js-runtimes`) and +Deno 2.9.9 (`--js-runtimes deno:<path>`).
Raw per-arm data merged into `results.json` under `yt_dlp_arms`.

| Category | Max | mh | yt-dlp no-JS | yt-dlp +Deno |
|---|---:|---:|---:|---:|
| Core extraction | 22 | 19 | 21 | 21 |
| Subtitles & chapters | 12 | 7 | 12 | 12 |
| Download & resume | 16 | 15 | 15 | 15 |
| HLS | 10 | 8 | 8 | 8 |
| Search | 10 | 8 | 9 | 9 |
| Performance | 12 | 10 | 5 | 4 |
| Concurrency/Soak/Hostile | 10 | 9 | 8 | 7 |
| Cross-platform | 8 | 6 | 8 | 7 |
| **Total** | **100** | **82** | **86** | **83** |

Evidence / scoring notes (honest deductions):
- Core: both yt arms 10/10 playable fixtures, age/fake correctly rejected,
  live fixture failed identically (stream ended) — same -1 as mh. Deno adds
  formats (short 43 vs 17, kids 42 vs 20, 4K60 61 vs 53) but no extra
  fixture passes, so no extra point.
- Subtitles/chapters: yt is the oracle — manual parity plus ~157–162
  auto-translated caption languages and full chapters (35/35 long course,
  7/7 multi-audio) where mh scores 7.
- Download: 360p+subs valid MKV 9,101,400 B + 4,263 B en.vtt both arms
  (11.2 s no-JS, 16.4 s Deno); kill/resume at 360p proven both arms
  (4,193,280 B part → exact same final bytes). -1: resume tested at 360p,
  not 1080p, and no adversarial-mock evidence in this run.
- HLS: 222 (no-JS) / 234 (Deno) HLS formats across fixtures; live HLS
  recording untested (fixture ended) — same deduction as mh.
- Search: 5/5 queries × 10 results both arms; yt is the overlap oracle but
  slower (3.4–4.2 s vs mh 1.3–1.7 s), hence 9 not 10.
- Performance: cold start p50 960/936 ms vs mh 3.5 ms; info p50 4.91 s
  (no-JS) / 9.46 s (Deno) vs mh ~1.5 s; zipapp 3.07 MB is smaller than mh
  5.2 MB but excludes the Python (and Deno) runtime.
- Concurrency/hostile: concurrency-3 ok both arms (7.1 s / 18.2 s wall vs
  mh 2.26 s), soak 6/6; hostile inputs never panic and bare-ID/schemeless
  URLs are accepted (usability plus mh lacks), but rejections take 2–7 s
  vs mh ≤10 ms; offline typed fail 1.56/1.63 s vs mh 0.21 s.
- Cross-platform: yt-dlp is mature on Windows/Linux/macOS/Termux (8);
  Deno arm needs the extra runtime installed (7). mh: CI artifacts on
  3 OSes, Termux documented-not-tested, macOS unsigned (6).

Verdict: on the alpha rubric yt-dlp no-JS (86) and +Deno (83) still lead
mh (82), entirely on subtitles/chapters completeness and cross-platform
maturity; mh leads decisively on performance and hostile-input latency.
