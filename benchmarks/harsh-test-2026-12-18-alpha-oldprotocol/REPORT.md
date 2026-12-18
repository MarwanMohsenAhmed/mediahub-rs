# Old-protocol harsh test rerun on Alpha binary — 2026-12-18

Same harness/protocol as `benchmarks/harsh-test-2026-12-18-rerun/`
(interleaved arms, 2.5 s pacing, no cookies, abort on 2 consecutive
yt-dlp bot/429; 111 requests, no abort), run on the current Alpha
binary (commit 70a540f, rebuilt release, unchanged).

## Score: mh 85/100 (was 78 on this protocol; 44 originally) vs yt-dlp no-JS 70 vs yt-dlp+Deno ~76 (previous run)

| Category | Weight | mh before (Steps 1+2) | mh Alpha now | yt no-JS (prev) |
|---|---|---|---|---|
| Core VOD correctness | 30 | 20 | **26** | 25 |
| Edge archetypes | 15 | 12 | **13** | 12 |
| Search | 15 | 12 | **13** | 11 |
| Performance | 20 | 17 | **16** | 8 |
| Robustness | 20 | 17 | **17** | 14 |
| **Total** | 100 | **78** | **85** | **70** |

## Evidence

- Correctness 8/8 playable + age/fake correctly rejected. Itag recall vs
  yt-dlp no-JS jumped from ~0.51–0.58 to **0.80–0.94** (standard 0.917,
  4K60 0.830, topic 0.905, short 0.941, verylong 0.846, kids 0.800,
  music 0.930, live 1.0 with 16 formats vs yt 8) thanks to HLS expansion.
  Remaining gap is mostly storyboards/DRC variants and Deno-only formats
  (short 43, kids 42 with Deno).
- Search: 9 queries, 10/10 each, 0 dupes, overlap@10 avg **5.89**
  (was 5.1), mh 1.29–1.89 s vs yt 3.41–4.06 s.
- Performance: cold start p50 **2 ms** vs yt 959 ms; perf info 19/20 ok
  (1 channel-ID fixture fails both arms), p50 **1.831 s** vs yt 4.860 s.
  Info p50 is slower than the Steps 1+2 run (1.146 s) — the HLS manifest
  expansion costs ~0.7 s; that trade bought the recall jump. Binary
  5.44 MB vs yt zipapp 3.07 MB (excl. Python runtime). RSS metric still
  cumulative-max, not per-process — not scored.
- Download: 360p rc=0, 11,797,212 B valid h264+opus MKV in 11.65 s
  (yt 9,101,400 B av1+opus, 11.55 s). Resume: kill at 4 s left
  .part+.part.meta, rerun rc=0, exact 84,319,649 B valid 1080p MKV;
  rerun took 76.5 s this time (network-bound, was 44.6 s).
- Robustness: malformed 8/8 rejected ≤20 ms, no panics; offline typed
  fail 0.41 s (yt cell invalid again — ignores env proxy, rc=0);
  SIGINT cancel preserves .part+meta for resume.

Skipped (same as protocol): soak, disk-full, huge playlist, concurrent,
premiere/members/region. Per-process RSS not measured.
