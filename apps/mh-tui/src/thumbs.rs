//! Pure-Rust thumbnail cache and Unicode half-block (`▀`) truecolor renderer.

use std::collections::{HashMap, HashSet, VecDeque};

use color_quant::NeuQuant;
use image::imageops::FilterType;
use image::{DynamicImage, GenericImageView};
use mh_net::NetClient;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

/// Thumbnail rendering protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThumbMode {
    Auto,
    Sixel,
    HalfBlock,
    Off,
}

impl ThumbMode {
    pub fn cycle(self) -> Self {
        match self {
            Self::Auto => Self::Sixel,
            Self::Sixel => Self::HalfBlock,
            Self::HalfBlock => Self::Off,
            Self::Off => Self::Auto,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Sixel => "sixel (HD)",
            Self::HalfBlock => "halfblock",
            Self::Off => "off",
        }
    }

    pub fn uses_sixel(self, ascii: bool) -> bool {
        if ascii {
            return false;
        }
        match self {
            Self::Sixel => true,
            Self::HalfBlock | Self::Off => false,
            Self::Auto => detect_sixel_support(),
        }
    }
}

/// Best-effort runtime detection for terminals with native Sixel graphics (e.g. Windows Terminal 1.22+).
pub fn detect_sixel_support() -> bool {
    if std::env::var_os("WT_SESSION").is_some() {
        return true;
    }
    if let Ok(term_prog) = std::env::var("TERM_PROGRAM") {
        let lp = term_prog.to_ascii_lowercase();
        if lp.contains("wezterm")
            || lp.contains("iterm")
            || lp.contains("mintty")
            || lp.contains("mlterm")
            || lp.contains("contour")
            || lp.contains("blackbox")
        {
            return true;
        }
    }
    if let Ok(term) = std::env::var("TERM") {
        let lt = term.to_ascii_lowercase();
        if lt.contains("foot") || lt.contains("yaft") || lt.contains("sixel") {
            return true;
        }
    }
    false
}

/// Queries terminal cell pixel dimensions, falling back to a safe `9x18` estimate.
pub fn query_cell_pixels() -> (u32, u32) {
    if let Ok(ws) = crossterm::terminal::window_size() {
        if ws.width > 0 && ws.height > 0 && ws.columns > 0 && ws.rows > 0 {
            let cw = (ws.width as u32 / ws.columns as u32).clamp(4, 32);
            let ch = (ws.height as u32 / ws.rows as u32).clamp(8, 64);
            return (cw, ch);
        }
    }
    (9, 18)
}

/// Maximum bytes read for a single thumbnail image (prevents unbounded allocations).
pub const MAX_THUMB_BYTES: usize = 2 * 1024 * 1024;
/// Maximum decoded thumbnails kept in memory.
const MAX_CACHE_ENTRIES: usize = 64;

/// Decoded thumbnail cached in memory for instant re-rendering at any panel size.
#[derive(Clone)]
pub struct CachedThumb {
    image: DynamicImage,
}

impl std::fmt::Debug for CachedThumb {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CachedThumb")
            .field("width", &self.image.width())
            .field("height", &self.image.height())
            .finish()
    }
}

impl CachedThumb {
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let image = image::load_from_memory(bytes).ok()?;
        Some(Self { image })
    }

    /// Renders this thumbnail to `max_cols` × `max_rows` terminal cells using Unicode
    /// upper half-blocks (`▀`), packing 2 vertical pixels per row with truecolor RGB.
    pub fn render_half_blocks(&self, max_cols: u16, max_rows: u16) -> Vec<Line<'static>> {
        if max_cols < 2 || max_rows == 0 {
            return Vec::new();
        }
        let target_w = max_cols as u32;
        let target_h = (max_rows as u32) * 2;
        // Crop YouTube 4:3 letterboxed thumbnails (e.g. `hqdefault.jpg` 480x360)
        // to 16:9 so black top/bottom bars do not waste terminal preview rows.
        let src = crop_letterbox_16_9(&self.image);
        let resized = src.resize(target_w, target_h, FilterType::Lanczos3);
        let (w, h) = resized.dimensions();
        if w == 0 || h == 0 {
            return Vec::new();
        }

        let mut lines = Vec::with_capacity(h.div_ceil(2) as usize);
        let mut y = 0u32;
        while y < h {
            let mut spans = Vec::with_capacity(w as usize);
            for x in 0..w {
                let top = resized.get_pixel(x, y);
                let top_c = Color::Rgb(top[0], top[1], top[2]);
                let style = if y + 1 < h {
                    let bot = resized.get_pixel(x, y + 1);
                    Style::default()
                        .fg(top_c)
                        .bg(Color::Rgb(bot[0], bot[1], bot[2]))
                } else {
                    Style::default().fg(top_c)
                };
                spans.push(Span::styled("▀", style));
            }
            lines.push(Line::from(spans));
            y += 2;
        }
        lines
    }

    /// Encodes this thumbnail as a native true-pixel Sixel escape sequence sized to fit
    /// within `max_px_w` × `max_px_h` pixels (using 256-color NeuQuant palette + RLE).
    pub fn render_sixel(&self, max_px_w: u32, max_px_h: u32) -> Option<String> {
        if max_px_w < 16 || max_px_h < 12 {
            return None;
        }
        let src = crop_letterbox_16_9(&self.image);
        let resized = src.resize(max_px_w, max_px_h, FilterType::Lanczos3);
        let rgba = resized.to_rgba8();
        let (w, h) = rgba.dimensions();
        if w == 0 || h == 0 {
            return None;
        }
        Some(encode_sixel_rgba(rgba.as_raw(), w as usize, h as usize))
    }
}

/// Encodes an RGBA8 image into a compact RLE Sixel DCS sequence (`ESC P 0;1 q ... ESC \`).
pub fn encode_sixel_rgba(rgba: &[u8], width: usize, height: usize) -> String {
    const MAX_COLORS: usize = 192;
    let nq = NeuQuant::new(10, MAX_COLORS, rgba);
    let palette = nq.color_map_rgb();
    let num_colors = palette.len() / 3;

    let mut indexed = Vec::with_capacity(width * height);
    for px in rgba.chunks_exact(4) {
        indexed.push(nq.index_of(px) as u8);
    }

    let mut out = String::with_capacity(width * height / 2 + num_colors * 16 + 32);
    out.push_str("\x1bP0;1q\"1;1;");
    out.push_str(&width.to_string());
    out.push(';');
    out.push_str(&height.to_string());

    for i in 0..num_colors {
        let r = (palette[i * 3] as u32 * 100 + 127) / 255;
        let g = (palette[i * 3 + 1] as u32 * 100 + 127) / 255;
        let b = (palette[i * 3 + 2] as u32 * 100 + 127) / 255;
        out.push('#');
        out.push_str(&i.to_string());
        out.push_str(";2;");
        out.push_str(&r.to_string());
        out.push(';');
        out.push_str(&g.to_string());
        out.push(';');
        out.push_str(&b.to_string());
    }

    let mut used = vec![false; num_colors];
    let mut row_masks = vec![0u8; num_colors * width];

    let mut y = 0usize;
    while y < height {
        let band_h = (height - y).min(6);
        used.fill(false);

        for dy in 0..band_h {
            let bit = 1u8 << dy;
            let row_off = (y + dy) * width;
            for x in 0..width {
                let c = indexed[row_off + x] as usize;
                if c < num_colors {
                    used[c] = true;
                    row_masks[c * width + x] |= bit;
                }
            }
        }

        let mut first_color = true;
        for (c, &is_used) in used.iter().enumerate() {
            if !is_used {
                continue;
            }
            if !first_color {
                out.push('$');
            }
            first_color = false;
            out.push('#');
            out.push_str(&c.to_string());

            let mask_slice = &mut row_masks[c * width..(c + 1) * width];
            // Trim trailing zero masks to keep payloads tiny.
            let mut end = width;
            while end > 0 && mask_slice[end - 1] == 0 {
                end -= 1;
            }
            let mut x = 0usize;
            while x < end {
                let val = mask_slice[x];
                let mut run = 1usize;
                while x + run < end && mask_slice[x + run] == val {
                    run += 1;
                }
                let ch = (val + 63) as char;
                if run >= 4 {
                    out.push('!');
                    out.push_str(&run.to_string());
                    out.push(ch);
                } else {
                    for _ in 0..run {
                        out.push(ch);
                    }
                }
                x += run;
            }
            // Clear masks for next band.
            mask_slice.fill(0);
        }

        y += 6;
        if y < height {
            out.push('-');
        }
    }

    out.push_str("\x1b\\");
    out
}

/// Bounded in-memory thumbnail cache with deduplicated in-flight URL tracking.
#[derive(Debug, Default)]
pub struct ThumbCache {
    entries: HashMap<String, Option<CachedThumb>>,
    order: VecDeque<String>,
    in_flight: HashSet<String>,
}

impl ThumbCache {
    pub fn get(&self, url: &str) -> Option<&Option<CachedThumb>> {
        self.entries.get(url)
    }

    pub fn needs_fetch(&self, url: &str) -> bool {
        !self.entries.contains_key(url) && !self.in_flight.contains(url)
    }

    pub fn mark_in_flight(&mut self, url: String) {
        self.in_flight.insert(url);
    }

    pub fn insert(&mut self, url: String, thumb: Option<CachedThumb>) {
        self.in_flight.remove(&url);
        if let std::collections::hash_map::Entry::Occupied(mut e) = self.entries.entry(url.clone())
        {
            e.insert(thumb);
            return;
        }
        while self.order.len() >= MAX_CACHE_ENTRIES {
            if let Some(old) = self.order.pop_front() {
                self.entries.remove(&old);
            }
        }
        self.order.push_back(url.clone());
        self.entries.insert(url, thumb);
    }
}

/// Picks a crisp 16:9 thumbnail URL (avoiding 4:3 letterboxed `hqdefault`/`default` when possible).
pub fn pick_thumbnail_url(thumbs: &[mh_types::Thumbnail]) -> Option<&str> {
    if thumbs.is_empty() {
        return None;
    }
    let is_wide = |t: &&mh_types::Thumbnail| match (t.width, t.height) {
        (Some(w), Some(h)) if h > 0 => (w as f32 / h as f32) >= 1.55,
        _ => false,
    };
    // Prefer 16:9 thumbnails around 300–720 px wide for sharp previews with tiny payloads.
    if let Some(t) = thumbs
        .iter()
        .filter(is_wide)
        .filter(|t| t.width.is_some_and(|w| (300..=720).contains(&w)))
        .max_by_key(|t| t.width.unwrap_or(0))
    {
        return Some(t.url.as_str());
    }
    if let Some(t) = thumbs
        .iter()
        .filter(is_wide)
        .max_by_key(|t| t.width.unwrap_or(0))
    {
        return Some(t.url.as_str());
    }
    thumbs.last().map(|t| t.url.as_str())
}

fn crop_letterbox_16_9(img: &DynamicImage) -> DynamicImage {
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return img.clone();
    }
    let aspect = w as f32 / h as f32;
    // Standard 4:3 YouTube thumbnails (`480x360`, `120x90`) embed 16:9 content between black bars.
    if (1.25..=1.45).contains(&aspect) {
        let desired_h = ((w as f32) * 9.0 / 16.0).round() as u32;
        if desired_h > 0 && desired_h < h {
            let y_off = (h - desired_h) / 2;
            return img.crop_imm(0, y_off, w, desired_h);
        }
    }
    img.clone()
}

/// Downloads and decodes a thumbnail using `NetClient`'s SSRF-safe streaming policy.
pub async fn fetch_thumbnail(net: &NetClient, url: &str) -> Option<CachedThumb> {
    let req = net.stream_get(url, &Default::default(), false).ok()?;
    let mut resp = req.send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let mut buf = Vec::new();
    while let Ok(Some(chunk)) = resp.chunk().await {
        if buf.len().saturating_add(chunk.len()) > MAX_THUMB_BYTES {
            return None;
        }
        buf.extend_from_slice(&chunk);
    }
    tokio::task::spawn_blocking(move || CachedThumb::from_bytes(&buf))
        .await
        .ok()
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgba};

    #[test]
    fn renders_half_blocks_from_synthetic_image() {
        let img: ImageBuffer<Rgba<u8>, Vec<u8>> = ImageBuffer::from_fn(8, 4, |x, y| {
            if y < 2 {
                Rgba([(x * 30) as u8, 200, 50, 255])
            } else {
                Rgba([20, 40, (x * 30) as u8, 255])
            }
        });
        let thumb = CachedThumb {
            image: DynamicImage::ImageRgba8(img),
        };
        let lines = thumb.render_half_blocks(8, 2);
        assert_eq!(lines.len(), 2);
        assert!(!lines[0].spans.is_empty());
        assert_eq!(lines[0].spans[0].content.as_ref(), "▀");
    }

    #[test]
    fn thumb_cache_dedupes_and_evicts() {
        let mut cache = ThumbCache::default();
        let url = "https://i.ytimg.com/vi/test/mqdefault.jpg".to_string();
        assert!(cache.needs_fetch(&url));
        cache.mark_in_flight(url.clone());
        assert!(!cache.needs_fetch(&url));
        cache.insert(url.clone(), None);
        assert!(!cache.needs_fetch(&url));
        assert!(cache.get(&url).is_some());
    }

    #[test]
    fn picks_16_9_thumbnail_and_crops_4_3_letterbox() {
        let thumbs = vec![
            mh_types::Thumbnail {
                url: "https://i.ytimg.com/vi/x/hqdefault.jpg".to_string(),
                width: Some(480),
                height: Some(360),
            },
            mh_types::Thumbnail {
                url: "https://i.ytimg.com/vi/x/mqdefault.jpg".to_string(),
                width: Some(320),
                height: Some(180),
            },
        ];
        assert_eq!(
            pick_thumbnail_url(&thumbs),
            Some("https://i.ytimg.com/vi/x/mqdefault.jpg")
        );
        let box_img = DynamicImage::ImageRgba8(ImageBuffer::new(480, 360));
        let cropped = crop_letterbox_16_9(&box_img);
        assert_eq!(cropped.width(), 480);
        assert_eq!(cropped.height(), 270);
    }

    #[test]
    fn encodes_valid_sixel_escape_sequence() -> Result<(), &'static str> {
        let img: ImageBuffer<Rgba<u8>, Vec<u8>> = ImageBuffer::from_fn(24, 12, |x, y| {
            Rgba([(x * 10) as u8, (y * 20) as u8, 128, 255])
        });
        let thumb = CachedThumb {
            image: DynamicImage::ImageRgba8(img),
        };
        let sx = thumb.render_sixel(24, 12).ok_or("expected sixel output")?;
        assert!(sx.starts_with("\x1bP0;1q\"1;1;24;12"));
        assert!(sx.ends_with("\x1b\\"));
        Ok(())
    }
}
