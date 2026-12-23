//! Optional Arabic glyph shaping and Unicode BiDi visual reordering for terminals
//! that do not perform RTL layout natively (such as Windows Terminal / `conhost`).

use arabic_reshaper::arabic_reshape;
use unicode_bidi::BidiInfo;

/// Returns `true` when `c` lies in an Arabic Unicode block.
fn is_arabic(c: char) -> bool {
    matches!(
        c as u32,
        0x0600..=0x06FF
            | 0x0750..=0x077F
            | 0x08A0..=0x08FF
            | 0xFB50..=0xFDFF
            | 0xFE70..=0xFEFF
    )
}

/// Returns `true` when `text` contains any Arabic Unicode character.
pub fn contains_arabic(text: &str) -> bool {
    text.chars().any(is_arabic)
}

/// Reshapes connected Arabic glyphs and applies Unicode BiDi visual reordering
/// when `enabled` is `true` and `text` actually contains Arabic characters.
///
/// Strings without Arabic characters are returned unchanged with zero allocation
/// overhead beyond `to_string()`.
pub fn shape_display(text: &str, enabled: bool) -> String {
    if !enabled || !contains_arabic(text) {
        return text.to_string();
    }
    let reshaped = arabic_reshape(text);
    let bidi = BidiInfo::new(&reshaped, None);
    bidi.paragraphs
        .iter()
        .map(|para| {
            let line = para.range.clone();
            bidi.reorder_line(para, line).into_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_text_passes_through_unchanged() {
        assert_eq!(shape_display("Hello Rust 1080p", true), "Hello Rust 1080p");
        assert_eq!(shape_display("تجربة", false), "تجربة");
    }

    #[test]
    fn arabic_text_is_reshaped_and_reordered() {
        let out = shape_display("تجربة", true);
        assert_ne!(out, "تجربة");
        assert!(!out.is_empty());
        // Output should use Arabic Presentation Forms for joined glyphs.
        assert!(out
            .chars()
            .any(|c| matches!(c as u32, 0xFB50..=0xFDFF | 0xFE70..=0xFEFF)));
    }

    #[test]
    fn mixed_arabic_and_latin_preserves_latin_word_order() {
        let out = shape_display("Claude تجربة", true);
        assert!(out.contains("Claude"));
    }
}
