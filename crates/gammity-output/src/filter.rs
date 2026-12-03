//! Component filters of the config (`filter` of an output, a link peer, a `gammity` input, a
//! mirror rule, `streams[].cluster`) turned into the core's [`ComponentFilter`] (task 15L.13).

use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use gammity_config::model::{self as cfg, Component, PidSelector, SelectKind, TableKind};
use gammity_core::stream::stages::layout::{
    PidRef, SelectKind as CoreKind, StreamSelect, codec_by_name,
};
use gammity_core::{ComponentFilter, FilterRule, FilterTable};

fn lang(code: &str) -> Option<[u8; 3]> {
    code.as_bytes().try_into().ok()
}

/// The core form of a config PID selector; `None` for a codec or language the core does not
/// know (refused when the config is read). Shared by `processing` (drop/keep/pid_map), the
/// component filters and the API's selector preview.
#[must_use]
pub fn pid_ref(sel: &PidSelector) -> Option<PidRef> {
    Some(match sel {
        PidSelector::Pid(pid) => PidRef::Pid(*pid),
        PidSelector::Pmt => PidRef::Pmt,
        PidSelector::Pcr => PidRef::Pcr,
        PidSelector::Video => PidRef::Video,
        PidSelector::Audio => PidRef::Audio,
        PidSelector::AudioLang(l) => PidRef::AudioLang(lang(l)?),
        PidSelector::AudioIndex(n) => PidRef::AudioIndex(*n),
        PidSelector::Subtitle => PidRef::Subtitle,
        PidSelector::SubtitleLang(l) => PidRef::SubtitleLang(lang(l)?),
        PidSelector::Teletext => PidRef::Teletext,
        PidSelector::Scte35 => PidRef::Scte35,
        PidSelector::Data => PidRef::Data,
        PidSelector::Codec(name) => PidRef::Codec(codec_by_name(name)?),
        PidSelector::Select(s) => PidRef::Select(StreamSelect {
            kind: match s.kind {
                SelectKind::Video => CoreKind::Video,
                SelectKind::Audio => CoreKind::Audio,
                SelectKind::Subtitle => CoreKind::Subtitle,
                SelectKind::Teletext => CoreKind::Teletext,
                SelectKind::Data => CoreKind::Data,
                SelectKind::Scte35 => CoreKind::Scte35,
            },
            codec: match &s.codec {
                Some(name) => Some(codec_by_name(name)?),
                None => None,
            },
            lang: match &s.lang {
                Some(l) => Some(lang(l)?),
                None => None,
            },
            index: s.index,
        }),
        PidSelector::Fallback(alts) => PidRef::First(
            alts.iter()
                .map(pid_ref)
                .collect::<Option<Vec<PidRef>>>()?
                .into(),
        ),
    })
}

/// The core form of a role selector; `None` for a literal PID, `pmt`, `pcr` or a codec or
/// language the core does not know (refused when the config is read).
fn stream_ref(sel: &PidSelector) -> Option<PidRef> {
    match sel {
        PidSelector::Pid(_) | PidSelector::Pmt | PidSelector::Pcr => None,
        other => pid_ref(other),
    }
}

fn table(t: TableKind) -> FilterTable {
    match t {
        TableKind::EitPf => FilterTable::EitPf,
        TableKind::EitSchedule => FilterTable::EitSchedule,
        TableKind::Sdt => FilterTable::Sdt,
        TableKind::Nit => FilterTable::Nit,
        TableKind::Tdt => FilterTable::Tdt,
        TableKind::Tot => FilterTable::Tot,
        TableKind::Ca => FilterTable::Ca,
    }
}

fn rule(list: &[Component], keep: bool) -> FilterRule {
    let mut r = FilterRule {
        keep,
        ..FilterRule::default()
    };
    for c in list {
        match c {
            Component::Es(sel) => r.streams.extend(stream_ref(sel)),
            other => r.tables.extend(other.tables().iter().map(|t| table(*t))),
        }
    }
    r
}

/// A stable hash of the filter's config (the same filter gives the same rewritten versions
/// after a restart).
#[must_use]
pub fn fingerprint(f: &cfg::ComponentFilter) -> u64 {
    let mut h = DefaultHasher::new();
    for (name, list) in [("drop", &f.drop), ("keep", &f.keep)] {
        name.hash(&mut h);
        for c in list {
            c.to_string().hash(&mut h);
        }
    }
    h.finish()
}

/// The core filter of one config filter; `None` when it changes nothing.
#[must_use]
pub fn component_filter(f: &cfg::ComponentFilter) -> Option<Arc<ComponentFilter>> {
    if f.is_empty() {
        return None;
    }
    let mut rules = Vec::new();
    if !f.drop.is_empty() {
        rules.push(rule(&f.drop, false));
    }
    if !f.keep.is_empty() {
        rules.push(rule(&f.keep, true));
    }
    Some(Arc::new(ComponentFilter::new(rules, fingerprint(f))))
}

/// The filter that lets a component through only when every filter of `filters` does (the
/// filter of a `link` output and that of the peer, for example); `None` when none changes
/// anything.
#[must_use]
pub fn combined<'a>(
    filters: impl IntoIterator<Item = &'a cfg::ComponentFilter>,
) -> Option<Arc<ComponentFilter>> {
    let mut out: Option<ComponentFilter> = None;
    for f in filters {
        if let Some(core) = component_filter(f) {
            out = Some(match out {
                None => (*core).clone(),
                Some(acc) => acc.and(&core),
            });
        }
    }
    out.map(Arc::new)
}

/// Wraps the factory of `output` so it reads the stream through the output's filter (the
/// outermost wrapper: the filter comes before scrambling and subtitle insertion).
#[must_use]
pub fn with_filter(
    output: &cfg::Output,
    factory: Arc<dyn gammity_core::OutputFactory>,
) -> Arc<dyn gammity_core::OutputFactory> {
    gammity_core::filtered_output(factory, component_filter(output.filter()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gammity_core::FilterTable;

    fn parse(json: serde_json::Value) -> cfg::ComponentFilter {
        serde_json::from_value(json).unwrap()
    }

    #[test]
    fn config_filters_become_core_filters() {
        assert!(component_filter(&cfg::ComponentFilter::default()).is_none());
        let f = component_filter(&parse(serde_json::json!({ "drop": ["eit", "scte35"] }))).unwrap();
        assert!(!f.passes_table(FilterTable::EitPf));
        assert!(!f.passes_table(FilterTable::EitSchedule));
        assert!(f.passes_table(FilterTable::Tdt));
        assert!(f.selects_streams());
        let peer = parse(serde_json::json!({ "drop": ["tdt"] }));
        let output = parse(serde_json::json!({ "keep": ["video", "audio", "tdt", "tot"] }));
        let both = combined([&output, &peer, &cfg::ComponentFilter::default()]).unwrap();
        assert!(
            !both.passes_table(FilterTable::Tdt),
            "the drop of the peer wins"
        );
        assert!(both.passes_table(FilterTable::Tot));
        assert!(
            !both.passes_table(FilterTable::Sdt),
            "not kept by the output"
        );
        assert!(combined([&cfg::ComponentFilter::default()]).is_none());
        assert_eq!(
            fingerprint(&peer),
            fingerprint(&parse(serde_json::json!({ "drop": ["tdt"] })))
        );
    }
}
