# Alpha.4 verification — 2026-12-18

Applied Neon replacement zip after deleting downloader.rs/player.rs monoliths.
Module splits: downloader/{mod,range,part_meta,hls,subtitles,io,tests},
player/{mod,formats,subtitles,chapters,playability,tests}, CLI split.
Fixes during apply: missing imports/visibility, HostServices coercion,
clippy unused imports, progressive selector excluding HLS master (was picking
80MB HLS .ts; now clear Unavailable when no true progressive).

- fmt/clippy -D warnings clean; 71/71 tests.
- Dash ID: `mh --json info -H0R6mmfA80` rc=0 correct video.
- ASR subs ar/fr/de/ja: 1/4 saved (de), 3x HTTP 429 after retries;
  warnings now explicit in JSON (was silent). Timedtext IP rate-limit.
- Progressive: no true progressive from JS-less clients; clear error.
- Info p50 3.41s on 7 fixtures (network degraded; yt-dlp info 6.62s,
  search 1.68s) — p50<=1.4 gate NOT met in this environment.
- Full three-harness rerun aborted after ~6min (slow network/429);
  progression unchanged from alpha.3: old 84, alpha 88, gauntlet 82.
- No hard fails (no corruption/panic/stdout pollution).
Decision: push unstable/main code, NO alpha.4 release until ASR/info gates
re-verify on a non-rate-limited network.
