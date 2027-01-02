//! The typeface: Creato Display, rasterised at fixed sizes by `tools/mkfont.py` (data in `font_data.rs`; the monospaced face is IBM Plex Mono, in `font_mono.rs`;
//! both SIL Open Font License 1.1, the licences in `fonts/`),
//! anti-aliased, proportional. A `Face` is one size and weight. Coordinates: `label` takes the top-left of the *line box*; the text
//! sits on its baseline `ascent` pixels below it, and the box is `line_height()` tall.
use crate::{blend, Canvas};

pub struct Glyph {
    /// The advance in sixteenths of a pixel.
    pub adv: u16,
    /// The bitmap's offset from the pen position (x) and from the top of the line box (y).
    pub bx: i8,
    pub by: i8,
    pub w: u8,
    pub h: u8,
    /// Where the bitmap starts in `Face::data` (4-bit coverage, two pixels per byte, low nibble first).
    pub off: u32,
}

pub struct Face {
    pub ascent: i32,
    pub descent: i32,
    pub first: u8,
    pub glyphs: &'static [Glyph],
    /// Glyphs of characters outside the run from `first`.
    pub extra: &'static [(char, Glyph)],
    pub data: &'static [u8],
}

pub use super::font_data::{BODY, CAPTION, DIGITS, DISPLAY, LABEL, LARGE, SMALL, TITLE};
pub use super::font_mono::MONO;

impl Face {
    pub fn glyph(&self, ch: char) -> Option<&Glyph> {
        let c = ch as u32;
        let i = c.checked_sub(self.first as u32)? as usize;
        // (an entry with no advance and no bitmap is a gap in the run)
        self.glyphs.get(i).filter(|g| g.adv != 0 || g.w != 0).or_else(|| self.extra.iter().find(|e| e.0 == ch).map(|e| &e.1))
    }

    /// A character without a glyph is drawn as the replacement box's advance.
    fn advance16(&self, ch: char) -> i32 {
        self.glyph(ch).map_or(self.glyph('?').map_or(0, |g| g.adv as i32), |g| g.adv as i32)
    }

    pub fn line_height(&self) -> i32 {
        self.ascent + self.descent
    }

    /// The width of `s` in pixels.
    pub fn width(&self, s: &str) -> i32 {
        (s.chars().map(|c| self.advance16(c)).sum::<i32>() + 8) >> 4
    }

    /// How many characters of `s` fit in `max_w` pixels.
    pub fn fit(&self, s: &str, max_w: i32) -> usize {
        let (mut acc, mut n) = (0, 0);
        for c in s.chars() {
            acc += self.advance16(c);
            if (acc + 8) >> 4 > max_w {
                break;
            }
            n += 1;
        }
        n
    }
}

impl Canvas<'_> {
    /// Draw `s` with its line box's top-left at `(x, y)`; returns the width drawn.
    pub fn label(&mut self, x: i32, y: i32, face: &Face, color: u32, alpha: u32, s: &str) -> i32 {
        let mut pen = x * 16;
        let clip = self.clip();
        // coverage of each of the 16 glyph levels at this opacity (what `nibble * 17 * alpha / 255` was worked out as per pixel)
        let mut cov_of = [0u32; 16];
        for (n, c) in cov_of.iter_mut().enumerate() {
            *c = n as u32 * 17 * alpha.min(255) / 255;
        }
        for ch in s.chars() {
            let Some(g) = face.glyph(ch).or_else(|| face.glyph('?')) else { continue };
            if g.w > 0 && g.h > 0 {
                let (gx, gy) = (((pen + 8) >> 4) + g.bx as i32, y + g.by as i32);
                let (w, h) = (g.w as i32, g.h as i32);
                if crate::Rect::new(gx, gy, w, h).overlaps(&clip) {
                    // the glyph's rows and columns inside the clip, worked out once
                    let (r0, r1) = ((clip.y - gy).max(0), (clip.bottom() - gy).min(h));
                    let (c0, c1) = ((clip.x - gx).max(0), (clip.right() - gx).min(w));
                    for row in r0..r1 {
                        let py = gy + row;
                        let base = (row * w) as usize;
                        // (negative for a glyph hanging over the left edge of the top row: the column is added before it is made an index)
                        let o = py * self.stride + gx;
                        for col in c0..c1 {
                            let i = base + col as usize;
                            let byte = face.data[g.off as usize + i / 2];
                            let nib = (if i % 2 == 0 { byte & 15 } else { byte >> 4 }) as usize;
                            if nib != 0 {
                                let p = &mut self.px[(o + col) as usize];
                                *p = blend(*p, color, cov_of[nib]);
                            }
                        }
                    }
                }
            }
            pen += g.adv as i32;
        }
        ((pen + 8) >> 4) - x
    }

    /// `s` centred in `r` (horizontally and vertically, by its line box).
    pub fn label_centered(&mut self, r: crate::Rect, face: &Face, color: u32, alpha: u32, s: &str) {
        let w = face.width(s);
        self.label(r.x + (r.w - w) / 2, r.y + (r.h - face.line_height()) / 2, face, color, alpha, s);
    }

    /// `s` right-aligned to `right` at line top `y`.
    pub fn label_right(&mut self, right: i32, y: i32, face: &Face, color: u32, alpha: u32, s: &str) {
        let w = face.width(s);
        self.label(right - w, y, face, color, alpha, s);
    }
}
