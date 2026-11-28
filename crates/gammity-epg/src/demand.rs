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

/// The channels one source has to keep programmes for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Demand {
    /// Days to keep for every channel (an export of all channels), when set.
    pub all_days: Option<u32>,
    /// Days to keep per channel id (the id after the id maps).
    pub channels: BTreeMap<String, u32>,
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

    /// Whether nobody uses any channel of the source.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.all_days.is_none() && self.channels.is_empty()
    }

    fn want_channel(&mut self, channel: &str, days: u32) {
        let entry = self.channels.entry(channel.to_owned()).or_insert(0);
        *entry = (*entry).max(days);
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
}
