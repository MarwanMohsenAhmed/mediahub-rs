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
