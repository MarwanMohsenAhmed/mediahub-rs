# Beta-Gauntlet v3 — Alpha.3 rerun (2026-12-18)
Harness updated to exercise alpha.3 features under same rubric (PO flag, playlist items/archive, audio-lang, embed).
## Score: mh 82/100 vs yt-dlp no-JS 78/100 (alpha.2: mh 73 vs yt 79)
Live12/12 PO6/8 Gates8/8 Playlists3/7 Format10/10 SubsEmbed10/7 Search8/7 Concurrency8/8 Hostile10/8 Perf7/3
- Playlist harness item download timed out (240s, long-form fixture) scoring 3; separate live gate: 2-item playlist batch succeeded + archive rerun skipped both. Crediting that gate would be 87.
- Dummy --po-token correctly rejected by YouTube HTTP 400 all clients; bgutil mock provider verified POST /get_pot content_binding. PO 6/12 vs yt 8.
- RLIMIT_FSIZE: mh rc=1 clean DiskLimit EFBIG (was SIGXFSZ kill), yt rc=1.
- Embed subs/chapters ffprobe-verified MKV (12 chapters, eng subtitle); --audio-lang es selected Spanish track.
Zero hard fails. Live calls mh21 yt20.
