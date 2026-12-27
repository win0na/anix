//! File type icons: Nerd Font glyphs and their colours, ported from frex.
//!
//! Each icon is a `(glyph, (r, g, b))` pair. The tree draws the glyph on its
//! own truecolor foreground and falls back to the default glyph when a name has
//! no match. Set `REX_ANIX_ICONS` or `FREX_ICONS` to `0`, `false`, `no` or
//! `off` (trimmed, case-insensitive), or set the tree's `icons` option to
//! false, to turn them off.

use std::env;

pub type Icon = (&'static str, (u8, u8, u8));

const FOLDER: Icon = ("\u{E5FF}", (122, 158, 194));
const FOLDER_OPEN: Icon = ("\u{E5FE}", (122, 158, 194));
const DEFAULT: Icon = ("\u{F15B}", (140, 140, 140));
const PY: Icon = ("\u{E606}", (59, 123, 191));
const JAVA: Icon = ("\u{E738}", (224, 108, 79));
const KT: Icon = ("\u{E634}", (155, 107, 223));
const JS: Icon = ("\u{E60C}", (217, 180, 44));
const TS: Icon = ("\u{E628}", (49, 120, 198));
const JSON: Icon = ("\u{E60B}", (201, 162, 44));
const MD: Icon = ("\u{E609}", (91, 155, 213));
const HTML: Icon = ("\u{E60E}", (228, 110, 58));
const CSS: Icon = ("\u{E749}", (66, 155, 214));
const GO: Icon = ("\u{E627}", (43, 168, 200));
const RS: Icon = ("\u{E7A8}", (200, 122, 78));
const C: Icon = ("\u{E61E}", (85, 139, 200));
const CPP: Icon = ("\u{E61D}", (85, 139, 200));
const SH: Icon = ("\u{F489}", (106, 168, 79));
const CONF: Icon = ("\u{E615}", (140, 140, 140));
const XML: Icon = ("\u{E619}", (208, 138, 60));
const LOCK: Icon = ("\u{F023}", (184, 149, 58));
const IMG: Icon = ("\u{F1C5}", (160, 116, 196));
const PDF: Icon = ("\u{F1C1}", (208, 74, 74));
const ZIP: Icon = ("\u{F410}", (184, 149, 58));
const GIT: Icon = ("\u{E702}", (224, 90, 58));
const DOCKER: Icon = ("\u{E7B0}", (47, 150, 216));
const RB: Icon = ("\u{E739}", (204, 52, 45));
const PHP: Icon = ("\u{E73D}", (119, 123, 179));
const LUA: Icon = ("\u{E620}", (76, 110, 200));
const SQL: Icon = ("\u{E706}", (200, 142, 60));
const SWIFT: Icon = ("\u{E755}", (240, 96, 58));
const TXT: Icon = ("\u{F15C}", (140, 140, 140));
const CSV: Icon = ("\u{F1C3}", (78, 154, 90));
const VIM: Icon = ("\u{E62B}", (78, 154, 90));
const SCALA: Icon = ("\u{E737}", (208, 74, 74));
const CS: Icon = ("\u{E648}", (106, 90, 200));
const BAZEL: Icon = ("\u{E63A}", (78, 154, 90));

const EXT: &[(&str, Icon)] = &[
    (".py", PY),
    (".pyi", PY),
    (".ipynb", PY),
    (".java", JAVA),
    (".class", JAVA),
    (".jar", JAVA),
    (".kt", KT),
    (".kts", KT),
    (".js", JS),
    (".mjs", JS),
    (".cjs", JS),
    (".jsx", JS),
    (".ts", TS),
    (".tsx", TS),
    (".mts", TS),
    (".json", JSON),
    (".jsonc", JSON),
    (".json5", JSON),
    (".md", MD),
    (".markdown", MD),
    (".mdx", MD),
    (".rst", TXT),
    (".html", HTML),
    (".htm", HTML),
    (".vue", ("\u{E6A0}", (65, 184, 131))),
    (".svelte", HTML),
    (".css", CSS),
    (".scss", CSS),
    (".sass", CSS),
    (".less", CSS),
    (".go", GO),
    (".rs", RS),
    (".c", C),
    (".h", C),
    (".cc", CPP),
    (".cpp", CPP),
    (".cxx", CPP),
    (".hpp", CPP),
    (".m", C),
    (".sh", SH),
    (".bash", SH),
    (".zsh", SH),
    (".fish", SH),
    (".ps1", SH),
    (".yml", CONF),
    (".yaml", CONF),
    (".toml", CONF),
    (".ini", CONF),
    (".cfg", CONF),
    (".conf", CONF),
    (".properties", CONF),
    (".env", CONF),
    (".editorconfig", CONF),
    (".xml", XML),
    (".xsd", XML),
    (".svg", IMG),
    (".plist", XML),
    (".lock", LOCK),
    (".png", IMG),
    (".jpg", IMG),
    (".jpeg", IMG),
    (".gif", IMG),
    (".webp", IMG),
    (".bmp", IMG),
    (".ico", IMG),
    (".heic", IMG),
    (".tif", IMG),
    (".tiff", IMG),
    (".pdf", PDF),
    (".zip", ZIP),
    (".gz", ZIP),
    (".tgz", ZIP),
    (".tar", ZIP),
    (".bz2", ZIP),
    (".xz", ZIP),
    (".7z", ZIP),
    (".rb", RB),
    (".php", PHP),
    (".lua", LUA),
    (".sql", SQL),
    (".swift", SWIFT),
    (".txt", TXT),
    (".log", TXT),
    (".csv", CSV),
    (".tsv", CSV),
    (".vim", VIM),
    (".scala", SCALA),
    (".sc", SCALA),
    (".cs", CS),
    (".bazel", BAZEL),
    (".bzl", BAZEL),
    (".star", BAZEL),
    (".gradle", KT),
];

const NAME: &[(&str, Icon)] = &[
    ("Dockerfile", DOCKER),
    ("docker-compose.yml", DOCKER),
    ("compose.yaml", DOCKER),
    (".gitignore", GIT),
    (".gitattributes", GIT),
    (".gitmodules", GIT),
    ("Makefile", CONF),
    ("CMakeLists.txt", CONF),
    ("Justfile", CONF),
    ("BUILD", BAZEL),
    ("WORKSPACE", BAZEL),
    (".bazelrc", BAZEL),
    (".bazelversion", BAZEL),
    ("pom.xml", XML),
    ("package.json", JSON),
    ("LICENSE", TXT),
    ("mvnw", SH),
];

fn disabled_value(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "0" | "false" | "no" | "off"
    )
}

/// Pure option and environment parser for the icon switch. An environment
/// value of `0`, `false`, `no` or `off` (trimmed, case-insensitive) disables
/// icons; any other value, including an invalid one, leaves them enabled.
pub fn enabled_with(option: bool, env_get: impl Fn(&str) -> Option<String>) -> bool {
    if !option {
        return false;
    }
    for key in ["REX_ANIX_ICONS", "FREX_ICONS"] {
        if env_get(key).is_some_and(|value| disabled_value(&value)) {
            return false;
        }
    }
    true
}

/// Whether icons are enabled for the tree's `icons` option.
pub fn enabled(option: bool) -> bool {
    enabled_with(option, |name| env::var(name).ok())
}

/// Python `os.path.splitext` extension, including the leading dot. Leading
/// dots are ignored (`".env"` and `"..rs"` have no extension).
fn extension(name: &str) -> Option<&str> {
    let sep = name.rfind('/');
    let dot = name.rfind('.')?;
    if sep.is_some_and(|index| dot <= index) || sep.is_none() && dot == 0 {
        return None;
    }
    let start = sep.map_or(0, |index| index + 1);
    if name[start..dot].chars().any(|ch| ch != '.') {
        Some(&name[dot..])
    } else {
        None
    }
}

/// `(glyph, rgb)` for a file or folder name.
pub fn icon_for(name: &str, is_dir: bool, is_open: bool) -> Option<Icon> {
    if is_dir {
        return Some(if is_open { FOLDER_OPEN } else { FOLDER });
    }
    if let Some((_, icon)) = NAME.iter().find(|(key, _)| *key == name) {
        return Some(*icon);
    }
    if name.starts_with("Dockerfile") {
        return Some(DOCKER);
    }
    if let Some(ext) = extension(name) {
        let ext = ext.to_lowercase();
        if let Some((_, icon)) = EXT.iter().find(|(key, _)| *key == ext) {
            return Some(*icon);
        }
    }
    Some(DEFAULT)
}

/// Nearest colour in the 6x6x6 cube of the 256-colour palette.
#[allow(dead_code)]
pub fn xterm256(rgb: (u8, u8, u8)) -> u8 {
    const STEPS: [u8; 6] = [0, 95, 135, 175, 215, 255];
    fn nearest(channel: u8) -> u8 {
        let mut best = 0u8;
        let mut best_diff = u16::MAX;
        for (index, step) in STEPS.iter().enumerate() {
            let diff = step.abs_diff(channel) as u16;
            if diff < best_diff {
                best_diff = diff;
                best = index as u8;
            }
        }
        best
    }
    let (r, g, b) = rgb;
    16 + 36 * nearest(r) + 6 * nearest(g) + nearest(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env_get<'a>(
        pairs: &'a [(&'static str, &'static str)],
    ) -> impl Fn(&str) -> Option<String> + 'a {
        move |key| {
            pairs
                .iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| (*value).to_owned())
        }
    }

    #[test]
    fn table_matches_frex() {
        assert_eq!(EXT.len(), 93);
        assert_eq!(NAME.len(), 17);
        assert_eq!(FOLDER, ("\u{E5FF}", (0x7A, 0x9E, 0xC2)));
        assert_eq!(FOLDER_OPEN, ("\u{E5FE}", (0x7A, 0x9E, 0xC2)));
        assert_eq!(DEFAULT, ("\u{F15B}", (0x8C, 0x8C, 0x8C)));
        assert_eq!(RS, ("\u{E7A8}", (0xC8, 0x7A, 0x4E)));
        assert_eq!(DOCKER, ("\u{E7B0}", (0x2F, 0x96, 0xD8)));
    }

    #[test]
    fn folder_icons_follow_open_state() {
        assert_eq!(icon_for("src", true, false), Some(FOLDER));
        assert_eq!(icon_for("src", true, true), Some(FOLDER_OPEN));
        assert_eq!(icon_for("main.rs", true, false), Some(FOLDER));
    }

    #[test]
    fn every_extension_is_case_insensitive() {
        for (ext, icon) in EXT {
            let lower = format!("file{ext}");
            assert_eq!(icon_for(&lower, false, false), Some(*icon), "{ext}");
            let upper = format!("file{}", ext.to_uppercase());
            assert_eq!(icon_for(&upper, false, false), Some(*icon), "{ext} upper");
        }
        assert_eq!(icon_for("A.TAR.GZ", false, false), Some(ZIP));
        assert_eq!(
            icon_for("App.vue", false, false),
            Some(("\u{E6A0}", (65, 184, 131)))
        );
    }

    #[test]
    fn every_name_matches_exactly() {
        for (name, icon) in NAME {
            assert_eq!(icon_for(name, false, false), Some(*icon), "{name}");
        }
        assert_eq!(icon_for("makefile", false, false), Some(DEFAULT));
        assert_eq!(icon_for("Justfile", false, false), Some(CONF));
        assert_eq!(icon_for("justfile", false, false), Some(DEFAULT));
        assert_eq!(icon_for("license", false, false), Some(DEFAULT));
        assert_eq!(icon_for("Dockerfile", false, false), Some(DOCKER));
        assert_eq!(
            icon_for("docker-compose.yml", false, false),
            Some(DOCKER)
        );
    }

    #[test]
    fn dockerfile_prefix_is_case_sensitive_and_beats_extension() {
        for name in ["Dockerfile.dev", "Dockerfile.alpine", "Dockerfile.rs", "Dockerfile2"] {
            assert_eq!(icon_for(name, false, false), Some(DOCKER), "{name}");
        }
        assert_eq!(icon_for("dockerfile", false, false), Some(DEFAULT));
        assert_eq!(icon_for("dockerfile.dev", false, false), Some(DEFAULT));
        assert_eq!(icon_for("MyDockerfile", false, false), Some(DEFAULT));
        assert_eq!(icon_for("DOCKERFILE", false, false), Some(DEFAULT));
    }

    #[test]
    fn unknown_and_dotfile_extensions_fall_back() {
        assert_eq!(icon_for("plain", false, false), Some(DEFAULT));
        assert_eq!(icon_for("notes.unknown", false, false), Some(DEFAULT));
        assert_eq!(icon_for(".py", false, false), Some(DEFAULT));
        assert_eq!(icon_for("..rs", false, false), Some(DEFAULT));
        assert_eq!(icon_for("trailing.", false, false), Some(DEFAULT));
        assert_eq!(icon_for(".gitignore", false, false), Some(GIT));
        assert_eq!(icon_for("dir/foo.md", false, false), Some(MD));
        assert_eq!(icon_for("foo.rs.bak", false, false), Some(DEFAULT));
    }

    #[test]
    fn option_false_always_disables() {
        assert!(!enabled_with(false, env_get(&[])));
        assert!(!enabled_with(
            false,
            env_get(&[("REX_ANIX_ICONS", "1"), ("FREX_ICONS", "1")])
        ));
    }

    #[test]
    fn default_and_invalid_env_enable_icons() {
        assert!(enabled_with(true, env_get(&[])));
        for value in ["", "1", "true", "yes", "on", "2", " maybe "] {
            assert!(
                enabled_with(true, env_get(&[("REX_ANIX_ICONS", value)])),
                "REX_ANIX_ICONS={value:?}"
            );
            assert!(
                enabled_with(true, env_get(&[("FREX_ICONS", value)])),
                "FREX_ICONS={value:?}"
            );
        }
    }

    #[test]
    fn every_disabling_env_value_disables_either_variable() {
        for value in ["0", "false", "FALSE", "False", "no", "NO", "off", "OFF", " 0 ", "\toff\n", "  No  "] {
            assert!(
                !enabled_with(true, env_get(&[("REX_ANIX_ICONS", value)])),
                "REX_ANIX_ICONS={value:?}"
            );
            assert!(
                !enabled_with(true, env_get(&[("FREX_ICONS", value)])),
                "FREX_ICONS={value:?}"
            );
        }
    }

    #[test]
    fn env_off_overrides_and_precedence_is_safe() {
        assert!(!enabled_with(
            true,
            env_get(&[("REX_ANIX_ICONS", "1"), ("FREX_ICONS", "off")])
        ));
        assert!(!enabled_with(
            true,
            env_get(&[("REX_ANIX_ICONS", "off"), ("FREX_ICONS", "1")])
        ));
        assert!(!enabled_with(
            true,
            env_get(&[("REX_ANIX_ICONS", "bogus"), ("FREX_ICONS", "0")])
        ));
        assert!(enabled_with(
            true,
            env_get(&[("REX_ANIX_ICONS", "bogus"), ("FREX_ICONS", "bogus")])
        ));
        assert!(!enabled_with(
            false,
            env_get(&[("REX_ANIX_ICONS", "on"), ("FREX_ICONS", "yes")])
        ));
    }

    #[test]
    fn xterm256_matches_frex() {
        assert_eq!(xterm256((0, 0, 0)), 16);
        assert_eq!(xterm256((255, 255, 255)), 231);
        assert_eq!(xterm256((0x7A, 0x9E, 0xC2)), 109);
        assert_eq!(xterm256((0x8C, 0x8C, 0x8C)), 102);
        assert_eq!(xterm256((0xC8, 0x7A, 0x4E)), 173);
        assert_eq!(xterm256((0x2F, 0x96, 0xD8)), 32);
    }
}
