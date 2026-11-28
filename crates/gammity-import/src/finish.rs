//! Assembling the converted sections into a config that validates.
//!
//! Every converted object keeps the location it came from. The assembled config is parsed and
//! validated; an object gammity rejects is dropped (an input or output alone when the stream
//! has others) and reported as unsupported with gammity's message, until the config has no
//! errors. Remaining warnings are reported too.

use gammity_config::{Config, ConfigError, Issue, validate};
use serde_json::{Map, Value, json};

use crate::{
    ImportResult,
    report::{Report, ReportSeverity},
};

/// One converted object and where it came from.
#[derive(Debug, Clone)]
pub(crate) struct Item {
    pub(crate) value: Value,
    pub(crate) path: String,
    /// Source location of each input (streams only), parallel to `value.inputs`.
    pub(crate) input_paths: Vec<String>,
    /// Source location of each output (streams only), parallel to `value.outputs`.
    pub(crate) output_paths: Vec<String>,
}

impl Item {
    pub(crate) fn new(value: Value, path: &str) -> Self {
        Self {
            value,
            path: path.to_owned(),
            input_paths: Vec::new(),
            output_paths: Vec::new(),
        }
    }
}

/// The converted sections.
#[derive(Debug, Default)]
pub(crate) struct Out {
    pub(crate) streams: Vec<Item>,
    pub(crate) adapters: Vec<Item>,
    pub(crate) softcam: Vec<Item>,
    pub(crate) users: Vec<Item>,
    pub(crate) epg_sources: Vec<Item>,
    pub(crate) epg_exports: Vec<Item>,
    /// `http` (playlist, trusted proxies) and where it came from.
    pub(crate) http: Map<String, Value>,
    pub(crate) http_path: String,
    /// `auth` (play policy) and where it came from.
    pub(crate) auth: Map<String, Value>,
    pub(crate) auth_path: String,
}

impl Out {
    fn to_value(&self) -> Value {
        let list = |items: &[Item]| Value::Array(items.iter().map(|i| i.value.clone()).collect());
        let mut root = Map::new();
        root.insert("version".to_owned(), json!(1));
        if !self.http.is_empty() {
            root.insert("http".to_owned(), Value::Object(self.http.clone()));
        }
        if !self.auth.is_empty() {
            root.insert("auth".to_owned(), Value::Object(self.auth.clone()));
        }
        if !self.users.is_empty() {
            root.insert("users".to_owned(), list(&self.users));
        }
        if !self.epg_sources.is_empty() || !self.epg_exports.is_empty() {
            let mut epg = Map::new();
            if !self.epg_sources.is_empty() {
                epg.insert("sources".to_owned(), list(&self.epg_sources));
            }
            if !self.epg_exports.is_empty() {
                epg.insert("exports".to_owned(), list(&self.epg_exports));
            }
            root.insert("epg".to_owned(), Value::Object(epg));
        }
        if !self.streams.is_empty() {
            root.insert("streams".to_owned(), list(&self.streams));
        }
        if !self.adapters.is_empty() {
            root.insert("adapters".to_owned(), list(&self.adapters));
        }
        if !self.softcam.is_empty() {
            root.insert("softcam".to_owned(), list(&self.softcam));
        }
        Value::Object(root)
    }

    /// The source location for a gammity path, for reporting warnings.
    fn source_of(&self, path: &str) -> String {
        match locate(path) {
            Some(Loc::Item(section, i, sub)) => {
                let Some(items) = self.section(section) else {
                    return String::new();
                };
                let Some(item) = items.get(i) else {
                    return String::new();
                };
                match sub {
                    Some(Sub::Input(j)) => item.input_paths.get(j).cloned(),
                    Some(Sub::Output(j)) => item.output_paths.get(j).cloned(),
                    None => None,
                }
                .unwrap_or_else(|| item.path.clone())
            }
            Some(Loc::Http) => self.http_path.clone(),
            Some(Loc::Auth) => self.auth_path.clone(),
            None => String::new(),
        }
    }

    fn section(&self, section: Section) -> Option<&Vec<Item>> {
        Some(match section {
            Section::Streams => &self.streams,
            Section::Adapters => &self.adapters,
            Section::Softcam => &self.softcam,
            Section::Users => &self.users,
            Section::EpgSources => &self.epg_sources,
            Section::EpgExports => &self.epg_exports,
        })
    }

    fn section_mut(&mut self, section: Section) -> &mut Vec<Item> {
        match section {
            Section::Streams => &mut self.streams,
            Section::Adapters => &mut self.adapters,
            Section::Softcam => &mut self.softcam,
            Section::Users => &mut self.users,
            Section::EpgSources => &mut self.epg_sources,
            Section::EpgExports => &mut self.epg_exports,
        }
    }

    /// Drops the object an error points at. Returns false when nothing could be dropped.
    fn drop_for(&mut self, issue: &Issue, report: &mut Report) -> bool {
        let reason = format!("gammity rejects it: {}", issue_text(issue));
        match locate(&issue.path) {
            Some(Loc::Item(section, i, sub)) => {
                let items = self.section_mut(section);
                if i >= items.len() {
                    return false;
                }
                let what = section.what();
                let item = &mut items[i];
                if section == Section::Streams {
                    let count = |key: &str, item: &Item| {
                        item.value
                            .get(key)
                            .and_then(Value::as_array)
                            .map_or(0, Vec::len)
                    };
                    match sub {
                        Some(Sub::Input(j))
                            if count("inputs", item) > 1 && j < item.input_paths.len() =>
                        {
                            if let Some(inputs) =
                                item.value.get_mut("inputs").and_then(Value::as_array_mut)
                            {
                                inputs.remove(j);
                            }
                            let path = item.input_paths.remove(j);
                            report.unsupported(&path, format!("input not imported; {reason}"));
                            return true;
                        }
                        Some(Sub::Output(j)) if j < item.output_paths.len() => {
                            if let Some(outputs) =
                                item.value.get_mut("outputs").and_then(Value::as_array_mut)
                            {
                                outputs.remove(j);
                            }
                            let path = item.output_paths.remove(j);
                            report.unsupported(&path, format!("output not imported; {reason}"));
                            return true;
                        }
                        _ => {}
                    }
                }
                let removed = items.remove(i);
                report.unsupported(&removed.path, format!("{what} not imported; {reason}"));
                true
            }
            Some(Loc::Http) => {
                self.http.clear();
                report.unsupported(
                    &self.http_path,
                    format!("HTTP settings not imported; {reason}"),
                );
                true
            }
            Some(Loc::Auth) => {
                self.auth.clear();
                report.unsupported(
                    &self.auth_path,
                    format!("access settings not imported; {reason}"),
                );
                true
            }
            None => false,
        }
    }
}

fn issue_text(issue: &Issue) -> String {
    if issue.path.is_empty() {
        issue.message.clone()
    } else {
        format!("{}: {}", issue.path, issue.message)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    Streams,
    Adapters,
    Softcam,
    Users,
    EpgSources,
    EpgExports,
}

impl Section {
    fn what(self) -> &'static str {
        match self {
            Self::Streams => "stream",
            Self::Adapters => "adapter",
            Self::Softcam => "softcam",
            Self::Users => "user",
            Self::EpgSources => "EPG source",
            Self::EpgExports => "EPG export",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sub {
    Input(usize),
    Output(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Loc {
    Item(Section, usize, Option<Sub>),
    Http,
    Auth,
}

/// `name[3]` at the start of `path`: the index and the rest after it.
fn indexed<'a>(path: &'a str, name: &str) -> Option<(usize, &'a str)> {
    let rest = path.strip_prefix(name)?.strip_prefix('[')?;
    let (index, rest) = rest.split_once(']')?;
    Some((index.parse().ok()?, rest))
}

fn locate(path: &str) -> Option<Loc> {
    for (name, section) in [
        ("streams", Section::Streams),
        ("adapters", Section::Adapters),
        ("softcam", Section::Softcam),
        ("users", Section::Users),
        ("epg.sources", Section::EpgSources),
        ("epg.exports", Section::EpgExports),
    ] {
        if let Some((i, rest)) = indexed(path, name) {
            let rest = rest.strip_prefix('.').unwrap_or(rest);
            let sub = if let Some((j, _)) = indexed(rest, "inputs") {
                Some(Sub::Input(j))
            } else {
                indexed(rest, "outputs").map(|(j, _)| Sub::Output(j))
            };
            return Some(Loc::Item(section, i, sub));
        }
    }
    if path == "http" || path.starts_with("http.") {
        return Some(Loc::Http);
    }
    if path == "auth" || path.starts_with("auth.") {
        return Some(Loc::Auth);
    }
    None
}

/// Assembles the config, dropping what gammity rejects.
pub(crate) fn finish(mut out: Out, mut report: Report) -> ImportResult {
    // Every round drops one object, so this ends; the bound is a safety net.
    let limit = 4
        * (out.streams.len()
            + out.adapters.len()
            + out.softcam.len()
            + out.users.len()
            + out.epg_sources.len()
            + out.epg_exports.len())
        + 16;
    for _ in 0..limit {
        let value = out.to_value();
        let config = match gammity_config::parse_value(&value) {
            Ok(config) => config,
            Err(ConfigError::Parse(issue)) => {
                if out.drop_for(&issue, &mut report) {
                    continue;
                }
                return give_up(report, &issue);
            }
            Err(err) => {
                let issues = err.issues();
                let Some(issue) = issues.iter().find(|i| i.is_error()) else {
                    return give_up(report, &Issue::error("", err.to_string()));
                };
                if out.drop_for(issue, &mut report) {
                    continue;
                }
                return give_up(report, issue);
            }
        };
        let issues = validate(&config);
        if let Some(issue) = issues.iter().find(|i| i.is_error()) {
            if out.drop_for(issue, &mut report) {
                continue;
            }
            return give_up(report, issue);
        }
        for issue in issues {
            let path = out.source_of(&issue.path);
            report.warn(
                &path,
                format!("{}{}", crate::report::VALIDATION_PREFIX, issue_text(&issue)),
            );
        }
        return ImportResult {
            config,
            report: report.items,
        };
    }
    give_up(
        report,
        &Issue::error("", "the converted config did not settle"),
    )
}

/// The last resort: an empty config and the reason. Not expected to happen.
fn give_up(mut report: Report, issue: &Issue) -> ImportResult {
    report.items.push(crate::ReportItem::new(
        ReportSeverity::Unsupported,
        "",
        format!(
            "the conversion produced a config gammity cannot use ({}); nothing was imported",
            issue_text(issue)
        ),
    ));
    ImportResult {
        config: Config::default(),
        report: report.items,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locates_paths() {
        assert_eq!(
            locate("streams[2].inputs[1].adapter"),
            Some(Loc::Item(Section::Streams, 2, Some(Sub::Input(1))))
        );
        assert_eq!(
            locate("streams[0].outputs[3]"),
            Some(Loc::Item(Section::Streams, 0, Some(Sub::Output(3))))
        );
        assert_eq!(
            locate("epg.exports[1].sources[0]"),
            Some(Loc::Item(Section::EpgExports, 1, None))
        );
        assert_eq!(locate("http.trusted_proxies[0]"), Some(Loc::Http));
        assert_eq!(locate("logging"), None);
    }

    #[test]
    fn a_rejected_input_is_dropped_alone_and_a_rejected_stream_entirely() {
        let mut out = Out::default();
        let mut stream = Item::new(
            json!({ "id": "s", "inputs": [
                { "type": "udp", "id": "a", "address": "239.1.1.1" },
                { "type": "dvb", "id": "b", "adapter": "missing" }
            ] }),
            "make_stream[0]",
        );
        stream.input_paths = vec![
            "make_stream[0].input[0]".into(),
            "make_stream[0].input[1]".into(),
        ];
        out.streams.push(stream);
        out.streams.push(Item::new(
            json!({ "id": "t", "inputs": [ { "type": "dvb", "id": "a", "adapter": "missing" } ] }),
            "make_stream[1]",
        ));
        let result = finish(out, Report::default());
        assert_eq!(result.config.streams.len(), 1);
        assert_eq!(result.config.streams[0].inputs.len(), 1);
        let paths: Vec<&str> = result
            .report
            .iter()
            .filter(|r| r.severity == ReportSeverity::Unsupported)
            .map(|r| r.path_in_source.as_str())
            .collect();
        assert_eq!(paths, ["make_stream[0].input[1]", "make_stream[1]"]);
    }
}
