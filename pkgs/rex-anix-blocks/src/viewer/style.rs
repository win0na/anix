//! Serializable styled spans shared by worker-side rendering and drawing.

use rex_block::ratatui::buffer::Buffer;
use rex_block::ratatui::style::{Color, Modifier, Style};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StyledColor {
    Black,
    Red,
    Green,
    Yellow,
    Blue,
    Magenta,
    Cyan,
    Gray,
    DarkGray,
    LightRed,
    LightGreen,
    LightYellow,
    LightBlue,
    LightMagenta,
    LightCyan,
    White,
    Rgb(u8, u8, u8),
}

impl StyledColor {
    pub fn to_ratatui(self) -> Color {
        match self {
            Self::Black => Color::Black,
            Self::Red => Color::Red,
            Self::Green => Color::Green,
            Self::Yellow => Color::Yellow,
            Self::Blue => Color::Blue,
            Self::Magenta => Color::Magenta,
            Self::Cyan => Color::Cyan,
            Self::Gray => Color::Gray,
            Self::DarkGray => Color::DarkGray,
            Self::LightRed => Color::LightRed,
            Self::LightGreen => Color::LightGreen,
            Self::LightYellow => Color::LightYellow,
            Self::LightBlue => Color::LightBlue,
            Self::LightMagenta => Color::LightMagenta,
            Self::LightCyan => Color::LightCyan,
            Self::White => Color::White,
            Self::Rgb(r, g, b) => Color::Rgb(r, g, b),
        }
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpanStyle {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fg: Option<StyledColor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bg: Option<StyledColor>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub bold: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub dim: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub italic: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub underline: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub crossed_out: bool,
}

impl SpanStyle {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn fg(color: StyledColor) -> Self {
        Self {
            fg: Some(color),
            ..Self::default()
        }
    }

    pub fn bold(mut self) -> Self {
        self.bold = true;
        self
    }

    pub fn dim(mut self) -> Self {
        self.dim = true;
        self
    }

    pub fn italic(mut self) -> Self {
        self.italic = true;
        self
    }

    pub fn underline(mut self) -> Self {
        self.underline = true;
        self
    }

    pub fn to_ratatui(&self) -> Style {
        let mut style = Style::default();
        if let Some(fg) = self.fg {
            style = style.fg(fg.to_ratatui());
        }
        if let Some(bg) = self.bg {
            style = style.bg(bg.to_ratatui());
        }
        let mut modifier = Modifier::empty();
        if self.bold {
            modifier |= Modifier::BOLD;
        }
        if self.dim {
            modifier |= Modifier::DIM;
        }
        if self.italic {
            modifier |= Modifier::ITALIC;
        }
        if self.underline {
            modifier |= Modifier::UNDERLINED;
        }
        if self.crossed_out {
            modifier |= Modifier::CROSSED_OUT;
        }
        style.add_modifier(modifier)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StyledSpan {
    pub text: String,
    #[serde(default)]
    pub style: SpanStyle,
}

impl StyledSpan {
    pub fn plain(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            style: SpanStyle::default(),
        }
    }

    pub fn styled(text: impl Into<String>, style: SpanStyle) -> Self {
        Self {
            text: text.into(),
            style,
        }
    }
}

pub type StyledLine = Vec<StyledSpan>;

pub fn push_span(line: &mut StyledLine, text: &str, style: SpanStyle) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = line.last_mut()
        && last.style == style
    {
        last.text.push_str(text);
        return;
    }
    line.push(StyledSpan::styled(text, style));
}

#[allow(dead_code)]
pub fn line_text(line: &StyledLine) -> String {
    let mut out = String::new();
    for span in line {
        out.push_str(&span.text);
    }
    out
}

/// Draws styled spans starting at `x`, returning the next x position.
pub fn draw_line(buffer: &mut Buffer, x: u16, y: u16, line: &[StyledSpan], max_width: u16) -> u16 {
    let mut cursor = x;
    let mut remaining = max_width;
    for span in line {
        if remaining == 0 {
            break;
        }
        if span.text.is_empty() {
            continue;
        }
        let (next, _) = buffer.set_stringn(
            cursor,
            y,
            &span.text,
            remaining as usize,
            span.style.to_ratatui(),
        );
        let used = next.saturating_sub(cursor);
        cursor = next;
        remaining = remaining.saturating_sub(used);
    }
    cursor
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_adjacent_spans_with_the_same_style() {
        let mut line = StyledLine::new();
        let bold = SpanStyle::new().bold();
        push_span(&mut line, "a", bold.clone());
        push_span(&mut line, "b", bold);
        push_span(&mut line, "c", SpanStyle::new());
        assert_eq!(line.len(), 2);
        assert_eq!(line_text(&line), "abc");
        assert!(line[0].style.bold);
        assert!(!line[1].style.bold);
    }

    #[test]
    fn rounds_trips_styled_lines_through_json() {
        let line: StyledLine = vec![
            StyledSpan::styled("hi", SpanStyle::fg(StyledColor::Rgb(1, 2, 3)).bold()),
            StyledSpan::plain(" there"),
        ];
        let value = serde_json::to_value(&line).unwrap();
        let back: StyledLine = serde_json::from_value(value).unwrap();
        assert_eq!(back, line);
    }
}
