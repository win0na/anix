//! Case-insensitive subsequence matching and scoring for the tree finder.
//!
//! The scoring follows IntelliJ's Go to File style: a contiguous match in the
//! file name is best, word starts and runs score higher, and shorter paths win
//! ties.

const BOUNDARY: [char; 5] = ['/', '_', '-', '.', ' '];

#[derive(Clone, Debug, PartialEq)]
pub struct FuzzyMatch {
    pub score: f64,
    pub positions: Vec<usize>,
}

fn lower_char(ch: char) -> char {
    let mut lower = ch.to_lowercase();
    let first = lower.next().unwrap_or(ch);
    if lower.next().is_some() { ch } else { first }
}

fn find_slice(haystack: &[char], needle: &[char]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    if needle.len() > haystack.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// Matches `query` as a case-insensitive subsequence of `path`. An empty query
/// matches every path with score 0. `positions` are character indices into
/// `path`.
pub fn fuzzy(query: &str, path: &str) -> Option<FuzzyMatch> {
    if query.is_empty() {
        return Some(FuzzyMatch {
            score: 0.0,
            positions: Vec::new(),
        });
    }
    let path_chars: Vec<char> = path.chars().collect();
    let lp: Vec<char> = path_chars.iter().map(|ch| lower_char(*ch)).collect();
    let q: Vec<char> = query.chars().map(lower_char).collect();
    let name_at = lp
        .iter()
        .rposition(|ch| *ch == '/')
        .map(|index| index + 1)
        .unwrap_or(0);

    let mut positions: Vec<usize> = Vec::new();
    let mut contiguous = false;
    if let Some(k) = find_slice(&lp[name_at..], &q) {
        positions.extend(name_at + k..name_at + k + q.len());
        contiguous = true;
    } else if let Some(k) = find_slice(&lp, &q) {
        positions.extend(k..k + q.len());
        contiguous = true;
    } else {
        let mut end = lp.len();
        for ch in q.iter().rev() {
            let found = lp[..end].iter().rposition(|candidate| candidate == ch)?;
            positions.push(found);
            end = found;
        }
        positions.reverse();
    }

    let mut score = 0.0;
    let mut previous: Option<usize> = None;
    for &position in &positions {
        let mut points = 1.0;
        if previous.is_some_and(|prev| position == prev + 1) {
            points += 5.0;
        }
        if position == 0
            || BOUNDARY.contains(&lp[position - 1])
            || (path_chars[position].is_uppercase() && path_chars[position - 1].is_lowercase())
        {
            points += 4.0;
        }
        if position >= name_at {
            points += 2.0;
        }
        score += points;
        previous = Some(position);
    }
    if lp[name_at..].starts_with(&q) {
        score += 25.0;
    } else if contiguous && positions.first().is_some_and(|&first| first >= name_at) {
        score += 12.0;
    }
    let length = path_chars.len() as f64;
    let slashes = path_chars.iter().filter(|ch| **ch == '/').count() as f64;
    Some(FuzzyMatch {
        score: score - length * 0.05 - slashes * 0.5,
        positions,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_case_insensitively_and_prefers_file_names() {
        let empty = fuzzy("", "src/main.rs").unwrap();
        assert_eq!(empty.score, 0.0);
        assert!(empty.positions.is_empty());

        let exact_name = fuzzy("README", "docs/readme.md");
        assert!(exact_name.is_some());
        let name = fuzzy("readme", "README.md").unwrap();
        assert_eq!(name.positions, vec![0, 1, 2, 3, 4, 5]);
        let nested = fuzzy("readme", "docs/README.md").unwrap();
        assert!(name.score > nested.score);
    }

    #[test]
    fn matches_scattered_subsequences_in_order() {
        let matched = fuzzy("kdomday", "kernel/domain/Day.java").unwrap();
        assert_eq!(matched.positions.len(), 7);
        let chars: Vec<char> = "kernel/domain/Day.java".chars().collect();
        let found: String = matched
            .positions
            .iter()
            .map(|&index| chars[index].to_ascii_lowercase())
            .collect();
        assert_eq!(found, "kdomday");
        for pair in matched.positions.windows(2) {
            assert!(pair[0] < pair[1]);
        }
        assert!(fuzzy("zzz", "kernel/domain/Day.java").is_none());
        assert!(fuzzy("bd", "abcd").is_some());
        assert!(fuzzy("dc", "abcd").is_none());
    }

    #[test]
    fn contiguous_matches_outscore_scattered_ones() {
        let contiguous = fuzzy("main", "src/main.rs").unwrap();
        let scattered = fuzzy("main", "src/m_a_i_n.rs").unwrap();
        assert!(contiguous.score > scattered.score);
        let shorter = fuzzy("main", "main.rs").unwrap();
        let longer = fuzzy("main", "deep/nested/dir/main.rs").unwrap();
        assert!(shorter.score > longer.score);
    }
}
