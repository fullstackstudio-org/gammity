//! Combining an imported config with an existing one.

use std::{collections::HashMap, str::FromStr};

use gammity_config::{
    Config,
    model::{Descramble, Input},
};

use crate::{
    ids::IdSet,
    report::{ReportItem, ReportSeverity},
};

/// How an import is combined with the existing config.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeMode {
    /// Add the imported objects; an object whose id already exists is not added.
    Skip,
    /// Add the imported objects; an object whose id already exists gets a new id (`-2`,
    /// `-3`, ...) and the references to it inside the import follow.
    Rename,
    /// Replace the streams, adapters, softcams, multiplexes and EPG of the existing config
    /// with the imported ones. Listeners, access settings, users, API tokens, logging,
    /// monitoring, the dashboard settings and the process settings of the existing config
    /// stay, so the server stays reachable; imported users are added when their name is free.
    Replace,
}

impl MergeMode {
    /// The name used on the command line and in the API.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Skip => "skip",
            Self::Rename => "rename",
            Self::Replace => "replace",
        }
    }
}

impl FromStr for MergeMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "skip" => Ok(Self::Skip),
            "rename" => Ok(Self::Rename),
            "replace" => Ok(Self::Replace),
            other => Err(format!(
                "unknown merge mode {other:?}; use skip, rename or replace"
            )),
        }
    }
}

fn note(severity: ReportSeverity, path: String, message: String) -> ReportItem {
    ReportItem::new(severity, path, message)
}

/// Combines `imported` with `current`. The result is not validated here: the caller
/// validates it (an imported SRT listener may, for example, use a port the existing config
/// already uses). The report says what was skipped, renamed or kept.
#[must_use]
pub fn merge(current: &Config, imported: &Config, mode: MergeMode) -> (Config, Vec<ReportItem>) {
    let mut report = Vec::new();
    let mut imported = imported.clone();
    if mode == MergeMode::Replace {
        let mut out = current.clone();
        out.streams = std::mem::take(&mut imported.streams);
        out.adapters = std::mem::take(&mut imported.adapters);
        out.softcam = std::mem::take(&mut imported.softcam);
        out.multiplexes = std::mem::take(&mut imported.multiplexes);
        out.epg = std::mem::take(&mut imported.epg);
        add_users(&mut out, std::mem::take(&mut imported.users), &mut report);
        report.push(note(
            ReportSeverity::Info,
            String::new(),
            "replace: streams, adapters, softcams, multiplexes and EPG come from the import; listeners, access settings, users, API tokens, logging, monitoring and dashboard settings of this server are kept".to_owned(),
        ));
        globals_note(&imported, &mut report);
        return (out, report);
    }

    let mut out = current.clone();

    // Adapters.
    let mut taken = IdSet::with(out.adapters.iter().map(|a| a.id.clone()));
    let mut adapter_map = HashMap::new();
    for mut adapter in std::mem::take(&mut imported.adapters) {
        if taken.contains(&adapter.id) {
            if mode == MergeMode::Skip {
                report.push(note(
                    ReportSeverity::Warning,
                    format!("adapters.{}", adapter.id),
                    format!("adapter `{}` already exists and is not added; imported streams that use it use the existing adapter", adapter.id),
                ));
                continue;
            }
            let new = taken.claim_exact(&adapter.id);
            report.push(note(
                ReportSeverity::Info,
                format!("adapters.{}", adapter.id),
                format!(
                    "adapter `{}` already exists; the imported one is added as `{new}`",
                    adapter.id
                ),
            ));
            adapter_map.insert(adapter.id.clone(), new.clone());
            adapter.id = new;
        } else {
            taken.claim_exact(&adapter.id);
        }
        out.adapters.push(adapter);
    }

    // Softcams.
    let mut taken = IdSet::with(out.softcam.iter().map(|s| s.id.clone()));
    let mut softcam_map = HashMap::new();
    for mut softcam in std::mem::take(&mut imported.softcam) {
        if taken.contains(&softcam.id) {
            if mode == MergeMode::Skip {
                report.push(note(
                    ReportSeverity::Warning,
                    format!("softcam.{}", softcam.id),
                    format!("softcam `{}` already exists and is not added; imported inputs that use it use the existing softcam", softcam.id),
                ));
                continue;
            }
            let new = taken.claim_exact(&softcam.id);
            report.push(note(
                ReportSeverity::Info,
                format!("softcam.{}", softcam.id),
                format!(
                    "softcam `{}` already exists; the imported one is added as `{new}`",
                    softcam.id
                ),
            ));
            softcam_map.insert(softcam.id.clone(), new.clone());
            softcam.id = new;
        } else {
            taken.claim_exact(&softcam.id);
        }
        out.softcam.push(softcam);
    }

    // Streams, with their references.
    let mut taken = IdSet::with(out.streams.iter().map(|s| s.id.clone()));
    let mut stream_map = HashMap::new();
    let mut skipped_streams = Vec::new();
    for mut stream in std::mem::take(&mut imported.streams) {
        for input in &mut stream.inputs {
            if let Input::Dvb(dvb) = input
                && let Some(new) = adapter_map.get(&dvb.adapter)
            {
                dvb.adapter.clone_from(new);
            }
            if let Some(Descramble::Cam(cam)) = descramble_mut(input) {
                for id in &mut cam.cams {
                    if let Some(new) = softcam_map.get(id) {
                        id.clone_from(new);
                    }
                }
            }
        }
        if taken.contains(&stream.id) {
            if mode == MergeMode::Skip {
                report.push(note(
                    ReportSeverity::Warning,
                    format!("streams.{}", stream.id),
                    format!("stream `{}` already exists and is not added", stream.id),
                ));
                skipped_streams.push(stream.id.clone());
                continue;
            }
            let new = taken.claim_exact(&stream.id);
            report.push(note(
                ReportSeverity::Info,
                format!("streams.{}", stream.id),
                format!(
                    "stream `{}` already exists; the imported one is added as `{new}`",
                    stream.id
                ),
            ));
            stream_map.insert(stream.id.clone(), new.clone());
            stream.id = new;
        } else {
            taken.claim_exact(&stream.id);
        }
        out.streams.push(stream);
    }

    // EPG sources and exports.
    let mut taken = IdSet::with(out.epg.sources.iter().map(|s| s.id.clone()));
    let mut source_map = HashMap::new();
    for mut source in std::mem::take(&mut imported.epg.sources) {
        if let Some(stream) = &source.stream {
            if skipped_streams.contains(stream) {
                report.push(note(
                    ReportSeverity::Warning,
                    format!("epg.sources.{}", source.id),
                    format!(
                        "EPG source `{}` reads the skipped stream `{stream}` and is not added",
                        source.id
                    ),
                ));
                continue;
            }
            if let Some(new) = stream_map.get(stream) {
                source.stream = Some(new.clone());
            }
        }
        if let Some(adapter) = &source.adapter
            && let Some(new) = adapter_map.get(adapter)
        {
            source.adapter = Some(new.clone());
        }
        if taken.contains(&source.id) {
            if mode == MergeMode::Skip {
                report.push(note(
                    ReportSeverity::Warning,
                    format!("epg.sources.{}", source.id),
                    format!("EPG source `{}` already exists and is not added", source.id),
                ));
                continue;
            }
            let new = taken.claim_exact(&source.id);
            source_map.insert(source.id.clone(), new.clone());
            source.id = new;
        } else {
            taken.claim_exact(&source.id);
        }
        out.epg.sources.push(source);
    }
    let added_sources: Vec<String> = out.epg.sources.iter().map(|s| s.id.clone()).collect();
    let mut taken = IdSet::with(out.epg.exports.iter().map(|e| e.id.clone()));
    for mut export in std::mem::take(&mut imported.epg.exports) {
        for s in &mut export.sources {
            if let Some(new) = source_map.get(s) {
                s.clone_from(new);
            }
        }
        if export.sources.iter().any(|s| !added_sources.contains(s)) {
            report.push(note(
                ReportSeverity::Warning,
                format!("epg.exports.{}", export.id),
                format!(
                    "EPG export `{}` uses a source that was not added; not added",
                    export.id
                ),
            ));
            continue;
        }
        if taken.contains(&export.id) {
            if mode == MergeMode::Skip {
                report.push(note(
                    ReportSeverity::Warning,
                    format!("epg.exports.{}", export.id),
                    format!("EPG export `{}` already exists and is not added", export.id),
                ));
                continue;
            }
            export.id = taken.claim_exact(&export.id);
        } else {
            taken.claim_exact(&export.id);
        }
        out.epg.exports.push(export);
    }

    add_users(&mut out, std::mem::take(&mut imported.users), &mut report);
    globals_note(&imported, &mut report);
    (out, report)
}

fn add_users(
    out: &mut Config,
    users: Vec<gammity_config::model::User>,
    report: &mut Vec<ReportItem>,
) {
    for user in users {
        if out.users.iter().any(|u| u.name == user.name) {
            report.push(note(
                ReportSeverity::Info,
                format!("users.{}", user.name),
                format!(
                    "user `{}` already exists; the existing user is kept",
                    user.name
                ),
            ));
            continue;
        }
        out.users.push(user);
    }
}

/// Global sections of the import are not applied when adding; say so when they carry
/// settings.
fn globals_note(imported: &Config, report: &mut Vec<ReportItem>) {
    let defaults = Config::default();
    let mut sections = Vec::new();
    if imported.http != defaults.http {
        sections.push("http");
    }
    if imported.auth != defaults.auth {
        sections.push("auth");
    }
    if imported.settings != defaults.settings {
        sections.push("settings");
    }
    if !sections.is_empty() {
        report.push(note(
            ReportSeverity::Warning,
            String::new(),
            format!(
                "the imported {} settings are not applied to this server's config; set them by hand if you need them",
                sections.join(", ")
            ),
        ));
    }
}

fn descramble_mut(input: &mut Input) -> Option<&mut Descramble> {
    match input {
        Input::Udp(i) => i.descramble.as_mut(),
        Input::Http(i) => i.descramble.as_mut(),
        Input::Hls(i) => i.descramble.as_mut(),
        Input::Srt(i) => i.descramble.as_mut(),
        Input::Rist(i) => i.descramble.as_mut(),
        Input::Rtsp(i) => i.descramble.as_mut(),
        Input::File(i) => i.descramble.as_mut(),
        Input::Dvb(i) => i.descramble.as_mut(),
        Input::Stream(i) => i.descramble.as_mut(),
        Input::Image(_)
        | Input::Rtmp(_)
        | Input::Transcode(_)
        | Input::Capture(_)
        | Input::Pcap(_)
        | Input::Gammity(_)
        | Input::Fallback(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use gammity_config::{has_errors, parse_value, validate};
    use serde_json::json;

    use super::*;

    fn config(value: &serde_json::Value) -> Config {
        parse_value(value).expect("parses")
    }

    fn current() -> Config {
        config(&json!({
            "version": 1,
            "http": { "listeners": [ { "bind": "127.0.0.1:8000" } ] },
            "adapters": [ { "id": "a1", "tune": { "system": "dvbc", "frequency_mhz": 362, "symbol_rate": 6900 } } ],
            "streams": [ { "id": "news", "inputs": [ { "type": "udp", "id": "main", "address": "239.1.1.1" } ] } ]
        }))
    }

    fn imported() -> Config {
        config(&json!({
            "version": 1,
            "adapters": [ { "id": "a1", "adapter": 1, "tune": { "system": "dvbc", "frequency_mhz": 394, "symbol_rate": 6900 } } ],
            "streams": [
                { "id": "news", "inputs": [ { "type": "dvb", "id": "main", "adapter": "a1", "pnr": 5 } ] },
                { "id": "sport", "inputs": [ { "type": "udp", "id": "main", "address": "239.1.1.2" } ] }
            ],
            "epg": {
                "sources": [ { "id": "eit-news", "type": "eit", "stream": "news" } ],
                "exports": [ { "id": "news", "sources": ["eit-news"], "file": "/tmp/news.xml" } ]
            }
        }))
    }

    #[test]
    fn rename_follows_references() {
        let (out, report) = merge(&current(), &imported(), MergeMode::Rename);
        assert_eq!(out.adapters.len(), 2);
        assert_eq!(out.adapters[1].id, "a1-2");
        let ids: Vec<&str> = out.streams.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["news", "news-2", "sport"]);
        let Input::Dvb(dvb) = &out.streams[1].inputs[0] else {
            panic!("dvb input")
        };
        assert_eq!(dvb.adapter, "a1-2");
        assert_eq!(out.epg.sources[0].stream.as_deref(), Some("news-2"));
        assert!(!has_errors(&validate(&out)), "{:?}", validate(&out));
        assert!(
            report
                .iter()
                .any(|r| r.message.contains("added as `news-2`"))
        );
    }

    #[test]
    fn skip_leaves_existing_objects_alone() {
        let (out, report) = merge(&current(), &imported(), MergeMode::Skip);
        let ids: Vec<&str> = out.streams.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["news", "sport"]);
        assert_eq!(out.adapters.len(), 1);
        assert!(out.epg.sources.is_empty());
        assert!(out.epg.exports.is_empty());
        assert!(!has_errors(&validate(&out)));
        assert!(report.iter().any(|r| r.severity == ReportSeverity::Warning));
    }

    #[test]
    fn replace_keeps_the_listeners() {
        let (out, _) = merge(&current(), &imported(), MergeMode::Replace);
        assert_eq!(out.http.listeners.len(), 1);
        assert_eq!(out.streams.len(), 2);
        assert_eq!(
            out.adapters[0].tune.as_ref().map(|t| t.frequency_mhz()),
            Some(394.0)
        );
        assert!(!has_errors(&validate(&out)));
    }
}
