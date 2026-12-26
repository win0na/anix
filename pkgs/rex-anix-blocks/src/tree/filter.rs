//! Visible-row filters, selection lookup and finder results for the tree.

use crate::git::{StatusKind, StatusReport};
use crate::tree::TreeRow;
use crate::tree::fuzzy::fuzzy;

/// Path relative to `root` with `/` separators; the root itself is "".
pub fn rel_path(root: &str, path: &str) -> String {
    let trimmed = root.trim_end_matches('/');
    if trimmed.is_empty() {
        return path.trim_start_matches('/').to_owned();
    }
    if let Some(rest) = path.strip_prefix(trimmed) {
        if rest.is_empty() {
            return String::new();
        }
        if let Some(rest) = rest.strip_prefix('/') {
            return rest.to_owned();
        }
    }
    path.to_owned()
}

/// Joins `root` and a relative path without doubling slashes.
pub fn abs_path(root: &str, rel: &str) -> String {
    if rel.is_empty() {
        return if root.is_empty() {
            "/".to_owned()
        } else {
            root.to_owned()
        };
    }
    let trimmed = root.trim_end_matches('/');
    if trimmed.is_empty() {
        format!("/{rel}")
    } else {
        format!("{trimmed}/{rel}")
    }
}

/// Whether a row is visible under the ignored and changes-only filters.
pub fn is_visible(
    status: &StatusReport,
    rel: &str,
    is_dir: bool,
    changes_only: bool,
    show_ignored: bool,
) -> bool {
    let (kind, _) = status.lookup(rel, is_dir);
    if kind == Some(StatusKind::Ignored) && !show_ignored {
        return false;
    }
    if changes_only {
        return matches!(kind, Some(kind) if kind != StatusKind::Ignored);
    }
    true
}

/// Indices into `rows` of the rows visible under the current filters.
pub fn visible_indices(
    rows: &[TreeRow],
    root: &str,
    status: &StatusReport,
    changes_only: bool,
    show_ignored: bool,
) -> Vec<usize> {
    rows.iter()
        .enumerate()
        .filter_map(|(index, row)| {
            let rel = rel_path(root, &row.path);
            let is_dir = row.kind == "directory";
            is_visible(status, &rel, is_dir, changes_only, show_ignored).then_some(index)
        })
        .collect()
}

/// Position in the visible list for the selection, falling back to the first
/// visible row like the tree always did.
pub fn effective_visible_pos(
    rows: &[TreeRow],
    visible: &[usize],
    selection: Option<&str>,
) -> Option<usize> {
    if visible.is_empty() {
        return None;
    }
    if let Some(selection) = selection
        && let Some(position) = visible
            .iter()
            .position(|&index| rows.get(index).is_some_and(|row| row.path == selection))
    {
        return Some(position);
    }
    Some(0)
}

/// The selection adjusted to a visible row, or None when nothing is visible.
pub fn normalized_selection(
    rows: &[TreeRow],
    visible: &[usize],
    selection: Option<&str>,
) -> Option<String> {
    effective_visible_pos(rows, visible, selection)
        .and_then(|position| visible.get(position))
        .and_then(|&index| rows.get(index))
        .map(|row| row.path.clone())
}

#[derive(Clone, Debug, PartialEq)]
pub struct FinderHit {
    pub row_index: usize,
    pub score: f64,
    pub positions: Vec<usize>,
}

/// Fuzzy matches among the currently visible rows. With an empty query the
/// tree's own order is kept; otherwise higher scores come first, then shorter
/// paths.
pub fn finder_hits(rows: &[TreeRow], visible: &[usize], root: &str, query: &str) -> Vec<FinderHit> {
    let mut hits = Vec::new();
    for &row_index in visible {
        let Some(row) = rows.get(row_index) else {
            continue;
        };
        let rel = rel_path(root, &row.path);
        if query.is_empty() {
            hits.push(FinderHit {
                row_index,
                score: 0.0,
                positions: Vec::new(),
            });
        } else if let Some(found) = fuzzy(query, &rel) {
            hits.push(FinderHit {
                row_index,
                score: found.score,
                positions: found.positions,
            });
        }
    }
    if !query.is_empty() {
        hits.sort_by(|a, b| {
            b.score.total_cmp(&a.score).then_with(|| {
                rel_path(root, &rows[a.row_index].path)
                    .cmp(&rel_path(root, &rows[b.row_index].path))
            })
        });
    }
    hits
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::StatusEntry;
    use std::collections::{BTreeMap, BTreeSet};

    fn row(path: &str, kind: &str) -> TreeRow {
        TreeRow {
            path: path.to_owned(),
            name: path.rsplit('/').next().unwrap_or(path).to_owned(),
            kind: kind.to_owned(),
            depth: path.matches('/').count().saturating_sub(1),
            expanded: false,
            deleted: false,
        }
    }

    fn entry(kind: StatusKind, code: &str) -> StatusEntry {
        StatusEntry {
            kind,
            code: code.to_owned(),
        }
    }

    fn sample() -> (Vec<TreeRow>, StatusReport) {
        let rows = vec![
            row("/repo/src", "directory"),
            row("/repo/src/main.rs", "file"),
            row("/repo/plain", "directory"),
            row("/repo/plain/readme.md", "file"),
            row("/repo/ignored", "directory"),
            row("/repo/ignored/x.log", "file"),
            row("/repo/untracked.txt", "file"),
            row("/repo/deleted.txt", "file"),
        ];
        let mut files = BTreeMap::new();
        files.insert("src/main.rs".into(), entry(StatusKind::Modified, " M"));
        files.insert("untracked.txt".into(), entry(StatusKind::Unversioned, "??"));
        files.insert("deleted.txt".into(), entry(StatusKind::Deleted, " D"));
        let mut dirs = BTreeMap::new();
        dirs.insert("ignored".into(), entry(StatusKind::Ignored, "!!"));
        let dirty = BTreeSet::from(["src".to_owned()]);
        let status = StatusReport {
            is_repo: true,
            files,
            dirs,
            dirty,
            ..StatusReport::default()
        };
        (rows, status)
    }

    #[test]
    fn computes_relative_and_absolute_paths() {
        assert_eq!(rel_path("/repo", "/repo/src/a.rs"), "src/a.rs");
        assert_eq!(rel_path("/repo/", "/repo/src/a.rs"), "src/a.rs");
        assert_eq!(rel_path("/", "/src/a.rs"), "src/a.rs");
        assert_eq!(rel_path("/repo", "/repo2/a.rs"), "/repo2/a.rs");
        assert_eq!(abs_path("/repo", "src/a.rs"), "/repo/src/a.rs");
        assert_eq!(abs_path("/", "src/a.rs"), "/src/a.rs");
        assert_eq!(abs_path("/repo", ""), "/repo");
    }

    #[test]
    fn filters_ignored_and_changed_rows() {
        let (rows, status) = sample();
        let all = visible_indices(&rows, "/repo", &status, false, true);
        assert_eq!(all, vec![0, 1, 2, 3, 4, 5, 6, 7]);

        let no_ignored = visible_indices(&rows, "/repo", &status, false, false);
        assert_eq!(no_ignored, vec![0, 1, 2, 3, 6, 7]);

        let changed = visible_indices(&rows, "/repo", &status, true, true);
        assert_eq!(changed, vec![0, 1, 6, 7]);

        let changed_no_ignored = visible_indices(&rows, "/repo", &status, true, false);
        assert_eq!(changed_no_ignored, vec![0, 1, 6, 7]);
    }

    #[test]
    fn computes_selection_positions_and_fallbacks() {
        let (rows, status) = sample();
        let visible = visible_indices(&rows, "/repo", &status, false, true);
        assert_eq!(
            effective_visible_pos(&rows, &visible, Some("/repo/plain/readme.md")),
            Some(3)
        );
        assert_eq!(
            effective_visible_pos(&rows, &visible, Some("/repo/missing")),
            Some(0)
        );
        assert_eq!(effective_visible_pos(&rows, &[], Some("/repo/src")), None);
        assert_eq!(
            normalized_selection(&rows, &visible, Some("/repo/ignored/x.log")),
            Some("/repo/ignored/x.log".into())
        );
        let filtered = visible_indices(&rows, "/repo", &status, true, true);
        assert_eq!(
            normalized_selection(&rows, &filtered, Some("/repo/plain/readme.md")),
            Some("/repo/src".into())
        );
        assert_eq!(normalized_selection(&rows, &[], None), None);
    }

    #[test]
    fn finder_filters_visible_rows_with_fuzzy_scores() {
        let (rows, status) = sample();
        let visible = visible_indices(&rows, "/repo", &status, false, false);
        let hits = finder_hits(&rows, &visible, "/repo", "readme");
        assert_eq!(hits.len(), 1);
        assert_eq!(rows[hits[0].row_index].path, "/repo/plain/readme.md");
        assert_eq!(hits[0].positions.len(), 6);

        let all = finder_hits(&rows, &visible, "/repo", "");
        let paths: Vec<&str> = all
            .iter()
            .map(|hit| rows[hit.row_index].path.as_str())
            .collect();
        assert_eq!(
            paths,
            vec![
                "/repo/src",
                "/repo/src/main.rs",
                "/repo/plain",
                "/repo/plain/readme.md",
                "/repo/untracked.txt",
                "/repo/deleted.txt"
            ]
        );

        let changed = visible_indices(&rows, "/repo", &status, true, true);
        let hits = finder_hits(&rows, &changed, "/repo", "txt");
        let paths: Vec<&str> = hits
            .iter()
            .map(|hit| rows[hit.row_index].path.as_str())
            .collect();
        assert!(paths.contains(&"/repo/untracked.txt"));
        assert!(paths.contains(&"/repo/deleted.txt"));
        assert!(!paths.contains(&"/repo/ignored/x.log"));
        assert!(finder_hits(&rows, &visible, "/repo", "zzzz").is_empty());
    }
}
