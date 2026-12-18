# Alpha.2 Harsh Test — 2026-12-18

Protocol: Neon alpha rubric (Core22 Subs12 Download16 HLS10 Search10 Perf12
Concurrency/Hostile10 CrossPlatform8), feasible subset, 52 requests, paced.
Harness: `harness.py` (per-process RSS via os.wait4, strict JSON stdout,
byte-gated resume, multi-audio/HLS/bare-ID checks). Raw: `results.json`.

## Score: 89/100 (alpha.1: 82; yt-dlp no-JS 86, +Deno 83) — zero hard fails

| Category | Max | Score | Evidence |
|---|---:|---:|---|
| Core extraction | 22 | 21 | 10/10 playable rc=0 strict JSON; recall 0.80–1.00 (multi-audio 0.98, was 0.157; 200 vs 204 formats, 24 langs, 62 HLS audio); age/fake correctly rejected; live fixture dead on both engines |
| Subtitles & chapters | 12 | 11 | Chapters 35/35 long-course, 7/7 multi-audio, 12/12 subs-chapters; subs 156–186 tracks incl. ~155 ASR auto-translations (was 1); cue-level accuracy not measured |
| Download & resume | 16 | 15 | 360p+subs valid MKV 11,797,212 B + en.vtt 4,263 B; byte-gated kill (2 chunks) → resume → exact 84,319,649 B valid 1080p; `--json download` clean (harness expected `file` key, mh emits `path` — harness fixed) |
| HLS | 10 | 9 | Live HLS download `-f 602` → valid vp9 144p TS ffprobe; fMP4 container fix + EXT-X-KEY typed error unit-tested; live-stream HLS untested (fixture dead) |
| Search | 10 | 8 | 5 queries incl. Arabic/Franco/typo, 10/10 results, overlap@10 avg 5.4, ~1.5 s |
| Performance | 12 | 10 | Cold p50 2 ms vs yt-dlp 950 ms; info ~1.5–2.2 s (HLS+/next); per-process RSS info 18–27 MB, download ~49 MB; binary 5.3 MB |
| Concurrency/Hostile | 10 | 9 | 3 parallel info 3/3 in 2.63 s; soak 6/6; hostile 8/8 rejected ≤13 ms no panic; bare ID + schemeless URL work; offline fail 0.21 s |
| Cross-platform | 8 | 6 | CI Win/Linux/macOS + artifacts; Termux documented untested; macOS unsigned |
| **Total** | **100** | **89** | Hard fails: **none** |

## Notes / surprises
- Neon patch test code had 3 compile errors (NetConfig.cookies_file,
  SubtitleTrack.name Option) + 1 clippy panic lint — fixed locally.
- Cold-start RSS identical for both engines (102 MB) is a harness wait4
  artifact; info/download RSS values are per-process and plausible.
- `-f 18` correctly errors (format absent on VISIONOS matrix); `-f 134+140`
  and `-f 230` (HLS) verified live with clean JSON.
- Cookie isolation: mock-server unit test passes (cookieless format sends
  zero Cookie headers with jar loaded); 44/44 tests, clippy clean.
