//! A small line diff in the unified format, for `gammity config convert-nodes`.
//!
//! Config files are a few thousand lines at most and the lines that change are a few hundred,
//! so the common start and end are cut off and the lines in between are compared with a
//! longest-common-subsequence table. A change too big for the table is shown as the old lines
//! followed by the new ones: still a correct diff, just a noisy one.

/// What happens to one line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tag {
    /// Unchanged.
    Keep,
    /// Only in the old text.
    Del,
    /// Only in the new text.
    Add,
}

/// The cells the table may have (one `u16` each).
const MAX_CELLS: usize = 16_000_000;

/// The line by line script that turns `old` into `new`.
#[must_use]
pub fn script<'a>(old: &[&'a str], new: &[&'a str]) -> Vec<(Tag, &'a str)> {
    let start = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let end = old[start..]
        .iter()
        .rev()
        .zip(new[start..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let (a, b) = (&old[start..old.len() - end], &new[start..new.len() - end]);
    let mut out: Vec<(Tag, &str)> = old[..start].iter().map(|l| (Tag::Keep, *l)).collect();
    out.extend(middle(a, b));
    out.extend(old[old.len() - end..].iter().map(|l| (Tag::Keep, *l)));
    out
}

fn middle<'a>(a: &[&'a str], b: &[&'a str]) -> Vec<(Tag, &'a str)> {
    let replace = |a: &[&'a str], b: &[&'a str]| {
        a.iter()
            .map(|l| (Tag::Del, *l))
            .chain(b.iter().map(|l| (Tag::Add, *l)))
            .collect()
    };
    if a.is_empty() || b.is_empty() {
        return replace(a, b);
    }
    let width = b.len() + 1;
    if (a.len() + 1).saturating_mul(width) > MAX_CELLS
        || a.len() >= usize::from(u16::MAX)
        || b.len() >= usize::from(u16::MAX)
    {
        return replace(a, b);
    }
    // lcs[i][j]: the length of the common subsequence of a[i..] and b[j..].
    let mut lcs = vec![0u16; (a.len() + 1) * width];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            lcs[i * width + j] = if a[i] == b[j] {
                lcs[(i + 1) * width + j + 1] + 1
            } else {
                lcs[(i + 1) * width + j].max(lcs[i * width + j + 1])
            };
        }
    }
    let mut out = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        if a[i] == b[j] {
            out.push((Tag::Keep, a[i]));
            i += 1;
            j += 1;
        } else if lcs[(i + 1) * width + j] >= lcs[i * width + j + 1] {
            out.push((Tag::Del, a[i]));
            i += 1;
        } else {
            out.push((Tag::Add, b[j]));
            j += 1;
        }
    }
    out.extend(a[i..].iter().map(|l| (Tag::Del, *l)));
    out.extend(b[j..].iter().map(|l| (Tag::Add, *l)));
    out
}

/// One hunk of a unified diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hunk<'a> {
    /// First line in the old text (1-based) and how many lines the hunk covers there.
    pub old: (usize, usize),
    /// The same in the new text.
    pub new: (usize, usize),
    /// The lines.
    pub lines: Vec<(Tag, &'a str)>,
}

impl Hunk<'_> {
    /// The `@@ -a,b +c,d @@` line.
    #[must_use]
    pub fn header(&self) -> String {
        format!(
            "@@ -{},{} +{},{} @@",
            self.old.0, self.old.1, self.new.0, self.new.1
        )
    }
}

/// The hunks of the diff between two texts, with `context` unchanged lines around each change.
/// Empty when the texts are the same.
#[must_use]
pub fn hunks<'a>(old: &'a str, new: &'a str, context: usize) -> Vec<Hunk<'a>> {
    let old_lines: Vec<&str> = old.lines().collect();
    let new_lines: Vec<&str> = new.lines().collect();
    let script = script(&old_lines, &new_lines);
    let changed: Vec<usize> = script
        .iter()
        .enumerate()
        .filter(|(_, (t, _))| *t != Tag::Keep)
        .map(|(i, _)| i)
        .collect();
    let mut out = Vec::new();
    let mut k = 0;
    while k < changed.len() {
        // A hunk runs over changes that are closer than twice the context.
        let first = changed[k];
        let mut last = first;
        while k + 1 < changed.len() && changed[k + 1] - last <= 2 * context + 1 {
            k += 1;
            last = changed[k];
        }
        k += 1;
        let from = first.saturating_sub(context);
        let to = (last + context + 1).min(script.len());
        let (mut old_at, mut new_at) = (1, 1);
        for (tag, _) in &script[..from] {
            if *tag != Tag::Add {
                old_at += 1;
            }
            if *tag != Tag::Del {
                new_at += 1;
            }
        }
        let lines = script[from..to].to_vec();
        let old_n = lines.iter().filter(|(t, _)| *t != Tag::Add).count();
        let new_n = lines.iter().filter(|(t, _)| *t != Tag::Del).count();
        out.push(Hunk {
            old: (if old_n == 0 { old_at - 1 } else { old_at }, old_n),
            new: (if new_n == 0 { new_at - 1 } else { new_at }, new_n),
            lines,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply(old: &str, new: &str) -> String {
        let old_lines: Vec<&str> = old.lines().collect();
        let new_lines: Vec<&str> = new.lines().collect();
        script(&old_lines, &new_lines)
            .into_iter()
            .filter(|(t, _)| *t != Tag::Del)
            .map(|(_, l)| format!("{l}\n"))
            .collect()
    }

    #[test]
    fn the_script_rebuilds_the_new_text() {
        for (old, new) in [
            ("a\nb\nc\n", "a\nb\nc\n"),
            ("a\nb\nc\n", "a\nc\n"),
            ("a\nb\nc\n", "a\nx\nb\nc\ny\n"),
            ("", "a\n"),
            ("a\n", ""),
            ("a\nb\nc\nd\ne\n", "e\nd\nc\nb\na\n"),
        ] {
            assert_eq!(apply(old, new), new, "{old:?} -> {new:?}");
        }
    }

    #[test]
    fn a_hunk_has_its_context_and_its_numbers() {
        let old = "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12\n";
        let new = "1\n2\n3\n4\nfive\n6\n7\n8\n9\n10\n11\n12\n";
        let h = hunks(old, new, 2);
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].header(), "@@ -3,5 +3,5 @@");
        assert_eq!(
            h[0].lines
                .iter()
                .filter(|(t, _)| *t != Tag::Keep)
                .collect::<Vec<_>>(),
            [&(Tag::Del, "5"), &(Tag::Add, "five")]
        );
        assert!(hunks(old, old, 3).is_empty());
    }

    #[test]
    fn far_apart_changes_are_two_hunks_and_near_ones_are_one() {
        let old: String = (1..=30).map(|n| format!("{n}\n")).collect();
        let far = old
            .replace("\n3\n", "\nthree\n")
            .replace("\n27\n", "\n27x\n");
        assert_eq!(hunks(&old, &far, 3).len(), 2);
        let near = old.replace("\n3\n", "\nthree\n").replace("\n7\n", "\n7x\n");
        assert_eq!(hunks(&old, &near, 3).len(), 1);
    }

    #[test]
    fn an_insertion_at_the_start_and_a_deletion_at_the_end() {
        let h = hunks("b\nc\n", "a\nb\nc\n", 3);
        assert_eq!(h[0].header(), "@@ -1,2 +1,3 @@");
        let h = hunks("a\n", "", 3);
        assert_eq!(h[0].header(), "@@ -1,1 +0,0 @@");
    }
}
