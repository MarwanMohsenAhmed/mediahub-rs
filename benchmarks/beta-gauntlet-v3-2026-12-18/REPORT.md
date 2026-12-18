# Beta-Gauntlet v3 (feasible subset) — 2026-12-18

mh alpha.2 (`0ba0920`) vs yt-dlp 2026.11.23 no-JS. Deno spot: **not run**
(no deno binary in sandbox). 20 live calls/engine (budget ≤95), 1.2s+jitter
pacing, abort on 3 consecutive bot-checks (never triggered). Harness:
`harness.py`, raw: `results.json`.

## Score: mh 73/100 vs yt-dlp no-JS 79/100

| Category | Max | mh | yt-dlp | Evidence |
|---|---:|---:|---:|---|
| Live HLS | 12 | 12 | 12 | Live fixture rFZHOHl-L8A: both is_live, 8 HLS formats; mh 144p download → 5.0s ffprobe-valid file; yt `--download-sections *0-8` → 8.02s valid |
| PO/Cookies | 12 | 6 | 8 | mh: **no PO-token flag/provider (0/4)**, dummy cookies don't unlock age, cookie scoping unit-proven in alpha.2. yt: `po_token` extractor-arg accepted (dummy token, standard video rc=0), cookies path exists; dummy cookies also don't unlock age |
| Gates | 8 | 8 | 8 | Age-restricted + fake ID: both typed rejection, no panic/hang. Members/premiere/region **untested** (no fixture) — full marks here are soft |
| Playlists/Batch | 10 | 3 | 8 | mh browse 5 items but `download <playlist>` errors "could not extract video ID" — **no batch download, no range selection**. yt entries 5, batch produced 1 file in window |
| Format/AudioLang | 10 | 8 | 10 | Multi-audio 200 vs 204 formats, 24 langs both, `-f 134+140` works both; mh **no `--audio-lang`** (only explicit `-f` id workaround, partial credit) |
| Subs/Embed | 12 | 5 | 7 | mh subtitle files downloaded (en manual+auto; ar missing this run) + tlang synthesis, but **no embed-subs/chapters/thumbnail flags (0/7)**. yt embed attempt failed: subtitle HTTP 429 for ar, no embedded stream verified |
| Search | 8 | 8 | 7 | 4 queries incl Arabic: 10/10 both, overlap@10 avg 6.2, mh 0 dupes, mh 1.46–2.05s |
| Concurrency/ENOSPC | 10 | 6 | 8 | 3× parallel info 3/3 both (mh 4.58s vs yt 8.58s). RLIMIT_FSIZE 2MiB: **mh killed by SIGXFSZ (rc=-25, unclean)**, yt clean `Errno 27` failure |
| Hostile | 10 | 10 | 8 | 6/6 malformed/hostile rejected fast both; offline mh 0.209s vs yt 1.582s |
| Perf/Cross | 8 | 7 | 3 | Cold mh 2.3ms vs yt 939.7ms; binary 5.28MiB; CI 3 OS but macOS unsigned, Termux untested. yt packaged everywhere, slow |
| **Total** | **100** | **73** | **79** | |

## vs Neon estimate (mh 37 / yt 85)

Not reproduced — this feasible subset is **less strict** than Neon's full
gauntlet: gates had no members/premiere/region fixtures, PO was dummy-token
acceptance not a flagged-IP provider test, live was a 5s DVR-window download
not bounded `--live-duration` recording, embed was one attempt, ENOSPC was
RLIMIT_FSIZE not a full disk. Under those stricter definitions mh would score
materially lower (missing PO provider, playlist batch, embed, audio-lang are
real zeros) and yt-dlp higher. Direction agrees: **yt-dlp ahead on beta
features, mh ahead on speed/hostile/search**.

## Hard fails / surprises

- **mh ENOSPC unclean**: SIGXFSZ kills the process mid-download (rc=-25)
  instead of a typed error — closest thing to a hard fail; .part state after
  kill not verified.
- Harness bugs found & fixed mid-run (results discarded): stdout truncation
  broke large JSON; yt `-f worst` is unavailable no-JS (SABR) — switched to
  fair `bv*[height<=360]+ba/b` selector, which flipped yt Live 6→12.
- mh live "recording" is really DVR-window adaptive download, not a bounded
  live-record feature; no `--live-duration`.
- yt subtitle embed hit HTTP 429 (ar) — rate-limit sensitivity on subs.
- No bot-checks triggered; 20/95 budget per engine.
