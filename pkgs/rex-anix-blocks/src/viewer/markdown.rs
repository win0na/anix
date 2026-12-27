//! Markdown preview rendering from pulldown-cmark events to styled lines.

use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use serde::{Deserialize, Serialize};

use super::style::{SpanStyle, StyledColor, StyledLine, StyledSpan, line_text, push_span};

pub const MAX_MARKDOWN_BYTES: usize = 512 * 1024;
pub const MAX_MARKDOWN_LINES: usize = 4000;
pub const MAX_IMAGES_PER_DOC: usize = 32;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkdownImage {
    pub id: usize,
    pub alt: String,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub line: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkdownDoc {
    pub lines: Vec<StyledLine>,
    pub truncated: bool,
    #[serde(default)]
    pub images: Vec<MarkdownImage>,
}

#[derive(Default)]
struct ListState {
    ordered: bool,
    next: u64,
}

struct ImageCapture {
    source: String,
    title: Option<String>,
    alt: String,
}

struct Renderer {
    lines: Vec<StyledLine>,
    current: StyledLine,
    fresh_line: bool,
    line_open: bool,
    blockquote: usize,
    lists: Vec<ListState>,
    pending_prefix: Option<(String, SpanStyle)>,
    heading: Option<HeadingLevel>,
    strong: usize,
    emphasis: usize,
    strike: usize,
    links: Vec<String>,
    images: Vec<MarkdownImage>,
    image_stack: Vec<ImageCapture>,
    in_code_block: bool,
    table_cells: usize,
}

impl Renderer {
    fn new() -> Self {
        Self {
            lines: Vec::new(),
            current: StyledLine::new(),
            fresh_line: true,
            line_open: false,
            blockquote: 0,
            lists: Vec::new(),
            pending_prefix: None,
            heading: None,
            strong: 0,
            emphasis: 0,
            strike: 0,
            links: Vec::new(),
            images: Vec::new(),
            image_stack: Vec::new(),
            in_code_block: false,
            table_cells: 0,
        }
    }

    fn open(&mut self) {
        if self.fresh_line {
            for _ in 0..self.blockquote {
                push_span(
                    &mut self.current,
                    "│ ",
                    SpanStyle::fg(StyledColor::DarkGray),
                );
            }
            if let Some((marker, style)) = self.pending_prefix.take() {
                push_span(&mut self.current, &marker, style);
            }
            self.fresh_line = false;
        }
        self.line_open = true;
    }

    fn flush(&mut self) {
        if self.line_open {
            let line = std::mem::take(&mut self.current);
            self.lines.push(line);
            self.line_open = false;
            self.fresh_line = true;
        }
    }

    fn separate(&mut self) {
        self.flush();
        let last_nonempty = self.lines.last().is_some_and(|line| !line.is_empty());
        if last_nonempty && self.pending_prefix.is_none() && self.lists.is_empty() {
            self.lines.push(Vec::new());
        }
    }

    fn heading_style(level: HeadingLevel) -> SpanStyle {
        let style = match level {
            HeadingLevel::H1 => SpanStyle::fg(StyledColor::Yellow).underline(),
            HeadingLevel::H2 => SpanStyle::fg(StyledColor::Cyan),
            HeadingLevel::H3 => SpanStyle::fg(StyledColor::Green),
            HeadingLevel::H4 => SpanStyle::fg(StyledColor::Magenta),
            HeadingLevel::H5 => SpanStyle::fg(StyledColor::Blue),
            HeadingLevel::H6 => SpanStyle::fg(StyledColor::Gray),
        };
        style.bold()
    }

    fn inline_style(&self) -> SpanStyle {
        let mut style = match self.heading {
            Some(level) => Self::heading_style(level),
            None => SpanStyle::new(),
        };
        if self.strong > 0 {
            style.bold = true;
        }
        if self.emphasis > 0 {
            style.italic = true;
        }
        if self.strike > 0 {
            style.crossed_out = true;
        }
        if !self.links.is_empty() {
            style.fg = Some(StyledColor::Blue);
            style.underline = true;
        }
        style
    }

    fn append_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.open();
        let style = self.inline_style();
        push_span(&mut self.current, text, style);
    }

    fn start_image(&mut self, dest_url: &str, title: &str) {
        self.flush();
        self.image_stack.push(ImageCapture {
            source: dest_url.to_owned(),
            title: (!title.is_empty()).then(|| title.to_owned()),
            alt: String::new(),
        });
    }

    fn finish_image(&mut self) {
        let Some(capture) = self.image_stack.pop() else {
            return;
        };
        self.flush();
        if self.images.len() < MAX_IMAGES_PER_DOC {
            let alt = capture.alt.trim().to_owned();
            let text = format!("[image: {alt}]");
            let line = self.lines.len();
            self.open();
            push_span(&mut self.current, &text, SpanStyle::new().dim());
            self.flush();
            let id = self.images.len();
            self.images.push(MarkdownImage {
                id,
                alt,
                source: capture.source,
                title: capture.title,
                line,
            });
        } else {
            self.open();
            push_span(
                &mut self.current,
                "[image limit reached]",
                SpanStyle::new().dim(),
            );
            self.flush();
        }
    }

    fn code_block_text(&mut self, text: &str) {
        let style = SpanStyle::fg(StyledColor::Cyan);
        let parts: Vec<&str> = text.split('\n').collect();
        for (index, part) in parts.iter().enumerate() {
            if index > 0 {
                self.flush();
            }
            let last = index + 1 == parts.len();
            if part.is_empty() {
                if index > 0 && !last {
                    self.open();
                    self.flush();
                }
                continue;
            }
            self.open();
            push_span(&mut self.current, part, style.clone());
        }
    }

    fn close_link(&mut self) {
        let Some(url) = self.links.pop() else {
            return;
        };
        if url.is_empty() {
            return;
        }
        let already = self.current.iter().any(|span| span.text.contains(&url));
        if already {
            return;
        }
        self.open();
        push_span(
            &mut self.current,
            &format!(" ({url})"),
            SpanStyle::new().dim(),
        );
    }

    fn item_prefix(&mut self) {
        self.flush();
        let depth = self.lists.len().saturating_sub(1);
        let indent = "  ".repeat(depth);
        let marker = match self.lists.last_mut() {
            Some(list) if list.ordered => {
                let number = list.next;
                list.next = list.next.saturating_add(1);
                format!("{indent}{number}. ")
            }
            _ => format!("{indent}• "),
        };
        self.pending_prefix = Some((marker, SpanStyle::fg(StyledColor::Cyan).bold()));
    }

    fn finish(mut self, truncated: bool) -> MarkdownDoc {
        self.flush();
        while self.lines.last().is_some_and(|line| line.is_empty()) {
            self.lines.pop();
        }
        if truncated && self.lines.len() >= MAX_MARKDOWN_LINES {
            self.lines.truncate(MAX_MARKDOWN_LINES - 1);
        }
        let line_count = self.lines.len();
        let mut images = std::mem::take(&mut self.images);
        images.retain(|image| image.line < line_count);
        if truncated {
            self.lines.push(vec![StyledSpan::styled(
                "… markdown preview truncated …",
                SpanStyle::new().dim(),
            )]);
        }
        MarkdownDoc {
            lines: self.lines,
            truncated,
            images,
        }
    }
}

pub fn render_markdown(text: &str) -> MarkdownDoc {
    let (source, mut truncated) = if text.len() > MAX_MARKDOWN_BYTES {
        let mut cut = MAX_MARKDOWN_BYTES;
        while cut > 0 && !text.is_char_boundary(cut) {
            cut -= 1;
        }
        (&text[..cut], true)
    } else {
        (text, false)
    };

    let mut options = Options::empty();
    options.insert(Options::ENABLE_TABLES);
    options.insert(Options::ENABLE_STRIKETHROUGH);
    options.insert(Options::ENABLE_TASKLISTS);

    let parser = Parser::new_ext(source, options);
    let mut renderer = Renderer::new();
    for event in parser {
        if renderer.lines.len() >= MAX_MARKDOWN_LINES {
            truncated = true;
            break;
        }
        match event {
            Event::Start(tag) => match tag {
                Tag::Paragraph => renderer.separate(),
                Tag::Heading { level, .. } => {
                    renderer.separate();
                    renderer.heading = Some(level);
                }
                Tag::BlockQuote(_) => {
                    renderer.separate();
                    renderer.blockquote = renderer.blockquote.saturating_add(1);
                }
                Tag::CodeBlock(CodeBlockKind::Fenced(_))
                | Tag::CodeBlock(CodeBlockKind::Indented) => {
                    renderer.separate();
                    renderer.flush();
                    renderer.in_code_block = true;
                }
                Tag::List(start) => {
                    renderer.separate();
                    renderer.flush();
                    renderer.lists.push(ListState {
                        ordered: start.is_some(),
                        next: start.unwrap_or(1),
                    });
                }
                Tag::Item => renderer.item_prefix(),
                Tag::Emphasis => renderer.emphasis = renderer.emphasis.saturating_add(1),
                Tag::Strong => renderer.strong = renderer.strong.saturating_add(1),
                Tag::Strikethrough => renderer.strike = renderer.strike.saturating_add(1),
                Tag::Link { dest_url, .. } => {
                    renderer.links.push(dest_url.to_string());
                }
                Tag::Image {
                    dest_url, title, ..
                } => {
                    renderer.start_image(&dest_url, &title);
                }
                Tag::Table(_) => {
                    renderer.separate();
                    renderer.flush();
                }
                Tag::TableHead | Tag::TableRow => {
                    renderer.flush();
                    renderer.table_cells = 0;
                }
                Tag::TableCell => {
                    if renderer.table_cells > 0 {
                        renderer.open();
                        push_span(&mut renderer.current, " | ", SpanStyle::new().dim());
                    }
                    renderer.table_cells += 1;
                }
                _ => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Paragraph => renderer.flush(),
                TagEnd::Heading(_) => {
                    renderer.flush();
                    renderer.heading = None;
                }
                TagEnd::BlockQuote(_) => {
                    renderer.flush();
                    renderer.blockquote = renderer.blockquote.saturating_sub(1);
                }
                TagEnd::CodeBlock => {
                    renderer.flush();
                    renderer.in_code_block = false;
                }
                TagEnd::List(_) => {
                    renderer.flush();
                    renderer.lists.pop();
                    renderer.separate();
                }
                TagEnd::Item => {
                    renderer.flush();
                    renderer.pending_prefix = None;
                }
                TagEnd::Emphasis => {
                    renderer.emphasis = renderer.emphasis.saturating_sub(1);
                }
                TagEnd::Strong => {
                    renderer.strong = renderer.strong.saturating_sub(1);
                }
                TagEnd::Strikethrough => {
                    renderer.strike = renderer.strike.saturating_sub(1);
                }
                TagEnd::Link => renderer.close_link(),
                TagEnd::Image => renderer.finish_image(),
                TagEnd::TableRow | TagEnd::TableHead => renderer.flush(),
                TagEnd::Table => {
                    renderer.flush();
                    renderer.separate();
                }
                _ => {}
            },
            Event::Text(text) => {
                if let Some(capture) = renderer.image_stack.last_mut() {
                    capture.alt.push_str(&text);
                } else if renderer.in_code_block {
                    renderer.code_block_text(&text);
                } else {
                    renderer.append_text(&text);
                }
            }
            Event::Code(code) => {
                if let Some(capture) = renderer.image_stack.last_mut() {
                    capture.alt.push_str(&code);
                } else {
                    renderer.open();
                    push_span(
                        &mut renderer.current,
                        &format!("`{code}`"),
                        SpanStyle::fg(StyledColor::Cyan),
                    );
                }
            }
            Event::InlineMath(text) | Event::DisplayMath(text) => {
                if let Some(capture) = renderer.image_stack.last_mut() {
                    capture.alt.push_str(&text);
                } else {
                    renderer.open();
                    push_span(
                        &mut renderer.current,
                        &text.to_string(),
                        SpanStyle::fg(StyledColor::Magenta),
                    );
                }
            }
            Event::Html(html) | Event::InlineHtml(html) => {
                if renderer.image_stack.is_empty() {
                    renderer.open();
                    let trimmed = html.trim_end_matches(['\r', '\n']);
                    push_span(&mut renderer.current, trimmed, SpanStyle::new().dim());
                    if html.ends_with('\n') {
                        renderer.flush();
                    }
                }
            }
            Event::FootnoteReference(label) => {
                renderer.open();
                push_span(
                    &mut renderer.current,
                    &format!("[^{label}]"),
                    SpanStyle::fg(StyledColor::Blue).underline(),
                );
            }
            Event::SoftBreak => {
                if let Some(capture) = renderer.image_stack.last_mut() {
                    capture.alt.push(' ');
                } else {
                    renderer.open();
                    push_span(&mut renderer.current, " ", SpanStyle::new());
                }
            }
            Event::HardBreak => {
                if let Some(capture) = renderer.image_stack.last_mut() {
                    capture.alt.push(' ');
                } else {
                    renderer.flush();
                }
            }
            Event::Rule => {
                renderer.separate();
                renderer.open();
                push_span(
                    &mut renderer.current,
                    "────────────────",
                    SpanStyle::new().dim(),
                );
                renderer.flush();
            }
            Event::TaskListMarker(checked) => {
                renderer.open();
                push_span(
                    &mut renderer.current,
                    if checked { "[x] " } else { "[ ] " },
                    SpanStyle::fg(StyledColor::Cyan).bold(),
                );
            }
        }
    }
    renderer.finish(truncated)
}

#[allow(dead_code)]
pub fn markdown_text(doc: &MarkdownDoc) -> String {
    doc.lines
        .iter()
        .map(line_text)
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_common_markdown_blocks_to_styled_lines() {
        let source = "\
# Title

A **bold** and *italic* and ~~gone~~ paragraph with `code` and [link](https://example.com).

- first
- second

1. one
2. two

> quoted text

```rust
fn main() {}
```
";
        let doc = render_markdown(source);
        assert!(!doc.truncated);
        let text = markdown_text(&doc);
        assert!(text.contains("Title"));
        assert!(text.contains("bold"));
        assert!(text.contains("italic"));
        assert!(text.contains("gone"));
        assert!(text.contains("`code`"));
        assert!(text.contains("link"));
        assert!(text.contains("https://example.com"));
        assert!(text.contains("• first"));
        assert!(text.contains("• second"));
        assert!(text.contains("1. one"));
        assert!(text.contains("2. two"));
        assert!(text.contains("│ quoted text"));
        assert!(text.contains("fn main() {}"));

        let heading = doc
            .lines
            .iter()
            .flat_map(|line| line.iter())
            .find(|span| span.text.contains("Title"))
            .unwrap();
        assert!(heading.style.bold);
        assert!(heading.style.fg.is_some());

        let bold = doc
            .lines
            .iter()
            .flat_map(|line| line.iter())
            .find(|span| span.text == "bold")
            .unwrap();
        assert!(bold.style.bold);

        let italic = doc
            .lines
            .iter()
            .flat_map(|line| line.iter())
            .find(|span| span.text == "italic")
            .unwrap();
        assert!(italic.style.italic);

        let link = doc
            .lines
            .iter()
            .flat_map(|line| line.iter())
            .find(|span| span.text.contains("link"))
            .unwrap();
        assert!(link.style.underline);
        assert!(link.style.fg.is_some());
    }

    #[test]
    fn caps_the_number_of_rendered_lines() {
        let source = "line\n\n".repeat(MAX_MARKDOWN_LINES + 50);
        let doc = render_markdown(&source);
        assert!(doc.truncated);
        assert!(doc.lines.len() <= MAX_MARKDOWN_LINES);
        assert!(
            doc.lines
                .last()
                .is_some_and(|line| line_text(line).contains("truncated"))
        );
    }

    #[test]
    fn caps_large_markdown_input() {
        let source = "a".repeat(MAX_MARKDOWN_BYTES + 100);
        let doc = render_markdown(&source);
        assert!(doc.truncated);
        assert!(!doc.lines.is_empty());
    }

    #[test]
    fn captures_image_alt_source_title_and_placeholder_without_link_style() {
        let source = "before ![alt *em* `code`](img.png \"Title\") after\n";
        let doc = render_markdown(source);
        assert_eq!(doc.images.len(), 1);
        let image = &doc.images[0];
        assert_eq!(image.id, 0);
        assert_eq!(image.alt, "alt em code");
        assert_eq!(image.source, "img.png");
        assert_eq!(image.title.as_deref(), Some("Title"));
        assert!(image.line < doc.lines.len());

        let text = markdown_text(&doc);
        assert!(text.contains("[image: alt em code]"), "{text}");
        assert!(!text.contains("img.png"), "no url suffix: {text}");
        let placeholder = &doc.lines[image.line];
        let placeholder_text = line_text(placeholder);
        assert!(placeholder_text.contains("[image: alt em code]"));
        for span in placeholder {
            assert!(span.style.dim);
            assert!(!span.style.underline);
            assert!(span.style.fg.is_none());
        }
    }

    #[test]
    fn images_use_dedicated_prefixed_placeholder_lines() {
        let source = "> ![quoted](q.png)\n\n- ![item](i.png)\n";
        let doc = render_markdown(source);
        assert_eq!(doc.images.len(), 2);
        let text = markdown_text(&doc);
        assert!(text.contains("│ [image: quoted]"), "{text}");
        assert!(text.contains("• [image: item]"), "{text}");
        for image in &doc.images {
            assert!(line_text(&doc.lines[image.line]).contains("[image:"));
        }
    }

    #[test]
    fn caps_images_per_document_and_marks_extra_lines() {
        let mut source = String::new();
        for index in 0..=MAX_IMAGES_PER_DOC {
            source.push_str(&format!("![img{index}](p{index}.png)\n\n"));
        }
        let doc = render_markdown(&source);
        assert_eq!(doc.images.len(), MAX_IMAGES_PER_DOC);
        for (index, image) in doc.images.iter().enumerate() {
            assert_eq!(image.id, index);
            assert_eq!(image.alt, format!("img{index}"));
        }
        let text = markdown_text(&doc);
        assert!(text.contains("[image: img0]"));
        assert!(text.contains("[image: img31]"));
        assert!(!text.contains("[image: img32]"));
        assert!(text.contains("[image limit reached]"), "{text}");
        assert!(doc.lines.iter().all(|line| line.len() <= 1));
    }

    #[test]
    fn drops_images_whose_placeholder_lines_are_truncated_away() {
        let mut renderer = Renderer::new();
        renderer.lines = vec![
            vec![StyledSpan::plain("[image: kept]")],
            vec![StyledSpan::plain("[image: gone]")],
        ];
        renderer.images = vec![
            MarkdownImage {
                id: 0,
                alt: "kept".into(),
                source: "a.png".into(),
                title: None,
                line: 0,
            },
            MarkdownImage {
                id: 1,
                alt: "gone".into(),
                source: "b.png".into(),
                title: None,
                line: 5,
            },
        ];
        let doc = renderer.finish(false);
        assert_eq!(doc.images.len(), 1);
        assert_eq!(doc.images[0].alt, "kept");

        let source = format!(
            "{}![late](late.png)\n",
            "line\n\n".repeat(MAX_MARKDOWN_LINES)
        );
        let doc = render_markdown(&source);
        assert!(doc.truncated);
        assert!(
            doc.images
                .iter()
                .all(|image| image.line < doc.lines.len())
        );
        assert!(
            doc.images
                .iter()
                .all(|image| !line_text(&doc.lines[image.line]).contains("truncated"))
        );
    }

    #[test]
    fn markdown_text_keeps_image_placeholder_alt_text() {
        let doc = render_markdown("![diagram](https://example.com/diagram.svg)\n");
        assert_eq!(markdown_text(&doc), "[image: diagram]");
    }
}
