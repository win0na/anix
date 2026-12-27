//! Pixel graphics, sent with the Kitty graphics protocol.

use std::fmt::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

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
#[derive(Clone, Debug)]
pub struct Picture {
    /// The area to cover, in cells. The image is scaled to fit.
    pub area: Rect,
    pub width: u32,
    pub height: u32,
    /// RGB data, three bytes per pixel, row by row.
    pub rgb: Arc<Vec<u8>>,
}

impl PartialEq for Picture {
    fn eq(&self, other: &Self) -> bool {
        self.area == other.area
            && self.width == other.width
            && self.height == other.height
            && (Arc::ptr_eq(&self.rgb, &other.rgb) || self.rgb == other.rgb)
    }
}

/// The protocol's maximum chunk size.
const PIECE: usize = 4096;
/// Deletes a picture with the hardcoded id used by older versions. New code
/// should allocate an id with [`next_image_id`] and use [`remove_for_id`].
#[allow(dead_code)]
pub const REMOVE: &str = "\x1b_Ga=d,d=I,i=1,q=1\x1b\\";

static NEXT_ID: AtomicU32 = AtomicU32::new(0);
static SEEDED: OnceLock<()> = OnceLock::new();

/// Allocates a process-wide nonzero 32-bit image or placement id. The seed
/// mixes the pid and time so separate plugin processes sharing one terminal
/// do not begin at the same id.
pub fn next_image_id() -> u32 {
    SEEDED.get_or_init(|| {
        let time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos() as u32)
            .unwrap_or(0);
        let seed = (std::process::id().wrapping_mul(0x9E37_79B1) ^ time.rotate_left(13)) | 1;
        NEXT_ID.store(seed, Ordering::Relaxed);
    });
    loop {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        if id != 0 {
            return id;
        }
    }
}

impl Picture {
    pub fn new(area: Rect, width: u32, height: u32) -> Self {
        let rgb = vec![0; width as usize * height as usize * 3];
        Self {
            area,
            width,
            height,
            rgb: Arc::new(rgb),
        }
    }

    pub fn from_rgb(area: Rect, width: u32, height: u32, rgb: Arc<Vec<u8>>) -> Self {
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
            let rgb = Arc::make_mut(&mut self.rgb);
            let at = (y as usize * self.width as usize + x as usize) * 3;
            rgb[at..at + 3].copy_from_slice(&color);
        }
    }

    /// Returns `None` for an image that a terminal would reject.
    #[allow(dead_code)]
    pub(crate) fn escape(&self, ask_for_answer: bool) -> Option<String> {
        self.escape_with_id(next_image_id(), ask_for_answer)
    }

    /// Returns `None` for an image that a terminal would reject.
    pub(crate) fn escape_with_id(&self, id: u32, ask_for_answer: bool) -> Option<String> {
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
                    "a=T,f=24,o=z,i={id},p=1,z=-1,C=1,q={},s={},v={},c={},r={},",
                    if ask_for_answer { 0 } else { 1 },
                    self.width,
                    self.height,
                    self.area.width,
                    self.area.height
                );
                let _ = write!(out, "m={};", u8::from(i != last));
            } else {
                let _ = write!(out, "m={},q=1;", u8::from(i != last));
            }
            out.extend(piece.iter().map(|b| char::from(*b)));
            out.push_str("\x1b\\");
        }
        Some(out)
    }
}

/// Deletes an image, its placements and its stored data.
pub(crate) fn remove_for_id(id: u32) -> String {
    format!("\x1b_Ga=d,d=I,i={id},q=1\x1b\\")
}

const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub(crate) fn base64(bytes: &[u8]) -> String {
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
        Arc::make_mut(&mut picture.rgb).fill_with(|| {
            noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (noise >> 24) as u8
        });
        let out = picture.escape_with_id(7, true).unwrap();
        assert!(out.starts_with(
            "\x1b[2;3H\x1b_Ga=T,f=24,o=z,i=7,p=1,z=-1,C=1,q=0,s=60,v=60,c=10,r=5,m=1;"
        ));
        // Continuation chunks carry only m and q=1.
        let chunks: Vec<_> = out.split("\x1b_G").skip(1).collect();
        assert!(chunks.len() > 1);
        for (i, chunk) in chunks.iter().enumerate() {
            let (meta, payload) = chunk.split_once(';').unwrap();
            let payload = payload.trim_end_matches("\x1b\\");
            assert!(payload.len() <= PIECE);
            let keys: Vec<_> = meta
                .split(',')
                .filter_map(|k| k.split_once('='))
                .collect();
            if i == 0 {
                assert!(keys.iter().any(|(k, v)| *k == "a" && *v == "T"));
                assert!(keys.iter().any(|(k, v)| *k == "q" && *v == "0"));
                assert!(keys.iter().any(|(k, v)| *k == "m" && *v == "1"));
            } else {
                assert_eq!(keys.len(), 2, "{meta}");
                assert_eq!(keys[0].0, "m");
                assert_eq!(keys[1], ("q", "1"));
                let expected = if i + 1 == chunks.len() { "0" } else { "1" };
                assert_eq!(keys[0].1, expected);
            }
        }
    }

    #[test]
    fn wrong_pictures_are_not_sent() {
        let mut picture = Picture::new(Rect::new(0, 0, 1, 1), 2, 2);
        picture.set(9, 9, [1, 2, 3]);
        Arc::make_mut(&mut picture.rgb).pop();
        assert_eq!(picture.escape_with_id(3, false), None);
        assert_eq!(Picture::new(Rect::ZERO, 2, 2).escape(false), None);
    }

    #[test]
    fn ids_are_unique_and_pictures_share_data_cheaply() {
        let a = next_image_id();
        let b = next_image_id();
        assert!(a != 0 && b != 0 && a != b);
        let mut picture = Picture::new(Rect::new(0, 0, 1, 1), 1, 1);
        picture.set(0, 0, [1, 2, 3]);
        let clone = picture.clone();
        assert!(Arc::ptr_eq(&picture.rgb, &clone.rgb));
        assert_eq!(picture, clone);
        let other = Picture::from_rgb(picture.area, 1, 1, Arc::new(vec![1, 2, 4]));
        assert_ne!(picture, other);
        assert!(remove_for_id(42).contains("d=I,i=42,q=1"));
    }
}
