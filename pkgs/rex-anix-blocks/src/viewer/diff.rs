//! Parsed unified diff rows and their display styles.

use serde::{Deserialize, Serialize};

use super::style::{SpanStyle, StyledColor};
use crate::git::DIFF_TRUNCATED_MARKER;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffKind {
    FileHeader,
    Hunk,
    Added,
    Removed,
    Context,
    Meta,
    Truncated,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffRow {
    pub old: Option<u64>,
    pub new: Option<u64>,
    pub kind: DiffKind,
    pub text: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffDoc {
    pub rows: Vec<DiffRow>,
    pub max_line: u64,
}

fn parse_hunk(text: &str) -> Option<(u64, u64)> {
    let rest = text.strip_prefix("@@ -")?;
    let (old, rest) = rest.split_once(" +")?;
    let (new, _) = rest.split_once(" @@")?;
    let old_start = old.split(',').next()?.parse::<u64>().ok()?;
    let new_start = new.split(',').next()?.parse::<u64>().ok()?;
    Some((old_start, new_start))
}

fn is_meta_line(line: &str) -> bool {
    const PREFIXES: [&str; 16] = [
        "index ",
        "new file mode ",
        "deleted file mode ",
        "old mode ",
        "new mode ",
        "similarity index ",
        "dissimilarity index ",
        "rename from ",
        "rename to ",
        "copy from ",
        "copy to ",
        "Binary files ",
        "GIT binary patch",
        "\\ No newline",
        "Submodule ",
        "mode change ",
    ];
    PREFIXES.iter().any(|prefix| line.starts_with(prefix))
}

pub fn parse_diff(text: &str) -> DiffDoc {
    let mut rows = Vec::new();
    let mut max_line = 0u64;
    let mut in_hunk = false;
    let mut next_old = 0u64;
    let mut next_new = 0u64;

    for line in text.lines() {
        if line.starts_with("diff --git ")
            || line.starts_with("diff --cc ")
            || line.starts_with("diff --combined ")
        {
            in_hunk = false;
            rows.push(DiffRow {
                old: None,
                new: None,
                kind: DiffKind::FileHeader,
                text: line.to_owned(),
            });
        } else if !in_hunk && (line.starts_with("--- ") || line.starts_with("+++ ")) {
            in_hunk = false;
            rows.push(DiffRow {
                old: None,
                new: None,
                kind: DiffKind::FileHeader,
                text: line.to_owned(),
            });
        } else if line.starts_with("@@") {
            if let Some((old, new)) = parse_hunk(line) {
                in_hunk = true;
                next_old = old;
                next_new = new;
            }
            rows.push(DiffRow {
                old: None,
                new: None,
                kind: DiffKind::Hunk,
                text: line.to_owned(),
            });
        } else if line == DIFF_TRUNCATED_MARKER {
            in_hunk = false;
            rows.push(DiffRow {
                old: None,
                new: None,
                kind: DiffKind::Truncated,
                text: line.to_owned(),
            });
        } else if is_meta_line(line) {
            rows.push(DiffRow {
                old: None,
                new: None,
                kind: DiffKind::Meta,
                text: line.to_owned(),
            });
        } else if line.is_empty() {
            rows.push(DiffRow {
                old: None,
                new: None,
                kind: DiffKind::Meta,
                text: String::new(),
            });
        } else if line.starts_with('+') {
            let number = in_hunk.then(|| {
                let current = next_new;
                next_new = next_new.saturating_add(1);
                max_line = max_line.max(current);
                current
            });
            rows.push(DiffRow {
                old: None,
                new: number,
                kind: DiffKind::Added,
                text: line.to_owned(),
            });
        } else if line.starts_with('-') {
            let number = in_hunk.then(|| {
                let current = next_old;
                next_old = next_old.saturating_add(1);
                max_line = max_line.max(current);
                current
            });
            rows.push(DiffRow {
                old: number,
                new: None,
                kind: DiffKind::Removed,
                text: line.to_owned(),
            });
        } else if line.starts_with(' ') {
            let old = in_hunk.then(|| {
                let current = next_old;
                next_old = next_old.saturating_add(1);
                max_line = max_line.max(current);
                current
            });
            let new = in_hunk.then(|| {
                let current = next_new;
                next_new = next_new.saturating_add(1);
                max_line = max_line.max(current);
                current
            });
            rows.push(DiffRow {
                old,
                new,
                kind: DiffKind::Context,
                text: line.to_owned(),
            });
        } else {
            rows.push(DiffRow {
                old: None,
                new: None,
                kind: DiffKind::Meta,
                text: line.to_owned(),
            });
        }
    }
    DiffDoc { rows, max_line }
}

pub fn row_style(kind: DiffKind, text: &str) -> SpanStyle {
    match kind {
        DiffKind::FileHeader => {
            if text.starts_with("--- ") {
                SpanStyle::fg(StyledColor::Red).bold()
            } else if text.starts_with("+++ ") {
                SpanStyle::fg(StyledColor::Green).bold()
            } else {
                SpanStyle::fg(StyledColor::Yellow).bold()
            }
        }
        DiffKind::Hunk => SpanStyle::fg(StyledColor::Cyan).bold(),
        DiffKind::Added => SpanStyle::fg(StyledColor::Green),
        DiffKind::Removed => SpanStyle::fg(StyledColor::Red),
        DiffKind::Context => SpanStyle::new(),
        DiffKind::Meta => SpanStyle::new().dim().italic(),
        DiffKind::Truncated => SpanStyle::fg(StyledColor::Yellow).bold(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracks_hunk_line_numbers_and_row_kinds() {
        let text = "\
diff --git a/a.txt b/a.txt
index 111..222 100644
--- a/a.txt
+++ b/a.txt
@@ -3,3 +3,4 @@ fn
 keep
-old
+new
+extra
 end
\\ No newline at end of file
";
        let doc = parse_diff(text);
        assert_eq!(doc.rows.len(), 11);
        assert_eq!(doc.rows[0].kind, DiffKind::FileHeader);
        assert_eq!(doc.rows[1].kind, DiffKind::Meta);
        assert_eq!(doc.rows[2].kind, DiffKind::FileHeader);
        assert_eq!(doc.rows[3].kind, DiffKind::FileHeader);
        assert_eq!(doc.rows[4].kind, DiffKind::Hunk);
        assert_eq!(doc.rows[5].kind, DiffKind::Context);
        assert_eq!((doc.rows[5].old, doc.rows[5].new), (Some(3), Some(3)));
        assert_eq!(doc.rows[6].kind, DiffKind::Removed);
        assert_eq!((doc.rows[6].old, doc.rows[6].new), (Some(4), None));
        assert_eq!(doc.rows[7].kind, DiffKind::Added);
        assert_eq!((doc.rows[7].old, doc.rows[7].new), (None, Some(4)));
        assert_eq!(doc.rows[8].kind, DiffKind::Added);
        assert_eq!((doc.rows[8].old, doc.rows[8].new), (None, Some(5)));
        assert_eq!(doc.rows[9].kind, DiffKind::Context);
        assert_eq!((doc.rows[9].old, doc.rows[9].new), (Some(5), Some(6)));
        assert_eq!(doc.rows[10].kind, DiffKind::Meta);
        assert_eq!(doc.max_line, 6);
        assert_eq!(doc.rows[7].text, "+new");
    }

    #[test]
    fn treats_header_like_content_inside_hunks_as_changes() {
        let text = "\
diff --git a/q.sql b/q.sql
--- a/q.sql
+++ b/q.sql
@@ -1,3 +1,3 @@
 keep
--- old comment
+++ new comment
 end
";
        let doc = parse_diff(text);
        let kinds: Vec<DiffKind> = doc.rows.iter().map(|row| row.kind).collect();
        assert_eq!(
            kinds,
            vec![
                DiffKind::FileHeader,
                DiffKind::FileHeader,
                DiffKind::FileHeader,
                DiffKind::Hunk,
                DiffKind::Context,
                DiffKind::Removed,
                DiffKind::Added,
                DiffKind::Context,
            ]
        );
        assert_eq!(doc.rows[5].text, "--- old comment");
        assert_eq!((doc.rows[5].old, doc.rows[5].new), (Some(2), None));
        assert_eq!(doc.rows[6].text, "+++ new comment");
        assert_eq!((doc.rows[6].old, doc.rows[6].new), (None, Some(2)));
        assert_eq!((doc.rows[7].old, doc.rows[7].new), (Some(3), Some(3)));
        assert_eq!(doc.max_line, 3);
    }

    #[test]
    fn marks_the_truncation_marker_as_a_row() {
        let doc = parse_diff("@@ -1 +1 @@\n-a\n+b\n… diff truncated …\n");
        assert_eq!(doc.rows.last().unwrap().kind, DiffKind::Truncated);
    }

    #[test]
    fn keeps_truncation_like_hunk_content_as_changes() {
        let text = "\
diff --git a/a.txt b/a.txt
--- a/a.txt
+++ b/a.txt
@@ -1,3 +1,3 @@
 diff truncated
+diff truncated
-diff truncated
";
        let doc = parse_diff(text);
        let kinds: Vec<DiffKind> = doc.rows.iter().map(|row| row.kind).collect();
        assert_eq!(
            kinds,
            vec![
                DiffKind::FileHeader,
                DiffKind::FileHeader,
                DiffKind::FileHeader,
                DiffKind::Hunk,
                DiffKind::Context,
                DiffKind::Added,
                DiffKind::Removed,
            ]
        );
        assert_eq!(doc.rows[4].text, " diff truncated");
        assert_eq!((doc.rows[4].old, doc.rows[4].new), (Some(1), Some(1)));
        assert_eq!(doc.rows[5].text, "+diff truncated");
        assert_eq!((doc.rows[5].old, doc.rows[5].new), (None, Some(2)));
        assert_eq!(doc.rows[6].text, "-diff truncated");
        assert_eq!((doc.rows[6].old, doc.rows[6].new), (Some(2), None));
        assert_eq!(doc.max_line, 2);
    }
}
