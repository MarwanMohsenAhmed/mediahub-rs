<div align="center">

<!-- Animated wave header -->
<img src="https://capsule-render.vercel.app/api?type=waving&color=0:0f172a,50:1e293b,100:0ea5e9&height=180&section=header&text=MediaHub-RS&fontSize=64&fontColor=ffffff&animation=fadeIn&fontAlignY=38&desc=The%20plugin-based%20media%20extractor%20written%20in%20Rust&descAlignY=58&descSize=18" alt="MediaHub-RS" />

<!-- Animated typing subtitle -->
<a href="https://github.com/MarwanMohsenAhmed/mediahub-rs">
  <img src="https://readme-typing-svg.demolab.com?font=JetBrains+Mono&weight=600&size=20&duration=2600&pause=900&color=0EA5E9&center=true&vCenter=true&width=720&lines=Fast+startup.+No+Python.+No+GC+pauses.;One+plugin+per+site.+One+launcher+for+all.;Direct-URL+InnerTube+extraction+with+provenance.;Built+for+weak+PCs+first.;FUCK+YOU+PYTHON+%F0%9F%96%95" alt="Typing animation" />
</a>

<p>
  <img src="https://img.shields.io/badge/Rust-Edition%202021-orange?style=for-the-badge&logo=rust&logoColor=white" alt="Rust" />
  <img src="https://img.shields.io/badge/Async-Tokio-000000?style=for-the-badge&logo=tokio&logoColor=white" alt="Tokio" />
  <img src="https://img.shields.io/badge/TLS-Rustls%20(No%20OpenSSL)-22c55e?style=for-the-badge" alt="Rustls" />
  <img src="https://img.shields.io/badge/Platform-Windows%20%7C%20Linux-3b82f6?style=for-the-badge" alt="Platforms" />
  <img src="https://img.shields.io/badge/License-MIT-a855f7?style=for-the-badge" alt="MIT" />
</p>

</div>

**MediaHub-RS** is Phase 0 of a modular, plugin-based `yt-dlp` successor and desktop
media launcher written in Rust. Instead of one monolith carrying ~1,700 site
extractors, MediaHub-RS is a tiny typed core plus one plugin per site, launched
by a lightweight launcher that runs small per-site apps.

> **Performance is the product.** Native startup in milliseconds, no interpreter,
> no garbage-collector pauses, O(1) domain routing, and direct-URL extraction
> clients chosen so the fast path never waits on a JavaScript decipherer.

---

## Architecture

```mermaid
flowchart TB
    CLI["mh-cli<br/>fast CLI frontend"] --> CORE
    LAUNCHER["mh-launcher<br/>manifest scanner + process launcher"] --> TYPES
    CORE["mh-core<br/>O(1) DomainRouter · PluginRegistry · Dispatcher · FormatSelector"] --> NET
    CORE --> YT["mh-plugin-youtube<br/>InnerTube client matrix"]
    NET["mh-net<br/>reqwest + rustls · Netscape cookies · retry/backoff"] --> CACHE["mh-cache<br/>disk KV cache with TTL"]
    YT --> TYPES["mh-types<br/>SitePlugin trait · typed errors · manifests"]
    CLI --> DL["mh-dl<br/>.part resume · concurrent ranges · progress · ffmpeg mux"]
    DL --> NET
    DL --> CORE
```

### Workspace layout

| Crate / App | Role | Key highlights |
|---|---|---|
| `crates/mh-types` | Plugin contract | `SitePlugin` + `HostServices` traits, typed `PluginError`, format provenance, manifests |
| `crates/mh-cache` | Disk KV cache | SHA-256 filenames, per-entry TTL, atomic replace, corruption recovery |
| `crates/mh-net` | Networking | `reqwest` + rustls (no OpenSSL), Netscape `cookies.txt`, bounded retry/backoff |
| `crates/mh-core` | Core dispatcher | O(1) domain router, plugin registry, format selection presets |
| `crates/mh-dl` | Downloader | `.part` resume, concurrent byte ranges, fragments, progress channel, ffmpeg mux |
| `plugins/mh-plugin-youtube` | YouTube plugin | InnerTube matrix `ANDROID_VR → IOS → TV → WEB`, search + browse pagination |
| `apps/mh-cli` | `mh` CLI | `info` · `formats` · `search` · `browse` · `download` · `plugins list` |
| `apps/mh-launcher` | Launcher core | TOML manifest scan/list/launch, built-in plugin listing |

### Design rules

- **Typed contract, not a dict.** Plugins return `MediaItem` / `MediaCard` /
  `FeedPage` values with per-format provenance (which client produced the URL,
  when, and whether it was a direct URL).
- **Explicit typed errors, no silent failures.** Signature cipher
  (`DecipherRequired`), PO token (`PoTokenRequired`), and SABR
  (`SabrRequired`) are first-class errors, so the fallback matrix knows exactly
  when to try the next client.
- **Host services boundary.** Plugins never build their own HTTP client; they
  call `&dyn HostServices` so cookies, retries, TLS, and disk caching are
  handled centrally by the host.
- **Weak-device first.** Small memory footprint, virtualized-UI-ready card
  models, and codec ranking that prefers hardware-decodable streams.
- **No DRM circumvention.** Protected streams are reported, never decrypted.

---

## Quickstart

```bash
# Build everything
cargo build --release

# Run formatting, strict Clippy, and all unit tests
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
cargo test

# List registered plugins (zero network startup)
cargo run -p mh-cli -- plugins list

# Search YouTube
cargo run -p mh-cli -- search "El Waili" --limit 5

# Inspect video metadata
cargo run -p mh-cli -- info "https://www.youtube.com/watch?v=dQw4w9WgXcQ"

# List all formats with client provenance
cargo run -p mh-cli -- formats "https://www.youtube.com/watch?v=dQw4w9WgXcQ"

# Download using a preset: best | progressive | audio | 1080p | 720p
cargo run -p mh-cli -- download "https://www.youtube.com/watch?v=dQw4w9WgXcQ" 720p -o downloads

# Pass Netscape cookies.txt for age-restricted or member content
cargo run -p mh-cli -- --cookies cookies.txt info "https://www.youtube.com/watch?v=dQw4w9WgXcQ"
```

### Launcher

```bash
# Generate a starter manifest in ./manifests/mh-cli.toml
cargo run -p mh-launcher -- init-sample

# Scan manifests and list all apps + built-in plugins
cargo run -p mh-launcher -- scan
cargo run -p mh-launcher -- list

# Launch an installed app/tool by manifest ID
cargo run -p mh-launcher -- launch mh-cli
```

A launcher manifest (`manifests/mh-cli.toml`) looks like:

```toml
id = "mh-cli"
name = "MediaHub CLI"
version = "0.1.0"
kind = "tool"
executable = "mh"
args = ["plugins", "list"]
domains = ["youtube.com", "youtu.be"]
description = "Built-in MediaHub CLI extractor and downloader"
```

---

## Writing a site plugin

Implement one trait; the core handles routing, networking, caching, format
selection, and downloading:

```rust
use async_trait::async_trait;
use mh_types::{
    ExtractResult, FeedPage, HostServices, PluginManifest, PluginResult, SitePlugin,
};

pub struct MySitePlugin {
    manifest: PluginManifest,
}

#[async_trait]
impl SitePlugin for MySitePlugin {
    fn manifest(&self) -> &PluginManifest {
        &self.manifest
    }

    fn can_handle(&self, url: &str) -> bool {
        url.contains("example.com")
    }

    async fn extract(
        &self,
        url: &str,
        host: &dyn HostServices,
    ) -> PluginResult<ExtractResult> {
        // 1. Fetch via host.http(...) — cookies/retries/TLS are handled for you.
        // 2. Parse defensively; never unwrap upstream JSON.
        // 3. Return typed MediaItem + formats with provenance.
        todo!()
    }

    async fn search(
        &self,
        query: &str,
        continuation: Option<&str>,
        host: &dyn HostServices,
    ) -> PluginResult<FeedPage> {
        todo!()
    }

    async fn browse(
        &self,
        url_or_id: &str,
        continuation: Option<&str>,
        host: &dyn HostServices,
    ) -> PluginResult<FeedPage> {
        todo!()
    }
}
```

Register it in the app composition root:

```rust
let mut registry = PluginRegistry::new();
registry.register(Arc::new(YouTubePlugin::new()));
registry.register(Arc::new(MySitePlugin::new()));
```

---

## Performance targets

| Metric | Target | Why |
|---|---|---|
| CLI startup (`plugins list`) | < 50 ms | No interpreter, no extractor fan-out |
| Domain routing | O(1) | Host hash lookup + parent-suffix walk |
| Player extraction (direct-URL client) | < 600 ms warm | One InnerTube request, no JS decipher |
| Search page | < 1 s warm | Single InnerTube request, defensive parsing |
| Download | Line speed | Concurrent ranges + `.part` resume |
| Idle memory | Tens of MB | No embedded runtime, no WebView |

---

## Roadmap

- **Phase 0 (this repo):** typed core, YouTube plugin (extract/search/browse),
  downloader with resume + mux, CLI, launcher core, CI.
- **Phase 1:** more first-party plugins (Twitch, SoundCloud), subtitle/chapter
  extraction, download queue persistence, upstream-breakage canary tests.
- **Phase 2:** out-of-process / WASM plugin sandboxing for third-party plugins,
  optional JS decipher + PO-token provider plugins, SABR protocol support.
- **Phase 3:** native desktop MediaHub Launcher GUI (GPUI / Qt) with live card
  grids, thumbnail caching, and in-app playback.

---

## License

MIT — see [LICENSE](LICENSE).

<div align="center">

<img src="https://capsule-render.vercel.app/api?type=waving&color=0:0ea5e9,50:1e293b,100:0f172a&height=110&section=footer&animation=fadeIn" alt="footer" />

</div>
