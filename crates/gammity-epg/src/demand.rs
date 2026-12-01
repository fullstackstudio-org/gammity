//! What the consumers need from a source: which channels, for how many days.
//!
//! A source only keeps programmes of channels somebody uses (a stream or an export) and only
//! inside the window those users ask for. Channel declarations (id, names, icon) are always
//! kept, so the channel list stays complete for the dashboard's channel search.

use std::collections::{BTreeMap, HashMap};

use gammity_config::Config;
use gammity_config::model::EpgChannels;

/// Seconds in a day.
pub const DAY_S: i64 = 86_400;
/// Most days of ended programmes kept for a channel (what the DVR programmes API can ask for).
pub const MAX_PAST_DAYS: u32 = 14;
/// Days of ended programmes kept for a channel whose archive is bounded by size only.
pub const DEFAULT_PAST_DAYS: u32 = 7;

/// The channels one source has to keep programmes for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Demand {
    /// Days to keep for every channel (an export of all channels), when set.
    pub all_days: Option<u32>,
    /// Days to keep per channel id (the id after the id maps).
    pub channels: BTreeMap<String, u32>,
    /// Days of programmes that have already ended to keep per channel id: the longest DVR
    /// retention of a stream that uses the channel (bounded by [`MAX_PAST_DAYS`]). Channels
    /// without an entry keep nothing from the past.
    pub past: BTreeMap<String, u32>,
}

impl Demand {
    /// Days of programmes to keep for `channel`; `None` when nobody uses it.
    #[must_use]
    pub fn days_for(&self, channel: &str) -> Option<u32> {
        match (self.all_days, self.channels.get(channel).copied()) {
            (Some(a), Some(c)) => Some(a.max(c)),
            (a, c) => a.or(c),
        }
    }

    /// Days of ended programmes to keep for `channel` (0: none).
    #[must_use]
    pub fn past_days_for(&self, channel: &str) -> u32 {
        self.past.get(channel).copied().unwrap_or(0)
    }

    /// Whether nobody uses any channel of the source.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.all_days.is_none() && self.channels.is_empty()
    }

    fn want_channel(&mut self, channel: &str, days: u32) {
        let entry = self.channels.entry(channel.to_owned()).or_insert(0);
        *entry = (*entry).max(days);
    }

    fn want_past(&mut self, channel: &str, days: u32) {
        let entry = self.past.entry(channel.to_owned()).or_insert(0);
        *entry = (*entry).max(days.min(MAX_PAST_DAYS));
    }

    fn want_all(&mut self, days: u32) {
        self.all_days = Some(self.all_days.map_or(days, |d| d.max(days)));
    }
}

/// The demand on every source of `config`, by source id. Every source has an entry, empty when
/// nobody uses it.
///
/// Streams count when they are enabled and have an `epg` section; their window is
/// `schedule_days` (with the defaults applied). Exports count with their `days`; an export
/// without `sources` uses every source.
#[must_use]
pub fn demands(config: &Config) -> HashMap<String, Demand> {
    let mut out: HashMap<String, Demand> = config
        .epg
        .sources
        .iter()
        .map(|s| (s.id.clone(), Demand::default()))
        .collect();
    for stream in config.streams.iter().filter(|s| s.enabled) {
        let Some(epg) = &stream.epg else { continue };
        let resolved = epg.resolve(&config.epg.defaults);
        if let Some(demand) = out.get_mut(&epg.source) {
            demand.want_channel(&epg.channel, resolved.schedule_days);
            // The guide of a stream with an archive has to reach back as far as the archive.
            if let Some(dvr) = stream.dvr.as_ref().filter(|d| d.serves()) {
                let days = dvr
                    .retention_h
                    .map_or(DEFAULT_PAST_DAYS, |h| h.div_ceil(24).max(1));
                demand.want_past(&epg.channel, days);
            }
        }
    }
    for export in &config.epg.exports {
        let ids: Vec<&str> = if export.sources.is_empty() {
            config.epg.sources.iter().map(|s| s.id.as_str()).collect()
        } else {
            export.sources.iter().map(String::as_str).collect()
        };
        for id in ids {
            let Some(demand) = out.get_mut(id) else {
                continue;
            };
            match &export.channels {
                EpgChannels::All(_) => demand.want_all(export.days),
                EpgChannels::List(list) => {
                    for channel in list {
                        demand.want_channel(channel, export.days);
                    }
                }
            }
        }
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn config(json: &serde_json::Value) -> Config {
        gammity_config::parse_value(json).expect("valid config")
    }

    #[test]
    fn streams_and_exports_add_up() {
        let cfg = config(&serde_json::json!({
            "version": 1,
            "epg": {
                "sources": [
                    { "id": "a", "path": "/x/a.xml" },
                    { "id": "b", "path": "/x/b.xml" },
                    { "id": "unused", "path": "/x/u.xml" }
                ],
                "exports": [
                    { "id": "e1", "sources": ["b"], "channels": ["two"], "days": 5, "http": true },
                    { "id": "e2", "sources": ["a"], "days": 2, "http": true }
                ]
            },
            "streams": [
                { "id": "s1", "inputs": [{ "id": "i", "type": "udp", "address": "239.255.0.1" }],
                  "epg": { "source": "a", "channel": "one", "schedule_days": 4 } },
                { "id": "off", "enabled": false,
                  "inputs": [{ "id": "i", "type": "udp", "address": "239.255.0.2" }],
                  "epg": { "source": "a", "channel": "ignored" } }
            ]
        }));
        let d = demands(&cfg);
        let a = &d["a"];
        assert_eq!(a.all_days, Some(2));
        assert_eq!(a.days_for("one"), Some(4));
        assert_eq!(a.days_for("other"), Some(2));
        assert_eq!(a.days_for("ignored"), Some(2));
        let b = &d["b"];
        assert_eq!(b.all_days, None);
        assert_eq!(b.days_for("two"), Some(5));
        assert_eq!(b.days_for("one"), None);
        assert!(d["unused"].is_empty());
    }

    #[test]
    fn a_stream_with_an_archive_wants_the_past_of_its_retention() {
        let stream = |id: &str, channel: &str, dvr: &str| {
            format!(
                r#"{{ "id": "{id}", "inputs": [{{ "id": "i", "type": "udp", "address": "239.255.0.{}" }}],
                   "epg": {{ "source": "a", "channel": "{channel}" }}{dvr} }}"#,
                id.len()
            )
        };
        let cfg = config(&serde_json::json!({
            "version": 1,
            "epg": { "sources": [{ "id": "a", "path": "/x/a.xml" }] },
            "streams": [
                serde_json::from_str::<serde_json::Value>(&stream("s1", "one", r#", "dvr": { "retention_h": 50 }"#)).unwrap(),
                serde_json::from_str::<serde_json::Value>(&stream("s22", "one", r#", "dvr": { "retention_h": 24 }"#)).unwrap(),
                serde_json::from_str::<serde_json::Value>(&stream("s333", "two", r#", "dvr": { "max_size_gb": 5 }"#)).unwrap(),
                serde_json::from_str::<serde_json::Value>(&stream("s4444", "three", r#", "dvr": { "retention_h": 9999 }"#)).unwrap(),
                serde_json::from_str::<serde_json::Value>(&stream("s55555", "four", "")).unwrap(),
            ]
        }));
        let a = &demands(&cfg)["a"];
        // The longest retention of the streams on the channel, in whole days.
        assert_eq!(a.past_days_for("one"), 3);
        // Size only: the default. Huge retention: the maximum. No archive: nothing.
        assert_eq!(a.past_days_for("two"), DEFAULT_PAST_DAYS);
        assert_eq!(a.past_days_for("three"), MAX_PAST_DAYS);
        assert_eq!(a.past_days_for("four"), 0);
        assert_eq!(a.days_for("four"), Some(3));
    }
}
