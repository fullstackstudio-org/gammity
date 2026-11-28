//! Channel id replacement tables (`id_map`).
//!
//! The order is fixed and documented in the config model: the `id_map` of the source first,
//! then the global `epg.id_map`, then (for exports) the `id_map` of the export. Every table is
//! applied once to the result of the previous one; a table never chains with itself, so
//! `{"a": "b", "b": "c"}` renames `a` to `b` and `b` to `c`, not `a` to `c`.

use std::borrow::Cow;
use std::collections::BTreeMap;

/// A replacement table: old id to new id.
pub type IdTable = BTreeMap<String, String>;

/// Applies `tables` in order to `id`.
#[must_use]
pub fn apply_tables<'a>(id: &'a str, tables: &[&IdTable]) -> Cow<'a, str> {
    let mut current: Cow<'a, str> = Cow::Borrowed(id);
    for table in tables {
        if let Some(new) = table.get(current.as_ref()) {
            current = Cow::Owned(new.clone());
        }
    }
    current
}

/// The tables that apply when a source is read: the source's own, then the global one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceIdMap {
    /// `epg.sources[].id_map`.
    pub source: IdTable,
    /// `epg.id_map`.
    pub global: IdTable,
}

impl SourceIdMap {
    /// The id a channel of this source has in the store.
    #[must_use]
    pub fn map<'a>(&self, id: &'a str) -> Cow<'a, str> {
        apply_tables(id, &[&self.source, &self.global])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(pairs: &[(&str, &str)]) -> IdTable {
        pairs
            .iter()
            .map(|(a, b)| ((*a).to_owned(), (*b).to_owned()))
            .collect()
    }

    #[test]
    fn tables_apply_in_order_and_do_not_chain_inside_one_table() {
        let map = SourceIdMap {
            source: table(&[("a", "b"), ("b", "c")]),
            global: table(&[("b", "global-b"), ("x", "y")]),
        };
        // source: a -> b, then global: b -> global-b.
        assert_eq!(map.map("a"), "global-b");
        // source: b -> c; global has no entry for c.
        assert_eq!(map.map("b"), "c");
        // Not in the source table; the global table renames it.
        assert_eq!(map.map("x"), "y");
        assert_eq!(map.map("untouched"), "untouched");
    }
}
