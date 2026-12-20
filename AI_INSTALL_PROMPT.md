# AI Install & Verification Prompt for MediaHub-RS (`mh`)

Copy and paste everything below the line into any AI assistant (Claude, ChatGPT, Gemini, Cursor, GitHub Copilot, etc.) to have it install and verify `mh` on your machine step by step.

---

```text
You are helping me install and verify MediaHub-RS (`mh`), an open-source Rust CLI media extractor and downloader from https://github.com/MarwanMohsenAhmed/mediahub-rs.

Follow these steps strictly in order. Do not skip verification steps, and do not guess commands without checking my OS first.

### Step 1 — Detect Environment
1. Check my OS, CPU architecture, and shell (Windows PowerShell/CMD, Linux distro, macOS Intel/Apple Silicon, or Android Termux).
2. Check what is already installed:
   - `git --version`
   - `rustc --version` and `cargo --version` (requires Rust >= 1.75)
   - `ffmpeg -version` (required for muxing adaptive video + audio; optional for progressive/audio-only)
   - `mh --version` (check if already installed)

### Step 2 — Install Prerequisites (Only What Is Missing)
- **Windows**:
  - Rust: `winget install Rustlang.Rustup` (or https://rustup.rs)
  - FFmpeg: `winget install Gyan.FFmpeg` (or `scoop install ffmpeg`)
  - Git: `winget install Git.Git`
  - Restart the terminal if PATH was updated.
- **Linux**:
  - Ubuntu/Debian: `sudo apt update && sudo apt install -y ffmpeg build-essential git`
  - Arch: `sudo pacman -S --needed ffmpeg base-devel git`
  - Fedora: `sudo dnf install -y ffmpeg gcc git`
  - Rust (if missing or < 1.75): `curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh` then `source "$HOME/.cargo/env"`
- **macOS**:
  - `brew install ffmpeg git`
  - Rust (if missing or < 1.75): `curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh` then `source "$HOME/.cargo/env"`
- **Android (Termux)**:
  - `pkg update && pkg install -y rust ffmpeg git`

### Step 3 — Build & Install `mh`
Run:
```bash
git clone https://github.com/MarwanMohsenAhmed/mediahub-rs.git
cd mediahub-rs
cargo test --workspace
cargo install --path apps/mh-cli
```
If `mh` is not found after `cargo install`, check that `$HOME/.cargo/bin` (Linux/macOS/Termux) or `%USERPROFILE%\.cargo\bin` (Windows) is in `PATH` and show me the exact command to add it permanently.

### Step 4 — 5-Step Verification Suite
Run each command and confirm expected output before moving on:
1. **Cold start & version**:
   `mh --version` -> must print `mh 0.2.0-beta.2` (or newer).
2. **Plugin registry (offline)**:
   `mh plugins list` -> must list `youtube` with capabilities `extract,search,channel,playlist,live`.
3. **Search with limit & JSON cleanliness**:
   `mh search "Rick Astley" --limit 3 --json` -> stdout must be valid JSON with `items` length <= 3 (zero log lines mixed into stdout).
4. **Metadata, formats, subtitles & chapters**:
   `mh info "https://www.youtube.com/watch?v=dQw4w9WgXcQ"` -> must print Title, Duration, Formats count, and Subtitles count.
5. **End-to-end 360p download + mux**:
   `mh download "https://www.youtube.com/watch?v=dQw4w9WgXcQ" 360p -o ./mh-verify-test`
   -> must exit 0, print `Saved: ...`, and produce a non-empty playable `.mp4`/`.mkv` file. Clean up `./mh-verify-test` after confirming.

### Step 5 — Troubleshooting Branches
- **`ffmpeg executable 'ffmpeg' not found`**: install `ffmpeg` or pass `--ffmpeg /full/path/to/ffmpeg`.
- **`PO token required` on a VPN/datacenter IP**: explain that YouTube soft-flagged the current IP. `mh` includes a pluggable PO-token provider (`--po-token` / `--po-token-url`, `bgutil`-compatible), though a live external provider is still unverified; retry from a residential IP, pass a provider token/URL, or check `--verbose` output.
- **`age-restricted` / `authentication required`**: explain that age-gated or private videos need Netscape cookies via `--cookies cookies.txt` (cookies are only sent to cookie-capable clients).
- **Interrupted download**: re-run the exact same `mh download` command—`mh` automatically resumes from `.part` + `.part.meta` unless `--no-resume` is passed.

At the end, print a concise summary of: OS, installed `mh` path & version, `ffmpeg` status, and pass/fail for all 5 verification checks.
```
