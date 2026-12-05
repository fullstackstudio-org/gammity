//! The local stream catalogue a node offers its peers (`GET /cluster/v1/catalogue`, AD-46),
//! with a generation counter that only moves when something a peer cares about changed:
//! the set of streams, their names and categories, and whether they are on air.
//! Bitrates change every second and do not move the generation; the catalogue carries the
//! bitrate of the moment it was made.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use crate::dto::{Catalogue, CatalogueEntry, StreamRow, StreamState};

/// The stage name of a stream from the node's own config.
pub const LOCAL_STAGE: &str = "local";

pub(crate) fn state_name(state: StreamState) -> &'static str {
    match state {
        StreamState::Onair => "onair",
        StreamState::Error => "error",
        StreamState::Off => "off",
        StreamState::Starting => "starting",
        StreamState::Idle => "idle",
        StreamState::NoInput => "no_input",
    }
}

/// The catalogue entries of `rows`; `link_generation` and `codecs` tell the descriptor
/// generation and the codecs of a stream, `records` whether this node records it, `stage`
/// the stage it runs as here (task 15.7: `ingest`, `transcode`, `dvr` or `deliver` for a
/// placed stream, else `None`: `local`), `aligned` whether a stream holds its alignment plan
/// (see [`aligned_flag`]).
#[must_use]
pub fn entries(
    rows: &[StreamRow],
    link_generation: impl Fn(&str) -> u64,
    codecs: impl Fn(&str) -> Vec<String>,
    records: impl Fn(&str) -> bool,
    stage: impl Fn(&str) -> Option<String>,
    aligned: impl Fn(&str) -> Option<bool>,
) -> Vec<CatalogueEntry> {
    rows.iter()
        .filter(|r| r.enabled)
        .map(|r| CatalogueEntry {
            id: r.id.clone(),
            stage: stage(&r.id).unwrap_or_else(|| LOCAL_STAGE.to_owned()),
            name: r.name.clone(),
            category: r.category.clone(),
            state: state_name(r.status).to_owned(),
            on_air: r.status == StreamState::Onair,
            bitrate_bps: r.bitrate_bps,
            has_dvr: records(&r.id),
            link_generation: link_generation(&r.id),
            codecs: codecs(&r.id),
            aligned: aligned(&r.id),
        })
        .collect()
}

/// The catalogue's `aligned` flag of an alignment state: `Some(false)` when the stream is `behind`
/// or `ahead` (its viewers see another moment than those of the aligned servers),
/// `Some(true)` when it is `aligned` or `converging`, `None` for every other state.
#[must_use]
pub fn aligned_flag(state: gammity_core::align::AlignState) -> Option<bool> {
    use gammity_core::align::AlignState as S;
    match state {
        S::Aligned | S::Converging => Some(true),
        S::Behind | S::Ahead => Some(false),
        _ => None,
    }
}

fn fingerprint(entries: &[CatalogueEntry]) -> u64 {
    let mut h = DefaultHasher::new();
    for e in entries {
        e.id.hash(&mut h);
        e.stage.hash(&mut h);
        e.name.hash(&mut h);
        e.category.hash(&mut h);
        e.state.hash(&mut h);
        e.on_air.hash(&mut h);
        e.has_dvr.hash(&mut h);
        e.link_generation.hash(&mut h);
        e.codecs.hash(&mut h);
        e.aligned.hash(&mut h);
    }
    h.finish()
}

/// The current catalogue and its generation.
#[derive(Debug, Clone, Default)]
pub struct CatalogueState {
    fingerprint: Option<u64>,
    current: Arc<Catalogue>,
    /// The position of every stream id in `current`.
    index: Arc<std::collections::HashMap<String, usize>>,
}

impl CatalogueState {
    /// Takes `entries` as the new content; the generation moves when it differs in
    /// something other than bitrates. Returns the generation.
    pub fn update(&mut self, entries: Vec<CatalogueEntry>) -> u64 {
        let print = fingerprint(&entries);
        let generation = if self.fingerprint == Some(print) {
            self.current.generation
        } else {
            self.current.generation + 1
        };
        self.fingerprint = Some(print);
        self.index = Arc::new(
            entries
                .iter()
                .enumerate()
                .map(|(i, e)| (e.id.clone(), i))
                .collect(),
        );
        self.current = Arc::new(Catalogue {
            generation,
            streams: entries,
        });
        generation
    }

    /// The entry of stream `id`, when the catalogue lists it (O(1)).
    #[must_use]
    pub fn entry(&self, id: &str) -> Option<&CatalogueEntry> {
        self.current.streams.get(*self.index.get(id)?)
    }

    /// The catalogue to serve.
    #[must_use]
    pub fn current(&self) -> Arc<Catalogue> {
        Arc::clone(&self.current)
    }

    /// The current generation (0 before the first update).
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.current.generation
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str, on_air: bool, bitrate: u64) -> CatalogueEntry {
        CatalogueEntry {
            id: id.into(),
            stage: LOCAL_STAGE.into(),
            name: id.into(),
            state: if on_air { "onair" } else { "error" }.into(),
            on_air,
            bitrate_bps: bitrate,
            ..CatalogueEntry::default()
        }
    }

    #[test]
    fn aligned_flag_follows_the_state() {
        use gammity_core::align::AlignState as S;
        assert_eq!(aligned_flag(S::Aligned), Some(true));
        assert_eq!(aligned_flag(S::Converging), Some(true));
        assert_eq!(aligned_flag(S::Behind), Some(false));
        assert_eq!(aligned_flag(S::Ahead), Some(false));
        assert_eq!(aligned_flag(S::NoPlan), None);
        assert_eq!(aligned_flag(S::Alone), None);
        assert_eq!(aligned_flag(S::Off), None);
    }

    #[test]
    fn the_generation_moves_only_on_relevant_changes() {
        let mut s = CatalogueState::default();
        assert_eq!(s.generation(), 0);
        assert_eq!(s.update(vec![entry("a", true, 1000)]), 1);
        assert_eq!(s.update(vec![entry("a", true, 2000)]), 1, "bitrate only");
        assert_eq!(s.current().streams[0].bitrate_bps, 2000);
        assert_eq!(s.update(vec![entry("a", false, 0)]), 2, "off air");
        assert_eq!(
            s.update(vec![entry("a", false, 0), entry("b", true, 5)]),
            3,
            "new stream"
        );
        assert_eq!(s.update(vec![entry("b", true, 5)]), 4, "removed stream");
        let mut flagged = entry("b", true, 5);
        flagged.aligned = Some(false);
        assert_eq!(s.update(vec![flagged]), 5, "alignment flag");
    }
}
