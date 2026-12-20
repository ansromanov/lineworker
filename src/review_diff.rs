//! Where a review's inline comment may sit: the new-side lines of the hunks of a diff.

use std::collections::BTreeMap;

/// The lines of the new side of a diff a comment may sit on: per path, inclusive ranges, one for
/// each hunk (its context lines too: GitHub takes a comment on any line of a hunk).
pub type DiffLines = BTreeMap<String, Vec<(u64, u64)>>;

/// The new-side line ranges of the hunks of a unified `diff`. A deleted file has none; a path
/// that git quotes (odd characters) is left out, so it never gets an inline comment.
pub fn diff_lines(diff: &str) -> DiffLines {
    let mut out = DiffLines::new();
    let mut path: Option<&str> = None;
    // Lines of the current hunk still to read, old and new side.
    let (mut old_left, mut new_left) = (0u64, 0u64);
    for line in diff.lines() {
        if old_left > 0 || new_left > 0 {
            match line.as_bytes().first() {
                Some(b'-') => old_left = old_left.saturating_sub(1),
                Some(b'+') => new_left = new_left.saturating_sub(1),
                Some(b'\\') => {}
                _ => {
                    old_left = old_left.saturating_sub(1);
                    new_left = new_left.saturating_sub(1);
                }
            }
            continue;
        }
        if line.starts_with("diff --git ") {
            path = None;
        } else if let Some(p) = line.strip_prefix("+++ ") {
            path = p.strip_prefix("b/").map(|p| p.trim_end_matches('\t'));
        } else if let Some(h) = line.strip_prefix("@@ -") {
            let mut parts = h.split(' ');
            let count = |s: Option<&str>, at: &str| -> Option<(u64, u64)> {
                let s = s?.trim_start_matches(at);
                let (a, b) = s.split_once(',').unwrap_or((s, "1"));
                Some((a.parse().ok()?, b.parse().ok()?))
            };
            let (Some((_, old)), Some((new_at, new))) =
                (count(parts.next(), "-"), count(parts.next(), "+"))
            else {
                continue;
            };
            (old_left, new_left) = (old, new);
            if let (Some(p), true) = (path, new > 0) {
                out.entry(p.to_string())
                    .or_default()
                    .push((new_at, new_at + new - 1));
            }
        }
    }
    out
}

/// Whether `path:line` lies inside a hunk of `lines`.
pub fn in_diff(lines: &DiffLines, path: &str, line: u64) -> bool {
    lines
        .get(path)
        .is_some_and(|r| r.iter().any(|(a, b)| (*a..=*b).contains(&line)))
}
