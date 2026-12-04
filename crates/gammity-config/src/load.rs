//! Reading, parsing and validating a config file.

use std::{fmt, path::Path};

use serde_json::Value;

use serde::de::DeserializeOwned;

use crate::{
    model::{
        ClusterNode, Config, DashOutput, DvbInput, DvbcTune, Dvbs2Tune, DvbsTune, Dvbt2Tune,
        DvbtTune, FileInput, HlsInput, HlsOutput, HttpInput, HttpTsOutput, IcecastOutput, LinkPeer,
        LinkUpstream, ManagedNode, PcapInput, PreviewOutput, RtmpInput, RtmpOutput, RtspInput,
        SrtInput, SrtOutput, StreamInput, UdpInput, UdpOutput,
    },
    validate::{Issue, has_errors, validate},
};

/// A config that parsed and validated without errors.
#[derive(Debug, Clone, PartialEq)]
pub struct Loaded {
    /// The configuration.
    pub config: Config,
    /// Non-fatal findings (never contains errors).
    pub warnings: Vec<Issue>,
}

/// Why a config could not be loaded.
#[derive(Debug, Clone, PartialEq)]
pub enum ConfigError {
    /// The file could not be read.
    Read {
        /// The file path.
        path: String,
        /// The operating system's message.
        message: String,
    },
    /// The text is not valid JSON.
    Syntax {
        /// 1-based line.
        line: usize,
        /// 1-based column.
        column: usize,
        /// The parser's message.
        message: String,
    },
    /// The JSON does not match the schema: wrong type, unknown or missing key, bad value.
    Parse(Issue),
    /// The config parsed but semantic validation found errors (warnings are included).
    Invalid(Vec<Issue>),
}

impl ConfigError {
    /// All findings as issues, for uniform reporting.
    #[must_use]
    pub fn issues(&self) -> Vec<Issue> {
        match self {
            Self::Read { path, message } => vec![Issue::error("", format!("{path}: {message}"))],
            Self::Syntax {
                line,
                column,
                message,
            } => vec![Issue::error(
                "",
                format!("invalid JSON at line {line}, column {column}: {message}"),
            )],
            Self::Parse(issue) => vec![issue.clone()],
            Self::Invalid(issues) => issues.clone(),
        }
    }
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let issues = self.issues();
        let errors = issues.iter().filter(|i| i.is_error());
        for (n, issue) in errors.enumerate() {
            if n > 0 {
                writeln!(f)?;
            }
            write!(f, "{issue}")?;
        }
        Ok(())
    }
}

impl std::error::Error for ConfigError {}

/// Read, parse and validate a config file.
pub fn load_file(path: impl AsRef<Path>) -> Result<Loaded, ConfigError> {
    let path = path.as_ref();
    let text = std::fs::read_to_string(path).map_err(|e| ConfigError::Read {
        path: path.display().to_string(),
        message: e.to_string(),
    })?;
    load_str(&text)
}

/// Parse and validate config text.
pub fn load_str(text: &str) -> Result<Loaded, ConfigError> {
    load_value(&syntax_checked(text)?)
}

/// Parse and validate an already parsed JSON value. Astra-style URL options in the inputs
/// are expanded first ([`crate::url_options`]); their warnings come first in
/// [`Loaded::warnings`].
pub fn load_value(value: &Value) -> Result<Loaded, ConfigError> {
    let (config, mut findings) = expand_and_parse(value)?;
    findings.extend(validate(&config));
    split(config, findings)
}

/// Validate a parsed config and split the findings.
pub fn finish(config: Config) -> Result<Loaded, ConfigError> {
    let issues = validate(&config);
    split(config, issues)
}

fn split(config: Config, issues: Vec<Issue>) -> Result<Loaded, ConfigError> {
    if has_errors(&issues) {
        Err(ConfigError::Invalid(issues))
    } else {
        Ok(Loaded {
            config,
            warnings: issues,
        })
    }
}

/// Expands the URL options, then deserializes. Errors in the options end the load with all
/// findings so far.
fn expand_and_parse(value: &Value) -> Result<(Config, Vec<Issue>), ConfigError> {
    let mut value = value.clone();
    let mut findings = crate::url_options::expand(&mut value);
    // Packages were removed: say so with the replacement, before serde's "unknown field".
    findings.extend(crate::removed::check(&value));
    if has_errors(&findings) {
        return Err(ConfigError::Invalid(findings));
    }
    Ok((parse_expanded(&value)?, findings))
}

/// Parse config text without semantic validation.
pub fn parse_str(text: &str) -> Result<Config, ConfigError> {
    parse_value(&syntax_checked(text)?)
}

fn syntax_checked(text: &str) -> Result<Value, ConfigError> {
    serde_json::from_str(text).map_err(|e| ConfigError::Syntax {
        line: e.line(),
        column: e.column(),
        message: e.to_string(),
    })
}

/// Parse a JSON value into a [`Config`] without semantic validation. Errors carry the exact
/// path of the offending key, for example `streams[2].outputs[0].port`. URL options are
/// expanded; their warnings are dropped (use [`load_value`] to get them).
pub fn parse_value(value: &Value) -> Result<Config, ConfigError> {
    expand_and_parse(value).map(|(config, _)| config)
}

fn parse_expanded(value: &Value) -> Result<Config, ConfigError> {
    match serde_path_to_error::deserialize::<_, Config>(value) {
        Ok(config) => Ok(config.resolved()),
        Err(err) => {
            let path = err.path().to_string();
            let path = if path == "." { String::new() } else { path };
            let (path, inner) = refine(value, path, err.inner().to_string());
            Err(ConfigError::Parse(describe(&path, &inner)))
        }
    }
}

/// `serde_path_to_error` loses the path inside internally tagged enums (`inputs[]`, `outputs[]`):
/// serde buffers the content to find the `type` tag. When the error stops at such an element,
/// deserialize it into the concrete variant struct (without the tag) to find the deeper path.
fn refine(root: &Value, path: String, message: String) -> (String, String) {
    let Some(Value::Object(element)) = lookup(root, &path) else {
        return (path, message);
    };
    // `adapters[].tune` is tagged by `system`: same loss of the path.
    if path
        .strip_suffix(".tune")
        .is_some_and(|head| is_element_of(head, "adapters"))
    {
        return refine_tag(element, "system", path, message, |tag, value| match tag {
            "dvbs" => variant_error::<DvbsTune>(value),
            "dvbs2" => variant_error::<Dvbs2Tune>(value),
            "dvbt" => variant_error::<DvbtTune>(value),
            "dvbt2" => variant_error::<Dvbt2Tune>(value),
            "dvbc" => variant_error::<DvbcTune>(value),
            _ => None,
        });
    }
    // `nodes[]` is tagged by `relation`.
    if path.starts_with("nodes[") && is_element_of(&path, "nodes") {
        return refine_tag(element, "relation", path, message, |tag, value| match tag {
            "upstream" => variant_error::<LinkUpstream>(value),
            "downstream" => variant_error::<LinkPeer>(value),
            "neighbor" => variant_error::<ClusterNode>(value),
            "managed" => variant_error::<ManagedNode>(value),
            _ => None,
        });
    }
    let kind = if is_element_of(&path, "inputs") {
        Kind::Input
    } else if is_element_of(&path, "outputs") {
        Kind::Output
    } else {
        return (path, message);
    };
    let mut fields = element.clone();
    let Some(Value::String(tag)) = fields.remove("type") else {
        return (path, message);
    };
    let value = Value::Object(fields);
    let found = match (kind, tag.as_str()) {
        (Kind::Input, "udp") => variant_error::<UdpInput>(&value),
        (Kind::Input, "http") => variant_error::<HttpInput>(&value),
        (Kind::Input, "hls") => variant_error::<HlsInput>(&value),
        (Kind::Input, "srt") => variant_error::<SrtInput>(&value),
        (Kind::Input, "rist") => variant_error::<crate::model::RistInput>(&value),
        (Kind::Input, "rtsp") => variant_error::<RtspInput>(&value),
        (Kind::Input, "rtmp") => variant_error::<RtmpInput>(&value),
        (Kind::Input, "file") => variant_error::<FileInput>(&value),
        (Kind::Input, "pcap") => variant_error::<PcapInput>(&value),
        (Kind::Input, "dvb") => variant_error::<DvbInput>(&value),
        (Kind::Input, "stream") => variant_error::<StreamInput>(&value),
        (Kind::Output, "udp") => variant_error::<UdpOutput>(&value),
        (Kind::Output, "http_ts") => variant_error::<HttpTsOutput>(&value),
        (Kind::Output, "hls") => variant_error::<HlsOutput>(&value),
        (Kind::Output, "dash") => variant_error::<DashOutput>(&value),
        (Kind::Output, "icecast") => variant_error::<IcecastOutput>(&value),
        (Kind::Output, "srt") => variant_error::<SrtOutput>(&value),
        (Kind::Output, "rist") => variant_error::<crate::model::RistOutput>(&value),
        (Kind::Output, "preview") => variant_error::<PreviewOutput>(&value),
        (Kind::Output, "rtmp") => variant_error::<RtmpOutput>(&value),
        _ => None,
    };
    match found {
        Some((sub, inner)) if sub != "." => (format!("{path}.{sub}"), inner),
        Some((_, inner)) => (path, inner),
        None => (path, message),
    }
}

/// Deserialize `element` without its `tag` key into the variant `find` picks, to get the deeper
/// error path.
fn refine_tag(
    element: &serde_json::Map<String, Value>,
    tag_key: &str,
    path: String,
    message: String,
    find: impl Fn(&str, &Value) -> Option<(String, String)>,
) -> (String, String) {
    let mut fields = element.clone();
    let Some(Value::String(tag)) = fields.remove(tag_key) else {
        return (path, message);
    };
    match find(&tag, &Value::Object(fields)) {
        Some((sub, inner)) if sub != "." => (format!("{path}.{sub}"), inner),
        Some((_, inner)) => (path, inner),
        None => (path, message),
    }
}

fn variant_error<T: DeserializeOwned>(value: &Value) -> Option<(String, String)> {
    serde_path_to_error::deserialize::<_, T>(value)
        .err()
        .map(|e| (e.path().to_string(), e.inner().to_string()))
}

#[derive(Clone, Copy)]
enum Kind {
    Input,
    Output,
}

fn is_element_of(path: &str, array: &str) -> bool {
    path.strip_suffix(']')
        .and_then(|p| p.rsplit_once('['))
        .is_some_and(|(head, _)| head.ends_with(array))
}

/// Follow a `a.b[2].c` path through a JSON value.
fn lookup<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    let mut current = root;
    if path.is_empty() {
        return Some(current);
    }
    for part in path.split('.') {
        let (key, indexes) = match part.find('[') {
            Some(pos) => (&part[..pos], &part[pos..]),
            None => (part, ""),
        };
        if !key.is_empty() {
            current = current.get(key)?;
        }
        for index in indexes.split('[').filter(|s| !s.is_empty()) {
            let n: usize = index.trim_end_matches(']').parse().ok()?;
            current = current.get(n)?;
        }
    }
    Some(current)
}

/// Turn a serde error message into a user-facing issue, moving the offending key into the path.
fn describe(path: &str, message: &str) -> Issue {
    let join = |key: &str| {
        if path.is_empty() {
            key.to_owned()
        } else {
            format!("{path}.{key}")
        }
    };
    if let Some(rest) = message.strip_prefix("unknown field `")
        && let Some((key, tail)) = rest.split_once('`')
    {
        let allowed = tail
            .strip_prefix(", expected one of ")
            .or_else(|| tail.strip_prefix(", expected "))
            .map(|a| a.replace('`', ""));
        let text = match allowed {
            Some(allowed) => format!("unknown key {key:?}, allowed: {allowed}"),
            None => format!("unknown key {key:?}"),
        };
        let at = if path == key || path.ends_with(&format!(".{key}")) {
            path.to_owned()
        } else {
            join(key)
        };
        return Issue::error(at, text);
    }
    if let Some(rest) = message.strip_prefix("missing field `")
        && let Some((key, _)) = rest.split_once('`')
    {
        return Issue::error(path, format!("verplichte sleutel {key:?} ontbreekt"));
    }
    Issue::error(path, message)
}
