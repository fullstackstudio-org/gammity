//! Cesbo Astra.
//!
//! Two input formats are understood:
//!
//! - the JSON config of Astra 5 and later (`/etc/astra/astra.conf`): `make_stream`,
//!   `dvb_tune`, `softcam`, `users`, `settings`, `categories`, ...;
//! - the Lua scripts of older versions: `make_channel{...}`, `make_stream{...}`,
//!   `dvb_tune{...}`, `newcamd{...}`. Only the table literals are read ([`lua`]); the script is
//!   never executed.
//!
//! Both are first brought into one shape ([`Doc`]) and then mapped onto gammity sections:
//! adapters ([`adapter`]), softcams, users and global settings ([`misc`]) and streams with
//! their inputs, outputs, processing, failover and EPG export ([`stream`]). The mapping
//! follows `docs/astra-migration.md`; what has no gammity equivalent is reported, never
//! guessed.

mod adapter;
pub(crate) mod lua;
mod misc;
mod stream;
pub(crate) mod url;

use std::collections::HashMap;

use serde_json::{Map, Value};

use crate::{
    ImportError, ImportResult, Importer,
    finish::{self, Item, Out},
    ids::IdSet,
    report::Report,
};

/// The Astra importer.
#[derive(Debug, Clone, Copy)]
pub struct AstraImporter;

impl Importer for AstraImporter {
    fn import(&self, input: &[u8]) -> Result<ImportResult, ImportError> {
        let text = std::str::from_utf8(input)
            .map_err(|e| ImportError::new(format!("the file is not UTF-8 text: {e}"), None))?;
        let text = text.trim_start_matches('\u{feff}');
        let mut report = Report::default();
        let doc = read(text, &mut report)?;
        let mut conv = Conv::new(report);
        conv.convert(&doc);
        Ok(finish::finish(conv.out, conv.report))
    }
}

/// One object of the source with its location.
#[derive(Debug, Clone)]
pub(crate) struct Entry {
    /// Location for the report, for example `make_stream[3]` or `line 12: make_channel`.
    pub(crate) path: String,
    /// The object.
    pub(crate) value: Map<String, Value>,
    /// The Lua variable the result was assigned to (`sat = dvb_tune{...}`).
    pub(crate) var: Option<String>,
}

impl Entry {
    pub(crate) fn get(&self, key: &str) -> Option<&Value> {
        self.value.get(key).filter(|v| !v.is_null())
    }
}

/// The source, brought into one shape.
#[derive(Debug, Default)]
pub(crate) struct Doc {
    pub(crate) streams: Vec<Entry>,
    pub(crate) adapters: Vec<Entry>,
    pub(crate) softcams: Vec<Entry>,
    /// Users: name and object.
    pub(crate) users: Vec<(String, Entry)>,
    /// `settings` (and the Lua globals that correspond to settings).
    pub(crate) settings: Option<Entry>,
    /// Top-level `hls` (`quantity`, `duration`).
    pub(crate) hls: Option<Entry>,
    /// Top-level `categories`, in display order.
    pub(crate) categories: Vec<String>,
}

/// Reads JSON or Lua into a [`Doc`].
fn read(text: &str, report: &mut Report) -> Result<Doc, ImportError> {
    let trimmed = text.trim_start();
    if trimmed.is_empty() {
        return Err(ImportError::new("the file is empty", None));
    }
    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        let mut value: Value = serde_json::from_str(text)
            .map_err(|e| ImportError::new(format!("invalid JSON: {e}"), Some(e.line())))?;
        // Objects keyed by name (users, ...) are read in name order, whatever the order of the
        // file, so the import does not depend on how the file was written.
        gammity_config::document::sort_keys(&mut value);
        let Value::Object(root) = value else {
            return Err(ImportError::new(
                "an Astra JSON config is an object with make_stream, dvb_tune, ...",
                None,
            ));
        };
        return Ok(read_json(root, report));
    }
    read_lua(text, report)
}

const JSON_IGNORED_SILENTLY: &[&str] = &["$schema"];

fn read_json(root: Map<String, Value>, report: &mut Report) -> Doc {
    let mut doc = Doc::default();
    let mut recognised = false;
    for (key, value) in root {
        match key.as_str() {
            "make_stream" | "streams" => {
                recognised = true;
                doc.streams = entries(&key, value, report);
            }
            "dvb_tune" | "adapters" => {
                recognised = true;
                doc.adapters = entries(&key, value, report);
            }
            "softcam" => {
                recognised = true;
                doc.softcams = entries(&key, value, report);
            }
            "users" => {
                recognised = true;
                doc.users = users(value, report);
            }
            "settings" => {
                recognised = true;
                if let Value::Object(map) = value {
                    doc.settings = Some(Entry {
                        path: "settings".to_owned(),
                        value: map,
                        var: None,
                    });
                }
            }
            "hls" => {
                if let Value::Object(map) = value {
                    doc.hls = Some(Entry {
                        path: "hls".to_owned(),
                        value: map,
                        var: None,
                    });
                }
            }
            "categories" => {
                doc.categories = categories(&value);
            }
            "log" => {
                report
                    .info("log", "logging settings are not converted")
                    .hint("set `logging` (level, file, syslog) in gammity; see docs/operations.md");
            }
            "interface" => {
                report.info(
                    "interface",
                    "dashboard layout settings of Astra are not converted",
                );
            }
            "gid" => {
                report.info(
                    "gid",
                    "the Astra licence group id has no meaning in gammity",
                );
            }
            "servers" => {
                report
                    .info(
                        "servers",
                        "the server list of the Astra dashboard is not converted",
                    )
                    .hint("list other gammity instances in `ui.servers`");
            }
            "auth" => {
                // Some versions keep `auth` at the top level instead of in `settings`.
                if let Value::Object(map) = value {
                    let settings = doc.settings.get_or_insert_with(|| Entry {
                        path: "settings".to_owned(),
                        value: Map::new(),
                        var: None,
                    });
                    settings.value.insert("auth".to_owned(), Value::Object(map));
                }
            }
            "cas" => {
                report
                    .unsupported("cas", "Simulcrypt CAS settings are not converted")
                    .hint("configure `cas` and the `scramble` section of the streams by hand; see docs/cas.md");
            }
            k if JSON_IGNORED_SILENTLY.contains(&k) => {}
            other => {
                report.unsupported(other, format!("unknown top-level key `{other}` is ignored"));
            }
        }
    }
    if !recognised {
        report.warn(
            "",
            "the file has none of make_stream, dvb_tune, softcam, users or settings; is it an Astra config?",
        );
    }
    doc
}

/// Entries of a section that is an array of objects or an object of objects keyed by id.
fn entries(key: &str, value: Value, report: &mut Report) -> Vec<Entry> {
    match value {
        Value::Array(items) => items
            .into_iter()
            .enumerate()
            .filter_map(|(i, item)| {
                let path = format!("{key}[{i}]");
                match item {
                    Value::Object(map) => Some(Entry {
                        path,
                        value: map,
                        var: None,
                    }),
                    _ => {
                        report.unsupported(&path, "not an object; ignored");
                        None
                    }
                }
            })
            .collect(),
        Value::Object(map) => map
            .into_iter()
            .filter_map(|(id, item)| {
                let path = format!("{key}.{id}");
                match item {
                    Value::Object(mut obj) => {
                        obj.entry("id").or_insert(Value::String(id));
                        Some(Entry {
                            path,
                            value: obj,
                            var: None,
                        })
                    }
                    _ => {
                        report.unsupported(&path, "not an object; ignored");
                        None
                    }
                }
            })
            .collect(),
        _ => {
            report.unsupported(key, "expected a list; ignored");
            Vec::new()
        }
    }
}

fn users(value: Value, report: &mut Report) -> Vec<(String, Entry)> {
    match value {
        Value::Object(map) => map
            .into_iter()
            .filter_map(|(name, user)| match user {
                Value::Object(obj) => Some((
                    name.clone(),
                    Entry {
                        path: format!("users.{name}"),
                        value: obj,
                        var: None,
                    },
                )),
                _ => {
                    report.unsupported(&format!("users.{name}"), "not an object; ignored");
                    None
                }
            })
            .collect(),
        Value::Array(items) => items
            .into_iter()
            .enumerate()
            .filter_map(|(i, user)| {
                let path = format!("users[{i}]");
                let obj = match user {
                    Value::Object(obj) => obj,
                    _ => {
                        report.unsupported(&path, "not an object; ignored");
                        return None;
                    }
                };
                let name = obj
                    .get("name")
                    .or_else(|| obj.get("login"))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                match name {
                    Some(name) => Some((
                        name,
                        Entry {
                            path,
                            value: obj,
                            var: None,
                        },
                    )),
                    None => {
                        report.unsupported(&path, "a user without a name; ignored");
                        None
                    }
                }
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn categories(value: &Value) -> Vec<String> {
    match value {
        Value::Array(items) => items
            .iter()
            .filter_map(|c| match c {
                Value::String(s) => Some(s.clone()),
                Value::Object(o) => o.get("name").and_then(Value::as_str).map(str::to_owned),
                _ => None,
            })
            .collect(),
        Value::Object(map) => map.keys().cloned().collect(),
        _ => Vec::new(),
    }
}

/// Lua functions whose single table argument is a stream.
const LUA_STREAM_FUNCS: &[&str] = &["make_channel", "make_stream"];
/// Lua functions that are global settings without a gammity counterpart.
const LUA_INFO_FUNCS: &[&str] = &["log.set", "pidfile", "astra.version", "set_log"];

fn read_lua(text: &str, report: &mut Report) -> Result<Doc, ImportError> {
    let statements = lua::parse(text).map_err(|e| ImportError::new(e.message, Some(e.line)))?;
    let mut doc = Doc::default();
    let mut vars = lua::Vars::new();
    let mut recognised = false;
    for statement in statements {
        match statement {
            lua::Statement::Skipped { line, what } => {
                report
                    .unsupported(&format!("line {line}"), format!("{what} is not converted"))
                    .hint("rewrite what it builds as plain make_channel/dvb_tune tables, or add it to the gammity config by hand");
            }
            lua::Statement::Assign {
                line,
                names,
                values,
            } => {
                for (i, name) in names.iter().enumerate() {
                    match values.get(i) {
                        Some(lua::Expr::Call(call)) => {
                            recognised |=
                                lua_call(&mut doc, report, &vars, line, call, Some(name.clone()));
                        }
                        Some(
                            value @ (lua::Expr::Str(_)
                            | lua::Expr::Num(_)
                            | lua::Expr::Bool(_)
                            | lua::Expr::Table(_)),
                        ) => {
                            vars.insert(name.clone(), value.clone());
                        }
                        Some(lua::Expr::Other(what)) => {
                            report.unsupported(
                                &format!("line {line}"),
                                format!("`{name}` is set to {what}, which is not evaluated"),
                            );
                        }
                        _ => {}
                    }
                }
            }
            lua::Statement::Call { line, call } => {
                recognised |= lua_call(&mut doc, report, &vars, line, &call, None);
            }
        }
    }
    if !recognised {
        return Err(ImportError::new(
            "neither JSON nor an Astra Lua script with make_channel, make_stream or dvb_tune",
            None,
        ));
    }
    Ok(doc)
}

/// Handles one Lua call. Returns whether it was an Astra function this importer knows.
fn lua_call(
    doc: &mut Doc,
    report: &mut Report,
    vars: &lua::Vars,
    line: usize,
    call: &lua::Call,
    var: Option<String>,
) -> bool {
    let path = format!("line {line}: {}", call.func);
    let table = || match call.args.first().map(|a| lua::to_json(a, vars)) {
        Some(Value::Object(map)) => Some(map),
        _ => None,
    };
    let func = call.func.as_str();
    if LUA_STREAM_FUNCS.contains(&func) {
        match table() {
            Some(value) => doc.streams.push(Entry { path, value, var }),
            None => {
                report.unsupported(&path, "expected a table argument; ignored");
            }
        }
        return true;
    }
    match func {
        "dvb_tune" => {
            match table() {
                Some(value) => doc.adapters.push(Entry { path, value, var }),
                None => {
                    report.unsupported(&path, "expected a table argument; ignored");
                }
            }
            true
        }
        "newcamd" => {
            match table() {
                Some(mut value) => {
                    value
                        .entry("type")
                        .or_insert(Value::String("newcamd".to_owned()));
                    doc.softcams.push(Entry { path, value, var });
                }
                None => {
                    report.unsupported(&path, "expected a table argument; ignored");
                }
            }
            true
        }
        "make_t2mi_decap" => {
            report
                .unsupported(&path, "`make_t2mi_decap` is not converted: gammity decapsulates T2-MI inside the source")
                .hint("set `t2mi: { \"pid\": ..., \"plp\": ... }` on the adapter (`adapters[].t2mi`) or on the udp, http, srt or file input that carries the T2-MI feed");
            true
        }
        "cccam" | "camd35" | "cs378x" => {
            report
                .unsupported(&path, format!("softcam protocol `{func}` is not supported; only newcamd is"))
                .hint("expose the card through a newcamd port of your card server (OSCam supports this)");
            true
        }
        "ci_extend" | "biss_encrypt" | "make_dvb_ci" => {
            report.unsupported(&path, format!("`{func}` is not supported"));
            true
        }
        "http_server" | "make_http_server" | "http_play" => {
            report
                .warn(&path, "the Lua HTTP server is not converted")
                .hint("configure `http.listeners` with the `play` role and give streams an `http_ts` or `hls` output");
            true
        }
        f if LUA_INFO_FUNCS.contains(&f) => {
            report.info(&path, "global setting not converted");
            true
        }
        other => {
            report.unsupported(&path, format!("call of `{other}` is not converted"));
            false
        }
    }
}

/// The conversion state.
pub(crate) struct Conv {
    pub(crate) report: Report,
    pub(crate) out: Out,
    pub(crate) stream_ids: IdSet,
    pub(crate) adapter_ids: IdSet,
    pub(crate) softcam_ids: IdSet,
    pub(crate) epg_source_ids: IdSet,
    pub(crate) epg_export_ids: IdSet,
    /// Source adapter id (and Lua variable and name) -> gammity id.
    pub(crate) adapter_map: HashMap<String, String>,
    /// Source adapter ids that could not be converted.
    pub(crate) adapters_skipped: HashMap<String, String>,
    /// Source softcam id (and Lua variable) -> gammity id.
    pub(crate) softcam_map: HashMap<String, String>,
    /// Source softcam ids that could not be converted.
    pub(crate) softcams_skipped: HashMap<String, String>,
    /// gammity adapter ids whose CI slot an input uses (`dvb://a#cam`).
    pub(crate) adapters_with_ci: Vec<String>,
    /// Global settings.
    pub(crate) globals: misc::Globals,
    /// Whether the fixed-TOT-offset hint was reported already (once per import).
    pub(crate) tot_hint_given: bool,
    /// Astra package name -> ids of the gammity streams that list it (`packages` of a
    /// stream). Packages do not exist in gammity: a user's packages are expanded to this list
    /// of stream ids.
    pub(crate) package_streams: std::collections::BTreeMap<String, Vec<String>>,
    /// The users of the source, for the play access built after the streams are known.
    pub(crate) access_users: Vec<(String, Entry)>,
}

impl Conv {
    fn new(report: Report) -> Self {
        Self {
            report,
            out: Out::default(),
            stream_ids: IdSet::default(),
            adapter_ids: IdSet::default(),
            softcam_ids: IdSet::default(),
            epg_source_ids: IdSet::default(),
            epg_export_ids: IdSet::default(),
            adapter_map: HashMap::new(),
            adapters_skipped: HashMap::new(),
            softcam_map: HashMap::new(),
            softcams_skipped: HashMap::new(),
            adapters_with_ci: Vec::new(),
            globals: misc::Globals::default(),
            tot_hint_given: false,
            package_streams: std::collections::BTreeMap::new(),
            access_users: Vec::new(),
        }
    }

    fn convert(&mut self, doc: &Doc) {
        self.globals_from(doc);
        for entry in &doc.softcams {
            self.softcam(entry);
        }
        for entry in &doc.adapters {
            self.adapter(entry);
        }
        for entry in &doc.streams {
            self.stream(entry, &doc.categories);
        }
        self.enable_ci_slots();
        for (name, entry) in &doc.users {
            self.user(name, entry);
        }
        self.finish_access_users();
    }

    /// Records the report path of a renamed id.
    pub(crate) fn note_id(&mut self, path: &str, what: &str, from: &str, to: &str) {
        if from != to {
            self.report
                .info(path, format!("{what} id `{from}` became `{to}`"));
        }
    }

    pub(crate) fn push_item(list: &mut Vec<Item>, value: Value, path: &str) {
        list.push(Item::new(value, path));
    }
}
