//! Pixel graphics, sent with the Kitty graphics protocol.

use std::fmt::Write;

use miniz_oxide::deflate::compress_to_vec_zlib;
use ratatui::layout::Rect;

/// The space available to a block.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Room {
    pub columns: u16,
    pub rows: u16,
    /// The size of one cell in pixels.
    pub cell_width: u16,
    pub cell_height: u16,
}

/// An image drawn behind the text. It is visible wherever a cell has no
/// background color.
#[derive(Clone, Debug, PartialEq)]
pub struct Picture {
    /// The area to cover, in cells. The image is scaled to fit.
    pub area: Rect,
    pub width: u32,
    pub height: u32,
    /// RGB data, three bytes per pixel, row by row.
    pub rgb: Vec<u8>,
}

/// The protocol's maximum chunk size.
const PIECE: usize = 4096;
pub const REMOVE: &str = "\x1b_Ga=d,d=I,i=1,q=2\x1b\\";

impl Picture {
    pub fn new(area: Rect, width: u32, height: u32) -> Self {
        let rgb = vec![0; width as usize * height as usize * 3];
        Self {
            area,
            width,
            height,
            rgb,
        }
    }

    /// Pixels outside the image are ignored.
    pub fn set(&mut self, x: u32, y: u32, color: [u8; 3]) {
        if x < self.width && y < self.height {
            let at = (y as usize * self.width as usize + x as usize) * 3;
            self.rgb[at..at + 3].copy_from_slice(&color);
        }
    }

    /// Returns `None` for an image that a terminal would reject.
    pub(crate) fn escape(&self, ask_for_answer: bool) -> Option<String> {
        let bytes = self.width as usize * self.height as usize * 3;
        if bytes == 0 || self.rgb.len() != bytes || self.area.is_empty() {
            return None;
        }
        // Level 1 is fast enough for animations. Charts shrink to a few percent.
        let data = base64(&compress_to_vec_zlib(&self.rgb, 1));
        let mut out = format!("\x1b[{};{}H", self.area.y + 1, self.area.x + 1);
        let pieces = data.as_bytes().chunks(PIECE);
        let last = pieces.len() - 1;
        for (i, piece) in pieces.enumerate() {
            out.push_str("\x1b_G");
            if i == 0 {
                let _ = write!(
                    out,
                    "a=T,f=24,o=z,i=1,p=1,z=-1,C=1,q={},s={},v={},c={},r={},",
                    if ask_for_answer { 0 } else { 1 },
                    self.width,
                    self.height,
                    self.area.width,
                    self.area.height
                );
            }
            let _ = write!(out, "m={};", u8::from(i != last));
            out.extend(piece.iter().map(|b| char::from(*b)));
            out.push_str("\x1b\\");
        }
        Some(out)
    }
}

const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for three in bytes.chunks(3) {
        let mut n = 0u32;
        for i in 0..3 {
            n = n << 8 | u32::from(three.get(i).copied().unwrap_or(0));
        }
        for i in 0..4 {
            if i <= three.len() {
                out.push(char::from(DIGITS[(n >> (18 - 6 * i)) as usize & 63]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Decodes unpadded URL-safe base64.
pub(crate) fn from_base64url(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let (mut n, mut bits) = (0u32, 0);
    for c in text.trim_end_matches('=').bytes() {
        let c = match c {
            b'-' => b'+',
            b'_' => b'/',
            c => c,
        };
        n = n << 6 | DIGITS.iter().position(|d| *d == c)? as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((n >> bits) as u8);
            n &= (1 << bits) - 1;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_as_in_the_standard() {
        for (plain, coded) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64(plain.as_bytes()), coded);
            assert_eq!(from_base64url(coded).unwrap(), plain.as_bytes());
        }
        // A token from a trace, and the bytes that Rex's own plugin sent for it.
        assert_eq!(
            from_base64url("HKcSErUgcGYEYR-2clahxw").unwrap(),
            b"\x1c\xa7\x12\x12\xb5 pf\x04a\x1f\xb6rV\xa1\xc7"
        );
        assert_eq!(from_base64url("a b"), None);
    }

    #[test]
    fn large_pictures_go_in_pieces() {
        let mut picture = Picture::new(Rect::new(2, 1, 10, 5), 60, 60);
        // Noise, which cannot be compressed.
        let mut noise = 1u32;
        picture.rgb.fill_with(|| {
            noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (noise >> 24) as u8
        });
        let out = picture.escape(true).unwrap();
        assert!(out.starts_with("\x1b[2;3H\x1b_Ga=T,f=24,o=z,i=1,"));
        assert_eq!(out.matches("m=1;").count(), 3);
        assert_eq!(out.matches("m=0;").count(), 1);
    }

    #[test]
    fn wrong_pictures_are_not_sent() {
        let mut picture = Picture::new(Rect::new(0, 0, 1, 1), 2, 2);
        picture.set(9, 9, [1, 2, 3]);
        picture.rgb.pop();
        assert_eq!(picture.escape(false), None);
        assert_eq!(Picture::new(Rect::ZERO, 2, 2).escape(false), None);
    }
}
