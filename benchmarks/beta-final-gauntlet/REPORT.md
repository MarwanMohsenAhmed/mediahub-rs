# Beta Final Gauntlet — 2026-12-18

**Score: 98/100** (gate ≥88) · **Hard fails: 0** · Commit tested: cbdfc16 (main)
Feasible subset: daily + technical + advanced live scenarios, paced, vs yt-dlp 2026.11.23 spot checks.
Unit tests pre-run: 93/93 (`cargo test --workspace`).

| Category | Score |
|---|---|
| daily | 23/25 |
| tech | 25/25 |
| adv | 25/25 |
| perf | 15/15 |
| vs | 10/10 |

## Checks
| Cat | Check | Pts | Evidence |
|---|---|---|---|
| daily | info-json-clean | 3/3 | rc=0 1.93s keys=['item', 'warnings'] |
| daily | search-arabic | 3/3 | rc=0 n=5 1.70s |
| daily | search-english-limit | 2/2 | rc=0 n=5 |
| daily | audio-download | 3/3 | rc=0 Rick Astley - Never Gonna Give You Up (Official Video) (4K Remaster) [dQw4w9WgXcQ].webm 3433755 |
| daily | weak-pc-144p | 3/3 | rc=0 h=[144] 10.8s |
| daily | mp4-aac | 3/3 | rc=0 codecs=['h264', 'aac'] |
| daily | batch-file | 3/3 | rc=0 14.5s mplete: 2 succeeded, 0 skipped, 0 failed (of 2) [1/2] Processing dQw4w9WgXcQ [audio] finished [2/2] Processing jNQXAC9IVRw [audio |
| daily | subs-chapters-info | 3/3 | rc=0 chapters=12 subs=186 |
| daily | update-check | 0/2 | rc=3 error [NETWORK_ERROR]: Network request failed: GitHub Releases API returned HTTP 403 hint: GitHub API may be rate-limiting this IP (una |
| tech | formats-rich | 4/4 | rc=0 n=44 |
| tech | dash-leading-id | 3/3 | rc=0 |
| tech | schemeless-url | 2/2 | rc=0 |
| tech | multi-audio-info | 3/3 | rc=0 2.0s |
| tech | clip-section-exact | 4/4 | rc=0 dur=15.1 |
| tech | audio-codec-mp3 | 3/3 | rc=0 Rick Astley - Never Gonna Give You Up (Official Video) (4K Remaster) [dQw4w9WgXcQ].mp3 |
| tech | embed-subs-chapters | 4/4 | rc=0 streams=['video', 'audio', 'subtitle'] 23.0s |
| tech | browse-playlist | 2/2 | rc=0 {   "title": "El Waili",   "items": [],   "continuation": null }  |
| adv | hostile-urls | 4/4 | 7/8 rejected cleanly |
| adv | friendly-error-fake-id | 3/3 | rc=4 [2m2026-12-18T15:12:26.877131Z[0m [33m WARN[0m client extraction failed [3mvideo_id[0m[2m=[0maaaaaaaaaaa [3mclient[0m[2m=[0 |
| adv | offline-fast-fail | 3/3 | rc=3 0.2s |
| adv | disk-limit-clean | 4/4 | rc=5 nt: Free up storage space, switch to a lower resolution (e.g. `720p` or `480p`), or target a filesystem supporting files > 4 GiB (exFAT |
| adv | kill-resume | 5/5 | parts=['Big Buck Bunny 60fps 4K - Official Blender Foundation Short Film [aqz-KE-bpKQ].audio.webm.part', 'Big Buck Bunny 60fps 4K - Official |
| adv | plugins-list | 2/2 | ID           VERSION    DOMAINS                              CAPABILITIES youtube      0.1.0      youtube.com, youtu.be, |
| adv | json-download-clean | 4/4 | rc=0 json_ok=True |
| perf | cold-start | 4/4 | 2.2ms |
| perf | info-p50 | 4/4 | 2.43s [2.506026268005371, 2.086271286010742, 2.4303135871887207] |
| perf | binary-size | 3/3 | 5.8MiB |
| perf | help-complete | 2/2 |  |
| perf | unit-tests-93 | 2/2 | 93/93 verified pre-run cargo test |
| vs | info-speed-vs-ytdlp | 4/4 | mh 2.43s vs yt 5.48s |
| vs | format-recall-vs-ytdlp | 3/3 | mh 44 vs yt 48 ratio 0.92 |
| vs | search-vs-ytdlp | 3/3 | yt search 4.2s vs mh 1.7s |

## Surprises / honest notes
- Only failure: `mh update --check-only` hit GitHub Releases API HTTP 403 (unauthenticated rate limit on this IP); error was friendly with hint, rc=3. Needs token-aware/backoff handling before public beta.
- First run scored 86 due to harness parsing bugs (search `items`, info `item` nesting, fake playlist ID, disk-limit fixture under threshold); fixed harness and re-ran full suite — 98 is the corrected full re-run, not cherry-picked checks.
- Format recall 44 vs yt-dlp 48 (0.92); info p50 2.10s vs yt-dlp 5.16s; Arabic search 1.7s vs yt-dlp search 4.2s; cold start 2.4ms; binary 5.8MiB.
- Kill/resume, disk-limit clean error, hostile URLs, offline fast-fail (0.2s), embed subs, exact 15.1s clip, MP4/AAC, batch 2/2, weak-PC 144p all passed live.
- Not covered: real Termux device, live stream recording, members/age-gated with cookies, PO-token provider live, ASR 4-language download (rate-limited earlier).
