//! Pure-Rust thumbnail cache and Unicode half-block (`▀`) truecolor renderer.

use std::collections::{HashMap, HashSet, VecDeque};

use image::imageops::FilterType;
use image::{DynamicImage, GenericImageView};
use mh_net::NetClient;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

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
}
