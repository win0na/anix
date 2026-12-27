//! Safe local file reading, magic sniffing, native raster decoding, and
//! external-converter dispatch for the imaging worker.

use std::ffi::CString;
use std::fs::File;
use std::io::{BufReader, Cursor, Read};
use std::os::fd::FromRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use image::codecs::gif::GifDecoder;
use image::codecs::png::PngDecoder;
use image::codecs::webp::WebPDecoder;
use image::metadata::Orientation;
use image::{
    AnimationDecoder, DynamicImage, GenericImageView, ImageDecoder, ImageFormat, ImageReader,
    Limits, RgbImage, RgbaImage,
};

use super::convert::{self, ConvertConfig};
use super::render;

pub(crate) const SOURCE_MAX_BYTES: usize = 64 * 1024 * 1024;
pub(crate) const MAX_IMAGE_SIDE: u32 = 12_000;
pub(crate) const MAX_STILL_PIXELS: u64 = 64_000_000;
pub(crate) const MAX_ALLOC: u64 = 256 * 1024 * 1024;

pub(crate) const ANIM_MAX_FRAMES: usize = 300;
pub(crate) const ANIM_MAX_FRAME_PIXELS: u64 = 500_000;
pub(crate) const ANIM_PREPARED_MAX_BYTES: usize = 96 * 1024 * 1024;
pub(crate) const ANIM_DURATION_MAX_MS: u64 = 300_000;
pub(crate) const MIN_FRAME_DELAY_MS: u32 = 50;
pub(crate) const MAX_FRAME_DELAY_MS: u32 = 10_000;
pub(crate) const ZERO_DELAY_REPLACEMENT_MS: u32 = 100;

/// Identity of the opened regular file, taken with fstat on its own fd.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct FileIdentity {
    pub(crate) dev: u64,
    pub(crate) ino: u64,
    pub(crate) size: u64,
    pub(crate) mtime_sec: i64,
    pub(crate) mtime_nsec: i64,
}

impl FileIdentity {
    fn from_metadata(meta: &std::fs::Metadata) -> Self {
        Self {
            dev: meta.dev(),
            ino: meta.ino(),
            size: meta.size(),
            mtime_sec: meta.mtime(),
            mtime_nsec: meta.mtime_nsec(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Png,
    Jpeg,
    Gif,
    Webp,
    Bmp,
    Tiff,
    Heic,
    Heif,
    Avif,
    Jxl,
    Svg,
    Pdf,
    Ps,
    Unknown,
}

impl Kind {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpeg",
            Self::Gif => "gif",
            Self::Webp => "webp",
            Self::Bmp => "bmp",
            Self::Tiff => "tiff",
            Self::Heic => "heic",
            Self::Heif => "heif",
            Self::Avif => "avif",
            Self::Jxl => "jxl",
            Self::Svg => "svg",
            Self::Pdf => "pdf",
            Self::Ps => "ps",
            Self::Unknown => "unknown",
        }
    }

    pub(crate) fn native_format(self) -> Option<ImageFormat> {
        match self {
            Self::Png => Some(ImageFormat::Png),
            Self::Jpeg => Some(ImageFormat::Jpeg),
            Self::Gif => Some(ImageFormat::Gif),
            Self::Webp => Some(ImageFormat::WebP),
            Self::Bmp => Some(ImageFormat::Bmp),
            Self::Tiff => Some(ImageFormat::Tiff),
            _ => None,
        }
    }

    pub(crate) fn needs_converter(self) -> bool {
        matches!(self, Self::Heic | Self::Heif | Self::Avif | Self::Jxl | Self::Svg)
    }
}

#[derive(Debug)]
pub(crate) struct PreparedFrame {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) pixels: Pixels,
    pub(crate) delay_ms: u32,
}

#[derive(Debug)]
pub(crate) enum Pixels {
    Rgb(Vec<u8>),
    Rgba(Vec<u8>),
}

impl Pixels {
    pub(crate) fn bytes(&self) -> &[u8] {
        match self {
            Self::Rgb(bytes) | Self::Rgba(bytes) => bytes,
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.bytes().len()
    }

    pub(crate) fn is_rgba(&self) -> bool {
        matches!(self, Self::Rgba(_))
    }
}

#[derive(Debug)]
pub(crate) struct Prepared {
    pub(crate) meta: super::Meta,
    pub(crate) frames: Vec<PreparedFrame>,
}

impl Prepared {
    pub(crate) fn bytes(&self) -> usize {
        self.frames.iter().map(|frame| frame.pixels.len()).sum()
    }
}

/// Open `path` read-only without blocking on FIFOs, then verify the same fd is
/// a regular file within the source size cap.
pub(crate) fn open_regular(path: &Path) -> Result<(File, FileIdentity), String> {
    open_regular_impl(path, false)
}

/// Like `open_regular`, but refuses a symlink in the final path component
/// (`O_NOFOLLOW`) so a canonicalize-then-open race cannot swap in a symlink.
pub(crate) fn open_regular_nofollow(path: &Path) -> Result<(File, FileIdentity), String> {
    open_regular_impl(path, true)
}

fn open_regular_impl(path: &Path, nofollow: bool) -> Result<(File, FileIdentity), String> {
    let bytes = path.as_os_str().as_bytes();
    let c_path = CString::new(bytes).map_err(|_| "image path contains a NUL byte".to_owned())?;
    let mut flags = libc::O_RDONLY | libc::O_NONBLOCK | libc::O_CLOEXEC;
    if nofollow {
        flags |= libc::O_NOFOLLOW;
    }
    // SAFETY: c_path is a valid NUL-terminated path.
    let fd = unsafe { libc::open(c_path.as_ptr(), flags) };
    if fd < 0 {
        let err = std::io::Error::last_os_error();
        if nofollow && err.raw_os_error() == Some(libc::ELOOP) {
            return Err(format!(
                "refusing to follow symlink image path: {}",
                path.display()
            ));
        }
        return Err(format!("cannot open image {}: {err}", path.display()));
    }
    // SAFETY: fd is a newly opened owned descriptor.
    let file = unsafe { File::from_raw_fd(fd) };
    let meta = file
        .metadata()
        .map_err(|e| format!("cannot stat image {}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!(
            "not a regular file: {} (directories, FIFOs, and devices are rejected)",
            path.display()
        ));
    }
    let identity = FileIdentity::from_metadata(&meta);
    if identity.size == 0 {
        return Err(format!("image file is empty: {}", path.display()));
    }
    if identity.size > SOURCE_MAX_BYTES as u64 {
        return Err(format!(
            "image source is {} bytes, exceeding the {} MiB limit",
            identity.size,
            SOURCE_MAX_BYTES / (1024 * 1024)
        ));
    }
    Ok((file, identity))
}

/// Read the whole file from the already-opened fd, capped, and verify the fd
/// identity did not change while reading.
pub(crate) fn read_capped(mut file: File, expected: FileIdentity) -> Result<Vec<u8>, String> {
    let mut data = Vec::with_capacity(expected.size.min(1024 * 1024) as usize);
    let mut buf = [0u8; 64 * 1024];
    loop {
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(read) => {
                if data.len() + read > SOURCE_MAX_BYTES {
                    return Err(format!(
                        "image source exceeds the {} MiB limit",
                        SOURCE_MAX_BYTES / (1024 * 1024)
                    ));
                }
                data.extend_from_slice(&buf[..read]);
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("cannot read image source: {e}")),
        }
    }
    let meta = file
        .metadata()
        .map_err(|e| format!("cannot re-stat image source: {e}"))?;
    let after = FileIdentity::from_metadata(&meta);
    if after != expected || data.len() as u64 != after.size {
        return Err("image file changed while it was being read".to_owned());
    }
    Ok(data)
}

/// Sniff a container format from content bytes (never the file extension).
pub(crate) fn sniff(bytes: &[u8]) -> Kind {
    if bytes.is_empty() {
        return Kind::Unknown;
    }
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Kind::Png;
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Kind::Jpeg;
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Kind::Gif;
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Kind::Webp;
    }
    if bytes.starts_with(b"BM") {
        return Kind::Bmp;
    }
    if bytes.starts_with(b"II*\0") || bytes.starts_with(b"MM\0*") {
        return Kind::Tiff;
    }
    // JPEG XL container signature, then bare codestream.
    if bytes.starts_with(&[0, 0, 0, 0x0C, b'J', b'X', b'L', b' ', 0x0D, 0x0A, 0x87, 0x0A]) {
        return Kind::Jxl;
    }
    if bytes.starts_with(&[0xFF, 0x0A]) {
        return Kind::Jxl;
    }
    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
        if let Some(kind) = sniff_ftyp(bytes) {
            return kind;
        }
    }
    if bytes.starts_with(b"%PDF-") {
        return Kind::Pdf;
    }
    if bytes.starts_with(b"%!PS")
        || bytes.starts_with(&[0xC5, 0xD0, 0xD3, 0xE6])
        || bytes.starts_with(b"%!PS-Adobe")
    {
        return Kind::Ps;
    }
    if looks_like_svg(bytes) {
        return Kind::Svg;
    }
    Kind::Unknown
}

fn sniff_ftyp(bytes: &[u8]) -> Option<Kind> {
    // Major brand is at 8..12; compatible brands start at 16 until the ftyp box
    // ends, bounded so a hostile header cannot make us scan forever.
    let box_size = u32::from_be_bytes(bytes[0..4].try_into().ok()?) as usize;
    if box_size != 0 && box_size < 16 {
        return None;
    }
    let end = if box_size == 0 || box_size > bytes.len() {
        bytes.len().min(256)
    } else {
        box_size.min(bytes.len()).min(4096)
    };
    let mut brands = Vec::new();
    if bytes.len() >= 12 {
        brands.push(&bytes[8..12]);
    }
    let mut pos = 16;
    while pos + 4 <= end {
        brands.push(&bytes[pos..pos + 4]);
        pos += 4;
    }
    let has = |names: &[&[u8; 4]]| brands.iter().any(|b| names.iter().any(|n| *b == *n));
    if has(&[b"avif", b"avis"]) {
        return Some(Kind::Avif);
    }
    if has(&[
        b"heic", b"heix", b"hevc", b"hevx", b"heim", b"heis", b"hevm", b"hevs",
    ]) {
        return Some(Kind::Heic);
    }
    if has(&[b"mif1", b"msf1"]) {
        return Some(Kind::Heif);
    }
    None
}

fn looks_like_svg(bytes: &[u8]) -> bool {
    let mut head = &bytes[..bytes.len().min(8192)];
    if head.starts_with(&[0xEF, 0xBB, 0xBF]) {
        head = &head[3..];
    }
    while let Some((first, rest)) = head.split_first() {
        if first.is_ascii_whitespace() {
            head = rest;
        } else {
            break;
        }
    }
    // Skip an XML declaration or comments before the root element.
    loop {
        if head.starts_with(b"<?xml") {
            if let Some(pos) = find_bytes(head, b"?>") {
                head = trim_ascii_start(&head[pos + 2..]);
                continue;
            }
            return false;
        }
        if head.starts_with(b"<!--") {
            if let Some(pos) = find_bytes(head, b"-->") {
                head = trim_ascii_start(&head[pos + 3..]);
                continue;
            }
            return false;
        }
        break;
    }
    if head.len() >= 4 {
        let start = &head[..head.len().min(64)];
        let lowered: Vec<u8> = start.iter().map(|b| b.to_ascii_lowercase()).collect();
        if lowered.starts_with(b"<svg") || lowered.starts_with(b"<!doctype svg") {
            return true;
        }
    }
    // Fall back to scanning the first few KiB for an <svg root.
    let lowered: Vec<u8> = head.iter().map(|b| b.to_ascii_lowercase()).collect();
    find_bytes(&lowered, b"<svg").is_some() && !lowered.starts_with(b"<html")
}

fn trim_ascii_start(mut bytes: &[u8]) -> &[u8] {
    while let Some((first, rest)) = bytes.split_first() {
        if first.is_ascii_whitespace() {
            bytes = rest;
        } else {
            break;
        }
    }
    bytes
}

pub(crate) fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// Decode source bytes into prepared master frames. Converters receive the
/// original source bytes and produce PNG, which is verified by the native PNG
/// path with the same caps.
pub(crate) fn decode_image(
    bytes: &[u8],
    source_len: usize,
    cfg: &ConvertConfig,
) -> Result<Prepared, String> {
    if bytes.is_empty() {
        return Err("image file is empty".to_owned());
    }
    let kind = sniff(bytes);
    match kind {
        Kind::Pdf => Err("PDF files are not supported as images".to_owned()),
        Kind::Ps => Err("PostScript/EPS files are not supported as images".to_owned()),
        Kind::Unknown => Err(
            "unsupported image format: unrecognized file signature (extension is ignored)"
                .to_owned(),
        ),
        _ if kind.native_format().is_some() => match decode_native(kind, bytes, source_len) {
            Ok(prepared) => Ok(prepared),
            Err(native_err) => {
                // Optional ImageMagick fallback for unusual native variants.
                // Capacity/size violations are hard errors, never sent to a
                // converter.
                let hard_limit = native_err.contains("exceeding")
                    || native_err.contains("exceeds limit")
                    || native_err.contains("Memory limit exceeded")
                    || native_err.contains("zero width or height")
                    || native_err.contains("MP limit");
                if hard_limit || cfg.magick.is_none() {
                    return Err(native_err);
                }
                match convert::native_magick_fallback(kind, bytes, cfg) {
                    Ok(png) => {
                        let mut prepared = decode_native(Kind::Png, &png, source_len)?;
                        prepared.meta.format = kind.name().to_owned();
                        prepared.meta.bytes = source_len as u64;
                        Ok(prepared)
                    }
                    Err(fallback_err) => Err(format!(
                        "{native_err}; ImageMagick fallback failed: {fallback_err}"
                    )),
                }
            }
        },
        _ => {
            let png = convert::convert_to_png(kind, bytes, cfg)?;
            let mut prepared = decode_native(Kind::Png, &png, source_len)?;
            prepared.meta.format = kind.name().to_owned();
            prepared.meta.bytes = source_len as u64;
            if kind == Kind::Svg {
                // Metadata describes the source SVG's intrinsic size even when
                // the rasterized PNG had to be capped. Only override when both
                // intrinsic dimensions fit the source metadata side cap.
                if let Some((width, height)) = convert::svg_intrinsic_dimensions(bytes) {
                    if width > 0
                        && height > 0
                        && width <= MAX_IMAGE_SIDE
                        && height <= MAX_IMAGE_SIDE
                    {
                        prepared.meta.width = width;
                        prepared.meta.height = height;
                    }
                }
            }
            Ok(prepared)
        }
    }
}

fn limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_SIDE);
    limits.max_image_height = Some(MAX_IMAGE_SIDE);
    limits.max_alloc = Some(MAX_ALLOC);
    limits
}

fn check_dimensions(width: u32, height: u32, what: &str) -> Result<(), String> {
    if width == 0 || height == 0 {
        return Err(format!("{what} has zero width or height"));
    }
    if width > MAX_IMAGE_SIDE || height > MAX_IMAGE_SIDE {
        return Err(format!(
            "{what} is {width}x{height}, exceeding the {MAX_IMAGE_SIDE} pixel side limit"
        ));
    }
    let pixels = u64::from(width) * u64::from(height);
    if pixels > MAX_STILL_PIXELS {
        return Err(format!(
            "{what} is {width}x{height} ({pixels} pixels), exceeding the {} MP limit",
            MAX_STILL_PIXELS / 1_000_000
        ));
    }
    Ok(())
}

fn decode_native(kind: Kind, bytes: &[u8], source_len: usize) -> Result<Prepared, String> {
    match kind {
        Kind::Png => decode_png(bytes, source_len),
        Kind::Gif => decode_gif(bytes, source_len),
        Kind::Webp => decode_webp(bytes, source_len),
        Kind::Jpeg | Kind::Bmp | Kind::Tiff => decode_still_reader(kind, bytes, source_len),
        _ => Err(format!("{} is not a native image format", kind.name())),
    }
}

fn decode_still_reader(
    kind: Kind,
    bytes: &[u8],
    source_len: usize,
) -> Result<Prepared, String> {
    let format = kind
        .native_format()
        .ok_or_else(|| format!("{} is not a native image format", kind.name()))?;
    let mut reader = ImageReader::with_format(BufReader::new(Cursor::new(bytes)), format);
    reader.limits(limits());
    let mut decoder = reader
        .into_decoder()
        .map_err(|e| format!("cannot decode {}: {e}", kind.name()))?;
    let (width, height) = decoder.dimensions();
    check_dimensions(width, height, kind.name())?;
    let orientation = decoder
        .orientation()
        .map_err(|e| format!("cannot read {} orientation: {e}", kind.name()))?;
    let image = DynamicImage::from_decoder(decoder)
        .map_err(|e| format!("cannot decode {}: {e}", kind.name()))?;
    prepared_from_dynamic(orient_dynamic(image, orientation), kind.name(), source_len)
}

fn decode_png(bytes: &[u8], source_len: usize) -> Result<Prepared, String> {
    let mut decoder = PngDecoder::with_limits(Cursor::new(bytes), limits())
        .map_err(|e| format!("cannot decode png: {e}"))?;
    let (width, height) = decoder.dimensions();
    check_dimensions(width, height, "png")?;
    let orientation = decoder
        .orientation()
        .map_err(|e| format!("cannot read png orientation: {e}"))?;
    let is_apng = decoder
        .is_apng()
        .map_err(|e| format!("cannot inspect png animation: {e}"))?;
    if is_apng {
        let frames = decoder
            .apng()
            .map_err(|e| format!("cannot decode apng: {e}"))?
            .into_frames();
        collect_animation(frames, orientation, "png", source_len, (width, height))
    } else {
        let image = DynamicImage::from_decoder(decoder)
            .map_err(|e| format!("cannot decode png: {e}"))?;
        prepared_from_dynamic(orient_dynamic(image, orientation), "png", source_len)
    }
}

fn decode_gif(bytes: &[u8], source_len: usize) -> Result<Prepared, String> {
    let mut decoder =
        GifDecoder::new(Cursor::new(bytes)).map_err(|e| format!("cannot decode gif: {e}"))?;
    decoder
        .set_limits(limits())
        .map_err(|e| format!("cannot decode gif: {e}"))?;
    let (width, height) = decoder.dimensions();
    check_dimensions(width, height, "gif")?;
    let orientation = decoder
        .orientation()
        .map_err(|e| format!("cannot read gif orientation: {e}"))?;
    collect_animation(
        decoder.into_frames(),
        orientation,
        "gif",
        source_len,
        (width, height),
    )
}

fn decode_webp(bytes: &[u8], source_len: usize) -> Result<Prepared, String> {
    let mut decoder =
        WebPDecoder::new(Cursor::new(bytes)).map_err(|e| format!("cannot decode webp: {e}"))?;
    decoder
        .set_limits(limits())
        .map_err(|e| format!("cannot decode webp: {e}"))?;
    let (width, height) = decoder.dimensions();
    check_dimensions(width, height, "webp")?;
    let orientation = decoder
        .orientation()
        .map_err(|e| format!("cannot read webp orientation: {e}"))?;
    if decoder.has_animation() {
        collect_animation(
            decoder.into_frames(),
            orientation,
            "webp",
            source_len,
            (width, height),
        )
    } else {
        let image = DynamicImage::from_decoder(decoder)
            .map_err(|e| format!("cannot decode webp: {e}"))?;
        prepared_from_dynamic(orient_dynamic(image, orientation), "webp", source_len)
    }
}

fn orient_dynamic(image: DynamicImage, orientation: Orientation) -> DynamicImage {
    if orientation == Orientation::NoTransforms {
        return image;
    }
    let mut image = image;
    image.apply_orientation(orientation);
    image
}

fn orient_rgba(image: RgbaImage, orientation: Orientation) -> RgbaImage {
    if orientation == Orientation::NoTransforms {
        return image;
    }
    let mut dynamic = DynamicImage::ImageRgba8(image);
    dynamic.apply_orientation(orientation);
    dynamic.into_rgba8()
}

fn oriented_dimensions(width: u32, height: u32, orientation: Orientation) -> (u32, u32) {
    match orientation {
        Orientation::Rotate90 | Orientation::Rotate270 => (height, width),
        _ => (width, height),
    }
}

fn prepared_from_dynamic(
    image: DynamicImage,
    format: &str,
    source_len: usize,
) -> Result<Prepared, String> {
    let (width, height) = image.dimensions();
    check_dimensions(width, height, format)?;
    let has_alpha = image.color().has_alpha();
    let pixels = if has_alpha {
        let rgba = image.into_rgba8();
        if rgba.as_raw().len() != width as usize * height as usize * 4 {
            return Err(format!("{format}: decoded pixel buffer has an unexpected size"));
        }
        Pixels::Rgba(rgba.into_raw())
    } else {
        let rgb = image.into_rgb8();
        if rgb.as_raw().len() != width as usize * height as usize * 3 {
            return Err(format!("{format}: decoded pixel buffer has an unexpected size"));
        }
        Pixels::Rgb(rgb.into_raw())
    };
    Ok(Prepared {
        meta: super::Meta {
            format: format.to_owned(),
            width,
            height,
            frames: 1,
            animated: false,
            bytes: source_len as u64,
        },
        frames: vec![PreparedFrame {
            width,
            height,
            pixels,
            delay_ms: 0,
        }],
    })
}

/// Clamp a raw frame delay: <=10ms becomes 100ms, then a 50ms floor and a
/// 10s ceiling.
pub(crate) fn clamp_delay_ms(raw_ms: u64) -> u32 {
    if raw_ms <= 10 {
        return ZERO_DELAY_REPLACEMENT_MS;
    }
    raw_ms.clamp(MIN_FRAME_DELAY_MS as u64, MAX_FRAME_DELAY_MS as u64) as u32
}

fn frame_delay_ms(delay: image::Delay) -> u64 {
    let (numer, denom) = delay.numer_denom_ms();
    if denom == 0 {
        return 0;
    }
    ((numer as f64) / (denom as f64)).round().max(0.0) as u64
}

/// Target dimensions for an animation master frame: at most 500k pixels,
/// preserving aspect.
pub(crate) fn animation_master_dimensions(width: u32, height: u32) -> (u32, u32) {
    let pixels = u64::from(width) * u64::from(height);
    if pixels <= ANIM_MAX_FRAME_PIXELS {
        return (width.max(1), height.max(1));
    }
    let scale = (ANIM_MAX_FRAME_PIXELS as f64 / pixels as f64).sqrt();
    let mut new_width = ((width as f64 * scale).floor() as u32).max(1);
    let mut new_height = ((height as f64 * scale).floor() as u32).max(1);
    while u64::from(new_width) * u64::from(new_height) > ANIM_MAX_FRAME_PIXELS {
        if new_width >= new_height {
            new_width = new_width.saturating_sub(1).max(1);
        } else {
            new_height = new_height.saturating_sub(1).max(1);
        }
    }
    (new_width, new_height)
}

fn collect_animation<I>(
    frames: I,
    orientation: Orientation,
    format: &str,
    source_len: usize,
    source_dims: (u32, u32),
) -> Result<Prepared, String>
where
    I: Iterator<Item = image::ImageResult<image::Frame>>,
{
    check_dimensions(source_dims.0, source_dims.1, format)?;
    let (rotated_width, rotated_height) = oriented_dimensions(source_dims.0, source_dims.1, orientation);
    check_dimensions(rotated_width, rotated_height, format)?;
    let (target_width, target_height) = animation_master_dimensions(rotated_width, rotated_height);
    let target_bytes = target_width as usize * target_height as usize * 4;

    let mut collected: Vec<PreparedFrame> = Vec::new();
    let mut total_bytes = 0usize;
    let mut total_duration = 0u64;

    for frame in frames {
        if collected.len() >= ANIM_MAX_FRAMES {
            break;
        }
        let frame = frame.map_err(|e| format!("cannot decode {format} frame: {e}"))?;
        let delay = clamp_delay_ms(frame_delay_ms(frame.delay()));
        if !collected.is_empty() && total_duration + u64::from(delay) > ANIM_DURATION_MAX_MS {
            break;
        }
        if !collected.is_empty() && total_bytes + target_bytes > ANIM_PREPARED_MAX_BYTES {
            break;
        }
        let buffer = frame.into_buffer();
        let (width, height) = (buffer.width(), buffer.height());
        check_dimensions(width, height, &format!("{format} frame"))?;
        if (width, height) != source_dims {
            return Err(format!(
                "{format}: animation frame is {width}x{height}, expected {}x{}",
                source_dims.0, source_dims.1
            ));
        }
        let buffer = orient_rgba(buffer, orientation);
        let buffer = if (target_width, target_height) != (rotated_width, rotated_height) {
            let raw = render::scale_rgba(
                buffer.as_raw(),
                rotated_width,
                rotated_height,
                target_width,
                target_height,
            )?;
            RgbaImage::from_raw(target_width, target_height, raw)
                .ok_or_else(|| format!("{format}: cannot rescale animation frame"))?
        } else {
            buffer
        };
        let bytes = buffer.as_raw().len();
        if bytes != target_bytes {
            return Err(format!("{format}: animation frame has an unexpected byte size"));
        }
        total_bytes += bytes;
        total_duration += u64::from(delay);
        collected.push(PreparedFrame {
            width: target_width,
            height: target_height,
            pixels: Pixels::Rgba(buffer.into_raw()),
            delay_ms: delay,
        });
    }

    if collected.is_empty() {
        return Err(format!("{format}: image contains no decodable frames"));
    }
    let animated = collected.len() > 1;
    if !animated {
        collected[0].delay_ms = 0;
    }
    Ok(Prepared {
        meta: super::Meta {
            format: format.to_owned(),
            width: rotated_width,
            height: rotated_height,
            frames: collected.len(),
            animated,
            bytes: source_len as u64,
        },
        frames: collected,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::imaging::test_support::{TINY_PNG, temp_dir};
    use std::io::Write;
    use std::sync::Arc;

    #[test]
    fn sniffs_magic_not_extension() {
        assert_eq!(sniff(TINY_PNG), Kind::Png);
        assert_eq!(sniff(&[0xFF, 0xD8, 0xFF, 0xE0]), Kind::Jpeg);
        assert_eq!(sniff(b"GIF89a...."), Kind::Gif);
        assert_eq!(sniff(b"RIFF\0\0\0\0WEBPVP8 "), Kind::Webp);
        assert_eq!(sniff(b"BM........"), Kind::Bmp);
        assert_eq!(sniff(b"II*\0rest"), Kind::Tiff);
        assert_eq!(sniff(b"MM\0*rest"), Kind::Tiff);
        assert_eq!(sniff(b"%PDF-1.7"), Kind::Pdf);
        assert_eq!(sniff(b"%!PS-Adobe-3.0"), Kind::Ps);
        assert_eq!(sniff(&[0xC5, 0xD0, 0xD3, 0xE6]), Kind::Ps);
        assert_eq!(
            sniff(b"\0\0\0\x0cJXL \r\n\x87\nrest"),
            Kind::Jxl
        );
        assert_eq!(sniff(&[0xFF, 0x0A, 0x00]), Kind::Jxl);
        let mut ftyp = vec![0, 0, 0, 24];
        ftyp.extend_from_slice(b"ftypheic");
        ftyp.extend_from_slice(&[0, 0, 0, 0]);
        ftyp.extend_from_slice(b"heicmif1");
        assert_eq!(sniff(&ftyp), Kind::Heic);
        let mut avif = vec![0, 0, 0, 20];
        avif.extend_from_slice(b"ftypmif1");
        avif.extend_from_slice(&[0, 0, 0, 0]);
        avif.extend_from_slice(b"avif");
        assert_eq!(sniff(&avif), Kind::Avif);
        assert_eq!(sniff(b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>"), Kind::Svg);
        assert_eq!(sniff(b"<?xml version=\"1.0\"?>\n<!-- c --><svg/>"), Kind::Svg);
        assert_eq!(sniff(b"hello world"), Kind::Unknown);
        assert_eq!(sniff(b""), Kind::Unknown);
    }

    #[test]
    fn open_regular_nofollow_rejects_symlink_final_component() {
        let dir = temp_dir("nofollow");
        let target = dir.join("target.png");
        std::fs::write(&target, TINY_PNG).unwrap();
        let link = dir.join("link.png");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        // Existing ImageTab open behavior (follows symlink) is unchanged.
        assert!(open_regular(&link).is_ok());
        let err = open_regular_nofollow(&link)
            .err()
            .expect("symlink final component must be rejected");
        assert!(err.contains("symlink"), "{err}");
        // A regular file still opens normally.
        let (file, identity) = open_regular_nofollow(&target).unwrap();
        assert_eq!(identity.size, TINY_PNG.len() as u64);
        assert!(read_capped(file, identity).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn open_regular_rejects_non_regular_and_oversize_without_blocking() {
        let dir = temp_dir("open");
        // Directory.
        assert!(open_regular(&dir).is_err());
        // FIFO: must not block and must be rejected.
        let fifo = dir.join("pipe.png");
        let c = CString::new(fifo.to_str().unwrap()).unwrap();
        // SAFETY: valid path for mkfifo.
        let rc = unsafe { libc::mkfifo(c.as_ptr(), 0o600) };
        assert_eq!(rc, 0, "mkfifo failed: {}", std::io::Error::last_os_error());
        let started = std::time::Instant::now();
        let err = open_regular(&fifo).err().expect("FIFO must be rejected");
        assert!(err.contains("not a regular file"), "{err}");
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
        // Oversized sparse file.
        let big = dir.join("big.png");
        let file = File::create(&big).unwrap();
        file.set_len(SOURCE_MAX_BYTES as u64 + 1).unwrap();
        let err = open_regular(&big).err().expect("oversize must be rejected");
        assert!(err.contains("limit"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reads_regular_file_capped_and_detects_identity_change() {
        let dir = temp_dir("read");
        let path = dir.join("a.png");
        std::fs::write(&path, TINY_PNG).unwrap();
        let (file, identity) = open_regular(&path).unwrap();
        let bytes = read_capped(file, identity).unwrap();
        assert_eq!(bytes, TINY_PNG);
        // Simulated stale identity must fail.
        let mut stale = identity;
        stale.size += 1;
        let (file, _) = open_regular(&path).unwrap();
        assert!(read_capped(file, stale).is_err());
        // Cache invalidation source: changing bytes changes size/identity.
        std::fs::write(&path, b"different").unwrap();
        let (_file, changed) = open_regular(&path).unwrap();
        assert_ne!(changed, identity);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_bad_magic_oversize_dims_and_converter_only_without_config() {
        let cfg = ConvertConfig::none_for_tests();
        let err = decode_image(b"not an image at all", 18, &cfg).unwrap_err();
        assert!(err.contains("unrecognized file signature"), "{err}");
        let err = decode_image(b"%PDF-1.4\n", 9, &cfg).unwrap_err();
        assert!(err.contains("PDF"), "{err}");
        let err = decode_image(b"%!PS-Adobe", 10, &cfg).unwrap_err();
        assert!(err.contains("PostScript"), "{err}");
        let err = decode_image(&[0; 20], 20, &cfg).unwrap_err();
        assert!(err.contains("unrecognized"), "{err}");
        // Dimension caps reject before any decode allocation.
        let err = check_dimensions(12001, 1, "png").unwrap_err();
        assert!(err.contains("12001") && err.to_lowercase().contains("limit"), "{err}");
        let err = check_dimensions(1, 12001, "png").unwrap_err();
        assert!(err.contains("12001"), "{err}");
        let err = check_dimensions(8001, 8000, "png").unwrap_err();
        assert!(err.contains("MP"), "{err}");
        let err = check_dimensions(0, 10, "png").unwrap_err();
        assert!(err.contains("zero"), "{err}");
    }

    #[test]
    fn decodes_tiny_png_to_rgb_master() {
        let cfg = ConvertConfig::none_for_tests();
        let prepared = decode_image(TINY_PNG, TINY_PNG.len(), &cfg).unwrap();
        assert_eq!(prepared.meta.format, "png");
        assert_eq!((prepared.meta.width, prepared.meta.height), (1, 1));
        assert_eq!(prepared.meta.frames, 1);
        assert!(!prepared.meta.animated);
        assert_eq!(prepared.meta.bytes, TINY_PNG.len() as u64);
        assert_eq!(prepared.frames.len(), 1);
        assert!(matches!(prepared.frames[0].pixels, Pixels::Rgb(_)));
        assert_eq!(prepared.frames[0].pixels.bytes(), &[0xFF, 0, 0]);
    }

    #[test]
    fn delay_clamp_rules() {
        assert_eq!(clamp_delay_ms(0), 100);
        assert_eq!(clamp_delay_ms(5), 100);
        assert_eq!(clamp_delay_ms(10), 100);
        assert_eq!(clamp_delay_ms(11), 50);
        assert_eq!(clamp_delay_ms(49), 50);
        assert_eq!(clamp_delay_ms(50), 50);
        assert_eq!(clamp_delay_ms(123), 123);
        assert_eq!(clamp_delay_ms(10_000), 10_000);
        assert_eq!(clamp_delay_ms(10_001), 10_000);
        assert_eq!(clamp_delay_ms(999_999), 10_000);
    }

    #[test]
    fn animation_master_dimensions_respect_pixel_cap() {
        assert_eq!(animation_master_dimensions(100, 100), (100, 100));
        let (w, h) = animation_master_dimensions(2000, 1000);
        assert!(u64::from(w) * u64::from(h) <= ANIM_MAX_FRAME_PIXELS);
        assert_eq!(w, 1000);
        assert_eq!(h, 500);
        assert_eq!(animation_master_dimensions(12000, 1), (12000, 1));
    }

    #[test]
    fn exif_orientation_is_applied_to_still_images() {
        // Build a 2x1 JPEG-like DynamicImage and check the orientation helper
        // used by every still decoder rotates dimensions.
        let mut image = DynamicImage::ImageRgb8(RgbImage::from_raw(2, 1, vec![1, 2, 3, 4, 5, 6]).unwrap());
        image.apply_orientation(Orientation::Rotate90);
        assert_eq!(image.dimensions(), (1, 2));
        assert_eq!(oriented_dimensions(2, 1, Orientation::Rotate90), (1, 2));
        assert_eq!(oriented_dimensions(2, 1, Orientation::Rotate270), (1, 2));
        assert_eq!(oriented_dimensions(2, 1, Orientation::Rotate180), (2, 1));
        assert_eq!(oriented_dimensions(2, 1, Orientation::FlipHorizontal), (2, 1));
    }

    #[test]
    fn animation_truncates_delays_bytes_frames_and_duration() {
        use image::{Delay, Frame, RgbaImage};

        fn frames_with_delays(delays: &[(u32, u32)], w: u32, h: u32) -> Vec<image::ImageResult<Frame>> {
            delays
                .iter()
                .map(|(num, den)| {
                    let buffer = RgbaImage::from_pixel(w, h, image::Rgba([10, 20, 30, 255]));
                    Ok(Frame::from_parts(
                        buffer,
                        0,
                        0,
                        Delay::from_numer_denom_ms(*num, *den),
                    ))
                })
                .collect()
        }

        // Delay clamp in collected frames.
        let frames = frames_with_delays(&[(0, 1), (5, 1), (20, 1)], 4, 4);
        let prepared = collect_animation(
            frames.into_iter(),
            Orientation::NoTransforms,
            "gif",
            123,
            (4, 4),
        )
        .unwrap();
        assert!(prepared.meta.animated);
        assert_eq!(prepared.meta.frames, 3);
        assert_eq!(prepared.frames[0].delay_ms, 100);
        assert_eq!(prepared.frames[1].delay_ms, 100);
        assert_eq!(prepared.frames[2].delay_ms, 50);

        // Duration cap truncates before the frame that would overflow 5 min.
        let delays: Vec<(u32, u32)> = vec![(10_000, 1); 40]; // 30 frames fit (300s)
        let frames = frames_with_delays(&delays, 2, 2);
        let prepared = collect_animation(
            frames.into_iter(),
            Orientation::NoTransforms,
            "gif",
            1,
            (2, 2),
        )
        .unwrap();
        assert_eq!(prepared.frames.len(), 30);

        // Frame count cap.
        let delays: Vec<(u32, u32)> = vec![(100, 1); ANIM_MAX_FRAMES + 20];
        let frames = frames_with_delays(&delays, 1, 1);
        let prepared = collect_animation(
            frames.into_iter(),
            Orientation::NoTransforms,
            "gif",
            1,
            (1, 1),
        )
        .unwrap();
        assert_eq!(prepared.frames.len(), ANIM_MAX_FRAMES);
        assert!(prepared.bytes() <= ANIM_PREPARED_MAX_BYTES);

        // Error frame propagates clearly.
        let frames: Vec<image::ImageResult<Frame>> = vec![Err(image::ImageError::IoError(
            std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "boom"),
        ))];
        let err = collect_animation(
            frames.into_iter(),
            Orientation::NoTransforms,
            "gif",
            1,
            (2, 2),
        )
        .err()
        .unwrap();
        assert!(err.contains("cannot decode gif frame"), "{err}");

        // Empty iterator is an error.
        let err = collect_animation(
            std::iter::empty(),
            Orientation::NoTransforms,
            "gif",
            1,
            (2, 2),
        )
        .err()
        .unwrap();
        assert!(err.contains("no decodable frames"), "{err}");
    }

    #[test]
    fn animation_byte_budget_truncates_frames() {
        use image::{Delay, Frame, RgbaImage};
        // 500x1000 RGBA master target = 500k px -> 2MB per frame. 96MiB / 2MB
        // = 48 frames max, below the 300 frame cap.
        let w = 500u32;
        let h = 1000u32;
        let frame = || -> image::ImageResult<Frame> {
            Ok(Frame::from_parts(
                RgbaImage::from_pixel(w, h, image::Rgba([1, 2, 3, 255])),
                0,
                0,
                Delay::from_numer_denom_ms(100, 1),
            ))
        };
        let frames = (0..80).map(|_| frame());
        let prepared = collect_animation(
            frames,
            Orientation::NoTransforms,
            "webp",
            1,
            (w, h),
        )
        .unwrap();
        // 96MiB / 2MB per frame = 50 frames.
        assert_eq!(prepared.frames.len(), 50);
        assert!(prepared.bytes() <= ANIM_PREPARED_MAX_BYTES);
        assert_eq!(prepared.meta.width, w);
        assert_eq!(prepared.meta.height, h);
    }

    #[test]
    fn decoder_cache_identity_changes_on_write() {
        let dir = temp_dir("identity");
        let path = dir.join("x.png");
        std::fs::write(&path, TINY_PNG).unwrap();
        let (_f, before) = open_regular(&path).unwrap();
        std::fs::write(&path, b"longer bytes now").unwrap();
        let (_f, after) = open_regular(&path).unwrap();
        assert_ne!(before, after);
        // Same identity records are hashable for the LRU keys.
        let mut set = std::collections::HashSet::new();
        set.insert(before);
        assert!(set.contains(&before));
        assert!(!set.contains(&after));
        // Avoid unused import warning for Arc/Write in this test module.
        let _ = Arc::new(Vec::<u8>::new());
        let mut file = File::create(dir.join("w")).unwrap();
        file.write_all(b"x").unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
