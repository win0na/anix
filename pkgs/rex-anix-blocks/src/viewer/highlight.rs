//! Syntax highlighting for code files, done on the shared worker.
//!
//! `SyntaxSet` and `ThemeSet` are loaded once per process through `OnceLock`
//! and highlighting is capped in lines and bytes so a large file cannot stall
//! the worker for long.

use std::path::Path;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use syntect::easy::HighlightLines;
use syntect::highlighting::{FontStyle, Style as SynStyle, Theme, ThemeSet};
use syntect::parsing::{SyntaxReference, SyntaxSet};

use super::style::{SpanStyle, StyledColor, StyledLine, StyledSpan, push_span};

pub const MAX_HIGHLIGHT_LINES: usize = 400;
pub const MAX_HIGHLIGHT_BYTES: usize = 128 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Highlighted {
    pub syntax: String,
    pub lines: Vec<StyledLine>,
    pub truncated: bool,
}

fn syntax_set() -> &'static SyntaxSet {
    static SET: OnceLock<SyntaxSet> = OnceLock::new();
    SET.get_or_init(SyntaxSet::load_defaults_nonewlines)
}

fn theme_set() -> &'static ThemeSet {
    static SET: OnceLock<ThemeSet> = OnceLock::new();
    SET.get_or_init(ThemeSet::load_defaults)
}

fn theme() -> &'static Theme {
    static THEME: OnceLock<Theme> = OnceLock::new();
    THEME.get_or_init(|| {
        let set = theme_set();
        set.themes
            .get("base16-ocean.dark")
            .or_else(|| set.themes.values().next())
            .cloned()
            .unwrap_or_default()
    })
}

fn syntax_for_path(path: &str) -> Option<&'static SyntaxReference> {
    let extension = Path::new(path).extension()?.to_str()?;
    let extension = extension.to_ascii_lowercase();
    syntax_set().find_syntax_by_extension(&extension)
}

fn convert_style(style: SynStyle) -> SpanStyle {
    let mut out = SpanStyle::default();
    let color = style.foreground;
    if color.a > 0 {
        out.fg = Some(StyledColor::Rgb(color.r, color.g, color.b));
    }
    if style.font_style.contains(FontStyle::BOLD) {
        out.bold = true;
    }
    if style.font_style.contains(FontStyle::ITALIC) {
        out.italic = true;
    }
    if style.font_style.contains(FontStyle::UNDERLINE) {
        out.underline = true;
    }
    out
}

/// Highlights the leading cap of `lines` when the extension is known.
/// Unknown extensions return `None` so the caller draws plain text.
pub fn highlight_lines(path: &str, lines: &[String]) -> Option<Highlighted> {
    let syntax = syntax_for_path(path)?;
    let theme = theme();
    let set = syntax_set();
    let mut highlighter = HighlightLines::new(syntax, theme);
    let mut out = Vec::new();
    let mut bytes = 0usize;
    let mut truncated = false;

    for (index, line) in lines.iter().enumerate() {
        if index >= MAX_HIGHLIGHT_LINES || bytes >= MAX_HIGHLIGHT_BYTES {
            truncated = true;
            break;
        }
        let next = bytes.saturating_add(line.len().saturating_add(1));
        if next > MAX_HIGHLIGHT_BYTES {
            truncated = true;
            break;
        }
        bytes = next;
        match highlighter.highlight_line(line, set) {
            Ok(ranges) => {
                let mut styled = StyledLine::new();
                for (style, text) in ranges {
                    let text = text.trim_end_matches(['\r', '\n']);
                    if text.is_empty() {
                        continue;
                    }
                    push_span(&mut styled, text, convert_style(style));
                }
                if styled.is_empty() && !line.is_empty() {
                    styled.push(StyledSpan::plain(line));
                }
                out.push(styled);
            }
            Err(_) => out.push(if line.is_empty() {
                StyledLine::new()
            } else {
                vec![StyledSpan::plain(line)]
            }),
        }
    }
    if out.len() < lines.len() {
        truncated = true;
    }
    Some(Highlighted {
        syntax: syntax.name.clone(),
        lines: out,
        truncated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::viewer::style::line_text;

    #[test]
    fn highlights_known_extensions_and_skips_unknown_ones() {
        let lines = vec![
            "fn main() {".to_owned(),
            "    let message = \"hello\";".to_owned(),
            "    println!(\"{message}\");".to_owned(),
            "}".to_owned(),
        ];
        let highlighted = highlight_lines("src/main.rs", &lines).unwrap();
        assert!(
            highlighted.syntax.contains("Rust"),
            "{}",
            highlighted.syntax
        );
        assert_eq!(highlighted.lines.len(), lines.len());
        assert!(!highlighted.truncated);
        assert!(
            highlighted.lines[0]
                .iter()
                .any(|span| span.style.fg.is_some()),
            "expected colored spans"
        );
        let plain: Vec<String> = highlighted.lines.iter().map(line_text).collect();
        assert_eq!(plain, lines);
        assert!(highlight_lines("notes.unknown_extension", &lines).is_none());
        assert!(highlight_lines("README", &lines).is_none());
    }

    #[test]
    fn caps_highlighting_lines_and_reports_truncation() {
        let lines: Vec<String> = (0..MAX_HIGHLIGHT_LINES + 5)
            .map(|i| format!("let v{i} = {i};"))
            .collect();
        let highlighted = highlight_lines("big.py", &lines).unwrap();
        assert!(highlighted.truncated);
        assert_eq!(highlighted.lines.len(), MAX_HIGHLIGHT_LINES);
    }

    #[test]
    fn caps_many_lines_by_bytes_before_highlighting() {
        let line = "x".repeat(1024);
        let count = MAX_HIGHLIGHT_BYTES / (line.len() + 1) + 5;
        assert!(count < MAX_HIGHLIGHT_LINES);
        let lines = vec![line; count];
        let highlighted = highlight_lines("big.rs", &lines).unwrap();
        assert!(highlighted.truncated);
        assert!(highlighted.lines.len() < lines.len());
        let total: usize = highlighted
            .lines
            .iter()
            .map(|line| line_text(line).len() + 1)
            .sum();
        assert!(total <= MAX_HIGHLIGHT_BYTES);
    }

    #[test]
    fn rejects_single_huge_line_before_highlighting() {
        let lines = vec!["x".repeat(MAX_HIGHLIGHT_BYTES + 1)];
        let highlighted = highlight_lines("huge.rs", &lines).unwrap();
        assert!(highlighted.truncated);
        assert!(highlighted.lines.is_empty());
    }
}
