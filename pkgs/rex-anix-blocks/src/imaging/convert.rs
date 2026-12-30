//! External converter discovery, hardening, and invocation.
//!
//! ImageMagick runs with an embedded deny-by-default policy.xml, a private
//! 0700 temp directory, a cleared environment (no PATH), a safe input copy,
//! an identify preflight, bounded stdout/stderr, a wall-clock timeout, and a
//! process-group kill. resvg receives SVG on stdin with an empty resources dir
//! and system fonts disabled. sips is only compiled on macOS. heif-dec and
//! avifdec are optional fallbacks that write into the private temp dir.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::io::Read;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(target_os = "macos")]
use std::sync::Arc;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use super::decode::{Kind, find_bytes};
use super::exec::{self, CommandOutput, CommandSpec, ExecError};

pub(crate) const OUTPUT_MAX_BYTES: usize = 64 * 1024 * 1024;
pub(crate) const STDERR_MAX_BYTES: usize = 64 * 1024;
pub(crate) const CONVERTER_TIMEOUT: Duration = Duration::from_secs(10);
pub(crate) const CONVERTER_FSIZE_LIMIT: u64 = 128 * 1024 * 1024;
pub(crate) const RESVG_MAX_SIDE: u32 = 4096;
pub(crate) const SVG_EMBEDDED_MAX_SIDE: u32 = 4096;
pub(crate) const SVG_EMBEDDED_MAX_TOTAL_PIXELS: u64 = 16_000_000;
pub(crate) const SVG_DATA_URI_MAX_DECODED_BYTES: usize = 16 * 1024 * 1024;
pub(crate) const RESVG_MEMORY_LIMIT: u64 = 256 * 1024 * 1024;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) const SIPS_MEMORY_LIMIT: u64 = 512 * 1024 * 1024;
pub(crate) const MAGICK_MEMORY_LIMIT: u64 = 768 * 1024 * 1024;
pub(crate) const HEIF_DEC_MEMORY_LIMIT: u64 = 768 * 1024 * 1024;
pub(crate) const AVIF_DEC_MEMORY_LIMIT: u64 = 768 * 1024 * 1024;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) const SIPS_MAX_SIDE: u32 = 4096;

/// Select resvg size flags from intrinsic SVG dimensions:
/// - small/known <= RESVG_MAX_SIDE: no flags (native size, never upscale);
/// - larger than the cap: one limiting dimension so aspect is preserved;
/// - unknown intrinsic size: no flags; resvg renders at its native intrinsic
///   size and the output caps plus address-space limit bound memory.
pub(crate) fn resvg_size_args(intrinsic: Option<(u32, u32)>) -> Vec<String> {
    match intrinsic {
        Some((w, h)) if w > 0 && h > 0 && w.max(h) <= RESVG_MAX_SIDE => Vec::new(),
        Some((w, h)) if w >= h => vec!["-w".to_owned(), RESVG_MAX_SIDE.to_string()],
        Some(_) => vec!["-h".to_owned(), RESVG_MAX_SIDE.to_string()],
        None => Vec::new(),
    }
}
pub(crate) const PNG_MAGIC: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

/// 1x1 opaque red RGB PNG used by the ImageMagick policy self-test.
const SELFTEST_PNG: [u8; 69] = [
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 2, 0,
    0, 0, 144, 119, 83, 222, 0, 0, 0, 12, 73, 68, 65, 84, 120, 218, 99, 248, 207, 192, 0, 0, 3,
    1, 1, 0, 247, 3, 65, 67, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];

const DEFAULT_BIN_DIRS: &[&str] = &[
    "/run/current-system/sw/bin",
    "/usr/local/bin",
    "/usr/bin",
    "/bin",
    "/nix/var/nix/profiles/default/bin",
    "/opt/homebrew/bin",
    "/opt/local/bin",
];

/// Embedded ImageMagick policy: deny all coders, allow only the read/write
/// raster coders we use plus INFO for identify, then explicitly deny dangerous
/// coders. No delegates or filters. `{tmp}` is replaced by the private temp dir.
pub(crate) const MAGICK_POLICY_TEMPLATE: &str = r#"<policymap>
  <policy domain="resource" name="thread" value="1"/>
  <policy domain="resource" name="time" value="10"/>
  <policy domain="resource" name="memory" value="256MiB"/>
  <policy domain="resource" name="map" value="512MiB"/>
  <policy domain="resource" name="disk" value="1GiB"/>
  <policy domain="resource" name="area" value="64MP"/>
  <policy domain="resource" name="list-length" value="4"/>
  <policy domain="resource" name="width" value="12000"/>
  <policy domain="resource" name="height" value="12000"/>
  <policy domain="resource" name="temporary-path" value="{tmp}"/>
  <policy domain="system" name="max-memory-request" value="256MiB"/>
  <policy domain="delegate" rights="none" pattern="*"/>
  <policy domain="filter" rights="none" pattern="*"/>
  <policy domain="module" rights="none" pattern="{MSL,URL,VIDEO}"/>
  <policy domain="path" rights="none" pattern="@*"/>
  <policy domain="path" rights="none" pattern="|*"/>
  <policy domain="coder" rights="none" pattern="*"/>
  <policy domain="coder" rights="read|write" pattern="{GIF,JPEG,JPG,JPE,PJPEG,PNG,PNG00,PNG8,PNG24,PNG32,PNG48,PNG64,WEBP,TIFF,TIF,HEIC,HEIF,AVIF,BMP,JXL,RGB,RGBA,INFO}"/>
  <policy domain="coder" rights="none" pattern="{SVG,MSVG,RSVG,SVGZ,PDF,PS,EPS,EPDF,EPSF,EPSI,PDFA,MVG,MSL,TEXT,LABEL,CACHE,EPHEMERAL,THUMBNAIL,FILE,URL,HTTPS,HTTP,FTP,XPS,PCL,VID,VIDEO}"/>
  <policy domain="system" name="svg" rights="none" pattern="external-references"/>
  <policy domain="system" name="filename:literal" value="true"/>
</policymap>
"#;

#[derive(Clone, Debug)]
pub(crate) struct ConvertConfig {
    pub(crate) magick: Option<PathBuf>,
    pub(crate) resvg: Option<PathBuf>,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) sips: Option<PathBuf>,
    pub(crate) heif_dec: Option<PathBuf>,
    pub(crate) avif_dec: Option<PathBuf>,
    pub(crate) timeout: Duration,
    pub(crate) stdout_cap: usize,
    pub(crate) policy_selftest: bool,
}

impl ConvertConfig {
    pub(crate) fn from_process() -> Self {
        let path = std::env::var_os("PATH");
        let path = path.as_deref();
        Self {
            magick: resolve_binary("REX_ANIX_MAGICK", "magick", path, DEFAULT_BIN_DIRS),
            resvg: resolve_binary("REX_ANIX_RESVG", "resvg", path, DEFAULT_BIN_DIRS),
            sips: resolve_sips(path),
            heif_dec: resolve_binary("REX_ANIX_HEIF_DEC", "heif-dec", path, DEFAULT_BIN_DIRS),
            avif_dec: resolve_binary("REX_ANIX_AVIF_DEC", "avifdec", path, DEFAULT_BIN_DIRS),
            timeout: CONVERTER_TIMEOUT,
            stdout_cap: OUTPUT_MAX_BYTES,
            policy_selftest: true,
        }
    }

    #[cfg(test)]
    pub(crate) fn none_for_tests() -> Self {
        Self {
            magick: None,
            resvg: None,
            sips: None,
            heif_dec: None,
            avif_dec: None,
            // Spawning fake converter scripts competes with the rest of the
            // test binary on a two-core CI host; one second was too tight.
            timeout: Duration::from_secs(5),
            stdout_cap: OUTPUT_MAX_BYTES,
            policy_selftest: false,
        }
    }
}

fn resolve_binary(
    env_var: &str,
    name: &str,
    path_env: Option<&std::ffi::OsStr>,
    default_dirs: &[&str],
) -> Option<PathBuf> {
    let value = std::env::var_os(env_var);
    resolve_binary_with(
        value.as_deref(),
        std::ffi::OsStr::new(name),
        path_env,
        default_dirs,
    )
}

/// Resolve a converter binary. A non-empty env override must be an absolute
/// executable path; relative values and bare names are rejected (never
/// resolved against cwd or PATH) so the override fails closed.
fn resolve_binary_with(
    env_value: Option<&std::ffi::OsStr>,
    name: &std::ffi::OsStr,
    path_env: Option<&std::ffi::OsStr>,
    default_dirs: &[&str],
) -> Option<PathBuf> {
    if let Some(value) = env_value {
        if !value.is_empty() {
            return absolute_executable(Path::new(value));
        }
    }
    search_binary(name, path_env, default_dirs)
}

fn search_binary(
    name: &std::ffi::OsStr,
    path_env: Option<&std::ffi::OsStr>,
    default_dirs: &[&str],
) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(path_env) = path_env {
        for dir in std::env::split_paths(path_env) {
            // Only absolute PATH entries are searched; empty and relative
            // entries (which would resolve against the process cwd) are skipped.
            if dir.is_absolute() {
                dirs.push(dir);
            }
        }
    }
    for dir in default_dirs {
        let dir = PathBuf::from(dir);
        if dir.is_absolute() {
            dirs.push(dir);
        }
    }
    for dir in dirs {
        let candidate = dir.join(name);
        if let Some(found) = absolute_executable(&candidate) {
            return Some(found);
        }
    }
    None
}

fn absolute_executable(path: &Path) -> Option<PathBuf> {
    // Reject relative paths outright: never join cwd and never canonicalize a
    // relative path into an execution target.
    if !path.is_absolute() {
        return None;
    }
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    if meta.permissions().mode() & 0o111 == 0 {
        return None;
    }
    let canonical = fs::canonicalize(path).ok()?;
    if !canonical.is_absolute() {
        return None;
    }
    Some(canonical)
}

#[cfg(target_os = "macos")]
fn resolve_sips(path_env: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    resolve_binary("REX_ANIX_SIPS", "sips", path_env, &["/usr/bin"])
}

#[cfg(not(target_os = "macos"))]
fn resolve_sips(_path_env: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    None
}

pub(crate) fn magick_policy(temp_dir: &Path) -> String {
    let escaped = escape_xml(&temp_dir.to_string_lossy());
    MAGICK_POLICY_TEMPLATE.replace("{tmp}", &escaped)
}

fn escape_xml(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(c),
        }
    }
    out
}

struct PrivateTemp {
    path: PathBuf,
}

impl PrivateTemp {
    fn new(tag: &str) -> Result<Self, String> {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let base = std::env::temp_dir();
        for _ in 0..100 {
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = base.join(format!("rex-anix-{tag}-{}-{n}", std::process::id()));
            match fs::DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => {
                    let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o700));
                    return Ok(Self { path });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => {
                    return Err(format!("cannot create private converter temp directory: {e}"));
                }
            }
        }
        Err("cannot allocate a unique private converter temp directory".to_owned())
    }

    fn dir(&self, name: &str) -> Result<PathBuf, String> {
        let path = self.path.join(name);
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .map_err(|e| format!("cannot create private temp subdirectory: {e}"))?;
        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o700));
        Ok(path)
    }
}

impl Drop for PrivateTemp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn write_private(path: &Path, data: &[u8], mode: u32) -> Result<(), String> {
    use std::io::Write;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(path)
        .map_err(|e| format!("cannot create {}: {e}", path.display()))?;
    file.write_all(data)
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    Ok(())
}

fn minimal_env(home: &Path, tmp: &Path) -> Vec<(OsString, OsString)> {
    vec![
        (OsString::from("HOME"), home.as_os_str().to_os_string()),
        (OsString::from("TMPDIR"), tmp.as_os_str().to_os_string()),
        (
            OsString::from("PATH"),
            tmp.join("bin").into_os_string(),
        ),
        (OsString::from("LC_ALL"), OsString::from("C")),
    ]
}

fn magick_env(cfg_dir: &Path, home: &Path, tmp: &Path) -> Vec<(OsString, OsString)> {
    let mut env = minimal_env(home, tmp);
    env.push((
        OsString::from("MAGICK_CONFIGURE_PATH"),
        cfg_dir.as_os_str().to_os_string(),
    ));
    env.push((
        OsString::from("MAGICK_TEMPORARY_PATH"),
        tmp.as_os_str().to_os_string(),
    ));
    env
}

fn run_tool(
    name: &str,
    program: &Path,
    args: Vec<OsString>,
    stdin: Option<Vec<u8>>,
    env: Vec<(OsString, OsString)>,
    cwd: &Path,
    timeout: Duration,
    stdout_cap: usize,
    memory_limit: u64,
) -> Result<CommandOutput, String> {
    let timeout = timeout.max(Duration::from_millis(10));
    let cpu_limit = timeout.as_secs().saturating_add(2).max(1);
    let spec = CommandSpec {
        program: program.to_path_buf(),
        args,
        env,
        cwd: Some(cwd.to_path_buf()),
        stdin,
        timeout,
        stdout_cap,
        stderr_cap: STDERR_MAX_BYTES,
        fsize_limit: Some(CONVERTER_FSIZE_LIMIT),
        cpu_limit_secs: Some(cpu_limit),
        memory_limit: Some(memory_limit),
    };
    exec::run_process(spec).map_err(|e| match e {
        ExecError::Spawn(_) | ExecError::Io(_) | ExecError::Timeout(_) | ExecError::OutputTooLarge(_) => {
            format!("{name}: {e}")
        }
    })
}

fn stderr_snippet(out: &CommandOutput) -> String {
    let text = String::from_utf8_lossy(&out.stderr);
    let trimmed = text.trim();
    let snippet: String = trimmed.chars().take(2000).collect();
    if snippet.is_empty() {
        "no error output".to_owned()
    } else {
        snippet
    }
}

fn check_success(name: &str, out: &CommandOutput) -> Result<(), String> {
    if out.status.success() {
        return Ok(());
    }
    let code = out
        .status
        .code()
        .map(|code| code.to_string())
        .unwrap_or_else(|| "signal".to_owned());
    Err(format!("{name} failed (exit {code}): {}", stderr_snippet(out)))
}

fn read_output_file(path: &Path, cap: usize, label: &str) -> Result<Vec<u8>, String> {
    let meta = fs::symlink_metadata(path)
        .map_err(|e| format!("{label} did not create an output file: {e}"))?;
    if !meta.is_file() {
        return Err(format!("{label} output is not a regular file"));
    }
    if meta.len() == 0 {
        return Err(format!("{label} produced an empty output file"));
    }
    if meta.len() > cap as u64 {
        return Err(format!(
            "{label} output is {} bytes, exceeding the {} MiB limit",
            meta.len(),
            cap / (1024 * 1024)
        ));
    }
    let mut file = fs::File::open(path).map_err(|e| format!("cannot open {label} output: {e}"))?;
    let mut data = Vec::with_capacity(meta.len().min(1024 * 1024) as usize);
    let mut limit = (cap as u64).saturating_add(1);
    let mut buf = [0u8; 64 * 1024];
    loop {
        if limit == 0 {
            return Err(format!("{label} output exceeded the size cap"));
        }
        let want = buf.len().min(limit as usize);
        let read = file
            .read(&mut buf[..want])
            .map_err(|e| format!("cannot read {label} output: {e}"))?;
        if read == 0 {
            break;
        }
        limit -= read as u64;
        data.extend_from_slice(&buf[..read]);
    }
    if data.is_empty() {
        return Err(format!("{label} produced an empty output file"));
    }
    if data.len() > cap {
        return Err(format!("{label} output exceeded the size cap"));
    }
    Ok(data)
}

fn verify_png_magic(data: &[u8], label: &str) -> Result<(), String> {
    if data.len() < PNG_MAGIC.len() || data[..PNG_MAGIC.len()] != PNG_MAGIC {
        return Err(format!("{label} did not produce a PNG image"));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// SVG intrinsic sizing and pre-scan

/// Parse explicit absolute SVG root width/height (px/pt/pc/mm/cm/in, unitless
/// pixels) to determine intrinsic dimensions. Percent, absent, font-relative,
/// unsupported units, and viewBox-only sizing return None: resvg then renders
/// at its native size with no -w/-h flags and Meta keeps the actual output
/// dimensions. This intentionally avoids diverging from usvg's own sizing
/// rules (which handles percentages and viewBox aspect ratios differently).
pub(crate) fn svg_intrinsic_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let text = std::str::from_utf8(bytes).ok()?;
    let root = svg_root_tag(text)?;
    let attrs = parse_svg_attributes(root);
    let width_px = parse_svg_absolute_length(attrs.get("width")?)?;
    let height_px = parse_svg_absolute_length(attrs.get("height")?)?;
    let w = ceil_positive_dimension(width_px)?;
    let h = ceil_positive_dimension(height_px)?;
    Some((w, h))
}

fn ceil_positive_dimension(px: f64) -> Option<u32> {
    if !px.is_finite() || px <= 0.0 {
        return None;
    }
    let rounded = px.ceil();
    if rounded < 1.0 || rounded > f64::from(u32::MAX) {
        return None;
    }
    Some(rounded as u32)
}

fn svg_root_tag(text: &str) -> Option<&str> {
    let mut rest = text.strip_prefix('\u{feff}').unwrap_or(text);
    loop {
        rest = rest.trim_start_matches(|c: char| c.is_ascii_whitespace());
        if let Some(after) = rest.strip_prefix("<?") {
            let end = after.find("?>")?;
            rest = &after[end + 2..];
            continue;
        }
        if let Some(after) = rest.strip_prefix("<!--") {
            let end = after.find("-->")?;
            rest = &after[end + 3..];
            continue;
        }
        if rest.starts_with("<!") {
            let end = rest.find('>')?;
            rest = &rest[end + 1..];
            continue;
        }
        break;
    }
    if !rest.starts_with("<svg") {
        return None;
    }
    let after_name = &rest[4..];
    match after_name.chars().next() {
        Some(c) if c.is_ascii_whitespace() || c == '>' || c == '/' => {}
        _ => return None,
    }
    let bytes = rest.as_bytes();
    let mut quote: Option<u8> = None;
    let mut i = 4;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
        } else if b == b'>' {
            return Some(&rest[4..i]);
        }
        i += 1;
    }
    None
}

fn parse_svg_attributes(tag: &str) -> std::collections::HashMap<String, String> {
    let bytes = tag.as_bytes();
    let mut attrs = std::collections::HashMap::new();
    let mut i = 0usize;
    while i < bytes.len() {
        while i < bytes.len()
            && (is_svg_space(bytes[i]) || bytes[i] == b'/')
        {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let name_start = i;
        while i < bytes.len()
            && !is_svg_space(bytes[i])
            && bytes[i] != b'='
            && bytes[i] != b'/'
            && bytes[i] != b'>'
        {
            i += 1;
        }
        if i == name_start {
            let step = tag[i..].chars().next().map(char::len_utf8).unwrap_or(1);
            i += step;
            continue;
        }
        let name = tag[name_start..i].to_ascii_lowercase();
        while i < bytes.len() && is_svg_space(bytes[i]) {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            continue;
        }
        i += 1;
        while i < bytes.len() && is_svg_space(bytes[i]) {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let value = if bytes[i] == b'"' || bytes[i] == b'\'' {
            let quote = bytes[i];
            i += 1;
            let start = i;
            while i < bytes.len() && bytes[i] != quote {
                i += 1;
            }
            let value = &tag[start..i.min(tag.len())];
            if i < bytes.len() {
                i += 1;
            }
            value
        } else {
            let start = i;
            while i < bytes.len()
                && !is_svg_space(bytes[i])
                && bytes[i] != b'>'
            {
                i += 1;
            }
            &tag[start..i]
        };
        attrs.insert(name, value.to_owned());
    }
    attrs
}

fn is_svg_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0C)
}

fn parse_svg_number(raw: &str) -> Option<f64> {
    let text = raw.trim();
    if text.is_empty() {
        return None;
    }
    let value: f64 = text.parse().ok()?;
    if value.is_finite() { Some(value) } else { None }
}

/// Parse a positive absolute SVG length to CSS pixels at 96dpi.
fn parse_svg_absolute_length(raw: &str) -> Option<f64> {
    let text = raw.trim();
    if text.is_empty() || text.ends_with('%') {
        return None;
    }
    let (number, unit) = split_svg_number_unit(text)?;
    let value = parse_svg_number(number)?;
    if value < 0.0 {
        return None;
    }
    let px = match unit.to_ascii_lowercase().as_str() {
        "" | "px" => value,
        "pt" => value * 96.0 / 72.0,
        "pc" => value * 16.0,
        "mm" => value * 96.0 / 25.4,
        "cm" => value * 96.0 / 2.54,
        "in" => value * 96.0,
        // percent, font-relative, and unsupported units fall back to native
        // resvg sizing (None), matching usvg rather than guessing.
        _ => return None,
    };
    if !px.is_finite() || px < 0.0 {
        return None;
    }
    Some(px)
}

fn split_svg_number_unit(text: &str) -> Option<(&str, &str)> {
    let bytes = text.as_bytes();
    let mut i = 0usize;
    if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
        i += 1;
    }
    let mut digits = 0usize;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
        digits += 1;
    }
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
            digits += 1;
        }
    }
    if digits == 0 {
        return None;
    }
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        let mut j = i + 1;
        if j < bytes.len() && (bytes[j] == b'+' || bytes[j] == b'-') {
            j += 1;
        }
        let exp_start = j;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        if j > exp_start {
            i = j;
        }
    }
    let number = &text[..i];
    let unit = text[i..].trim();
    if !unit.chars().all(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    Some((number, unit))
}

/// Allowed embedded raster formats for SVG data URIs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EmbeddedRaster {
    Png,
    Jpeg,
    Gif,
    Webp,
    Bmp,
    Tiff,
}

impl EmbeddedRaster {
    fn from_mime(mime: &str) -> Option<Self> {
        match mime.trim().to_ascii_lowercase().as_str() {
            "image/png" => Some(Self::Png),
            "image/jpeg" => Some(Self::Jpeg),
            "image/gif" => Some(Self::Gif),
            "image/webp" => Some(Self::Webp),
            "image/bmp" => Some(Self::Bmp),
            "image/tiff" => Some(Self::Tiff),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Png => "PNG",
            Self::Jpeg => "JPEG",
            Self::Gif => "GIF",
            Self::Webp => "WebP",
            Self::Bmp => "BMP",
            Self::Tiff => "TIFF",
        }
    }

    fn from_magic(bytes: &[u8]) -> Option<Self> {
        if bytes.starts_with(&PNG_MAGIC) {
            Some(Self::Png)
        } else if bytes.starts_with(&[0xFF, 0xD8]) {
            Some(Self::Jpeg)
        } else if bytes.len() >= 6
            && (bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"))
        {
            Some(Self::Gif)
        } else if bytes.len() >= 12
            && &bytes[..4] == b"RIFF"
            && &bytes[8..12] == b"WEBP"
        {
            Some(Self::Webp)
        } else if bytes.starts_with(b"BM") {
            Some(Self::Bmp)
        } else if bytes.len() >= 4
            && ((&bytes[..2] == b"II" && bytes[2] == 42 && bytes[3] == 0)
                || (&bytes[..2] == b"MM" && bytes[2] == 0 && bytes[3] == 42))
        {
            Some(Self::Tiff)
        } else {
            None
        }
    }

    fn dimensions(self, bytes: &[u8]) -> Option<(u32, u32)> {
        match self {
            Self::Png => png_dimensions(bytes),
            Self::Jpeg => jpeg_dimensions(bytes),
            Self::Gif => gif_dimensions(bytes),
            Self::Webp => webp_dimensions(bytes),
            Self::Bmp => bmp_dimensions(bytes),
            Self::Tiff => tiff_dimensions(bytes),
        }
    }
}

pub(crate) fn png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 24 || !bytes.starts_with(&PNG_MAGIC) {
        return None;
    }
    if &bytes[8..12] != &13u32.to_be_bytes() || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let width = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
    let height = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
    if width == 0 || height == 0 {
        None
    } else {
        Some((width, height))
    }
}

pub(crate) fn gif_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 10
        || !(bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"))
    {
        return None;
    }
    let width = u32::from(u16::from_le_bytes(bytes[6..8].try_into().ok()?));
    let height = u32::from(u16::from_le_bytes(bytes[8..10].try_into().ok()?));
    if width == 0 || height == 0 {
        None
    } else {
        Some((width, height))
    }
}

pub(crate) fn bmp_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 18 || !bytes.starts_with(b"BM") {
        return None;
    }
    let dib = u32::from_le_bytes(bytes[14..18].try_into().ok()?) as usize;
    let header_end = 14usize.checked_add(dib)?;
    if header_end > bytes.len() {
        return None;
    }
    if dib == 12 {
        if bytes.len() < 26 {
            return None;
        }
        let width = u32::from(u16::from_le_bytes(bytes[18..20].try_into().ok()?));
        let height = u32::from(u16::from_le_bytes(bytes[20..22].try_into().ok()?));
        if width == 0 || height == 0 {
            None
        } else {
            Some((width, height))
        }
    } else if dib >= 40 {
        if bytes.len() < 26 {
            return None;
        }
        let width = i32::from_le_bytes(bytes[18..22].try_into().ok()?);
        let height = i32::from_le_bytes(bytes[22..26].try_into().ok()?);
        if width <= 0 || height == 0 || height == i32::MIN {
            None
        } else {
            Some((width as u32, height.unsigned_abs()))
        }
    } else {
        None
    }
}

fn is_jpeg_sof_marker(marker: u8) -> bool {
    matches!(
        marker,
        0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF
    )
}

pub(crate) fn jpeg_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return None;
    }
    let len = bytes.len();
    let mut i = 2usize;
    while i < len {
        if bytes[i] != 0xFF {
            return None;
        }
        while i < len && bytes[i] == 0xFF {
            i += 1;
        }
        if i >= len {
            return None;
        }
        let marker = bytes[i];
        i += 1;
        match marker {
            0xD8 => continue,
            0xD9 | 0xDA => return None,
            0x01 | 0xD0..=0xD7 => continue,
            _ => {}
        }
        if i + 2 > len {
            return None;
        }
        let segment_len = usize::from(u16::from_be_bytes([bytes[i], bytes[i + 1]]));
        if segment_len < 2 {
            return None;
        }
        let segment_end = i.checked_add(segment_len)?;
        if segment_end > len {
            return None;
        }
        if is_jpeg_sof_marker(marker) {
            if segment_len < 7 {
                return None;
            }
            let height = u32::from(u16::from_be_bytes([bytes[i + 3], bytes[i + 4]]));
            let width = u32::from(u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]));
            if width == 0 || height == 0 {
                return None;
            }
            return Some((width, height));
        }
        i = segment_end;
    }
    None
}

pub(crate) fn webp_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 20 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return None;
    }
    let fourcc = &bytes[12..16];
    let chunk_size = u32::from_le_bytes(bytes[16..20].try_into().ok()?) as usize;
    let chunk_end = 20usize.checked_add(chunk_size)?;
    if chunk_end > bytes.len() {
        return None;
    }
    let data = &bytes[20..chunk_end];
    match fourcc {
        b"VP8 " => {
            if data.len() < 10 || data[3..6] != [0x9D, 0x01, 0x2A] {
                return None;
            }
            let width =
                u32::from(u16::from_le_bytes([data[6], data[7]]) & 0x3FFF);
            let height =
                u32::from(u16::from_le_bytes([data[8], data[9]]) & 0x3FFF);
            if width == 0 || height == 0 {
                None
            } else {
                Some((width, height))
            }
        }
        b"VP8L" => {
            if data.len() < 5 || data[0] != 0x2F {
                return None;
            }
            let bits = u32::from_le_bytes(data[1..5].try_into().ok()?);
            if bits >> 29 != 0 {
                return None;
            }
            Some(((bits & 0x3FFF) + 1, ((bits >> 14) & 0x3FFF) + 1))
        }
        b"VP8X" => {
            if data.len() < 10 {
                return None;
            }
            let width = 1 + u32::from_le_bytes([data[4], data[5], data[6], 0]);
            let height = 1 + u32::from_le_bytes([data[7], data[8], data[9], 0]);
            Some((width, height))
        }
        _ => None,
    }
}

pub(crate) fn tiff_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 8 {
        return None;
    }
    let little_endian = match &bytes[..2] {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let read_u16 = |offset: usize| -> Option<u16> {
        let raw: [u8; 2] = bytes.get(offset..offset + 2)?.try_into().ok()?;
        Some(if little_endian {
            u16::from_le_bytes(raw)
        } else {
            u16::from_be_bytes(raw)
        })
    };
    let read_u32 = |offset: usize| -> Option<u32> {
        let raw: [u8; 4] = bytes.get(offset..offset + 4)?.try_into().ok()?;
        Some(if little_endian {
            u32::from_le_bytes(raw)
        } else {
            u32::from_be_bytes(raw)
        })
    };
    if read_u16(2)? != 42 {
        return None;
    }
    let ifd_offset = read_u32(4)? as usize;
    let count_offset = ifd_offset.checked_add(2)?;
    if ifd_offset < 8 || count_offset > bytes.len() {
        return None;
    }
    let entry_count = read_u16(ifd_offset)? as usize;
    let entries_end = count_offset.checked_add(entry_count.checked_mul(12)?)?;
    if entries_end > bytes.len() {
        return None;
    }
    let mut width = None;
    let mut height = None;
    for index in 0..entry_count {
        let entry = count_offset + index * 12;
        let tag = read_u16(entry)?;
        if tag != 256 && tag != 257 {
            continue;
        }
        let field_type = read_u16(entry + 2)?;
        let count = read_u32(entry + 4)?;
        if count != 1 {
            return None;
        }
        let value = match field_type {
            3 => u64::from(read_u16(entry + 8)?),
            4 => u64::from(read_u32(entry + 8)?),
            _ => return None,
        };
        if value == 0 || value > u64::from(u32::MAX) {
            return None;
        }
        if tag == 256 {
            if width.is_some() {
                return None;
            }
            width = Some(value as u32);
        } else {
            if height.is_some() {
                return None;
            }
            height = Some(value as u32);
        }
    }
    Some((width?, height?))
}

fn decode_svg_base64(payload: &str, max_decoded: usize) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut quad = [0u8; 4];
    let mut qlen = 0usize;
    let mut finished = false;
    for byte in payload.bytes() {
        if byte.is_ascii_whitespace() {
            continue;
        }
        if finished {
            return Err("SVG data URI has data after base64 padding".to_owned());
        }
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => {
                if qlen < 2 {
                    return Err("SVG data URI has invalid base64 padding".to_owned());
                }
                64
            }
            _ => return Err("SVG data URI has an invalid base64 character".to_owned()),
        };
        quad[qlen] = value;
        qlen += 1;
        if qlen == 4 {
            if quad[0] == 64 || quad[1] == 64 || (quad[2] == 64 && quad[3] != 64) {
                return Err("SVG data URI has invalid base64 padding".to_owned());
            }
            let raw = (u32::from(quad[0]) << 18)
                | (u32::from(quad[1]) << 12)
                | (u32::from(quad[2] & 0x3F) << 6)
                | u32::from(quad[3] & 0x3F);
            let count = if quad[2] == 64 {
                1
            } else if quad[3] == 64 {
                2
            } else {
                3
            };
            if out.len().saturating_add(count) > max_decoded {
                return Err(format!(
                    "SVG data URI embedded image exceeds the {} MiB decoded size limit",
                    max_decoded / (1024 * 1024)
                ));
            }
            out.push((raw >> 16) as u8);
            if count >= 2 {
                out.push((raw >> 8) as u8);
            }
            if count == 3 {
                out.push(raw as u8);
            }
            qlen = 0;
            if quad[2] == 64 || quad[3] == 64 {
                finished = true;
            }
        }
    }
    if qlen != 0 {
        return Err("SVG data URI has invalid base64 length".to_owned());
    }
    Ok(out)
}

fn validate_svg_data_uri(value: &str, embedded_pixels: &mut u64) -> Result<(), String> {
    let bytes = value.as_bytes();
    if bytes.len() < 5 || !bytes[..5].eq_ignore_ascii_case(b"data:") {
        return Err("SVG data URI does not start with data:".to_owned());
    }
    let Some(rest) = value.get(5..) else {
        return Err("SVG data URI is not valid UTF-8".to_owned());
    };
    let Some((meta, payload)) = rest.split_once(',') else {
        return Err("SVG data URI is missing a comma".to_owned());
    };
    let mut segments = meta.split(';');
    let mime = segments.next().unwrap_or("").trim();
    let declared = EmbeddedRaster::from_mime(mime).ok_or_else(|| {
        format!(
            "SVG data URI MIME type is not allowed: {}",
            truncate_value(mime)
        )
    })?;
    if !segments.any(|segment| segment.trim().eq_ignore_ascii_case("base64")) {
        return Err("SVG data URI must be base64-encoded".to_owned());
    }
    let decoded = decode_svg_base64(payload, SVG_DATA_URI_MAX_DECODED_BYTES)?;
    let actual = EmbeddedRaster::from_magic(&decoded).ok_or_else(|| {
        "SVG data URI embedded image has an unsupported or unrecognized format".to_owned()
    })?;
    if actual != declared {
        return Err(format!(
            "SVG data URI embedded {} image does not match the declared {} MIME type",
            actual.name(),
            declared.name()
        ));
    }
    let Some((width, height)) = actual.dimensions(&decoded) else {
        return Err(format!(
            "SVG data URI embedded {} image has unparsable dimensions",
            actual.name()
        ));
    };
    if width == 0 || height == 0 {
        return Err("SVG data URI embedded image has zero dimensions".to_owned());
    }
    if width > SVG_EMBEDDED_MAX_SIDE || height > SVG_EMBEDDED_MAX_SIDE {
        return Err(format!(
            "SVG data URI embedded image is {width}x{height}, exceeding the {SVG_EMBEDDED_MAX_SIDE} pixel side limit"
        ));
    }
    let pixels = u64::from(width) * u64::from(height);
    let total = embedded_pixels
        .checked_add(pixels)
        .ok_or_else(|| "SVG data URI embedded image pixel total overflow".to_owned())?;
    if total > SVG_EMBEDDED_MAX_TOTAL_PIXELS {
        return Err(format!(
            "SVG data URI embedded images exceed the {SVG_EMBEDDED_MAX_TOTAL_PIXELS} pixel total limit"
        ));
    }
    *embedded_pixels = total;
    Ok(())
}

fn validate_svg_reference(
    value: &str,
    context: &str,
    embedded_pixels: &mut u64,
) -> Result<(), String> {
    let trimmed = value.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with('#') {
        return Ok(());
    }
    if lower.starts_with("data:") {
        return validate_svg_data_uri(trimmed, embedded_pixels);
    }
    Err(format!(
        "SVG external {context} reference is not allowed: {}",
        truncate_value(&lower)
    ))
}

pub(crate) fn svg_prescan(bytes: &[u8]) -> Result<(), String> {
    let text = std::str::from_utf8(bytes).map_err(|_| "SVG is not valid UTF-8".to_owned())?;
    let lower = text.to_ascii_lowercase();
    for (needle, message) in [
        ("<!doctype", "SVG with DOCTYPE is not allowed"),
        ("<!entity", "SVG with ENTITY declarations is not allowed"),
        ("<script", "SVG scripts are not allowed"),
        ("@import", "SVG @import rules are not allowed"),
    ] {
        if lower.contains(needle) {
            return Err(message.to_owned());
        }
    }
    let bytes_lower = lower.as_bytes();
    let mut embedded_pixels = 0u64;
    let mut cursor = 0usize;
    while let Some(pos) = find_from(bytes_lower, cursor, b"href") {
        cursor = pos + 4;
        let before_ok = pos == 0 || !bytes_lower[pos - 1].is_ascii_alphanumeric();
        if !before_ok {
            continue;
        }
        let mut j = pos + 4;
        while j < bytes_lower.len() && is_ascii_space(bytes_lower[j]) {
            j += 1;
        }
        if j >= bytes_lower.len() || bytes_lower[j] != b'=' {
            continue;
        }
        j += 1;
        while j < bytes_lower.len() && is_ascii_space(bytes_lower[j]) {
            j += 1;
        }
        if j >= bytes_lower.len() {
            return Err("SVG href has no value".to_owned());
        }
        let (value_start, value_end) = if bytes_lower[j] == b'"' || bytes_lower[j] == b'\'' {
            let quote = bytes_lower[j];
            let start = j + 1;
            let Some(rel) = bytes_lower[start..].iter().position(|b| *b == quote) else {
                return Err("SVG href is not terminated".to_owned());
            };
            (start, start + rel)
        } else {
            let start = j;
            let mut end = j;
            while end < bytes_lower.len()
                && !is_ascii_space(bytes_lower[end])
                && bytes_lower[end] != b'>'
                && bytes_lower[end] != b'/'
            {
                end += 1;
            }
            (start, end)
        };
        let value = text
            .get(value_start..value_end)
            .ok_or_else(|| "SVG href value is not valid UTF-8".to_owned())?
            .trim();
        validate_svg_reference(value, "href", &mut embedded_pixels)?;
    }
    let mut cursor = 0usize;
    while let Some(pos) = find_from(bytes_lower, cursor, b"url(") {
        let start = pos + 4;
        let Some(rel) = bytes_lower[start..].iter().position(|b| *b == b')') else {
            return Err("SVG url() reference is not terminated".to_owned());
        };
        let end = start + rel;
        if end - start > 4096 {
            return Err("SVG url() reference is too long".to_owned());
        }
        let raw = text
            .get(start..end)
            .ok_or_else(|| "SVG url() value is not valid UTF-8".to_owned())?
            .trim();
        let value = if raw.len() >= 2
            && ((raw.starts_with('"') && raw.ends_with('"'))
                || (raw.starts_with('\'') && raw.ends_with('\'')))
        {
            raw[1..raw.len() - 1].trim()
        } else {
            raw
        };
        validate_svg_reference(value, "url()", &mut embedded_pixels)?;
        cursor = end + 1;
    }
    Ok(())
}

fn is_ascii_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0C)
}

fn truncate_value(value: &str) -> String {
    value.chars().take(80).collect()
}

fn find_from(haystack: &[u8], start: usize, needle: &[u8]) -> Option<usize> {
    if start > haystack.len() || needle.is_empty() {
        return None;
    }
    find_bytes(&haystack[start..], needle).map(|pos| pos + start)
}

// ---------------------------------------------------------------------------
// ImageMagick

static POLICY_SELFTESTS: LazyLock<Mutex<HashMap<PathBuf, Result<(), String>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn ensure_policy_selftest(
    magick: &Path,
    timeout: Duration,
    stdout_cap: usize,
) -> Result<(), String> {
    let mut cache = POLICY_SELFTESTS
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    if let Some(result) = cache.get(magick) {
        return result.clone();
    }
    let result = run_policy_selftest(magick, timeout, stdout_cap);
    cache.insert(magick.to_path_buf(), result.clone());
    result
}

fn run_policy_selftest(
    magick: &Path,
    timeout: Duration,
    stdout_cap: usize,
) -> Result<(), String> {
    let temp = PrivateTemp::new("magick-selftest")?;
    let cfg_dir = temp.dir("cfg")?;
    let tmp_dir = temp.dir("tmp")?;
    let home_dir = temp.dir("home")?;
    let policy = magick_policy(&tmp_dir);
    let policy_path = cfg_dir.join("policy.xml");
    write_private(&policy_path, policy.as_bytes(), 0o600)?;
    let env = magick_env(&cfg_dir, &home_dir, &tmp_dir);

    // 0. Prove the private policy.xml is actually loaded (`-list policy` must
    // show its path); fail closed if ImageMagick fell back to built-in/global
    // policy.
    let listed = run_tool(
        "magick -list policy",
        magick,
        vec![OsString::from("-list"), OsString::from("policy")],
        None,
        env.clone(),
        &temp.path,
        timeout,
        stdout_cap.min(1024 * 1024),
        MAGICK_MEMORY_LIMIT,
    )?;
    check_success("magick -list policy", &listed)?;
    let listed_text = String::from_utf8_lossy(&listed.stdout);
    let direct_path = policy_path.to_string_lossy().into_owned();
    let canonical_ok = fs::canonicalize(&policy_path)
        .ok()
        .map(|path| listed_text.contains(path.to_string_lossy().as_ref()))
        .unwrap_or(false);
    if !listed_text.contains(&direct_path) && !canonical_ok {
        return Err("policy.xml was not loaded".to_owned());
    }

    // 1. Allowed PNG round trip must succeed and yield PNG bytes.
    let input = temp.path.join("input");
    write_private(&input, &SELFTEST_PNG, 0o600)?;
    let allowed_args: Vec<OsString> = [
        "-limit",
        "width",
        "12000",
        "-limit",
        "height",
        "12000",
        "input",
        "-strip",
        "-depth",
        "8",
        "png:-",
    ]
    .iter()
    .map(OsString::from)
    .collect();
    let allowed = run_tool(
        "magick policy self-test",
        magick,
        allowed_args,
        None,
        env.clone(),
        &temp.path,
        timeout,
        stdout_cap,
        MAGICK_MEMORY_LIMIT,
    )?;
    check_success("magick policy self-test (PNG)", &allowed)?;
    verify_png_magic(&allowed.stdout, "magick policy self-test")?;

    // 2. XC is denied by the policy; this check does not depend on delegates
    // or SVG support (the Nix magick succeeds on xc:red without our policy).
    let xc_args: Vec<OsString> = ["-size", "1x1", "xc:red", "png:-"]
        .iter()
        .map(OsString::from)
        .collect();
    let xc = run_tool(
        "magick policy self-test",
        magick,
        xc_args,
        None,
        env.clone(),
        &temp.path,
        timeout,
        stdout_cap.min(1024 * 1024),
        MAGICK_MEMORY_LIMIT,
    )?;
    if xc.status.success() {
        return Err("policy.xml does not deny the XC pseudo-format coder".to_owned());
    }

    // 3. SVG must be denied by policy (fail closed if it renders).
    let svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"4\" height=\"4\"><rect width=\"4\" height=\"4\" fill=\"red\"/></svg>";
    let denied_args: Vec<OsString> = [
        "-limit",
        "width",
        "12000",
        "-limit",
        "height",
        "12000",
        "svg:-",
        "-strip",
        "-depth",
        "8",
        "png:-",
    ]
    .iter()
    .map(OsString::from)
    .collect();
    let denied = run_tool(
        "magick policy self-test",
        magick,
        denied_args,
        Some(svg.to_vec()),
        env,
        &temp.path,
        timeout,
        stdout_cap.min(1024 * 1024),
        MAGICK_MEMORY_LIMIT,
    )?;
    if denied.status.success() && denied.stdout.starts_with(&PNG_MAGIC) {
        return Err("policy.xml does not deny the SVG coder".to_owned());
    }
    Ok(())
}

fn write_safe_input(temp: &PrivateTemp, bytes: &[u8]) -> Result<PathBuf, String> {
    let input = temp.path.join("input");
    write_private(&input, bytes, 0o600)?;
    Ok(input)
}

fn magick_convert(
    magick: &Path,
    kind: Kind,
    bytes: &[u8],
    cfg: &ConvertConfig,
) -> Result<Vec<u8>, String> {
    if cfg.policy_selftest {
        ensure_policy_selftest(magick, cfg.timeout, cfg.stdout_cap)
            .map_err(|e| format!("policy self-test failed: {e}"))?;
    }
    let temp = PrivateTemp::new("magick")?;
    let cfg_dir = temp.dir("cfg")?;
    let tmp_dir = temp.dir("tmp")?;
    let home_dir = temp.dir("home")?;
    let policy = magick_policy(&tmp_dir);
    write_private(&cfg_dir.join("policy.xml"), policy.as_bytes(), 0o600)?;
    let input = write_safe_input(&temp, bytes)?;
    let env = magick_env(&cfg_dir, &home_dir, &tmp_dir);

    // Hard preflight: identify -ping under the same policy, caps, and timeout.
    let identify_args: Vec<OsString> = [
        "identify",
        "-ping",
        "-limit",
        "width",
        "12000",
        "-limit",
        "height",
        "12000",
        "-format",
        "%m %w %h %n\n",
        input
            .to_str()
            .ok_or_else(|| "private input path is not UTF-8".to_owned())?,
    ]
    .iter()
    .map(OsString::from)
    .collect();
    let identify = run_tool(
        "magick identify",
        magick,
        identify_args,
        None,
        env.clone(),
        &temp.path,
        cfg.timeout,
        16 * 1024,
        MAGICK_MEMORY_LIMIT,
    )?;
    check_success("magick identify", &identify)?;
    let summary = String::from_utf8_lossy(&identify.stdout);
    let lines: Vec<&str> = summary.lines().filter(|line| !line.trim().is_empty()).collect();
    if lines.len() != 1 {
        return Err(format!(
            "ImageMagick identify returned an unexpected multi-image summary: {}",
            truncate_value(summary.trim())
        ));
    }
    let mut fields = lines[0].split_whitespace();
    let _format = fields.next();
    let width: u32 = fields
        .next()
        .and_then(|value| value.parse().ok())
        .ok_or_else(|| {
            format!(
                "ImageMagick identify returned an unexpected summary: {}",
                truncate_value(summary.trim())
            )
        })?;
    let height: u32 = fields
        .next()
        .and_then(|value| value.parse().ok())
        .ok_or_else(|| {
            format!(
                "ImageMagick identify returned an unexpected summary: {}",
                truncate_value(summary.trim())
            )
        })?;
    let frames: usize = fields
        .next()
        .and_then(|value| value.parse().ok())
        .ok_or_else(|| {
            format!(
                "ImageMagick identify returned an unexpected summary: {}",
                truncate_value(summary.trim())
            )
        })?;
    if fields.next().is_some() {
        return Err(format!(
            "ImageMagick identify returned an unexpected summary: {}",
            truncate_value(summary.trim())
        ));
    }
    if frames != 1 {
        return Err(format!(
            "{} has {frames} frames; animated converter formats are not supported",
            kind.name()
        ));
    }
    if width == 0 || height == 0 {
        return Err(format!("ImageMagick reported zero dimensions for {}", kind.name()));
    }
    if width > super::decode::MAX_IMAGE_SIDE || height > super::decode::MAX_IMAGE_SIDE {
        return Err(format!(
            "{} is {width}x{height}, exceeding the {} pixel side limit",
            kind.name(),
            super::decode::MAX_IMAGE_SIDE
        ));
    }
    if u64::from(width) * u64::from(height) > super::decode::MAX_STILL_PIXELS {
        return Err(format!(
            "{} is {width}x{height}, exceeding the {} MP limit",
            kind.name(),
            super::decode::MAX_STILL_PIXELS / 1_000_000
        ));
    }

    let args: Vec<OsString> = [
        "-limit",
        "width",
        "12000",
        "-limit",
        "height",
        "12000",
        input
            .to_str()
            .ok_or_else(|| "private input path is not UTF-8".to_owned())?,
        "-auto-orient",
        "-strip",
        "-depth",
        "8",
        "png:-",
    ]
    .iter()
    .map(OsString::from)
    .collect();
    let out = run_tool(
        "magick",
        magick,
        args,
        None,
        env,
        &temp.path,
        cfg.timeout,
        cfg.stdout_cap,
        MAGICK_MEMORY_LIMIT,
    )?;
    check_success("magick", &out)?;
    verify_png_magic(&out.stdout, "magick")?;
    Ok(out.stdout)
}

// ---------------------------------------------------------------------------
// resvg

fn resvg_convert(
    resvg: &Path,
    bytes: &[u8],
    cfg: &ConvertConfig,
) -> Result<Vec<u8>, String> {
    svg_prescan(bytes)?;
    let intrinsic = svg_intrinsic_dimensions(bytes);
    let temp = PrivateTemp::new("resvg")?;
    let res_dir = temp.dir("res")?;
    let tmp_dir = temp.dir("tmp")?;
    let home_dir = temp.dir("home")?;
    let env = minimal_env(&home_dir, &tmp_dir);
    let mut args: Vec<OsString> = vec![
        OsString::from("--skip-system-fonts"),
        OsString::from("--resources-dir"),
        OsString::from(
            res_dir
                .to_str()
                .ok_or_else(|| "private resources path is not UTF-8".to_owned())?,
        ),
    ];
    args.extend(resvg_size_args(intrinsic).into_iter().map(OsString::from));
    args.push(OsString::from("-"));
    args.push(OsString::from("-c"));
    let out = run_tool(
        "resvg",
        resvg,
        args,
        Some(bytes.to_vec()),
        env,
        &temp.path,
        cfg.timeout,
        cfg.stdout_cap,
        RESVG_MEMORY_LIMIT,
    )?;
    check_success("resvg", &out)?;
    verify_png_magic(&out.stdout, "resvg")?;
    Ok(out.stdout)
}

// ---------------------------------------------------------------------------
// heif-dec / avifdec fallbacks

fn heif_dec_convert(
    tool: &Path,
    bytes: &[u8],
    cfg: &ConvertConfig,
) -> Result<Vec<u8>, String> {
    let temp = PrivateTemp::new("heif")?;
    let tmp_dir = temp.dir("tmp")?;
    let home_dir = temp.dir("home")?;
    let input = write_safe_input(&temp, bytes)?;
    let output = temp.path.join("out.png");
    let env = minimal_env(&home_dir, &tmp_dir);
    let args: Vec<OsString> = [
        input
            .to_str()
            .ok_or_else(|| "private input path is not UTF-8".to_owned())?,
        output
            .to_str()
            .ok_or_else(|| "private output path is not UTF-8".to_owned())?,
    ]
    .iter()
    .map(OsString::from)
    .collect();
    let out = run_tool(
        "heif-dec",
        tool,
        args,
        None,
        env,
        &temp.path,
        cfg.timeout,
        1024 * 1024,
        HEIF_DEC_MEMORY_LIMIT,
    )?;
    check_success("heif-dec", &out)?;
    let data = read_output_file(&output, cfg.stdout_cap, "heif-dec")?;
    verify_png_magic(&data, "heif-dec")?;
    Ok(data)
}

fn avif_dec_convert(
    tool: &Path,
    bytes: &[u8],
    cfg: &ConvertConfig,
) -> Result<Vec<u8>, String> {
    let temp = PrivateTemp::new("avif")?;
    let tmp_dir = temp.dir("tmp")?;
    let home_dir = temp.dir("home")?;
    let input = write_safe_input(&temp, bytes)?;
    let output = temp.path.join("out.png");
    let env = minimal_env(&home_dir, &tmp_dir);
    let args: Vec<OsString> = [
        "--jobs",
        "1",
        "--size-limit",
        "64000000",
        "--dimension-limit",
        "12000",
        "--index",
        "0",
        input
            .to_str()
            .ok_or_else(|| "private input path is not UTF-8".to_owned())?,
        output
            .to_str()
            .ok_or_else(|| "private output path is not UTF-8".to_owned())?,
    ]
    .iter()
    .map(OsString::from)
    .collect();
    let out = run_tool(
        "avifdec",
        tool,
        args,
        None,
        env,
        &temp.path,
        cfg.timeout,
        1024 * 1024,
        AVIF_DEC_MEMORY_LIMIT,
    )?;
    check_success("avifdec", &out)?;
    let data = read_output_file(&output, cfg.stdout_cap, "avifdec")?;
    verify_png_magic(&data, "avifdec")?;
    Ok(data)
}

// ---------------------------------------------------------------------------
// sips (macOS tool calls) and pure probe/decision helpers

/// Decide whether sips needs an explicit max-side downscale (never upscale).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SipsResize {
    Native,
    CapMaxSide,
}

pub(crate) fn sips_resize_decision(dims: (u32, u32)) -> SipsResize {
    if dims.0.max(dims.1) > SIPS_MAX_SIDE {
        SipsResize::CapMaxSide
    } else {
        SipsResize::Native
    }
}

/// Parse `sips -g pixelWidth -g pixelHeight <file>` output. Both positive
/// integer dimensions are required; anything malformed yields None so the
/// caller can fail over instead of risking an unbounded/upscaled sips run.
pub(crate) fn parse_sips_dimensions(output: &str) -> Option<(u32, u32)> {
    let mut width = None;
    let mut height = None;
    for line in output.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();
        let parsed = || value.parse::<u32>().ok().filter(|value| *value > 0);
        if key.eq_ignore_ascii_case("pixelWidth") {
            width = parsed();
        } else if key.eq_ignore_ascii_case("pixelHeight") {
            height = parsed();
        }
    }
    match (width, height) {
        (Some(width), Some(height)) => Some((width, height)),
        _ => None,
    }
}

#[cfg(target_os = "macos")]
fn sips_filename(kind: Kind) -> Option<&'static str> {
    match kind {
        Kind::Heic => Some("input.heic"),
        Kind::Heif => Some("input.heif"),
        Kind::Avif => Some("input.avif"),
        Kind::Jxl => Some("input.jxl"),
        _ => None,
    }
}

#[cfg(target_os = "macos")]
fn sips_formats(sips: &Path, timeout: Duration) -> Arc<Vec<String>> {
    static CACHE: LazyLock<Mutex<HashMap<PathBuf, Arc<Vec<String>>>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    let mut cache = CACHE.lock().unwrap_or_else(|poison| poison.into_inner());
    if let Some(formats) = cache.get(sips) {
        return formats.clone();
    }
    let formats = probe_sips_formats(sips, timeout).unwrap_or_default();
    let formats = Arc::new(formats);
    cache.insert(sips.to_path_buf(), formats.clone());
    formats
}

#[cfg(target_os = "macos")]
fn probe_sips_formats(sips: &Path, timeout: Duration) -> Result<Vec<String>, String> {
    let temp = PrivateTemp::new("sips-probe")?;
    let tmp_dir = temp.dir("tmp")?;
    let home_dir = temp.dir("home")?;
    let env = minimal_env(&home_dir, &tmp_dir);
    let out = run_tool(
        "sips --formats",
        sips,
        vec![OsString::from("--formats")],
        None,
        env,
        &temp.path,
        timeout,
        256 * 1024,
        SIPS_MEMORY_LIMIT,
    )?;
    check_success("sips --formats", &out)?;
    let text = String::from_utf8_lossy(&out.stdout).to_ascii_lowercase();
    let mut tokens = Vec::new();
    let mut current = String::new();
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            current.push(ch);
        } else if !current.is_empty() {
            tokens.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    Ok(tokens)
}

#[cfg(target_os = "macos")]
fn sips_supports(sips: &Path, kind: Kind, cfg: &ConvertConfig) -> bool {
    if kind == Kind::Svg {
        return false;
    }
    let formats = sips_formats(sips, cfg.timeout);
    let has = |name: &str| formats.iter().any(|token| token == name);
    match kind {
        Kind::Heic | Kind::Heif => has("heic") || has("heif"),
        Kind::Avif => has("avif"),
        Kind::Jxl => has("jxl"),
        _ => false,
    }
}

#[cfg(target_os = "macos")]
fn sips_convert(
    sips: &Path,
    kind: Kind,
    bytes: &[u8],
    cfg: &ConvertConfig,
) -> Result<Vec<u8>, String> {
    if kind == Kind::Svg {
        return Err("sips is not allowed to convert SVG".to_owned());
    }
    let Some(file_name) = sips_filename(kind) else {
        return Err(format!("sips does not support {} input", kind.name()));
    };
    let temp = PrivateTemp::new("sips")?;
    let tmp_dir = temp.dir("tmp")?;
    let home_dir = temp.dir("home")?;
    let input = temp.path.join(file_name);
    write_private(&input, bytes, 0o600)?;
    let output = temp.path.join("out.png");
    let env = minimal_env(&home_dir, &tmp_dir);
    let input_str = input
        .to_str()
        .ok_or_else(|| "private input path is not UTF-8".to_owned())?;

    // Probe intrinsic dimensions first under the same hardened temp/env/timeout.
    let probe_args: Vec<OsString> = [
        "-g",
        "pixelWidth",
        "-g",
        "pixelHeight",
        input_str,
    ]
    .iter()
    .map(OsString::from)
    .collect();
    let probe = run_tool(
        "sips dimensions",
        sips,
        probe_args,
        None,
        env.clone(),
        &temp.path,
        cfg.timeout,
        16 * 1024,
        SIPS_MEMORY_LIMIT,
    )?;
    check_success("sips dimensions", &probe)?;
    let probe_text = String::from_utf8_lossy(&probe.stdout);
    let dims = parse_sips_dimensions(&probe_text).ok_or_else(|| {
        format!(
            "sips returned unparsable dimensions: {}",
            truncate_value(probe_text.trim())
        )
    })?;
    if dims.0 > super::decode::MAX_IMAGE_SIDE || dims.1 > super::decode::MAX_IMAGE_SIDE {
        return Err(format!(
            "sips input is {}x{}, exceeding the {} pixel side limit",
            dims.0,
            dims.1,
            super::decode::MAX_IMAGE_SIDE
        ));
    }
    if u64::from(dims.0) * u64::from(dims.1) > super::decode::MAX_STILL_PIXELS {
        return Err(format!(
            "sips input is {}x{}, exceeding the {} MP limit",
            dims.0,
            dims.1,
            super::decode::MAX_STILL_PIXELS / 1_000_000
        ));
    }

    let mut args: Vec<OsString> = vec![
        OsString::from("-s"),
        OsString::from("format"),
        OsString::from("png"),
    ];
    if sips_resize_decision(dims) == SipsResize::CapMaxSide {
        args.push(OsString::from("-Z"));
        args.push(OsString::from(SIPS_MAX_SIDE.to_string()));
    }
    args.push(OsString::from(input_str));
    args.push(OsString::from("--out"));
    args.push(OsString::from(
        output
            .to_str()
            .ok_or_else(|| "private output path is not UTF-8".to_owned())?,
    ));
    let out = run_tool(
        "sips",
        sips,
        args,
        None,
        env,
        &temp.path,
        cfg.timeout,
        1024 * 1024,
        SIPS_MEMORY_LIMIT,
    )?;
    check_success("sips", &out)?;
    let data = read_output_file(&output, cfg.stdout_cap, "sips")?;
    verify_png_magic(&data, "sips")?;
    Ok(data)
}

// ---------------------------------------------------------------------------
// Converter chain

fn converter_error(kind: Kind, errors: &[String]) -> String {
    let hint = match kind {
        Kind::Svg => "install resvg or set REX_ANIX_RESVG (ImageMagick is not allowed to render SVG)",
        Kind::Heic | Kind::Heif => {
            "install ImageMagick magick/heif-dec or set REX_ANIX_MAGICK/REX_ANIX_HEIF_DEC"
        }
        Kind::Avif => {
            "install ImageMagick magick/avifdec or set REX_ANIX_MAGICK/REX_ANIX_AVIF_DEC"
        }
        Kind::Jxl => "install ImageMagick with JXL support or set REX_ANIX_MAGICK",
        _ => "install a supported converter",
    };
    if errors.is_empty() {
        format!(
            "cannot convert {}: no converter available ({hint})",
            kind.name()
        )
    } else {
        format!(
            "cannot convert {}: {} ({hint})",
            kind.name(),
            errors.join("; ")
        )
    }
}

/// Optional ImageMagick fallback for native raster formats when the in-process
/// decoder fails (for example an unusual TIFF variant). The output is still
/// verified by the native PNG decoder with all caps.
pub(crate) fn native_magick_fallback(
    kind: Kind,
    bytes: &[u8],
    cfg: &ConvertConfig,
) -> Result<Vec<u8>, String> {
    if !matches!(
        kind,
        Kind::Png | Kind::Jpeg | Kind::Gif | Kind::Webp | Kind::Bmp | Kind::Tiff
    ) {
        return Err(format!("{} is not a native raster format", kind.name()));
    }
    let Some(magick) = &cfg.magick else {
        return Err("ImageMagick is not configured".to_owned());
    };
    magick_convert(magick, kind, bytes, cfg)
}

pub(crate) fn convert_to_png(
    kind: Kind,
    bytes: &[u8],
    cfg: &ConvertConfig,
) -> Result<Vec<u8>, String> {
    if !kind.needs_converter() {
        return Err(format!("{} is not a converter format", kind.name()));
    }
    let mut errors: Vec<String> = Vec::new();

    // SVG only ever goes through svg_prescan + resvg; never sips or magick.
    if kind == Kind::Svg {
        if let Some(resvg) = &cfg.resvg {
            match resvg_convert(resvg, bytes, cfg) {
                Ok(png) => return Ok(png),
                Err(err) => errors.push(format!("resvg: {err}")),
            }
        }
        return Err(converter_error(kind, &errors));
    }

    #[cfg(target_os = "macos")]
    if let Some(sips) = &cfg.sips {
        if sips_supports(sips, kind, cfg) {
            match sips_convert(sips, kind, bytes, cfg) {
                Ok(png) => return Ok(png),
                Err(err) => errors.push(format!("sips: {err}")),
            }
        }
    }

    if let Some(magick) = &cfg.magick {
        match magick_convert(magick, kind, bytes, cfg) {
            Ok(png) => return Ok(png),
            Err(err) => errors.push(format!("magick: {err}")),
        }
    }

    match kind {
        Kind::Heic | Kind::Heif => {
            if let Some(heif) = &cfg.heif_dec {
                match heif_dec_convert(heif, bytes, cfg) {
                    Ok(png) => return Ok(png),
                    Err(err) => errors.push(format!("heif-dec: {err}")),
                }
            }
        }
        Kind::Avif => {
            if let Some(avif) = &cfg.avif_dec {
                match avif_dec_convert(avif, bytes, cfg) {
                    Ok(png) => return Ok(png),
                    Err(err) => errors.push(format!("avifdec: {err}")),
                }
            }
        }
        _ => {}
    }

    Err(converter_error(kind, &errors))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::imaging::decode::{decode_image, Kind};
    use crate::imaging::test_support::{TINY_PNG, temp_dir};
    use std::os::unix::fs::PermissionsExt;

    fn shell_printf_bytes(bytes: &[u8]) -> String {
        let mut out = String::from("printf '%b' '");
        for &b in bytes {
            match b {
                b'\'' => out.push_str("'\\''"),
                b'\\' => out.push_str("\\\\"),
                0x20..=0x7E => out.push(b as char),
                _ => out.push_str(&format!("\\{:03o}", b)),
            }
        }
        out.push_str("'\n");
        out
    }

    fn write_script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        let content = format!("#!/bin/sh\n{body}");
        fs::write(&path, content).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn quote(text: &str) -> String {
        format!("'{}'", text.replace('\'', "'\\''"))
    }

    fn base_config() -> ConvertConfig {
        ConvertConfig::none_for_tests()
    }

    fn base64_encode(data: &[u8]) -> String {
        const TABLE: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for chunk in data.chunks(3) {
            let b0 = chunk[0];
            let b1 = *chunk.get(1).unwrap_or(&0);
            let b2 = *chunk.get(2).unwrap_or(&0);
            out.push(TABLE[usize::from(b0 >> 2)] as char);
            out.push(TABLE[usize::from(((b0 & 3) << 4) | (b1 >> 4))] as char);
            if chunk.len() > 1 {
                out.push(TABLE[usize::from(((b1 & 15) << 2) | (b2 >> 6))] as char);
            } else {
                out.push('=');
            }
            if chunk.len() > 2 {
                out.push(TABLE[usize::from(b2 & 63)] as char);
            } else {
                out.push('=');
            }
        }
        out
    }

    fn data_uri(mime: &str, bytes: &[u8]) -> String {
        format!("data:{mime};base64,{}", base64_encode(bytes))
    }

    fn png_header(width: u32, height: u32) -> Vec<u8> {
        let mut out = PNG_MAGIC.to_vec();
        out.extend_from_slice(&13u32.to_be_bytes());
        out.extend_from_slice(b"IHDR");
        out.extend_from_slice(&width.to_be_bytes());
        out.extend_from_slice(&height.to_be_bytes());
        out.extend_from_slice(&[8, 2, 0, 0, 0]);
        out
    }

    fn gif_header(width: u16, height: u16) -> Vec<u8> {
        let mut out = b"GIF89a".to_vec();
        out.extend_from_slice(&width.to_le_bytes());
        out.extend_from_slice(&height.to_le_bytes());
        out.extend_from_slice(&[0, 0, 0]);
        out
    }

    fn bmp_header(width: i32, height: i32, dib: usize) -> Vec<u8> {
        let len = 14 + dib.max(26);
        let mut out = vec![0u8; len];
        out[..2].copy_from_slice(b"BM");
        out[10..14].copy_from_slice(&(len as u32).to_le_bytes());
        out[14..18].copy_from_slice(&(dib as u32).to_le_bytes());
        if dib == 12 {
            out[18..20].copy_from_slice(&(width as u16).to_le_bytes());
            out[20..22].copy_from_slice(&(height as u16).to_le_bytes());
        } else {
            out[18..22].copy_from_slice(&width.to_le_bytes());
            out[22..26].copy_from_slice(&height.to_le_bytes());
            out[26..28].copy_from_slice(&1u16.to_le_bytes());
            out[28..30].copy_from_slice(&24u16.to_le_bytes());
        }
        out
    }

    fn jpeg_header(width: u16, height: u16) -> Vec<u8> {
        let mut out = vec![0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x07, 0x08];
        out.extend_from_slice(&height.to_be_bytes());
        out.extend_from_slice(&width.to_be_bytes());
        out
    }

    fn webp_vp8x_header(width: u32, height: u32) -> Vec<u8> {
        let w = (width - 1).to_le_bytes();
        let h = (height - 1).to_le_bytes();
        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&22u32.to_le_bytes());
        out.extend_from_slice(b"WEBP");
        out.extend_from_slice(b"VP8X");
        out.extend_from_slice(&10u32.to_le_bytes());
        out.extend_from_slice(&[0, 0, 0, 0]);
        out.extend_from_slice(&w[..3]);
        out.extend_from_slice(&h[..3]);
        out
    }

    fn webp_vp8l_header(width: u32, height: u32) -> Vec<u8> {
        let bits = (width - 1) | ((height - 1) << 14);
        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&17u32.to_le_bytes());
        out.extend_from_slice(b"WEBP");
        out.extend_from_slice(b"VP8L");
        out.extend_from_slice(&5u32.to_le_bytes());
        out.push(0x2F);
        out.extend_from_slice(&bits.to_le_bytes());
        out
    }

    fn webp_vp8_header(width: u16, height: u16) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&22u32.to_le_bytes());
        out.extend_from_slice(b"WEBP");
        out.extend_from_slice(b"VP8 ");
        out.extend_from_slice(&10u32.to_le_bytes());
        out.extend_from_slice(&[0, 0, 0, 0x9D, 0x01, 0x2A]);
        out.extend_from_slice(&width.to_le_bytes());
        out.extend_from_slice(&height.to_le_bytes());
        out
    }

    fn tiff_header(width: u32, height: u32) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"II");
        out.extend_from_slice(&42u16.to_le_bytes());
        out.extend_from_slice(&8u32.to_le_bytes());
        out.extend_from_slice(&2u16.to_le_bytes());
        for (tag, value) in [(256u16, width), (257u16, height)] {
            out.extend_from_slice(&tag.to_le_bytes());
            out.extend_from_slice(&4u16.to_le_bytes());
            out.extend_from_slice(&1u32.to_le_bytes());
            out.extend_from_slice(&value.to_le_bytes());
        }
        out.extend_from_slice(&0u32.to_le_bytes());
        out
    }

    #[test]
    fn svg_prescan_validates_embedded_rasters_and_blocks_active_content() {
        let tiny_png_uri = data_uri("image/png", TINY_PNG);
        let ok = format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"4\" height=\"4\"><defs><linearGradient id=\"g\"><stop offset=\"0\" stop-color=\"red\"/></linearGradient></defs><rect width=\"4\" height=\"4\" fill=\"url(#g)\"/><use href=\"#g\"/><image href=\"{tiny_png_uri}\"/></svg>"
        );
        assert!(svg_prescan(ok.as_bytes()).is_ok(), "valid references should pass");

        // Every allowed raster MIME accepts a bounded, decodable header in
        // both href and url() references.
        for (mime, header) in [
            ("image/png", TINY_PNG.to_vec()),
            ("image/jpeg", jpeg_header(2, 3)),
            ("image/gif", gif_header(2, 3)),
            ("image/webp", webp_vp8x_header(2, 3)),
            ("image/bmp", bmp_header(2, 3, 40)),
            ("image/tiff", tiff_header(2, 3)),
        ] {
            let uri = data_uri(mime, &header);
            let svg = format!("<svg><image href=\"{uri}\" width=\"2\" height=\"3\"/></svg>");
            assert!(svg_prescan(svg.as_bytes()).is_ok(), "should allow {mime}");
            let css = format!("<svg><rect fill=\"url({uri})\"/></svg>");
            assert!(svg_prescan(css.as_bytes()).is_ok(), "should allow url {mime}");
        }
        for allowed in [
            format!("<svg><image href=\"data:image/png;charset=utf-8;base64,{}\"/></svg>", base64_encode(TINY_PNG)),
            "<svg><rect fill=\"url('#grad')\"/></svg>".to_owned(),
        ] {
            assert!(
                svg_prescan(allowed.as_bytes()).is_ok(),
                "should allow {allowed}"
            );
        }
        let huge_png_uri = data_uri("image/png", &png_header(6000, 6000));
        let three_k = data_uri("image/png", &png_header(3000, 3000));
        let single_9mp = format!("<svg><image href=\"{three_k}\"/></svg>");
        assert!(
            svg_prescan(single_9mp.as_bytes()).is_ok(),
            "single 3000x3000 image is within the 16MP total budget"
        );

        let bad: Vec<(Vec<u8>, &str)> = vec![
            (
                b"<!DOCTYPE svg [<!ENTITY xxe SYSTEM \"file:///etc/passwd\">]><svg/>".to_vec(),
                "DOCTYPE",
            ),
            (b"<svg><script>alert(1)</script></svg>".to_vec(), "scripts"),
            (
                b"<svg><image href=\"http://example.com/a.png\"/></svg>".to_vec(),
                "external href",
            ),
            (
                b"<svg xmlns:xlink=\"http://www.w3.org/1999/xlink\"><use xlink:href=\"other.svg#a\"/></svg>".to_vec(),
                "external href",
            ),
            (
                b"<svg><image href='file:///etc/passwd'/></svg>".to_vec(),
                "external href",
            ),
            (
                b"<svg><style>@import url(https://example.com/a.css);</style></svg>".to_vec(),
                "@import",
            ),
            (
                b"<svg><rect fill=\"url(https://example.com/g.svg#g)\"/></svg>".to_vec(),
                "external url",
            ),
            (
                b"<svg><rect fill=\"url( 'other.svg#g' )\"/></svg>".to_vec(),
                "external url",
            ),
            (
                b"<svg><image href=\"data:image/svg+xml;base64,PHN2Zz4=\"/></svg>".to_vec(),
                "data URI",
            ),
            (
                b"<svg><image href=\"data:image/svg+xml,%3Csvg%3E\"/></svg>".to_vec(),
                "data URI",
            ),
            (
                b"<svg><image href=\"data:image/svg+xml;charset=utf-8,<svg/>\"/></svg>".to_vec(),
                "data URI",
            ),
            (
                b"<svg><image href=\"data:text/html,hi\"/></svg>".to_vec(),
                "data URI",
            ),
            (
                b"<svg><image href=\"data:image/png\"/></svg>".to_vec(),
                "data URI",
            ),
            (
                b"<svg><rect fill=\"url(data:image/svg+xml;base64,PHN2Zz4=)\"/></svg>".to_vec(),
                "data URI",
            ),
            (
                b"<svg><rect fill=\"url(data:text/plain,hello)\"/></svg>".to_vec(),
                "data URI",
            ),
            (b"\xff\xfe<svg/>".to_vec(), "UTF-8"),
            (
                b"<svg><image href=\"data:image/png,AAAA\"/></svg>".to_vec(),
                "base64",
            ),
            (
                b"<svg><image href=\"data:image/png;base64,!!!!\"/></svg>".to_vec(),
                "base64",
            ),
            (
                b"<svg><image href=\"data:image/png;base64,AAA\"/></svg>".to_vec(),
                "base64",
            ),
            (
                b"<svg><image href=\"data:image/png;base64,%89PNG\"/></svg>".to_vec(),
                "base64",
            ),
            (
                format!("<svg><image href=\"data:image/png;base64,{}\"/></svg>", base64_encode(b"AAAA")).into_bytes(),
                "unsupported",
            ),
            (
                format!("<svg><image href=\"{}\"/></svg>", data_uri("image/png", &PNG_MAGIC)).into_bytes(),
                "unparsable",
            ),
            (
                format!("<svg><image href=\"{}\"/></svg>", data_uri("image/png", &png_header(0, 1))).into_bytes(),
                "unparsable",
            ),
            (
                format!("<svg><image href=\"{}\"/></svg>", data_uri("image/jpeg", &png_header(1, 1))).into_bytes(),
                "does not match",
            ),
            (
                format!("<svg><image href=\"{huge_png_uri}\"/></svg>").into_bytes(),
                "4096",
            ),
            (
                format!("<svg><image href=\"{three_k}\"/><image href=\"{three_k}\"/></svg>")
                    .into_bytes(),
                "16000000",
            ),
        ];
        for (bad, needle) in bad {
            let err = svg_prescan(&bad).unwrap_err();
            assert!(
                err.to_ascii_lowercase().contains(&needle.to_ascii_lowercase()),
                "for {needle:?} got {err:?}"
            );
        }
    }

    #[test]
    fn svg_embedded_raster_dimension_parsers() {
        // PNG IHDR
        assert_eq!(png_dimensions(&png_header(3, 4)), Some((3, 4)));
        assert_eq!(png_dimensions(TINY_PNG), Some((1, 1)));
        assert_eq!(png_dimensions(&png_header(0, 4)), None);
        assert_eq!(png_dimensions(&png_header(3, 0)), None);
        assert_eq!(png_dimensions(&png_header(3, 4)[..23]), None);
        let mut bad_ihdr = png_header(3, 4);
        bad_ihdr[12..16].copy_from_slice(b"IDAT");
        assert_eq!(png_dimensions(&bad_ihdr), None);

        // GIF
        assert_eq!(gif_dimensions(&gif_header(2, 3)), Some((2, 3)));
        assert_eq!(gif_dimensions(&gif_header(0, 3)), None);
        assert_eq!(gif_dimensions(&gif_header(2, 0)), None);
        assert_eq!(gif_dimensions(&gif_header(2, 3)[..9]), None);
        let mut gif87 = gif_header(7, 8);
        gif87[..6].copy_from_slice(b"GIF87a");
        assert_eq!(gif_dimensions(&gif87), Some((7, 8)));

        // BMP DIB (INFOHEADER and COREHEADER, negative top-down height)
        assert_eq!(bmp_dimensions(&bmp_header(5, 6, 40)), Some((5, 6)));
        assert_eq!(bmp_dimensions(&bmp_header(5, -6, 40)), Some((5, 6)));
        assert_eq!(bmp_dimensions(&bmp_header(5, 6, 12)), Some((5, 6)));
        assert_eq!(bmp_dimensions(&bmp_header(0, 6, 40)), None);
        assert_eq!(bmp_dimensions(&bmp_header(5, 0, 40)), None);
        assert_eq!(bmp_dimensions(&bmp_header(5, 6, 40)[..53]), None);
        assert_eq!(bmp_dimensions(&bmp_header(5, 6, 8)), None);

        // JPEG SOF marker scan (with an APP0 segment before SOF0)
        let mut jpeg_app0 = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x04, 0x00, 0x00];
        jpeg_app0.extend_from_slice(&jpeg_header(4, 5)[2..]);
        assert_eq!(jpeg_dimensions(&jpeg_app0), Some((4, 5)));
        assert_eq!(jpeg_dimensions(&jpeg_header(4, 5)), Some((4, 5)));
        assert_eq!(jpeg_dimensions(&jpeg_header(0, 5)), None);
        assert_eq!(jpeg_dimensions(&jpeg_header(4, 5)[..10]), None);
        assert_eq!(jpeg_dimensions(&[0xFF, 0xD8, 0xFF, 0xD9]), None);
        assert_eq!(jpeg_dimensions(&[0xFF, 0xD8, 0xFF, 0xDA, 0x00, 0x02]), None);

        // WebP VP8 / VP8L / VP8X
        assert_eq!(webp_dimensions(&webp_vp8_header(6, 7)), Some((6, 7)));
        assert_eq!(webp_dimensions(&webp_vp8l_header(8, 9)), Some((8, 9)));
        assert_eq!(webp_dimensions(&webp_vp8x_header(10, 11)), Some((10, 11)));
        assert_eq!(webp_dimensions(&webp_vp8_header(0, 7)), None);
        assert_eq!(webp_dimensions(&webp_vp8x_header(10, 11)[..29]), None);
        let mut bad_vp8l = webp_vp8l_header(8, 9);
        bad_vp8l[20] = 0x00;
        assert_eq!(webp_dimensions(&bad_vp8l), None);

        // TIFF IFD SHORT/LONG values and big-endian byte order
        assert_eq!(tiff_dimensions(&tiff_header(11, 12)), Some((11, 12)));
        let mut tiff_short = Vec::new();
        tiff_short.extend_from_slice(b"II");
        tiff_short.extend_from_slice(&42u16.to_le_bytes());
        tiff_short.extend_from_slice(&8u32.to_le_bytes());
        tiff_short.extend_from_slice(&2u16.to_le_bytes());
        for (tag, value) in [(256u16, 4u16), (257u16, 5u16)] {
            tiff_short.extend_from_slice(&tag.to_le_bytes());
            tiff_short.extend_from_slice(&3u16.to_le_bytes());
            tiff_short.extend_from_slice(&1u32.to_le_bytes());
            tiff_short.extend_from_slice(&value.to_le_bytes());
            tiff_short.extend_from_slice(&[0, 0]);
        }
        tiff_short.extend_from_slice(&0u32.to_le_bytes());
        assert_eq!(tiff_dimensions(&tiff_short), Some((4, 5)));
        let mut tiff_be = Vec::new();
        tiff_be.extend_from_slice(b"MM");
        tiff_be.extend_from_slice(&42u16.to_be_bytes());
        tiff_be.extend_from_slice(&8u32.to_be_bytes());
        tiff_be.extend_from_slice(&2u16.to_be_bytes());
        for (tag, value) in [(256u16, 13u32), (257u16, 14u32)] {
            tiff_be.extend_from_slice(&tag.to_be_bytes());
            tiff_be.extend_from_slice(&4u16.to_be_bytes());
            tiff_be.extend_from_slice(&1u32.to_be_bytes());
            tiff_be.extend_from_slice(&value.to_be_bytes());
        }
        tiff_be.extend_from_slice(&0u32.to_be_bytes());
        assert_eq!(tiff_dimensions(&tiff_be), Some((13, 14)));
        assert_eq!(tiff_dimensions(&tiff_header(0, 12)), None);
        assert_eq!(tiff_dimensions(&tiff_header(11, 12)[..30]), None);
        let mut tiff_bad_offset = tiff_header(11, 12);
        tiff_bad_offset[4..8].copy_from_slice(&4u32.to_le_bytes());
        assert_eq!(tiff_dimensions(&tiff_bad_offset), None);
        let mut tiff_missing_height = tiff_header(11, 12);
        tiff_missing_height[10 + 12..10 + 14].copy_from_slice(&999u16.to_le_bytes());
        assert_eq!(tiff_dimensions(&tiff_missing_height), None);
    }

    #[test]
    fn svg_base64_decoder_handles_whitespace_and_caps() {
        assert_eq!(decode_svg_base64("TWFu", 16).unwrap(), b"Man");
        assert_eq!(decode_svg_base64("TW F\n u\t", 16).unwrap(), b"Man");
        assert_eq!(decode_svg_base64("TQ==", 16).unwrap(), b"M");
        assert_eq!(decode_svg_base64("TWE=", 16).unwrap(), b"Ma");
        assert!(decode_svg_base64("AAAA", 2).unwrap_err().contains("size limit"));
        for bad in ["A", "AAA", "AA=A", "A===", "====", "!!!!", "TWFu="] {
            assert!(
                decode_svg_base64(bad, 16).is_err(),
                "base64 {bad:?} should be rejected"
            );
        }
    }

    #[test]
    fn svg_intrinsic_dimensions_parser() {
        let parse = |svg: &str| svg_intrinsic_dimensions(svg.as_bytes());
        assert_eq!(parse("<svg width=\"10\" height=\"20\"/>"), Some((10, 20)));
        assert_eq!(parse("<svg width=\"10px\" height=\"20px\"/>"), Some((10, 20)));
        assert_eq!(parse("<svg WIDTH=\"10\" HEIGHT=\"20\"/>"), Some((10, 20)));
        // 96dpi unit conversions; fractional results round up like resvg output.
        assert_eq!(parse("<svg width=\"10pt\" height=\"20pt\"/>"), Some((14, 27)));
        assert_eq!(parse("<svg width=\"1in\" height=\"2pc\"/>"), Some((96, 32)));
        assert_eq!(parse("<svg width=\"2.54cm\" height=\"25.4mm\"/>"), Some((96, 96)));
        assert_eq!(parse("<svg width=\"10.5\" height=\"20.5\"/>"), Some((11, 21)));
        // XML declaration/comments/BOM before the root are skipped.
        assert_eq!(
            parse("\u{feff}<?xml version=\"1.0\"?><!-- c --><svg width=\"3\" height=\"4\"/>"),
            Some((3, 4))
        );
        // Huge dimensions parse; resvg invocation caps them separately.
        assert_eq!(parse("<svg width=\"8000\" height=\"4000\"/>"), Some((8000, 4000)));
        assert_eq!(parse("<svg width=\"20000\" height=\"10\"/>"), Some((20000, 10)));
        // Percent, absent, font-relative, unsupported, and viewBox-only sizing
        // return None so resvg renders at its native size and Meta uses the
        // actual output dimensions (matching usvg's own sizing rules).
        for native in [
            "<svg viewBox=\"0 0 40 30\"/>",
            "<svg viewBox=\"-10,-20,40,30\"/>",
            "<svg width=\"100%\" height=\"100%\" viewBox=\"0 0 40 30\"/>",
            "<svg width=\"50%\" height=\"50%\" viewBox=\"0 0 40 30\"/>",
            "<svg width=\"100%\" height=\"20\" viewBox=\"0 0 40 30\"/>",
            "<svg width=\"20\" viewBox=\"0 0 40 30\"/>",
            "<svg width=\"10em\" height=\"20em\"/>",
            "<svg width=\"10rem\" height=\"20rem\"/>",
            "<svg width=\"4Q\" height=\"100Q\"/>",
            "<svg width=\"10\" height=\"20em\"/>",
        ] {
            assert_eq!(parse(native), None, "expected native sizing for {native}");
        }

        for bad in [
            "<html width=\"10\" height=\"20\"/>",
            "<svg width=\"10ex\" height=\"20\"/>",
            "<svg width=\"abc\" height=\"20\"/>",
            "<svg width=\"-10\" height=\"20\"/>",
            "<svg width=\"0\" height=\"20\"/>",
            "<svg width=\"10\" height=\"0\"/>",
            "<svg width=\"10\"/>",
            "<svg width=\"100%\" height=\"100%\"/>",
            "<svg width=\"100%\" height=\"20\"/>",
            "<svg viewBox=\"0 0 0 30\"/>",
            "<svg viewBox=\"0 0 40\"/>",
            "<svg viewBox=\"0 0 -40 30\"/>",
            "<svg width=\"10ex\" height=\"20\"/>",
            "<svg width=\"10\" height=\"20\"",
            "<svg/>",
        ] {
            assert_eq!(parse(bad), None, "expected None for {bad}");
        }
    }

    #[test]
    fn resvg_size_flags_never_upscale_small_svgs() {
        assert_eq!(resvg_size_args(Some((10, 20))), Vec::<String>::new());
        assert_eq!(resvg_size_args(Some((4096, 4096))), Vec::<String>::new());
        assert_eq!(resvg_size_args(Some((8000, 4000))), vec!["-w", "4096"]);
        assert_eq!(resvg_size_args(Some((4000, 8000))), vec!["-h", "4096"]);
        assert_eq!(resvg_size_args(Some((8000, 8000))), vec!["-w", "4096"]);
        assert_eq!(resvg_size_args(Some((4097, 1))), vec!["-w", "4096"]);
        assert_eq!(resvg_size_args(Some((1, 4097))), vec!["-h", "4096"]);
        // Unknown intrinsic size must never force a size (which would upscale);
        // run resvg at native size under the output and memory caps.
        assert_eq!(resvg_size_args(None), Vec::<String>::new());
    }

    #[test]
    fn resvg_invocation_sizes_intrinsic_and_unknown_svgs() {
        let dir = temp_dir("resvg-size");
        let args_file = dir.join("args");
        // Generate a 10x20 PNG so small SVG conversion matches intrinsic dims.
        let small_png_path = dir.join("small.png");
        image::save_buffer(
            &small_png_path,
            &vec![255u8; 10 * 20 * 3],
            10,
            20,
            image::ColorType::Rgb8,
        )
        .unwrap();
        let small_png = fs::read(&small_png_path).unwrap();
        let script = format!(
            "printf '%s\\n' \"$*\" > {args}\n\
             case \"$*\" in\n\
               *\"-w\"*|*\"-h\"*) {tiny} ;;\n\
               *) {small} ;;\n\
             esac\n",
            args = quote(args_file.to_str().unwrap()),
            tiny = shell_printf_bytes(TINY_PNG),
            small = shell_printf_bytes(&small_png),
        );
        let resvg = write_script(&dir, "resvg", &script);
        let mut cfg = base_config();
        cfg.resvg = Some(resvg);

        let recorded = || fs::read_to_string(&args_file).unwrap_or_default();
        let small_svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"10\" height=\"20\"><rect width=\"10\" height=\"20\" fill=\"red\"/></svg>";
        let png = convert_to_png(Kind::Svg, small_svg, &cfg).unwrap();
        assert_eq!(png, small_png);
        let logged = recorded();
        assert!(logged.contains("--skip-system-fonts"), "{logged}");
        assert!(logged.contains("--resources-dir"), "{logged}");
        assert!(!logged.contains(" -w "), "small SVG must not pass -w: {logged}");
        assert!(!logged.contains(" -h "), "small SVG must not pass -h: {logged}");
        assert!(logged.ends_with("- -c\n"), "{logged}");
        let prepared = decode_image(small_svg, small_svg.len(), &cfg).unwrap();
        assert_eq!(prepared.meta.format, "svg");
        assert_eq!((prepared.meta.width, prepared.meta.height), (10, 20));
        assert_eq!(
            (prepared.frames[0].width, prepared.frames[0].height),
            (10, 20)
        );

        let viewbox_svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 10 20\"><rect width=\"10\" height=\"20\" fill=\"red\"/></svg>";
        convert_to_png(Kind::Svg, viewbox_svg, &cfg).unwrap();
        let logged = recorded();
        assert!(!logged.contains(" -w "), "viewBox-only small SVG: {logged}");
        assert!(!logged.contains(" -h "), "viewBox-only small SVG: {logged}");

        let wide_svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"8000\" height=\"4000\"/>";
        convert_to_png(Kind::Svg, wide_svg, &cfg).unwrap();
        let logged = recorded();
        assert!(logged.contains(" -w 4096 "), "{logged}");
        assert!(!logged.contains(" -h "), "{logged}");
        let prepared = decode_image(wide_svg, wide_svg.len(), &cfg).unwrap();
        assert_eq!((prepared.meta.width, prepared.meta.height), (8000, 4000));

        let tall_svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"4000\" height=\"8000\"/>";
        convert_to_png(Kind::Svg, tall_svg, &cfg).unwrap();
        let logged = recorded();
        assert!(logged.contains(" -h 4096 "), "{logged}");
        assert!(!logged.contains(" -w "), "{logged}");
        let prepared = decode_image(tall_svg, tall_svg.len(), &cfg).unwrap();
        assert_eq!((prepared.meta.width, prepared.meta.height), (4000, 8000));

        let no_dims_svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>";
        convert_to_png(Kind::Svg, no_dims_svg, &cfg).unwrap();
        let logged = recorded();
        assert!(
            !logged.contains(" -w ") && !logged.contains(" -h "),
            "unknown-intrinsic SVG must not pass -w/-h: {logged}"
        );
        let prepared = decode_image(no_dims_svg, no_dims_svg.len(), &cfg).unwrap();
        // Unknown intrinsic size keeps the decoded native output dimensions.
        assert_eq!((prepared.meta.width, prepared.meta.height), (10, 20));
        assert_eq!(
            (prepared.frames[0].width, prepared.frames[0].height),
            (10, 20)
        );

        let em_svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"10em\" height=\"20em\"/>";
        convert_to_png(Kind::Svg, em_svg, &cfg).unwrap();
        let logged = recorded();
        assert!(
            !logged.contains(" -w ") && !logged.contains(" -h "),
            "font-relative SVG uses native sizing; must not pass -w/-h: {logged}"
        );
        let prepared = decode_image(em_svg, em_svg.len(), &cfg).unwrap();
        // Unknown intrinsic size keeps the decoded native output dimensions.
        assert_eq!((prepared.meta.width, prepared.meta.height), (10, 20));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sips_parser_and_resize_decision_never_upscale() {
        assert_eq!(
            parse_sips_dimensions(
                "/private/tmp/input.heic\n  pixelWidth: 4032\n  pixelHeight: 3024\n"
            ),
            Some((4032, 3024))
        );
        assert_eq!(
            parse_sips_dimensions("pixelWidth: 10\npixelHeight: 20\n"),
            Some((10, 20))
        );
        assert_eq!(parse_sips_dimensions("pixelWidth: 10"), None);
        assert_eq!(parse_sips_dimensions("pixelHeight: 20"), None);
        assert_eq!(parse_sips_dimensions("pixelWidth: 0\npixelHeight: 20"), None);
        assert_eq!(parse_sips_dimensions("pixelWidth: -1\npixelHeight: 20"), None);
        assert_eq!(parse_sips_dimensions("pixelWidth: 10.5\npixelHeight: 20"), None);
        assert_eq!(parse_sips_dimensions("pixelWidth: abc\npixelHeight: 20"), None);
        assert_eq!(parse_sips_dimensions(""), None);

        assert_eq!(sips_resize_decision((10, 20)), SipsResize::Native);
        assert_eq!(sips_resize_decision((4096, 4096)), SipsResize::Native);
        assert_eq!(sips_resize_decision((4097, 1)), SipsResize::CapMaxSide);
        assert_eq!(sips_resize_decision((1, 4097)), SipsResize::CapMaxSide);
        assert_eq!(sips_resize_decision((8000, 4000)), SipsResize::CapMaxSide);
    }

    #[test]
    fn svg_routing_skips_sips_and_runs_prescan_before_resvg() {
        let dir = temp_dir("sips-svg");
        let sips_marker = dir.join("sips-ran");
        let resvg_marker = dir.join("resvg-ran");
        let sips = write_script(
            &dir,
            "sips",
            &format!(
                "echo x > {}\n{}",
                quote(sips_marker.to_str().unwrap()),
                shell_printf_bytes(TINY_PNG)
            ),
        );
        let resvg = write_script(
            &dir,
            "resvg",
            &format!(
                "echo x > {}\n{}",
                quote(resvg_marker.to_str().unwrap()),
                shell_printf_bytes(TINY_PNG)
            ),
        );
        let mut cfg = base_config();
        cfg.sips = Some(sips);
        cfg.resvg = Some(resvg);

        for bad in [
            b"<!DOCTYPE svg [<!ENTITY xxe SYSTEM \"file:///etc/passwd\">]><svg width=\"10\" height=\"10\"/>".as_slice(),
            b"<svg width=\"10\" height=\"10\"><image href=\"http://example.com/x.svg\"/></svg>".as_slice(),
            b"<svg width=\"10\" height=\"10\"><image href=\"data:image/svg+xml;base64,PHN2Zz4=\"/></svg>".as_slice(),
        ] {
            assert!(convert_to_png(Kind::Svg, bad, &cfg).is_err());
            assert!(!sips_marker.exists(), "sips must never receive SVG");
            assert!(!resvg_marker.exists(), "resvg must not run before prescan passes");
            let _ = fs::remove_file(&sips_marker);
            let _ = fs::remove_file(&resvg_marker);
        }

        let ok = b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"10\" height=\"10\"/>";
        let png = convert_to_png(Kind::Svg, ok, &cfg).unwrap();
        assert_eq!(png, TINY_PNG);
        assert!(!sips_marker.exists(), "sips must never receive SVG");
        assert!(resvg_marker.exists(), "resvg should render valid SVG");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn binary_resolution_requires_absolute_executables_and_skips_relative_path_entries() {
        use std::ffi::OsStr;
        use std::path::Component;

        fn relative_path(from: &Path, to: &Path) -> PathBuf {
            let from = fs::canonicalize(from).unwrap();
            let to = fs::canonicalize(to).unwrap();
            let f: Vec<Component<'_>> = from.components().collect();
            let t: Vec<Component<'_>> = to.components().collect();
            let mut common = 0;
            while common < f.len() && common < t.len() && f[common] == t[common] {
                common += 1;
            }
            let mut out = PathBuf::new();
            for _ in common..f.len() {
                out.push("..");
            }
            for component in &t[common..] {
                out.push(component.as_os_str());
            }
            if out.as_os_str().is_empty() {
                out.push(".");
            }
            out
        }

        let dir = temp_dir("resolve");
        let tool = write_script(&dir, "tool", "exit 0\n");
        let canonical = fs::canonicalize(&tool).unwrap();

        // absolute_executable rejects relative paths (never joins cwd).
        assert!(absolute_executable(Path::new("tool")).is_none());
        assert!(absolute_executable(Path::new("./tool")).is_none());
        assert_eq!(absolute_executable(&tool), Some(canonical.clone()));

        // Relative env override values fail closed, even when PATH has the tool.
        assert!(resolve_binary_with(
            Some(OsStr::new("tool")),
            OsStr::new("tool"),
            Some(dir.as_os_str()),
            &[]
        )
        .is_none());
        assert!(resolve_binary_with(
            Some(OsStr::new("./tool")),
            OsStr::new("tool"),
            Some(dir.as_os_str()),
            &[]
        )
        .is_none());

        // Absolute nonexistent/non-executable env overrides fail closed without
        // falling back to PATH/default dirs.
        assert!(resolve_binary_with(
            Some(OsStr::new("/nonexistent/tool")),
            OsStr::new("tool"),
            Some(dir.as_os_str()),
            &[]
        )
        .is_none());
        let non_exec = dir.join("non-exec");
        fs::write(&non_exec, b"#!/bin/sh\nexit 0\n").unwrap();
        assert!(absolute_executable(&non_exec).is_none());
        assert!(resolve_binary_with(
            Some(non_exec.as_os_str()),
            OsStr::new("tool"),
            Some(dir.as_os_str()),
            &[]
        )
        .is_none());

        // Absolute env override is accepted.
        assert_eq!(
            resolve_binary_with(Some(tool.as_os_str()), OsStr::new("tool"), None, &[]),
            Some(canonical.clone())
        );

        // Relative and empty PATH entries are skipped; absolute PATH entries work.
        let cwd = std::env::current_dir().unwrap();
        let rel_dir = relative_path(&cwd, &dir);
        assert!(!rel_dir.is_absolute());
        assert!(rel_dir.to_str().is_some());
        assert!(resolve_binary_with(
            None,
            OsStr::new("tool"),
            Some(rel_dir.as_os_str()),
            &[]
        )
        .is_none());
        let empty_and_rel = format!(
            "::{}",
            rel_dir.to_str().unwrap()
        );
        assert!(search_binary(
            OsStr::new("tool"),
            Some(OsStr::new(&empty_and_rel)),
            &[]
        )
        .is_none());
        assert_eq!(
            resolve_binary_with(None, OsStr::new("tool"), Some(dir.as_os_str()), &[]),
            Some(canonical.clone())
        );
        // Default dirs are also only searched when absolute.
        let rel_str = rel_dir.to_str().unwrap().to_owned();
        assert!(search_binary(OsStr::new("tool"), None, &[rel_str.as_str()]).is_none());
        let abs_str = dir.to_str().unwrap().to_owned();
        assert_eq!(
            search_binary(OsStr::new("tool"), None, &[abs_str.as_str()]),
            Some(canonical.clone())
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn embedded_policy_xml_allows_only_needed_coders_and_escapes_tmp() {
        let policy = magick_policy(Path::new("/tmp/a&b<c>"));
        assert!(policy.contains("value=\"/tmp/a&amp;b&lt;c&gt;\""));
        assert!(policy.contains(r#"<policy domain="coder" rights="none" pattern="*"/>"#));
        let allow_line = policy
            .lines()
            .find(|line| line.contains("rights=\"read|write\""))
            .unwrap();
        for coder in ["PNG", "JPEG", "GIF", "WEBP", "TIFF", "HEIC", "AVIF", "BMP", "JXL", "INFO", "RGBA"] {
            assert!(allow_line.contains(coder), "missing {coder} in {allow_line}");
        }
        // SVG/PDF/PS/EPS/MVG/MSL/TEXT/LABEL/CACHE/EPHEMERAL/THUMBNAIL/FILE/URL
        // must not be in the allow list.
        for denied in ["SVG", "PDF", "PS", "EPS", "MVG", "MSL", "TEXT", "LABEL", "CACHE", "EPHEMERAL", "THUMBNAIL", "FILE", "URL", "HTTPS", "HTTP"] {
            assert!(!allow_line.contains(&format!(",{denied},")) && !allow_line.contains(&format!("{{{denied},")), "unexpectedly allowed {denied}");
        }
        for needle in [
            "domain=\"delegate\" rights=\"none\" pattern=\"*\"",
            "domain=\"filter\" rights=\"none\" pattern=\"*\"",
            "domain=\"module\" rights=\"none\" pattern=\"{MSL,URL,VIDEO}\"",
            "domain=\"path\" rights=\"none\" pattern=\"@*\"",
            "domain=\"path\" rights=\"none\" pattern=\"|*\"",
            "name=\"width\" value=\"12000\"",
            "name=\"height\" value=\"12000\"",
            "name=\"memory\" value=\"256MiB\"",
            "name=\"map\" value=\"512MiB\"",
            "name=\"disk\" value=\"1GiB\"",
            "name=\"thread\" value=\"1\"",
            "name=\"time\" value=\"10\"",
            "name=\"list-length\" value=\"4\"",
            "name=\"filename:literal\" value=\"true\"",
            "name=\"svg\" rights=\"none\" pattern=\"external-references\"",
        ] {
            assert!(policy.contains(needle), "policy missing {needle}");
        }
        let deny_coder_line = policy
            .lines()
            .find(|line| line.contains("SVG,MSVG,RSVG"))
            .unwrap();
        for denied in ["SVG", "PDF", "PS", "EPS", "MVG", "MSL", "TEXT", "LABEL", "CACHE", "EPHEMERAL", "THUMBNAIL", "FILE", "URL"] {
            assert!(deny_coder_line.contains(denied), "deny line missing {denied}");
        }
    }

    #[test]
    fn private_temp_is_0700_and_cleaned_on_drop() {
        let temp = PrivateTemp::new("test").unwrap();
        let path = temp.path.clone();
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
        let sub = temp.dir("sub").unwrap();
        assert_eq!(fs::metadata(&sub).unwrap().permissions().mode() & 0o777, 0o700);
        write_private(&sub.join("f"), b"x", 0o600).unwrap();
        assert_eq!(fs::metadata(sub.join("f")).unwrap().permissions().mode() & 0o777, 0o600);
        drop(temp);
        assert!(!path.exists());
    }

    #[test]
    fn magick_rejects_bad_identify_summaries_and_caps() {
        let dir = temp_dir("magick-identify");
        let cfg = |script: &str| {
            let bin = write_script(&dir, "magick", script);
            let mut cfg = base_config();
            cfg.magick = Some(bin);
            cfg.timeout = Duration::from_secs(30);
            cfg
        };
        let fake_bytes = b"\0\0\0\x18ftypheic\0\0\0\0heicmif1";

        let c = cfg("printf 'HEIC 32 24 2\\n'\n");
        let err = convert_to_png(Kind::Heic, fake_bytes, &c).unwrap_err();
        assert!(err.contains("2 frames"), "{err}");

        let c = cfg("printf 'HEIC 13000 24 1\\n'\n");
        let err = convert_to_png(Kind::Heic, fake_bytes, &c).unwrap_err();
        assert!(err.contains("13000") && err.to_lowercase().contains("limit"), "{err}");

        let c = cfg("printf 'HEIC 9000 9000 1\\n'\n");
        let err = convert_to_png(Kind::Heic, fake_bytes, &c).unwrap_err();
        assert!(err.contains("MP"), "{err}");

        let c = cfg("printf 'garbage\\n'\n");
        let err = convert_to_png(Kind::Heic, fake_bytes, &c).unwrap_err();
        assert!(err.contains("unexpected summary"), "{err}");

        let c = cfg("printf 'HEIC 32 24 1\\nHEIC 32 24 1\\n'\n");
        let err = convert_to_png(Kind::Heic, fake_bytes, &c).unwrap_err();
        assert!(err.contains("multi-image"), "{err}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn magick_success_outputs_verified_png() {
        let dir = temp_dir("magick-ok");
        let script = format!(
            "if [ \"$1\" = identify ]; then printf 'HEIC 1 1 1\\n'; exit 0; fi\n{}",
            shell_printf_bytes(TINY_PNG)
        );
        let bin = write_script(&dir, "magick", &script);
        let mut cfg = base_config();
        cfg.magick = Some(bin);
        let fake_bytes = b"\0\0\0\x18ftypheic\0\0\0\0heicmif1";
        let png = convert_to_png(Kind::Heic, fake_bytes, &cfg).unwrap();
        assert_eq!(png, TINY_PNG);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn magick_env_is_cleared_and_policy_is_present() {
        let dir = temp_dir("magick-env");
        let script = format!(
            "if [ \"$1\" = identify ]; then printf 'HEIC 1 1 1\\n'; exit 0; fi\n\
             echo \"ARGS:$*\" >&2\n\
             echo \"HOME:$HOME\" >&2\n\
             echo \"TMPDIR:$TMPDIR\" >&2\n\
             echo \"CONFIG:$MAGICK_CONFIGURE_PATH\" >&2\n\
             echo \"TEMPPATH:$MAGICK_TEMPORARY_PATH\" >&2\n\
             echo \"LC:$LC_ALL\" >&2\n\
             echo \"PATH:${{PATH-<unset>}}\" >&2\n\
             if [ -f \"$MAGICK_CONFIGURE_PATH/policy.xml\" ]; then echo POLICY:yes >&2; else echo POLICY:no >&2; fi\n\
             exit 9\n"
        );
        let bin = write_script(&dir, "magick", &script);
        let mut cfg = base_config();
        cfg.magick = Some(bin.clone());
        cfg.timeout = Duration::from_secs(30);
        let fake_bytes = b"\0\0\0\x18ftypheic\0\0\0\0heicmif1";
        let err = convert_to_png(Kind::Heic, fake_bytes, &cfg).unwrap_err();
        assert!(err.contains("exit 9"), "{err}");
        assert!(err.contains("POLICY:yes"), "{err}");
        assert!(err.contains("LC:C"), "{err}");
        // A plain /bin/sh wrapper may inject a default PATH; what matters is
        // that env_clear removed the caller's environment (private HOME,
        // private temp dirs, LC_ALL=C, and no inherited variables).
        assert!(err.contains("CONFIG:") && err.contains("TEMPPATH:"));
        let field = |name: &str| -> String {
            let prefix = format!("{name}:");
            err.lines()
                .find_map(|line| line.find(&prefix).map(|pos| line[pos + prefix.len()..].trim()))
                .unwrap_or_else(|| panic!("missing {name} in {err}"))
                .to_owned()
        };
        let config = field("CONFIG");
        let temppath = field("TEMPPATH");
        let home = field("HOME");
        let tmpdir = field("TMPDIR");
        // The private home can sit under TMPDIR, which lives under the CI
        // runner's HOME. Compare the whole value instead of a substring.
        assert_ne!(home, std::env::var("HOME").unwrap_or_default());
        assert!(config.ends_with("/cfg"), "{config}");
        assert!(temppath.ends_with("/tmp"), "{temppath}");
        assert!(home.ends_with("/home"), "{home}");
        assert_eq!(tmpdir, temppath, "TMPDIR and MAGICK_TEMPORARY_PATH share the private tmp dir");
        let root = Path::new(&config).parent().unwrap();
        assert_eq!(Path::new(&temppath).parent().unwrap(), root);
        assert_eq!(Path::new(&home).parent().unwrap(), root);
        assert_eq!(Path::new(&tmpdir).parent().unwrap(), root);
        // The private temp dirs are removed after failure.
        assert!(!root.exists(), "temp dir leaked: {}", root.display());
        // User path and binary path are never passed as arguments; input is
        // copied to the safe private name "input".
        let args = field("ARGS");
        assert!(args.contains("/input"), "{args}");
        let bin_dir = bin.parent().unwrap().to_string_lossy().to_string();
        let bin_parent = Path::new(&bin_dir).file_name().unwrap().to_string_lossy().to_string();
        assert!(!args.contains(&bin_parent), "script path leaked into args: {args}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn magick_timeout_kills_hung_process() {
        let dir = temp_dir("magick-timeout");
        let script = "if [ \"$1\" = identify ]; then printf 'HEIC 1 1 1\\n'; exit 0; fi\nwhile :; do :; done\n";
        let bin = write_script(&dir, "magick", script);
        let mut cfg = base_config();
        cfg.magick = Some(bin);
        cfg.timeout = Duration::from_millis(150);
        let started = std::time::Instant::now();
        let err = convert_to_png(
            Kind::Heic,
            b"\0\0\0\x18ftypheic\0\0\0\0heicmif1",
            &cfg,
        )
        .unwrap_err();
        let elapsed = started.elapsed();
        assert!(err.contains("timed out"), "{err}");
        assert!(elapsed < Duration::from_secs(10), "elapsed {elapsed:?}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn magick_stdout_cap_is_enforced_and_overflows_fail() {
        let dir = temp_dir("magick-cap");
        let script = "if [ \"$1\" = identify ]; then printf 'HEIC 1 1 1\\n'; exit 0; fi\nwhile :; do printf 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA'; done\n";
        let bin = write_script(&dir, "magick", script);
        let mut cfg = base_config();
        cfg.magick = Some(bin);
        cfg.timeout = Duration::from_secs(30);
        cfg.stdout_cap = 512;
        let err = convert_to_png(
            Kind::Heic,
            b"\0\0\0\x18ftypheic\0\0\0\0heicmif1",
            &cfg,
        )
        .unwrap_err();
        assert!(err.contains("512 byte limit"), "{err}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn magick_rejects_non_png_stdout() {
        let dir = temp_dir("magick-nonpng");
        let script = "if [ \"$1\" = identify ]; then printf 'HEIC 1 1 1\\n'; exit 0; fi\nprintf 'not a png'\n";
        let bin = write_script(&dir, "magick", script);
        let mut cfg = base_config();
        cfg.magick = Some(bin);
        let err = convert_to_png(
            Kind::Heic,
            b"\0\0\0\x18ftypheic\0\0\0\0heicmif1",
            &cfg,
        )
        .unwrap_err();
        assert!(err.contains("did not produce a PNG"), "{err}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn converters_fall_back_in_order_and_report_aggregate_errors() {
        let dir = temp_dir("converters");
        let fail_magick = write_script(
            &dir,
            "magick-fail",
            "if [ \"$1\" = identify ]; then printf 'HEIC 1 1 1\\n'; exit 0; fi\necho magick-boom >&2\nexit 4\n",
        );
        let ok_heif = write_script(
            &dir,
            "heif-ok",
            &format!(
                "if [ -z \"$2\" ]; then echo missing-output >&2; exit 2; fi\n{} > \"$2\"\n",
                shell_printf_bytes(TINY_PNG).trim_end_matches('\n')
            ),
        );
        let ok_resvg = write_script(
            &dir,
            "resvg-ok",
            &shell_printf_bytes(TINY_PNG),
        );
        // Kept for symmetry with the resvg failure path below.
        let _ = ok_resvg;
        let fail_resvg = write_script(
            &dir,
            "resvg-fail",
            "echo resvg-boom >&2\nexit 6\n",
        );
        let marker = dir.join("magick-invoked");
        let marker_magick = write_script(
            &dir,
            "magick-marker",
            &format!(
                "echo x > {}\nexit 1\n",
                quote(marker.to_str().unwrap())
            ),
        );

        let fake_heic = b"\0\0\0\x18ftypheic\0\0\0\0heicmif1";
        let mut cfg = base_config();
        cfg.magick = Some(fail_magick.clone());
        cfg.heif_dec = Some(ok_heif.clone());
        let png = convert_to_png(Kind::Heic, fake_heic, &cfg).unwrap();
        assert_eq!(png, TINY_PNG);

        // Both fail -> aggregate error naming both tools.
        cfg.heif_dec = None;
        let err = convert_to_png(Kind::Heic, fake_heic, &cfg).unwrap_err();
        assert!(err.contains("magick-boom") && err.contains("cannot convert heic"), "{err}");

        // SVG never invokes magick, even when resvg fails.
        let mut svg_cfg = base_config();
        svg_cfg.magick = Some(marker_magick);
        svg_cfg.resvg = Some(fail_resvg);
        let err = convert_to_png(Kind::Svg, b"<svg/>", &svg_cfg).unwrap_err();
        assert!(err.contains("resvg-boom"), "{err}");
        assert!(!marker.exists(), "SVG conversion must not call magick");

        // SVG uses resvg when available and passes hardened flags.
        let args_file = dir.join("resvg-args");
        let ok_resvg_args = write_script(
            &dir,
            "resvg-args",
            &format!(
                "printf '%s\\n' \"$*\" > {}\n{}",
                quote(args_file.to_str().unwrap()),
                shell_printf_bytes(TINY_PNG)
            ),
        );
        let mut svg_cfg = base_config();
        svg_cfg.resvg = Some(ok_resvg_args);
        let png = convert_to_png(Kind::Svg, b"<svg/>", &svg_cfg).unwrap();
        assert_eq!(png, TINY_PNG);
        let logged = fs::read_to_string(&args_file).unwrap();
        assert!(logged.contains("--skip-system-fonts"), "{logged}");
        assert!(logged.contains("--resources-dir"), "{logged}");
        assert!(
            !logged.contains(" -w ") && !logged.contains(" -h "),
            "unknown-intrinsic SVG must not pass size flags: {logged}"
        );
        assert!(logged.ends_with(" - -c\n"), "{logged}");

        // Invalid SVG is rejected before resvg runs.
        let marker2 = dir.join("resvg-invoked");
        let marker_resvg = write_script(
            &dir,
            "resvg-marker",
            &format!(
                "echo x > {}\n{}",
                quote(marker2.to_str().unwrap()),
                shell_printf_bytes(TINY_PNG)
            ),
        );
        let mut svg_cfg = base_config();
        svg_cfg.resvg = Some(marker_resvg);
        let err = convert_to_png(Kind::Svg, b"<svg><script>x</script></svg>", &svg_cfg)
            .unwrap_err();
        assert!(err.contains("scripts"), "{err}");
        assert!(!marker2.exists(), "prescan must run before spawning resvg");

        // Missing converter error is clear.
        let cfg = base_config();
        let err = convert_to_png(Kind::Heic, fake_heic, &cfg).unwrap_err();
        assert!(err.contains("no converter available"), "{err}");
        let err = convert_to_png(Kind::Svg, b"<svg/>", &cfg).unwrap_err();
        assert!(err.contains("no converter available") && err.contains("REX_ANIX_RESVG"), "{err}");

        // avifdec fallback path.
        let ok_avif = write_script(
            &dir,
            "avif-ok",
            &format!(
                "{} > \"$5\"\n",
                shell_printf_bytes(TINY_PNG).trim_end_matches('\n')
            ),
        );
        // avif args: --jobs 1 --size-limit ... --dimension-limit ... --index 0 IN OUT
        // so output is $5? Positional counting: pairs use 10 positional args;
        // check with a robust script instead that finds the last arg.
        let ok_avif = {
            let _ = ok_avif;
            write_script(
                &dir,
                "avif-ok2",
                &format!(
                    "for last; do :; done\n{} > \"$last\"\n",
                    shell_printf_bytes(TINY_PNG).trim_end_matches('\n')
                ),
            )
        };
        let mut avif_cfg = base_config();
        avif_cfg.avif_dec = Some(ok_avif);
        let fake_avif = b"\0\0\0\x18ftypmif1\0\0\0\0avif";
        let png = convert_to_png(Kind::Avif, fake_avif, &avif_cfg).unwrap();
        assert_eq!(png, TINY_PNG);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn selftest_caches_and_fails_closed() {
        let dir = temp_dir("selftest");
        let marker = dir.join("marker");
        let grep_marker = quote(marker.to_str().unwrap());
        let good = write_script(
            &dir,
            "magick-good",
            &format!(
                "printf 'x\\n' >> {grep_marker}\n\
                 case \"$1\" in\n\
                   -list) printf 'Path: %s/policy.xml\\n' \"$MAGICK_CONFIGURE_PATH\"; exit 0 ;;\n\
                   -size) exit 1 ;;\n\
                 esac\n\
                 case \"$*\" in *svg:-*) exit 1 ;; esac\n\
                 {}",
                shell_printf_bytes(TINY_PNG)
            ),
        );
        ensure_policy_selftest(&good, Duration::from_secs(30), 1024 * 1024).unwrap();
        let count = fs::read_to_string(&marker).unwrap().lines().count();
        assert_eq!(count, 4, "list policy + allowed PNG + XC denied + SVG denied");
        ensure_policy_selftest(&good, Duration::from_secs(30), 1024 * 1024).unwrap();
        let count_again = fs::read_to_string(&marker).unwrap().lines().count();
        assert_eq!(count_again, 4, "selftest result must be cached");

        // Fake that succeeds at everything: fails at the policy-loaded proof.
        let no_path_marker = dir.join("no-path-marker");
        let no_path = write_script(
            &dir,
            "magick-no-path",
            &format!(
                "printf 'x\\n' >> {}\n{}",
                quote(no_path_marker.to_str().unwrap()),
                shell_printf_bytes(TINY_PNG)
            ),
        );
        let err =
            ensure_policy_selftest(&no_path, Duration::from_secs(30), 1024 * 1024).unwrap_err();
        assert_eq!(err, "policy.xml was not loaded");
        assert_eq!(
            fs::read_to_string(&no_path_marker).unwrap().lines().count(),
            1,
            "one failed selftest run"
        );
        // Failure is cached too.
        let err2 =
            ensure_policy_selftest(&no_path, Duration::from_secs(30), 1024 * 1024).unwrap_err();
        assert_eq!(err2, "policy.xml was not loaded");
        assert_eq!(
            fs::read_to_string(&no_path_marker).unwrap().lines().count(),
            1,
            "failed selftest must be cached"
        );

        // Policy path shown, but XC succeeds -> fail closed.
        let allow_xc = write_script(
            &dir,
            "magick-allow-xc",
            &format!(
                "case \"$1\" in\n\
                   -list) printf 'Path: %s/policy.xml\\n' \"$MAGICK_CONFIGURE_PATH\"; exit 0 ;;\n\
                 esac\n\
                 case \"$*\" in *svg:-*) exit 1 ;; esac\n\
                 {}",
                shell_printf_bytes(TINY_PNG)
            ),
        );
        let err = run_policy_selftest(&allow_xc, Duration::from_secs(30), 1024 * 1024)
            .unwrap_err();
        assert!(err.contains("XC"), "{err}");

        // Policy path shown and XC denied, but SVG succeeds -> fail closed.
        let allow_svg = write_script(
            &dir,
            "magick-allow-svg",
            &format!(
                "case \"$1\" in\n\
                   -list) printf 'Path: %s/policy.xml\\n' \"$MAGICK_CONFIGURE_PATH\"; exit 0 ;;\n\
                   -size) exit 1 ;;\n\
                 esac\n\
                 {}",
                shell_printf_bytes(TINY_PNG)
            ),
        );
        let err = run_policy_selftest(&allow_svg, Duration::from_secs(30), 1024 * 1024)
            .unwrap_err();
        assert!(err.contains("SVG"), "{err}");

        // A configured conversion calls the selftest and fails closed.
        let mut cfg = base_config();
        cfg.magick = Some(good.clone());
        cfg.policy_selftest = true;
        // Cached good result allows the fake identify/output path? Fake
        // script returns PNG for every non-svg call, so identify summary is
        // not valid -> conversion fails at identify, not selftest.
        let err = convert_to_png(
            Kind::Heic,
            b"\0\0\0\x18ftypheic\0\0\0\0heicmif1",
            &cfg,
        )
        .unwrap_err();
        assert!(!err.contains("policy self-test failed"), "{err}");

        let mut fail_cfg = base_config();
        fail_cfg.magick = Some(no_path.clone());
        fail_cfg.policy_selftest = true;
        let err = convert_to_png(
            Kind::Heic,
            b"\0\0\0\x18ftypheic\0\0\0\0heicmif1",
            &fail_cfg,
        )
        .unwrap_err();
        assert!(err.contains("policy self-test failed"), "{err}");
        assert!(err.contains("policy.xml was not loaded"), "{err}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn decode_image_routes_converter_formats_and_keeps_meta() {
        let dir = temp_dir("decode-convert");
        let svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"1\" height=\"1\"/>";
        // SVG never routes through magick; without resvg it fails clearly.
        let script = format!(
            "if [ \"$1\" = identify ]; then printf 'SVG 1 1 1\\n'; exit 0; fi\n{}",
            shell_printf_bytes(TINY_PNG)
        );
        let magick = write_script(&dir, "magick", &script);
        let mut svg_magick_cfg = base_config();
        svg_magick_cfg.magick = Some(magick);
        let err = decode_image(svg, svg.len(), &svg_magick_cfg).unwrap_err();
        assert!(err.contains("REX_ANIX_RESVG"), "{err}");

        let resvg_script = shell_printf_bytes(TINY_PNG);
        let resvg = write_script(&dir, "resvg", &resvg_script);
        let mut cfg = base_config();
        cfg.resvg = Some(resvg);
        let prepared = decode_image(svg, svg.len(), &cfg).unwrap();
        assert_eq!(prepared.meta.format, "svg");
        assert_eq!(prepared.meta.bytes, svg.len() as u64);
        assert_eq!((prepared.meta.width, prepared.meta.height), (1, 1));

        let heic = b"\0\0\0\x18ftypheic\0\0\0\0heicmif1";
        let magick_heic = format!(
            "if [ \"$1\" = identify ]; then printf 'HEIC 1 1 1\\n'; exit 0; fi\n{}",
            shell_printf_bytes(TINY_PNG)
        );
        let magick = write_script(&dir, "magick-heic", &magick_heic);
        let mut cfg = base_config();
        cfg.magick = Some(magick);
        let prepared = decode_image(heic, heic.len(), &cfg).unwrap();
        assert_eq!(prepared.meta.format, "heic");
        assert_eq!(prepared.meta.bytes, heic.len() as u64);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn native_decode_failure_can_fall_back_to_magick_when_configured() {
        let dir = temp_dir("native-fallback");
        let script = format!(
            "if [ \"$1\" = identify ]; then printf 'PNG 1 1 1\\n'; exit 0; fi\n{}",
            shell_printf_bytes(TINY_PNG)
        );
        let magick = write_script(&dir, "magick", &script);
        let mut cfg = base_config();
        cfg.magick = Some(magick);
        // Valid PNG signature followed by corrupt data fails native decoding.
        let mut corrupt = TINY_PNG.to_vec();
        corrupt.truncate(20);
        let prepared = decode_image(&corrupt, corrupt.len(), &cfg).unwrap();
        assert_eq!(prepared.meta.format, "png");
        assert_eq!(prepared.meta.bytes, corrupt.len() as u64);

        // Without magick the native error is returned.
        let cfg = base_config();
        let err = decode_image(&corrupt, corrupt.len(), &cfg).unwrap_err();
        assert!(err.contains("cannot decode png"), "{err}");

        // Dimension cap violations are never sent to the fallback.
        let marker = dir.join("fallback-invoked");
        let marker_script = write_script(
            &dir,
            "magick2",
            &format!(
                "echo x > {}\nexit 1\n",
                quote(marker.to_str().unwrap())
            ),
        );
        let mut bmp = vec![0u8; 54];
        bmp[0..2].copy_from_slice(b"BM");
        bmp[2..6].copy_from_slice(&54u32.to_le_bytes());
        bmp[10..14].copy_from_slice(&54u32.to_le_bytes());
        bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
        bmp[18..22].copy_from_slice(&12001i32.to_le_bytes());
        bmp[22..26].copy_from_slice(&1i32.to_le_bytes());
        bmp[26..28].copy_from_slice(&1u16.to_le_bytes());
        bmp[28..30].copy_from_slice(&24u16.to_le_bytes());
        let mut c = base_config();
        c.magick = Some(marker_script);
        let err = decode_image(&bmp, bmp.len(), &c).unwrap_err();
        assert!(!marker.exists(), "limit violation reached fallback: {err}");
        assert!(
            err.to_lowercase().contains("limit") || err.contains("12001"),
            "{err}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn real_converters_optional_env_gated() {
        if std::env::var_os("REX_ANIX_TEST_REAL_CONVERTERS").is_none() {
            return;
        }
        let fixtures = std::env::var_os("REX_ANIX_TEST_FIXTURES")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/tmp/opencode/rex-images/policy-test"));
        assert!(
            fixtures.is_dir(),
            "real converter fixtures missing: {}",
            fixtures.display()
        );
        let resolve = |env_name: &str, fallback: &str| -> PathBuf {
            let path = std::env::var_os(env_name)
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(fallback));
            assert!(
                path.is_file(),
                "real converter binary missing for {env_name}: {}",
                path.display()
            );
            fs::canonicalize(&path).unwrap()
        };
        let magick = resolve(
            "REX_ANIX_MAGICK",
            "/nix/store/2qmm8amzbl1s98ma8mqqmylr37gpfg9p-imagemagick-7.1.2-38/bin/magick",
        );
        let resvg = resolve(
            "REX_ANIX_RESVG",
            "/nix/store/71v4h6c1ka7i8k19l8f77r2wfw5i70jx-resvg-0.51.0/bin/resvg",
        );
        let heif_bin = resolve(
            "REX_ANIX_HEIF_DEC",
            "/nix/store/0wpi0p8ql1793r5w063ab2iyyr6br2a4-libheif-1.23.7-bin/bin/heif-dec",
        );
        let avif_bin = resolve(
            "REX_ANIX_AVIF_DEC",
            "/nix/store/ysx9gpi1l50y3q04pj64d420nlafyrcb-libavif-1.4.2/bin/avifdec",
        );
        eprintln!(
            "real converters exercised: magick={} resvg={} heif-dec={} avifdec={}",
            magick.display(),
            resvg.display(),
            heif_bin.display(),
            avif_bin.display()
        );

        ensure_policy_selftest(&magick, Duration::from_secs(10), OUTPUT_MAX_BYTES)
            .expect("real ImageMagick policy self-test");
        let mut cfg = base_config();
        cfg.magick = Some(magick);
        cfg.resvg = Some(resvg);
        cfg.timeout = Duration::from_secs(10);
        cfg.policy_selftest = true;

        let heic = fs::read(fixtures.join("in.heic")).unwrap();
        let prepared = decode_image(&heic, heic.len(), &cfg).unwrap();
        assert_eq!(prepared.meta.format, "heic");
        assert_eq!((prepared.meta.width, prepared.meta.height), (32, 24));
        let avif = fs::read(fixtures.join("in.avif")).unwrap();
        let prepared = decode_image(&avif, avif.len(), &cfg).unwrap();
        assert_eq!(prepared.meta.format, "avif");
        assert_eq!((prepared.meta.width, prepared.meta.height), (32, 24));

        // Real resvg must not upscale small SVGs and must cap/annotate large ones.
        let small_svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"10\" height=\"20\"><rect width=\"10\" height=\"20\" fill=\"red\"/></svg>";
        let prepared = decode_image(small_svg, small_svg.len(), &cfg).unwrap();
        assert_eq!(prepared.meta.format, "svg");
        assert_eq!((prepared.meta.width, prepared.meta.height), (10, 20));
        assert_eq!(
            (prepared.frames[0].width, prepared.frames[0].height),
            (10, 20),
            "small SVG must render at intrinsic size, not upscaled"
        );
        let huge_svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"8000\" height=\"4000\"><rect width=\"8000\" height=\"4000\" fill=\"blue\"/></svg>";
        let prepared = decode_image(huge_svg, huge_svg.len(), &cfg).unwrap();
        assert_eq!(prepared.meta.format, "svg");
        assert_eq!((prepared.meta.width, prepared.meta.height), (8000, 4000));
        assert_eq!(
            (prepared.frames[0].width, prepared.frames[0].height),
            (4096, 2048),
            "8000x4000 SVG should be capped to max side 4096 preserving aspect"
        );
        // Unknown/empty/font-relative intrinsic SVGs render at resvg's native
        // size (no synthesized -w/-h flags that would upscale them).
        let no_dims_svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\"><rect width=\"100\" height=\"100\" fill=\"red\"/></svg>";
        let prepared = decode_image(no_dims_svg, no_dims_svg.len(), &cfg).unwrap();
        assert_eq!(prepared.meta.format, "svg");
        assert_eq!((prepared.meta.width, prepared.meta.height), (100, 100));
        assert_eq!(
            (prepared.frames[0].width, prepared.frames[0].height),
            (100, 100),
            "no-dimensions SVG must render at native 100x100, not upscale"
        );
        let empty_svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>";
        let prepared = decode_image(empty_svg, empty_svg.len(), &cfg).unwrap();
        assert_eq!(prepared.meta.format, "svg");
        assert_eq!((prepared.meta.width, prepared.meta.height), (100, 100));
        assert_eq!(
            (prepared.frames[0].width, prepared.frames[0].height),
            (100, 100),
            "empty SVG must render at native 100x100, not upscale"
        );
        let em_svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"10em\" height=\"20em\"/>";
        let prepared = decode_image(em_svg, em_svg.len(), &cfg).unwrap();
        assert_eq!(prepared.meta.format, "svg");
        assert_eq!((prepared.meta.width, prepared.meta.height), (120, 240));
        assert_eq!(
            (prepared.frames[0].width, prepared.frames[0].height),
            (120, 240),
            "10em x 20em SVG should render at 120x240"
        );
        // Sizing forms where usvg applies its own rules (percent scaling,
        // missing-dimension aspect ratio, invalid font-relative units ignored)
        // must render natively and report the actual output dimensions.
        for (svg, expected) in [
            (
                b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"50%\" height=\"50%\" viewBox=\"0 0 40 30\"/>".as_slice(),
                (20u32, 15u32),
            ),
            (
                b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"20\" viewBox=\"0 0 40 30\"/>".as_slice(),
                (20, 15),
            ),
            (
                b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"10rem\" height=\"20rem\"/>".as_slice(),
                (100, 100),
            ),
            (
                b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"4Q\" height=\"100Q\"/>".as_slice(),
                (100, 100),
            ),
        ] {
            let prepared = decode_image(svg, svg.len(), &cfg).unwrap();
            assert_eq!(prepared.meta.format, "svg");
            assert_eq!(
                (prepared.meta.width, prepared.meta.height),
                expected,
                "Meta must match actual output for {}",
                String::from_utf8_lossy(svg)
            );
            assert_eq!(
                (prepared.frames[0].width, prepared.frames[0].height),
                expected,
                "SVG must render at usvg native size, not upscale: {}",
                String::from_utf8_lossy(svg)
            );
        }

        // Embedded raster data URIs are dimension-checked before resvg:
        // 6000x6000 is rejected; a valid 3000x3000 raster is within limits
        // and must render under the resvg address-space cap.
        let huge_embed_svg = format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"64\" height=\"64\"><image width=\"64\" height=\"64\" href=\"{}\"/></svg>",
            data_uri("image/png", &png_header(6000, 6000))
        );
        let err = decode_image(huge_embed_svg.as_bytes(), huge_embed_svg.len(), &cfg)
            .unwrap_err();
        assert!(
            err.contains("4096") || err.to_lowercase().contains("side limit"),
            "6000x6000 embedded PNG must be rejected by prescan: {err}"
        );
        let dir = temp_dir("real-embedded");
        let png_path = dir.join("solid3000.png");
        image::save_buffer(
            &png_path,
            &vec![255u8; 3000 * 3000 * 3],
            3000,
            3000,
            image::ColorType::Rgb8,
        )
        .unwrap();
        let solid = fs::read(&png_path).unwrap();
        let embedded_svg = format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"64\" height=\"64\"><image width=\"64\" height=\"64\" href=\"{}\"/></svg>",
            data_uri("image/png", &solid)
        );
        let prepared = decode_image(embedded_svg.as_bytes(), embedded_svg.len(), &cfg)
            .expect("valid 3000x3000 embedded PNG must pass limits");
        assert_eq!(prepared.meta.format, "svg");
        assert_eq!((prepared.meta.width, prepared.meta.height), (64, 64));
        assert_eq!(
            (prepared.frames[0].width, prepared.frames[0].height),
            (64, 64)
        );
        let _ = fs::remove_dir_all(&dir);

        let svg = fs::read(fixtures.join("simple.svg")).unwrap();
        let prepared = decode_image(&svg, svg.len(), &cfg).unwrap();
        assert_eq!(prepared.meta.format, "svg");
        assert!(!prepared.frames.is_empty());

        // libheif / libavif fallback tools via env overrides / store defaults.
        let mut cfg = base_config();
        cfg.heif_dec = Some(heif_bin);
        cfg.timeout = Duration::from_secs(10);
        let prepared = decode_image(&heic, heic.len(), &cfg).unwrap();
        assert_eq!(prepared.meta.format, "heic");
        assert_eq!((prepared.meta.width, prepared.meta.height), (32, 24));

        let mut cfg = base_config();
        cfg.avif_dec = Some(avif_bin);
        cfg.timeout = Duration::from_secs(10);
        let prepared = decode_image(&avif, avif.len(), &cfg).unwrap();
        assert_eq!(prepared.meta.format, "avif");
        assert_eq!((prepared.meta.width, prepared.meta.height), (32, 24));
    }
}
