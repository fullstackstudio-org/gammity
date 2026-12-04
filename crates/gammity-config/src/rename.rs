//! Renaming an id: the entry itself and every reference to it, in one pure step.
//!
//! The ids of streams, adapters, softcams and the like are referenced from other parts of the
//! config (a softcam id from the `descramble` of inputs, an adapter id from `dvb` inputs, a
//! backend id from `play.backend`, ...). [`rename_id`] changes the id of the entry and every
//! such reference, so the result is as valid as the config was before. It touches nothing but
//! ids; the new config is not validated (a new id that clashes with an existing one shows up
//! as the usual validation problem when the result is loaded).
//!
//! The work is done on the JSON form of the config ([`rename_id_json`]), which also serves a
//! config that is only partly valid (a form being edited). Every place that holds a reference
//! is listed once, here.

use serde_json::Value;

use crate::model::Config;

/// What kind of id is renamed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdKind {
    /// `streams[].id`.
    Stream,
    /// `streams[].inputs[].id` of the stream with this id.
    Input(String),
    /// `adapters[].id`.
    Adapter,
    /// `multiplexes[].id`.
    Multiplex,
    /// `softcam[].id`.
    Softcam,
    /// `cas[].id`.
    CasSystem,
    /// `auth.backends[].id`.
    AuthBackend,
    /// `epg.sources[].id`.
    EpgSource,
    /// `transcoders[].id`.
    Transcoder,
    /// `transcode_profiles[].id`.
    TranscodeProfile,
    /// `link.peers[].id`, or the id of a downstream in `nodes[]`.
    LinkPeer,
    /// `link.upstreams[].id`, or the id of an upstream in `nodes[]`.
    LinkUpstream,
    /// `cluster.nodes[].id`, or the id of a neighbor in `nodes[]`.
    ClusterNode,
}

impl IdKind {
    /// The kind named `name` (`stream`, `input`, `adapter`, `multiplex`, `softcam`, `cas`,
    /// `auth_backend`, `epg_source`, `transcoder`, `transcode_profile`, `link_peer`,
    /// `link_upstream`, `cluster_node`). An input needs the id of its `stream`.
    pub fn parse(name: &str, stream: Option<&str>) -> Result<Self, String> {
        Ok(match name {
            "stream" => Self::Stream,
            "input" => Self::Input(
                stream
                    .ok_or("renaming an input needs the id of its stream")?
                    .to_owned(),
            ),
            "adapter" => Self::Adapter,
            "multiplex" => Self::Multiplex,
            "softcam" => Self::Softcam,
            "cas" => Self::CasSystem,
            "auth_backend" => Self::AuthBackend,
            "epg_source" => Self::EpgSource,
            "transcoder" => Self::Transcoder,
            "transcode_profile" => Self::TranscodeProfile,
            "link_peer" => Self::LinkPeer,
            "link_upstream" => Self::LinkUpstream,
            "cluster_node" => Self::ClusterNode,
            other => return Err(format!("unknown kind of id {other:?}")),
        })
    }

    /// The name [`IdKind::parse`] accepts.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::Stream => "stream",
            Self::Input(_) => "input",
            Self::Adapter => "adapter",
            Self::Multiplex => "multiplex",
            Self::Softcam => "softcam",
            Self::CasSystem => "cas",
            Self::AuthBackend => "auth_backend",
            Self::EpgSource => "epg_source",
            Self::Transcoder => "transcoder",
            Self::TranscodeProfile => "transcode_profile",
            Self::LinkPeer => "link_peer",
            Self::LinkUpstream => "link_upstream",
            Self::ClusterNode => "cluster_node",
        }
    }
}

/// The config with the `kind` id `old` changed to `new`, in the entry and in every reference.
/// An id that does not exist leaves the config as it was.
#[must_use]
pub fn rename_id(config: &Config, kind: &IdKind, old: &str, new: &str) -> Config {
    let Ok(mut json) = serde_json::to_value(config) else {
        return config.clone();
    };
    rename_id_json(&mut json, kind, old, new);
    serde_json::from_value::<Config>(json).map_or_else(|_| config.clone(), Config::resolved)
}

/// [`rename_id`] on the config as JSON. Returns the places that changed, the entry itself
/// first, as `streams[a].inputs[b].stream` (entries are named by their id).
pub fn rename_id_json(config: &mut Value, kind: &IdKind, old: &str, new: &str) -> Vec<String> {
    rename_one(config, kind, old, new, true)
}

/// One rename of a set (see [`IdRename`]) or the whole of [`rename_id_json`].
fn rename_one(config: &mut Value, kind: &IdKind, old: &str, new: &str, own: bool) -> Vec<String> {
    let mut out = Vec::new();
    if old == new {
        return out;
    }
    let mut ctx = Ctx {
        old,
        new,
        own,
        parts: *kind == IdKind::Stream,
        out: &mut out,
    };
    match kind {
        IdKind::Stream => stream(config, &mut ctx),
        IdKind::Input(stream_id) => input(config, stream_id, &mut ctx),
        IdKind::Adapter => adapter(config, &mut ctx),
        IdKind::Multiplex => multiplex(config, &mut ctx),
        IdKind::Softcam => softcam(config, &mut ctx),
        IdKind::CasSystem => cas(config, &mut ctx),
        IdKind::AuthBackend => auth_backend(config, &mut ctx),
        IdKind::EpgSource => epg_source(config, &mut ctx),
        IdKind::Transcoder => transcoder(config, &mut ctx),
        IdKind::TranscodeProfile => transcode_profile(config, &mut ctx),
        IdKind::LinkPeer => link_peer(config, &mut ctx),
        IdKind::LinkUpstream => link_upstream(config, &mut ctx),
        IdKind::ClusterNode => cluster_node(config, &mut ctx),
    }
    out
}

/// The place [`rename_id_json`] reports first when it renames the entry itself.
fn own_place(kind: &IdKind, id: &str) -> String {
    match kind {
        IdKind::Input(stream) => format!("streams[{stream}].inputs[{id}].id"),
        IdKind::Stream => format!("streams[{id}].id"),
        IdKind::Adapter => format!("adapters[{id}].id"),
        IdKind::Multiplex => format!("multiplexes[{id}].id"),
        IdKind::Softcam => format!("softcam[{id}].id"),
        IdKind::CasSystem => format!("cas[{id}].id"),
        IdKind::AuthBackend => format!("auth.backends[{id}].id"),
        IdKind::EpgSource => format!("epg.sources[{id}].id"),
        IdKind::Transcoder => format!("transcoders[{id}].id"),
        IdKind::TranscodeProfile => format!("transcode_profiles[{id}].id"),
        IdKind::LinkPeer => format!("link.peers[{id}].id"),
        IdKind::LinkUpstream => format!("link.upstreams[{id}].id"),
        IdKind::ClusterNode => format!("cluster.nodes[{id}].id"),
    }
}

/// The relation of the entries of `nodes[]` that are of `kind`.
fn node_relation(kind: &IdKind) -> Option<&'static str> {
    match kind {
        IdKind::LinkPeer => Some("downstream"),
        IdKind::LinkUpstream => Some("upstream"),
        IdKind::ClusterNode => Some("neighbor"),
        _ => None,
    }
}

/// Whether `config` (JSON) has an entry of `kind` with this id.
#[must_use]
pub fn has_entry(config: &Value, kind: &IdKind, id: &str) -> bool {
    let mut probe = config.clone();
    let first = rename_one(&mut probe, kind, id, "\u{1}probe", true);
    first.first().is_some_and(|place| {
        *place == own_place(kind, id) || node_relation(kind).is_some() && *place == node_place(id)
    })
}

/// The place [`rename_id_json`] reports for the entry itself when it is in `nodes[]`.
fn node_place(id: &str) -> String {
    format!("nodes[{id}].id")
}

/// How many entries of `kind` have this id in `config` (JSON).
#[must_use]
pub fn entry_count(config: &Value, kind: &IdKind, id: &str) -> usize {
    let ids = |list: &str| -> usize {
        let mut cur = Some(config);
        for key in list.split('.') {
            cur = cur.and_then(|c| c.get(key));
        }
        cur.and_then(Value::as_array).map_or(0, |l| {
            l.iter()
                .filter(|e| e.get("id").and_then(Value::as_str) == Some(id))
                .count()
        })
    };
    match kind {
        IdKind::Input(stream) => config
            .get("streams")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|s| s.get("id").and_then(Value::as_str) == Some(stream))
            .map(|s| {
                s.get("inputs").and_then(Value::as_array).map_or(0, |l| {
                    l.iter()
                        .filter(|e| e.get("id").and_then(Value::as_str) == Some(id))
                        .count()
                })
            })
            .sum(),
        IdKind::Stream => ids("streams"),
        IdKind::Adapter => ids("adapters"),
        IdKind::Multiplex => ids("multiplexes"),
        IdKind::Softcam => ids("softcam"),
        IdKind::CasSystem => ids("cas"),
        IdKind::AuthBackend => ids("auth.backends"),
        IdKind::EpgSource => ids("epg.sources"),
        IdKind::Transcoder => ids("transcoders"),
        IdKind::TranscodeProfile => ids("transcode_profiles"),
        IdKind::LinkPeer | IdKind::LinkUpstream | IdKind::ClusterNode => {
            let list = match kind {
                IdKind::LinkPeer => "link.peers",
                IdKind::LinkUpstream => "link.upstreams",
                _ => "cluster.nodes",
            };
            let relation = node_relation(kind);
            let in_nodes = config
                .get("nodes")
                .and_then(Value::as_array)
                .map_or(0, |l| {
                    l.iter()
                        .filter(|e| {
                            e.get("id").and_then(Value::as_str) == Some(id)
                                && e.get("relation").and_then(Value::as_str) == relation
                        })
                        .count()
                });
            ids(list) + in_nodes
        }
    }
}

/// The kind of a rename as it reads in a config that already has the new ids: an input of a
/// stream that is renamed in the same set is looked up under the stream's new id.
#[must_use]
pub fn kind_in_new_config(kind: &IdKind, renames: &[IdRename]) -> IdKind {
    match kind {
        IdKind::Input(stream) => IdKind::Input(
            renames
                .iter()
                .find(|r| r.kind == IdKind::Stream && &r.old == stream)
                .map_or_else(|| stream.clone(), |r| r.new.clone()),
        ),
        other => other.clone(),
    }
}

/// One rename of a set: `old` becomes `new` for ids of `kind`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdRename {
    /// What kind of id.
    pub kind: IdKind,
    /// The id before.
    pub old: String,
    /// The id after.
    pub new: String,
}

/// Several renames in one step, as a form that changed more than one id sends them. With `own`
/// false the entries are left alone (the config already carries their new ids; only the
/// references change). The renames do not see each other: two entries that swap ids (`a` to `b`
/// and `b` to `a`) swap their references too, because every old id first becomes a temporary
/// one. Returns the places that changed.
pub fn rename_ids_json(config: &mut Value, renames: &[IdRename], own: bool) -> Vec<String> {
    if let [single] = renames {
        return rename_one(config, &single.kind, &single.old, &single.new, own);
    }
    // The renames of inputs name their stream by its id: they go before the rename of that
    // stream, so the order the caller lists them in does not matter.
    let mut order: Vec<usize> = (0..renames.len()).collect();
    order.sort_by_key(|n| !matches!(renames[*n].kind, IdKind::Input(_)));
    let mut out = Vec::new();
    let temp = |n: usize| format!("\u{1}rename-{n}");
    for &n in &order {
        let r = &renames[n];
        out.extend(rename_one(config, &r.kind, &r.old, &temp(n), own));
    }
    for &n in &order {
        let r = &renames[n];
        // An input names its stream: a stream renamed in this set carries its temporary id now.
        let kind = match &r.kind {
            IdKind::Input(stream) => IdKind::Input(
                renames
                    .iter()
                    .position(|o| o.kind == IdKind::Stream && &o.old == stream)
                    .map_or_else(|| stream.clone(), temp),
            ),
            other => other.clone(),
        };
        rename_one(config, &kind, &temp(n), &r.new, own);
    }
    // The places carry the temporary ids: name the final ones.
    for place in &mut out {
        for (n, r) in renames.iter().enumerate() {
            *place = place.replace(&temp(n), &r.new);
        }
    }
    out
}

/// Where a rename is going: the ids and the list of places changed so far.
struct Ctx<'a> {
    old: &'a str,
    new: &'a str,
    /// Whether the entry itself changes its id (not when the config already carries the new id).
    own: bool,
    /// Whether references to the parts of an inline stream (`<old>~<part>`, AD-75) follow too:
    /// a stream rename.
    parts: bool,
    out: &'a mut Vec<String>,
}

impl Ctx<'_> {
    /// Changes `value` when it is the string `old` (or, for a stream, the address of one of
    /// its inline parts, `<old>~<part>`); records `path`.
    fn hit(&mut self, value: &mut Value, path: impl FnOnce() -> String) {
        let Some(text) = value.as_str() else {
            return;
        };
        let renamed = if text == self.old {
            Some(self.new.to_owned())
        } else if self.parts
            && let Some(part) = text
                .strip_prefix(self.old)
                .and_then(|rest| rest.strip_prefix(crate::inline::SEPARATOR))
        {
            Some(crate::inline::part_id(self.new, part))
        } else {
            None
        };
        if let Some(renamed) = renamed {
            *value = Value::String(renamed);
            self.out.push(path());
        }
    }

    /// Changes every element of the string list `list[key]` of `owner` that is `old`.
    fn hit_list(&mut self, owner: &mut Value, key: &str, path: &str) {
        if let Some(items) = owner.get_mut(key).and_then(Value::as_array_mut) {
            for (n, item) in items.iter_mut().enumerate() {
                self.hit(item, || format!("{path}.{key}[{n}]"));
            }
        }
    }
}

/// The text of the id of an entry (`id`, or `service_id` of a service), for paths.
fn label(entry: &Value, key: &str) -> String {
    match entry.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
        None => String::new(),
    }
}

/// The entries of the list at `path` (dotted keys), mutably; nothing when it is absent.
fn list_mut<'v>(config: &'v mut Value, path: &str) -> Vec<&'v mut Value> {
    let mut cur = Some(config);
    for key in path.split('.') {
        cur = cur.and_then(|c| c.get_mut(key));
    }
    match cur.and_then(Value::as_array_mut) {
        Some(list) => list.iter_mut().collect(),
        None => Vec::new(),
    }
}

/// Renames the `id` of the first entry of the older spelling's list at `list` that has the
/// old id, else of the first entry of `nodes[]` with that id and `relation`.
fn own_entry(config: &mut Value, list: &str, relation: &str, ctx: &mut Ctx<'_>) {
    if !ctx.own {
        return;
    }
    let before = ctx.out.len();
    own_id(config, list, ctx);
    if ctx.out.len() > before {
        return;
    }
    let Some(nodes) = config.get_mut("nodes").and_then(Value::as_array_mut) else {
        return;
    };
    let old = ctx.old;
    for entry in nodes {
        if entry.get("relation").and_then(Value::as_str) != Some(relation) {
            continue;
        }
        if let Some(id) = entry.get_mut("id")
            && id.as_str() == Some(old)
        {
            ctx.hit(id, || node_place(old));
            return;
        }
    }
}

/// The entries of `nodes[]` with `relation`, mutably.
fn nodes_of<'v>(config: &'v mut Value, relation: &str) -> Vec<&'v mut Value> {
    list_mut(config, "nodes")
        .into_iter()
        .filter(|n| n.get("relation").and_then(Value::as_str) == Some(relation))
        .collect()
}

/// Renames the `id` of the first entry of the list at `path` that has the old id.
fn own_id(config: &mut Value, list: &str, ctx: &mut Ctx<'_>) {
    if !ctx.own {
        return;
    }
    for entry in list_mut(config, list) {
        if let Some(id) = entry.get_mut("id") {
            let old = ctx.old;
            if id.as_str() == Some(old) {
                ctx.hit(id, || format!("{list}[{old}].id"));
                return;
            }
        }
    }
}

/// `owner[key]`, where `owner` is an entry of `list` and the entry has `field` as a string.
fn string_field(entry: &mut Value, field: &str, path: &str, ctx: &mut Ctx<'_>) {
    if let Some(v) = entry.get_mut(field) {
        ctx.hit(v, || format!("{path}.{field}"));
    }
}

/// The inputs of every stream, with the path prefix of each.
fn each_input(config: &mut Value) -> Vec<(String, &mut Value)> {
    let mut out = Vec::new();
    for s in list_mut(config, "streams") {
        let sid = label(s, "id");
        if let Some(inputs) = s.get_mut("inputs").and_then(Value::as_array_mut) {
            for i in inputs {
                out.push((format!("streams[{sid}].inputs[{}]", label(i, "id")), i));
            }
        }
    }
    out
}

/// Every `play` or `publish` access policy of the config (the top-level ones and those of
/// streams, outputs, inputs, DVR, link outputs and multiplexes), as (path, policy).
fn each_policy(config: &mut Value) -> Vec<(String, &mut Value)> {
    fn walk<'v>(value: &'v mut Value, path: &str, out: &mut Vec<(String, &'v mut Value)>) {
        match value {
            Value::Object(map) => {
                for (key, v) in map.iter_mut() {
                    let here = if path.is_empty() {
                        key.clone()
                    } else {
                        format!("{path}.{key}")
                    };
                    if (key == "play" || key == "publish") && v.is_object() {
                        out.push((here, v));
                        continue;
                    }
                    walk(v, &here, out);
                }
            }
            Value::Array(list) => {
                for (n, v) in list.iter_mut().enumerate() {
                    let name = v
                        .get("id")
                        .and_then(Value::as_str)
                        .map_or_else(|| n.to_string(), str::to_owned);
                    walk(v, &format!("{path}[{name}]"), out);
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(config, "", &mut out);
    out
}

fn stream(config: &mut Value, ctx: &mut Ctx<'_>) {
    own_id(config, "streams", ctx);
    for (path, input) in each_input(config) {
        if input.get("type").and_then(Value::as_str) == Some("stream") {
            string_field(input, "stream", &path, ctx);
        }
    }
    // A fallback that is another stream of this server: the global one and per stream.
    if let Some(f) = config
        .get_mut("settings")
        .and_then(|v| v.get_mut("failover"))
        .and_then(|v| v.get_mut("fallback"))
    {
        string_field(f, "stream", "settings.failover.fallback", ctx);
    }
    for s in list_mut(config, "streams") {
        let path = format!("streams[{}].backup.fallback", label(s, "id"));
        if let Some(f) = s.get_mut("backup").and_then(|v| v.get_mut("fallback")) {
            string_field(f, "stream", &path, ctx);
        }
    }
    for m in list_mut(config, "multiplexes") {
        let mid = label(m, "id");
        if let Some(services) = m.get_mut("services").and_then(Value::as_array_mut) {
            for svc in services {
                let path = format!("multiplexes[{mid}].services[{}]", label(svc, "service_id"));
                string_field(svc, "stream", &path, ctx);
            }
        }
    }
    for src in list_mut(config, "epg.sources") {
        let path = format!("epg.sources[{}]", label(src, "id"));
        string_field(src, "stream", &path, ctx);
    }
    // Static access backends list the streams a user or token may watch.
    for b in list_mut(config, "auth.backends") {
        if b.get("type").and_then(Value::as_str) != Some("static") {
            continue;
        }
        let bid = label(b, "id");
        for key in ["tokens", "users"] {
            if let Some(grants) = b.get_mut(key).and_then(Value::as_array_mut) {
                for (n, g) in grants.iter_mut().enumerate() {
                    ctx.hit_list(g, "streams", &format!("auth.backends[{bid}].{key}[{n}]"));
                }
            }
        }
    }
    for s in list_mut(config, "streams") {
        let sid = label(s, "id");
        if let Some(outputs) = s.get_mut("outputs").and_then(Value::as_array_mut) {
            for o in outputs {
                let path = format!("streams[{sid}].outputs[{}]", label(o, "id"));
                ctx.hit_list(o, "variants", &path);
            }
        }
    }
    for t in list_mut(config, "transcoders") {
        let path = format!("transcoders[{}]", label(t, "id"));
        string_field(t, "source", &path, ctx);
    }
    // A peer that sees streams by id.
    for p in list_mut(config, "link.peers") {
        let path = format!("link.peers[{}]", label(p, "id"));
        if let Some(streams) = p.get_mut("streams").filter(|s| s.is_object()) {
            ctx.hit_list(streams, "ids", &format!("{path}.streams"));
        }
    }
}

fn input(config: &mut Value, stream_id: &str, ctx: &mut Ctx<'_>) {
    for s in list_mut(config, "streams") {
        if s.get("id").and_then(Value::as_str) != Some(stream_id) {
            continue;
        }
        let sid = stream_id.to_owned();
        if let Some(inputs) = s
            .get_mut("inputs")
            .and_then(Value::as_array_mut)
            .filter(|_| ctx.own)
        {
            for i in inputs {
                if let Some(id) = i.get_mut("id") {
                    let old = ctx.old;
                    if id.as_str() == Some(old) {
                        ctx.hit(id, || format!("streams[{sid}].inputs[{old}].id"));
                        break;
                    }
                }
            }
        }
    }
    // An EIT source reads the signal of one input of a stream.
    for src in list_mut(config, "epg.sources") {
        if src.get("stream").and_then(Value::as_str) == Some(stream_id) {
            let path = format!("epg.sources[{}]", label(src, "id"));
            string_field(src, "input", &path, ctx);
        }
    }
}

fn adapter(config: &mut Value, ctx: &mut Ctx<'_>) {
    own_id(config, "adapters", ctx);
    for (path, input) in each_input(config) {
        if input.get("type").and_then(Value::as_str) == Some("dvb") {
            string_field(input, "adapter", &path, ctx);
        }
    }
    for src in list_mut(config, "epg.sources") {
        let path = format!("epg.sources[{}]", label(src, "id"));
        string_field(src, "adapter", &path, ctx);
    }
}

fn multiplex(config: &mut Value, ctx: &mut Ctx<'_>) {
    own_id(config, "multiplexes", ctx);
    // An external CI adapter takes the output of a multiplex.
    for a in list_mut(config, "adapters") {
        let path = format!("adapters[{}]", label(a, "id"));
        string_field(a, "multiplex", &path, ctx);
    }
}

fn softcam(config: &mut Value, ctx: &mut Ctx<'_>) {
    own_id(config, "softcam", ctx);
    // `descramble.cams` of inputs and of adapters.
    for s in list_mut(config, "streams") {
        let sid = label(s, "id");
        if let Some(inputs) = s.get_mut("inputs").and_then(Value::as_array_mut) {
            for i in inputs {
                let path = format!("streams[{sid}].inputs[{}].descramble", label(i, "id"));
                if let Some(d) = i.get_mut("descramble").filter(|d| d.is_object()) {
                    ctx.hit_list(d, "cams", &path);
                }
            }
        }
    }
    for a in list_mut(config, "adapters") {
        let path = format!("adapters[{}].descramble", label(a, "id"));
        if let Some(d) = a.get_mut("descramble").filter(|d| d.is_object()) {
            ctx.hit_list(d, "cams", &path);
        }
    }
    // The global default.
    if let Some(d) = config.get_mut("descramble").filter(|d| d.is_object()) {
        ctx.hit_list(d, "cams", "descramble");
    }
}

fn cas(config: &mut Value, ctx: &mut Ctx<'_>) {
    own_id(config, "cas", ctx);
    // `scramble.cas[].id` of streams (and of outputs and multiplex services).
    fn walk(value: &mut Value, path: &str, ctx: &mut Ctx<'_>) {
        match value {
            Value::Object(map) => {
                for (key, v) in map.iter_mut() {
                    let here = if path.is_empty() {
                        key.clone()
                    } else {
                        format!("{path}.{key}")
                    };
                    if key == "scramble"
                        && let Some(list) = v.get_mut("cas").and_then(Value::as_array_mut)
                    {
                        for (n, c) in list.iter_mut().enumerate() {
                            if let Some(id) = c.get_mut("id") {
                                ctx.hit(id, || format!("{here}.cas[{n}].id"));
                            }
                        }
                    }
                    walk(v, &here, ctx);
                }
            }
            Value::Array(list) => {
                for (n, v) in list.iter_mut().enumerate() {
                    let name = v
                        .get("id")
                        .and_then(Value::as_str)
                        .map_or_else(|| n.to_string(), str::to_owned);
                    walk(v, &format!("{path}[{name}]"), ctx);
                }
            }
            _ => {}
        }
    }
    // Skip the `cas` list itself: its `scramble` objects hold no references.
    if let Some(map) = config.as_object_mut() {
        for (key, v) in map.iter_mut() {
            if key != "cas" {
                walk(v, key, ctx);
            }
        }
    }
}

fn auth_backend(config: &mut Value, ctx: &mut Ctx<'_>) {
    own_id(config, "auth.backends", ctx);
    for (path, policy) in each_policy(config) {
        string_field(policy, "backend", &path, ctx);
    }
}

fn epg_source(config: &mut Value, ctx: &mut Ctx<'_>) {
    own_id(config, "epg.sources", ctx);
    for s in list_mut(config, "streams") {
        let sid = label(s, "id");
        if let Some(epg) = s.get_mut("epg").filter(|e| e.is_object()) {
            string_field(epg, "source", &format!("streams[{sid}].epg"), ctx);
        }
    }
    for e in list_mut(config, "epg.exports") {
        let path = format!("epg.exports[{}]", label(e, "id"));
        ctx.hit_list(e, "sources", &path);
    }
}

fn transcoder(config: &mut Value, ctx: &mut Ctx<'_>) {
    own_id(config, "transcoders", ctx);
    for (path, input) in each_input(config) {
        if input.get("type").and_then(Value::as_str) == Some("transcode") {
            string_field(input, "transcoder", &path, ctx);
        }
    }
}

fn transcode_profile(config: &mut Value, ctx: &mut Ctx<'_>) {
    own_id(config, "transcode_profiles", ctx);
    for t in list_mut(config, "transcoders") {
        let path = format!("transcoders[{}]", label(t, "id"));
        string_field(t, "profile", &path, ctx);
    }
}

fn link_peer(config: &mut Value, ctx: &mut Ctx<'_>) {
    own_entry(config, "link.peers", "downstream", ctx);
    for s in list_mut(config, "streams") {
        let sid = label(s, "id");
        if let Some(outputs) = s.get_mut("outputs").and_then(Value::as_array_mut) {
            for o in outputs {
                if o.get("type").and_then(Value::as_str) == Some("link") {
                    let path = format!("streams[{sid}].outputs[{}]", label(o, "id"));
                    ctx.hit_list(o, "peers", &path);
                }
            }
        }
    }
}

fn link_upstream(config: &mut Value, ctx: &mut Ctx<'_>) {
    own_entry(config, "link.upstreams", "upstream", ctx);
    upstream_references(config, ctx);
    // The failover upstreams of `take`, in either spelling.
    for u in list_mut(config, "link.upstreams") {
        let path = format!("link.upstreams[{}].take", label(u, "id"));
        if let Some(take) = u.get_mut("take") {
            ctx.hit_list(take, "failover", &path);
        }
    }
    for u in nodes_of(config, "upstream") {
        let path = format!("nodes[{}].take", label(u, "id"));
        if let Some(take) = u.get_mut("take") {
            ctx.hit_list(take, "failover", &path);
        }
    }
}

/// The places that name an upstream, a cluster node or a group as a source: `from` of mirror
/// rules and `gammity` inputs, `from` of `dvr.sync`, `from` of a `gammity` fallback (the
/// global one and per stream).
fn upstream_references(config: &mut Value, ctx: &mut Ctx<'_>) {
    if let Some(g) = config
        .get_mut("settings")
        .and_then(|v| v.get_mut("failover"))
        .and_then(|v| v.get_mut("fallback"))
        .and_then(|v| v.get_mut("gammity"))
    {
        ctx.hit_list(g, "from", "settings.failover.fallback.gammity");
    }
    for s in list_mut(config, "streams") {
        let path = format!("streams[{}].backup.fallback.gammity", label(s, "id"));
        if let Some(g) = s
            .get_mut("backup")
            .and_then(|v| v.get_mut("fallback"))
            .and_then(|v| v.get_mut("gammity"))
        {
            ctx.hit_list(g, "from", &path);
        }
    }
    for m in list_mut(config, "link.mirrors") {
        let path = format!("link.mirrors[{}]", label(m, "id"));
        ctx.hit_list(m, "from", &path);
    }
    for (path, input) in each_input(config) {
        if input.get("type").and_then(Value::as_str) == Some("gammity") {
            ctx.hit_list(input, "from", &path);
        }
    }
    for s in list_mut(config, "streams") {
        let path = format!("streams[{}].dvr.sync", label(s, "id"));
        if let Some(sync) = s.get_mut("dvr").and_then(|d| d.get_mut("sync")) {
            ctx.hit_list(sync, "from", &path);
        }
    }
}

/// A node of the cluster: its entry, this server's own id, and every place that names nodes.
fn cluster_node(config: &mut Value, ctx: &mut Ctx<'_>) {
    own_entry(config, "cluster.nodes", "neighbor", ctx);
    upstream_references(config, ctx);
    for m in list_mut(config, "link.mirrors") {
        let path = format!("link.mirrors[{}]", label(m, "id"));
        ctx.hit_list(m, "nodes", &path);
    }
    if let Some(cluster) = config.get_mut("cluster") {
        string_field(cluster, "id", "cluster", ctx);
        if let Some(standby) = cluster.get_mut("standby") {
            string_field(standby, "peer", "cluster.standby", ctx);
        }
    }
    for g in list_mut(config, "cluster.groups") {
        let path = format!("cluster.groups[{}]", label(g, "id"));
        ctx.hit_list(g, "nodes", &path);
    }
    for (n, r) in list_mut(config, "cluster.transport_rules")
        .into_iter()
        .enumerate()
    {
        let path = format!("cluster.transport_rules[{n}]");
        ctx.hit_list(r, "a", &path);
        ctx.hit_list(r, "b", &path);
    }
    for list in ["streams", "multiplexes"] {
        for s in list_mut(config, list) {
            let path = format!("{list}[{}].cluster", label(s, "id"));
            if let Some(c) = s.get_mut("cluster") {
                ctx.hit_list(c, "nodes", &path);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// A config with one of everything that is referenced.
    fn sample() -> Value {
        json!({
            "version": 1,
            "settings": { "failover": { "fallback": { "stream": "news" } } },
            "auth": {
                "play": { "backend": "gate" },
                "publish": { "backend": "gate" },
                "backends": [
                    { "type": "static", "id": "gate", "users": [{ "name": "u", "password": "p", "streams": ["news"] }],
                      "tokens": [{ "token": "t", "streams": ["news"] }] },
                    { "type": "http", "id": "other", "url": "http://x/" }
                ]
            },
            "epg": {
                "sources": [
                    { "id": "guide", "type": "xmltv", "url": "http://x/g.xml" },
                    { "id": "eit-news", "type": "eit", "stream": "news", "input": "udp" },
                    { "id": "eit-card", "type": "eit", "adapter": "tuner" }
                ],
                "exports": [{ "id": "all", "sources": ["guide", "eit-news"] }]
            },
            "adapters": [
                { "id": "tuner", "tune": { "system": "dvbt2", "frequency_mhz": 498 },
                  "descramble": { "type": "cam", "cams": ["cam1", "cam2"] } },
                { "id": "ci1", "type": "ci", "multiplex": "mux1" }
            ],
            "softcam": [
                { "id": "cam1", "type": "newcamd", "host": "h", "port": 1, "user": "u", "password": "p" },
                { "id": "cam2", "type": "newcamd", "host": "h", "port": 1, "user": "u", "password": "p" }
            ],
            "cas": [{ "id": "sc1", "super_cas_id": "00010000" }],
            "streams": [
                { "id": "news", "inputs": [
                    { "type": "dvb", "id": "dvb", "adapter": "tuner", "pnr": 1,
                      "descramble": { "type": "cam", "cams": ["cam1"] } },
                    { "type": "udp", "id": "udp", "address": "239.0.0.1", "port": 1 }
                  ],
                  "outputs": [
                    { "type": "hls", "id": "hls", "variants": ["sport"] },
                    { "type": "link", "id": "link", "peers": ["east"] }
                  ],
                  "epg": { "source": "guide" },
                  "scramble": { "cas": [{ "id": "sc1" }] },
                  "play": { "backend": "gate" } },
                { "id": "sport", "backup": { "fallback": { "stream": "news" } }, "inputs": [
                    { "type": "stream", "id": "from-news", "stream": "news" },
                    { "type": "transcode", "id": "tc", "transcoder": "ladder", "rendition": "hd" },
                    { "type": "gammity", "id": "remote", "from": ["up1"] }
                  ], "outputs": [] }
            ],
            "multiplexes": [
                { "id": "mux1", "services": [{ "service_id": 1, "stream": "news" }] }
            ],
            "transcoders": [{ "id": "ladder", "source": "news", "profile": "p1" }],
            "transcode_profiles": [{ "id": "p1" }],
            "link": {
                "peers": [
                    { "id": "east", "streams": { "ids": ["news", "sport"] } },
                    { "id": "west" }
                ],
                "upstreams": [{ "id": "up1" }],
                "mirrors": [{ "id": "m", "from": ["up1"] }]
            }
        })
    }

    fn run(kind: &IdKind, old: &str, new: &str) -> (Value, Vec<String>) {
        let mut v = sample();
        let paths = rename_id_json(&mut v, kind, old, new);
        (v, paths)
    }

    /// Every occurrence of the id as a JSON string value, anywhere.
    fn count(value: &Value, id: &str) -> usize {
        match value {
            Value::String(s) => usize::from(s == id),
            Value::Array(a) => a.iter().map(|v| count(v, id)).sum(),
            Value::Object(o) => o.values().map(|v| count(v, id)).sum(),
            _ => 0,
        }
    }

    #[test]
    fn same_id_changes_nothing() {
        let (v, paths) = run(&IdKind::Softcam, "cam1", "cam1");
        assert_eq!(v, sample());
        assert!(paths.is_empty());
    }

    #[test]
    fn unknown_id_changes_nothing_but_matching_references() {
        let (v, paths) = run(&IdKind::Adapter, "nope", "x");
        assert_eq!(v, sample());
        assert!(paths.is_empty());
    }

    #[test]
    fn softcam_follows_into_inputs_and_adapters() {
        let (v, paths) = run(&IdKind::Softcam, "cam1", "card-a");
        assert_eq!(v["softcam"][0]["id"], "card-a");
        assert_eq!(v["softcam"][1]["id"], "cam2");
        assert_eq!(
            v["adapters"][0]["descramble"]["cams"],
            json!(["card-a", "cam2"])
        );
        assert_eq!(
            v["streams"][0]["inputs"][0]["descramble"]["cams"],
            json!(["card-a"])
        );
        assert_eq!(count(&v, "cam1"), 0);
        assert_eq!(paths[0], "softcam[cam1].id");
        assert_eq!(paths.len(), 3);
    }

    #[test]
    fn adapter_follows_into_dvb_inputs_and_eit_sources() {
        let (v, paths) = run(&IdKind::Adapter, "tuner", "dvbt-1");
        assert_eq!(v["adapters"][0]["id"], "dvbt-1");
        assert_eq!(v["streams"][0]["inputs"][0]["adapter"], "dvbt-1");
        assert_eq!(v["epg"]["sources"][2]["adapter"], "dvbt-1");
        assert_eq!(count(&v, "tuner"), 0);
        assert_eq!(paths.len(), 3);
    }

    #[test]
    fn multiplex_follows_into_ci_adapters() {
        let (v, _) = run(&IdKind::Multiplex, "mux1", "main");
        assert_eq!(v["multiplexes"][0]["id"], "main");
        assert_eq!(v["adapters"][1]["multiplex"], "main");
        assert_eq!(count(&v, "mux1"), 0);
    }

    #[test]
    fn auth_backend_follows_into_every_policy() {
        let (v, _) = run(&IdKind::AuthBackend, "gate", "portal");
        assert_eq!(v["auth"]["backends"][0]["id"], "portal");
        assert_eq!(v["auth"]["play"]["backend"], "portal");
        assert_eq!(v["auth"]["publish"]["backend"], "portal");
        assert_eq!(v["streams"][0]["play"]["backend"], "portal");
        assert_eq!(count(&v, "gate"), 0);
    }

    #[test]
    fn epg_source_follows_into_streams_and_exports() {
        let (v, _) = run(&IdKind::EpgSource, "guide", "xmltv-1");
        assert_eq!(v["epg"]["sources"][0]["id"], "xmltv-1");
        assert_eq!(v["streams"][0]["epg"]["source"], "xmltv-1");
        assert_eq!(
            v["epg"]["exports"][0]["sources"],
            json!(["xmltv-1", "eit-news"])
        );
        assert_eq!(count(&v, "guide"), 0);
    }

    #[test]
    fn cas_system_follows_into_scrambling() {
        let (v, _) = run(&IdKind::CasSystem, "sc1", "simul");
        assert_eq!(v["cas"][0]["id"], "simul");
        assert_eq!(v["streams"][0]["scramble"]["cas"][0]["id"], "simul");
        assert_eq!(count(&v, "sc1"), 0);
    }

    #[test]
    fn stream_follows_everywhere() {
        let (v, paths) = run(&IdKind::Stream, "news", "headlines");
        assert_eq!(v["streams"][0]["id"], "headlines");
        assert_eq!(v["streams"][1]["inputs"][0]["stream"], "headlines");
        assert_eq!(v["multiplexes"][0]["services"][0]["stream"], "headlines");
        assert_eq!(v["epg"]["sources"][1]["stream"], "headlines");
        assert_eq!(v["settings"]["failover"]["fallback"]["stream"], "headlines");
        assert_eq!(v["streams"][1]["backup"]["fallback"]["stream"], "headlines");
        assert_eq!(v["transcoders"][0]["source"], "headlines");
        assert_eq!(
            v["auth"]["backends"][0]["users"][0]["streams"],
            json!(["headlines"])
        );
        assert_eq!(
            v["auth"]["backends"][0]["tokens"][0]["streams"],
            json!(["headlines"])
        );
        assert_eq!(
            v["link"]["peers"][0]["streams"]["ids"],
            json!(["headlines", "sport"])
        );
        assert_eq!(count(&v, "news"), 0);
        assert_eq!(paths[0], "streams[news].id");
    }

    #[test]
    fn stream_follows_into_variants() {
        let (v, _) = run(&IdKind::Stream, "sport", "sports");
        assert_eq!(v["streams"][0]["outputs"][0]["variants"], json!(["sports"]));
        assert_eq!(count(&v, "sport"), 0);
    }

    #[test]
    fn softcam_follows_into_the_global_default() {
        let mut v = sample();
        v["descramble"] = json!({ "type": "cam", "cams": ["cam2", "cam1"] });
        let mut v2 = v.clone();
        let places = rename_id_json(&mut v2, &IdKind::Softcam, "cam1", "card-a");
        assert_eq!(v2["descramble"]["cams"], json!(["cam2", "card-a"]));
        assert!(
            places.contains(&"descramble.cams[1]".to_owned()),
            "{places:?}"
        );
        assert!(has_entry(&v, &IdKind::Softcam, "cam1"));
        assert!(!has_entry(&v, &IdKind::Softcam, "nope"));
        assert!(has_entry(&v, &IdKind::Input("news".into()), "udp"));
        assert!(!has_entry(&v, &IdKind::Input("sport".into()), "udp"));
    }

    #[test]
    fn input_follows_into_eit_sources_of_its_stream_only() {
        let (v, _) = run(&IdKind::Input("news".into()), "udp", "primary");
        assert_eq!(v["streams"][0]["inputs"][1]["id"], "primary");
        assert_eq!(v["epg"]["sources"][1]["input"], "primary");
        // The other stream's inputs are not touched.
        assert_eq!(v["streams"][1]["inputs"][0]["id"], "from-news");
        let (v, _) = run(&IdKind::Input("sport".into()), "udp", "primary");
        assert_eq!(v, sample());
    }

    #[test]
    fn transcoder_and_profile_follow() {
        let (v, _) = run(&IdKind::Transcoder, "ladder", "abr");
        assert_eq!(v["transcoders"][0]["id"], "abr");
        assert_eq!(v["streams"][1]["inputs"][1]["transcoder"], "abr");
        let (v, _) = run(&IdKind::TranscodeProfile, "p1", "profile-a");
        assert_eq!(v["transcode_profiles"][0]["id"], "profile-a");
        assert_eq!(v["transcoders"][0]["profile"], "profile-a");
    }

    #[test]
    fn link_peer_and_upstream_follow() {
        let (v, _) = run(&IdKind::LinkPeer, "east", "far-east");
        assert_eq!(v["link"]["peers"][0]["id"], "far-east");
        assert_eq!(v["streams"][0]["outputs"][1]["peers"], json!(["far-east"]));
        let (v, _) = run(&IdKind::LinkUpstream, "up1", "site-a");
        assert_eq!(v["link"]["upstreams"][0]["id"], "site-a");
        assert_eq!(v["link"]["mirrors"][0]["from"], json!(["site-a"]));
        assert_eq!(v["streams"][1]["inputs"][2]["from"], json!(["site-a"]));
    }

    #[test]
    fn upstreams_and_cluster_nodes_follow_into_gammity_fallbacks() {
        let config = || {
            json!({
                "settings": { "failover": { "fallback": { "gammity": { "from": ["up1", "n2"], "stream": "x" } } } },
                "streams": [{ "id": "s", "backup": { "fallback": { "gammity": { "from": ["n2", "up1"], "stream": "y" } } } }],
                "link": { "upstreams": [{ "id": "up1" }] },
                "cluster": { "id": "n1", "nodes": [{ "id": "n1" }, { "id": "n2" }] }
            })
        };
        let mut v = config();
        let places = rename_id_json(&mut v, &IdKind::LinkUpstream, "up1", "site-a");
        assert!(places.contains(&"settings.failover.fallback.gammity.from[0]".to_owned()));
        assert_eq!(
            v["settings"]["failover"]["fallback"]["gammity"]["from"],
            json!(["site-a", "n2"])
        );
        assert_eq!(
            v["streams"][0]["backup"]["fallback"]["gammity"]["from"],
            json!(["n2", "site-a"])
        );
        let mut v = config();
        rename_id_json(&mut v, &IdKind::ClusterNode, "n2", "n3");
        assert_eq!(
            v["settings"]["failover"]["fallback"]["gammity"]["from"],
            json!(["up1", "n3"])
        );
        assert_eq!(
            v["streams"][0]["backup"]["fallback"]["gammity"]["from"],
            json!(["n3", "up1"])
        );
        assert_eq!(v["cluster"]["nodes"][1]["id"], "n3");
    }

    #[test]
    fn two_renames_that_swap_ids_swap_their_references() {
        let mut v = sample();
        // The entries already carry their new ids, as in a form: cam1 is now `cam2` and v.v.
        v["softcam"][0]["id"] = json!("cam2");
        v["softcam"][1]["id"] = json!("cam1");
        let renames = [
            IdRename {
                kind: IdKind::Softcam,
                old: "cam1".into(),
                new: "cam2".into(),
            },
            IdRename {
                kind: IdKind::Softcam,
                old: "cam2".into(),
                new: "cam1".into(),
            },
        ];
        let places = rename_ids_json(&mut v, &renames, false);
        // The adapter listed [cam1, cam2]: now [cam2, cam1]; the entries are untouched.
        assert_eq!(
            v["adapters"][0]["descramble"]["cams"],
            json!(["cam2", "cam1"])
        );
        assert_eq!(
            v["streams"][0]["inputs"][0]["descramble"]["cams"],
            json!(["cam2"])
        );
        assert_eq!(v["softcam"][0]["id"], "cam2");
        assert_eq!(v["softcam"][1]["id"], "cam1");
        assert_eq!(places.len(), 3, "{places:?}");
        assert!(places.iter().all(|p| !p.contains('\u{1}')), "{places:?}");
    }

    #[test]
    fn references_only_leaves_the_entry_alone() {
        let mut v = sample();
        v["softcam"][0]["id"] = json!("card-a");
        let renames = [IdRename {
            kind: IdKind::Softcam,
            old: "cam1".into(),
            new: "card-a".into(),
        }];
        rename_ids_json(&mut v, &renames, false);
        assert_eq!(v["softcam"][0]["id"], "card-a");
        assert_eq!(
            v["adapters"][0]["descramble"]["cams"],
            json!(["card-a", "cam2"])
        );
        assert_eq!(count(&v, "cam1"), 0);
    }

    #[test]
    fn kinds_parse_by_name() {
        for name in [
            "stream",
            "adapter",
            "multiplex",
            "softcam",
            "cas",
            "auth_backend",
            "epg_source",
            "transcoder",
            "transcode_profile",
            "link_peer",
            "link_upstream",
        ] {
            assert_eq!(IdKind::parse(name, None).unwrap().name(), name);
        }
        assert!(IdKind::parse("input", None).is_err());
        assert_eq!(
            IdKind::parse("input", Some("s")).unwrap(),
            IdKind::Input("s".into())
        );
        assert!(IdKind::parse("nope", None).is_err());
    }

    #[test]
    fn a_config_value_renames_through_the_model() {
        let json = json!({
            "version": 1,
            "softcam": [{ "id": "cam1", "type": "newcamd", "host": "h", "port": 1, "user": "u",
                          "password": "p", "des_key": "0102030405060708091011121314" }],
            "streams": [{ "id": "s", "inputs": [
                { "type": "udp", "id": "udp", "address": "239.1.1.1", "port": 1234,
                  "descramble": { "type": "cam", "cams": ["cam1"] } }
            ], "outputs": [] }]
        });
        let config = crate::load::parse_value(&json).expect("loads");
        let renamed = rename_id(&config, &IdKind::Softcam, "cam1", "card");
        assert_eq!(renamed.softcam[0].id, "card");
        let again = serde_json::to_value(&renamed).unwrap();
        assert_eq!(count(&again, "cam1"), 0);
        assert!(crate::load::parse_value(&again).is_ok());
    }
}
