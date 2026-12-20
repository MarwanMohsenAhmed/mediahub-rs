---
name: mediahub-cli
description: Operate the MediaHub-RS (`mh`) CLI to inspect, search, browse, and download YouTube media, formats, subtitles (VTT/SRT), chapters, and HLS streams with clean JSON output and resumable downloads.
---

# Operating MediaHub-RS (`mh`)

Use `mh` as a fast, zero-Python Rust CLI for YouTube metadata extraction, search, channel/playlist browsing, subtitle downloading, and resumable video/audio downloads.

## Core Rules
- **Machine-readable output**: Always pass `--json` when parsing `info`, `formats`, `search`, `browse`, `download`, `update`, or `plugins list` programmatically. `stdout` emits pure JSON; all progress lines, warnings, and logs go strictly to `stderr`.
- **Check installation first**: Run `mh --version` and `mh plugins list` before issuing network commands.
- **No cookies by default**: Omit `--cookies` / `--cookies-from-browser` unless the user explicitly asks for age-restricted or private content. `mh` automatically isolates cookies away from cookie-free native clients (`VISIONOS`, `IOS_PRODUCER`).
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
- When chaining `search` -> `info`/`download`, filter `items` to `kind == "video"` (or pass live single-video URLs directly to `mh download`; playlist/channel browse currently downloads `video` cards).

### 4. Download Media, HLS & Subtitles
```bash
mh download "<url>" [preset] [options]
```
**Presets & Selectors**:
- `best` *(default)* — highest resolution video + best audio (pure-Rust native copy-merge for WebM and non-fragmented MP4/M4A via `mh-mux`, otherwise `ffmpeg -c copy`), or progressive if equal/better; falls back to expanded HLS if no direct stream exists.
- `1080p`, `720p`, `480p`, `360p` (any `<height>p` >= 144) — caps vertical resolution.
- `progressive` — single muxed video+audio file (no `ffmpeg` needed).
- `audio` — best audio-only stream (`opus` preferred over `m4a`).
- `-f, --format <expr>` & `-S, --format-sort <spec>` — yt-dlp-style selector expressions (e.g. `bestvideo[height<=720]+bestaudio/best`, `137+140`).

**Useful Options**:
- `-o, --output <dir-or-template>` — output directory (default `.`) or template (`"%(title)s [%(id)s].%(ext)s"`)
- `-j, --concurrency <N>` — concurrent byte-range / HLS fragment workers (default `4`)
- `--merge-format <auto|mp4|mkv|webm>` — output container
- `--audio-lang <code>` / `--audio-codec <copy|opus|aac|mp3|flac>` — audio selection/transcode
- `--download-sections <*start-end>` — exact clip cut via `ffmpeg`
- `--batch-file <path>` / `--playlist-items <spec>` / `--download-archive <path>` — batch & playlist controls
- `--simulate` / `--skip-download` / `--print <template>` — inspect without downloading media
- `--write-info-json` / `--write-thumbnail` / `--write-description` — metadata sidecars
- `--weak-pc` — low-memory mode (reduced concurrency, avoids AV1)
- `--live-duration <secs>` — stop continuous live HLS recording after N seconds
- `--proxy <url>` / `--socket-timeout <secs>` / `--retries <n>` / `--limit-rate <rate>` / `--sleep-interval <secs>`
- `--ffmpeg <path>` — custom `ffmpeg` binary path
- `--no-resume` — discard existing `.part`/`.part.meta` and start fresh
- `--write-subs` — download manual subtitle tracks
- `--write-auto-subs` — download auto-generated (ASR) subtitle tracks
- `--embed-subs` / `--embed-chapters` — embed subtitles/chapters via `ffmpeg`
- `--sub-langs <list>` — comma-separated BCP-47 codes (e.g. `en,ar`) or `all` (default `en`)
- `--sub-format <fmt>` — `vtt` *(default)*, `srt` (built-in WebVTT → SRT converter), or `json3`
- `--cookies <path>` — Netscape `cookies.txt` file
- `--cookies-from-browser <browser[:profile]>` — import cookies from `chrome|edge|brave|firefox` (Chrome 80+ Windows `Local State` AES-256-GCM supported; `v20` App-Bound skipped with actionable error)
- `--cache-dir <dir>` — custom disk cache directory (default: OS/Termux user cache dir)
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

`mh` exits `0` on success and `1..=6` on failure (`1` general, `2` invalid input, `3` network/rate-limit, `4` unavailable/auth/age/PO-token, `5` disk limit, `6` corrupt download) with a typed `error [CODE]: ...` line (and optional `hint:`) on `stderr` (or JSON error object in `--json` mode):

| Error Prefix / Code | Cause | Agent Action |
|---|---|---|
| `INVALID_URL` / `invalid URL:` | Malformed URL or non-video ID (e.g. channel ID passed to `info`) | Fix URL or use `mh browse` for channels/playlists |
| `UNSUPPORTED_DOMAIN` | Site has no registered plugin | Check `mh plugins list`; currently YouTube only |
| `AGE_RESTRICTED` | Video requires age verification | Ask user for `--cookies` or `--cookies-from-browser`; do not retry anonymously |
| `AUTH_REQUIRED` | Private or members-only video | Requires authorized cookies |
| `PO_TOKEN_REQUIRED` | Upstream bot/PO-token gate on current IP | Retry later or from non-flagged IP, or pass `--po-token` / `--po-token-url` (`bgutil`-compatible pluggable provider with context-aware `Player`/`Gvs` bindings) |
| `DECIPHER_REQUIRED` / `SABR_REQUIRED` | Cipher solver failed or stream is SABR-only | Embedded QuickJS solver runs automatically for cipher-only formats; SABR-only streams remain unsupported |
| `NETWORK_ERROR` | Offline, DNS failure, or dead proxy (fast-fails in <1s) | Check connectivity/proxy settings |
| `CORRUPT_DOWNLOAD` | 0-byte body, truncated stream, bad `Content-Range`, or invalid container magic bytes | Re-run `mh download` (`.part`/`.part.meta` preserved on transient chunk failure) |
| `DISK_LIMIT` | Disk full, quota exhausted, or file-size limit (`RLIMIT_FSIZE`) | Free space or pick a lower resolution |
| `ffmpeg executable 'ffmpeg' not found` | Missing `ffmpeg` in `PATH` | Pass `--ffmpeg <path>`, install `ffmpeg`, or use progressive/audio/native WebM+MP4 copy-merge |
