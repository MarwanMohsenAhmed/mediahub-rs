# Harsh head-to-head rerun — after Phase 1 Steps 1+2 (18 Dec 2026)

Same protocol/harness as `benchmarks/harsh-test-2026-12-18/` (interleaved arms,
2.5 s pacing, no cookies, abort on 2 consecutive yt-dlp bot/429; 111 requests, no abort).
Arms: mh (Phase 1 Steps 1+2) vs yt-dlp 2026.11.23 no-JS vs yt-dlp+Deno (correctness only).

## Score: mh 78/100 (was 44) vs yt-dlp no-JS 70 vs yt-dlp+Deno ~76 extrapolated

| Category | Weight | mh before | mh now | yt no-JS |
|---|---|---|---|---|
| Core VOD correctness | 30 | 5 | **20** | 25 |
| Edge archetypes | 15 | 3 | **12** | 12 |
| Search | 15 | 12 | **12** | 11 |
| Performance | 20 | 16 | **17** | 8 |
| Robustness | 20 | 8 | **17** | 14 |
| **Total** | 100 | **44** | **78** | **70** |

Deductions remaining: format recall ~0.51–0.58 (single-client, no HLS/DRC/storyboard
merge), no subtitles/chapters yet, search overlap@10 avg 5.1, binary 5.19 MB vs
yt-dlp 3.07 MB zipapp, resume rerun still slow (44.6 s, network-bound).

## Correctness: 8/8 playable archetypes + correct gated errors (was 1/9)

| Archetype | mh | formats | recall vs yt | yt | deno |
|---|---|---|---|---|---|
| standard | ✅ 1.24s | 28 | 0.562 | 48 | 49 |
| 4K60 | ✅ 1.03s | 33 | 0.509 | 53 | 61 |
| topic | ✅ 0.99s | 24 | 0.548 | 42 | 43 |
| short/vertical | ✅ 1.19s | 9 | — | 17 | 43 |
| very long 10h | ✅ 0.91s | 33 | 0.519 | 52 | 53 |
| live/replay | ✅ 0.99s | 9 | — | 8 | 8 |
| kids | ✅ 1.24s | 9 | — | 20 | 42 |
| music | ✅ 1.19s | 26 | 0.581 | 43 | 44 |
| age-restricted | ✅ correct `age-restricted` error | — | — | fail | fail |
| private/deleted fake | ✅ correct `not found` error | — | — | fail | fail |

Perf info: mh 19/20 ok, p50 1.146s p95 1.290s vs yt 19/20, p50 4.718s p95 5.237s
(was mh 4/20). Cold start mh 2ms vs yt 931ms p50.

## Search
9 queries Arabic/Franco/English/typo: mh 1.38–1.94s vs yt 3.56–3.94s, 0 dupes,
`--limit 10` now honored in JSON (10 ids each), overlap@10 avg 5.1.

## Download / resume / robustness
- 360p: mh rc=0, 11,797,212 bytes valid h264 360p+opus MKV in 9.51s
  (was 0 bytes rc=0). yt-dlp 9,101,400 bytes av1+opus in 10.99s.
- Resume: kill at 4s left `.part`+`.part.meta` for video+audio; rerun rc=0,
  84,319,649 bytes valid h264 1080p+opus in 44.62s.
- Malformed 8/8 rejected ≤13ms, no panics. Offline typed fail 0.41s (was 12.1s);
  yt-dlp offline cell invalid again (ignores env proxy).
- Cancel SIGINT: exit -2, `.part`+meta preserved for resume.

## Surprise found & fixed after rerun
Fallback WARN logs went to stdout, corrupting `--json` output for Short/Kids
(harness stats parsed count=None despite rc=0). Fixed by routing tracing to
stderr; verified JSON parses, 9 formats. Not re-scored (would only raise mh).

Skipped again: soak, disk-full, huge playlist, concurrent, premiere/members/region.
