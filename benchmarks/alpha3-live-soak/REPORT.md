# Alpha.3 Live Soak — 2026-12-18

Varied searched videos (El Waili/NASA/cooking/football/TED/anime/Cairokee) + all-quality matrix + subtitles/dubs + kill/resume. Downloads in `alpha3-soak-downloads/` (not committed).

| Case | Video | Preset/extra | rc | sec | bytes | streams |
|---|---|---|---:|---:|---:|---|
| varied-el-waili | ryPoN3rxFWk | 144p  | 0 | 9.34 | 5,403,001 | video:h264:256x144; audio:opus:x |
| varied-nasa-rocket-launch | zctTKdQcmVA | 240p  | 0 | 13.07 | 6,703,126 | video:h264:426x240; audio:opus:x |
| varied-cooking-pasta-recipe | UYhKDweME3A | 360p  | 0 | 10.94 | 5,919,671 | video:h264:640x360; audio:opus:x |
| varied-football-highlights | -H0R6mmfA80 | 480p  | 2 | 0.0 | 0 |  |
| varied-ted-talk-short | 1qq7lDL-bzY | 720p  | 0 | 29.04 | 26,148,230 | video:h264:1280x720; audio:opus:x |
| varied-anime-trailer | XXZx-Qpyja4 | 1080p  | 0 | 29.08 | 32,402,209 | video:h264:1920x1080; audio:opus:x |
| varied-cairokee | G7W-wsx4Mec | progressive  | 1 | 1.89 | 0 |  |
| rick-144p | dQw4w9WgXcQ | 144p  | 0 | 11.11 | 5,463,443 | video:h264:256x144; audio:opus:x |
| rick-240p | dQw4w9WgXcQ | 240p  | 0 | 15.49 | 7,716,280 | video:h264:426x240; audio:opus:x |
| rick-360p | dQw4w9WgXcQ | 360p  | 0 | 16.07 | 11,797,212 | video:h264:640x360; audio:opus:x |
| rick-480p | dQw4w9WgXcQ | 480p  | 0 | 18.78 | 17,509,736 | video:h264:854x480; audio:opus:x |
| rick-720p | dQw4w9WgXcQ | 720p  | 0 | 26.85 | 29,862,143 | video:h264:1280x720; audio:opus:x |
| rick-1080p | dQw4w9WgXcQ | 1080p  | 0 | 58.11 | 84,319,649 | video:h264:1920x1080; audio:opus:x |
| rick-best | dQw4w9WgXcQ | best  | 0 | 202.44 | 362,044,717 | video:vp9:3840x2160; audio:opus:x |
| rick-progressive | dQw4w9WgXcQ | progressive  | 1 | 2.55 | 0 |  |
| rick-audio | dQw4w9WgXcQ | audio  | 0 | 5.83 | 3,433,755 | audio:opus:x |
| rick-f137-251 | dQw4w9WgXcQ | best -f 137+251 | 0 | 55.86 | 84,319,649 | video:h264:1920x1080; audio:opus:x |
| rick-f18 | dQw4w9WgXcQ | best -f 18 | 1 | 2.54 | 0 |  |
| subs-embed | aircAruvnKk | 360p --write-subs --write-auto-subs --sub-langs en,ar,es --embed-subs --embed-chapters | 0 | 34.95 | 26,843,327 | video:h264:640x360; audio:opus:x; subtitle:subrip:x; subtitle:subrip:x; subtitle:subrip:x; subtitle:subrip:x; subtitle:subrip:x |
| subs-auto-srt | dQw4w9WgXcQ | 144p --write-auto-subs --sub-langs ar,fr,de,ja --sub-format srt | 0 | 24.13 | 5,463,443 | video:h264:256x144; audio:opus:x |
| dub-es | 0e3GPea1Tyg | 360p --audio-lang es | 1 | 2.69 | 0 |  |
| dub-ar | 0e3GPea1Tyg | 360p --audio-lang ar | 0 | 66.61 | 103,456,854 | video:h264:640x360; audio:opus:x |
| dub-hi | 0e3GPea1Tyg | 360p --audio-lang hi | 0 | 63.55 | 103,507,427 | video:h264:640x360; audio:opus:x |
| dub-orig | 0e3GPea1Tyg | 360p --audio-lang orig | 0 | 63.94 | 102,497,474 | video:h264:640x360; audio:opus:x |
| resume | aqz-KE-bpKQ | 1080p  | 0 | 140.33 | 292,221,347 | video:h264:1920x1080; audio:opus:x |

## Retries / findings

- Football `-H0R6mmfA80`: bare ID starting with `-` rejected by CLI arg parser (rc=2); full URL download succeeded 480p. Real CLI bug for dash-leading IDs.
- Progressive: no progressive format on Cairokee, Rick, or Me at the zoo via current clients (typed error, rc=1); `-f 18` likewise unavailable. Progressive path effectively dead on tested videos.
- Dub es first attempt: PO-token bot check; retry at 144p succeeded. ar/hi/orig succeeded first try (360p, ~103 MB each).
- Subtitles embed: MKV has 12 chapters + 5 subtitle streams (ara/eng/eng/spa/spa); sidecar srt en/ar/es manual + en/es auto (ar auto missing). Auto-translated srt ar/fr/de/ja yielded only fr sidecar.
- Resume: killed 1080p Big Buck Bunny mid-download (.part+.part.meta, preallocated 282,209,171 B video part); rerun 140.33s final 292,221,347 B ffprobe-valid. 1 MiB range chunks + bitmap meta = parts/resume yes.
- Best = 2160p vp9 362,044,717 B in 202.44s. 144p..1080p exact heights h264+opus; audio opus; -f 137+251 valid.
- Totals: 25 harness cases, 20 rc=0 before retries (football URL + es retry then succeeded).
