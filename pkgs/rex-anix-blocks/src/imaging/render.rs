//! View transforms: fit, zoom, normalized-center pan, quarter-turn rotation,
//! alpha compositing, and letterbox/checkerboard backgrounds.

use std::sync::Arc;

use fast_image_resize::images::{Image, ImageRef};
use fast_image_resize::{PixelType, ResizeOptions, Resizer};

use super::cache::SourceKey;
use super::decode::{Pixels, Prepared, PreparedFrame};
use super::{
    Background, FrameRgb, GraphicFrame, GraphicRenderMode, GraphicRendered, Rendered, ViewSpec,
};

pub(crate) const DISPLAY_MAX_PIXELS: u64 = 2_000_000;
pub(crate) const DISPLAY_MAX_SIDE: u32 = 4096;
/// Total RGB payload budget for one rendered animation. Kept at 32 MiB so a
/// render fits comfortably below the 64 MiB rendered cache budget and old plus
/// newly requested animations stay bounded (~64 MiB) during a view change.
pub(crate) const ANIM_RENDER_MAX_BYTES: usize = 32 * 1024 * 1024;
pub(crate) const MIN_ZOOM: f32 = 0.01;
pub(crate) const MAX_ZOOM: f32 = 64.0;

pub(crate) const CHECKER_CELL: u32 = 16;
pub(crate) const CHECKER_DARK: [u8; 3] = [0x20, 0x20, 0x20];
pub(crate) const CHECKER_LIGHT: [u8; 3] = [0x30, 0x30, 0x30];

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct RenderKey {
    pub(crate) source: SourceKey,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) zoom: u32,
    pub(crate) center_x: u32,
    pub(crate) center_y: u32,
    pub(crate) angle: u16,
    pub(crate) background: BackgroundKey,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum BackgroundKey {
    Checkerboard,
    Solid([u8; 3]),
}

pub(crate) fn view_key(source: SourceKey, view: &ViewSpec) -> RenderKey {
    RenderKey {
        source,
        width: view.width,
        height: view.height,
        zoom: view.zoom.to_bits(),
        center_x: view.center_x.to_bits(),
        center_y: view.center_y.to_bits(),
        angle: view.angle,
        background: match view.background {
            Background::Checkerboard => BackgroundKey::Checkerboard,
            Background::Solid(rgb) => BackgroundKey::Solid(rgb),
        },
    }
}

pub(crate) fn normalize_angle(angle: u16) -> u16 {
    (((u32::from(angle) % 360 + 45) / 90) % 4 * 90) as u16
}

fn sanitize_zoom(zoom: f32) -> f64 {
    if !zoom.is_finite() {
        return 1.0;
    }
    f64::from(zoom.clamp(MIN_ZOOM, MAX_ZOOM))
}

fn sanitize_center(center: f32) -> f64 {
    if !center.is_finite() {
        return 0.5;
    }
    f64::from(center.clamp(0.0, 1.0))
}

/// Output pixel dimensions preserve the viewport aspect and obey the still
/// (2MP / 4096 side) or animation (500k pixels / 4096 side) caps.
pub(crate) fn output_dimensions(view: &ViewSpec, animated: bool) -> Result<(u32, u32), String> {
    if view.width == 0 || view.height == 0 {
        return Err("viewport width or height is zero".to_owned());
    }
    let width = f64::from(view.width);
    let height = f64::from(view.height);
    let max_pixels = if animated {
        super::decode::ANIM_MAX_FRAME_PIXELS
    } else {
        DISPLAY_MAX_PIXELS
    } as f64;
    let max_side = f64::from(DISPLAY_MAX_SIDE);
    let side_scale = (max_side / width.max(height)).min(1.0);
    let pixel_scale = (max_pixels / (width * height)).sqrt().min(1.0);
    let scale = side_scale.min(pixel_scale);
    let mut out_w = ((width * scale).floor() as u32).max(1);
    let mut out_h = ((height * scale).floor() as u32).max(1);
    while u64::from(out_w) * u64::from(out_h) > max_pixels as u64
        || out_w > DISPLAY_MAX_SIDE
        || out_h > DISPLAY_MAX_SIDE
    {
        if out_w >= out_h && out_w > 1 {
            out_w -= 1;
        } else if out_h > 1 {
            out_h -= 1;
        } else {
            break;
        }
    }
    Ok((out_w, out_h))
}

struct Geometry {
    out_w: u32,
    out_h: u32,
    angle: u16,
    scale: f64,
    left: f64,
    top: f64,
    rotated_w: f64,
    rotated_h: f64,
    source_w: f64,
    source_h: f64,
}

impl Geometry {
    fn new(
        source_w: u32,
        source_h: u32,
        view: &ViewSpec,
        animated: bool,
    ) -> Result<Self, String> {
        if source_w == 0 || source_h == 0 {
            return Err("image has zero width or height".to_owned());
        }
        let (out_w, out_h) = output_dimensions(view, animated)?;
        let angle = normalize_angle(view.angle);
        let (rw, rh) = if angle == 90 || angle == 270 {
            (f64::from(source_h), f64::from(source_w))
        } else {
            (f64::from(source_w), f64::from(source_h))
        };
        let zoom = sanitize_zoom(view.zoom);
        let fit = (f64::from(out_w) / rw).min(f64::from(out_h) / rh);
        let scale = fit * zoom;
        let scaled_w = rw * scale;
        let scaled_h = rh * scale;
        let center_x = sanitize_center(view.center_x);
        let center_y = sanitize_center(view.center_y);
        let left = if scaled_w <= f64::from(out_w) {
            (f64::from(out_w) - scaled_w) / 2.0
        } else {
            let candidate = f64::from(out_w) / 2.0 - center_x * scaled_w;
            candidate.clamp(f64::from(out_w) - scaled_w, 0.0)
        };
        let top = if scaled_h <= f64::from(out_h) {
            (f64::from(out_h) - scaled_h) / 2.0
        } else {
            let candidate = f64::from(out_h) / 2.0 - center_y * scaled_h;
            candidate.clamp(f64::from(out_h) - scaled_h, 0.0)
        };
        Ok(Self {
            out_w,
            out_h,
            angle,
            scale,
            left,
            top,
            rotated_w: rw,
            rotated_h: rh,
            source_w: f64::from(source_w),
            source_h: f64::from(source_h),
        })
    }

    /// Plan the resize/crop for the visible output rectangle.
    fn plan(&self) -> Option<Plan> {
        let sw = self.rotated_w * self.scale;
        let sh = self.rotated_h * self.scale;
        let (dx0, dx1) = pixel_span(self.left, self.left + sw, self.out_w);
        let (dy0, dy1) = pixel_span(self.top, self.top + sh, self.out_h);
        if dx1 <= dx0 || dy1 <= dy0 {
            return None;
        }
        let dw = dx1 - dx0;
        let dh = dy1 - dy0;
        let rx0 = ((f64::from(dx0) - self.left) / self.scale).clamp(0.0, self.rotated_w);
        let rx1 = ((f64::from(dx1) - self.left) / self.scale).clamp(0.0, self.rotated_w);
        let ry0 = ((f64::from(dy0) - self.top) / self.scale).clamp(0.0, self.rotated_h);
        let ry1 = ((f64::from(dy1) - self.top) / self.scale).clamp(0.0, self.rotated_h);
        if rx1 <= rx0 || ry1 <= ry0 {
            return None;
        }
        let rx_span = rx1 - rx0;
        let ry_span = ry1 - ry0;

        let (crop_left, crop_top, crop_w, crop_h, tmp_w, tmp_h) = match self.angle {
            0 => (rx0, ry0, rx_span, ry_span, dw, dh),
            90 => (ry0, self.source_h - rx1, ry_span, rx_span, dh, dw),
            180 => (
                self.source_w - rx1,
                self.source_h - ry1,
                rx_span,
                ry_span,
                dw,
                dh,
            ),
            270 => (self.source_w - ry1, rx0, ry_span, rx_span, dh, dw),
            _ => return None,
        };
        // Clamp crop to the source image and drop degenerate boxes.
        let left = crop_left.clamp(0.0, self.source_w);
        let top = crop_top.clamp(0.0, self.source_h);
        let width = crop_w.min(self.source_w - left);
        let height = crop_h.min(self.source_h - top);
        if width <= 0.0 || height <= 0.0 || tmp_w == 0 || tmp_h == 0 {
            return None;
        }
        Some(Plan {
            dx0,
            dy0,
            dw,
            dh,
            angle: self.angle,
            crop_left: left,
            crop_top: top,
            crop_w: width,
            crop_h: height,
            tmp_w,
            tmp_h,
        })
    }
}

fn pixel_span(start: f64, end: f64, limit: u32) -> (u32, u32) {
    let limit = f64::from(limit);
    let lo = (start - 0.5).ceil().clamp(0.0, limit);
    let hi = ((end - 0.5).floor() + 1.0).clamp(0.0, limit);
    let lo = lo as u32;
    let hi = hi as u32;
    if hi <= lo {
        (lo, lo)
    } else {
        (lo, hi)
    }
}

struct Plan {
    dx0: u32,
    dy0: u32,
    dw: u32,
    dh: u32,
    angle: u16,
    crop_left: f64,
    crop_top: f64,
    crop_w: f64,
    crop_h: f64,
    tmp_w: u32,
    tmp_h: u32,
}

fn resize_region(
    pixels: &Pixels,
    source_w: u32,
    source_h: u32,
    plan: &Plan,
    resizer: &mut Resizer,
) -> Result<Vec<u8>, String> {
    let rgba = pixels.is_rgba();
    let pixel_type = if rgba {
        PixelType::U8x4
    } else {
        PixelType::U8x3
    };
    let src = ImageRef::new(source_w, source_h, pixels.bytes(), pixel_type)
        .map_err(|e| format!("cannot prepare resize source: {e}"))?;
    let mut dst = Image::new(plan.tmp_w, plan.tmp_h, pixel_type);
    let options = ResizeOptions::new()
        .crop(plan.crop_left, plan.crop_top, plan.crop_w, plan.crop_h)
        .use_alpha(rgba);
    resizer
        .resize(&src, &mut dst, &options)
        .map_err(|e| format!("cannot resize image: {e}"))?;
    Ok(dst.into_vec())
}

fn rotate_pixels(
    tmp: Vec<u8>,
    tmp_w: u32,
    tmp_h: u32,
    angle: u16,
    out_w: u32,
    out_h: u32,
    channels: usize,
) -> Vec<u8> {
    if angle == 0 {
        return tmp;
    }
    debug_assert_eq!(
        tmp.len(),
        tmp_w as usize * tmp_h as usize * channels
    );
    let mut out = vec![0u8; out_w as usize * out_h as usize * channels];
    for y in 0..out_h {
        for x in 0..out_w {
            let (sx, sy) = match angle {
                90 => (y, out_w - 1 - x),
                180 => (out_w - 1 - x, out_h - 1 - y),
                270 => (out_h - 1 - y, x),
                _ => (x, y),
            };
            debug_assert!(sx < tmp_w && sy < tmp_h);
            let src = ((sy as usize * tmp_w as usize) + sx as usize) * channels;
            let dst = ((y as usize * out_w as usize) + x as usize) * channels;
            out[dst..dst + channels].copy_from_slice(&tmp[src..src + channels]);
        }
    }
    out
}

pub(crate) fn background_at(background: Background, x: u32, y: u32) -> [u8; 3] {
    match background {
        Background::Solid(rgb) => rgb,
        Background::Checkerboard => {
            let dark = ((x / CHECKER_CELL) + (y / CHECKER_CELL)) % 2 == 0;
            if dark { CHECKER_DARK } else { CHECKER_LIGHT }
        }
    }
}

pub(crate) fn fill_background(width: u32, height: u32, background: Background) -> Vec<u8> {
    let mut out = vec![0u8; width as usize * height as usize * 3];
    match background {
        Background::Solid([r, g, b]) => {
            for px in out.chunks_exact_mut(3) {
                px[0] = r;
                px[1] = g;
                px[2] = b;
            }
        }
        Background::Checkerboard => {
            for y in 0..height {
                for x in 0..width {
                    let rgb = background_at(Background::Checkerboard, x, y);
                    let idx = ((y as usize * width as usize) + x as usize) * 3;
                    out[idx..idx + 3].copy_from_slice(&rgb);
                }
            }
        }
    }
    out
}

fn blit(
    out: &mut [u8],
    out_w: u32,
    x0: u32,
    y0: u32,
    width: u32,
    height: u32,
    src: &[u8],
    channels: usize,
) {
    for row in 0..height {
        let oy = y0 + row;
        for col in 0..width {
            let ox = x0 + col;
            let s = ((row as usize * width as usize) + col as usize) * channels;
            let o = ((oy as usize * out_w as usize) + ox as usize) * 3;
            if channels == 3 {
                out[o..o + 3].copy_from_slice(&src[s..s + 3]);
            } else {
                let alpha = u32::from(src[s + 3]);
                if alpha == 255 {
                    out[o..o + 3].copy_from_slice(&src[s..s + 3]);
                } else if alpha > 0 {
                    let inv = 255 - alpha;
                    for c in 0..3 {
                        let blended = (u32::from(src[s + c]) * alpha
                            + u32::from(out[o + c]) * inv
                            + 127)
                            / 255;
                        out[o + c] = blended as u8;
                    }
                }
            }
        }
    }
}

/// Resize an RGBA buffer to exact target dimensions with alpha-aware
/// filtering (used when preparing display-bounded animation master frames).
pub(crate) fn scale_rgba(
    source: &[u8],
    width: u32,
    height: u32,
    target_w: u32,
    target_h: u32,
) -> Result<Vec<u8>, String> {
    let expected = width as usize * height as usize * 4;
    if source.len() != expected || target_w == 0 || target_h == 0 {
        return Err("invalid RGBA scale request".to_owned());
    }
    let src = ImageRef::new(width, height, source, PixelType::U8x4)
        .map_err(|e| format!("cannot prepare RGBA source: {e}"))?;
    let mut dst = Image::new(target_w, target_h, PixelType::U8x4);
    let mut resizer = Resizer::new();
    let options = ResizeOptions::new().use_alpha(true);
    resizer
        .resize(&src, &mut dst, &options)
        .map_err(|e| format!("cannot resize RGBA image: {e}"))?;
    Ok(dst.into_vec())
}

/// Validate an inline/graphic viewport box against the alpha graphic caps.
pub(crate) fn validate_graphic_box(width: u32, height: u32) -> Result<(), String> {
    if width == 0 || height == 0 {
        return Err("graphic viewport width or height is zero".to_owned());
    }
    if width > super::GRAPHIC_MAX_SIDE || height > super::GRAPHIC_MAX_SIDE {
        return Err(format!(
            "graphic viewport is {width}x{height}, exceeding the {} pixel side limit",
            super::GRAPHIC_MAX_SIDE
        ));
    }
    let pixels = u64::from(width)
        .checked_mul(u64::from(height))
        .ok_or_else(|| "graphic viewport pixel count overflow".to_owned())?;
    if pixels > super::GRAPHIC_MAX_PIXELS {
        return Err(format!(
            "graphic viewport is {width}x{height} ({pixels} pixels), exceeding the {} pixel limit",
            super::GRAPHIC_MAX_PIXELS
        ));
    }
    Ok(())
}

/// Validate a graphic viewport box for the requested render mode. Still mode
/// uses the existing 1M pixel cap; Animated mode uses the animation cap.
pub(crate) fn validate_graphic_box_for(
    width: u32,
    height: u32,
    animated: bool,
) -> Result<(), String> {
    if !animated {
        return validate_graphic_box(width, height);
    }
    if width == 0 || height == 0 {
        return Err("graphic viewport width or height is zero".to_owned());
    }
    if width > super::GRAPHIC_MAX_SIDE || height > super::GRAPHIC_MAX_SIDE {
        return Err(format!(
            "graphic viewport is {width}x{height}, exceeding the {} pixel side limit",
            super::GRAPHIC_MAX_SIDE
        ));
    }
    let pixels = u64::from(width)
        .checked_mul(u64::from(height))
        .ok_or_else(|| "graphic viewport pixel count overflow".to_owned())?;
    if pixels > super::GRAPHIC_ANIM_MAX_FRAME_PIXELS {
        return Err(format!(
            "animated graphic viewport is {width}x{height} ({pixels} pixels), exceeding the {} pixel limit",
            super::GRAPHIC_ANIM_MAX_FRAME_PIXELS
        ));
    }
    Ok(())
}

fn resize_graphic_pixels(
    source: &[u8],
    source_w: u32,
    source_h: u32,
    target_w: u32,
    target_h: u32,
    pixel_type: PixelType,
    use_alpha: bool,
) -> Result<Vec<u8>, String> {
    let src = ImageRef::new(source_w, source_h, source, pixel_type)
        .map_err(|e| format!("cannot prepare graphic resize source: {e}"))?;
    let mut dst = Image::new(target_w, target_h, pixel_type);
    let mut resizer = Resizer::new();
    let options = ResizeOptions::new().use_alpha(use_alpha);
    resizer
        .resize(&src, &mut dst, &options)
        .map_err(|e| format!("cannot resize graphic image: {e}"))?;
    Ok(dst.into_vec())
}

/// Render one prepared frame as straight-alpha RGBA in the exact requested
/// box (upscaling allowed), centered with transparent zero padding. No
/// background/matte is composited.
fn render_graphic_frame(
    frame: &PreparedFrame,
    source_w: u32,
    source_h: u32,
    width: u32,
    height: u32,
) -> Result<Vec<u8>, String> {
    if frame.width != source_w || frame.height != source_h {
        return Err("animation frames have mismatched dimensions".to_owned());
    }
    if source_w == 0 || source_h == 0 {
        return Err("image has zero width or height".to_owned());
    }
    let source_pixels = (source_w as usize)
        .checked_mul(source_h as usize)
        .ok_or_else(|| "image dimensions overflow".to_owned())?;
    let scale = (f64::from(width) / f64::from(source_w))
        .min(f64::from(height) / f64::from(source_h));
    let target_w = ((f64::from(source_w) * scale).round() as u32).clamp(1, width);
    let target_h = ((f64::from(source_h) * scale).round() as u32).clamp(1, height);
    let resized_rgba = match &frame.pixels {
        Pixels::Rgb(rgb) => {
            let rgb_len = source_pixels
                .checked_mul(3)
                .ok_or_else(|| "image dimensions overflow".to_owned())?;
            if rgb.len() != rgb_len {
                return Err("image frame has an unexpected RGB buffer size".to_owned());
            }
            let resized = resize_graphic_pixels(
                rgb,
                source_w,
                source_h,
                target_w,
                target_h,
                PixelType::U8x3,
                false,
            )?;
            if resized.len() != target_w as usize * target_h as usize * 3 {
                return Err("resized graphic RGB buffer has an unexpected size".to_owned());
            }
            let mut rgba = Vec::with_capacity(target_w as usize * target_h as usize * 4);
            for px in resized.chunks_exact(3) {
                rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
            rgba
        }
        Pixels::Rgba(rgba) => {
            let rgba_len = source_pixels
                .checked_mul(4)
                .ok_or_else(|| "image dimensions overflow".to_owned())?;
            if rgba.len() != rgba_len {
                return Err("image frame has an unexpected RGBA buffer size".to_owned());
            }
            let resized = resize_graphic_pixels(
                rgba,
                source_w,
                source_h,
                target_w,
                target_h,
                PixelType::U8x4,
                true,
            )?;
            if resized.len() != target_w as usize * target_h as usize * 4 {
                return Err("resized graphic RGBA buffer has an unexpected size".to_owned());
            }
            resized
        }
    };
    let output_len = (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| "graphic viewport size overflow".to_owned())?;
    let mut out = vec![0u8; output_len];
    let left = (width - target_w) / 2;
    let top = (height - target_h) / 2;
    let row_bytes = target_w as usize * 4;
    for y in 0..target_h {
        let src_start = y as usize * row_bytes;
        let dst_start = ((top as usize + y as usize) * width as usize + left as usize) * 4;
        out[dst_start..dst_start + row_bytes]
            .copy_from_slice(&resized_rgba[src_start..src_start + row_bytes]);
    }
    if out.len() != output_len {
        return Err("graphic output has an unexpected buffer size".to_owned());
    }
    Ok(out)
}

/// Render a prepared image as straight-alpha RGBA frames in the exact viewport
/// box. Still mode returns frame 0 only with delay 0. Animated mode returns
/// every prepared frame of an animated source, subject to the frame count and
/// total byte caps, and returns one frame for a non-animated source.
pub(crate) fn render_graphic_mode(
    prepared: &Prepared,
    width: u32,
    height: u32,
    mode: GraphicRenderMode,
) -> Result<GraphicRendered, String> {
    let animated_mode = matches!(mode, GraphicRenderMode::Animated);
    validate_graphic_box_for(width, height, animated_mode)?;
    let first = prepared
        .frames
        .first()
        .ok_or_else(|| "image contains no frames".to_owned())?;
    let source_w = first.width;
    let source_h = first.height;
    if source_w == 0 || source_h == 0 {
        return Err("image has zero width or height".to_owned());
    }
    let source_animated = prepared.frames.len() > 1 && prepared.meta.animated;
    let frame_limit = if animated_mode && source_animated {
        super::GRAPHIC_ANIM_MAX_FRAMES
    } else {
        1
    };
    let frame_bytes = (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| "graphic viewport size overflow".to_owned())?;
    let mut frames = Vec::new();
    let mut total_bytes = 0usize;
    for frame in prepared.frames.iter().take(frame_limit) {
        if animated_mode
            && !frames.is_empty()
            && total_bytes
                .checked_add(frame_bytes)
                .is_none_or(|total| total > super::GRAPHIC_ANIM_MAX_BYTES)
        {
            break;
        }
        let rgba = render_graphic_frame(frame, source_w, source_h, width, height)?;
        if rgba.len() != frame_bytes {
            return Err("graphic output has an unexpected buffer size".to_owned());
        }
        let delay_ms = if animated_mode { frame.delay_ms } else { 0 };
        total_bytes = total_bytes.saturating_add(rgba.len());
        frames.push(GraphicFrame {
            rgba: Arc::new(rgba),
            delay_ms,
        });
    }
    let first_frame = frames
        .first()
        .ok_or_else(|| "image contains no frames".to_owned())?;
    let rgba = first_frame.rgba.clone();
    Ok(GraphicRendered {
        meta: prepared.meta.clone(),
        width,
        height,
        rgba,
        frames: Arc::new(frames),
    })
}

/// Render the first frame of a prepared image in Still mode (compatibility
/// wrapper used by tree thumbnails and first-frame probes).
pub(crate) fn render_graphic(
    prepared: &Prepared,
    width: u32,
    height: u32,
) -> Result<GraphicRendered, String> {
    render_graphic_mode(prepared, width, height, GraphicRenderMode::Still)
}

/// Decide whether another RGB frame of `frame_bytes` fits within the bounded
/// rendered-animation payload. Frame 0 is always accepted when it fits the cap
/// on its own; a frame larger than the whole cap is rejected before any pixel
/// allocation.
fn render_budget_allows(
    frames_so_far: usize,
    total_bytes: usize,
    frame_bytes: usize,
) -> Result<bool, String> {
    if frame_bytes > ANIM_RENDER_MAX_BYTES {
        return Err(format!(
            "rendered frame is {frame_bytes} bytes, exceeding the {} MiB animation render limit",
            ANIM_RENDER_MAX_BYTES / (1024 * 1024)
        ));
    }
    if frames_so_far == 0 {
        return Ok(true);
    }
    Ok(total_bytes
        .checked_add(frame_bytes)
        .is_some_and(|total| total <= ANIM_RENDER_MAX_BYTES))
}

/// Render all prepared frames for one viewport and return RGB frames. The
/// total rendered RGB payload is capped by `ANIM_RENDER_MAX_BYTES`; frames are
/// truncated before allocating a frame that would exceed the cap. Meta keeps
/// the source frame count.
pub(crate) fn render(prepared: &Prepared, view: ViewSpec) -> Result<Rendered, String> {
    let first = prepared
        .frames
        .first()
        .ok_or_else(|| "image contains no frames".to_owned())?;
    let source_w = first.width;
    let source_h = first.height;
    let animated = prepared.frames.len() > 1 || prepared.meta.animated;
    let geometry = Geometry::new(source_w, source_h, &view, animated)?;
    let plan = geometry.plan();
    let frame_bytes = (geometry.out_w as usize)
        .checked_mul(geometry.out_h as usize)
        .and_then(|pixels| pixels.checked_mul(3))
        .ok_or_else(|| "rendered frame size overflow".to_owned())?;
    let mut resizer = Resizer::new();
    let mut frames = Vec::with_capacity(prepared.frames.len());
    let mut total_bytes = 0usize;
    for frame in &prepared.frames {
        if frame.width != source_w || frame.height != source_h {
            return Err("animation frames have mismatched dimensions".to_owned());
        }
        if !render_budget_allows(frames.len(), total_bytes, frame_bytes)? {
            break;
        }
        let mut rgb = fill_background(geometry.out_w, geometry.out_h, view.background);
        if let Some(plan) = &plan {
            let channels = if frame.pixels.is_rgba() { 4 } else { 3 };
            let tmp = resize_region(&frame.pixels, source_w, source_h, plan, &mut resizer)?;
            let rotated = rotate_pixels(
                tmp,
                plan.tmp_w,
                plan.tmp_h,
                plan.angle,
                plan.dw,
                plan.dh,
                channels,
            );
            blit(
                &mut rgb,
                geometry.out_w,
                plan.dx0,
                plan.dy0,
                plan.dw,
                plan.dh,
                &rotated,
                channels,
            );
        }
        if rgb.len() != frame_bytes {
            return Err("rendered frame has an unexpected buffer size".to_owned());
        }
        total_bytes = total_bytes
            .checked_add(frame_bytes)
            .ok_or_else(|| "rendered animation byte count overflow".to_owned())?;
        frames.push(FrameRgb {
            width: geometry.out_w,
            height: geometry.out_h,
            rgb: Arc::new(rgb),
            delay_ms: frame.delay_ms,
        });
    }
    Ok(Rendered {
        meta: prepared.meta.clone(),
        frames: Arc::new(frames),
        width: geometry.out_w,
        height: geometry.out_h,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::imaging::decode::{Prepared, PreparedFrame};
    use crate::imaging::{Background, Meta, ViewSpec};

    fn frame_rgb(width: u32, height: u32, pixels: Vec<u8>, delay_ms: u32) -> PreparedFrame {
        PreparedFrame {
            width,
            height,
            pixels: Pixels::Rgb(pixels),
            delay_ms,
        }
    }

    fn frame_rgba(width: u32, height: u32, pixels: Vec<u8>, delay_ms: u32) -> PreparedFrame {
        PreparedFrame {
            width,
            height,
            pixels: Pixels::Rgba(pixels),
            delay_ms,
        }
    }

    fn prepared(
        width: u32,
        height: u32,
        format: &str,
        frames: Vec<PreparedFrame>,
    ) -> Prepared {
        Prepared {
            meta: Meta {
                format: format.to_owned(),
                width,
                height,
                frames: frames.len(),
                animated: frames.len() > 1,
                bytes: 0,
            },
            frames,
        }
    }

    fn view(width: u32, height: u32) -> ViewSpec {
        ViewSpec {
            width,
            height,
            zoom: 1.0,
            center_x: 0.5,
            center_y: 0.5,
            angle: 0,
            background: Background::Solid([0, 0, 255]),
        }
    }

    fn pixel(frame: &FrameRgb, x: u32, y: u32) -> [u8; 3] {
        let idx = ((y * frame.width + x) as usize) * 3;
        [frame.rgb[idx], frame.rgb[idx + 1], frame.rgb[idx + 2]]
    }

    fn halves(width: u32, height: u32) -> Vec<u8> {
        let mut data = Vec::with_capacity(width as usize * height as usize * 3);
        for _y in 0..height {
            for x in 0..width {
                if x < width / 2 {
                    data.extend_from_slice(&[255, 0, 0]);
                } else {
                    data.extend_from_slice(&[0, 255, 0]);
                }
            }
        }
        data
    }

    #[test]
    fn output_dimensions_preserve_aspect_and_apply_caps() {
        let mut v = view(800, 600);
        assert_eq!(output_dimensions(&v, false).unwrap(), (800, 600));
        v = view(4000, 3000);
        let (w, h) = output_dimensions(&v, false).unwrap();
        assert!(u64::from(w) * u64::from(h) <= DISPLAY_MAX_PIXELS);
        assert!(w <= DISPLAY_MAX_SIDE && h <= DISPLAY_MAX_SIDE);
        assert!((f64::from(w) / f64::from(h) - 4.0 / 3.0).abs() < 0.01);
        v = view(8000, 100);
        let (w, h) = output_dimensions(&v, false).unwrap();
        assert!(w <= 4096 && u64::from(w) * u64::from(h) <= DISPLAY_MAX_PIXELS);
        assert!(w > h);
        v = view(1000, 1000);
        let (w, h) = output_dimensions(&v, true).unwrap();
        assert_eq!((w, h), (707, 707));
        assert!(u64::from(w) * u64::from(h) <= 500_000);
        v = view(0, 100);
        assert!(output_dimensions(&v, false).is_err());
        v = view(100, 0);
        assert!(output_dimensions(&v, false).is_err());
    }

    #[test]
    fn angle_and_zoom_normalization() {
        assert_eq!(normalize_angle(0), 0);
        assert_eq!(normalize_angle(90), 90);
        assert_eq!(normalize_angle(180), 180);
        assert_eq!(normalize_angle(270), 270);
        assert_eq!(normalize_angle(360), 0);
        assert_eq!(normalize_angle(450), 90);
        assert_eq!(normalize_angle(89), 90);
        assert_eq!(normalize_angle(44), 0);
        assert_eq!(normalize_angle(315), 0);
        assert_eq!(sanitize_zoom(f32::NAN), 1.0);
        assert_eq!(sanitize_zoom(0.0), f64::from(MIN_ZOOM));
        assert_eq!(sanitize_zoom(-5.0), f64::from(MIN_ZOOM));
        assert_eq!(sanitize_zoom(1e9), f64::from(MAX_ZOOM));
        assert_eq!(sanitize_center(f32::NAN), 0.5);
        assert_eq!(sanitize_center(-1.0), 0.0);
        assert_eq!(sanitize_center(2.0), 1.0);
    }

    #[test]
    fn checkerboard_uses_16px_squares() {
        assert_eq!(background_at(Background::Checkerboard, 0, 0), [0x20; 3]);
        assert_eq!(background_at(Background::Checkerboard, 15, 15), [0x20; 3]);
        assert_eq!(background_at(Background::Checkerboard, 16, 0), [0x30; 3]);
        assert_eq!(background_at(Background::Checkerboard, 0, 16), [0x30; 3]);
        assert_eq!(background_at(Background::Checkerboard, 16, 16), [0x20; 3]);
        assert_eq!(background_at(Background::Solid([1, 2, 3]), 16, 16), [1, 2, 3]);
    }

    #[test]
    fn fit_letterboxes_with_background_and_alpha_composites() {
        let solid = vec![255u8; 4 * 4 * 3];
        let prep = prepared(4, 4, "png", vec![frame_rgb(4, 4, solid, 0)]);
        // Master 4x4 square into a 4x2 viewport: fit 2x2, centered, letterboxed.
        let mut v = view(4, 2);
        v.background = Background::Solid([10, 20, 30]);
        let rendered = render(&prep, v).unwrap();
        assert_eq!((rendered.width, rendered.height), (4, 2));
        let f = &rendered.frames[0];
        assert_eq!(pixel(f, 0, 0), [10, 20, 30]);
        assert_eq!(pixel(f, 3, 0), [10, 20, 30]);
        assert_eq!(pixel(f, 1, 0), [255, 255, 255]);
        assert_eq!(pixel(f, 2, 0), [255, 255, 255]);

        // RGBA alpha over solid and checkerboard backgrounds.
        let alpha = prepared(
            1,
            1,
            "png",
            vec![frame_rgba(1, 1, vec![255, 0, 0, 128], 0)],
        );
        let mut v = view(1, 1);
        v.background = Background::Solid([0, 0, 255]);
        let out = render(&alpha, v).unwrap();
        assert_eq!(pixel(&out.frames[0], 0, 0), [128, 0, 127]);

        let transparent = prepared(
            1,
            1,
            "png",
            vec![frame_rgba(1, 1, vec![0, 0, 0, 0], 0)],
        );
        let mut v = view(1, 1);
        v.background = Background::Checkerboard;
        let out = render(&transparent, v).unwrap();
        assert_eq!(pixel(&out.frames[0], 0, 0), [0x20; 3]);
        let full = prepared(
            1,
            1,
            "png",
            vec![frame_rgba(1, 1, vec![200, 100, 50, 128], 0)],
        );
        let mut v = view(1, 1);
        v.background = Background::Solid([0, 0, 0]);
        let out = render(&full, v).unwrap();
        assert_eq!(pixel(&out.frames[0], 0, 0), [100, 50, 25]);
    }

    #[test]
    fn zoom_and_pan_clamp_at_edges() {
        // 40x40 image, left half red, right half green. Zoom 2 in a 40x40
        // viewport gives a 80x80 scaled image; pan centers select halves.
        let prep = prepared(40, 40, "png", vec![frame_rgb(40, 40, halves(40, 40), 0)]);
        let mut v = view(40, 40);
        v.zoom = 2.0;

        v.background = Background::Solid([0, 0, 255]);
        let check_red = |rendered: &Rendered| {
            for frame in rendered.frames.iter() {
                for y in 0..frame.height {
                    for x in 0..frame.width {
                        let px = pixel(frame, x, y);
                        assert_eq!(px[2], 0, "background leaked at ({x},{y}): {px:?}");
                        assert!(
                            px[0] > px[1],
                            "expected red side at ({x},{y}), got {px:?}"
                        );
                    }
                }
            }
        };
        let check_green = |rendered: &Rendered| {
            for frame in rendered.frames.iter() {
                for y in 0..frame.height {
                    for x in 0..frame.width {
                        let px = pixel(frame, x, y);
                        assert_eq!(px[2], 0, "background leaked at ({x},{y}): {px:?}");
                        assert!(
                            px[1] > px[0],
                            "expected green side at ({x},{y}), got {px:?}"
                        );
                    }
                }
            }
        };

        v.center_x = 0.0;
        v.center_y = 0.5;
        check_red(&render(&prep, v).unwrap());

        v.center_x = 0.25; // candidate left = 20 - 0.25*80 = 0 (clamped at edge)
        check_red(&render(&prep, v).unwrap());

        v.center_x = 0.5;
        let middle = render(&prep, v).unwrap();
        assert_eq!(pixel(&middle.frames[0], 5, 20), [255, 0, 0]);
        assert_eq!(pixel(&middle.frames[0], 35, 20), [0, 255, 0]);

        v.center_x = 0.75;
        check_green(&render(&prep, v).unwrap());

        v.center_x = 1.0; // candidate left = 20 - 80 = -60 -> clamped at -40
        check_green(&render(&prep, v).unwrap());
    }

    #[test]
    fn smaller_than_viewport_is_centered_regardless_of_center() {
        let prep = prepared(4, 4, "png", vec![frame_rgb(4, 4, vec![255; 48], 0)]);
        let mut v = view(4, 2);
        v.background = Background::Solid([0, 0, 0]);
        v.zoom = 0.5; // scaled 2x2 centered in 4x2
        v.center_x = 0.0;
        v.center_y = 1.0;
        let out = render(&prep, v).unwrap();
        let f = &out.frames[0];
        assert_eq!(pixel(f, 0, 0), [0, 0, 0]);
        assert_eq!(pixel(f, 1, 0), [255, 255, 255]);
        assert_eq!(pixel(f, 2, 0), [255, 255, 255]);
        assert_eq!(pixel(f, 3, 0), [0, 0, 0]);
    }

    #[test]
    fn rotations_map_quadrants_clockwise() {
        let prep = prepared(40, 20, "png", vec![frame_rgb(40, 20, halves(40, 20), 0)]);

        // 90 CW: source left half becomes top half.
        let mut v = view(20, 40);
        v.angle = 90;
        let out = render(&prep, v).unwrap();
        assert_eq!((out.width, out.height), (20, 40));
        assert_eq!(pixel(&out.frames[0], 10, 5), [255, 0, 0]);
        assert_eq!(pixel(&out.frames[0], 10, 35), [0, 255, 0]);

        // 450 normalizes to 90.
        v.angle = 450;
        let out450 = render(&prep, v).unwrap();
        assert_eq!(pixel(&out450.frames[0], 10, 5), [255, 0, 0]);
        assert_eq!(pixel(&out450.frames[0], 10, 35), [0, 255, 0]);

        // 180: left/right swap.
        let mut v = view(40, 20);
        v.angle = 180;
        let out = render(&prep, v).unwrap();
        assert_eq!(pixel(&out.frames[0], 5, 10), [0, 255, 0]);
        assert_eq!(pixel(&out.frames[0], 35, 10), [255, 0, 0]);

        // 270 CW: source left half becomes bottom half.
        let mut v = view(20, 40);
        v.angle = 270;
        let out = render(&prep, v).unwrap();
        assert_eq!(pixel(&out.frames[0], 10, 5), [0, 255, 0]);
        assert_eq!(pixel(&out.frames[0], 10, 35), [255, 0, 0]);
    }

    #[test]
    fn animation_frames_keep_delays_and_caps() {
        let first = frame_rgb(40, 40, vec![255; 40 * 40 * 3], 100);
        let second = frame_rgb(40, 40, vec![0; 40 * 40 * 3], 200);
        let prep = prepared(40, 40, "gif", vec![first, second]);
        let mut v = view(1000, 1000);
        v.background = Background::Solid([1, 2, 3]);
        let out = render(&prep, v).unwrap();
        assert_eq!((out.width, out.height), (707, 707));
        assert!(u64::from(out.width) * u64::from(out.height) <= 500_000);
        assert_eq!(out.meta.frames, 2);
        assert!(out.meta.animated);
        assert_eq!(out.frames.len(), 2);
        assert_eq!(out.frames[0].delay_ms, 100);
        assert_eq!(out.frames[1].delay_ms, 200);
        for frame in out.frames.iter() {
            assert_eq!(
                frame.rgb.len(),
                out.width as usize * out.height as usize * 3
            );
            assert_eq!((frame.width, frame.height), (out.width, out.height));
        }
    }

    #[test]
    fn animation_render_truncates_frames_to_total_byte_budget() {
        let frames: Vec<_> = (0..300u32)
            .map(|index| {
                frame_rgb(
                    16,
                    16,
                    vec![(index % 256) as u8; 16 * 16 * 3],
                    40 + index,
                )
            })
            .collect();
        let prep = prepared(16, 16, "gif", frames);
        let mut v = view(800, 700);
        v.background = Background::Solid([0, 0, 255]);
        let out = render(&prep, v).unwrap();

        let frame_bytes = out.width as usize * out.height as usize * 3;
        assert!(frame_bytes <= 500_000 * 3);
        let expected_kept = ANIM_RENDER_MAX_BYTES / frame_bytes;
        assert!(expected_kept > 0 && expected_kept < 300);
        assert_eq!(
            out.frames.len(),
            expected_kept,
            "frames are truncated at the total rendered-byte budget"
        );
        let total_rendered = out.frames.len() * frame_bytes;
        assert!(total_rendered <= ANIM_RENDER_MAX_BYTES);
        assert!(total_rendered + frame_bytes > ANIM_RENDER_MAX_BYTES);
        assert!(
            out.frames.len() < out.meta.frames,
            "meta keeps the original source frame count"
        );
        assert_eq!(out.meta.frames, 300);
        assert!(out.meta.animated);
        for (index, frame) in out.frames.iter().enumerate() {
            assert_eq!(frame.rgb.len(), frame_bytes);
            assert_eq!((frame.width, frame.height), (out.width, out.height));
            assert_eq!(frame.delay_ms, 40 + index as u32);
        }
        // Frame order/colors are preserved from the start of the animation.
        let px = |index: usize| {
            let frame = &out.frames[index];
            pixel(frame, frame.width / 2, frame.height / 2)
        };
        assert_eq!(px(0), [0, 0, 0]);
        assert_eq!(px(1), [1, 1, 1]);
        let last = out.frames.len() - 1;
        assert_eq!(px(last), [(last % 256) as u8; 3]);
    }

    #[test]
    fn animation_render_budget_rules_and_single_frame_unchanged() {
        assert!(render_budget_allows(0, 0, ANIM_RENDER_MAX_BYTES).unwrap());
        let err = render_budget_allows(0, 0, ANIM_RENDER_MAX_BYTES + 1).unwrap_err();
        assert!(err.contains("MiB"), "{err}");
        assert!(render_budget_allows(0, 0, ANIM_RENDER_MAX_BYTES / 2).unwrap());
        assert!(render_budget_allows(
            1,
            ANIM_RENDER_MAX_BYTES / 2,
            ANIM_RENDER_MAX_BYTES / 2
        )
        .unwrap());
        assert!(!render_budget_allows(
            1,
            ANIM_RENDER_MAX_BYTES / 2 + 1,
            ANIM_RENDER_MAX_BYTES / 2
        )
        .unwrap());
        assert!(!render_budget_allows(
            2,
            ANIM_RENDER_MAX_BYTES / 2 + 10,
            ANIM_RENDER_MAX_BYTES / 2
        )
        .unwrap());

        // Still/single-frame rendering is unaffected by animation truncation.
        let prep = prepared(
            16,
            16,
            "png",
            vec![frame_rgb(16, 16, vec![9u8; 16 * 16 * 3], 0)],
        );
        let out = render(&prep, view(800, 700)).unwrap();
        assert_eq!(out.frames.len(), 1);
        assert_eq!(out.meta.frames, 1);
        assert!(!out.meta.animated);
        assert_eq!(
            out.frames[0].rgb.len(),
            out.width as usize * out.height as usize * 3
        );
        assert!(out.frames[0].rgb.len() <= ANIM_RENDER_MAX_BYTES);
    }

    #[test]
    fn zero_viewport_is_rejected_and_meta_is_preserved() {
        let prep = prepared(2, 2, "png", vec![frame_rgb(2, 2, vec![1; 12], 0)]);
        let v = view(0, 0);
        assert!(render(&prep, v).is_err());
        let mut v = view(2, 2);
        v.background = Background::Checkerboard;
        let out = render(&prep, v).unwrap();
        assert_eq!(out.meta.format, "png");
        assert_eq!((out.meta.width, out.meta.height), (2, 2));
        assert_eq!((out.width, out.height), (2, 2));
        assert_eq!(out.frames.len(), 1);
    }

    #[test]
    fn scale_rgba_preserves_solid_color() {
        let source = vec![10u8, 20, 30, 255].repeat(100);
        let scaled = scale_rgba(&source, 10, 10, 5, 5).unwrap();
        assert_eq!(scaled.len(), 5 * 5 * 4);
        for px in scaled.chunks_exact(4) {
            assert_eq!(px, &[10, 20, 30, 255]);
        }
        assert!(scale_rgba(&source[..3], 10, 10, 5, 5).is_err());
    }

    fn rgba_pixel(rendered: &GraphicRendered, x: u32, y: u32) -> [u8; 4] {
        let idx = ((y * rendered.width + x) as usize) * 4;
        [
            rendered.rgba[idx],
            rendered.rgba[idx + 1],
            rendered.rgba[idx + 2],
            rendered.rgba[idx + 3],
        ]
    }

    #[test]
    fn graphic_render_preserves_alpha_and_first_frame_meta() {
        let prep = prepared(
            1,
            1,
            "png",
            vec![
                frame_rgba(1, 1, vec![10, 20, 30, 128], 100),
                frame_rgba(1, 1, vec![0, 0, 0, 255], 100),
            ],
        );
        let out = render_graphic(&prep, 4, 4).unwrap();
        assert_eq!((out.width, out.height), (4, 4));
        assert_eq!(out.rgba.len(), 4 * 4 * 4);
        assert_eq!(out.meta.format, "png");
        assert_eq!(out.meta.frames, 2);
        assert!(out.meta.animated);
        assert_eq!((out.meta.width, out.meta.height), (1, 1));
        assert_eq!(out.frames.len(), 1, "Still mode keeps only frame 0");
        assert_eq!(out.frames[0].delay_ms, 0, "Still mode reports delay 0");
        assert!(
            Arc::ptr_eq(&out.rgba, &out.frames[0].rgba),
            "frame 0 must share the backwards-compatible rgba Arc"
        );
        assert_eq!(out.bytes(), out.rgba.len(), "unique bytes count frame 0 once");
        for px in out.rgba.chunks_exact(4) {
            assert_eq!(px, &[10, 20, 30, 128], "straight alpha must be preserved");
        }
    }

    #[test]
    fn graphic_render_letterboxes_portrait_and_landscape_transparently() {
        let portrait = prepared(
            1,
            2,
            "png",
            vec![frame_rgba(1, 2, vec![255, 0, 0, 255].repeat(2), 0)],
        );
        let out = render_graphic(&portrait, 4, 4).unwrap();
        assert_eq!(out.rgba.len(), 4 * 4 * 4);
        for y in 0..4 {
            assert_eq!(rgba_pixel(&out, 0, y), [0, 0, 0, 0]);
            assert_eq!(rgba_pixel(&out, 3, y), [0, 0, 0, 0]);
            assert_eq!(rgba_pixel(&out, 1, y)[3], 255);
            assert_eq!(rgba_pixel(&out, 2, y)[3], 255);
            assert_eq!(&rgba_pixel(&out, 1, y)[..3], &[255, 0, 0]);
        }

        let landscape = prepared(
            2,
            1,
            "png",
            vec![frame_rgba(2, 1, vec![0, 255, 0, 255].repeat(2), 0)],
        );
        let out = render_graphic(&landscape, 4, 4).unwrap();
        for x in 0..4 {
            assert_eq!(rgba_pixel(&out, x, 0), [0, 0, 0, 0]);
            assert_eq!(rgba_pixel(&out, x, 3), [0, 0, 0, 0]);
            assert_eq!(rgba_pixel(&out, x, 1), [0, 255, 0, 255]);
            assert_eq!(rgba_pixel(&out, x, 2), [0, 255, 0, 255]);
        }
    }

    #[test]
    fn graphic_render_upscales_small_rgb_image_and_sets_alpha() {
        let mut rgb = Vec::with_capacity(2 * 1 * 3);
        rgb.extend_from_slice(&[255, 0, 0]);
        rgb.extend_from_slice(&[0, 255, 0]);
        let prep = prepared(2, 1, "png", vec![frame_rgb(2, 1, rgb, 0)]);
        let out = render_graphic(&prep, 8, 4).unwrap();
        assert_eq!((out.width, out.height), (8, 4));
        assert_eq!(out.rgba.len(), 8 * 4 * 4);
        // Exact aspect 2:1 fills the 8x4 box with no padding.
        for y in 0..4 {
            for x in 0..8 {
                assert_eq!(rgba_pixel(&out, x, y)[3], 255, "RGB pixels must be opaque at ({x},{y})");
            }
        }
        assert_eq!(&rgba_pixel(&out, 0, 0)[..3], &[255, 0, 0]);
        assert_eq!(&rgba_pixel(&out, 7, 0)[..3], &[0, 255, 0]);
        // Still RGB source letterboxed vertically keeps transparent padding.
        let portrait = prepared(1, 2, "png", vec![frame_rgb(1, 2, vec![9, 8, 7].repeat(2), 0)]);
        let out = render_graphic(&portrait, 4, 4).unwrap();
        assert_eq!(rgba_pixel(&out, 0, 0), [0, 0, 0, 0]);
        assert_eq!(rgba_pixel(&out, 3, 3), [0, 0, 0, 0]);
        assert_eq!(rgba_pixel(&out, 1, 0), [9, 8, 7, 255]);
    }

    #[test]
    fn graphic_viewport_validation_rejects_zero_and_oversize() {
        assert!(validate_graphic_box(0, 4).is_err());
        assert!(validate_graphic_box(4, 0).is_err());
        assert!(validate_graphic_box(0, 0).is_err());
        assert!(validate_graphic_box(super::super::GRAPHIC_MAX_SIDE + 1, 1).is_err());
        assert!(validate_graphic_box(1, super::super::GRAPHIC_MAX_SIDE + 1).is_err());
        assert!(validate_graphic_box(2048, 2048).is_err());
        assert!(validate_graphic_box(1001, 1000).is_err());
        assert!(validate_graphic_box(1000, 1000).is_ok());
        assert!(validate_graphic_box(2048, 1).is_ok());
        let prep = prepared(1, 1, "png", vec![frame_rgb(1, 1, vec![1, 2, 3], 0)]);
        assert!(render_graphic(&prep, 0, 4).is_err());
        assert!(render_graphic(&prep, 4, 0).is_err());
        let err = render_graphic(&prep, 2049, 1).unwrap_err();
        assert!(err.contains("2048") || err.to_lowercase().contains("side"), "{err}");
        let err = render_graphic(&prep, 1001, 1000).unwrap_err();
        assert!(err.contains("1000000") || err.to_lowercase().contains("pixel"), "{err}");
    }

    #[test]
    fn animated_mode_box_cap_rejects_500k_but_still_accepts_it() {
        // 707 * 708 = 500,556 pixels: above animation cap, below still cap.
        let (w, h) = (707, 708);
        assert!(u64::from(w) * u64::from(h) > super::super::GRAPHIC_ANIM_MAX_FRAME_PIXELS);
        assert!(u64::from(w) * u64::from(h) <= super::super::GRAPHIC_MAX_PIXELS);
        assert!(validate_graphic_box(w, h).is_ok());
        assert!(validate_graphic_box_for(w, h, false).is_ok());
        let err = validate_graphic_box_for(w, h, true).unwrap_err();
        assert!(err.contains("500000"), "{err}");
        assert!(err.to_lowercase().contains("animated"), "{err}");
        // Zero and side caps also apply to Animated mode.
        assert!(validate_graphic_box_for(0, 1, true).is_err());
        assert!(validate_graphic_box_for(2049, 1, true).is_err());
        assert!(validate_graphic_box_for(2048, 1, true).is_ok());

        let prep = prepared(1, 1, "png", vec![frame_rgb(1, 1, vec![1, 2, 3], 0)]);
        assert!(render_graphic(&prep, w, h).is_ok());
        let err = render_graphic_mode(&prep, w, h, GraphicRenderMode::Animated).unwrap_err();
        assert!(err.contains("500000"), "{err}");
    }

    #[test]
    fn animated_mode_renders_all_frames_with_delays_and_alpha() {
        // 3 frames 2x1: red opaque, green half alpha, blue opaque.
        let f0 = frame_rgba(2, 1, vec![255, 0, 0, 255, 255, 0, 0, 255], 50);
        let f1 = frame_rgba(2, 1, vec![0, 255, 0, 128, 0, 255, 0, 128], 100);
        let f2 = frame_rgba(2, 1, vec![0, 0, 255, 255, 0, 0, 255, 255], 250);
        let prep = prepared(2, 1, "gif", vec![f0, f1, f2]);
        let out = render_graphic_mode(&prep, 4, 4, GraphicRenderMode::Animated).unwrap();
        assert_eq!((out.width, out.height), (4, 4));
        assert_eq!(out.frames.len(), 3);
        assert_eq!(out.frames[0].delay_ms, 50);
        assert_eq!(out.frames[1].delay_ms, 100);
        assert_eq!(out.frames[2].delay_ms, 250);
        assert!(Arc::ptr_eq(&out.rgba, &out.frames[0].rgba));
        for frame in out.frames.iter() {
            assert_eq!(frame.rgba.len(), 4 * 4 * 4);
        }
        assert_eq!(out.bytes(), 3 * 4 * 4 * 4);
        // 2:1 source fit into 4x4 gives a 4x2 strip centered vertically with
        // transparent rows 0 and 3.
        let px = |frame: usize, x: u32, y: u32| {
            let idx = ((y * out.width + x) as usize) * 4;
            let rgba = &out.frames[frame].rgba;
            [rgba[idx], rgba[idx + 1], rgba[idx + 2], rgba[idx + 3]]
        };
        assert_eq!(px(0, 0, 0), [0, 0, 0, 0]);
        assert_eq!(px(0, 0, 1), [255, 0, 0, 255]);
        let green = px(1, 0, 1);
        assert_eq!(green[3], 128, "straight alpha is preserved");
        assert!(green[1] >= 250, "green channel preserved: {green:?}");
        assert_eq!(px(1, 3, 1)[3], 128);
        assert_eq!(px(2, 0, 2), [0, 0, 255, 255]);
        assert_eq!(px(2, 0, 3), [0, 0, 0, 0]);
    }

    #[test]
    fn animated_mode_non_animated_source_returns_one_frame() {
        // Single prepared frame: one frame even in Animated mode.
        let single = prepared(
            1,
            1,
            "png",
            vec![frame_rgba(1, 1, vec![9, 8, 7, 200], 0)],
        );
        let out = render_graphic_mode(&single, 2, 2, GraphicRenderMode::Animated).unwrap();
        assert_eq!(out.frames.len(), 1);
        assert!(Arc::ptr_eq(&out.rgba, &out.frames[0].rgba));
        assert_eq!(out.frames[0].rgba.len(), 2 * 2 * 4);

        // Multiple frames but meta.animated == false is treated as non-animated.
        let mut meta = Meta {
            format: "gif".to_owned(),
            width: 1,
            height: 1,
            frames: 2,
            animated: false,
            bytes: 0,
        };
        meta.animated = false;
        let prep = Prepared {
            meta,
            frames: vec![
                frame_rgb(1, 1, vec![1, 2, 3], 100),
                frame_rgb(1, 1, vec![4, 5, 6], 100),
            ],
        };
        let out = render_graphic_mode(&prep, 1, 1, GraphicRenderMode::Animated).unwrap();
        assert_eq!(out.frames.len(), 1);
        assert_eq!(out.frames[0].delay_ms, 100);
        assert_eq!(&out.frames[0].rgba.as_slice()[..3], &[1, 2, 3]);
    }

    #[test]
    fn animated_mode_truncates_at_frame_cap_120() {
        let frames: Vec<_> = (0..130u32)
            .map(|index| frame_rgb(1, 1, vec![(index % 255) as u8, 0, 0], 10 + index))
            .collect();
        let prep = prepared(1, 1, "gif", frames);
        assert!(prep.meta.frames > super::super::GRAPHIC_ANIM_MAX_FRAMES);
        let out = render_graphic_mode(&prep, 1, 1, GraphicRenderMode::Animated).unwrap();
        assert_eq!(out.frames.len(), super::super::GRAPHIC_ANIM_MAX_FRAMES);
        assert_eq!(out.frames[0].delay_ms, 10);
        assert_eq!(out.frames[119].delay_ms, 129);
        assert_eq!(out.bytes(), 120 * 4);
    }

    #[test]
    fn animated_mode_truncates_at_byte_cap_8mib() {
        // 256x256 box -> 256 KiB RGBA per frame; 8 MiB fits exactly 32 frames.
        let frames: Vec<_> = (0..40u32)
            .map(|index| frame_rgba(1, 1, vec![(index % 255) as u8, 1, 2, 255], 40))
            .collect();
        let prep = prepared(1, 1, "gif", frames);
        let out = render_graphic_mode(&prep, 256, 256, GraphicRenderMode::Animated).unwrap();
        let expected_frames =
            super::super::GRAPHIC_ANIM_MAX_BYTES / (256 * 256 * 4);
        assert_eq!(expected_frames, 32);
        assert_eq!(out.frames.len(), expected_frames);
        assert_eq!(
            out.bytes(),
            super::super::GRAPHIC_ANIM_MAX_BYTES,
            "byte cap truncates before exceeding 8 MiB"
        );
        assert!(Arc::ptr_eq(&out.rgba, &out.frames[0].rgba));
        // Every kept frame is full box RGBA and frame 0 is retained.
        for frame in out.frames.iter() {
            assert_eq!(frame.rgba.len(), 256 * 256 * 4);
            assert_eq!(frame.delay_ms, 40);
        }
    }

    #[test]
    fn graphic_rendered_bytes_counts_unique_frame_allocations() {
        let shared = Arc::new(vec![1u8; 8]);
        let distinct = Arc::new(vec![2u8; 12]);
        let empty_meta = Meta {
            format: "gif".to_owned(),
            width: 1,
            height: 1,
            frames: 3,
            animated: true,
            bytes: 0,
        };
        let rendered = GraphicRendered {
            meta: empty_meta,
            width: 1,
            height: 1,
            rgba: shared.clone(),
            frames: Arc::new(vec![
                GraphicFrame {
                    rgba: shared.clone(),
                    delay_ms: 0,
                },
                GraphicFrame {
                    rgba: distinct.clone(),
                    delay_ms: 100,
                },
                GraphicFrame {
                    rgba: shared.clone(),
                    delay_ms: 100,
                },
            ]),
        };
        assert_eq!(rendered.bytes(), 8 + 12, "shared Arc counted once");
    }
}
