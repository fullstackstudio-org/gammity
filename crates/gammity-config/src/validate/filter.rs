//! Validation of component filters (task 15L.13): `keep` and `drop` are exclusive, duplicate
//! components are pointless, and a filter that removes the video of a transport stream is
//! almost always a mistake.

use super::Validator;
use crate::model::{Component, ComponentFilter, PidSelector};

impl Validator {
    /// Warns about an alternative that a selector lists twice (`audio:nld | audio:nld`): the
    /// second can never be the one that is used.
    pub(super) fn selector_alternatives(&mut self, path: &str, sel: &PidSelector) {
        if let Some(dup) = sel.duplicate_alternative() {
            self.warn(
                path,
                format!("the alternative {dup} is listed twice; the second is never used"),
            );
        }
    }

    /// Checks one filter at `path`. `ts` is true when what the filter shapes is a transport
    /// stream that someone watches (an output, a peer's pull, a pulled input); unknown
    /// components are already refused when the config is read.
    pub(super) fn component_filter(&mut self, path: &str, f: &ComponentFilter, ts: bool) {
        if f.is_empty() {
            return;
        }
        if !f.drop.is_empty() && !f.keep.is_empty() {
            self.error(
                path,
                "use either keep or drop, not both (keep lists what passes, drop what is removed)",
            );
            return;
        }
        for (field, list) in [("drop", &f.drop), ("keep", &f.keep)] {
            for (i, c) in list.iter().enumerate() {
                if let Component::Es(sel) = c {
                    self.selector_alternatives(&format!("{path}.{field}[{i}]"), sel);
                }
                if list.get(..i).is_some_and(|before| before.contains(c)) {
                    self.warn(
                        &format!("{path}.{field}[{i}]"),
                        format!("{c} is listed twice"),
                    );
                }
            }
        }
        let video = Component::Es(PidSelector::Video);
        let removes_video = f.drop.contains(&video)
            || f.drop
                .contains(&Component::Es(PidSelector::Codec("h264".to_owned())))
                && f.drop
                    .contains(&Component::Es(PidSelector::Codec("hevc".to_owned())))
            || (!f.keep.is_empty()
                && !f.keep.iter().any(|c| match c {
                    Component::Es(sel) => sel
                        .alternatives()
                        .iter()
                        .any(|a| matches!(a, PidSelector::Video | PidSelector::Codec(_))),
                    _ => false,
                }));
        if ts && removes_video {
            self.warn(
                path,
                "removes the video: the transport stream carries no picture (only the PCR stays)",
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::validate::{Issue, validate};

    fn issues(stream_extra: &str) -> Vec<Issue> {
        let json = format!(
            r#"{{ "version": 1, "streams": [{{ "id": "s", "inputs": [{{ "type": "udp", "id": "in", "address": "239.255.0.1", "port": 5000 }}], {stream_extra} }}] }}"#
        );
        let config: crate::model::Config = serde_json::from_str(&json).expect("parses");
        validate(&config)
    }

    fn filter_issues(i: &[Issue]) -> Vec<String> {
        i.iter()
            .filter(|i| i.path.contains("filter"))
            .map(ToString::to_string)
            .collect()
    }

    #[test]
    fn a_plain_drop_filter_is_clean() {
        let i = issues(
            r#""outputs": [{ "type": "udp", "id": "u", "address": "239.255.1.1", "port": 5000, "filter": { "drop": ["eit_schedule", "scte35", "audio:eng"] } }]"#,
        );
        assert!(filter_issues(&i).is_empty(), "{i:?}");
    }

    #[test]
    fn keep_and_drop_together_is_an_error() {
        let i = issues(
            r#""outputs": [{ "type": "udp", "id": "u", "address": "239.255.1.1", "port": 5000, "filter": { "drop": ["eit"], "keep": ["video"] } }]"#,
        );
        assert!(
            i.iter()
                .any(|i| i.is_error() && i.path == "streams[0].outputs[0].filter"),
            "{i:?}"
        );
    }

    #[test]
    fn dropping_video_is_a_warning() {
        let i = issues(
            r#""outputs": [{ "type": "http_ts", "id": "h", "filter": { "drop": ["video"] } }]"#,
        );
        let f: Vec<&Issue> = i.iter().filter(|i| i.path.contains("filter")).collect();
        assert_eq!(f.len(), 1, "{i:?}");
        assert!(!f[0].is_error());
        let i = issues(
            r#""outputs": [{ "type": "http_ts", "id": "h", "filter": { "keep": ["audio"] } }]"#,
        );
        assert_eq!(filter_issues(&i).len(), 1, "{i:?}");
    }

    #[test]
    fn a_filter_on_a_preview_is_an_error() {
        let i = issues(
            r#""outputs": [{ "type": "preview", "id": "p", "filter": { "drop": ["eit"] } }]"#,
        );
        assert!(
            i.iter()
                .any(|i| i.is_error() && i.path == "streams[0].outputs[0].filter"),
            "{i:?}"
        );
    }

    #[test]
    fn unknown_components_do_not_load() {
        let json = r#"{ "version": 1, "streams": [{ "id": "s", "inputs": [{ "type": "udp", "id": "in", "address": "239.255.0.1", "port": 5000 }], "outputs": [{ "type": "http_ts", "id": "h", "filter": { "drop": ["epg"] } }] }] }"#;
        let e = crate::load_str(json).unwrap_err().to_string();
        assert!(e.contains("unknown component"), "{e}");
    }

    #[test]
    fn a_cluster_filter_without_a_cluster_is_warned() {
        let i = issues(r#""cluster": { "filter": { "drop": ["eit_schedule"] } }"#);
        assert!(
            i.iter()
                .any(|i| !i.is_error() && i.path == "streams[0].cluster.filter"),
            "{i:?}"
        );
    }

    #[test]
    fn a_link_filter_next_to_a_shared_archive_is_warned() {
        let json = |share: &str| {
            format!(
                r#"{{ "version": 1,
                    "link": {{ "peers": [{{ "id": "b", "key": "0123456789abcdef0123456789abcdef", {share}
                                           "filter": {{ "drop": ["scte35"] }} }}] }},
                    "streams": [{{ "id": "s", "inputs": [{{ "type": "udp", "id": "in", "address": "239.255.0.1", "port": 5000 }}],
                                   "dvr": {{}},
                                   "outputs": [{{ "type": "link", "id": "l", "filter": {{ "drop": ["eit"] }} }}] }}] }}"#
            )
        };
        let warned = |text: &str| {
            let config: crate::model::Config = serde_json::from_str(text).expect("parses");
            validate(&config)
                .into_iter()
                .filter(|i| !i.is_error() && i.message.contains("archive"))
                .map(|i| i.path)
                .collect::<Vec<_>>()
        };
        // The default share includes dvr: both the peer and the link output are warned.
        assert_eq!(
            warned(&json("")),
            vec!["link.peers[0].filter", "streams[0].outputs[0].filter"]
        );
        // A peer that may not read the archive: no warning for it.
        assert_eq!(
            warned(&json(r#""share": ["ts", "meta"],"#)),
            vec!["streams[0].outputs[0].filter"]
        );
    }
}
