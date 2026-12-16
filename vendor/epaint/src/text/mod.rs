//! Everything related to text, fonts, text layout, cursors etc.

pub mod cursor;
mod font;
mod fonts;
mod index;
mod text_layout;
mod text_layout_types;

pub use {
    fonts::{
        FontData, FontDefinitions, FontFamily, FontId, FontInsert, FontPriority, FontTweak,
        FontVariationAxis, Fonts, FontsImpl, FontsView, HintingTarget, InsertFontFamily,
        SmoothHinting,
    },
    index::{ByteIndex, ByteRange, ByteRangeExt, CharIndex, CharRange, CharRangeExt},
    text_layout::*,
    text_layout_types::*,
};

/// Suggested character to use to replace those in password text fields.
pub const PASSWORD_REPLACEMENT_CHAR: char = '•';

/// BananaV: ClearType-style text. When on, the glyphs the font atlas gets
/// carry one coverage per colour channel (red, green and blue stripes of
/// the screen's pixels, through a five-tap filter) instead of one for all,
/// and only a renderer that blends each channel by its own coverage (dual
/// source blending, as `egui-wgpu` does) may draw them. Set it before the
/// first frame; the atlas is not redrawn when it changes.
pub mod lcd {
    use std::sync::atomic::{AtomicBool, Ordering};

    static ENABLED: AtomicBool = AtomicBool::new(false);

    pub fn set_enabled(on: bool) {
        ENABLED.store(on, Ordering::Relaxed);
    }

    pub fn enabled() -> bool {
        ENABLED.load(Ordering::Relaxed)
    }

    /// FreeType's default filter over five sub-pixels, in 256ths.
    const FILTER: [u32; 5] = [0x08, 0x4D, 0x56, 0x4D, 0x08];

    /// The coverage (0-255) of channel `channel` (0 red, 1 green, 2 blue) of
    /// pixel `x`, from `row`, a row of coverages three times as wide as the
    /// glyph's pixels.
    pub fn channel_coverage(row: &[u8], x: usize, channel: usize) -> u8 {
        let center = 3 * x + channel;
        let mut sum = 0u32;
        for (tap, weight) in FILTER.iter().enumerate() {
            if let Some(&c) = (center + tap).checked_sub(2).and_then(|i| row.get(i)) {
                sum += u32::from(c) * weight;
            }
        }
        (sum >> 8).min(255) as u8
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_full_row_stays_full_and_an_edge_has_a_color_fringe() {
            let full = [255u8; 12];
            assert_eq!(channel_coverage(&full, 1, 0), 255);
            assert_eq!(channel_coverage(&full, 1, 2), 255);
            // Ink on the right half of the row: red sees less than blue.
            let edge = [0, 0, 0, 0, 0, 0, 255, 255, 255, 255, 255, 255];
            assert!(channel_coverage(&edge, 1, 0) < channel_coverage(&edge, 1, 2));
            assert_eq!(channel_coverage(&[], 0, 0), 0);
        }
    }
}

/// Controls how we render text
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize, serde::Serialize))]
pub struct TextOptions {
    /// Maximum size of the font texture.
    pub max_texture_side: usize,

    /// Controls how to convert glyph colors when writing to the font atlas.
    pub color_transfer_function: crate::FontColorTransferFunction,

    /// Whether to enable font hinting
    ///
    /// (round some font coordinates to pixels for sharper text).
    ///
    /// Default is `true`.
    pub font_hinting: bool,

    /// Enable sub-pixel binning for glyphs.
    ///
    /// Sub-pixel binning renders each glyph at up to four fractional horizontal offsets,
    /// giving more even kerning at the cost of more atlas space.
    ///
    /// It also lead to text looking more blurry.
    ///
    /// This is always disabled for CJK characters (which have too many unique glyphs).
    ///
    /// Can be overridden per font with [`FontTweak::subpixel_binning`].
    ///
    /// Default: `true`.
    pub subpixel_binning: bool,
}

impl Default for TextOptions {
    fn default() -> Self {
        Self {
            max_texture_side: 2048, // Small but portable
            color_transfer_function: crate::FontColorTransferFunction::default(),
            font_hinting: true,
            subpixel_binning: true,
        }
    }
}
