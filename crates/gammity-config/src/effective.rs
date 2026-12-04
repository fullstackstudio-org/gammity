//! The effective config: the config file plus a derived overlay (AD-72 point 7, task 15L.5).
//!
//! Some config is not written by anybody: it follows from the state of the gammity link
//! (the streams a mirror rule finds in an upstream's catalogue, the facilities an upstream
//! offers for a stream that pulls from it) and from the cluster's assignments ([`Stage`],
//! task 15.7). That config is an [`Overlay`], computed by a pure function elsewhere (`derive`
//! in the API crate), and this module merges it with the file config:
//!
//! ```text
//! effective = merge(file config, overlay)
//! ```
//!
//! The runtime (supervisor, EPG, DVR, play registry) applies the effective config through the
//! normal diff and apply path, so a derived stream or part starts, changes and stops exactly
//! like a configured one, and a change in the overlay restarts only what it changes. The file
//! config stays what it is: the overlay never reaches the file, `GET`/`PUT /config`, the
//! config history or the audit log.
//!
//! Two kinds of derived things, both marked ([`Markers`]) so the API can show them read-only:
//!
//! - **whole streams** ([`DerivedStream`]): appended after the configured streams; a
//!   configured stream (or multiplex) with the same id always wins and the clash is a
//!   warning;
//! - **parts of a stream** ([`DerivedPart`]): an output, an `epg` or `dvr` section, or
//!   metadata that the stream leaves unset. An explicit local setting always wins: an output
//!   with the same id, a section that is set, a field that has a value.
//!
//! **Without an overlay the effective config is the file config itself** (the same `Arc`):
//! nothing is cloned or compared, so a server without a `link` or `cluster` section behaves
//! byte for byte as before.
//!
//! The first step of all of it is the lowering of inline transcoding (AD-75,
//! [`crate::inline::lower`]): `streams[].transcode` becomes a hidden source stream, a
//! transcoder and rendition streams, so everything after it (placement, the stage, the
//! overlay, the runtime) sees only entities it already knows. The hidden parts are marked as
//! derived streams with the origin `inline`; [`Effective::inline`] says which part belongs to
//! which stream. Without a `transcode` section the lowering is the file itself.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use serde::Serialize;

use crate::inline::{self, InlineMap};
use crate::model::{Config, EpgSource, Output, Stream, StreamDvr, StreamEpg};

/// The `origin` of everything the gammity link derives.
pub const ORIGIN_LINK: &str = "link";
/// The `origin` of the placed streams the cluster derives (task 15.7).
pub const ORIGIN_CLUSTER: &str = "cluster";
/// The `origin` of the hidden parts of a stream that is transcoded inline (AD-75).
pub const ORIGIN_INLINE: &str = "inline";

/// Where a derived thing comes from, for the API marker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Origin {
    /// What derived it: `link` (the gammity link), or `cluster` (stage derivation).
    pub origin: String,
    /// Why, in operator words (for example `mirror rule "all"`).
    pub reason: String,
    /// The upstreams (or nodes) that provide it, best first.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub providers: Vec<String>,
    /// The mirror rule that derived it, when one did.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
}

impl Origin {
    /// An origin of the gammity link.
    #[must_use]
    pub fn link(reason: impl Into<String>, providers: Vec<String>, rule: Option<String>) -> Self {
        Self {
            origin: ORIGIN_LINK.to_owned(),
            reason: reason.into(),
            providers,
            rule,
        }
    }

    /// An origin of the cluster's stage derivation.
    #[must_use]
    pub fn cluster(reason: impl Into<String>, providers: Vec<String>) -> Self {
        Self {
            origin: ORIGIN_CLUSTER.to_owned(),
            reason: reason.into(),
            providers,
            rule: None,
        }
    }

    /// The origin of a hidden part of stream `parent`, which is transcoded inline.
    #[must_use]
    pub fn inline(parent: &str) -> Self {
        Self {
            origin: ORIGIN_INLINE.to_owned(),
            reason: format!("transcoding of stream \"{parent}\""),
            providers: Vec::new(),
            rule: None,
        }
    }
}

/// Metadata that fills the fields a stream leaves unset.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MetaFill {
    /// `name`.
    pub name: Option<String>,
    /// `description`.
    pub description: Option<String>,
    /// `category`.
    pub category: Option<String>,
    /// `tags` (filled only when the stream has none).
    pub tags: Vec<String>,
    /// `tvg_id`.
    pub tvg_id: Option<String>,
    /// `logo` (an absolute `http(s)` URL).
    pub logo: Option<String>,
}

impl MetaFill {
    /// Fills the unset fields of `stream`; returns the names of the fields it filled.
    fn apply(&self, stream: &mut Stream) -> Vec<&'static str> {
        let mut filled = Vec::new();
        let mut opt = |field: &mut Option<String>, value: &Option<String>, name| {
            if field.is_none() && value.is_some() {
                field.clone_from(value);
                filled.push(name);
            }
        };
        opt(&mut stream.name, &self.name, "name");
        opt(&mut stream.description, &self.description, "description");
        opt(&mut stream.category, &self.category, "category");
        opt(&mut stream.tvg_id, &self.tvg_id, "tvg_id");
        opt(&mut stream.logo, &self.logo, "logo");
        if stream.tags.is_empty() && !self.tags.is_empty() {
            stream.tags.clone_from(&self.tags);
            filled.push("tags");
        }
        filled
    }
}

/// A part of a stream that is derived.
#[derive(Debug, Clone, PartialEq)]
#[allow(
    clippy::large_enum_variant,
    reason = "a handful of parts per derivation, built once a second at most"
)]
pub enum Part {
    /// An output (added unless the stream has an output with the same id).
    Output(Output),
    /// The `epg` section (set unless the stream has one).
    Epg(StreamEpg),
    /// The `dvr` section (set unless the stream has one).
    Dvr(StreamDvr),
    /// Metadata for the fields the stream leaves unset.
    Meta(MetaFill),
}

/// A whole stream that is derived.
#[derive(Debug, Clone, PartialEq)]
pub struct DerivedStream {
    /// The stream.
    pub stream: Stream,
    /// Where it comes from.
    pub origin: Origin,
}

/// A part of a (configured or derived) stream that is derived.
#[derive(Debug, Clone, PartialEq)]
pub struct DerivedPart {
    /// The id of the stream it belongs to.
    pub stream: String,
    /// The part.
    pub part: Part,
    /// Where it comes from.
    pub origin: Origin,
}

/// An EPG source that is derived (the guide of an upstream, task 15L.6).
#[derive(Debug, Clone, PartialEq)]
pub struct DerivedEpgSource {
    /// The source (its id starts with `_`, which no configured source may).
    pub source: EpgSource,
    /// Where it comes from.
    pub origin: Origin,
}

/// A placed stream as this node runs it (AD-48, task 15.7): it replaces the configured
/// stream with the same id.
#[derive(Debug, Clone, PartialEq)]
pub struct StagedStream {
    /// The stream as it runs here.
    pub stream: Stream,
    /// The stage it runs as here, for the catalogue: `ingest`, `transcode` (a rendition
    /// stream), `dvr` or `deliver`.
    pub stage: String,
    /// The jobs of the assignment table it carries out here (`ingest:<id>`, `dvr:<id>#<n>`,
    /// `transcode:<t>`), sorted.
    pub jobs: Vec<String>,
    /// Where it comes from.
    pub origin: Origin,
}

/// A placed multiplex that runs on this node (`multiplexes[].placement`): it runs as
/// configured.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedMux {
    /// The multiplex id.
    pub id: String,
    /// The jobs of the assignment table it carries out here (`mux:<id>`).
    pub jobs: Vec<String>,
    /// Where it comes from.
    pub origin: Origin,
}

/// What of the placed streams and transcoders runs on this node (task 15.7). Every placed
/// stream and transcoder that is not in here does not run here.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Stage {
    /// The placed (and rendition) streams that run here.
    pub streams: Vec<StagedStream>,
    /// The placed transcoders that run here.
    pub transcoders: Vec<String>,
    /// The placed multiplexes that run here ([`is_mux_placed`]).
    pub muxes: Vec<StagedMux>,
}

/// Everything derived at one moment: the result of `derive`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Overlay {
    /// The placed streams as this node runs them (cluster only), applied before everything
    /// else: the link derivation sees them like configured streams.
    pub stage: Stage,
    /// Whole streams, in the order they are appended.
    pub streams: Vec<DerivedStream>,
    /// Parts of streams.
    pub parts: Vec<DerivedPart>,
    /// EPG sources, appended after the configured ones.
    pub epg_sources: Vec<DerivedEpgSource>,
    /// What the derivation wants an operator to know (a rule that matches a configured
    /// stream, an id that cannot be used, ...).
    pub warnings: Vec<String>,
}

impl Overlay {
    /// Whether nothing is derived (warnings do not count).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.streams.is_empty()
            && self.parts.is_empty()
            && self.epg_sources.is_empty()
            && self.stage == Stage::default()
    }
}

/// One derived part as it is shown in the API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PartMarker {
    /// `output`, `epg`, `dvr` or `meta`.
    pub kind: &'static str,
    /// The output id; for `meta` the filled fields, comma-separated; else the section name.
    pub id: String,
    /// Where it comes from.
    #[serde(flatten)]
    pub origin: Origin,
}

/// A placed stream as this node runs it, as shown in the API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StageMarker {
    /// The stage it runs as here.
    pub stage: String,
    /// The jobs of the assignment table it carries out here.
    pub jobs: Vec<String>,
    /// Where it comes from.
    #[serde(flatten)]
    pub origin: Origin,
}

/// What of an overlay is in the effective config (what the API marks as derived).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Markers {
    /// The placed streams that run here (task 15.7), by id.
    pub staged: BTreeMap<String, StageMarker>,
    /// The placed multiplexes that run here, by id (stage `mux`).
    pub staged_muxes: BTreeMap<String, StageMarker>,
    /// The derived streams, by id.
    pub streams: BTreeMap<String, Origin>,
    /// The derived parts, by stream id.
    pub parts: BTreeMap<String, Vec<PartMarker>>,
    /// The derived EPG sources, by id.
    pub epg_sources: BTreeMap<String, Origin>,
    /// The warnings of the derivation and of the merge.
    pub warnings: Vec<String>,
}

impl Markers {
    /// The stage stream `id` runs as on this node when the cluster placed it.
    #[must_use]
    pub fn staged(&self, id: &str) -> Option<&StageMarker> {
        self.staged.get(id)
    }

    /// The origin of stream `id` when the whole stream is derived.
    #[must_use]
    pub fn stream(&self, id: &str) -> Option<&Origin> {
        self.streams.get(id)
    }

    /// The derived parts of stream `id`.
    #[must_use]
    pub fn parts_of(&self, id: &str) -> &[PartMarker] {
        self.parts.get(id).map_or(&[], Vec::as_slice)
    }

    /// The derived output `output` of stream `id`, when it is one.
    #[must_use]
    pub fn output(&self, id: &str, output: &str) -> Option<&PartMarker> {
        self.parts_of(id)
            .iter()
            .find(|p| p.kind == "output" && p.id == output)
    }
}

/// The effective config with what is derived in it.
#[derive(Debug, Clone)]
pub struct Effective {
    /// The config file it was merged from.
    pub file: Arc<Config>,
    /// The effective config: `file` itself when nothing is derived.
    pub config: Arc<Config>,
    /// What is derived.
    pub markers: Arc<Markers>,
    /// The streams that are transcoded inline and their lowered parts (AD-75).
    pub inline: Arc<InlineMap>,
}

impl Effective {
    /// The effective config of a file without an overlay: the file itself, with inline
    /// transcoding lowered.
    #[must_use]
    pub fn of_file(file: Arc<Config>) -> Self {
        let lowered = inline::lower(&file);
        let mut markers = Markers::default();
        mark_inline(&mut markers, &lowered.map);
        Self {
            config: lowered.config,
            file,
            markers: Arc::new(markers),
            inline: lowered.map,
        }
    }
}

/// Marks the hidden parts of the inline streams as derived streams.
fn mark_inline(markers: &mut Markers, map: &InlineMap) {
    for s in map.streams() {
        for part in s.parts().into_iter().filter(|p| *p != s.parent) {
            markers
                .streams
                .insert(part.to_owned(), Origin::inline(&s.parent));
        }
    }
}

/// Whether `stream` is placed by the cluster scheduler (AD-48): it has `placement`, or it is
/// a rendition stream of a placed transcoder (a stream without `placement` with an enabled
/// `transcode` input of a transcoder that has one), which runs where the transcoder runs.
/// Always false outside a cluster.
#[must_use]
pub fn is_placed(config: &Config, stream: &Stream) -> bool {
    config.cluster.is_some()
        && (stream.placement.is_some() || rendition_of(config, stream).is_some())
}

/// The placed transcoder `stream` is a rendition stream of (see [`is_placed`]).
#[must_use]
pub fn rendition_of<'c>(config: &'c Config, stream: &Stream) -> Option<&'c str> {
    if stream.placement.is_some() {
        return None;
    }
    stream.inputs.iter().find_map(|i| match i {
        crate::model::Input::Transcode(t) if t.enabled => config
            .transcoders
            .iter()
            .find(|tc| tc.id == t.transcoder && tc.placement.is_some())
            .map(|tc| tc.id.as_str()),
        _ => None,
    })
}

/// Whether two copies of multiplex `m` would be harmful: it has an enabled push output
/// (`udp`, an `srt` caller) or a service scrambled with Simulcrypt. In a cluster such a
/// multiplex needs `placement` (a fenced job) or exactly one node in `cluster.nodes`.
#[must_use]
pub fn mux_is_exclusive(m: &crate::model::Multiplex) -> bool {
    m.outputs.iter().any(|o| o.enabled() && o.is_push())
        || m.services.iter().any(|s| s.scramble.is_some())
}

/// Whether multiplex `m` is placed by the cluster scheduler (`placement`, job `mux:<id>`): it
/// then runs only where the stage derivation of the cluster says so. A multiplex that
/// `cluster.nodes` names to one node is not placed: it simply runs on that node (it can never
/// have a second sender). Always false outside a cluster and in a hot-standby pair.
#[must_use]
pub fn is_mux_placed(config: &Config, m: &crate::model::Multiplex) -> bool {
    m.placement.is_some() && config.cluster.as_ref().is_some_and(|c| !c.is_standby())
}

/// The file config with the placement of `streams[].cluster.nodes` applied (AD-55): a stream
/// whose `nodes` does not name this node (`cluster.id`) is kept but disabled, so references
/// to it stay valid and it does not run here. Placed streams and transcoders ([`is_placed`],
/// task 15.7) are disabled the same way: they run only where the stage derivation of the
/// cluster says so ([`Stage`]), never by default. Inline transcoding is lowered first
/// ([`inline::lower`]), so the parts of an inline stream are placed like the streams and
/// transcoder they are. Without such a stream: `file` itself.
#[must_use]
pub fn placed(file: &Arc<Config>) -> Arc<Config> {
    placed_lowered(&inline::lower(file).config)
}

/// [`placed`] of a config that is lowered already. The DVR policy of this node
/// (`cluster.nodes[].dvr`, AD-N11) and its transcoding policy (`cluster.nodes[].transcoding`,
/// AD-N13) are applied last. The transcoding policy changes only profiles, never rendition
/// ids, so the lowering of inline transcoding before it is the same on every node.
fn placed_lowered(file: &Arc<Config>) -> Arc<Config> {
    let Some(own) = file.cluster.as_ref().map(|c| c.id.as_str()) else {
        return Arc::clone(file);
    };
    let placed = crate::nodes::policy::apply_dvr_policy(&placed_nodes(file, own), own);
    crate::nodes::policy::apply_transcoding_policy(&placed, own)
}

/// The streams, transcoders and multiplexes of `file` that do not run on `own` disabled.
fn placed_nodes(file: &Arc<Config>, own: &str) -> Arc<Config> {
    let elsewhere = |s: &Stream| {
        s.enabled
            && (s
                .cluster
                .as_ref()
                .is_some_and(|c| !c.nodes.is_empty() && !c.nodes.iter().any(|n| n == own))
                || is_placed(file, s))
    };
    let placed_tc = |t: &crate::model::Transcoder| t.enabled && t.placement.is_some();
    let mux_elsewhere = |m: &crate::model::Multiplex| {
        m.enabled
            && (m
                .cluster
                .as_ref()
                .is_some_and(|c| !c.nodes.is_empty() && !c.nodes.iter().any(|n| n == own))
                || is_mux_placed(file, m))
    };
    if !file.streams.iter().any(elsewhere)
        && !file.transcoders.iter().any(placed_tc)
        && !file.multiplexes.iter().any(mux_elsewhere)
    {
        return Arc::clone(file);
    }
    let mut config = (**file).clone();
    for s in &mut config.streams {
        if elsewhere(s) {
            s.enabled = false;
        }
    }
    for t in &mut config.transcoders {
        if placed_tc(t) {
            t.enabled = false;
        }
    }
    for m in &mut config.multiplexes {
        if mux_elsewhere(m) {
            m.enabled = false;
        }
    }
    Arc::new(config)
}

/// Applies `stage` to `base` (the result of [`placed`]): every staged stream replaces the
/// stream with its id (with this node's DVR policy applied, as [`placed`] does for the
/// others), every staged transcoder runs again. Pure. Without anything staged: `base` itself.
#[must_use]
pub fn apply_stage(base: &Arc<Config>, stage: &Stage) -> Arc<Config> {
    if *stage == Stage::default() {
        return Arc::clone(base);
    }
    let mut config = (**base).clone();
    for staged in &stage.streams {
        if let Some(s) = config.streams.iter_mut().find(|s| s.id == staged.stream.id) {
            *s = staged.stream.clone();
        }
    }
    for t in &mut config.transcoders {
        if t.placement.is_some() && stage.transcoders.contains(&t.id) {
            t.enabled = true;
        }
    }
    for m in &mut config.multiplexes {
        if stage.muxes.iter().any(|s| s.id == m.id) {
            m.enabled = true;
        }
    }
    let config = Arc::new(config);
    // The staged streams come from the file: the node's DVR policy applies to them as well
    // (idempotent for the others, which have it already).
    match base.cluster.as_ref().map(|c| c.id.as_str()) {
        Some(own) => crate::nodes::policy::apply_dvr_policy(&config, own),
        None => config,
    }
}

/// Merges `overlay` into `file`: `apply_stage(placed(lower(file)), stage)` plus the derived
/// streams and parts. Pure. Without inline transcoding and without derived streams or parts
/// the result is `file` itself (the same `Arc`, nothing cloned).
#[must_use]
pub fn merge(file: &Arc<Config>, overlay: &Overlay) -> Effective {
    let lowered = inline::lower(file);
    let (config, mut markers) = merge_lowered(&lowered.config, overlay);
    mark_inline(&mut markers, &lowered.map);
    Effective {
        file: Arc::clone(file),
        config,
        markers: Arc::new(markers),
        inline: lowered.map,
    }
}

/// [`merge`] of a lowered config.
fn merge_lowered(lowered: &Arc<Config>, overlay: &Overlay) -> (Arc<Config>, Markers) {
    let base = apply_stage(&placed_lowered(lowered), &overlay.stage);
    let staged: BTreeMap<String, StageMarker> = overlay
        .stage
        .streams
        .iter()
        .filter(|s| base.streams.iter().any(|b| b.id == s.stream.id))
        .map(|s| {
            (
                s.stream.id.clone(),
                StageMarker {
                    stage: s.stage.clone(),
                    jobs: s.jobs.clone(),
                    origin: s.origin.clone(),
                },
            )
        })
        .collect();
    let staged_muxes: BTreeMap<String, StageMarker> = overlay
        .stage
        .muxes
        .iter()
        .filter(|s| base.multiplexes.iter().any(|m| m.id == s.id))
        .map(|s| {
            (
                s.id.clone(),
                StageMarker {
                    stage: "mux".to_owned(),
                    jobs: s.jobs.clone(),
                    origin: s.origin.clone(),
                },
            )
        })
        .collect();
    let mut markers = Markers {
        warnings: overlay.warnings.clone(),
        staged,
        staged_muxes,
        ..Markers::default()
    };
    if overlay.is_empty() {
        return (Arc::clone(&base), markers);
    }
    let mut config = (*base).clone();
    // Streams and multiplexes share one id space (MUX-AD-2).
    let mut taken: HashSet<String> = config
        .streams
        .iter()
        .map(|s| s.id.clone())
        .chain(config.multiplexes.iter().map(|m| m.id.clone()))
        .collect();
    let configured: HashSet<String> = taken.clone();
    // The HTTP paths in use: a derived stream or output never takes over a URL.
    let mut paths: HashMap<String, String> = HashMap::new();
    for s in &config.streams {
        for o in s.outputs.iter().filter(|o| o.enabled()) {
            if let Some(p) = o.http_path(&s.id) {
                paths
                    .entry(p)
                    .or_insert_with(|| format!("stream \"{}\"", s.id));
            }
        }
    }
    for m in &config.multiplexes {
        for o in m.outputs.iter().filter(|o| o.enabled()) {
            if let Some(p) = o.http_path(&m.id) {
                paths
                    .entry(p)
                    .or_insert_with(|| format!("multiplex \"{}\"", m.id));
            }
        }
    }
    for d in &overlay.streams {
        if configured.contains(&d.stream.id) {
            markers.warnings.push(format!(
                "the configured stream \"{}\" wins over the stream with the same id derived by {}",
                d.stream.id, d.origin.reason
            ));
            continue;
        }
        if taken.contains(&d.stream.id) {
            // Two derivations of one id: the first one stays.
            continue;
        }
        let own: Vec<String> = d
            .stream
            .outputs
            .iter()
            .filter(|o| o.enabled())
            .filter_map(|o| o.http_path(&d.stream.id))
            .collect();
        if let Some((path, user)) = own.iter().find_map(|p| paths.get(p).map(|u| (p, u))) {
            markers.warnings.push(format!(
                "the stream \"{}\" derived by {} is left out: its path {path} is used by {user}",
                d.stream.id, d.origin.reason
            ));
            continue;
        }
        for p in own {
            paths.insert(p, format!("stream \"{}\"", d.stream.id));
        }
        taken.insert(d.stream.id.clone());
        markers
            .streams
            .insert(d.stream.id.clone(), d.origin.clone());
        config.streams.push(d.stream.clone());
    }
    for p in &overlay.parts {
        let Some(stream) = config.streams.iter_mut().find(|s| s.id == p.stream) else {
            continue;
        };
        let marker = |kind: &'static str, id: String| PartMarker {
            kind,
            id,
            origin: p.origin.clone(),
        };
        let applied = match &p.part {
            Part::Output(o) => {
                let path = o.http_path(&stream.id).filter(|_| o.enabled());
                if stream.outputs.iter().any(|x| x.id() == o.id()) {
                    None
                } else if let Some(user) = path.as_ref().and_then(|p| paths.get(p)) {
                    markers.warnings.push(format!(
                        "the output \"{}\" of stream \"{}\" derived by {} is left out: its path {} is used by {user}",
                        o.id(),
                        stream.id,
                        p.origin.reason,
                        path.as_deref().unwrap_or_default()
                    ));
                    None
                } else {
                    if let Some(path) = path {
                        paths.insert(path, format!("stream \"{}\"", stream.id));
                    }
                    stream.outputs.push(o.clone());
                    Some(marker("output", o.id().to_owned()))
                }
            }
            Part::Epg(e) => stream.epg.is_none().then(|| {
                stream.epg = Some(e.clone());
                marker("epg", "epg".to_owned())
            }),
            Part::Dvr(d) => stream.dvr.is_none().then(|| {
                stream.dvr = Some(d.clone());
                marker("dvr", "dvr".to_owned())
            }),
            Part::Meta(m) => {
                let filled = m.apply(stream);
                (!filled.is_empty()).then(|| marker("meta", filled.join(",")))
            }
        };
        if let Some(m) = applied {
            markers.parts.entry(p.stream.clone()).or_default().push(m);
        }
    }
    for d in &overlay.epg_sources {
        if config.epg.sources.iter().any(|s| s.id == d.source.id) {
            // A configured source cannot have such an id; two derivations of one id: the
            // first stays.
            continue;
        }
        markers
            .epg_sources
            .insert(d.source.id.clone(), d.origin.clone());
        config.epg.sources.push(d.source.clone());
    }
    if markers.streams.is_empty()
        && markers.parts.is_empty()
        && markers.epg_sources.is_empty()
        && overlay.stage == Stage::default()
    {
        // Everything derived is shadowed by local config.
        return (Arc::clone(&base), markers);
    }
    (Arc::new(config), markers)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::diff::{StreamChange, diff};

    #[test]
    fn a_stream_placed_on_other_nodes_is_kept_but_disabled() {
        let file: Arc<Config> = Arc::new(
            crate::load::parse_value(&serde_json::json!({
                "version": 1,
                "cluster": { "id": "a", "secret": "0123456789abcdef0123456789abcdef",
                    "allow_plaintext": true,
                    "nodes": [ { "id": "a", "url": "http://127.0.0.1:1" }, { "id": "b", "url": "http://127.0.0.1:2" } ] },
                "streams": [
                    { "id": "here", "cluster": { "nodes": ["a"] },
                      "inputs": [{ "type": "file", "id": "f", "path": "/a.ts" }] },
                    { "id": "there", "cluster": { "nodes": ["b"] },
                      "inputs": [{ "type": "file", "id": "f", "path": "/b.ts" }] },
                    { "id": "anywhere", "inputs": [{ "type": "file", "id": "f", "path": "/c.ts" }] }
                ]
            }))
            .unwrap(),
        );
        let e = merge(&file, &Overlay::default());
        let enabled: Vec<(&str, bool)> = e
            .config
            .streams
            .iter()
            .map(|s| (s.id.as_str(), s.enabled))
            .collect();
        assert_eq!(
            enabled,
            [("here", true), ("there", false), ("anywhere", true)]
        );
        assert!(
            e.file.streams.iter().all(|s| s.enabled),
            "the file stays as it is"
        );
        // Without such a stream the effective config is the file itself.
        let mut plain = (*file).clone();
        plain.streams.remove(1);
        let plain = Arc::new(plain);
        assert!(Arc::ptr_eq(
            &merge(&plain, &Overlay::default()).config,
            &plain
        ));
    }

    fn config(json: &str) -> Arc<Config> {
        Arc::new(crate::load::load_str(json).unwrap().config)
    }

    fn stream(json: &str) -> Stream {
        serde_json::from_str(json).unwrap()
    }

    fn origin() -> Origin {
        Origin::link("mirror rule \"all\"", vec!["hq".into()], Some("all".into()))
    }

    const BASE: &str = r#"{ "version": 1, "streams": [
        { "id": "a", "inputs": [{ "type": "udp", "id": "in", "address": "239.0.0.1", "port": 1234 }],
          "outputs": [{ "type": "http_ts", "id": "http" }] }
    ] }"#;

    #[test]
    fn an_empty_overlay_is_the_file_itself() {
        let file = config(BASE);
        let e = merge(&file, &Overlay::default());
        assert!(Arc::ptr_eq(&e.config, &file));
        assert!(e.markers.streams.is_empty() && e.markers.parts.is_empty());
    }

    #[test]
    fn a_derived_stream_is_appended_and_marked_and_a_configured_one_wins() {
        let file = config(BASE);
        let derived = |id: &str| DerivedStream {
            stream: stream(&format!(
                r#"{{ "id": "{id}", "inputs": [{{ "type": "gammity", "id": "link", "from": ["hq"] }}] }}"#
            )),
            origin: origin(),
        };
        let overlay = Overlay {
            streams: vec![derived("b"), derived("a")],
            ..Overlay::default()
        };
        let e = merge(&file, &overlay);
        let ids: Vec<&str> = e.config.streams.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["a", "b"]);
        assert!(e.markers.stream("b").is_some() && e.markers.stream("a").is_none());
        assert!(
            e.markers.warnings[0].contains("configured stream \"a\" wins"),
            "{:?}",
            e.markers.warnings
        );
        // The configured stream is untouched.
        assert_eq!(e.config.streams[0], file.streams[0]);
        // The file config itself is untouched.
        assert_eq!(file.streams.len(), 1);
        // One stream added upstream starts exactly one stream.
        let d = diff(&file, &e.config);
        let changed: Vec<_> = d
            .changed_streams()
            .map(|s| (s.id.as_str(), s.change))
            .collect();
        assert_eq!(changed, vec![("b", StreamChange::Add)]);
    }

    #[test]
    fn a_derived_output_reconciles_only_the_outputs_and_local_wins() {
        let file = config(BASE);
        let preview: Output =
            serde_json::from_str(r#"{ "type": "preview", "id": "preview" }"#).unwrap();
        let http: Output = serde_json::from_str(r#"{ "type": "hls", "id": "http" }"#).unwrap();
        let overlay = Overlay {
            parts: vec![
                DerivedPart {
                    stream: "a".into(),
                    part: Part::Output(preview),
                    origin: origin(),
                },
                // Same id as a configured output: the local one wins.
                DerivedPart {
                    stream: "a".into(),
                    part: Part::Output(http),
                    origin: origin(),
                },
                // A part of a stream that does not exist is dropped.
                DerivedPart {
                    stream: "zz".into(),
                    part: Part::Meta(MetaFill::default()),
                    origin: origin(),
                },
            ],
            ..Overlay::default()
        };
        let e = merge(&file, &overlay);
        let outputs: Vec<&str> = e.config.streams[0].outputs.iter().map(Output::id).collect();
        assert_eq!(outputs, vec!["http", "preview"]);
        assert_eq!(e.config.streams[0].outputs[0].kind(), "http_ts");
        assert_eq!(e.markers.parts_of("a").len(), 1);
        assert!(e.markers.output("a", "preview").is_some());
        assert!(e.markers.output("a", "http").is_none());
        // Adding a derived output restarts neither the stream nor its input.
        assert_eq!(
            diff(&file, &e.config).stream("a"),
            Some(StreamChange::ReconcileOutputs)
        );
        // And removing it again does the same.
        assert_eq!(
            diff(&e.config, &file).stream("a"),
            Some(StreamChange::ReconcileOutputs)
        );
    }

    #[test]
    fn meta_fills_only_unset_fields() {
        let file = config(
            r#"{ "version": 1, "streams": [
                { "id": "a", "name": "Local", "inputs": [{ "type": "udp", "id": "in", "address": "239.0.0.1", "port": 1234 }] }
            ] }"#,
        );
        let fill = MetaFill {
            name: Some("Upstream".into()),
            category: Some("news".into()),
            tags: vec!["hd".into()],
            ..MetaFill::default()
        };
        let e = merge(
            &file,
            &Overlay {
                parts: vec![DerivedPart {
                    stream: "a".into(),
                    part: Part::Meta(fill),
                    origin: origin(),
                }],
                ..Overlay::default()
            },
        );
        let s = &e.config.streams[0];
        assert_eq!(s.name.as_deref(), Some("Local"));
        assert_eq!(s.category.as_deref(), Some("news"));
        assert_eq!(s.tags, vec!["hd".to_owned()]);
        assert_eq!(e.markers.parts_of("a")[0].id, "category,tags");
        assert_eq!(
            diff(&file, &e.config).stream("a"),
            Some(StreamChange::UpdateMeta)
        );
    }

    #[test]
    fn a_derived_stream_or_output_never_takes_over_a_path_in_use() {
        // The configured stream `a` serves HLS on the default path of a stream `b`.
        let file = config(
            r#"{ "version": 1, "streams": [
                { "id": "a", "inputs": [{ "type": "udp", "id": "in", "address": "239.0.0.1", "port": 1234 }],
                  "outputs": [{ "type": "hls", "id": "hls", "path": "/hls/b" }, { "type": "http_ts", "id": "http" }] }
            ] }"#,
        );
        let derived = |id: &str| DerivedStream {
            stream: stream(&format!(
                r#"{{ "id": "{id}", "inputs": [{{ "type": "gammity", "id": "link", "from": ["hq"] }}],
                    "outputs": [{{ "type": "hls", "id": "hls" }}] }}"#
            )),
            origin: origin(),
        };
        let part = |stream: &str, json: &str| DerivedPart {
            stream: stream.into(),
            part: Part::Output(serde_json::from_str(json).unwrap()),
            origin: origin(),
        };
        let overlay = Overlay {
            streams: vec![derived("b"), derived("c")],
            parts: vec![
                // `/play/a` is the path of a's own http_ts output.
                part(
                    "a",
                    r#"{ "type": "http_ts", "id": "other", "path": "/play/a" }"#,
                ),
                // `/hls/c` is taken by the derived stream c.
                part("a", r#"{ "type": "hls", "id": "more", "path": "/hls/c" }"#),
                part("a", r#"{ "type": "preview", "id": "preview" }"#),
            ],
            ..Overlay::default()
        };
        let e = merge(&file, &overlay);
        assert!(e.config.stream("b").is_none(), "b would take over /hls/b");
        assert!(e.config.stream("c").is_some());
        let outputs: Vec<&str> = e.config.streams[0].outputs.iter().map(Output::id).collect();
        assert_eq!(outputs, vec!["hls", "http", "preview"]);
        let w = e.markers.warnings.join("\n");
        assert!(w.contains("\"b\"") && w.contains("/hls/b"), "{w}");
        assert!(w.contains("\"other\"") && w.contains("/play/a"), "{w}");
        assert!(w.contains("\"more\"") && w.contains("/hls/c"), "{w}");
    }

    #[test]
    fn a_disabled_multiplex_keeps_its_paths() {
        // Enabling the multiplex later must not find its URL taken by a derived stream.
        let file: Arc<Config> = Arc::new(
            serde_json::from_str(
                r#"{ "version": 1, "multiplexes": [
                    { "id": "m", "enabled": false, "tsid": 1, "onid": 1, "bitrate_kbps": 10000, "services": [],
                      "outputs": [{ "type": "http_ts", "id": "http", "path": "/hls/d" }] }
                ] }"#,
            )
            .unwrap(),
        );
        let d = DerivedStream {
            stream: stream(
                r#"{ "id": "d", "inputs": [{ "type": "gammity", "id": "link", "from": ["hq"] }],
                    "outputs": [{ "type": "hls", "id": "hls" }] }"#,
            ),
            origin: origin(),
        };
        let e = merge(
            &file,
            &Overlay {
                streams: vec![d],
                ..Overlay::default()
            },
        );
        assert!(e.config.stream("d").is_none());
        assert!(
            e.markers
                .warnings
                .iter()
                .any(|w| w.contains("multiplex \"m\"")),
            "{:?}",
            e.markers.warnings
        );
    }

    #[test]
    fn a_fully_shadowed_overlay_is_the_file_itself() {
        let file = config(BASE);
        let http: Output = serde_json::from_str(r#"{ "type": "hls", "id": "http" }"#).unwrap();
        let e = merge(
            &file,
            &Overlay {
                parts: vec![DerivedPart {
                    stream: "a".into(),
                    part: Part::Output(http),
                    origin: origin(),
                }],
                ..Overlay::default()
            },
        );
        assert!(Arc::ptr_eq(&e.config, &file));
    }
}
