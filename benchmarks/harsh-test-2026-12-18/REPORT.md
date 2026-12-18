# mediahub-rs Phase 0 vs yt-dlp — Harsh Head-to-Head (18 Dec 2026, Linux)

Arms: **mh** `target/release/mh` (commit c7c5312) · **yt-dlp** 2026.11.23 no-JS ·
**yt-dlp+Deno** 2.9.9 (correctness arm only). No cookies. Interleaved A/B/C per URL,
2.5 s pacing, ~115 metadata requests total (budget ≤450/hr respected).
Raw outputs: `~/workspace/mediahub-rs/harsh-test/` (results.json + raw/).
Corpus IDs from prior stress reports. Missing archetypes (no reliable ID): premiere/upcoming,
members-only, region-blocked — **not tested**. Live ID `rFZHOHl-L8A` now behaves as replay/VOD
(yt-dlp: 8 formats, live_status not live) — true live **not** covered.
Skipped: 45-min soak, disk-full, huge playlist (time), concurrent downloads.

## Verdict first

**yt-dlp wins today, decisively on correctness; mh wins every speed/memory metric and search.**
mh is currently bot-flagged on most player requests from this IP: it succeeded on only
**1/9** correctness archetypes and **4/20** perf info calls, while yt-dlp no-JS went 7/9 and
17/20, and yt-dlp+Deno 8/9. Earlier the same day mh extracted 27 formats and muxed a download,
and the standard video still works — so this is intermittent PO-token/bot enforcement hitting
mh's client profiles (no visitorData/session persistence), exactly the seam yt-dlp's theory
handles and Phase 0 lacks. Worse: **mh download 360p exits 0 with a 0-byte file, reproduced twice**
— silent corruption, a hard failure.

## 1. Correctness per archetype (mh info vs yt-dlp -J oracle)

| Archetype | ID | mh | yt no-JS | yt+Deno | mh formats / maxH | yt formats / maxH | deno formats |
|---|---|---|---|---|---|---|---|
| standard | dQw4w9WgXcQ | ✅ 0.88s | ✅ 6.62s | ✅ 10.74s | 27 / 2160 | 48 / 2160 | 49 |
| 4K60 | aqz-KE-bpKQ | ❌ bot/PO 1.52s | ✅ 6.74s | ✅ 10.57s | – | 52 / 2160 | 60 |
| topic | dSUTw8uQTqI | ❌ bot/PO 1.62s | ✅ 6.45s | ✅ 10.31s | – | 41 / 1080 | 42 |
| short/vertical | KUwRvvyc-n0 | ❌ "not available" 0.61s | ✅ 9.44s | ✅ 14.24s | – | 17 / 1920 | 43 |
| very long 10h | cdKop6aixVE | ❌ bot/PO 1.41s | ✅ 6.23s | ✅ 10.26s | – | 52 / 2160 | 53 |
| live/replay | rFZHOHl-L8A | ❌ bot/PO 1.60s | ✅ 6.32s | ✅ 7.37s | – | 8 / 1080 | 8 |
| kids | XqZsoesa55w | ❌ bot/PO 1.11s | ✅ 6.96s | ✅ 14.79s | – | 16 / 1080 | 41 |
| music | kJQP7kiw5Fk | ❌ bot/PO 1.67s | ❌ bot 4.21s | ✅ 7.15s | – | – | 43 |
| age-restricted | Emn143O0H1Y | ❌ typed but mislabeled "PO token required: sign in to confirm your age" | ❌ correct age error | ❌ correct | – | – | – |
| fake/private | 00000000000 | ❌ typed unavailable 1.63s | ❌ unavailable 3.42s | ❌ 4.22s | – | – | – |

- Only comparable cell (standard): itag recall mh vs yt = **0.542** (27 vs 48 formats; mh misses
  storyboard/HLS/extra audio variants), max height parity 2160=2160, duration Δ=0 s.
- yt-dlp oracle extras mh lacks entirely: subtitles (standard: 5 tracks), chapters, auto-captions.
- mh error classification bugs: age-restricted reported as PO-token; Short reported "not available".
- No panics anywhere. Exit codes: mh 1 on failure, yt-dlp 1 on failure. Clean.

## 2. Search (9 queries, mh --limit 10 vs ytsearch10 flat)

| Query | mh n / s | yt n / s | overlap@10 (mh sliced) | dupes mh/yt |
|---|---|---|---|---|
| الوايلي | 19 / 1.85 | 10 / 3.91 | 7 | 0/0 |
| ويجز | 19 / 1.77 | 10 / 3.78 | 4 | 0/0 |
| كايروكي | 19 / 1.77 | 10 / 4.07 | 9 | 0/0 |
| el waili | 19 / 1.66 | 10 / 3.68 | 7 | 0/0 |
| wegz dorak gai | 20 / 1.70 | 10 / 3.54 | 6 | 0/0 |
| marwan pablo | 19 / 1.64 | 10 / 3.82 | 7 | 0/0 |
| rick astley never gonna | 20 / 1.62 | 10 / 3.71 | 8 | 0/0 |
| lofi hip hop radio | 20 / 1.81 | 10 / 3.83 | 7 | 0/0 |
| rick astly nevre gona (typo) | 20 / 1.47 | 10 / 3.80 | 8 | 0/0 |

mh search wins: ~2.2× faster, Arabic/Franco/typo all work, avg overlap@10 **7.0/10**, zero dupes.
Bug: **mh ignores --limit 10**, returns 19–20 cards.

## 3. Performance

| Metric | mh | yt-dlp no-JS |
|---|---|---|
| Cold start p50/p95 (×20 --version) | **2 ms / 3 ms** | 933 ms / 952 ms |
| Info latency p50/p95 (N=20 distinct) | **1.525 s / 1.755 s** | 6.262 s / 7.819 s |
| Info success in that N=20 | ❌ **4/20** | ✅ **17/20** |
| Peak RAM info (single-child rusage) | **11.5 MB** | 70.0 MB |
| Peak RAM --version | **11.5 MB** | 51.8 MB |
| Binary size | 5.00 MB | 3.07 MB (zipapp; needs Python) |

mh latency is partly "failing fast" through its client cascade — speed without success.
When it succeeds (standard 0.74–0.88 s) it is ~7× faster than yt-dlp.

## 4. Download (dQw4w9WgXcQ, 360p)

| Arm | rc | Time | Bytes | ffprobe |
|---|---|---|---|---|
| mh 360p (progressive itag 18) | 0 | 2.15 s | **0** | ❌ invalid |
| mh 360p repro | 0 | 1.45 s | **0** | ❌ invalid |
| yt-dlp bv≤360+ba → mkv | 0 | 11.01 s | 9,101,400 (0.79 MiB/s) | ✅ av1 360p + opus, 213.06 s |
| mh 1080p kill@4s → rerun | 0 | 45.63 s rerun | 84,319,649 | ✅ h264 1080p + opus |

- **Hard failure: silent 0-byte "Saved:" success on progressive download, reproduced 2/2.**
- Resume unproven: after kill at 4 s no `.part` file existed in output dir; rerun took 45.6 s
  (full re-download, 84 MB adaptive mux itself works and is valid).

## 5. Robustness

Malformed inputs (8): mh rejects all 8 in ≤12 ms, typed, no panic. yt-dlp rejects 6 in
1.9–7.4 s and *accepts* `watch?v=` (empty) and schemeless `youtube.com/watch?v=…` (features, not bugs).
Offline (dead proxy): mh fails typed after 12.1 s cascade (slow); yt-dlp returned rc=0 in 5.25 s —
it ignored the env proxy, so its offline cell is **invalid/unscored**.
Cancellation: SIGINT during mh 1080p download → exit -2 immediately, no `.part` left behind
(clean exit, but nothing to resume from).

## Weighted score (Neon weights; deno arm partial — correctness only)

| Category | Weight | mh | yt no-JS | yt+Deno |
|---|---|---|---|---|
| Core VOD correctness | 30 | 5 | 25 | 28 |
| Edge archetypes | 15 | 3 | 12 | 13 |
| Search | 15 | **12** | 11 | unscored |
| Performance | 20 | **16** | 8 | unscored |
| Robustness | 20 | 8 | 14 | unscored |
| **Total** | 100 | **44** | **70** | ~76 (extrapolated) |

Category winners: correctness/edge/robustness → yt-dlp (+Deno best); search/performance → mh.

## Hard failures (mh)
1. Silent 0-byte download with rc=0 "Saved:" (progressive path) — data-loss class bug.
2. Bot/PO enforcement: 8/9 archetypes + 16/20 info calls fail; no visitorData/session, no PO provider.
3. Resume produces no `.part` on kill/cancel — resume claim unproven.
4. Error misclassification: age→PO-token, Short→"not available".
5. `--limit` ignored in search.

## Phase 1 priorities triggered
1. **Download integrity gate**: verify bytes>0 + expected size + ffprobe-less container sniff before
   "Saved:"; fix progressive ranged-download path (content_length None case).
2. **Session/visitorData persistence + client rotation/backoff** on bot-check; PO-token provider seam
   (trait already planned) — this is the whole correctness gap.
3. Error taxonomy mapping from playability status (age/private/short/kids distinct).
4. Real `.part` lifecycle: create early, keep on cancel, resume test in CI with local server.
5. Search `--limit` honor; subtitles/chapters extraction; live HLS formats.
6. Re-run this protocol after 1–2; target: ≥8/9 archetypes, ≥18/20 info, zero silent-corruption.
