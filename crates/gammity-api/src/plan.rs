//! Change plans: what a config change does at runtime, in operator words.
//!
//! [`build`] takes the config before and after a change, runs the pure
//! [`gammity_config::diff`] on them and turns every change into a [`PlanItem`] with a
//! [`PlanSeverity`], a description and the other channels it touches. The same function serves
//! the dry runs (`POST .../plan`) and the answer of every config write (what was applied).
//!
//! Severity rules (the top level is the largest item):
//!
//! | Change | Severity |
//! |---|---|
//! | nothing | `none` |
//! | stream `update_meta`, multiplex `update_meta` or SI-only `update_live`, adapter `live` (name, `max_filters`), `settings` live fields, `users`, `api_tokens`, `logging`, `epg`, `monitoring`, `auth.session_ttl_s` / `auth.login_rate_limit` / `auth.require_2fa` | `meta` |
//! | stream `add` / `reconcile_outputs` / `restart` / `remove`, multiplex `added` / `reconcile_outputs` / `update_live` with service changes, service items, adapter `added` or `retune` / `restart` / `removed` without streams on it, softcam or CA system changes nobody uses | `local` |
//! | a stream `restart` / `remove` that multiplexes or `stream` inputs depend on, adapter `retune` / `restart` / `removed` with streams on it, adapter `descramble` or `ci` changes that streams use, multiplex `restart` / `removed` with services or consumers, the NIT refresh of a multiplex that did not change itself, softcam or CA system reconnects with users | `wide` |
//! | `settings.flush_ms` (`restart_streams`), `http` (`rebind_listeners`), `auth.play` / `auth.publish` / `auth.backends` / `auth.token_deny` | `global` |
//! | `settings.threads`, `settings.source_bus_chunks`, `settings.stream_bus_chunks` (`process_restart_required`) | `process_restart` |
//!
//! Streams whose own config did not change but restart anyway (because of
//! `settings.flush_ms` or a changed adapter `descramble`) are not items of their own: the item
//! that causes it lists them in `affected_streams`.

use std::collections::BTreeSet;

use gammity_config::Revision;
use gammity_config::diff::{
    AdapterChange, MuxChange, MuxDiff, Section, SectionAction, SectionDiff, ServiceChange,
    StreamChange, StreamDiff,
};
use gammity_config::model::{Adapter, Config, Descramble, Input, Multiplex, Stream};
use serde_json::Value;

use crate::dto::{ChangePlan, PlanItem, PlanItemKind, PlanSeverity, ValidationResult};

/// What viewers of a restarted stream notice (measured by the `edit_isolation` test: the
/// largest gap on the restarted stream's own UDP output stays well below a second).
const RESTART_GAP: &str = "a short gap on its outputs, well under a second";

/// The input on air of a running stream, by stream id (`None`: not running, or unknown).
pub type OnAir<'a> = &'a (dyn Fn(&str) -> Option<String> + Sync);

/// The plan of changing `before` into `after`, valid, with `warnings` of the new config.
#[must_use]
pub fn build(
    before: &Config,
    after: &Config,
    base: &Revision,
    validation: ValidationResult,
) -> ChangePlan {
    build_live(before, after, base, validation, &|_| None)
}

/// [`build`] for the running process: a stream whose inputs change
/// ([`StreamChange::ReconcileInputs`]) is a `restart` when its input on air (`on_air`) is one
/// of the changed or removed inputs, so the plan names exactly the streams that restart.
#[must_use]
pub fn build_live(
    before: &Config,
    after: &Config,
    base: &Revision,
    validation: ValidationResult,
    on_air: OnAir<'_>,
) -> ChangePlan {
    // The runtime applies the lowered config (AD-75); callers pass effective configs, which
    // are lowered already, and file configs are lowered here.
    let lowered = lower_pair(before, after);
    let (before, after) = match &lowered {
        Some((b, a)) => (&**b, &**a),
        None => (before, after),
    };
    let mut diff = gammity_config::diff(before, after);
    for d in &mut diff.streams {
        if d.change == StreamChange::ReconcileInputs
            && on_air(&d.id).is_some_and(|input| {
                gammity_config::diff::input_changes(before, after, &d.id).touches(&input)
            })
        {
            d.change = StreamChange::Restart;
        }
    }
    let mut items = Vec::new();
    let ctx = Ctx { before, after };
    let inline = InlinePlan::new(before, after, &diff);
    for d in diff.changed_streams() {
        if inline.parent_of(&d.id).is_none() {
            items.extend(ctx.stream_item(d));
        }
    }
    for parent in &inline.parents {
        if let Some(folded) = inline.fold(parent) {
            items.extend(ctx.inline_item(parent, &folded));
        }
    }
    for d in diff.changed_multiplexes() {
        items.extend(ctx.mux_items(d));
    }
    for d in &diff.adapters {
        items.push(ctx.adapter_item(&d.id, d.change));
    }
    for s in &diff.sections {
        // A changed transcoder of a stream that is transcoded inline is an item of that stream.
        let s = inline.without_inline_fields(s);
        if s.fields.is_empty() && s.section == gammity_config::diff::Section::Transcoders {
            continue;
        }
        if let Some(item) = ctx.section_item(&s) {
            items.push(item);
        }
    }
    // Most severe first; the order of the diff within one severity.
    items.sort_by_key(|i| std::cmp::Reverse(i.severity));
    let severity = items
        .iter()
        .map(|i| i.severity)
        .max()
        .unwrap_or(PlanSeverity::None);
    let summary = summary(&items, before);
    ChangePlan {
        base_revision: base.short().to_owned(),
        severity,
        summary,
        items,
        validation,
        cluster: None,
        skipped: Vec::new(),
    }
}

/// The plan of a change that does not validate: no items.
#[must_use]
pub fn invalid(base: &Revision, validation: ValidationResult) -> ChangePlan {
    ChangePlan {
        base_revision: base.short().to_owned(),
        severity: PlanSeverity::None,
        summary: "The change is not valid; nothing would be applied.".to_owned(),
        items: Vec::new(),
        validation,
        cluster: None,
        skipped: Vec::new(),
    }
}

/// [`build`] for a change that renames stream `old` to `new` (`rename`): the removal of the
/// old id and the addition of the new one become one `rename` item that spells out what
/// changes for viewers and which references follow.
#[must_use]
pub fn build_renamed(
    before: &Config,
    after: &Config,
    base: &Revision,
    validation: ValidationResult,
    rename: Option<(&str, &str)>,
) -> ChangePlan {
    build_renamed_live(before, after, base, validation, rename, &|_| None)
}

/// [`build_renamed`] with the inputs on air of the running process (see [`build_live`]).
#[must_use]
pub fn build_renamed_live(
    before: &Config,
    after: &Config,
    base: &Revision,
    validation: ValidationResult,
    rename: Option<(&str, &str)>,
    on_air: OnAir<'_>,
) -> ChangePlan {
    let mut plan = build_live(before, after, base, validation, on_air);
    let Some((old, new)) = rename else {
        return plan;
    };
    if old == new {
        return plan;
    }
    let Some(stream) = after.stream(new) else {
        return plan;
    };
    plan.items.retain(|i| {
        !(i.kind == PlanItemKind::Stream
            && ((i.id == old && i.action == StreamChange::Remove.as_str())
                || (i.id == new && i.action == StreamChange::Add.as_str())))
    });
    plan.items.insert(0, rename_item(after, stream, old, new));
    plan.items.sort_by_key(|i| std::cmp::Reverse(i.severity));
    plan.severity = plan
        .items
        .iter()
        .map(|i| i.severity)
        .max()
        .unwrap_or(PlanSeverity::None);
    plan.summary = summary(&plan.items, before);
    plan
}

/// The play paths of `stream` that contain its id (the defaults do), as (old, new) pairs.
fn renamed_paths(stream: &Stream, old: &str, new: &str) -> Vec<(String, String)> {
    let value = json(stream);
    let empty = Vec::new();
    let mut out = Vec::new();
    for o in value
        .get("outputs")
        .and_then(Value::as_array)
        .unwrap_or(&empty)
    {
        let default = match o.get("type").and_then(Value::as_str) {
            Some("http_ts") => "/play/{id}",
            Some("hls") => "/hls/{id}",
            Some("dash") => "/dash/{id}",
            Some("icecast") => "/radio/{id}",
            Some("preview") => "/preview/{id}.jpg",
            _ => continue,
        };
        let template = o.get("path").and_then(Value::as_str).unwrap_or(default);
        if template.contains("{id}") {
            out.push((template.replace("{id}", old), template.replace("{id}", new)));
        }
    }
    out
}

fn rename_item(after: &Config, stream: &Stream, old: &str, new: &str) -> PlanItem {
    let mut config = json(after);
    let mut fields = vec![format!("streams[{old}].id")];
    let refs = stream_references(&mut config, new, None);
    fields.extend(refs.iter().cloned());
    // Other channels behind the references: streams (inputs) and multiplexes (services).
    let owner = |path: &str, list: &str| -> Option<String> {
        let rest = path.strip_prefix(list)?.strip_prefix('[')?;
        rest.split(']').next().map(str::to_owned)
    };
    let affected_streams = sorted(
        refs.iter()
            .filter_map(|p| owner(p, "streams"))
            .filter(|s| s != new),
    );
    let affected_multiplexes = sorted(refs.iter().filter_map(|p| owner(p, "multiplexes")));
    let others: Vec<String> = refs
        .iter()
        .filter(|p| !p.starts_with("streams[") && !p.starts_with("multiplexes["))
        .cloned()
        .collect();

    let mut text = format!(
        "Renames stream `{old}` to `{new}`: it stops under the old id and starts under the new \
         one ({RESTART_GAP}; connected viewers are disconnected)."
    );
    let paths = renamed_paths(stream, old, new);
    if paths.is_empty() {
        text.push_str(" No play URL uses the id.");
    } else {
        let list: Vec<String> = paths
            .iter()
            .map(|(o, n)| format!("`{o}` becomes `{n}`"))
            .collect();
        text.push_str(&format!(
            " Its URLs change ({}): viewers and external players on the old URLs lose the \
             stream and must use the new ones.",
            list.join(", ")
        ));
    }
    if stream.tvg_id.is_none()
        && stream
            .epg
            .as_ref()
            .and_then(|e| e.xmltv_id.as_ref())
            .is_none()
    {
        text.push_str(&format!(
            " Its playlist channel id (`tvg-id`) changes to `{new}` as well; set `tvg_id` to keep \
             the old one."
        ));
    }
    if !affected_multiplexes.is_empty() {
        text.push_str(&format!(
            " Multiplex {} follows the new id (the service it feeds gets a short gap).",
            list(&affected_multiplexes)
        ));
    }
    if !affected_streams.is_empty() {
        text.push_str(&format!(
            " Stream {} refers to it (input) and is updated.",
            list(&affected_streams)
        ));
    }
    if !others.is_empty() {
        let quoted: Vec<String> = others.iter().map(|o| format!("`{o}`")).collect();
        text.push_str(&format!(" Also updated: {}.", quoted.join(", ")));
    }
    let severity = if affected_streams.is_empty() && affected_multiplexes.is_empty() {
        PlanSeverity::Local
    } else {
        PlanSeverity::Wide
    };
    PlanItem {
        kind: PlanItemKind::Stream,
        id: new.to_owned(),
        action: "rename".to_owned(),
        severity,
        description: text,
        interrupts: true,
        affected_streams,
        affected_multiplexes,
        fields,
    }
}

/// The paths in `config` (the config as JSON) that refer to stream `from`, other than its own
/// `id`: the places [`gammity_config::rename_id_json`] knows (multiplex services, `stream`
/// inputs, EPG sources reading its EIT, the promo of every access policy, the stream lists and
/// packages of static access backends, ABR variants, transcoder sources). With `to` every one
/// of them is changed to that id.
pub fn stream_references(config: &mut Value, from: &str, to: Option<&str>) -> Vec<String> {
    let own = format!("streams[{from}].id");
    let mut paths = match to {
        Some(to) => {
            gammity_config::rename_id_json(config, &gammity_config::IdKind::Stream, from, to)
        }
        None => {
            let mut copy = config.clone();
            gammity_config::rename_id_json(
                &mut copy,
                &gammity_config::IdKind::Stream,
                from,
                "\u{1}",
            )
        }
    };
    paths.retain(|p| *p != own);
    paths
}

struct Ctx<'a> {
    before: &'a Config,
    after: &'a Config,
}

fn enabled_stream<'a>(c: &'a Config, id: &str) -> Option<&'a Stream> {
    c.streams.iter().find(|s| s.enabled && s.id == id)
}

fn enabled_mux<'a>(c: &'a Config, id: &str) -> Option<&'a Multiplex> {
    c.multiplexes.iter().find(|m| m.enabled && m.id == id)
}

fn enabled_adapter<'a>(c: &'a Config, id: &str) -> Option<&'a Adapter> {
    c.adapters.iter().find(|a| a.enabled && a.id == id)
}

/// `` `a` ``, `` `a` and `b` `` or `` `a`, `b`, `c` and 4 more ``.
fn list(ids: &[String]) -> String {
    const SHOWN: usize = 5;
    let quoted: Vec<String> = ids.iter().map(|i| format!("`{i}`")).collect();
    match quoted.len() {
        0 => String::new(),
        1 => quoted[0].clone(),
        n if n <= SHOWN => format!("{} and {}", quoted[..n - 1].join(", "), quoted[n - 1]),
        n => format!("{} and {} more", quoted[..SHOWN].join(", "), n - SHOWN),
    }
}

fn count(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

/// The ids of `xs`, sorted and deduplicated.
fn sorted(xs: impl IntoIterator<Item = String>) -> Vec<String> {
    xs.into_iter()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// Paths of the top-level keys that differ between two JSON objects, under `prefix`. Lists of
/// objects with an `id` (inputs, outputs) are compared per element (`prefix.outputs[u]`),
/// `services` per `service_id`, and `processing` one level deeper.
fn changed_fields(prefix: &str, old: &Value, new: &Value) -> Vec<String> {
    let (Value::Object(o), Value::Object(n)) = (old, new) else {
        return if old == new {
            Vec::new()
        } else {
            vec![prefix.to_owned()]
        };
    };
    let keys: BTreeSet<&String> = o.keys().chain(n.keys()).collect();
    let mut out = Vec::new();
    for key in keys {
        let (a, b) = (o.get(key), n.get(key));
        if a == b {
            continue;
        }
        let path = format!("{prefix}.{key}");
        match (key.as_str(), a, b) {
            ("processing", Some(a), Some(b)) => out.extend(changed_fields(&path, a, b)),
            ("inputs" | "outputs" | "services", Some(Value::Array(a)), Some(Value::Array(b))) => {
                let field = if key == "services" {
                    "service_id"
                } else {
                    "id"
                };
                let id_of = |v: &Value| v.get(field).map(|i| i.to_string().replace('"', ""));
                let ids: BTreeSet<String> = a.iter().chain(b.iter()).filter_map(id_of).collect();
                let mut listed = false;
                for id in ids {
                    let find = |l: &[Value]| {
                        l.iter()
                            .find(|v| id_of(v).as_deref() == Some(id.as_str()))
                            .cloned()
                    };
                    if find(a) != find(b) {
                        out.push(format!("{path}[{id}]"));
                        listed = true;
                    }
                }
                if !listed {
                    // Same elements in another order.
                    out.push(path);
                }
            }
            _ => out.push(path),
        }
    }
    out
}

fn json<T: serde::Serialize>(v: &T) -> Value {
    serde_json::to_value(v).unwrap_or(Value::Null)
}

/// The ids of the outputs added, changed and removed between two output lists.
fn output_changes(old: &Value, new: &Value) -> (Vec<String>, Vec<String>, Vec<String>) {
    let empty = Vec::new();
    let a = old
        .get("outputs")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    let b = new
        .get("outputs")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    let id_of = |v: &Value| v.get("id").and_then(Value::as_str).map(str::to_owned);
    let find = |l: &[Value], id: &str| l.iter().find(|v| id_of(v).as_deref() == Some(id)).cloned();
    let (mut added, mut changed, mut removed) = (Vec::new(), Vec::new(), Vec::new());
    for v in b {
        if let Some(id) = id_of(v) {
            match find(a, &id) {
                None => added.push(id),
                Some(o) if &o != v => changed.push(id),
                Some(_) => {}
            }
        }
    }
    for v in a {
        if let Some(id) = id_of(v)
            && find(b, &id).is_none()
        {
            removed.push(id);
        }
    }
    (added, changed, removed)
}

/// What a change of the `dvr` section of a stream does to its recorder, if anything.
fn dvr_phrase(old: &Value, new: &Value) -> Option<String> {
    let (a, b) = (old.get("dvr"), new.get("dvr"));
    if a == b {
        return None;
    }
    let records = |v: Option<&Value>| {
        v.is_some_and(|d| d.get("enabled").and_then(Value::as_bool).unwrap_or(true))
    };
    Some(match (records(a), records(b)) {
        (false, true) => "starts the DVR recorder (the stream is not affected)".to_owned(),
        (true, false) => "stops the DVR recorder (the archive stays until its retention removes it)"
            .to_owned(),
        (true, true) => {
            "restarts the DVR recorder (a new archive file starts, the archive stays; the stream is not affected)"
                .to_owned()
        }
        (false, false) => "changes the DVR settings of the archive".to_owned(),
    })
}

/// "adds `u2`; changes `u`; removes `x`" for an output change.
fn output_phrase(added: &[String], changed: &[String], removed: &[String]) -> String {
    let mut parts = Vec::new();
    if !added.is_empty() {
        parts.push(format!("adds {}", list(added)));
    }
    if !changed.is_empty() {
        parts.push(format!(
            "restarts the changed {} {} (its receivers and viewers see a gap or reconnect)",
            if changed.len() == 1 {
                "output"
            } else {
                "outputs"
            },
            list(changed)
        ));
    }
    if !removed.is_empty() {
        parts.push(format!(
            "removes {} (its viewers are disconnected)",
            list(removed)
        ));
    }
    if parts.is_empty() {
        "reorders the outputs".to_owned()
    } else {
        parts.join("; ")
    }
}

impl Ctx<'_> {
    /// Enabled streams with an enabled `dvb` input on adapter `id` in `c`.
    fn streams_on_adapter(c: &Config, id: &str) -> Vec<String> {
        sorted(
            c.streams
                .iter()
                .filter(|s| s.enabled)
                .filter(|s| {
                    s.inputs
                        .iter()
                        .any(|i| matches!(i, Input::Dvb(d) if d.enabled && d.adapter == id))
                })
                .map(|s| s.id.clone()),
        )
    }

    /// Enabled streams that take the default `descramble` of adapter `id` (a `dvb` input on it
    /// without its own).
    fn streams_with_adapter_default(c: &Config, id: &str) -> Vec<String> {
        sorted(
            c.streams
                .iter()
                .filter(|s| s.enabled)
                .filter(|s| {
                    s.inputs.iter().any(|i| {
                        matches!(i, Input::Dvb(d) if d.enabled && d.adapter == id && d.descramble.is_none())
                    })
                })
                .map(|s| s.id.clone()),
        )
    }

    /// Enabled streams that descramble with the CI module of adapter `id`.
    fn streams_on_ci(c: &Config, id: &str) -> Vec<String> {
        sorted(
            c.streams
                .iter()
                .filter(|s| s.enabled)
                .filter(|s| {
                    s.inputs.iter().any(|i| match i {
                        Input::Dvb(d) if d.enabled && d.adapter == id => {
                            matches!(c.input_descramble(i), Some(Descramble::Ci(_)))
                        }
                        _ => false,
                    })
                })
                .map(|s| s.id.clone()),
        )
    }

    /// Other enabled streams with an enabled `stream` input reading `id`, and enabled
    /// multiplexes with a service from it, in `c`.
    fn dependents(c: &Config, id: &str) -> (Vec<String>, Vec<String>) {
        let streams = sorted(
            c.streams
                .iter()
                .filter(|s| s.enabled && s.id != id)
                .filter(|s| {
                    s.inputs
                        .iter()
                        .any(|i| matches!(i, Input::Stream(si) if si.enabled && si.stream == id))
                })
                .map(|s| s.id.clone()),
        );
        let muxes = sorted(
            c.multiplexes
                .iter()
                .filter(|m| m.enabled && m.services.iter().any(|s| s.stream == id))
                .map(|m| m.id.clone()),
        );
        (streams, muxes)
    }

    /// The streams whose own config changed (or that appear or disappear).
    fn own_change(&self, id: &str) -> bool {
        match (
            enabled_stream(self.before, id),
            enabled_stream(self.after, id),
        ) {
            (Some(o), Some(n)) => o != n,
            _ => true,
        }
    }

    /// The item of a stream that is transcoded inline before or after the change: the
    /// effect of its lowered parts, reported on the stream with a label per part (AD-75).
    fn inline_item(&self, parent: &str, folded: &Folded) -> Option<PlanItem> {
        if folded.change == StreamChange::Unchanged {
            if !folded.transcoder {
                return None;
            }
            return Some(PlanItem {
                kind: PlanItemKind::Stream,
                id: parent.to_owned(),
                action: "restart_transcoder".to_owned(),
                severity: PlanSeverity::Local,
                description: format!(
                    "Restarts the transcoder worker of stream `{parent}` only: its inputs keep \
                     running and viewers stay connected, with a gap until the worker delivers \
                     again."
                ),
                interrupts: true,
                affected_streams: Vec::new(),
                affected_multiplexes: Vec::new(),
                fields: vec![format!("streams[{parent}].transcode")],
            });
        }
        // The item of the part with the largest change, told of the stream.
        let rep = folded.representative.as_str();
        let mut item = self.stream_item(&StreamDiff {
            id: rep.to_owned(),
            change: folded.change,
        })?;
        item.id = parent.to_owned();
        item.action = folded.change.as_str().to_owned();
        item.description = item
            .description
            .replace(&format!("`{rep}`"), &format!("`{parent}`"));
        let mut fields: Vec<String> = Vec::new();
        for (part, _) in &folded.changed {
            let o = enabled_stream(self.before, part);
            let n = enabled_stream(self.after, part);
            let prefix = format!("streams[{part}]");
            let changed = match (o, n) {
                (Some(o), Some(n)) => changed_fields(&prefix, &json(o), &json(n)),
                _ => vec![prefix.clone()],
            };
            for f in changed {
                let f = f.replacen(&prefix, &format!("streams[{parent}]"), 1);
                if !fields.contains(&f) {
                    fields.push(f);
                }
            }
        }
        if folded.transcoder {
            fields.push(format!("streams[{parent}].transcode"));
        }
        item.fields = fields;
        item.affected_streams = sorted(
            item.affected_streams
                .iter()
                .map(|id| gammity_config::inline::owner_id(id).to_owned())
                .filter(|id| id != parent)
                .collect::<BTreeSet<_>>(),
        );
        let mut notes = folded.notes.clone();
        if folded.transcoder {
            notes.push("the transcoder worker restarts".to_owned());
        }
        if !notes.is_empty() {
            item.description = format!(
                "{} Transcoding: {}.",
                item.description.trim_end(),
                notes.join("; ")
            );
        }
        Some(item)
    }

    fn stream_item(&self, d: &StreamDiff) -> Option<PlanItem> {
        let id = d.id.as_str();
        if !self.own_change(id) {
            // Restarted because of something else; the cause lists it.
            return None;
        }
        let old = enabled_stream(self.before, id);
        let new = enabled_stream(self.after, id);
        let prefix = format!("streams[{id}]");
        let fields = match (old, new) {
            (Some(o), Some(n)) => changed_fields(&prefix, &json(o), &json(n)),
            _ => vec![prefix.clone()],
        };
        let mut item = PlanItem {
            kind: PlanItemKind::Stream,
            id: id.to_owned(),
            action: d.change.as_str().to_owned(),
            severity: PlanSeverity::Local,
            description: String::new(),
            interrupts: false,
            affected_streams: Vec::new(),
            affected_multiplexes: Vec::new(),
            fields,
        };
        match d.change {
            StreamChange::Unchanged => return None,
            StreamChange::UpdateMeta => {
                item.severity = PlanSeverity::Meta;
                let quality = format!("{prefix}.quality");
                item.description = if item.fields.iter().any(|f| f.starts_with(&quality)) {
                    format!(
                        "Updates stream `{id}` while it runs; only its quality monitor restarts, \
                         the stream and its viewers are not interrupted."
                    )
                } else {
                    format!(
                        "Updates stream `{id}` while it runs (descriptive settings, picture, \
                         access, failover, EPG mapping or service name); nothing restarts."
                    )
                };
            }
            StreamChange::ReconcileOutputs => {
                let (o, n) = (json(&old?), json(&new?));
                let (added, changed, removed) = output_changes(&o, &n);
                item.interrupts = !changed.is_empty() || !removed.is_empty();
                let outputs_changed = o.get("outputs") != n.get("outputs");
                let mut parts = Vec::new();
                if outputs_changed {
                    parts.push(output_phrase(&added, &changed, &removed));
                }
                parts.extend(dvr_phrase(&o, &n));
                item.description = format!(
                    "Reconciles the outputs of stream `{id}`: {}. The stream and its other \
                     outputs keep running.",
                    parts.join("; ")
                );
            }
            StreamChange::ReconcileInputs => {
                let changes = gammity_config::diff::input_changes(self.before, self.after, id);
                let mut parts = Vec::new();
                if !changes.added.is_empty() {
                    parts.push(format!("adds {}", list(&changes.added)));
                }
                if !changes.changed.is_empty() {
                    parts.push(format!("changes {}", list(&changes.changed)));
                }
                if !changes.removed.is_empty() {
                    parts.push(format!("removes {}", list(&changes.removed)));
                }
                if parts.is_empty() {
                    parts.push("changes their priorities".to_owned());
                }
                let mut text = format!(
                    "Updates the inputs of stream `{id}` while it runs ({}); the input on air \
                     stays, viewers are not interrupted (the stream would restart only if the \
                     input on air were one of the changed or removed inputs)",
                    parts.join(", ")
                );
                let (o, n) = (json(&old?), json(&new?));
                if o.get("outputs") != n.get("outputs") {
                    let (added, changed, removed) = output_changes(&o, &n);
                    item.interrupts = !changed.is_empty() || !removed.is_empty();
                    text.push_str(&format!(
                        "; outputs: {}",
                        output_phrase(&added, &changed, &removed)
                    ));
                }
                text.push('.');
                item.description = text;
            }
            StreamChange::ReconcileProcessing => {
                let processing = format!("{prefix}.processing");
                let changed: Vec<String> = item
                    .fields
                    .iter()
                    .filter(|f| f.starts_with(&processing))
                    .map(|f| f.replacen(&format!("{prefix}."), "", 1))
                    .collect();
                let changed: Vec<String> =
                    changed.into_iter().filter(|f| f != "processing").collect();
                let what = if changed.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", changed.join(", "))
                };
                let mut text = format!(
                    "Updates the processing of stream `{id}` while it runs{what}: its inputs keep \
                     running and the output follows the new settings from the next packet, \
                     viewers stay connected"
                );
                let (o, n) = (json(&old?), json(&new?));
                if o.get("outputs") != n.get("outputs") {
                    let (added, changed, removed) = output_changes(&o, &n);
                    item.interrupts = !changed.is_empty() || !removed.is_empty();
                    text.push_str(&format!(
                        "; outputs: {}",
                        output_phrase(&added, &changed, &removed)
                    ));
                }
                text.push('.');
                item.description = text;
            }
            StreamChange::Restart => {
                let (streams, muxes) = Self::dependents(self.after, id);
                item.interrupts = true;
                let mut text = format!(
                    "Restarts stream `{id}` ({RESTART_GAP}; viewers of its unchanged HTTP \
                     outputs stay connected)"
                );
                if !muxes.is_empty() {
                    text.push_str(&format!(
                        "; the service it feeds in multiplex {} gets the same gap",
                        list(&muxes)
                    ));
                }
                if !streams.is_empty() {
                    text.push_str(&format!(
                        "; stream {} reading it sees the gap too",
                        list(&streams)
                    ));
                }
                text.push('.');
                item.description = text;
                if !streams.is_empty() || !muxes.is_empty() {
                    item.severity = PlanSeverity::Wide;
                }
                item.affected_streams = streams;
                item.affected_multiplexes = muxes;
            }
            StreamChange::Add => {
                item.description = format!("Starts the new stream `{id}`.");
            }
            StreamChange::Remove => {
                // A disabled stream may still be named by multiplexes (validation warns).
                let (streams, muxes) = Self::dependents(self.after, id);
                let (_, before_muxes) = Self::dependents(self.before, id);
                let muxes = sorted(muxes.into_iter().chain(before_muxes));
                item.interrupts = true;
                let verb = if self.after.stream(id).is_some() {
                    "Disables"
                } else {
                    "Deletes"
                };
                let mut text =
                    format!("{verb} stream `{id}`: it stops and its viewers are disconnected");
                if !muxes.is_empty() {
                    text.push_str(&format!(
                        "; multiplex {} loses the service it feeds",
                        list(&muxes)
                    ));
                }
                if !streams.is_empty() {
                    text.push_str(&format!(
                        "; stream {} reading it loses its input",
                        list(&streams)
                    ));
                }
                text.push('.');
                item.description = text;
                if !streams.is_empty() || !muxes.is_empty() {
                    item.severity = PlanSeverity::Wide;
                }
                item.affected_streams = streams;
                item.affected_multiplexes = muxes;
            }
        }
        Some(item)
    }

    /// The streams that feed the services of multiplex `m`.
    fn mux_feeds(m: &Multiplex) -> Vec<String> {
        sorted(m.services.iter().map(|s| s.stream.clone()))
    }

    /// Adapters that take multiplex `id` as their transport stream (`ci` adapters), with the
    /// streams on them.
    fn mux_consumers(c: &Config, id: &str) -> (Vec<String>, Vec<String>) {
        let adapters: Vec<String> = c
            .adapters
            .iter()
            .filter(|a| a.enabled && a.multiplex.as_deref() == Some(id))
            .map(|a| a.id.clone())
            .collect();
        let streams = sorted(adapters.iter().flat_map(|a| Self::streams_on_adapter(c, a)));
        (adapters, streams)
    }

    fn mux_items(&self, d: &MuxDiff) -> Vec<PlanItem> {
        let id = d.id.as_str();
        let old = enabled_mux(self.before, id);
        let new = enabled_mux(self.after, id);
        let prefix = format!("multiplexes[{id}]");
        let fields = match (old, new) {
            (Some(o), Some(n)) => changed_fields(&prefix, &json(o), &json(n)),
            _ => vec![prefix.clone()],
        };
        let mut item = PlanItem {
            kind: PlanItemKind::Multiplex,
            id: id.to_owned(),
            action: d.change.as_str().to_owned(),
            severity: PlanSeverity::Local,
            description: String::new(),
            interrupts: false,
            affected_streams: Vec::new(),
            affected_multiplexes: Vec::new(),
            fields,
        };
        let mut out = Vec::new();
        let (consumers, consumer_streams) = Self::mux_consumers(self.after, id);
        let consumer_text = if consumers.is_empty() {
            String::new()
        } else {
            format!(
                "; {} on adapter {} that takes this multiplex see the same",
                count(consumer_streams.len(), "stream", "streams"),
                list(&consumers)
            )
        };
        match d.change {
            MuxChange::Unchanged => return out,
            MuxChange::UpdateMeta => {
                item.severity = PlanSeverity::Meta;
                item.description = format!(
                    "Updates the descriptive settings of multiplex `{id}`; nothing restarts."
                );
            }
            MuxChange::ReconcileOutputs => {
                let (o, n) = (json(&old), json(&new));
                let (added, changed, removed) = output_changes(&o, &n);
                item.interrupts = !changed.is_empty() || !removed.is_empty();
                item.description = format!(
                    "Reconciles the outputs of multiplex `{id}`: {}. The multiplex and its other \
                     outputs keep running.",
                    output_phrase(&added, &changed, &removed)
                );
            }
            MuxChange::UpdateLive if old == new => {
                // The NIT of another multiplex in the same network changed.
                item.severity = PlanSeverity::Wide;
                item.description = format!(
                    "Multiplex `{id}` gets a new NIT version because another multiplex of its \
                     network changed; nothing is interrupted."
                );
            }
            MuxChange::UpdateLive => {
                let mut parts = Vec::new();
                for s in &d.services {
                    let stream = new
                        .and_then(|m| m.services.iter().find(|x| x.service_id == s.service_id))
                        .or_else(|| {
                            old.and_then(|m| {
                                m.services.iter().find(|x| x.service_id == s.service_id)
                            })
                        })
                        .map(|x| x.stream.clone())
                        .unwrap_or_default();
                    let interrupts =
                        matches!(s.change, ServiceChange::Removed | ServiceChange::Replaced);
                    let what = match s.change {
                        ServiceChange::Added => format!(
                            "Adds service {} (stream `{stream}`) to multiplex `{id}`.",
                            s.service_id
                        ),
                        ServiceChange::Removed => format!(
                            "Removes service {} (stream `{stream}`) from multiplex `{id}`; its \
                             viewers lose it.",
                            s.service_id
                        ),
                        ServiceChange::Replaced => format!(
                            "Replaces service {} (stream `{stream}`) in multiplex `{id}`: only \
                             this service gets a short gap.",
                            s.service_id
                        ),
                        ServiceChange::UpdatedSi => format!(
                            "Updates the SI of service {} in multiplex `{id}` (new table \
                             versions); nothing is interrupted.",
                            s.service_id
                        ),
                    };
                    parts.push(format!(
                        "{} service {}",
                        s.change.as_str().replace('_', " "),
                        s.service_id
                    ));
                    item.interrupts |= interrupts;
                    out.push(PlanItem {
                        kind: PlanItemKind::Service,
                        id: format!("{id}/{}", s.service_id),
                        action: s.change.as_str().to_owned(),
                        severity: if s.change == ServiceChange::UpdatedSi {
                            PlanSeverity::Meta
                        } else {
                            PlanSeverity::Local
                        },
                        description: what,
                        interrupts,
                        affected_streams: Vec::new(),
                        affected_multiplexes: Vec::new(),
                        fields: vec![format!("{prefix}.services[{}]", s.service_id)],
                    });
                }
                if d.outputs_changed {
                    let (o, n) = (json(&old), json(&new));
                    let (added, changed, removed) = output_changes(&o, &n);
                    item.interrupts |= !changed.is_empty() || !removed.is_empty();
                    parts.push(output_phrase(&added, &changed, &removed));
                }
                let only_si = d
                    .services
                    .iter()
                    .all(|s| s.change == ServiceChange::UpdatedSi)
                    && !d.outputs_changed;
                if only_si {
                    item.severity = PlanSeverity::Meta;
                }
                item.description = if parts.is_empty() {
                    format!(
                        "Updates the tables of multiplex `{id}` while it runs (new versions); \
                         nothing is interrupted."
                    )
                } else {
                    format!(
                        "Updates multiplex `{id}` while it runs: {}; the other services keep \
                         running.",
                        parts.join(", ")
                    )
                };
            }
            MuxChange::Restart => {
                let feeds = new.map(Self::mux_feeds).unwrap_or_default();
                item.interrupts = true;
                item.description = format!(
                    "Restarts the multiplexer of `{id}`: all {} in it get a short gap (outputs \
                     and viewers stay connected; the streams feeding it keep running){consumer_text}.",
                    count(feeds.len(), "service", "services")
                );
                if !feeds.is_empty() || !consumers.is_empty() {
                    item.severity = PlanSeverity::Wide;
                }
                item.affected_streams =
                    sorted(feeds.into_iter().chain(consumer_streams.iter().cloned()));
            }
            MuxChange::Added => {
                item.description = format!("Starts the new multiplex `{id}`.");
            }
            MuxChange::Removed => {
                let (consumers, consumer_streams) = Self::mux_consumers(self.before, id);
                item.interrupts = true;
                item.description = format!(
                    "Stops multiplex `{id}` and disconnects its viewers{}.",
                    if consumers.is_empty() {
                        String::new()
                    } else {
                        format!(
                            "; {} on adapter {} lose their input",
                            count(consumer_streams.len(), "stream", "streams"),
                            list(&consumers)
                        )
                    }
                );
                if !consumer_streams.is_empty() {
                    item.severity = PlanSeverity::Wide;
                }
                item.affected_streams = consumer_streams;
            }
        }
        if d.change == MuxChange::UpdateLive && !consumers.is_empty() && item.interrupts {
            item.severity = PlanSeverity::Wide;
            item.affected_streams = sorted(item.affected_streams.drain(..).chain(consumer_streams));
        }
        out.insert(0, item);
        out
    }

    fn adapter_item(&self, id: &str, change: AdapterChange) -> PlanItem {
        let old = enabled_adapter(self.before, id);
        let new = enabled_adapter(self.after, id);
        let prefix = format!("adapters[{id}]");
        let fields = match (old, new) {
            (Some(o), Some(n)) => changed_fields(&prefix, &json(o), &json(n)),
            _ => vec![prefix],
        };
        let mut item = PlanItem {
            kind: PlanItemKind::Adapter,
            id: id.to_owned(),
            action: change.as_str().to_owned(),
            severity: PlanSeverity::Local,
            description: String::new(),
            interrupts: false,
            affected_streams: Vec::new(),
            affected_multiplexes: Vec::new(),
            fields,
        };
        // A new default `descramble` restarts the streams that use it (whatever else changed).
        let descramble_streams = match (old, new) {
            (Some(o), Some(n)) if o.descramble != n.descramble => {
                Self::streams_with_adapter_default(self.after, id)
            }
            _ => Vec::new(),
        };
        let restart_text = if descramble_streams.is_empty() {
            String::new()
        } else {
            format!(
                " Its default descrambling changed: {} that use it restart ({}).",
                count(descramble_streams.len(), "stream", "streams"),
                list(&descramble_streams)
            )
        };
        let on = Self::streams_on_adapter(self.after, id);
        match change {
            AdapterChange::Added => {
                item.description = format!("Starts adapter `{id}`.");
            }
            AdapterChange::Removed => {
                let users = Self::streams_on_adapter(self.before, id);
                item.interrupts = !users.is_empty();
                item.description = if users.is_empty() {
                    format!("Stops adapter `{id}`; no stream uses it.")
                } else {
                    format!(
                        "Stops adapter `{id}`: {} that used it stop with it ({}).",
                        count(users.len(), "stream", "streams"),
                        list(&users)
                    )
                };
                item.affected_streams = users;
            }
            AdapterChange::Live => {
                let ci_changed = old.map(|a| &a.ci) != new.map(|a| &a.ci);
                let ci_users = if ci_changed {
                    Self::streams_on_ci(self.after, id)
                } else {
                    Vec::new()
                };
                if !ci_users.is_empty() {
                    item.interrupts = true;
                    item.description = format!(
                        "Reconfigures the CI module of adapter `{id}` without retuning: \
                         descrambling of {} may pause while the CAM applies it ({}).",
                        count(ci_users.len(), "stream", "streams"),
                        list(&ci_users)
                    );
                    item.affected_streams = ci_users;
                } else if descramble_streams.is_empty() {
                    item.severity = PlanSeverity::Meta;
                    item.description =
                        format!("Updates adapter `{id}` while it runs; nothing is retuned.");
                } else {
                    item.description = format!("Updates adapter `{id}` without retuning.");
                }
            }
            AdapterChange::Retune | AdapterChange::Restart => {
                let verb = if change == AdapterChange::Retune {
                    format!("Retunes adapter `{id}` in place")
                } else {
                    format!("Restarts adapter `{id}` (closes and reopens the device)")
                };
                item.interrupts = !on.is_empty();
                item.description = if on.is_empty() {
                    format!("{verb}; no stream uses it.")
                } else {
                    format!(
                        "{verb}: {} on it lose signal until it locks again ({}); they do not \
                         restart.",
                        count(on.len(), "stream", "streams"),
                        list(&on)
                    )
                };
                item.affected_streams = on;
                if let Some(m) = new.and_then(|a| a.multiplex.clone()) {
                    item.affected_multiplexes = vec![m];
                }
            }
        }
        if !descramble_streams.is_empty() {
            item.interrupts = true;
            item.description.push_str(&restart_text);
            item.affected_streams =
                sorted(item.affected_streams.drain(..).chain(descramble_streams));
        }
        if !item.affected_streams.is_empty() {
            item.severity = PlanSeverity::Wide;
        }
        item
    }

    /// Enabled streams in `after` that also run in `before`.
    fn running_streams(&self) -> Vec<String> {
        sorted(
            self.after
                .streams
                .iter()
                .filter(|s| s.enabled && enabled_stream(self.before, &s.id).is_some())
                .map(|s| s.id.clone()),
        )
    }

    /// Enabled streams whose effective descrambling uses softcam `cam` in `c`.
    fn softcam_users(c: &Config, cam: &str) -> Vec<String> {
        sorted(
            c.streams
                .iter()
                .filter(|s| s.enabled)
                .filter(|s| {
                    s.inputs.iter().filter(|i| i.enabled()).any(|i| {
                        matches!(c.input_descramble(i), Some(Descramble::Cam(d)) if d.cams.iter().any(|x| x == cam))
                    })
                })
                .map(|s| s.id.clone()),
        )
    }

    /// Enabled streams and multiplexes that scramble with CA system `cas` in `c`.
    fn cas_users(c: &Config, cas: &str) -> (Vec<String>, Vec<String>) {
        let uses = |s: &Option<gammity_config::model::Scramble>| {
            s.as_ref()
                .is_some_and(|s| s.cas.iter().any(|x| x.id == cas))
        };
        let streams = sorted(
            c.streams
                .iter()
                .filter(|s| s.enabled && uses(&s.scramble))
                .map(|s| s.id.clone()),
        );
        let muxes = sorted(
            c.multiplexes
                .iter()
                .filter(|m| m.enabled && m.services.iter().any(|s| uses(&s.scramble)))
                .map(|m| m.id.clone()),
        );
        (streams, muxes)
    }

    /// The ids inside `softcam[<id>]` / `cas[<id>]` fields.
    fn entry_ids(fields: &[String], section: &str) -> Vec<String> {
        fields
            .iter()
            .filter_map(|f| {
                f.strip_prefix(section)
                    .and_then(|r| r.strip_prefix('['))
                    .and_then(|r| r.strip_suffix(']'))
                    .map(str::to_owned)
            })
            .collect()
    }

    fn section_item(&self, s: &SectionDiff) -> Option<PlanItem> {
        let mut item = PlanItem {
            kind: PlanItemKind::Section,
            id: s.section.as_str().to_owned(),
            action: s.action.as_str().to_owned(),
            severity: PlanSeverity::Meta,
            description: String::new(),
            interrupts: false,
            affected_streams: Vec::new(),
            affected_multiplexes: Vec::new(),
            fields: s.fields.clone(),
        };
        let fields = s
            .fields
            .iter()
            .map(|f| format!("`{f}`"))
            .collect::<Vec<_>>()
            .join(", ");
        match (s.section, s.action) {
            (Section::Adapters, SectionAction::ReconcileAdapters) => return None,
            (_, SectionAction::ProcessRestartRequired) => {
                item.severity = PlanSeverity::ProcessRestart;
                item.description = format!(
                    "{fields} only take effect after gammity is restarted; until then the running \
                     values stay."
                );
            }
            (_, SectionAction::RestartStreams) => {
                let all = self.running_streams();
                item.severity = PlanSeverity::Global;
                item.interrupts = !all.is_empty();
                item.description = format!(
                    "All {} restart because {fields} changed ({RESTART_GAP} each).",
                    count(all.len(), "stream", "streams")
                );
                item.affected_streams = all;
            }
            (_, SectionAction::RebindListeners) => {
                item.severity = PlanSeverity::Global;
                item.interrupts = true;
                item.description = "The HTTP listeners are rebound: viewers and dashboard users \
                                    on a changed listener are disconnected and must reconnect \
                                    (unchanged listeners keep running)."
                    .to_owned();
            }
            (Section::Auth, SectionAction::Live) => {
                let (o, n) = (&self.before.auth, &self.after.auth);
                let fields = changed_fields("auth", &json(o), &json(n));
                item.fields = fields;
                let wide = o.play != n.play || o.publish != n.publish || o.backends != n.backends;
                if wide {
                    let all = self.running_streams();
                    item.severity = PlanSeverity::Global;
                    item.description = format!(
                        "The default access rules change for all {}: new viewers and senders \
                         are checked against them at once, running sessions at their next \
                         re-check.",
                        count(all.len(), "stream", "streams")
                    );
                    item.affected_streams = all;
                } else {
                    item.description =
                        "Dashboard login settings change; streams are not affected.".to_owned();
                }
            }
            (Section::Softcam, SectionAction::ReconnectCam) => {
                let cams = Self::entry_ids(&s.fields, "softcam");
                let users = sorted(cams.iter().flat_map(|c| {
                    Self::softcam_users(self.after, c)
                        .into_iter()
                        .chain(Self::softcam_users(self.before, c))
                }));
                item.description = if users.is_empty() {
                    format!(
                        "Reconnects softcam {} with the new settings; no stream uses it.",
                        list(&cams)
                    )
                } else {
                    item.interrupts = true;
                    item.severity = PlanSeverity::Wide;
                    format!(
                        "Reconnects softcam {}: descrambling of {} pauses until it is back ({}); \
                         the streams do not restart.",
                        list(&cams),
                        count(users.len(), "stream", "streams"),
                        list(&users)
                    )
                };
                if users.is_empty() {
                    item.severity = PlanSeverity::Local;
                }
                item.affected_streams = users;
            }
            (Section::Cas, SectionAction::ReconnectCas) => {
                let systems = Self::entry_ids(&s.fields, "cas");
                let mut streams = Vec::new();
                let mut muxes = Vec::new();
                for c in &systems {
                    for config in [self.after, self.before] {
                        let (s, m) = Self::cas_users(config, c);
                        streams.extend(s);
                        muxes.extend(m);
                    }
                }
                let (streams, muxes) = (sorted(streams), sorted(muxes));
                if streams.is_empty() && muxes.is_empty() {
                    item.severity = PlanSeverity::Local;
                    item.description = format!(
                        "Sets up the connections of CA system {} again; nothing scrambles with it.",
                        list(&systems)
                    );
                } else {
                    item.severity = PlanSeverity::Wide;
                    let users: Vec<String> = streams.iter().chain(muxes.iter()).cloned().collect();
                    item.description = format!(
                        "Sets up the ECMG and EMMG connections of CA system {} again: the \
                         scrambled services of {} keep running and extend their crypto period \
                         until it is back.",
                        list(&systems),
                        list(&users)
                    );
                }
                item.affected_streams = streams;
                item.affected_multiplexes = muxes;
            }
            (Section::Rtmp, SectionAction::RestartRtmpServer) => {
                // Streams with an RTMP listener input lose their publisher until it
                // reconnects; streams with a listener output lose their players.
                let mut users = Vec::new();
                for config in [self.after, self.before] {
                    for st in config.streams.iter().filter(|st| st.enabled) {
                        let publishers = st.inputs.iter().any(|i| {
                            matches!(i, gammity_config::model::Input::Rtmp(r)
                                if r.mode == gammity_config::model::RtmpMode::Listener)
                                && i.enabled()
                        });
                        let players = st.outputs.iter().any(|o| {
                            matches!(o, gammity_config::model::Output::Rtmp(r)
                                if r.mode == gammity_config::model::RtmpOutputMode::Listener)
                                && o.enabled()
                        });
                        if publishers || players {
                            users.push(st.id.clone());
                        }
                    }
                }
                let users = sorted(users);
                item.interrupts = !users.is_empty();
                item.severity = if users.is_empty() {
                    PlanSeverity::Local
                } else {
                    PlanSeverity::Wide
                };
                item.description = if users.is_empty() {
                    "The RTMP server restarts with the new settings; no stream has an RTMP \
                     listener input or output."
                        .to_owned()
                } else {
                    format!(
                        "The RTMP server restarts with the new settings: the publishers and \
                         players of {} are disconnected and must reconnect (the streams keep \
                         running).",
                        list(&users)
                    )
                };
                item.affected_streams = users;
            }
            (Section::Rtsp, SectionAction::RestartRtspServer) => {
                // Streams with an RTSP output lose their players until they reconnect.
                let mut users = Vec::new();
                for config in [self.after, self.before] {
                    for st in config.streams.iter().filter(|st| st.enabled) {
                        if st.outputs.iter().any(|o| {
                            matches!(o, gammity_config::model::Output::Rtsp(_)) && o.enabled()
                        }) {
                            users.push(st.id.clone());
                        }
                    }
                }
                let users = sorted(users);
                item.interrupts = !users.is_empty();
                item.severity = if users.is_empty() {
                    PlanSeverity::Local
                } else {
                    PlanSeverity::Wide
                };
                item.description = if users.is_empty() {
                    "The RTSP server restarts with the new settings; no stream has an RTSP \
                     output."
                        .to_owned()
                } else {
                    format!(
                        "The RTSP server restarts with the new settings: the players of {} are \
                         disconnected and must reconnect (the streams keep running).",
                        list(&users)
                    )
                };
                item.affected_streams = users;
            }
            (Section::WebRtc, SectionAction::RestartWebRtcServer) => {
                // Streams with a WebRTC output lose their viewers until they reconnect.
                let mut users = Vec::new();
                for config in [self.after, self.before] {
                    for st in config.streams.iter().filter(|st| st.enabled) {
                        if st.outputs.iter().any(|o| {
                            matches!(o, gammity_config::model::Output::WebRtc(_)) && o.enabled()
                        }) {
                            users.push(st.id.clone());
                        }
                    }
                }
                let users = sorted(users);
                item.interrupts = !users.is_empty();
                item.severity = if users.is_empty() {
                    PlanSeverity::Local
                } else {
                    PlanSeverity::Wide
                };
                item.description = if users.is_empty() {
                    "The WebRTC server restarts with the new settings; no stream has a WebRTC \
                     output."
                        .to_owned()
                } else {
                    format!(
                        "The WebRTC server restarts with the new settings: the viewers of {} are \
                         disconnected and must reconnect (the streams keep running).",
                        list(&users)
                    )
                };
                item.affected_streams = users;
            }
            (Section::Settings, SectionAction::Live)
                if s.fields.iter().any(|f| f == "settings.failover.fallback") =>
            {
                // The fallback is an input the runtime appends: the streams whose fallback in
                // force changes restart with it, the others keep running.
                let touched = sorted(
                    gammity_config::fallback::changed(self.before, self.after)
                        .into_iter()
                        .map(|id| gammity_config::inline::owner_id(&id).to_owned())
                        .collect::<BTreeSet<_>>(),
                );
                let others: Vec<String> = s
                    .fields
                    .iter()
                    .filter(|f| *f != "settings.failover.fallback")
                    .map(|f| format!("`{f}`"))
                    .collect();
                let mut text = if touched.is_empty() {
                    "The global fallback changes; no stream uses it (they have a fallback of \
                     their own or opt out), so nothing restarts"
                        .to_owned()
                } else {
                    item.interrupts = true;
                    item.severity = PlanSeverity::Global;
                    format!(
                        "The global fallback changes: {} {} with the new fallback input ({}; \
                         their other inputs and outputs keep running); streams with a fallback \
                         of their own or that opt out are not touched",
                        count(touched.len(), "stream", "streams"),
                        if touched.len() == 1 {
                            "restarts"
                        } else {
                            "restart"
                        },
                        RESTART_GAP
                    )
                };
                if !others.is_empty() {
                    text.push_str(&format!("; {} apply live", others.join(", ")));
                }
                text.push('.');
                item.description = text;
                item.affected_streams = touched;
            }
            (Section::Settings, SectionAction::Live) => {
                item.description = format!("Applies {fields} live; nothing restarts.");
            }
            (Section::Users, _) => {
                item.description = "Dashboard users change; streams are not affected.".to_owned();
            }
            (Section::ApiTokens, _) => {
                item.description = "API tokens change; streams are not affected.".to_owned();
            }
            (Section::Logging, _) => {
                item.description = "Logging changes live; streams are not affected.".to_owned();
            }
            (Section::Epg, _) => {
                item.description = "EPG sources change live; the generated EIT of the streams \
                                    follows without a restart."
                    .to_owned();
            }
            (Section::Monitoring, _) => {
                item.description =
                    "Monitoring exporters change live; streams are not affected.".to_owned();
            }
            (Section::Drm, _) => {
                item.description = format!(
                    "{fields} change: the HLS and DASH outputs that encrypt with them restart \
                     with the new keys (listed with their streams)."
                );
            }
            _ => {
                item.description = format!("Applies {fields} live; nothing restarts.");
            }
        }
        Some(item)
    }
}

/// "stream `a`", "multiplex `m`", ... for the local summary.
/// What a change does to the lowered parts of one stream that is transcoded inline.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Folded {
    /// The largest change of the stream's parts (a part that appears or goes counts as a
    /// restart of the stream, unless the stream itself appears or goes).
    change: StreamChange,
    /// The part whose change is the largest (the stream itself when it is among them).
    representative: String,
    /// The parts that change, with their change.
    changed: Vec<(String, StreamChange)>,
    /// Whether the transcoder worker restarts.
    transcoder: bool,
    /// What happens to each part other than the stream itself, in operator words.
    notes: Vec<String>,
}

/// `before` and `after` lowered, when either is a file config that transcodes inline.
fn lower_pair(
    before: &Config,
    after: &Config,
) -> Option<(std::sync::Arc<Config>, std::sync::Arc<Config>)> {
    let has_inline = |c: &Config| c.streams.iter().any(|s| s.transcode.is_some());
    if !has_inline(before) && !has_inline(after) {
        return None;
    }
    let lower = |c: &Config| gammity_config::inline::lower(&std::sync::Arc::new(c.clone())).config;
    Some((lower(before), lower(after)))
}

/// The lowered parts of the streams that are transcoded inline before or after a change
/// (AD-75). Plans are computed on lowered configs (what the runtime applies), whose parts carry
/// internal ids (`tv~source`, `tv~sd`, transcoder `tv~transcode`); they are folded into one item
/// of the stream. Internal ids are built from validated ids and the fixed separator only, so
/// the parent of an id is exact without the inline map of the effective config.
struct InlinePlan<'a> {
    /// The streams with parts, in the order of the new config, then of the old.
    parents: Vec<String>,
    diff: &'a gammity_config::ConfigDiff,
}

impl<'a> InlinePlan<'a> {
    fn new(before: &Config, after: &Config, diff: &'a gammity_config::ConfigDiff) -> Self {
        let mut parents: Vec<String> = Vec::new();
        let ids = after
            .streams
            .iter()
            .map(|s| s.id.as_str())
            .chain(after.transcoders.iter().map(|t| t.id.as_str()))
            .chain(before.streams.iter().map(|s| s.id.as_str()))
            .chain(before.transcoders.iter().map(|t| t.id.as_str()));
        for id in ids {
            if let Some((parent, _)) = gammity_config::inline::split_part(id)
                && !parents.iter().any(|p| p == parent)
            {
                parents.push(parent.to_owned());
            }
        }
        Self { parents, diff }
    }

    /// The stream with parts that lowered stream `id` belongs to (itself for the primary).
    fn parent_of<'i>(&self, id: &'i str) -> Option<&'i str> {
        let parent = gammity_config::inline::owner_id(id);
        self.parents.iter().any(|p| p == parent).then_some(parent)
    }

    /// `s` without the fields of the transcoders of streams with parts.
    fn without_inline_fields(&self, s: &SectionDiff) -> SectionDiff {
        let mut s = s.clone();
        if s.section == gammity_config::diff::Section::Transcoders {
            s.fields.retain(|f| {
                !self
                    .parents
                    .iter()
                    .any(|p| *f == format!("streams[{p}].transcode"))
            });
        }
        s
    }

    /// The effect on the parts of stream `parent`; `None` when nothing of it changes.
    fn fold(&self, parent: &str) -> Option<Folded> {
        let rank = |c: StreamChange| match c {
            StreamChange::Unchanged => 0,
            StreamChange::UpdateMeta => 1,
            StreamChange::ReconcileOutputs => 2,
            StreamChange::ReconcileInputs | StreamChange::ReconcileProcessing => 3,
            StreamChange::Restart => 4,
            StreamChange::Add | StreamChange::Remove => 5,
        };
        let changed: Vec<(String, StreamChange)> = self
            .diff
            .changed_streams()
            .filter(|d| self.parent_of(&d.id) == Some(parent))
            .map(|d| (d.id.clone(), d.change))
            .collect();
        let field = format!("streams[{parent}].transcode");
        let transcoder = self.diff.sections.iter().any(|s| {
            s.section == gammity_config::diff::Section::Transcoders && s.fields.contains(&field)
        });
        if changed.is_empty() && !transcoder {
            return None;
        }
        // The stream itself appears or goes: that is the change. A part that appears or goes
        // while the stream stays restarts the stream.
        let own = changed.iter().find(|(id, _)| id == parent).map(|(_, c)| *c);
        let (change, representative) = match own {
            Some(c @ (StreamChange::Add | StreamChange::Remove)) => (c, parent.to_owned()),
            _ => {
                let mut best = (StreamChange::Unchanged, parent.to_owned());
                for (id, c) in &changed {
                    let c = match c {
                        StreamChange::Add | StreamChange::Remove => StreamChange::Restart,
                        other => *other,
                    };
                    if rank(c) > rank(best.0) || (rank(c) == rank(best.0) && id == parent) {
                        best = (c, id.clone());
                    }
                }
                best
            }
        };
        let notes = changed
            .iter()
            .filter(|(id, _)| id != parent)
            .map(|(id, c)| {
                let what = match c {
                    StreamChange::UpdateMeta => "updates while it runs",
                    StreamChange::ReconcileOutputs => "reconciles its outputs",
                    StreamChange::ReconcileInputs => "updates its inputs while it runs",
                    StreamChange::ReconcileProcessing => "updates its processing while it runs",
                    StreamChange::Restart => "restarts",
                    StreamChange::Add => "starts",
                    StreamChange::Remove => "stops",
                    StreamChange::Unchanged => "stays",
                };
                format!("{} {what}", Self::label(id))
            })
            .collect();
        Some(Folded {
            change,
            representative,
            changed,
            transcoder,
            notes,
        })
    }

    /// `the source part`, `rendition sd`.
    fn label(id: &str) -> String {
        match gammity_config::inline::split_part(id) {
            Some((_, gammity_config::inline::SOURCE)) => "the source part".to_owned(),
            Some((_, part)) => format!("rendition {part}"),
            None => "the stream".to_owned(),
        }
    }
}

fn target(item: &PlanItem) -> String {
    let kind = match item.kind {
        PlanItemKind::Stream => "stream",
        PlanItemKind::Multiplex => "multiplex",
        PlanItemKind::Service => "service",
        PlanItemKind::Adapter => "adapter",
        PlanItemKind::Section => "section",
    };
    format!("{kind} `{}`", item.id)
}

fn summary(items: &[PlanItem], before: &Config) -> String {
    let Some(top) = items.first() else {
        return "Nothing changes.".to_owned();
    };
    match top.severity {
        PlanSeverity::None => "Nothing changes.".to_owned(),
        PlanSeverity::Meta => {
            "Nothing restarts or reconnects: the changes apply while everything runs.".to_owned()
        }
        PlanSeverity::Local => {
            let mut local: Vec<&PlanItem> = items
                .iter()
                .filter(|i| i.severity == PlanSeverity::Local && i.kind != PlanItemKind::Service)
                .collect();
            if local.is_empty() {
                local = items
                    .iter()
                    .filter(|i| i.severity == PlanSeverity::Local)
                    .collect();
            }
            let targets: Vec<String> = local.iter().map(|i| target(i)).collect();
            let touched: BTreeSet<&str> = items
                .iter()
                .filter(|i| i.kind == PlanItemKind::Stream)
                .map(|i| i.id.as_str())
                .collect();
            let others = before
                .streams
                .iter()
                .filter(|s| s.enabled && !touched.contains(s.id.as_str()))
                .count();
            let interrupted = local.iter().any(|i| i.interrupts);
            let shown = match targets.len() {
                0 => "the edited entities".to_owned(),
                1 => targets[0].clone(),
                2 => format!("{} and {}", targets[0], targets[1]),
                n => format!("{}, {} and {} more", targets[0], targets[1], n - 2),
            };
            let restarts = local.iter().all(|i| i.action == "restart");
            let stops = local
                .iter()
                .all(|i| i.kind == PlanItemKind::Stream && i.action == "remove");
            let verb = match (targets.len() == 1, interrupted) {
                (true, true) if stops => "is stopped",
                (false, true) if stops => "are stopped",
                (true, true) if restarts => "restarts",
                (false, true) if restarts => "restart",
                (true, true) => "is briefly interrupted",
                (false, true) => "are briefly interrupted",
                (true, false) => "changes, without interruption",
                (false, false) => "change, without interruption",
            };
            if others == 0 {
                format!("Only {shown} {verb}.")
            } else {
                format!(
                    "Only {shown} {verb}; the other {} keep{} running.",
                    count(others, "stream", "streams"),
                    if others == 1 { "s" } else { "" }
                )
            }
        }
        PlanSeverity::Wide => {
            let mut affected: Vec<String> = Vec::new();
            for i in items.iter().filter(|i| i.severity == PlanSeverity::Wide) {
                affected.extend(i.affected_streams.iter().cloned());
                affected.extend(i.affected_multiplexes.iter().cloned());
                if i.affected_streams.is_empty() && i.affected_multiplexes.is_empty() {
                    affected.push(i.id.clone());
                }
            }
            let affected = sorted(affected);
            format!(
                "This change reaches beyond what you edited: {} {} touched ({}).",
                count(affected.len(), "other channel", "other channels"),
                if affected.len() == 1 { "is" } else { "are" },
                list(&affected)
            )
        }
        PlanSeverity::Global => top.description.clone(),
        PlanSeverity::ProcessRestart => {
            match items.iter().find(|i| {
                i.severity < PlanSeverity::ProcessRestart && i.severity >= PlanSeverity::Wide
            }) {
                Some(next) => format!(
                    "{} Also: {}",
                    next.description.trim_end_matches('.').to_owned() + ".",
                    top.description
                ),
                None => top.description.clone(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use serde_json::json;

    fn config(v: &Value) -> Config {
        gammity_config::parse_str(&v.to_string()).expect("config parses")
    }

    fn plan_of(before: &Value, after: &Value) -> ChangePlan {
        let valid = ValidationResult {
            valid: true,
            problems: Vec::new(),
            warnings: Vec::new(),
        };
        build(&config(before), &config(after), &Revision::of(b"x"), valid)
    }

    fn file_stream(id: &str) -> Value {
        json!({
            "id": id,
            "inputs": [{ "type": "file", "id": "f", "path": "/x.ts" }],
            "outputs": [{ "type": "udp", "id": "u", "address": "127.0.0.1", "port": 5000 }]
        })
    }

    fn dvb_stream(id: &str, adapter: &str, pnr: u16) -> Value {
        json!({
            "id": id,
            "inputs": [{ "type": "dvb", "id": "sat", "adapter": adapter, "pnr": pnr }],
            "outputs": [{ "type": "http_ts", "id": "h" }]
        })
    }

    fn adapter(id: &str, frequency: u32) -> Value {
        json!({
            "id": id, "adapter": 0,
            "tune": { "system": "dvbs2", "frequency_mhz": frequency, "polarization": "v",
                      "symbol_rate": 27500 }
        })
    }

    #[allow(clippy::needless_pass_by_value)]
    fn base(streams: Vec<Value>) -> Value {
        json!({ "version": 1, "streams": streams })
    }

    fn with(mut c: Value, key: &str, value: Value) -> Value {
        c[key] = value;
        c
    }

    fn item<'a>(plan: &'a ChangePlan, kind: PlanItemKind, id: &str) -> &'a PlanItem {
        plan.items
            .iter()
            .find(|i| i.kind == kind && i.id == id)
            .unwrap_or_else(|| panic!("no {kind:?} item {id}: {plan:#?}"))
    }

    fn transcoded(sd_kbps: u32) -> Value {
        let mut s = file_stream("tv");
        s["transcode"] = json!({ "renditions": [
            { "id": "hd", "video": { "codec": "h264", "height": 720, "bitrate_kbps": 2000 } },
            { "id": "sd", "video": { "codec": "h264", "height": 360, "bitrate_kbps": sd_kbps } }
        ] });
        s
    }

    #[test]
    fn a_fallback_or_backup_input_restarts_nothing_unless_it_is_on_air() {
        let valid = || ValidationResult {
            valid: true,
            problems: Vec::new(),
            warnings: Vec::new(),
        };
        let before = base(vec![file_stream("npo1")]);
        let mut with_fallback = file_stream("npo1");
        with_fallback["backup"] = json!({ "fallback": { "image": { "path": "/slate.png" } } });
        let after = base(vec![with_fallback]);
        let p = plan_of(&before, &after);
        let i = item(&p, PlanItemKind::Stream, "npo1");
        assert_eq!(i.action, "reconcile_inputs", "{p:#?}");
        assert!(!i.interrupts, "{p:#?}");
        assert!(
            i.description.contains("adds `fallback`"),
            "{}",
            i.description
        );
        // With the running stream on its first input: still no restart.
        let on_f = |_: &str| Some("f".to_owned());
        let p = build_live(
            &config(&before),
            &config(&after),
            &Revision::of(b"x"),
            valid(),
            &on_f,
        );
        assert!(!item(&p, PlanItemKind::Stream, "npo1").interrupts);
        // A backup input added, and the input on air changed: that one restarts.
        let mut changed = file_stream("npo1");
        changed["inputs"] = json!([
            { "type": "file", "id": "f", "path": "/y.ts" },
            { "type": "file", "id": "b", "path": "/b.ts" }
        ]);
        let p = build_live(
            &config(&before),
            &config(&base(vec![changed.clone()])),
            &Revision::of(b"x"),
            valid(),
            &on_f,
        );
        let i = item(&p, PlanItemKind::Stream, "npo1");
        assert_eq!(i.action, "restart", "{p:#?}");
        assert!(i.interrupts);
        // ... unless the backup is on air at the moment.
        let on_b = |_: &str| Some("b".to_owned());
        let p = build_live(
            &config(&base(vec![changed.clone()])),
            &config(&base(vec![file_stream("npo1")])),
            &Revision::of(b"x"),
            valid(),
            &on_b,
        );
        assert_eq!(item(&p, PlanItemKind::Stream, "npo1").action, "restart");
        let p = build_live(
            &config(&base(vec![changed])),
            &config(&before),
            &Revision::of(b"x"),
            valid(),
            &on_f,
        );
        let i = item(&p, PlanItemKind::Stream, "npo1");
        assert_eq!(i.action, "restart", "f changed back while on air: {p:#?}");
    }

    #[test]
    fn inline_streams_are_planned_as_their_parts_and_reported_as_one_stream() {
        let ids = |p: &ChangePlan| p.items.iter().map(|i| i.id.clone()).collect::<Vec<_>>();
        // Only the transcoding changes: the worker restarts, nothing else.
        let p = plan_of(&base(vec![transcoded(800)]), &base(vec![transcoded(900)]));
        let i = item(&p, PlanItemKind::Stream, "tv");
        assert_eq!(i.action, "restart_transcoder", "{p:#?}");
        assert!(i.interrupts);
        assert_eq!(i.fields, ["streams[tv].transcode"]);
        assert_eq!(ids(&p), ["tv"], "{p:#?}");
        // An input changes: the source part restarts, told of the stream.
        let mut moved = transcoded(800);
        moved["inputs"][0]["path"] = json!("/y.ts");
        let p = plan_of(&base(vec![transcoded(800)]), &base(vec![moved]));
        let i = item(&p, PlanItemKind::Stream, "tv");
        assert_eq!(i.action, "restart", "{p:#?}");
        assert!(
            i.description.contains("the source part restarts"),
            "{}",
            i.description
        );
        assert!(
            i.fields.iter().all(|f| f.starts_with("streams[tv]")),
            "{:?}",
            i.fields
        );
        assert!(p.items.iter().all(|i| !i.id.contains('~')), "{p:#?}");
        assert!(!i.description.contains('~'), "{}", i.description);
        // Switching transcoding on restarts the stream once; the parts start.
        let p = plan_of(&base(vec![file_stream("tv")]), &base(vec![transcoded(800)]));
        let i = item(&p, PlanItemKind::Stream, "tv");
        assert_eq!(i.action, "restart", "{p:#?}");
        assert!(
            i.description.contains("the source part starts"),
            "{}",
            i.description
        );
        assert!(
            i.description.contains("rendition sd starts"),
            "{}",
            i.description
        );
        assert_eq!(ids(&p), ["tv"], "{p:#?}");
        // And off again: the parts stop.
        let p = plan_of(&base(vec![transcoded(800)]), &base(vec![file_stream("tv")]));
        let i = item(&p, PlanItemKind::Stream, "tv");
        assert_eq!(i.action, "restart", "{p:#?}");
        assert!(
            i.description.contains("rendition sd stops"),
            "{}",
            i.description
        );
        // A new transcoded stream starts as one stream.
        let p = plan_of(&base(vec![]), &base(vec![transcoded(800)]));
        assert_eq!(item(&p, PlanItemKind::Stream, "tv").action, "add", "{p:#?}");
        assert_eq!(ids(&p), ["tv"], "{p:#?}");
    }

    #[test]
    fn a_no_op_is_none() {
        let c = base(vec![file_stream("a"), file_stream("b")]);
        let plan = plan_of(&c, &c);
        assert_eq!(plan.severity, PlanSeverity::None);
        assert!(plan.items.is_empty());
        assert_eq!(plan.summary, "Nothing changes.");
    }

    #[test]
    fn stream_changes_are_meta_or_local() {
        let before = base(vec![file_stream("a"), file_stream("b"), file_stream("c")]);

        let mut renamed = file_stream("a");
        renamed["name"] = json!("A");
        let plan = plan_of(
            &before,
            &base(vec![renamed, file_stream("b"), file_stream("c")]),
        );
        assert_eq!(plan.severity, PlanSeverity::Meta);
        assert_eq!(plan.items[0].action, "update_meta");
        assert_eq!(plan.items[0].fields, vec!["streams[a].name"]);
        assert!(!plan.items[0].interrupts);

        // Quality monitoring settings only restart the monitor.
        let mut monitored = file_stream("a");
        monitored["quality"] = json!({ "enabled": true, "video": "full" });
        let plan = plan_of(
            &before,
            &base(vec![monitored, file_stream("b"), file_stream("c")]),
        );
        assert_eq!(plan.severity, PlanSeverity::Meta);
        assert_eq!(plan.items[0].action, "update_meta");
        assert_eq!(plan.items[0].fields, vec!["streams[a].quality"]);
        assert!(!plan.items[0].interrupts);
        assert!(
            plan.items[0].description.contains("quality monitor"),
            "{}",
            plan.items[0].description
        );
        let global = with(
            before.clone(),
            "settings",
            json!({ "quality": { "enabled": true } }),
        );
        let plan = plan_of(&before, &global);
        assert_eq!(plan.severity, PlanSeverity::Meta);
        assert_eq!(plan.items[0].fields, vec!["settings.quality"]);
        assert!(!plan.items[0].interrupts);

        // New processing: the running stream swaps its pipeline, nothing restarts.
        let mut processed = file_stream("a");
        processed["processing"] = json!({ "drop_pids": [256] });
        let plan = plan_of(
            &before,
            &base(vec![processed, file_stream("b"), file_stream("c")]),
        );
        assert_eq!(plan.severity, PlanSeverity::Local);
        let a = item(&plan, PlanItemKind::Stream, "a");
        assert_eq!(a.action, "reconcile_processing");
        assert!(!a.interrupts);
        assert!(
            a.description
                .starts_with("Updates the processing of stream `a` while it runs"),
            "{}",
            a.description
        );

        // Its only input changes: it restarts.
        let mut restarted = file_stream("a");
        restarted["inputs"][0]["path"] = json!("/y.ts");
        let plan = plan_of(
            &before,
            &base(vec![restarted, file_stream("b"), file_stream("c")]),
        );
        assert_eq!(plan.severity, PlanSeverity::Local);
        assert_eq!(plan.items.len(), 1);
        let a = item(&plan, PlanItemKind::Stream, "a");
        assert_eq!(a.action, "restart");
        assert!(a.interrupts);
        assert!(a.affected_streams.is_empty());
        assert_eq!(a.fields, vec!["streams[a].inputs[f]"]);
        assert_eq!(
            plan.summary,
            "Only stream `a` restarts; the other 2 streams keep running."
        );

        // Disabling a stream stops it: the summary says so, not "briefly interrupted".
        let mut disabled = file_stream("a");
        disabled["enabled"] = json!(false);
        let plan = plan_of(
            &before,
            &base(vec![disabled, file_stream("b"), file_stream("c")]),
        );
        assert_eq!(plan.severity, PlanSeverity::Local);
        assert_eq!(item(&plan, PlanItemKind::Stream, "a").action, "remove");
        assert_eq!(
            plan.summary,
            "Only stream `a` is stopped; the other 2 streams keep running."
        );

        // An added output does not interrupt; a changed one does.
        let mut more = file_stream("a");
        more["outputs"]
            .as_array_mut()
            .unwrap()
            .push(json!({ "type": "http_ts", "id": "h" }));
        let plan = plan_of(
            &before,
            &base(vec![more, file_stream("b"), file_stream("c")]),
        );
        let a = item(&plan, PlanItemKind::Stream, "a");
        assert_eq!(a.action, "reconcile_outputs");
        assert!(!a.interrupts);
        assert_eq!(a.fields, vec!["streams[a].outputs[h]"]);
        let mut moved = file_stream("a");
        moved["outputs"][0]["port"] = json!(5001);
        let plan = plan_of(
            &before,
            &base(vec![moved, file_stream("b"), file_stream("c")]),
        );
        let a = item(&plan, PlanItemKind::Stream, "a");
        assert_eq!(a.severity, PlanSeverity::Local);
        assert!(a.interrupts);
        assert!(a.description.contains("`u`"), "{}", a.description);

        let plan = plan_of(
            &before,
            &base(vec![
                file_stream("a"),
                file_stream("b"),
                file_stream("c"),
                file_stream("d"),
            ]),
        );
        assert_eq!(item(&plan, PlanItemKind::Stream, "d").action, "add");
        assert_eq!(plan.severity, PlanSeverity::Local);
    }

    #[test]
    fn a_dvr_change_only_touches_the_recorder() {
        let before = base(vec![file_stream("a"), file_stream("b")]);
        let with_dvr = |dvr: Value| {
            let mut a = file_stream("a");
            a["dvr"] = dvr;
            base(vec![a, file_stream("b")])
        };
        let started = with_dvr(json!({ "retention_h": 24 }));
        let plan = plan_of(&before, &started);
        let a = item(&plan, PlanItemKind::Stream, "a");
        assert_eq!(a.action, "reconcile_outputs");
        assert!(!a.interrupts, "viewers are not affected");
        assert_eq!(a.fields, vec!["streams[a].dvr"]);
        assert!(
            a.description.contains("starts the DVR recorder"),
            "{}",
            a.description
        );
        let longer = with_dvr(json!({ "retention_h": 48 }));
        let a = item(&plan_of(&started, &longer), PlanItemKind::Stream, "a").clone();
        assert!(
            a.description.contains("restarts the DVR recorder"),
            "{}",
            a.description
        );
        assert!(!a.interrupts);
        let off = with_dvr(json!({ "enabled": false, "retention_h": 48 }));
        let a = item(&plan_of(&longer, &off), PlanItemKind::Stream, "a").clone();
        assert!(
            a.description.contains("stops the DVR recorder"),
            "{}",
            a.description
        );
        assert!(!a.description.contains("reorders"));
    }

    #[test]
    fn global_sections() {
        let before = base(vec![file_stream("a"), file_stream("b")]);
        let hash = "$argon2id$v=19$m=8,t=1,p=1$c2FsdHNhbHQ$aGFzaA";
        let cases = [
            (
                "settings",
                json!({ "threads": 2 }),
                PlanSeverity::ProcessRestart,
                "process_restart_required",
            ),
            (
                "settings",
                json!({ "source_bus_chunks": 1024 }),
                PlanSeverity::ProcessRestart,
                "process_restart_required",
            ),
            (
                "settings",
                json!({ "flush_ms": 20 }),
                PlanSeverity::Global,
                "restart_streams",
            ),
            (
                "settings",
                json!({ "failover": { "down_after_s": 2 } }),
                PlanSeverity::Meta,
                "live",
            ),
            (
                "settings",
                json!({ "udp_flush_ms": 5 }),
                PlanSeverity::Meta,
                "live",
            ),
            (
                "http",
                json!({ "listeners": [{ "bind": "127.0.0.1:8001" }] }),
                PlanSeverity::Global,
                "rebind_listeners",
            ),
            (
                "auth",
                json!({ "session_ttl_s": 60 }),
                PlanSeverity::Meta,
                "live",
            ),
            (
                "auth",
                json!({ "play": { "allow": ["10.0.0.0/8", "192.0.2.1-192.0.2.9"] } }),
                PlanSeverity::Global,
                "live",
            ),
            (
                "logging",
                json!({ "level": "debug" }),
                PlanSeverity::Meta,
                "live",
            ),
            (
                "users",
                json!([{ "name": "ann", "role": "admin", "password_hash": hash }]),
                PlanSeverity::Meta,
                "live",
            ),
        ];
        for (key, value, severity, action) in cases {
            let after = with(before.clone(), key, value.clone());
            let plan = plan_of(&before, &after);
            assert_eq!(plan.severity, severity, "{key} {value}: {plan:#?}");
            let section = item(&plan, PlanItemKind::Section, key);
            assert_eq!(section.action, action, "{key} {value}");
            assert_eq!(section.severity, severity);
            assert!(!section.description.is_empty());
        }

        let plan = plan_of(
            &before,
            &with(before.clone(), "settings", json!({ "flush_ms": 20 })),
        );
        let s = item(&plan, PlanItemKind::Section, "settings");
        assert_eq!(s.affected_streams, vec!["a", "b"]);
        assert!(s.interrupts);
        assert_eq!(s.fields, vec!["settings.flush_ms"]);
        assert!(
            plan.summary
                .starts_with("All 2 streams restart because `settings.flush_ms` changed"),
            "{}",
            plan.summary
        );
        // The streams restarted by flush_ms have no items of their own.
        assert_eq!(plan.items.len(), 1);

        let plan = plan_of(
            &before,
            &with(before.clone(), "settings", json!({ "threads": 2 })),
        );
        assert!(
            plan.summary.contains("`settings.threads`"),
            "{}",
            plan.summary
        );
        assert!(plan.summary.contains("restarted"), "{}", plan.summary);
    }

    #[test]
    fn a_global_fallback_lists_the_streams_it_restarts() {
        let mut opted_out = file_stream("c");
        opted_out["backup"] = json!({ "fallback": "none" });
        let before = base(vec![file_stream("a"), file_stream("b"), opted_out]);
        let after = with(
            before.clone(),
            "settings",
            json!({ "failover": { "fallback": { "image": { "path": "/srv/slate.png" } } } }),
        );
        let plan = plan_of(&before, &after);
        let s = item(&plan, PlanItemKind::Section, "settings");
        assert_eq!(s.affected_streams, vec!["a", "b"]);
        assert!(s.interrupts);
        assert_eq!(s.fields, vec!["settings.failover.fallback"]);
        assert!(
            s.description.contains("2 streams restart"),
            "{}",
            s.description
        );
        // The restarted streams have no items of their own.
        assert_eq!(plan.items.len(), 1, "{plan:#?}");
    }

    #[test]
    fn adapters_list_the_streams_on_them() {
        let streams = vec![
            dvb_stream("s1", "a1", 101),
            dvb_stream("s2", "a1", 102),
            dvb_stream("t1", "a2", 201),
            file_stream("f"),
        ];
        let adapters = |a1: Value, a2: Value, spare: Value| {
            with(base(streams.clone()), "adapters", json!([a1, a2, spare]))
        };
        let before = adapters(
            adapter("a1", 11778),
            adapter("a2", 12000),
            adapter("spare", 10700),
        );

        // Retune: every stream on the adapter, nothing else.
        let after = adapters(
            adapter("a1", 11954),
            adapter("a2", 12000),
            adapter("spare", 10700),
        );
        let plan = plan_of(&before, &after);
        assert_eq!(plan.severity, PlanSeverity::Wide);
        let a = item(&plan, PlanItemKind::Adapter, "a1");
        assert_eq!(a.action, "retune");
        assert_eq!(a.affected_streams, vec!["s1", "s2"]);
        assert!(a.interrupts);
        assert!(a.description.contains("2 streams"), "{}", a.description);
        assert!(plan.summary.contains("`s1` and `s2`"), "{}", plan.summary);
        // No stream item and no adapters section item.
        assert_eq!(plan.items.len(), 1, "{plan:#?}");

        // Restart (another device number) of an adapter nobody uses: local.
        let mut moved = adapter("spare", 10700);
        moved["adapter"] = json!(3);
        let plan = plan_of(
            &before,
            &adapters(adapter("a1", 11778), adapter("a2", 12000), moved),
        );
        let a = item(&plan, PlanItemKind::Adapter, "spare");
        assert_eq!(a.action, "restart");
        assert_eq!(a.severity, PlanSeverity::Local);
        assert!(!a.interrupts);

        // A new name: meta.
        let mut named = adapter("a2", 12000);
        named["name"] = json!("Astra");
        let plan = plan_of(
            &before,
            &adapters(adapter("a1", 11778), named, adapter("spare", 10700)),
        );
        assert_eq!(plan.severity, PlanSeverity::Meta);
        assert_eq!(item(&plan, PlanItemKind::Adapter, "a2").action, "live");

        // A new default descrambling restarts the streams that use it.
        let mut biss = adapter("a2", 12000);
        biss["descramble"] = json!({ "type": "biss", "key": "1122330044556600" });
        let plan = plan_of(
            &before,
            &adapters(adapter("a1", 11778), biss, adapter("spare", 10700)),
        );
        assert_eq!(plan.severity, PlanSeverity::Wide);
        let a = item(&plan, PlanItemKind::Adapter, "a2");
        assert_eq!(a.affected_streams, vec!["t1"]);
        assert!(a.interrupts);
        assert!(
            !plan.items.iter().any(|i| i.kind == PlanItemKind::Stream),
            "{plan:#?}"
        );

        // Removing an adapter together with its streams.
        let after = with(
            base(vec![
                dvb_stream("s1", "a1", 101),
                dvb_stream("s2", "a1", 102),
                file_stream("f"),
            ]),
            "adapters",
            json!([adapter("a1", 11778), adapter("spare", 10700)]),
        );
        let plan = plan_of(&before, &after);
        let a = item(&plan, PlanItemKind::Adapter, "a2");
        assert_eq!(a.action, "removed");
        assert_eq!(a.affected_streams, vec!["t1"]);
        assert_eq!(item(&plan, PlanItemKind::Stream, "t1").action, "remove");
    }

    fn mux(services: &Value, bitrate: u32) -> Value {
        json!({
            "id": "m", "tsid": 1, "onid": 2, "network_id": 2, "network_name": "Net",
            "bitrate_kbps": bitrate, "services": services,
            "outputs": [{ "type": "udp", "id": "u", "address": "127.0.0.1", "port": 6000 }]
        })
    }

    #[test]
    fn multiplexes_and_their_services() {
        let streams = || vec![file_stream("a"), file_stream("b"), file_stream("c")];
        let muxed = |streams: Vec<Value>, services: &Value, bitrate: u32| {
            with(
                base(streams),
                "multiplexes",
                json!([mux(services, bitrate)]),
            )
        };
        let services = json!([
            { "stream": "a", "service_id": 101 },
            { "stream": "b", "service_id": 102 }
        ]);
        let before = muxed(streams(), &services, 15000);

        // A new bitrate restarts the multiplexer: all its services get a gap.
        let plan = plan_of(&before, &muxed(streams(), &services, 20000));
        assert_eq!(plan.severity, PlanSeverity::Wide);
        let m = item(&plan, PlanItemKind::Multiplex, "m");
        assert_eq!(m.action, "restart");
        assert_eq!(m.affected_streams, vec!["a", "b"]);
        assert!(m.interrupts);
        assert!(m.description.contains("2 services"), "{}", m.description);

        // Replacing one service (another stream) only touches that service.
        let replaced = json!([
            { "stream": "a", "service_id": 101 },
            { "stream": "c", "service_id": 102 }
        ]);
        let plan = plan_of(&before, &muxed(streams(), &replaced, 15000));
        assert_eq!(plan.severity, PlanSeverity::Local);
        let m = item(&plan, PlanItemKind::Multiplex, "m");
        assert_eq!(m.action, "update_live");
        assert!(m.interrupts);
        let s = item(&plan, PlanItemKind::Service, "m/102");
        assert_eq!(s.action, "replaced");
        assert!(s.interrupts);
        assert_eq!(s.fields, vec!["multiplexes[m].services[102]"]);

        // An SI-only change (a service name) interrupts nothing.
        let renamed = json!([
            { "stream": "a", "service_id": 101, "name": "A" },
            { "stream": "b", "service_id": 102 }
        ]);
        let plan = plan_of(&before, &muxed(streams(), &renamed, 15000));
        assert_eq!(plan.severity, PlanSeverity::Meta);
        assert_eq!(
            item(&plan, PlanItemKind::Service, "m/101").action,
            "updated_si"
        );

        // A restart of a stream that feeds the multiplex reaches it.
        let mut a = file_stream("a");
        a["inputs"][0]["path"] = json!("/y.ts");
        let plan = plan_of(
            &before,
            &muxed(
                vec![a, file_stream("b"), file_stream("c")],
                &services,
                15000,
            ),
        );
        assert_eq!(plan.severity, PlanSeverity::Wide);
        let s = item(&plan, PlanItemKind::Stream, "a");
        assert_eq!(s.affected_multiplexes, vec!["m"]);
        assert!(plan.summary.contains("`m`"), "{}", plan.summary);

        // Disabling a stream the multiplex uses.
        let mut off = file_stream("b");
        off["enabled"] = json!(false);
        let plan = plan_of(
            &before,
            &muxed(
                vec![file_stream("a"), off, file_stream("c")],
                &services,
                15000,
            ),
        );
        let s = item(&plan, PlanItemKind::Stream, "b");
        assert_eq!(s.action, "remove");
        assert_eq!(s.severity, PlanSeverity::Wide);
        assert_eq!(s.affected_multiplexes, vec!["m"]);
        assert!(s.description.starts_with("Disables"), "{}", s.description);

        // A stream nobody depends on stays local when deleted.
        let plan = plan_of(
            &before,
            &muxed(vec![file_stream("a"), file_stream("b")], &services, 15000),
        );
        let s = item(&plan, PlanItemKind::Stream, "c");
        assert_eq!(s.severity, PlanSeverity::Local);
        assert!(s.description.starts_with("Deletes"), "{}", s.description);
    }

    #[test]
    fn streams_reading_a_stream_depend_on_it() {
        let reader = json!({
            "id": "r",
            "inputs": [{ "type": "stream", "id": "s", "stream": "a" }],
            "outputs": [{ "type": "http_ts", "id": "h" }]
        });
        let before = base(vec![file_stream("a"), reader.clone()]);
        let mut a = file_stream("a");
        a["inputs"][0]["path"] = json!("/y.ts");
        let plan = plan_of(&before, &base(vec![a, reader.clone()]));
        let s = item(&plan, PlanItemKind::Stream, "a");
        assert_eq!(s.severity, PlanSeverity::Wide);
        assert_eq!(s.affected_streams, vec!["r"]);
        let plan = plan_of(&before, &base(vec![reader]));
        let s = item(&plan, PlanItemKind::Stream, "a");
        assert_eq!(s.action, "remove");
        assert_eq!(s.affected_streams, vec!["r"]);
        assert_eq!(plan.severity, PlanSeverity::Wide);
    }

    #[test]
    fn softcam_and_cas_list_their_users() {
        let cam = |port: u16| {
            json!([{ "id": "cam1", "type": "newcamd", "host": "127.0.0.1", "port": port,
                     "user": "u", "password": "p-for-tests",
                     "des_key": "0102030405060708091011121314" }])
        };
        let rx = json!({
            "id": "rx",
            "inputs": [{ "type": "udp", "id": "u", "address": "127.0.0.1", "port": 7000,
                         "descramble": { "type": "cam", "cams": ["cam1"] } }],
            "outputs": [{ "type": "http_ts", "id": "h" }]
        });
        let before = with(
            base(vec![rx.clone(), file_stream("a")]),
            "softcam",
            cam(1000),
        );
        let after = with(base(vec![rx, file_stream("a")]), "softcam", cam(1001));
        let plan = plan_of(&before, &after);
        assert_eq!(plan.severity, PlanSeverity::Wide);
        let s = item(&plan, PlanItemKind::Section, "softcam");
        assert_eq!(s.action, "reconnect_cam");
        assert_eq!(s.affected_streams, vec!["rx"]);
        assert!(s.interrupts);
        // Nobody uses it: local.
        let before = with(base(vec![file_stream("a")]), "softcam", cam(1000));
        let after = with(base(vec![file_stream("a")]), "softcam", cam(1001));
        assert_eq!(plan_of(&before, &after).severity, PlanSeverity::Local);

        let cas = |port: u16| {
            json!([{ "id": "cas1", "super_cas_id": "7F010000",
                     "ecmg": { "host": "127.0.0.1", "port": port, "channel_id": 1 } }])
        };
        let mut scrambled = file_stream("s");
        scrambled["scramble"] = json!({ "cas": [{ "id": "cas1" }] });
        let before = with(
            base(vec![scrambled.clone(), file_stream("a")]),
            "cas",
            cas(4000),
        );
        let after = with(base(vec![scrambled, file_stream("a")]), "cas", cas(4001));
        let plan = plan_of(&before, &after);
        assert_eq!(plan.severity, PlanSeverity::Wide);
        let c = item(&plan, PlanItemKind::Section, "cas");
        assert_eq!(c.action, "reconnect_cas");
        assert_eq!(c.affected_streams, vec!["s"]);
        assert!(
            !c.interrupts,
            "scrambled services extend their crypto period"
        );
    }

    #[test]
    fn the_top_severity_is_the_largest_and_items_are_sorted() {
        let before = base(vec![file_stream("a"), file_stream("b")]);
        let mut renamed = file_stream("b");
        renamed["name"] = json!("B");
        let after = with(
            base(vec![file_stream("a"), renamed]),
            "settings",
            json!({ "threads": 4, "flush_ms": 20 }),
        );
        let plan = plan_of(&before, &after);
        assert_eq!(plan.severity, PlanSeverity::ProcessRestart);
        let severities: Vec<PlanSeverity> = plan.items.iter().map(|i| i.severity).collect();
        let mut sorted = severities.clone();
        sorted.sort_by(|a, b| b.cmp(a));
        assert_eq!(severities, sorted);
        // The summary names the global restart and the process restart.
        assert!(
            plan.summary.contains("All 2 streams restart"),
            "{}",
            plan.summary
        );
        assert!(
            plan.summary.contains("`settings.threads`"),
            "{}",
            plan.summary
        );
    }

    #[test]
    fn a_rename_is_one_item_and_finds_every_reference() {
        let mut renamed = file_stream("news");
        renamed["outputs"]
            .as_array_mut()
            .unwrap()
            .push(json!({ "type": "hls", "id": "hls" }));
        let mut a_with_hls = file_stream("a");
        a_with_hls["outputs"] = renamed["outputs"].clone();
        let before = base(vec![a_with_hls, file_stream("b")]);
        let after = base(vec![renamed, file_stream("b")]);
        let valid = ValidationResult {
            valid: true,
            problems: Vec::new(),
            warnings: Vec::new(),
        };
        let plan = build_renamed(
            &config(&before),
            &config(&after),
            &Revision::of(b"x"),
            valid,
            Some(("a", "news")),
        );
        assert_eq!(plan.items.len(), 1, "{plan:#?}");
        let item = &plan.items[0];
        assert_eq!(item.action, "rename");
        assert_eq!(item.severity, PlanSeverity::Local, "nobody refers to it");
        assert!(
            item.description.contains("`/hls/a` becomes `/hls/news`"),
            "{}",
            item.description
        );
        assert!(item.description.contains("tvg-id"), "{}", item.description);
        assert_eq!(plan.severity, PlanSeverity::Local);

        // Every kind of reference, found and changed.
        let mut c = json!({
            "streams": [
                { "id": "r", "inputs": [{ "type": "stream", "id": "s", "stream": "a" }] }
            ],
            "multiplexes": [{ "id": "m", "services": [{ "stream": "a", "service_id": 7 }] }],
            "epg": { "sources": [{ "id": "e", "type": "eit", "stream": "a" }] },
            "auth": {
                "backends": [{
                    "type": "static", "id": "st",
                    "tokens": [{ "token": "t", "streams": ["a"] }],
                    "users": [{ "name": "u", "streams": ["c", "a"] }]
                }]
            }
        });
        let found = stream_references(&mut c, "a", Some("news"));
        assert_eq!(
            found,
            vec![
                "streams[r].inputs[s].stream",
                "multiplexes[m].services[7].stream",
                "epg.sources[e].stream",
                "auth.backends[st].tokens[0].streams[0]",
                "auth.backends[st].users[0].streams[1]",
            ]
        );
        assert!(!c.to_string().contains("\"a\""), "{c}");
        assert!(stream_references(&mut c, "a", None).is_empty());
    }
}
