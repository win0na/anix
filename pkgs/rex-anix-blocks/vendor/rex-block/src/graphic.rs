//! Multiple RGBA graphics and placements, sent with the Kitty graphics protocol.
//!
//! Blocks refer to images and placements with block-local ids. A [`Tracker`]
//! maps them to process-wide wire ids for one terminal, keeps placement ids
//! stable across moves, uploads changed image data under a new wire id before
//! deleting the old one, and emits explicit deletes for removed graphics.

use std::collections::BTreeMap;
use std::fmt::Write;
use std::sync::Arc;

use miniz_oxide::deflate::compress_to_vec_zlib;
use ratatui::layout::Rect;

use crate::picture::{base64, next_image_id};

/// The protocol's maximum chunk size.
const PIECE: usize = 4096;

/// An RGBA image. `id` and `version` are local to the block; the SDK maps `id`
/// to a unique wire id for each terminal.
#[derive(Clone, Debug)]
pub struct GraphicImage {
    pub id: u32,
    pub version: u64,
    pub width: u32,
    pub height: u32,
    /// RGBA data, four bytes per pixel, row by row.
    pub rgba: Arc<Vec<u8>>,
}

impl PartialEq for GraphicImage {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.version == other.version
            && self.width == other.width
            && self.height == other.height
            && (Arc::ptr_eq(&self.rgba, &other.rgba) || self.rgba == other.rgba)
    }
}

/// A rectangle in cells where an image is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placement {
    /// The block-local id of a [`GraphicImage`].
    pub image: u32,
    /// A block-local placement id, unique within the image.
    pub placement: u32,
    pub area: Rect,
    pub z: i32,
}

/// Graphics returned by a block. Images are uploaded once and may have any
/// number of placements.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Graphics {
    pub images: Vec<GraphicImage>,
    pub placements: Vec<Placement>,
}

fn image_bytes(image: &GraphicImage) -> Option<usize> {
    if image.width == 0 || image.height == 0 {
        return None;
    }
    let bytes = (image.width as usize).checked_mul(image.height as usize)?.checked_mul(4)?;
    (image.rgba.len() == bytes).then_some(bytes)
}

/// Uploads an image without displaying it (`a=t`).
fn encode_image(wire_id: u32, image: &GraphicImage) -> Option<String> {
    image_bytes(image)?;
    let data = base64(&compress_to_vec_zlib(&image.rgba, 1));
    let pieces = data.as_bytes().chunks(PIECE);
    let last = pieces.len() - 1;
    let mut out = String::new();
    for (i, piece) in pieces.enumerate() {
        out.push_str("\x1b_G");
        if i == 0 {
            let _ = write!(
                out,
                "a=t,f=32,o=z,i={wire_id},s={},v={},q=1,m={};",
                image.width,
                image.height,
                u8::from(i != last)
            );
        } else {
            let _ = write!(out, "m={},q=1;", u8::from(i != last));
        }
        out.extend(piece.iter().map(|b| char::from(*b)));
        out.push_str("\x1b\\");
    }
    Some(out)
}

/// Places an already uploaded image. The cursor position is the top left cell.
fn encode_placement(image: u32, placement: u32, area: Rect, z: i32) -> String {
    format!(
        "\x1b[{};{}H\x1b_Ga=p,i={image},p={placement},c={},r={},z={z},C=1,q=1\x1b\\",
        area.y + 1,
        area.x + 1,
        area.width,
        area.height
    )
}

fn encode_delete_placement(image: u32, placement: u32) -> String {
    format!("\x1b_Ga=d,d=i,i={image},p={placement},q=1\x1b\\")
}

fn encode_delete_image(image: u32) -> String {
    format!("\x1b_Ga=d,d=I,i={image},q=1\x1b\\")
}

#[derive(Clone)]
struct TrackedImage {
    wire: u32,
    version: u64,
    width: u32,
    height: u32,
    rgba: Arc<Vec<u8>>,
}

impl TrackedImage {
    fn matches(&self, image: &GraphicImage) -> bool {
        self.version == image.version
            && self.width == image.width
            && self.height == image.height
            && (Arc::ptr_eq(&self.rgba, &image.rgba) || self.rgba == image.rgba)
    }

    fn from_image(wire: u32, image: &GraphicImage) -> Self {
        Self {
            wire,
            version: image.version,
            width: image.width,
            height: image.height,
            rgba: image.rgba.clone(),
        }
    }
}

#[derive(Clone, Copy)]
struct TrackedPlacement {
    wire_image: u32,
    wire_placement: u32,
    area: Rect,
    z: i32,
}

/// Maps a block's graphics to one terminal's wire ids and emits the protocol
/// commands needed to bring that terminal up to date.
#[derive(Default)]
pub(crate) struct Tracker {
    images: BTreeMap<u32, TrackedImage>,
    placements: BTreeMap<(u32, u32), TrackedPlacement>,
}

impl Tracker {
    /// Returns the commands that update the terminal to `next`. An empty
    /// string means nothing changed.
    pub(crate) fn update(&mut self, next: Option<&Graphics>) -> String {
        let mut new_images = BTreeMap::new();
        let mut new_placements = BTreeMap::new();
        if let Some(graphics) = next {
            for image in &graphics.images {
                if image_bytes(image).is_some() {
                    new_images.insert(image.id, image);
                }
            }
            for placement in &graphics.placements {
                if placement.area.is_empty() || !new_images.contains_key(&placement.image) {
                    continue;
                }
                new_placements.insert((placement.image, placement.placement), *placement);
            }
        }

        let mut out = String::new();

        // Remove placements that are gone. Placements of replaced images are
        // replaced with the new image and removed when the old image is freed.
        let gone_placements: Vec<_> = self
            .placements
            .keys()
            .filter(|key| !new_placements.contains_key(key))
            .copied()
            .collect();
        for key in gone_placements {
            if let Some(old) = self.placements.remove(&key) {
                out.push_str(&encode_delete_placement(
                    old.wire_image,
                    old.wire_placement,
                ));
            }
        }

        // Free images that are no longer part of the block's graphics.
        let gone_images: Vec<_> = self
            .images
            .iter()
            .filter(|(id, _)| !new_images.contains_key(id))
            .map(|(_, image)| image.wire)
            .collect();
        for wire in gone_images {
            out.push_str(&encode_delete_image(wire));
        }
        self.images.retain(|id, _| new_images.contains_key(id));

        // Upload new or changed images, keeping old wire ids for deletion once
        // the new placements have been made.
        let mut replaced = Vec::new();
        for (id, image) in &new_images {
            match self.images.get(id) {
                Some(old) if old.matches(image) => {}
                Some(old) => {
                    let wire = next_image_id();
                    if let Some(upload) = encode_image(wire, image) {
                        out.push_str(&upload);
                        replaced.push(old.wire);
                        self.images.insert(*id, TrackedImage::from_image(wire, image));
                    }
                }
                None => {
                    let wire = next_image_id();
                    if let Some(upload) = encode_image(wire, image) {
                        out.push_str(&upload);
                        self.images.insert(*id, TrackedImage::from_image(wire, image));
                    }
                }
            }
        }

        // Add or move placements.
        for (key, placement) in &new_placements {
            let Some(tracked) = self.images.get(&placement.image) else {
                continue;
            };
            let wire_image = tracked.wire;
            let old = self.placements.get(key).copied();
            let wire_placement = old
                .map(|p| p.wire_placement)
                .unwrap_or_else(next_image_id);
            if let Some(old) = old
                && old.wire_image == wire_image
                && old.area == placement.area
                && old.z == placement.z
            {
                continue;
            }
            out.push_str(&encode_placement(
                wire_image,
                wire_placement,
                placement.area,
                placement.z,
            ));
            self.placements.insert(
                *key,
                TrackedPlacement {
                    wire_image,
                    wire_placement,
                    area: placement.area,
                    z: placement.z,
                },
            );
        }

        // Old image data goes after the replacement has been placed.
        for wire in replaced {
            out.push_str(&encode_delete_image(wire));
        }
        out
    }

    /// Deletes every tracked placement and image and forgets them.
    pub(crate) fn clear(&mut self) -> String {
        let mut out = String::new();
        for placement in self.placements.values() {
            out.push_str(&encode_delete_placement(
                placement.wire_image,
                placement.wire_placement,
            ));
        }
        for image in self.images.values() {
            out.push_str(&encode_delete_image(image.wire));
        }
        self.placements.clear();
        self.images.clear();
        out
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.images.is_empty() && self.placements.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graphics(rgba: Arc<Vec<u8>>, x: u16, z: i32) -> Graphics {
        Graphics {
            images: vec![GraphicImage {
                id: 7,
                version: 1,
                width: 2,
                height: 1,
                rgba,
            }],
            placements: vec![Placement {
                image: 7,
                placement: 3,
                area: Rect::new(x, 2, 2, 1),
                z,
            }],
        }
    }

    #[test]
    fn chunks_are_at_most_4096_and_continue_with_m_and_q() {
        let mut noise = 1u32;
        let mut rgba = vec![0; 64 * 64 * 4];
        rgba.fill_with(|| {
            noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (noise >> 24) as u8
        });
        let image = GraphicImage {
            id: 1,
            version: 1,
            width: 64,
            height: 64,
            rgba: Arc::new(rgba),
        };
        let out = encode_image(9, &image).unwrap();
        let chunks: Vec<_> = out.split("\x1b_G").skip(1).collect();
        assert!(chunks.len() > 1);
        for (i, chunk) in chunks.iter().enumerate() {
            let (meta, payload) = chunk.split_once(';').unwrap();
            let payload = payload.trim_end_matches("\x1b\\");
            assert!(payload.len() <= PIECE);
            if i == 0 {
                assert_eq!(
                    meta,
                    "a=t,f=32,o=z,i=9,s=64,v=64,q=1,m=1"
                );
            } else {
                let keys: Vec<_> = meta
                    .split(',')
                    .filter_map(|k| k.split_once('='))
                    .collect();
                assert_eq!(keys.len(), 2, "{meta}");
                assert_eq!(keys[0].0, "m");
                assert_eq!(keys[1], ("q", "1"));
            }
        }
        assert!(chunks.last().unwrap().starts_with("m=0,q=1;"));
    }

    #[test]
    fn placement_and_delete_commands_are_valid() {
        assert_eq!(
            encode_placement(5, 6, Rect::new(1, 2, 3, 4), -1),
            "\x1b[3;2H\x1b_Ga=p,i=5,p=6,c=3,r=4,z=-1,C=1,q=1\x1b\\"
        );
        assert_eq!(
            encode_delete_placement(5, 6),
            "\x1b_Ga=d,d=i,i=5,p=6,q=1\x1b\\"
        );
        assert_eq!(
            encode_delete_image(5),
            "\x1b_Ga=d,d=I,i=5,q=1\x1b\\"
        );
    }

    #[test]
    fn moving_reuses_wire_ids_without_uploading() {
        let mut tracker = Tracker::default();
        let rgba = Arc::new(vec![255, 0, 0, 200, 0, 255, 0, 100]);
        let first = tracker.update(Some(&graphics(rgba.clone(), 1, -1)));
        assert!(first.contains("a=t,f=32"));
        let (wire_image, wire_placement) = {
            let placement = tracker.placements.values().next().unwrap();
            (placement.wire_image, placement.wire_placement)
        };
        let second = tracker.update(Some(&graphics(rgba, 4, -1)));
        assert!(!second.contains("a=t,"));
        assert!(second.contains(&format!("i={wire_image},p={wire_placement}")));
        assert!(second.contains("\x1b[3;5H"));
        assert_eq!(tracker.placements.len(), 1);
    }

    #[test]
    fn changed_version_uploads_new_id_places_then_deletes_old() {
        let mut tracker = Tracker::default();
        let old_rgba = Arc::new(vec![255, 0, 0, 200, 0, 255, 0, 100]);
        tracker.update(Some(&graphics(old_rgba, 1, -1)));
        let old_wire = tracker.images[&7].wire;
        let new_rgba = Arc::new(vec![1, 2, 3, 255, 4, 5, 6, 128]);
        let mut next = graphics(new_rgba, 1, -1);
        next.images[0].version = 2;
        let out = tracker.update(Some(&next));
        let new_wire = tracker.images[&7].wire;
        assert_ne!(new_wire, old_wire);
        let upload = out.find(&format!("i={new_wire}")).unwrap();
        let place = out.find("a=p,").unwrap();
        let delete = out.find(&format!("a=d,d=I,i={old_wire}")).unwrap();
        assert!(upload < place && place < delete, "{out:?}");
    }

    #[test]
    fn removals_and_invalid_graphics_are_deleted_or_skipped() {
        let mut tracker = Tracker::default();
        let rgba = Arc::new(vec![1, 2, 3, 4, 5, 6, 7, 8]);
        tracker.update(Some(&graphics(rgba.clone(), 1, -1)));
        let old_wire = tracker.images[&7].wire;

        // Unknown images and invalid images are skipped, and an empty placement
        // is skipped even when its image is valid.
        let invalid = Graphics {
            images: vec![
                GraphicImage {
                    id: 8,
                    version: 1,
                    width: 1,
                    height: 1,
                    rgba: Arc::new(vec![1, 2, 3]),
                },
                GraphicImage {
                    id: 9,
                    version: 1,
                    width: 1,
                    height: 1,
                    rgba: Arc::new(vec![1, 2, 3, 4]),
                },
            ],
            placements: vec![
                Placement {
                    image: 8,
                    placement: 1,
                    area: Rect::new(0, 0, 1, 1),
                    z: 0,
                },
                Placement {
                    image: 9,
                    placement: 1,
                    area: Rect::new(0, 0, 0, 1),
                    z: 0,
                },
                Placement {
                    image: 10,
                    placement: 1,
                    area: Rect::new(0, 0, 1, 1),
                    z: 0,
                },
            ],
        };
        let out = tracker.update(Some(&invalid));
        assert!(out.contains(&format!("a=d,d=i,i={old_wire}")));
        assert!(out.contains(&format!("a=d,d=I,i={old_wire}")));
        assert!(out.contains("a=t,f=32,o=z,i="));
        assert!(!out.contains("a=p,"));
        assert_eq!(tracker.images.len(), 1);
        assert!(tracker.placements.is_empty());
        assert!(tracker.images.contains_key(&9));

        // Removing everything deletes that image too.
        let cleared = tracker.update(None);
        assert!(cleared.contains("a=d,d=I,"));
        assert!(tracker.is_empty());

        // A fresh upload followed by explicit cleanup.
        let upload = tracker.update(Some(&graphics(rgba, 1, -1)));
        assert!(upload.contains("a=t,"));
        let all = tracker.clear();
        assert!(all.contains("a=d,d=i,"));
        assert!(all.contains("a=d,d=I,"));
        assert!(tracker.is_empty());
    }
}
