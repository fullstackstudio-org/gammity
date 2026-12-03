//! `make_stream` / `make_channel` -> `streams[]`, with inputs, outputs, processing, failover
//! and EPG export.

use std::net::IpAddr;

use serde_json::{Map, Value, json};

use super::{
    Conv, Entry,
    url::{Address, split_endpoint},
};
use crate::{
    finish::Item,
    ids::IdSet,
    value::{as_bool, as_i64, as_text, as_u64, show},
};

/// Stream-level processing that Astra writes as input options or stream keys.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct Processing {
    set_pnr: Option<u64>,
    set_tsid: Option<u64>,
    set_onid: Option<u64>,
    pid_map: Vec<(String, u64)>,
    drop_pids: Vec<String>,
    keep_pids: Vec<String>,
    no_eit: bool,
    no_sdt: bool,
    pass_sdt: bool,
    pass_eit: bool,
    no_tdt: bool,
    tdt_generate: bool,
    /// `processing.psi.tot` (country, fixed offset).
    tot: Option<Value>,
    cc_limit: Option<u64>,
    languages: Vec<String>,
    service_name: Option<String>,
    service_provider: Option<String>,
    service_type: Option<u64>,
}

/// Stream keys that are read by [`Conv::stream`].
const STREAM_KEYS: &[&str] = &[
    "id",
    "name",
    "type",
    "enable",
    "input",
    "output",
    "backup_type",
    "backup_initial_delay",
    "backup_start_delay",
    "backup_return_delay",
    "http_keep_active",
    "no_event",
    "epg_export",
    "epg_export_codepage",
    "epg_export_format",
    "xmltv_id",
    "groups",
    "packages",
    "set_pnr",
    "set_tsid",
    "map",
    "filter",
    "filter~",
    "no_sdt",
    "no_eit",
    "pass_sdt",
    "pass_eit",
    "no_tdt",
    "no_tot",
    "service_name",
    "service_provider",
    "service_type",
    "cc_limit",
    "lang",
    "timeout",
];

/// Keys of an `mpts` entry that the single-service conversion reads itself.
const MPTS_KEYS: &[&str] = &["sdt", "tsid", "onid", "country", "offset", "nit_other"];

/// The one service of a single-service Astra MPTS (`sdt[0]`).
#[derive(Debug, Default)]
struct MptsService {
    pnr: Option<u64>,
    name: Option<String>,
    provider: Option<String>,
    service_type: Option<u64>,
}

/// Stream keys Astra maintains itself; they carry no settings.
const STREAM_INTERNAL: &[&str] = &[
    "pmt_version",
    "sdt_version",
    "pat_version",
    "cat_version",
    "nit_version",
    "created",
    "updated",
];

/// Stream keys with a known meaning but no gammity counterpart.
const STREAM_UNSUPPORTED: &[(&str, &str, &str)] = &[
    (
        "lcn",
        "logical channel numbers apply to a multiplex",
        "set `lcn` on the service in `multiplexes[]`",
    ),
    (
        "channel_number",
        "channel numbers are not part of gammity's playlist",
        "",
    ),
    ("hbbtv_url", "HbbTV signalling is not generated", ""),
    ("http_header", "custom HLS headers are not supported", ""),
    ("hls_header", "custom HLS headers are not supported", ""),
    (
        "timeout",
        "a stream-wide timeout has no counterpart",
        "set `timeout_s` on the inputs",
    ),
];

impl Conv {
    pub(super) fn stream(&mut self, entry: &Entry, categories: &[String]) {
        let path = entry.path.as_str();
        let kind = entry
            .get("type")
            .and_then(as_text)
            .unwrap_or_else(|| "spts".to_owned())
            .to_ascii_lowercase();
        let mut mpts = None;
        if kind == "mpts" {
            match self.mpts_service(entry) {
                Some(service) => mpts = Some(service),
                None => return,
            }
        }
        let source_id = entry
            .get("id")
            .and_then(as_text)
            .or_else(|| entry.get("name").and_then(as_text))
            .or_else(|| entry.var.clone())
            .unwrap_or_default();

        // Inputs.
        let inputs: Vec<(String, Value)> = match entry.get("input") {
            Some(Value::Array(items)) => items
                .iter()
                .enumerate()
                .map(|(i, v)| (format!("{path}.input[{i}]"), v.clone()))
                .collect(),
            Some(v @ (Value::String(_) | Value::Object(_))) => {
                vec![(format!("{path}.input"), v.clone())]
            }
            _ => Vec::new(),
        };
        let mut input_ids = IdSet::default();
        let mut out_inputs = Vec::new();
        let mut input_paths = Vec::new();
        let mut primary: Option<Processing> = None;
        let eit_feeds = if mpts.is_some() {
            eit_feed_inputs(&inputs)
        } else {
            Vec::new()
        };
        for (n, (ipath, value)) in inputs.iter().enumerate() {
            if eit_feeds.contains(&n) {
                self.report
                    .info(
                        ipath,
                        "EIT feed not converted; use gammity EPG (epg.sources + streams[].epg) instead",
                    )
                    .hint("the helper that wrote the EIT into this MPTS is not needed: point an EPG source at the guide URL it read; see docs/astra-migration.md, section \"MPTS entries with an EIT helper\"");
                continue;
            }
            let index = out_inputs.len();
            if let Some((input, proc)) = self.input(ipath, value, index, &mut input_ids) {
                match &primary {
                    None => primary = Some(proc),
                    Some(first) if *first != proc => {
                        self.report
                            .warn(ipath, "this input's remap, filter or table options differ from the first input's; the first input's apply to the whole stream")
                            .hint("make the options equal on all inputs, as Astra recommends for a seamless switch");
                    }
                    Some(_) => {}
                }
                out_inputs.push(input);
                input_paths.push(ipath.clone());
            }
        }
        if out_inputs.is_empty() {
            self.report.unsupported(
                path,
                if inputs.is_empty() {
                    "stream without inputs; not imported"
                } else {
                    "none of the stream's inputs could be converted; stream not imported"
                },
            );
            return;
        }

        let id = self.stream_ids.claim(&source_id, "stream");
        self.note_id(path, "stream", &source_id, &id);
        // Packages are gone: remember which streams were in which, to expand the packages of
        // the users into stream lists.
        if let Some(Value::Array(packages)) = entry.get("packages") {
            for package in packages.iter().filter_map(as_text) {
                self.package_streams
                    .entry(package)
                    .or_default()
                    .push(id.clone());
            }
        }
        let mut out = Map::new();
        out.insert("id".into(), json!(id));
        if let Some(name) = entry.get("name").and_then(as_text) {
            out.insert("name".into(), json!(name));
        }
        if entry.get("enable").and_then(as_bool) == Some(false) {
            out.insert("enabled".into(), json!(false));
        }
        out.insert("inputs".into(), Value::Array(out_inputs));

        // Stream keys override the input options.
        let mut proc = primary.unwrap_or_default();
        self.stream_processing(entry, &mut proc);
        if let Some(service) = &mpts {
            self.mpts_processing(entry, service, &mut proc);
        }
        if let Some(p) = self.processing_json(path, &proc) {
            out.insert("processing".into(), p);
        }
        if let Some(b) = self.backup(entry, &proc) {
            out.insert("backup".into(), b);
        }

        // Outputs.
        let mut output_ids = IdSet::default();
        let mut outputs = Vec::new();
        let mut output_paths = Vec::new();
        let raw_outputs: Vec<(String, Value)> = match entry.get("output") {
            Some(Value::Array(items)) => items
                .iter()
                .enumerate()
                .map(|(i, v)| (format!("{path}.output[{i}]"), v.clone()))
                .collect(),
            Some(v @ Value::String(_)) => vec![(format!("{path}.output"), v.clone())],
            _ => Vec::new(),
        };
        for (opath, value) in &raw_outputs {
            if let Some(o) = self.output(opath, value, &mut output_ids) {
                outputs.push(o);
                output_paths.push(opath.clone());
            }
        }
        let has = |outputs: &[Value], kind: &str| {
            outputs
                .iter()
                .any(|o| o.get("type").and_then(Value::as_str) == Some(kind))
        };
        if self.globals.http_play_stream && !has(&outputs, "http_ts") {
            outputs.push(json!({ "type": "http_ts", "id": output_ids.claim_exact("play") }));
            output_paths.push("settings.http_play_stream".to_owned());
        }
        if self.globals.http_play_hls && !has(&outputs, "hls") {
            let mut hls = Map::new();
            hls.insert("type".into(), json!("hls"));
            hls.insert("id".into(), json!(output_ids.claim_exact("hls")));
            self.hls_defaults(&mut hls);
            // Astra's http_play HLS is for occasional viewers: run the segmenter on demand
            // instead of keeping every channel's window in memory.
            hls.insert("on_demand".into(), json!(true));
            outputs.push(Value::Object(hls));
            output_paths.push("settings.http_play_hls".to_owned());
        }
        if !outputs.is_empty() {
            out.insert("outputs".into(), Value::Array(outputs));
        }

        // Category and tags from the groups.
        self.groups(entry, categories, &mut out);
        self.keep_active(entry);
        let pnr = out
            .get("inputs")
            .and_then(|i| i.get(0))
            .and_then(|i| i.get("pnr"))
            .and_then(Value::as_u64);
        self.epg_export(entry, &id, &source_id, pnr);
        self.stream_leftovers(entry, mpts.is_some());

        let mut item = Item::new(Value::Object(out), path);
        item.input_paths = input_paths;
        item.output_paths = output_paths;
        self.out.streams.push(item);
    }

    /// Stream keys that set processing.
    fn stream_processing(&mut self, entry: &Entry, proc: &mut Processing) {
        let path = entry.path.as_str();
        if let Some(n) = entry.get("set_pnr").and_then(as_u64) {
            proc.set_pnr = Some(n);
        }
        if let Some(n) = entry.get("set_tsid").and_then(as_u64) {
            proc.set_tsid = Some(n);
        }
        if let Some(s) = entry.get("service_name").and_then(as_text) {
            proc.service_name = Some(s);
        }
        if let Some(s) = entry.get("service_provider").and_then(as_text) {
            proc.service_provider = Some(s);
        }
        if let Some(n) = entry.get("service_type").and_then(as_u64) {
            proc.service_type = Some(n);
        }
        if let Some(v) = entry.get("map") {
            let pairs: Vec<(String, Option<String>)> = match v {
                Value::String(s) => s
                    .split(',')
                    .filter(|p| !p.trim().is_empty())
                    .map(|p| match p.split_once('=') {
                        Some((k, v)) => (k.trim().to_owned(), Some(v.trim().to_owned())),
                        None => (p.trim().to_owned(), None),
                    })
                    .collect(),
                Value::Object(m) => m.iter().map(|(k, v)| (k.clone(), as_text(v))).collect(),
                _ => Vec::new(),
            };
            proc.pid_map.clear();
            self.pid_map(&format!("{path}.map"), &pairs, proc);
        }
        if let Some(v) = entry.get("filter") {
            proc.drop_pids = self.pid_list(&format!("{path}.filter"), &show(v));
        }
        if let Some(v) = entry.get("filter~") {
            proc.keep_pids = self.pid_list(&format!("{path}.filter~"), &show(v));
        }
        for (key, flag) in [
            ("no_sdt", &mut proc.no_sdt),
            ("no_eit", &mut proc.no_eit),
            ("pass_sdt", &mut proc.pass_sdt),
            ("pass_eit", &mut proc.pass_eit),
        ] {
            if let Some(b) = entry.get(key).and_then(as_bool) {
                *flag = b;
            }
        }
        if entry.get("no_tdt").and_then(as_bool) == Some(true)
            || entry.get("no_tot").and_then(as_bool) == Some(true)
        {
            proc.no_tdt = true;
        }
        if let Some(n) = entry.get("cc_limit").and_then(as_u64) {
            proc.cc_limit = Some(n);
        }
        if let Some(l) = entry.get("lang").and_then(as_text) {
            proc.languages = languages(&l);
        }
    }

    /// The single service of an MPTS entry. A multi-service MPTS is reported as unsupported and
    /// yields `None`: a gammity multiplex needs a constant bitrate and network settings that an
    /// Astra MPTS entry does not carry.
    fn mpts_service(&mut self, entry: &Entry) -> Option<MptsService> {
        let path = entry.path.as_str();
        let list: &[Value] = match entry.get("sdt") {
            Some(Value::Array(items)) => items,
            _ => &[],
        };
        if list.len() != 1 {
            let what = match list.len() {
                0 => "MPTS without an `sdt` service is not converted".to_owned(),
                n => format!("MPTS with {n} services is not converted"),
            };
            self.report.unsupported(path, what).hint(
                "build the multiplex in `multiplexes[]` from single-program streams (it needs `bitrate_kbps`, `network_id` and a service per stream); see docs/multiplex.md",
            );
            return None;
        }
        let item = list[0].as_object().cloned().unwrap_or_default();
        let get = |key: &str| item.get(key).filter(|v| !v.is_null());
        let service = MptsService {
            pnr: get("pnr").and_then(as_u64),
            name: get("name").and_then(as_text).filter(|n| !n.is_empty()),
            provider: get("provider")
                .or_else(|| get("service_provider"))
                .and_then(as_text)
                .filter(|n| !n.is_empty()),
            service_type: get("type").and_then(as_u64),
        };
        for key in item.keys() {
            if !["pnr", "name", "provider", "service_provider", "type"].contains(&key.as_str()) {
                self.report.unsupported(
                    &format!("{path}.sdt[0].{key}"),
                    format!("MPTS service option `{key}` is not converted"),
                );
            }
        }
        Some(service)
    }

    /// Maps the MPTS keys of a single-service entry onto the stream's processing.
    fn mpts_processing(&mut self, entry: &Entry, service: &MptsService, proc: &mut Processing) {
        let path = entry.path.as_str();
        if let Some(n) = service.pnr {
            proc.set_pnr = Some(n);
        }
        if let Some(n) = entry.get("tsid").and_then(as_u64) {
            proc.set_tsid = Some(n);
        }
        if let Some(n) = entry.get("onid").and_then(as_u64) {
            proc.set_onid = Some(n);
        }
        if service.name.is_some() {
            proc.service_name.clone_from(&service.name);
        }
        if service.provider.is_some() {
            proc.service_provider.clone_from(&service.provider);
        }
        if service.service_type.is_some() {
            proc.service_type = service.service_type;
        }
        // An Astra MPTS writes its own TDT/TOT.
        proc.tdt_generate = true;
        if entry.get("country").is_some() || entry.get("offset").is_some() {
            let shown = |key: &str| entry.get(key).map(show).unwrap_or_default();
            // Astra's offset is a fixed number of minutes, so it becomes a fixed offset; no
            // time zone is guessed.
            let tot = (!proc.no_tdt)
                .then(|| {
                    let country = shown("country").trim().to_owned();
                    let minutes = entry.get("offset").and_then(as_i64)?;
                    let valid =
                        country.len() == 3 && country.bytes().all(|b| b.is_ascii_uppercase());
                    (valid && minutes.abs() <= 14 * 60).then(|| {
                        let sign = if minutes < 0 { '-' } else { '+' };
                        let m = minutes.abs();
                        json!({
                            "country": country,
                            "offset": format!("{sign}{:02}:{:02}", m / 60, m % 60),
                        })
                    })
                })
                .flatten();
            if tot.is_some() {
                proc.tot = tot;
                if !self.tot_hint_given {
                    self.tot_hint_given = true;
                    self.report
                        .info(
                            path,
                            "TOT offsets are converted to a fixed `processing.psi.tot.offset`, which does not follow daylight saving (reported once)",
                        )
                        .hint("for daylight saving use `\"offset\": \"auto\"` with `\"timezone\"` (for example `Europe/Amsterdam`) in `processing.psi.tot`");
                }
            } else if !proc.no_tdt {
                self.report
                    .unsupported(
                        path,
                        format!(
                            "TOT country `{}` and offset `{}` are not converted: a three-letter country code and an offset in minutes are needed",
                            shown("country"),
                            shown("offset"),
                        ),
                    )
                    .hint("set `processing.psi.tot` by hand, see docs/epg.md#tdttot");
            }
        }
        match entry.get("nit_other") {
            Some(Value::Array(a)) if a.is_empty() => {}
            Some(v) => {
                self.report.unsupported(
                    &format!("{path}.nit_other"),
                    format!(
                        "`nit_other` ({}) is not converted: gammity does not write a NIT for a stream",
                        show(v)
                    ),
                );
            }
            None => {}
        }
    }

    /// `map.<selector>=<pid>` pairs.
    fn pid_map(&mut self, path: &str, pairs: &[(String, Option<String>)], proc: &mut Processing) {
        for (from, to) in pairs {
            let Some(to) = to.as_deref().and_then(|t| t.trim().parse::<u64>().ok()) else {
                self.report
                    .warn(path, format!("map `{from}` has no target PID; left out"));
                continue;
            };
            if !(32..=8190).contains(&to) {
                self.report.warn(
                    path,
                    format!("map `{from}={to}`: the target must be 32 to 8190; left out"),
                );
                continue;
            }
            match selector(from) {
                Some(sel) => proc.pid_map.push((sel, to)),
                None => {
                    self.report
                        .unsupported(path, format!("map selector `{from}` has no gammity counterpart; left out"))
                        .hint("use a PID number or one of pmt, pcr, video, audio, audio.<lang>, sub, ttx");
                }
            }
        }
    }

    /// A comma separated PID list (`filter=`, `filter~=`).
    fn pid_list(&mut self, path: &str, text: &str) -> Vec<String> {
        let mut out = Vec::new();
        for part in text.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            match part.parse::<u64>() {
                Ok(n) if n <= 8190 => out.push(n.to_string()),
                _ => match selector(part) {
                    Some(sel) => out.push(sel),
                    None => {
                        self.report
                            .warn(path, format!("PID `{part}` is not a PID number; left out"));
                    }
                },
            }
        }
        out
    }

    fn processing_json(&mut self, path: &str, proc: &Processing) -> Option<Value> {
        let mut out = Map::new();
        if let Some(n) = proc.set_pnr {
            if (1..=65535).contains(&n) {
                out.insert("set_pnr".into(), json!(n));
            } else {
                self.report
                    .warn(path, format!("set_pnr {n} is out of range; left out"));
            }
        }
        if let Some(n) = proc.set_tsid {
            if (1..=65535).contains(&n) {
                out.insert("set_tsid".into(), json!(n));
            } else {
                self.report
                    .warn(path, format!("set_tsid {n} is out of range; left out"));
            }
        }
        if let Some(n) = proc.set_onid {
            if (1..=65535).contains(&n) {
                out.insert("set_onid".into(), json!(n));
            } else {
                self.report
                    .warn(path, format!("onid {n} is out of range; left out"));
            }
        }
        let mut service = Map::new();
        if let Some(s) = &proc.service_name {
            service.insert("name".into(), json!(s));
        }
        if let Some(s) = &proc.service_provider {
            service.insert("provider".into(), json!(s));
        }
        if let Some(t) = proc.service_type.filter(|t| *t <= 255) {
            service.insert("type".into(), json!(t));
        }
        if !service.is_empty() {
            out.insert("service".into(), Value::Object(service));
        }
        if !proc.pid_map.is_empty() {
            let entries: Vec<Value> = proc
                .pid_map
                .iter()
                .map(|(from, to)| json!({ "from": pid_value(from), "to": to }))
                .collect();
            out.insert("pid_map".into(), Value::Array(entries));
        }
        match (proc.keep_pids.is_empty(), proc.drop_pids.is_empty()) {
            (false, false) => {
                self.report.warn(
                    path,
                    "both `filter` and `filter~` are set; gammity keeps only the `filter~` list",
                );
                out.insert("keep_pids".into(), pid_values(&proc.keep_pids));
            }
            (false, true) => {
                out.insert("keep_pids".into(), pid_values(&proc.keep_pids));
            }
            (true, false) => {
                out.insert("drop_pids".into(), pid_values(&proc.drop_pids));
            }
            (true, true) => {}
        }
        if !proc.languages.is_empty() {
            out.insert("languages".into(), json!({ "audio": proc.languages }));
        }
        let mut psi = Map::new();
        if proc.no_eit {
            psi.insert("eit".into(), json!("drop"));
        }
        if proc.no_tdt {
            psi.insert("tdt".into(), json!("drop"));
        } else if proc.tdt_generate {
            psi.insert("tdt".into(), json!("generate"));
            if let Some(tot) = &proc.tot {
                psi.insert("tot".into(), tot.clone());
            }
        }
        if !psi.is_empty() {
            out.insert("psi".into(), Value::Object(psi));
        }
        if proc.no_sdt {
            self.report
                .unsupported(path, "`no_sdt`: gammity always sends an SDT for a stream")
                .hint("drop the SDT downstream if a receiver needs it gone");
        }
        if proc.pass_sdt {
            self.report.info(
                path,
                "`pass_sdt`: gammity regenerates the SDT and keeps the service name and provider of the input",
            );
        }
        if proc.pass_eit && proc.no_eit {
            self.report.warn(
                path,
                "both `pass_eit` and `no_eit` are set; the EIT is dropped",
            );
        }
        (!out.is_empty()).then_some(Value::Object(out))
    }

    fn backup(&mut self, entry: &Entry, proc: &Processing) -> Option<Value> {
        let path = entry.path.as_str();
        let mut out = Map::new();
        if let Some(t) = entry.get("backup_type").and_then(as_text) {
            let t = t.to_ascii_lowercase();
            match t.as_str() {
                "active" => {}
                "passive" => {
                    out.insert("mode".into(), json!("passive"));
                }
                "disable" | "disabled" | "none" => {
                    out.insert("mode".into(), json!("disabled"));
                }
                other if other.starts_with("active") && other.contains("stop") => {
                    out.insert("on_all_failed".into(), json!("stop"));
                }
                other => {
                    self.report.warn(
                        &format!("{path}.backup_type"),
                        format!("backup type `{other}` is not known; active failover is used"),
                    );
                }
            }
        }
        for (key, field) in [
            ("backup_initial_delay", "initial_delay_s"),
            ("backup_start_delay", "start_delay_s"),
            ("backup_return_delay", "return_after_s"),
        ] {
            if let Some(v) = entry.get(key) {
                match as_u64(v) {
                    Some(n) => {
                        out.insert(field.into(), json!(n));
                    }
                    None => {
                        self.report.warn(
                            &format!("{path}.{key}"),
                            format!("`{}` is not a number of seconds; left out", show(v)),
                        );
                    }
                }
            }
        }
        if let Some(limit) = proc.cc_limit.filter(|l| *l > 0) {
            out.insert("fail_on".into(), json!(["no_data", "no_psi", "cc_errors"]));
            self.report.warn(
                path,
                format!("`cc_limit={limit}`: gammity fails over at 10 continuity errors per second; the limit itself is not configurable"),
            );
        }
        (!out.is_empty()).then_some(Value::Object(out))
    }

    fn groups(&mut self, entry: &Entry, categories: &[String], out: &mut Map<String, Value>) {
        let Some(Value::Object(groups)) = entry.get("groups") else {
            return;
        };
        let mut ordered: Vec<(&String, String)> = groups
            .iter()
            .filter_map(|(cat, g)| as_text(g).map(|g| (cat, g)))
            .filter(|(_, g)| !g.is_empty())
            .collect();
        ordered.sort_by_key(|(cat, _)| {
            categories
                .iter()
                .position(|c| c == *cat)
                .unwrap_or(usize::MAX)
        });
        if let Some((_, first)) = ordered.first() {
            out.insert("category".into(), json!(first));
        }
        if ordered.len() > 1 {
            let tags: Vec<Value> = ordered.iter().map(|(_, g)| json!(g)).collect();
            out.insert("tags".into(), Value::Array(tags));
            self.report.info(
                &format!("{}.groups", entry.path),
                "the group of the first category is the stream's `category`; all groups are kept as `tags`",
            );
        }
    }

    fn keep_active(&mut self, entry: &Entry) {
        let value = entry
            .get("http_keep_active")
            .and_then(as_i64)
            .or(self.globals.keep_active);
        if let Some(n) = value.filter(|n| *n > 0) {
            self.report
                .warn(
                    &format!("{}.http_keep_active", entry.path),
                    format!("HTTP keep-active of {n} s is not converted; the stream runs continuously"),
                )
                .hint(format!(
                    "to stop the stream without viewers, set `on_demand: {{ \"idle_timeout_s\": {n} }}`"
                ));
        }
    }

    /// `epg_export`: an EIT source reading this stream and an XMLTV export file.
    fn epg_export(&mut self, entry: &Entry, stream_id: &str, astra_id: &str, pnr: Option<u64>) {
        let path = format!("{}.epg_export", entry.path);
        let Some(target) = entry.get("epg_export").and_then(as_text) else {
            if entry.get("xmltv_id").is_some() {
                self.report.info(
                    &format!("{}.xmltv_id", entry.path),
                    "`xmltv_id` without `epg_export` has no effect; left out",
                );
            }
            return;
        };
        if target.trim().is_empty() {
            return;
        }
        if let Some(format) = entry.get("epg_export_format").and_then(as_text)
            && !format.eq_ignore_ascii_case("xmltv")
        {
            self.report.unsupported(
                &path,
                format!("EPG export format `{format}` is not supported; only XMLTV is"),
            );
            return;
        }
        let file = if let Some(p) = target.strip_prefix("file://") {
            p.to_owned()
        } else if target.starts_with('/') {
            target
        } else {
            self.report
                .unsupported(&path, format!("EPG export to `{target}` is not supported; only files are"))
                .hint("export to a file, or serve the export over HTTP with `\"http\": true` on the export");
            return;
        };
        let source_id = self
            .epg_source_ids
            .claim(&format!("eit-{stream_id}"), "eit");
        let mut source = Map::new();
        source.insert("id".into(), json!(source_id));
        source.insert("type".into(), json!("eit"));
        source.insert("stream".into(), json!(stream_id));
        source.insert("tables".into(), json!("actual"));
        if let Some(pnr) = pnr {
            // Only the stream's own service, as Astra exports it.
            source.insert("services".into(), json!([pnr]));
        }
        Conv::push_item(&mut self.out.epg_sources, Value::Object(source), &path);
        let export_id = self.epg_export_ids.claim(stream_id, "export");
        let mut export = Map::new();
        export.insert("id".into(), json!(export_id));
        export.insert("sources".into(), json!([source_id]));
        export.insert("file".into(), json!(file));
        // Astra writes `xmltv_id` as the XMLTV channel id and, without one, the stream id
        // (exactly as in its config). Middleware matches on that id, so it is set explicitly
        // instead of leaving gammity's `{service_id}.{tsid}.{onid}` default. A template
        // without placeholders: the channel of this export gets this id.
        let channel_id = entry
            .get("xmltv_id")
            .and_then(as_text)
            .filter(|x| !x.is_empty())
            .unwrap_or_else(|| astra_id.to_owned());
        let channel_id = channel_id.replace(['{', '}'], "");
        if !channel_id.is_empty() {
            export.insert("channel_id".into(), json!(channel_id));
        }
        Conv::push_item(&mut self.out.epg_exports, Value::Object(export), &path);
        self.report.info(
            &path,
            format!("EPG of the stream (its EIT) is exported to {file} by the EPG source `{source_id}` and export `{export_id}`"),
        );
        if let Some(cp) = entry.get("epg_export_codepage") {
            self.report.info(
                &format!("{}.epg_export_codepage", entry.path),
                format!("codepage {} is not needed: gammity decodes the EIT text by its DVB character table and writes UTF-8", show(cp)),
            );
        }
    }

    fn stream_leftovers(&mut self, entry: &Entry, mpts: bool) {
        for (key, value) in &entry.value {
            let kpath = format!("{}.{key}", entry.path);
            if STREAM_INTERNAL.contains(&key.as_str()) {
                continue;
            }
            if mpts && MPTS_KEYS.contains(&key.as_str()) {
                continue;
            }
            if key == "no_event" {
                if as_bool(value) == Some(true) {
                    self.report.info(
                        &kpath,
                        "`no_event` (no statistics): gammity always monitors streams",
                    );
                }
                continue;
            }
            if key == "timeout" || !STREAM_KEYS.contains(&key.as_str()) {
                if let Some((_, why, hint)) = STREAM_UNSUPPORTED.iter().find(|(k, _, _)| k == key) {
                    let item = self.report.unsupported(&kpath, format!("`{key}`: {why}"));
                    if !hint.is_empty() {
                        item.hint(*hint);
                    }
                } else {
                    self.report.unsupported(
                        &kpath,
                        format!("stream option `{key}` ({}) is not converted", show(value)),
                    );
                }
            }
        }
    }

    fn hls_defaults(&self, hls: &mut Map<String, Value>) {
        if let Some(s) = self.globals.hls_segment_s {
            hls.insert("segment_s".into(), json!(s));
        }
        if let Some(w) = self.globals.hls_window {
            hls.insert("window".into(), json!(w));
        }
    }

    // -- inputs --------------------------------------------------------------------------------

    fn input(
        &mut self,
        path: &str,
        value: &Value,
        index: usize,
        ids: &mut IdSet,
    ) -> Option<(Value, Processing)> {
        if let Some(o) = value.as_object() {
            if o.get("$ref").is_some() {
                self.report.unsupported(
                    path,
                    "input refers to a Lua variable that is not a literal; not imported",
                );
                return None;
            }
            if let Some(what) = o.get("$unsupported").and_then(Value::as_str) {
                self.report
                    .unsupported(
                        path,
                        format!("input is {what}, which is not evaluated; not imported"),
                    )
                    .hint("write the address as one string literal");
                return None;
            }
        }
        let text = match value {
            Value::String(s) => s.clone(),
            Value::Object(o) => match o.get("url").or_else(|| o.get("address")).and_then(as_text) {
                Some(s) => s,
                None => {
                    self.report
                        .unsupported(path, "input object without a URL; not imported");
                    return None;
                }
            },
            Value::Null => return None,
            other => {
                self.report.unsupported(
                    path,
                    format!("input `{}` is not an address; not imported", show(other)),
                );
                return None;
            }
        };
        let Some(mut addr) = Address::parse(&text) else {
            self.report.unsupported(
                path,
                format!("`{text}` is not an Astra address; not imported"),
            );
            return None;
        };
        let mut obj = Map::new();
        let mut proc = Processing::default();

        // Options every input type knows.
        if let Some(v) = addr.take("pnr") {
            match v.as_deref().and_then(|p| p.parse::<u64>().ok()) {
                Some(n) if (1..=65535).contains(&n) => {
                    obj.insert("pnr".into(), json!(n));
                }
                _ => {
                    self.report.unsupported(
                        path,
                        "`pnr` is not a program number 1 to 65535; not imported",
                    );
                    return None;
                }
            }
        }
        if let Some(v) = addr.take("timeout") {
            match v
                .as_deref()
                .and_then(|t| t.parse::<u64>().ok())
                .filter(|t| *t >= 1)
            {
                Some(t) => {
                    obj.insert("timeout_s".into(), json!(t));
                }
                None => {
                    self.report
                        .warn(path, "`timeout` is not a number of seconds; left out");
                }
            }
        }
        let t2mi = self.t2mi_option(path, &mut addr)?;
        self.input_processing(path, &mut addr, &mut proc);
        self.input_notes(path, &mut addr);

        let ok = match addr.scheme.as_str() {
            "udp" | "rtp" => self.udp_input(path, &mut addr, &mut obj),
            "http" | "https" | "hls" => self.http_input(path, &mut addr, &mut obj),
            "srt" => self.srt_input(path, &mut addr, &mut obj),
            "rtsp" | "rtsps" => {
                obj.insert("type".into(), json!("rtsp"));
                obj.insert("url".into(), json!(addr.base));
                if addr.take("udp").is_some() {
                    obj.insert("transport".into(), json!("udp"));
                }
                addr.take("tcp");
                if let Some(Some(ua)) = addr.take("ua") {
                    obj.insert("user_agent".into(), json!(ua));
                }
                true
            }
            "file" => {
                obj.insert("type".into(), json!("file"));
                obj.insert("path".into(), json!(addr.rest));
                if let Some(v) = addr.take("loop")
                    && v.as_deref() == Some("0")
                {
                    obj.insert("loop".into(), json!(false));
                }
                true
            }
            "dvb" => self.dvb_input(path, &mut addr, &mut obj),
            other => {
                self.report.unsupported(
                    path,
                    format!("input type `{other}://` is not supported; not imported"),
                );
                false
            }
        };
        if !ok {
            return None;
        }
        if let Some(t2mi) = t2mi {
            if matches!(
                addr.scheme.as_str(),
                "udp" | "rtp" | "http" | "https" | "srt" | "file"
            ) {
                obj.insert("t2mi".into(), t2mi);
            } else {
                self.report
                    .unsupported(path, "T2-MI decapsulation is only converted on udp, http, srt and file inputs; input not imported")
                    .hint("for a `dvb://` input set `t2mi` on the adapter (`adapters[].t2mi`) instead");
                return None;
            }
        }
        // Descrambling last: `cam` without a value needs to know the adapter.
        self.descramble(path, &mut addr, &mut obj);
        for (key, value) in &addr.options {
            let text = match value {
                Some(v) => format!("{key}={v}"),
                None => key.clone(),
            };
            let text = if key == "passphrase" || key == "biss" || key == "pass" {
                format!("{key}=***")
            } else {
                text
            };
            self.report
                .unsupported(path, format!("input option `{text}` is not converted"));
        }
        let id = match index {
            0 => ids.claim_exact("main"),
            1 => ids.claim_exact("backup"),
            n => ids.claim_exact(&format!("backup{n}")),
        };
        obj.insert("id".into(), json!(id));
        Some((Value::Object(obj), proc))
    }

    /// The T2-MI options of an input address (`#t2mi_pid=4096&plp=1`) as gammity's `t2mi`.
    ///
    /// `Some(None)`: no T2-MI option. `None`: the option cannot be converted and the input is
    /// not imported. The option names are a reading of Astra's documentation, not checked
    /// against a running Astra.
    fn t2mi_option(&mut self, path: &str, addr: &mut Address) -> Option<Option<Value>> {
        let pid = addr.take("t2mi_pid");
        let flag = addr.take("t2mi");
        if pid.is_none() && flag.is_none() {
            return Some(None);
        }
        let plp = addr.take("plp");
        // `t2mi=4096` is accepted as the PID as well.
        let pid = pid.or(flag).flatten().and_then(|p| p.parse::<u16>().ok());
        let Some(pid) = pid.filter(|p| (32..=8190).contains(p)) else {
            self.report
                .unsupported(path, "T2-MI needs the PID that carries it (`t2mi_pid`, 32 to 8190); input not imported")
                .hint("set `t2mi: { \"pid\": ..., \"plp\": ... }` on the input by hand");
            return None;
        };
        let plp = match plp {
            None => 0,
            Some(v) => match v.as_deref().and_then(|p| p.parse::<u8>().ok()) {
                Some(p) => p,
                None => {
                    self.report
                        .warn(path, "`plp` is not a number from 0 to 255; PLP 0 is used");
                    0
                }
            },
        };
        self.report.warn(
            path,
            "T2-MI decapsulation is imported as `t2mi`; it was only tested with synthetic streams, not with a real feed",
        );
        Some(Some(json!({ "pid": pid, "plp": plp })))
    }

    /// Options that are stream-wide processing in gammity.
    fn input_processing(&mut self, path: &str, addr: &mut Address, proc: &mut Processing) {
        if let Some(v) = addr.take("set_pnr") {
            proc.set_pnr = v.as_deref().and_then(|p| p.parse().ok());
        }
        if let Some(v) = addr.take("set_tsid") {
            proc.set_tsid = v.as_deref().and_then(|p| p.parse().ok());
        }
        let map = addr.take_prefixed("map.");
        if !map.is_empty() {
            self.pid_map(path, &map, proc);
        }
        if let Some(Some(v)) = addr.take("filter") {
            proc.drop_pids = self.pid_list(path, &v);
        }
        if let Some(Some(v)) = addr.take("filter~") {
            proc.keep_pids = self.pid_list(path, &v);
        }
        proc.no_sdt = addr.take("no_sdt").is_some();
        proc.no_eit = addr.take("no_eit").is_some();
        proc.pass_sdt = addr.take("pass_sdt").is_some();
        proc.pass_eit = addr.take("pass_eit").is_some();
        proc.no_tdt = addr.take("no_tdt").is_some() | addr.take("no_tot").is_some();
        if let Some(v) = addr.take("cc_limit") {
            proc.cc_limit = v.as_deref().and_then(|c| c.parse().ok());
        }
        if let Some(Some(l)) = addr.take("lang") {
            proc.languages = languages(&l);
        }
    }

    /// Options gammity does not need, with a note.
    fn input_notes(&mut self, path: &str, addr: &mut Address) {
        let notes: &[(&str, &str)] = &[
            ("no_analyze", "gammity always analyzes inputs"),
            (
                "bitrate_limit",
                "gammity fails over on missing data and PSI, not on a bitrate floor",
            ),
            ("sync", "gammity always paces on the PCR"),
            ("no_sync", "gammity always paces on the PCR"),
            ("buffer_time", "gammity always paces on the PCR"),
            (
                "no_reload",
                "gammity only restarts inputs whose configuration changed",
            ),
            ("debug", "use the log level of gammity"),
            ("order", "gammity keeps the PMT order of the input"),
            ("pass_data", "gammity passes data streams of the program"),
        ];
        for (key, note) in notes {
            if addr.take(key).is_some() {
                self.report
                    .info(path, format!("`{key}` not converted: {note}"));
            }
        }
        if addr.take("cas").is_some() {
            self.report
                .unsupported(
                    path,
                    "`cas` (passing CA data for an external CI) is not converted",
                )
                .hint("gammity passes CA signalling with `processing.ca: \"pass\"`");
        }
    }

    fn descramble(&mut self, path: &str, addr: &mut Address, obj: &mut Map<String, Value>) {
        let ecm_pid = addr.take("ecm_pid").flatten();
        let shift = addr.take("shift").flatten();
        let no_checksum = addr.take("no_checksum").is_some();
        if let Some(Some(key)) = addr.take("biss") {
            let key: String = key.chars().filter(|c| !c.is_whitespace()).collect();
            if (key.len() == 12 || key.len() == 16) && key.bytes().all(|b| b.is_ascii_hexdigit()) {
                let mut d = json!({ "type": "biss", "key": key });
                if no_checksum {
                    d["checksum"] = json!("none");
                }
                obj.insert("descramble".into(), d);
                self.report
                    .info(path, "the BISS key is copied into the config as plain text")
                    .hint("move it to the environment: `\"key\": \"${env:NAME}\"`");
            } else {
                self.report.unsupported(
                    path,
                    "the BISS key is not 12 or 16 hex digits; descrambling left out",
                );
            }
            return;
        }
        let Some(cam) = addr.take("cam") else {
            return;
        };
        match cam.filter(|c| !c.is_empty()) {
            None => {
                let adapter = obj
                    .get("adapter")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                match adapter {
                    Some(adapter) => {
                        obj.insert("descramble".into(), json!({ "type": "ci" }));
                        if !self.adapters_with_ci.contains(&adapter) {
                            self.adapters_with_ci.push(adapter);
                        }
                    }
                    None => {
                        self.report
                            .unsupported(path, "`cam` without a softcam id means DVB-CI, which only exists on DVB inputs; descrambling left out");
                    }
                }
            }
            Some(source) => {
                if let Some(id) = self.softcam_map.get(&source).cloned() {
                    let mut d = json!({ "type": "cam", "cams": [id] });
                    if let Some(pid) = ecm_pid.as_deref().and_then(|p| p.parse::<u64>().ok())
                        && (32..=8190).contains(&pid)
                    {
                        d["ecm_pid"] = json!(pid);
                    }
                    if let Some(ms) = shift.as_deref().and_then(|s| s.parse::<u64>().ok()) {
                        d["shift_ms"] = json!(ms.min(10_000));
                    }
                    obj.insert("descramble".into(), d);
                } else if let Some(reason) = self.softcams_skipped.get(&source).cloned() {
                    self.report.warn(
                        path,
                        format!("softcam `{source}` was not imported ({reason}); the input is imported without descrambling"),
                    );
                } else {
                    self.report
                        .warn(
                            path,
                            format!("softcam `{source}` is not defined in the config; the input is imported without descrambling"),
                        )
                        .hint("add the softcam to `softcam[]` and set `descramble: { \"type\": \"cam\", \"cams\": [...] }` on the input");
                }
            }
        }
    }

    fn udp_input(&mut self, path: &str, addr: &mut Address, obj: &mut Map<String, Value>) -> bool {
        let authority = addr.rest.split('/').next().unwrap_or_default().to_owned();
        let (iface, host, port) = split_endpoint(&authority);
        let Ok(ip) = host.parse::<IpAddr>() else {
            self.report.unsupported(
                path,
                format!("UDP address `{host}` is not an IP address; not imported"),
            );
            return false;
        };
        obj.insert("type".into(), json!("udp"));
        obj.insert("address".into(), json!(ip.to_string()));
        if let Some(p) = port {
            match p.parse::<u16>() {
                Ok(p) if p > 0 => {
                    obj.insert("port".into(), json!(p));
                }
                _ => {
                    self.report
                        .unsupported(path, format!("`{p}` is not a port; not imported"));
                    return false;
                }
            }
        }
        let iface = iface
            .map(str::to_owned)
            .or_else(|| addr.take("localaddr").flatten());
        if let Some(i) = iface {
            obj.insert("interface".into(), json!(i));
        }
        if addr.scheme == "rtp" {
            obj.insert("rtp".into(), json!(true));
        }
        if let Some(v) = addr.take("rtp") {
            obj.insert("rtp".into(), json!(v.as_deref() != Some("0")));
        }
        if let Some(Some(src)) = addr.take("src") {
            match src.parse::<IpAddr>() {
                Ok(ip) => {
                    obj.insert("source".into(), json!(ip.to_string()));
                }
                Err(_) => {
                    self.report
                        .warn(path, format!("`src={src}` is not an IP address; left out"));
                }
            }
        }
        if let Some(Some(n)) = addr.take("renew")
            && let Ok(n) = n.parse::<u64>()
            && n >= 1
        {
            obj.insert("igmp_renew_s".into(), json!(n));
        }
        if let Some(Some(n)) = addr.take("socket_size")
            && let Ok(bytes) = n.parse::<u64>()
            && bytes >= 1
        {
            obj.insert("socket_buffer_kb".into(), json!(bytes.div_ceil(1024)));
        }
        true
    }

    fn http_input(&mut self, path: &str, addr: &mut Address, obj: &mut Map<String, Value>) -> bool {
        let scheme = if addr.scheme == "hls" {
            "http"
        } else {
            addr.scheme.as_str()
        };
        let url = format!("{scheme}://{}", addr.rest);
        let hls_flag = addr.take("hls").is_some();
        let lower = addr.rest.to_ascii_lowercase();
        let path_part = lower.split('?').next().unwrap_or_default();
        let is_hls = addr.scheme == "hls"
            || hls_flag
            || path_part.ends_with(".m3u8")
            || path_part.ends_with(".m3u");
        obj.insert("type".into(), json!(if is_hls { "hls" } else { "http" }));
        obj.insert("url".into(), json!(url));
        if let Some(Some(ua)) = addr.take("ua") {
            obj.insert("user_agent".into(), json!(ua));
        }
        if let Some(Some(r)) = addr.take("referrer").or_else(|| addr.take("referer")) {
            obj.insert("headers".into(), json!({ "Referer": r }));
        }
        if let Some(Some(bw)) = addr.take("bandwidth") {
            if is_hls
                && let Ok(n) = bw.parse::<u64>()
                && n > 0
            {
                obj.insert("variant".into(), json!({ "max_bandwidth": n }));
            } else {
                self.report
                    .warn(path, format!("`bandwidth={bw}` not converted"));
            }
        }
        true
    }

    fn srt_input(&mut self, path: &str, addr: &mut Address, obj: &mut Map<String, Value>) -> bool {
        let Some(()) = self.srt_common(path, addr, obj, true) else {
            return false;
        };
        obj.insert("type".into(), json!("srt"));
        true
    }

    /// Host, port, mode and the SRT options shared by inputs and outputs.
    fn srt_common(
        &mut self,
        path: &str,
        addr: &mut Address,
        obj: &mut Map<String, Value>,
        input: bool,
    ) -> Option<()> {
        let authority = addr
            .rest
            .split(['/', '?'])
            .next()
            .unwrap_or_default()
            .to_owned();
        let (iface, host, port) = split_endpoint(&authority);
        let Some(port) = port.and_then(|p| p.parse::<u16>().ok()).filter(|p| *p > 0) else {
            self.report
                .unsupported(path, "the SRT address has no port; not imported");
            return None;
        };
        let mode = match addr.take("mode").flatten().map(|m| m.to_ascii_lowercase()) {
            Some(m) if m == "caller" || m == "listener" => m,
            Some(m) => {
                self.report.warn(
                    path,
                    format!("SRT mode `{m}` is not supported; derived from the address"),
                );
                if host.is_empty() {
                    "listener"
                } else {
                    "caller"
                }
                .to_owned()
            }
            None => if host.is_empty() {
                "listener"
            } else {
                "caller"
            }
            .to_owned(),
        };
        obj.insert("mode".into(), json!(mode));
        if !host.is_empty() {
            obj.insert("host".into(), json!(host));
        }
        obj.insert("port".into(), json!(port));
        if let Some(i) = iface {
            obj.insert("interface".into(), json!(i));
            // How Astra resolves an interface name in an SRT URL is not documented, and
            // gammity binds the first IPv4 address of the interface. With several addresses
            // that can differ, so say so and how to pin one.
            self.report
                .warn(
                    path,
                    format!(
                        "SRT interface `{i}` is imported as `interface`: gammity binds the first IPv4 address of `{i}`; Astra's choice with several addresses is not documented"
                    ),
                )
                .hint("if the interface has more than one address, set `host` (listener) or `interface` to the IP address that Astra used");
        }
        if let Some(Some(l)) = addr.take("latency")
            && let Ok(l) = l.parse::<u64>()
        {
            obj.insert("latency_ms".into(), json!(l));
        }
        if let Some(Some(p)) = addr.take("passphrase") {
            if (10..=79).contains(&p.chars().count()) {
                obj.insert("passphrase".into(), json!(p));
            } else {
                self.report.warn(
                    path,
                    "the SRT passphrase is not 10 to 79 characters; left out",
                );
            }
        }
        if let Some(Some(k)) = addr.take("pbkeylen")
            && let Ok(k) = k.parse::<u64>()
            && [16, 24, 32].contains(&k)
            && obj.contains_key("passphrase")
        {
            obj.insert("pbkeylen".into(), json!(k));
        }
        if let Some(Some(s)) = addr.take("streamid") {
            obj.insert("streamid".into(), json!(s));
        }
        if let Some(Some(f)) = addr.take("packetfilter") {
            obj.insert("packetfilter".into(), json!(f));
        }
        if let Some(v) = addr.take("statsout") {
            self.report
                .info(path, format!("`statsout{}`: gammity logs SRT statistics as JSON lines (`statsout_s`), not to a CSV file", v.map(|v| format!("={v}")).unwrap_or_default()));
        }
        if addr.take("no_tsbpdmode").is_some() {
            self.report.warn(
                path,
                "`no_tsbpdmode` is not supported; gammity always uses timestamp-based delivery",
            );
        }
        if let Some(Some(o)) = addr.take("oheadbw") {
            if input {
                self.report
                    .info(path, "`oheadbw` only applies to sending; left out");
            } else if let Ok(o) = o.parse::<u64>()
                && (5..=100).contains(&o)
            {
                obj.insert("oheadbw".into(), json!(o));
            }
        }
        Some(())
    }

    fn dvb_input(&mut self, path: &str, addr: &mut Address, obj: &mut Map<String, Value>) -> bool {
        let source = addr.rest.trim_end_matches('/').to_owned();
        if let Some(id) = self.adapter_map.get(&source).cloned() {
            obj.insert("type".into(), json!("dvb"));
            obj.insert("adapter".into(), json!(id));
            return true;
        }
        let why = match self.adapters_skipped.get(&source) {
            Some(reason) => format!("adapter `{source}` was not imported ({reason})"),
            None => format!("adapter `{source}` is not defined in dvb_tune"),
        };
        self.report
            .unsupported(path, format!("{why}; input not imported"));
        false
    }

    // -- outputs -------------------------------------------------------------------------------

    fn output(&mut self, path: &str, value: &Value, ids: &mut IdSet) -> Option<Value> {
        let text = match value {
            Value::String(s) => s.clone(),
            Value::Object(o) => o.get("url").and_then(as_text)?,
            _ => return None,
        };
        let Some(mut addr) = Address::parse(&text) else {
            self.report.unsupported(
                path,
                format!("`{text}` is not an Astra address; output not imported"),
            );
            return None;
        };
        let mut obj = Map::new();
        let ok = match addr.scheme.as_str() {
            "udp" | "rtp" => self.udp_output(path, &mut addr, &mut obj),
            "srt" => {
                let ok = self.srt_common(path, &mut addr, &mut obj, false).is_some();
                obj.insert("type".into(), json!("srt"));
                ok
            }
            "http" => self.http_output(path, &mut addr, &mut obj),
            "hls" => {
                obj.insert("type".into(), json!("hls"));
                self.hls_defaults(&mut obj);
                self.report
                    .warn(path, format!("HLS written to `{}` becomes an HLS output served over HTTP at /hls/<id>/index.m3u8; gammity does not write segment files", addr.rest))
                    .hint("point clients or the CDN at gammity's HLS URL");
                addr.options.clear();
                true
            }
            "file" => {
                self.report.unsupported(
                    path,
                    "recording to a file is not supported (gammity has no DVR)",
                );
                false
            }
            "np" | "dvb" | "tbs" | "resi" | "hides" => {
                self.report
                    .unsupported(path, format!("modulator output `{}://` is not converted", addr.scheme))
                    .hint("gammity's modulator output (`type: \"modulator\"`) is experimental; see docs/modulators.md");
                false
            }
            other => {
                self.report
                    .unsupported(path, format!("output type `{other}://` is not supported"));
                false
            }
        };
        if !ok {
            return None;
        }
        let kind = obj
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("out")
            .to_owned();
        let base = match kind.as_str() {
            "http_ts" => "play",
            other => other,
        };
        obj.insert("id".into(), json!(ids.claim_exact(base)));
        for (key, value) in &addr.options {
            let text = match value {
                Some(_) if key == "passphrase" => format!("{key}=***"),
                Some(v) => format!("{key}={v}"),
                None => key.clone(),
            };
            self.report
                .unsupported(path, format!("output option `{text}` is not converted"));
        }
        Some(Value::Object(obj))
    }

    fn udp_output(&mut self, path: &str, addr: &mut Address, obj: &mut Map<String, Value>) -> bool {
        let authority = addr.rest.split('/').next().unwrap_or_default().to_owned();
        let (iface, host, port) = split_endpoint(&authority);
        let Ok(ip) = host.parse::<IpAddr>() else {
            self.report.unsupported(
                path,
                format!("UDP address `{host}` is not an IP address; output not imported"),
            );
            return false;
        };
        obj.insert("type".into(), json!("udp"));
        obj.insert("address".into(), json!(ip.to_string()));
        let port = match port.map(str::parse::<u16>) {
            Some(Ok(p)) if p > 0 => p,
            Some(_) => {
                self.report.unsupported(
                    path,
                    "the UDP output port is not valid; output not imported",
                );
                return false;
            }
            None => 1234,
        };
        obj.insert("port".into(), json!(port));
        let iface = iface
            .map(str::to_owned)
            .or_else(|| addr.take("localaddr").flatten());
        if let Some(i) = iface {
            obj.insert("interface".into(), json!(i));
        }
        if addr.scheme == "rtp" {
            obj.insert("rtp".into(), json!(true));
        }
        if let Some(Some(t)) = addr.take("ttl")
            && let Ok(t) = t.parse::<u64>()
            && (1..=255).contains(&t)
        {
            obj.insert("ttl".into(), json!(t));
        }
        if addr.take("sap").is_some() {
            obj.insert("sap".into(), json!(true));
        }
        if addr.take("join").is_some() {
            obj.insert("join".into(), json!(true));
        }
        if let Some(Some(r)) = addr.take("reload") {
            let digits: String = r.chars().filter(char::is_ascii_digit).collect();
            if digits.len() == 4 {
                obj.insert(
                    "reload".into(),
                    json!(format!("{}:{}", &digits[..2], &digits[2..])),
                );
            } else {
                self.report
                    .warn(path, format!("`reload={r}` is not HHMM; left out"));
            }
        }
        if let Some(Some(t)) = addr.take("ts_size")
            && t == "204"
        {
            obj.insert("ts_size".into(), json!(204));
        }
        if let Some(Some(c)) = addr.take("cbr")
            && let Ok(c) = c.parse::<u64>()
            && c > 0
        {
            obj.insert("cbr_kbps".into(), json!(c));
        }
        if let Some(Some(n)) = addr.take("socket_size")
            && let Ok(bytes) = n.parse::<u64>()
            && bytes > 0
        {
            obj.insert("socket_buffer_kb".into(), json!(bytes.div_ceil(1024)));
        }
        if addr.take("sync").is_some() || addr.take("no_sync").is_some() {
            self.report.info(
                path,
                "`sync` not converted: gammity paces outputs on the PCR",
            );
        }
        if addr.take("biss").is_some() {
            // Sending clear what Astra sent scrambled could expose content: leave it out.
            self.report
                .unsupported(path, "BISS scrambling of an output is not supported by gammity yet; the output is not imported rather than sent clear")
                .hint("scramble downstream, or use DVB Simulcrypt (`scramble`) where a CAS is available");
            return false;
        }
        true
    }

    fn http_output(
        &mut self,
        path: &str,
        addr: &mut Address,
        obj: &mut Map<String, Value>,
    ) -> bool {
        let rest = addr.rest.clone();
        let (authority, url_path) = match rest.split_once('/') {
            Some((a, p)) => (a.to_owned(), format!("/{p}")),
            None => (rest.clone(), String::new()),
        };
        let lower = url_path.to_ascii_lowercase();
        if lower.ends_with(".m3u8") {
            obj.insert("type".into(), json!("hls"));
            self.hls_defaults(obj);
        } else {
            obj.insert("type".into(), json!("http_ts"));
            if !url_path.is_empty() && url_path != "/" {
                obj.insert("path".into(), json!(url_path));
            }
        }
        self.report
            .info(
                path,
                format!("HTTP output `{authority}` is served on gammity's `play` listeners; the address and port in the URL are not used"),
            )
            .hint("add an `http.listeners` entry with the `play` role for that port");
        if let Some(Some(n)) = addr.take("buffer_size")
            && let Ok(kb) = n.parse::<u64>()
            && kb > 0
        {
            obj.insert("client_buffer_kb".into(), json!(kb));
        }
        true
    }
}

/// An Astra PID selector as a gammity selector string; `None` when there is no counterpart.
fn selector(text: &str) -> Option<String> {
    let t = text.trim().to_ascii_lowercase();
    if let Ok(n) = t.parse::<u64>() {
        return (n <= 8190).then(|| n.to_string());
    }
    match t.as_str() {
        "pmt" | "pcr" | "video" | "audio" | "teletext" => Some(t),
        "sub" | "subtitle" => Some("subtitle".to_owned()),
        "ttx" => Some("teletext".to_owned()),
        _ => {
            let (kind, lang) = t.split_once('.')?;
            let lang_ok = lang.len() == 3 && lang.bytes().all(|b| b.is_ascii_lowercase());
            match kind {
                "audio" if lang_ok => Some(format!("audio:{lang}")),
                "sub" | "subtitle" if lang_ok => Some(format!("subtitle:{lang}")),
                _ => None,
            }
        }
    }
}

/// A selector string as JSON: numbers as numbers.
fn pid_value(sel: &str) -> Value {
    sel.parse::<u64>().map_or_else(|_| json!(sel), |n| json!(n))
}

fn pid_values(list: &[String]) -> Value {
    Value::Array(list.iter().map(|s| pid_value(s)).collect())
}

/// Audio languages from `lang=eng,nld`.
fn languages(text: &str) -> Vec<String> {
    text.split([',', ' '])
        .map(|l| l.trim().to_ascii_lowercase())
        .filter(|l| l.len() == 3 && l.bytes().all(|b| b.is_ascii_lowercase()))
        .collect()
}

/// Indexes of the inputs of an MPTS entry that look like EIT-only feeds from a helper process:
/// loopback UDP inputs (`udp://lo@...`, `udp://127.0.0.1:...`) next to at least one input that
/// is not a loopback feed (the channel).
fn eit_feed_inputs(inputs: &[(String, Value)]) -> Vec<usize> {
    let loopback: Vec<bool> = inputs
        .iter()
        .map(|(_, value)| {
            let text = match value {
                Value::String(s) => Some(s.clone()),
                Value::Object(o) => o.get("url").or_else(|| o.get("address")).and_then(as_text),
                _ => None,
            };
            let Some(addr) = text.as_deref().and_then(Address::parse) else {
                return false;
            };
            if addr.scheme != "udp" && addr.scheme != "rtp" {
                return false;
            }
            let authority = addr.rest.split('/').next().unwrap_or_default();
            let (iface, host, _) = split_endpoint(authority);
            let lo_iface = iface.is_some_and(|i| i == "lo" || i == "lo0");
            let lo_ip = host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback());
            lo_iface || lo_ip
        })
        .collect();
    if loopback.iter().all(|l| *l) {
        return Vec::new();
    }
    loopback
        .iter()
        .enumerate()
        .filter_map(|(i, l)| l.then_some(i))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selectors() {
        assert_eq!(selector("101").as_deref(), Some("101"));
        assert_eq!(selector("audio.eng").as_deref(), Some("audio:eng"));
        assert_eq!(selector("sub").as_deref(), Some("subtitle"));
        assert_eq!(selector("ttx").as_deref(), Some("teletext"));
        assert_eq!(selector("ait"), None);
        assert_eq!(selector("9000"), None);
        assert_eq!(languages("ENG, nld,xx"), ["eng", "nld"]);
    }
}
