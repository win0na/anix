//! Converts a drawn buffer to lines of text.

use std::fmt::Write;

use ratatui::buffer::{Buffer, Cell};
use ratatui::style::{Color, Modifier};
use ratatui::text::Span;

pub fn text(buffer: &Buffer) -> Vec<String> {
    rows(buffer)
        .map(|row| {
            let line: String = row.iter().map(|c| c.symbol()).collect();
            line.trim_end().to_owned()
        })
        .collect()
}

/// Each line sets its own colors and ends with a reset, so lines can be written
/// independently.
pub fn ansi(buffer: &Buffer) -> Vec<String> {
    rows(buffer)
        .map(|row| {
            let mut line = String::new();
            let mut last = String::new();
            for cell in row {
                let sgr = sgr(cell);
                if sgr != last {
                    let _ = write!(line, "\x1b[0{sgr}m");
                    last = sgr;
                }
                line.push_str(cell.symbol());
            }
            line.push_str("\x1b[0m");
            line
        })
        .collect()
}

/// The cells of each row, skipping the empty cell after a wide character.
fn rows(buffer: &Buffer) -> impl Iterator<Item = Vec<&Cell>> {
    let width = usize::from(buffer.area.width).max(1);
    buffer.content.chunks(width).map(|row| {
        let mut covered = 0;
        row.iter()
            .filter(|cell| {
                if covered > 0 {
                    covered -= 1;
                    return false;
                }
                covered = Span::raw(cell.symbol()).width().saturating_sub(1);
                true
            })
            .collect()
    })
}

fn sgr(cell: &Cell) -> String {
    let mut s = String::new();
    for (flag, code) in [
        (Modifier::BOLD, 1),
        (Modifier::DIM, 2),
        (Modifier::ITALIC, 3),
        (Modifier::UNDERLINED, 4),
        (Modifier::REVERSED, 7),
        (Modifier::CROSSED_OUT, 9),
    ] {
        if cell.modifier.contains(flag) {
            let _ = write!(s, ";{code}");
        }
    }
    color(&mut s, cell.fg, 30);
    color(&mut s, cell.bg, 40);
    s
}

fn color(s: &mut String, color: Color, base: u8) {
    let index = match color {
        Color::Reset => return,
        Color::Rgb(r, g, b) => {
            let _ = write!(s, ";{};2;{r};{g};{b}", base + 8);
            return;
        }
        Color::Indexed(n) => {
            let _ = write!(s, ";{};5;{n}", base + 8);
            return;
        }
        Color::Black => 0,
        Color::Red => 1,
        Color::Green => 2,
        Color::Yellow => 3,
        Color::Blue => 4,
        Color::Magenta => 5,
        Color::Cyan => 6,
        Color::Gray => 7,
        Color::DarkGray => 60,
        Color::LightRed => 61,
        Color::LightGreen => 62,
        Color::LightYellow => 63,
        Color::LightBlue => 64,
        Color::LightMagenta => 65,
        Color::LightCyan => 66,
        Color::White => 67,
    };
    let _ = write!(s, ";{}", base + index);
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::layout::Rect;
    use ratatui::style::Style;

    #[test]
    fn plain_text_has_no_trailing_spaces() {
        let mut b = Buffer::empty(Rect::new(0, 0, 8, 2));
        b.set_string(1, 0, "hello", Style::new().red());
        assert_eq!(text(&b), [" hello", ""]);
    }

    #[test]
    fn ansi_changes_style_only_where_it_changes() {
        let mut b = Buffer::empty(Rect::new(0, 0, 4, 1));
        b.set_string(0, 0, "ab", Style::new().red().bold());
        b.set_string(2, 0, "c", Style::new().bg(Color::Rgb(1, 2, 3)));
        assert_eq!(
            ansi(&b),
            ["\x1b[0;1;31mab\x1b[0;48;2;1;2;3mc\x1b[0m \x1b[0m"]
        );
    }

    #[test]
    fn wide_characters_take_two_cells() {
        let mut b = Buffer::empty(Rect::new(0, 0, 4, 1));
        b.set_string(0, 0, "日x", Style::new());
        assert_eq!(text(&b), ["日x"]);
    }

    #[test]
    fn escape_sequences_in_data_do_not_get_through() {
        let mut b = Buffer::empty(Rect::new(0, 0, 10, 1));
        b.set_string(0, 0, "a\x1b[31mb", Style::new());
        assert!(!text(&b)[0].contains('\x1b'));
    }
}
