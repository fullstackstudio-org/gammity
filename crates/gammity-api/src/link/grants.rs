//! Who may read what (AD-72 point 3), as pure functions of the config: least privilege and
//! default closed.
//!
//! - [`visible`]: whether a stream exists for a peer at all. A stream outside the grant is
//!   answered 404 and is absent from every list, so a peer cannot enumerate ids.
//! - [`share`]: what the peer may read of a visible stream: the peer's `share` ∩ the `share`
//!   of the stream's `link` output (when it sets one) ∩ the facilities the stream has.

use std::borrow::Cow;

use gammity_config::model::{Config, LinkOutput, LinkPeer, LinkShare, LinkStreams, Output, Stream};

/// The peer entry of sender `id`: its `link.peers` entry, else, inside a cluster, the
/// implicit entry of another node (task 15.4). Which listener may accept which kind is the
/// guard's business; validation keeps the two id sets apart.
#[must_use]
pub fn peer<'a>(config: &'a Config, id: &str) -> Option<Cow<'a, LinkPeer>> {
    if let Some(p) = config.link.peer(id) {
        return Some(Cow::Borrowed(p));
    }
    config
        .cluster
        .as_ref()
        .filter(|c| crate::cluster::link_keys::is_other_node(c, id))
        .map(|_| Cow::Owned(LinkPeer::cluster_node(id)))
}

/// A set of [`LinkShare`]s.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub struct ShareSet(u8);

impl ShareSet {
    /// No share at all.
    pub const EMPTY: Self = Self(0);

    fn bit(share: LinkShare) -> u8 {
        match share {
            LinkShare::Ts => 1,
            LinkShare::Meta => 1 << 1,
            LinkShare::Epg => 1 << 2,
            LinkShare::Preview => 1 << 3,
            LinkShare::Dvr => 1 << 4,
            LinkShare::DvrMirror => 1 << 5,
        }
    }

    /// The set of `shares`.
    #[must_use]
    pub fn of(shares: &[LinkShare]) -> Self {
        Self(shares.iter().fold(0, |acc, s| acc | Self::bit(*s)))
    }

    /// The set as bits, for entity tags.
    #[must_use]
    pub fn bits(self) -> u8 {
        self.0
    }

    /// Every share.
    #[must_use]
    pub fn all() -> Self {
        Self::of(&LinkShare::ALL)
    }

    /// Whether `share` is in the set.
    #[must_use]
    pub fn contains(self, share: LinkShare) -> bool {
        self.0 & Self::bit(share) != 0
    }

    /// The shares in both sets.
    #[must_use]
    pub fn intersect(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    /// Whether every share of `self` is in `other`.
    #[must_use]
    pub fn is_subset(self, other: Self) -> bool {
        self.0 & !other.0 == 0
    }

    /// The shares, in the fixed order of [`LinkShare::ALL`].
    pub fn iter(self) -> impl Iterator<Item = LinkShare> {
        LinkShare::ALL
            .into_iter()
            .filter(move |s| self.contains(*s))
    }

    /// The names of the shares, in the fixed order of [`LinkShare::ALL`].
    #[must_use]
    pub fn names(self) -> Vec<&'static str> {
        self.iter().map(LinkShare::as_str).collect()
    }
}

/// The `link` output of `stream` (validation allows at most one).
#[must_use]
pub fn link_output(stream: &Stream) -> Option<&LinkOutput> {
    stream.outputs.iter().find_map(|o| match o {
        Output::Link(l) => Some(l),
        _ => None,
    })
}

/// Whether `stream` exists for `peer`: the peer is enabled, the stream is enabled, its
/// `link` output (if any) is enabled and names the peer (or names nobody), and the peer's
/// `streams` grant covers it (`linked`: the stream has an enabled `link` output; `all`; or a
/// selector that matches). A disabled `link` output hides the stream from every peer.
#[must_use]
pub fn visible(peer: &LinkPeer, stream: &Stream) -> bool {
    if !peer.enabled || !stream.enabled {
        return false;
    }
    if peer.cluster_node {
        // Another node of the cluster sees everything (task 15.4).
        return true;
    }
    let output = link_output(stream);
    if let Some(o) = output
        && (!o.enabled || (!o.peers.is_empty() && !o.peers.contains(&peer.id)))
    {
        return false;
    }
    // A part of a stream that is transcoded inline (`tv~source`, `tv~sd`, AD-75) exists for a
    // peer only through a `link` output bound to it (`rendition`); `all` and selectors never
    // reach it, so the untranscoded source and the ladder members stay private. Internal ids
    // are built from validated ids and the fixed separator only, so the separator is exact.
    if gammity_config::inline::split_part(&stream.id).is_some() && output.is_none() {
        return false;
    }
    match &peer.streams {
        LinkStreams::Keyword(gammity_config::model::LinkStreamsKeyword::Linked) => output.is_some(),
        LinkStreams::Keyword(gammity_config::model::LinkStreamsKeyword::All) => true,
        LinkStreams::Selector(sel) => {
            sel.ids.contains(&stream.id)
                || stream
                    .category
                    .as_ref()
                    .is_some_and(|c| sel.categories.contains(c))
                || stream.tags.iter().any(|t| sel.tags.contains(t))
        }
    }
}

/// The preview output whose picture `stream` offers: the first enabled one that makes
/// pictures (a decoded preview in mode `disabled` makes none; a relayed one always can).
#[must_use]
pub fn offered_preview(stream: &Stream) -> Option<&gammity_config::model::PreviewOutput> {
    use gammity_config::model::{PreviewMode, PreviewSource};
    stream.outputs.iter().find_map(|o| match o {
        Output::Preview(p)
            if p.enabled
                && (p.source == PreviewSource::Link || p.mode != PreviewMode::Disabled) =>
        {
            Some(p)
        }
        _ => None,
    })
}

/// The facilities `stream` has: always the TS and the metadata; the guide with an `epg`
/// section; the picture with an enabled preview output; catch-up with a `dvr` that records
/// or relays from its own upstream (task 15L.8); the raw archive only when it records.
#[must_use]
pub fn facilities(stream: &Stream) -> ShareSet {
    let mut set = vec![LinkShare::Ts, LinkShare::Meta];
    if stream.epg.is_some() {
        set.push(LinkShare::Epg);
    }
    if offered_preview(stream).is_some() {
        set.push(LinkShare::Preview);
    }
    if let Some(d) = stream.dvr.as_ref().filter(|d| d.serves()) {
        set.push(LinkShare::Dvr);
        if d.enabled {
            set.push(LinkShare::DvrMirror);
        }
    }
    ShareSet::of(&set)
}

/// What `peer` may read of `stream` given the facilities it has: the peer's share ∩ the share
/// of the stream's `link` output (when it sets one) ∩ `facilities`. Empty when the stream is
/// not [`visible`] to the peer.
#[must_use]
pub fn share(peer: &LinkPeer, stream: &Stream, facilities: ShareSet) -> ShareSet {
    if !visible(peer, stream) {
        return ShareSet::EMPTY;
    }
    if peer.cluster_node {
        return facilities;
    }
    let output = link_output(stream)
        .and_then(|o| o.share.as_deref())
        .map_or_else(ShareSet::all, ShareSet::of);
    ShareSet::of(&peer.share)
        .intersect(output)
        .intersect(facilities)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const KEY: &str = "0123456789abcdef0123456789abcdef";

    fn peer(json: &str) -> LinkPeer {
        let mut v: serde_json::Value = serde_json::from_str(json).unwrap();
        v["key"] = KEY.into();
        serde_json::from_value(v).unwrap()
    }

    fn stream(json: &str) -> Stream {
        let mut v: serde_json::Value = serde_json::from_str(json).unwrap();
        v["inputs"] = serde_json::json!([{ "type": "udp", "id": "in", "address": "239.255.0.1", "port": 5000 }]);
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn default_closed_a_stream_without_a_link_output_is_invisible_to_a_linked_peer() {
        let p = peer(r#"{ "id": "edge" }"#);
        let plain = stream(r#"{ "id": "a" }"#);
        assert!(!visible(&p, &plain));
        assert_eq!(share(&p, &plain, facilities(&plain)), ShareSet::EMPTY);
        let linked = stream(r#"{ "id": "a", "outputs": [{ "type": "link", "id": "l" }] }"#);
        assert!(visible(&p, &linked));
        assert_eq!(
            share(&p, &linked, facilities(&linked)).names(),
            vec!["ts", "meta"]
        );
    }

    #[test]
    fn parts_of_inline_streams_are_reached_only_through_a_bound_link_output() {
        let all = peer(r#"{ "id": "edge", "streams": "all" }"#);
        let linked = peer(r#"{ "id": "edge" }"#);
        let selector = peer(r#"{ "id": "edge", "streams": { "ids": ["tv~source", "tv"] } }"#);
        let cluster = LinkPeer::cluster_node("n2");
        for part in ["tv~source", "tv~sd"] {
            let mut s = stream(r#"{ "id": "x", "category": "news" }"#);
            s.id = part.to_owned();
            for p in [&all, &linked, &selector] {
                assert!(!visible(p, &s), "{part}");
                assert_eq!(share(p, &s, facilities(&s)), ShareSet::EMPTY, "{part}");
            }
            // Another node of the cluster pulls parts for its stages.
            assert!(visible(&cluster, &s), "{part}");
            // A `link` output bound to the part (`rendition`) offers it.
            let mut bound = stream(r#"{ "id": "x", "outputs": [{ "type": "link", "id": "l" }] }"#);
            bound.id = part.to_owned();
            assert!(visible(&all, &bound), "{part}");
            assert!(visible(&linked, &bound), "{part}");
        }
        // The stream itself (the primary rendition) is a stream like any other.
        let tv = stream(r#"{ "id": "tv" }"#);
        assert!(visible(&all, &tv));
    }

    #[test]
    fn linked_all_and_selectors() {
        let plain = stream(r#"{ "id": "a", "category": "news", "tags": ["hd"] }"#);
        let all = peer(r#"{ "id": "edge", "streams": "all" }"#);
        assert!(visible(&all, &plain));
        for sel in [
            r#"{ "ids": ["a"] }"#,
            r#"{ "categories": ["news"] }"#,
            r#"{ "tags": ["hd"] }"#,
        ] {
            let p = peer(&format!(r#"{{ "id": "edge", "streams": {sel} }}"#));
            assert!(visible(&p, &plain), "{sel}");
        }
        for sel in [
            r#"{ "ids": ["b"] }"#,
            r#"{ "categories": ["sport"] }"#,
            r#"{ "tags": ["sd"] }"#,
            r#"{}"#,
        ] {
            let p = peer(&format!(r#"{{ "id": "edge", "streams": {sel} }}"#));
            assert!(!visible(&p, &plain), "{sel}");
        }
    }

    #[test]
    fn the_link_output_narrows_peers_and_share_and_can_switch_the_stream_off() {
        let s = stream(
            r#"{ "id": "a", "epg": { "source": "x", "channel": "a" },
                 "outputs": [{ "type": "link", "id": "l", "peers": ["edge"], "share": ["ts", "epg"] },
                             { "type": "preview", "id": "p" }] }"#,
        );
        let edge = peer(r#"{ "id": "edge", "streams": "all" }"#);
        let other = peer(r#"{ "id": "other", "streams": "all" }"#);
        assert!(visible(&edge, &s));
        assert!(!visible(&other, &s));
        assert_eq!(share(&edge, &s, facilities(&s)).names(), vec!["ts", "epg"]);
        let off = stream(
            r#"{ "id": "a", "outputs": [{ "type": "link", "id": "l", "enabled": false }] }"#,
        );
        assert!(!visible(&edge, &off));
        assert!(!visible(&peer(r#"{ "id": "edge" }"#), &off));
    }

    #[test]
    fn disabled_peers_and_streams_see_nothing() {
        let s = stream(r#"{ "id": "a", "outputs": [{ "type": "link", "id": "l" }] }"#);
        assert!(!visible(&peer(r#"{ "id": "edge", "enabled": false }"#), &s));
        let off = stream(
            r#"{ "id": "a", "enabled": false, "outputs": [{ "type": "link", "id": "l" }] }"#,
        );
        assert!(!visible(&peer(r#"{ "id": "edge" }"#), &off));
    }

    #[test]
    fn dvr_mirror_needs_to_be_named() {
        let s = stream(
            r#"{ "id": "a", "dvr": { "enabled": true, "retention_h": 1 },
                 "outputs": [{ "type": "link", "id": "l" }] }"#,
        );
        let f = facilities(&s);
        assert!(f.contains(LinkShare::DvrMirror));
        let basic = share(&peer(r#"{ "id": "edge" }"#), &s, f);
        assert!(basic.contains(LinkShare::Dvr));
        assert!(!basic.contains(LinkShare::DvrMirror));
        let named = share(
            &peer(r#"{ "id": "edge", "share": ["ts", "dvr_mirror"] }"#),
            &s,
            f,
        );
        assert_eq!(named.names(), vec!["ts", "dvr_mirror"]);
    }

    fn any_share() -> impl Strategy<Value = Vec<LinkShare>> {
        proptest::collection::vec(proptest::sample::select(LinkShare::ALL.to_vec()), 0..8)
    }

    proptest! {
        #[test]
        fn the_effective_share_never_exceeds_the_peers_share(
            peer_share in any_share(),
            output_share in proptest::option::of(any_share()),
            facility_share in any_share(),
            keyword in proptest::bool::ANY,
            has_output in proptest::bool::ANY,
            output_enabled in proptest::bool::ANY,
            peer_enabled in proptest::bool::ANY,
        ) {
            let mut p = peer(r#"{ "id": "edge" }"#);
            p.share = peer_share.clone();
            p.enabled = peer_enabled;
            if keyword {
                p.streams = LinkStreams::Keyword(gammity_config::model::LinkStreamsKeyword::All);
            }
            let mut s = stream(r#"{ "id": "a" }"#);
            if has_output {
                s.outputs.push(Output::Link(LinkOutput {
                    id: "l".into(),
                    enabled: output_enabled,
                    filter: Default::default(),
                    stage: None,
                    rendition: None,
                    share: output_share.clone(),
                    peers: Vec::new(),
                    transports: Vec::new(),
                    srt_latency_ms: 200,
                }));
            }
            let facilities = ShareSet::of(&facility_share);
            let got = share(&p, &s, facilities);
            prop_assert!(got.is_subset(ShareSet::of(&peer_share)));
            prop_assert!(got.is_subset(facilities));
            if let (true, Some(o)) = (has_output, &output_share) {
                prop_assert!(got.is_subset(ShareSet::of(o)));
            }
            // Default closed: nothing without an enabled peer, and nothing for a linked peer
            // without an enabled link output.
            if !peer_enabled || (has_output && !output_enabled) || (!keyword && !has_output) {
                prop_assert_eq!(got, ShareSet::EMPTY);
                prop_assert!(!visible(&p, &s));
            }
        }
    }
}
