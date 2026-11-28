//! Turning foreign names into gammity ids (`^[a-z0-9][a-z0-9_-]{0,63}$`) that are unique.

use std::collections::HashSet;

/// Longest id gammity accepts.
const MAX_LEN: usize = 64;

/// `raw` as a gammity id: lowercase ASCII letters and digits are kept, `_` and `-` are kept,
/// every other run of characters becomes one `-`, leading and trailing separators are
/// removed and the result is cut to 64 characters. `None` when nothing usable is left.
pub(crate) fn sanitize(raw: &str) -> Option<String> {
    let mut out = String::with_capacity(raw.len());
    let mut pending_dash = false;
    for c in raw.chars() {
        let c = c.to_ascii_lowercase();
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            if pending_dash && !out.is_empty() {
                out.push('-');
            }
            pending_dash = false;
            out.push(c);
        } else if c == '_' && !out.is_empty() && !pending_dash {
            out.push(c);
        } else {
            pending_dash = true;
        }
    }
    let trimmed = out.trim_end_matches(['-', '_']);
    let mut id: String = trimmed.chars().take(MAX_LEN).collect();
    while id.ends_with(['-', '_']) {
        id.pop();
    }
    (!id.is_empty()).then_some(id)
}

/// Hands out unique ids within one namespace.
#[derive(Debug, Default)]
pub(crate) struct IdSet {
    taken: HashSet<String>,
}

impl IdSet {
    /// An id set that already contains `ids`.
    pub(crate) fn with(ids: impl IntoIterator<Item = String>) -> Self {
        Self {
            taken: ids.into_iter().collect(),
        }
    }

    /// Whether `id` is taken.
    pub(crate) fn contains(&self, id: &str) -> bool {
        self.taken.contains(id)
    }

    /// The sanitized `raw` (or `fallback` when nothing usable is left), made unique with a
    /// `-2`, `-3`, ... suffix, and reserved.
    pub(crate) fn claim(&mut self, raw: &str, fallback: &str) -> String {
        let base = sanitize(raw)
            .or_else(|| sanitize(fallback))
            .unwrap_or_else(|| "item".to_owned());
        self.claim_exact(&base)
    }

    /// `base` (already a valid id) made unique and reserved.
    pub(crate) fn claim_exact(&mut self, base: &str) -> String {
        if self.taken.insert(base.to_owned()) {
            return base.to_owned();
        }
        for n in 2.. {
            let suffix = format!("-{n}");
            let head: String = base.chars().take(MAX_LEN - suffix.len()).collect();
            let candidate = format!("{}{suffix}", head.trim_end_matches(['-', '_']));
            if self.taken.insert(candidate.clone()) {
                return candidate;
            }
        }
        unreachable!("the integers do not run out")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_keeps_valid_ids_and_cleans_the_rest() {
        assert_eq!(sanitize("z0ga").as_deref(), Some("z0ga"));
        assert_eq!(sanitize("NPO 1 HD").as_deref(), Some("npo-1-hd"));
        assert_eq!(
            sanitize("  L1 TV | Omroep ").as_deref(),
            Some("l1-tv-omroep")
        );
        assert_eq!(sanitize("__x__").as_deref(), Some("x"));
        assert_eq!(sanitize("é").as_deref(), None);
        assert_eq!(sanitize(&"a".repeat(80)).map(|s| s.len()), Some(64));
    }

    #[test]
    fn claim_makes_ids_unique() {
        let mut ids = IdSet::default();
        assert_eq!(ids.claim("News", "s"), "news");
        assert_eq!(ids.claim("news", "s"), "news-2");
        assert_eq!(ids.claim("NEWS", "s"), "news-3");
        assert_eq!(ids.claim("???", "stream"), "stream");
        let long = "b".repeat(64);
        assert_eq!(ids.claim(&long, "s"), long);
        let second = ids.claim(&long, "s");
        assert_eq!(second.len(), 64);
        assert!(second.ends_with("-2"));
    }
}
