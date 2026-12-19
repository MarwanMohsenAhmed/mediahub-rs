---
name: mediahub-cli
description: Operate the MediaHub-RS (`mh`) CLI to inspect, search, browse, and download YouTube media, formats, subtitles (VTT/SRT), chapters, and HLS streams with clean JSON output and resumable downloads.
---

# Operating MediaHub-RS (`mh`)

Use `mh` as a fast, zero-Python Rust CLI for YouTube metadata extraction, search, channel/playlist browsing, subtitle downloading, and resumable video/audio downloads.

## Core Rules
- **Machine-readable output**: Always pass `--json` when parsing `info`, `formats`, `search`, `browse`, or `plugins list` programmatically. `stdout` emits pure JSON; all progress bars, warnings, and logs go strictly to `stderr`.
- **Check installation first**: Run `mh --version` and `mh plugins list` before issuing network commands.
- **No cookies by default**: Omit `--cookies` unless the user explicitly provides a Netscape `cookies.txt` for age-restricted or private content. `mh` automatically isolates cookies away from cookie-free native clients (`VISIONOS`, `IOS_PRODUCER`, `ANDROID_VR`).
- **Resume safety**: Never delete `.part` or `.part.meta` files manually on transient errors—re-running the same `mh download` command resumes automatically from completed 1 MiB chunks.

---

## Command Reference

### 1. Inspect Metadata, Subtitles & Chapters
```bash
mh info "<url>"
mh info --json "<url>"
```
Key `--json` fields (`ExtractResult`):
- `item.id`, `item.title`, `item.channel_name`, `item.duration_secs`, `item.is_live`, `item.upload_date`
- `item.formats[]`: `format_id` (YouTube itag), `container`, `width`, `height`, `fps`, `bitrate_bps`, `video_codec`, `audio_codec`, `has_video`, `has_audio`, `is_hls`, `provenance.client_name`
- `item.subtitles[]`: `lang`, `name`, `url`, `is_auto` (`true` = ASR auto-caption), `ext`
- `item.chapters[]`: `title`, `start_secs`, `end_secs`
- `warnings[]`: non-fatal fallback or skipped-format notes

### 2. List Stream Formats
```bash
mh formats "<url>"
mh formats --json "<url>"
```
Expanded HLS tracks appear with `is_hls: true` (`hls-video` / `hls-audio` in table view) alongside direct adaptive/progressive streams.

### 3. Search & Browse (Paginated)
```bash
mh search "<query>" --limit 10 --json
mh search "<query>" --continuation "<token>" --limit 10 --json
mh browse "<channel-or-playlist-url>" --limit 20 --json
mh browse "<channel-or-playlist-url>" --continuation "<token>" --limit 20 --json
```
`FeedPage` JSON contains `title`, `items[]` (`id`, `kind` = `video|channel|playlist|live`, `url`, `title`, `channel_name`, `duration_text`), and `continuation`.
- When chaining `search` -> `info`/`download`, filter `items` to `kind == "video"` or `"live"` (do not pass `UC*` channel IDs to `mh info`).

### 4. Download Media, HLS & Subtitles
```bash
mh download "<url>" [preset] [options]
```
**Presets**:
- `best` *(default)* — highest resolution video + best audio (muxed via `ffmpeg -c copy`), or progressive if equal/better; falls back to expanded HLS if no direct stream exists.
- `1080p`, `720p`, `480p`, `360p` (any `<height>p` >= 144) — caps vertical resolution.
- `progressive` — single muxed video+audio file (no `ffmpeg` needed).
- `audio` — best audio-only stream (`opus` preferred over `m4a`).

**Useful Options**:
- `-o, --output <dir>` — output directory (default `.`)
- `-j, --concurrency <N>` — concurrent 1 MiB byte-range / HLS fragment workers (default `4`)
- `--ffmpeg <path>` — custom `ffmpeg` binary path
- `--no-resume` — discard existing `.part`/`.part.meta` and start fresh
- `--write-subs` — download manual subtitle tracks
- `--write-auto-subs` — download auto-generated (ASR) subtitle tracks
- `--sub-langs <list>` — comma-separated BCP-47 codes (e.g. `en,ar`) or `all` (default `en`)
- `--sub-format <fmt>` — `vtt` *(default)* or `srt` (built-in WebVTT → SRT converter)
- `--cookies <path>` — Netscape `cookies.txt` file
- `--cache-dir <dir>` — custom disk cache directory (default `./.mediahub-cache`)
- `-v, --verbose` — debug logs on `stderr`

**Examples**:
```bash
# 1080p video + English & Arabic SRT subtitles
mh download "https://www.youtube.com/watch?v=dQw4w9WgXcQ" 1080p \
  --write-subs --write-auto-subs --sub-langs en,ar --sub-format srt -o ./out

# Audio-only download
mh download "https://www.youtube.com/watch?v=dQw4w9WgXcQ" audio -o ./out
```

---

## Troubleshooting & Typed Errors

`mh` exits `0` on success and `1` on failure with a typed `error: ...` line on `stderr`:

| Error Prefix | Cause | Agent Action |
|---|---|---|
| `invalid URL:` | Malformed URL or non-video ID (e.g. channel ID passed to `info`) | Fix URL or use `mh browse` for channels/playlists |
| `unsupported domain:` | Site has no registered plugin | Check `mh plugins list`; Alpha supports YouTube only |
| `age-restricted:` | Video requires age verification | Ask user for `--cookies cookies.txt`; do not retry anonymously |
| `authentication required:` | Private or members-only video | Requires authorized `--cookies cookies.txt` |
| `PO token required:` | Upstream bot/PO-token gate on current IP | Retry later or from non-flagged IP, or pass `--po-token` / `--po-token-url` (`bgutil`-compatible pluggable provider; live external provider still unverified) |
| `decipher required:` / `SABR required:` | Stream requires JS decipher or SABR | Not yet supported in Alpha; report limitation clearly |
| `network error (status None):` | Offline, DNS failure, or dead proxy (fast-fails in <1s) | Check connectivity/proxy settings |
| `corrupt or incomplete download:` | 0-byte body, truncated stream, bad `Content-Range`, or invalid container magic bytes | Re-run `mh download` (`.part`/`.part.meta` preserved on transient chunk failure) |
| `ffmpeg executable 'ffmpeg' not found` | Missing `ffmpeg` in `PATH` | Pass `--ffmpeg <path>`, install `ffmpeg`, or use `progressive`/`audio` preset |
