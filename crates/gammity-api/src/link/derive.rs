//! The derivation of the effective config from the link state (AD-72 points 7 and 8, task
//! 15L.5).
//!
//! ```text
//! overlay = derive(file config, LinkSnapshot, extra)        pure, no I/O
//! effective config = merge(file config, overlay)             gammity_config::effective
//! ```
//!
//! [`derive`] builds:
//!
//! - one **derived stream** per stream of a mirrored upstream's catalogue that a mirror rule
//!   (`link.mirrors[]`) matches: one `gammity` input with every matching upstream of the
//!   rule's `from` (in that order), the rule's outputs, play policy, archive and on-demand
//!   setting, and the upstream's metadata. The first rule that matches an id derives it; a
//!   configured stream with the same id wins (the merge warns);
//! - the **metadata** of the upstream for configured streams with a `gammity` input whose
//!   `mirror.meta` is on: the fields the stream leaves unset;
//! - the **guide** of the upstream (task 15L.6): for every stream with an enabled `gammity`
//!   input whose `mirror.epg` is on, whose upstream descriptor has an `epg` block and that has
//!   no `epg` section of its own, an `epg` section pointing at the derived EPG source
//!   `_link_<upstream>` (one per upstream that at least one stream needs, see
//!   [`epg_source_id`]). The section generates no EIT when the transport stream already
//!   carries it (`eit_in_ts`), so the EIT is never generated twice;
//! - the **preview** (task 15L.7): for every stream with an enabled `gammity` input whose
//!   `mirror.preview` is on, whose upstream descriptor has a `preview` block and that has no
//!   preview output of its own (enabled or not: a local one wins), the output
//!   `{ type: "preview", id: "preview", source: "link" }`, which shows the upstream's
//!   picture without ffmpeg ([`PREVIEW_OUTPUT`]);
//! - the **catch-up** (task 15L.8): for every stream with an enabled `gammity` input whose
//!   `mirror.dvr` is `proxy`, whose upstream descriptor has a `dvr` block and that has no
//!   `dvr` section of its own, the section `{ enabled: false, sync: { from: "input", mode:
//!   "proxy" } }` ([`proxy_dvr`]): this server keeps no archive and relays every catch-up
//!   request, authorised by its own policy, from the upstream; with `mirror.dvr: "mirror"`
//!   the section `{ enabled: true, retention_h, sync: { from: "input", mode: "mirror" } }`
//!   ([`mirror_dvr`], task 15L.9): this server keeps a byte-identical copy of the upstream's
//!   archive and serves catch-up from it;
//! - whatever the [`PartDeriver`]s of `extra` add: the extension point of the other mirrored
//!   facilities (catch-up);
//! - inside a cluster, first of all, the **stage** of this node ([`StageSource`], task 15.7):
//!   the placed streams as this node runs them. Everything above is derived from the file
//!   config with the stage applied, so a stream a deliver node pulls from another node gets
//!   the guide, preview and catch-up of that node like any `gammity` input.
//!
//! [`Deriver`] runs it: at once when the config file changed (the run loop calls
//! [`Deriver::refresh_now`] before it applies), and when the link state moved, debounced to
//! at most once a second; it also wakes when a stream that left an upstream's catalogue
//! reaches the end of its grace period. A server without mirror rules, `gammity` inputs or
//! a `cluster` section derives nothing and never builds a snapshot.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use gammity_config::model::{
    Config, DvrSync, DvrSyncFrom, DvrSyncMode, EpgCharset, EpgSource, GammityDvrMirror,
    GammityInput, GammityMirror, Input, LinkMirror, LinkSelector, MirrorCeiling, Output, Stream,
    StreamDvr, StreamEpg, inline_upstream_id,
};
use gammity_config::{
    ConfigStore, DerivedEpgSource, DerivedPart, DerivedStream, MetaFill, Origin, Overlay, Part,
};
use tokio::sync::watch;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::state::LinkState;
use crate::cluster::derive::{ClusterContext, rule_applies, rule_providers};
use crate::dto::{LinkCatalogueEntry, LinkDescriptor, LinkStreamMeta};

/// Shortest time between two derivations caused by the link state.
pub const DEBOUNCE: Duration = Duration::from_secs(1);
/// The id of the one input of a derived stream.
pub const DERIVED_INPUT: &str = "link";

/// What derivation knows of one upstream.
#[derive(Debug, Clone, Default)]
pub struct UpstreamSnapshot {
    /// `hello` worked and the watch runs.
    pub up: bool,
    /// The upstream's `https://host[:port]`.
    pub url: String,
    /// The catalogue (only while a mirror rule names the upstream), including the streams
    /// that left it less than the grace period ago.
    pub catalogue: Option<Vec<LinkCatalogueEntry>>,
    /// The descriptors cached from it, by stream id at the upstream.
    pub descriptors: BTreeMap<String, Arc<LinkDescriptor>>,
    /// The most the streams take over from it (`mirror` of its entry); everything allowed
    /// unless the entry says otherwise.
    pub ceiling: MirrorCeiling,
}

/// What the `gammity` input `input` really takes over from `upstream`: its own `mirror`,
/// capped by the ceiling of the upstream's entry. The ceiling never widens what the input
/// asks for; an upstream without a ceiling (the default) changes nothing.
#[must_use]
pub fn effective_mirror(input: &GammityInput, upstream: &UpstreamSnapshot) -> GammityMirror {
    upstream.ceiling.cap(input.mirror)
}

/// What derivation knows of the link: one entry per running upstream.
#[derive(Debug, Clone, Default)]
pub struct LinkSnapshot {
    /// The upstreams, by id.
    pub upstreams: BTreeMap<String, UpstreamSnapshot>,
    /// Inside a cluster: the member nodes of every group (without this node), so a `from`
    /// that names a group finds the descriptors of its nodes (task 15.4).
    pub groups: BTreeMap<String, Vec<String>>,
    /// When the first stream that left a catalogue reaches the end of its grace period.
    pub next_expiry: Option<Duration>,
}

/// The providers of `g` for the stream `own`, with groups replaced by their member nodes.
fn providers_of(g: &GammityInput, own: &str, link: &LinkSnapshot) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for p in g.providers(own) {
        match link.groups.get(&p) {
            Some(nodes) => {
                for n in nodes {
                    if !out.contains(n) {
                        out.push(n.clone());
                    }
                }
            }
            None => {
                if !out.contains(&p) {
                    out.push(p);
                }
            }
        }
    }
    out
}

impl LinkSnapshot {
    /// The descriptor of `stream` at the first of `providers` that has one.
    fn descriptor(&self, providers: &[String], stream: &str) -> Option<&LinkDescriptor> {
        providers.iter().find_map(|p| {
            self.upstreams
                .get(p)
                .and_then(|u| u.descriptors.get(stream))
                .map(AsRef::as_ref)
        })
    }
}

/// Adds derived parts: the mirrored facilities (later packages) and the cluster's
/// assignments plug in here. Must be pure and fast.
pub trait PartDeriver: Send + Sync + fmt::Debug {
    /// The parts derived from `file` and `link`.
    fn derive(&self, file: &Config, link: &LinkSnapshot) -> Vec<DerivedPart>;
}

/// The stage of this node in a cluster (task 15.7): which placed streams run here and how.
/// Must be fast; it reads the node's assignment table and fence.
pub trait StageSource: Send + Sync + fmt::Debug {
    /// The stage for `file`.
    fn stage(&self, file: &Config) -> gammity_config::Stage;
}

/// The extra input of [`derive`] besides the config and the link state.
#[derive(Debug, Clone, Default)]
pub struct DeriveExtra {
    /// Derivers of parts, in order.
    pub parts: Vec<Arc<dyn PartDeriver>>,
    /// The cluster's stage derivation (none outside a cluster).
    pub stage: Option<Arc<dyn StageSource>>,
    /// Inside a cluster (task 15.5): this node's id, roles and groups, which say whether the
    /// node applies a mirror rule and what its `from` stands for. [`Deriver`] sets it from
    /// the config before every derivation.
    pub cluster: Option<ClusterContext>,
}

impl DeriveExtra {
    /// This extra with the cluster context of `file`.
    #[must_use]
    pub fn with_cluster_of(mut self, file: &Config) -> Self {
        self.cluster = ClusterContext::of(file);
        self
    }
}

/// Whether `file` can derive anything at all: a mirror rule, an enabled `gammity` input or a
/// cluster. When it cannot, no snapshot is built and the overlay stays empty.
#[must_use]
pub fn is_active(file: &Config) -> bool {
    file.cluster.is_some()
        || file.link.enabled_mirrors().next().is_some()
        || file
            .streams
            .iter()
            .filter(|s| s.enabled)
            .flat_map(|s| &s.inputs)
            .any(|i| matches!(i, Input::Gammity(g) if g.enabled))
}

/// `^[a-z0-9][a-z0-9_-]{0,63}$`, the rule for stream ids.
fn valid_id(id: &str) -> bool {
    let mut chars = id.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_lowercase() || c.is_ascii_digit())
        && id.len() <= 64
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

/// Whether a catalogue entry is one rule `m` mirrors.
fn rule_matches(m: &LinkMirror, e: &LinkCatalogueEntry) -> bool {
    let hit = |s: &LinkSelector| s.matches(&e.id, e.category.as_deref(), &e.tags);
    m.include.as_ref().is_none_or(hit) && !hit(&m.exclude)
}

/// The overlay of `file` with the link state `link`. Pure: no I/O, no clock.
#[must_use]
pub fn derive(file: &Config, link: &LinkSnapshot, extra: &DeriveExtra) -> Overlay {
    let mut overlay = Overlay::default();
    let staged;
    let file = match &extra.stage {
        Some(source) => {
            overlay.stage = source.stage(file);
            let arc = Arc::new(file.clone());
            staged = gammity_config::effective::apply_stage(
                &gammity_config::effective::placed(&arc),
                &overlay.stage,
            );
            &*staged
        }
        None => file,
    };
    if is_active(file) {
        mirror_streams(file, link, extra.cluster.as_ref(), &mut overlay);
        meta_parts(file, link, &mut overlay);
        epg_parts(file, link, &mut overlay);
        preview_parts(file, link, &mut overlay);
        dvr_parts(file, link, &mut overlay);
    }
    for d in &extra.parts {
        overlay.parts.extend(d.derive(file, link));
    }
    overlay
}

/// The streams of the mirror rules: the rules this node applies, over the catalogues of the
/// upstreams they stand for (groups and nodes of the cluster included). Linear in the
/// number of catalogue entries; nothing is copied per entry except for the streams derived.
fn mirror_streams(
    file: &Config,
    link: &LinkSnapshot,
    cluster: Option<&ClusterContext>,
    overlay: &mut Overlay,
) {
    struct Found<'a> {
        rule: &'a LinkMirror,
        providers: Vec<&'a str>,
        entry: &'a LinkCatalogueEntry,
    }
    let rules: Vec<(&LinkMirror, Vec<String>)> = file
        .link
        .enabled_mirrors()
        .filter(|r| rule_applies(cluster, r))
        .map(|r| (r, rule_providers(cluster, r)))
        .collect();
    let mut found: HashMap<&str, Found<'_>> = HashMap::new();
    let mut refused: HashSet<&str> = HashSet::new();
    for (rule, from) in &rules {
        let rule: &LinkMirror = rule;
        for upstream in from {
            let Some(catalogue) = link
                .upstreams
                .get(upstream)
                .and_then(|u| u.catalogue.as_ref())
            else {
                continue;
            };
            for entry in catalogue {
                if !rule_matches(rule, entry) {
                    continue;
                }
                if !valid_id(&entry.id) {
                    if refused.insert(&entry.id) {
                        overlay.warnings.push(format!(
                            "mirror rule \"{}\": the stream id {:?} of upstream \"{upstream}\" cannot be used here",
                            rule.id, entry.id
                        ));
                    }
                    continue;
                }
                match found.get_mut(entry.id.as_str()) {
                    Some(f) if std::ptr::eq(f.rule, rule) => {
                        // `from` has no duplicates, so a provider is new unless its
                        // catalogue lists the stream twice.
                        if f.providers.last() != Some(&upstream.as_str()) {
                            f.providers.push(upstream);
                        }
                    }
                    // An earlier rule derives it.
                    Some(_) => {}
                    None => {
                        found.insert(
                            &entry.id,
                            Found {
                                rule,
                                providers: vec![upstream.as_str()],
                                entry,
                            },
                        );
                    }
                }
            }
        }
    }
    let mut found: Vec<(&str, Found<'_>)> = found.into_iter().collect();
    found.sort_unstable_by(|a, b| a.0.cmp(b.0));
    overlay.streams.reserve(found.len());
    for (id, f) in found {
        let providers: Vec<String> = f.providers.iter().map(|p| (*p).to_owned()).collect();
        let descriptor = link.descriptor(&providers, id).map(|d| &d.stream);
        let stream = derived_stream(id, f.rule, providers.clone(), f.entry, descriptor);
        overlay.streams.push(DerivedStream {
            stream,
            origin: Origin::link(
                format!("mirror rule \"{}\"", f.rule.id),
                providers,
                Some(f.rule.id.clone()),
            ),
        });
    }
}

/// An absolute `http(s)` URL, the only kind of logo that travels.
fn web_url(url: Option<&String>) -> Option<String> {
    url.filter(|u| u.starts_with("https://") || u.starts_with("http://"))
        .cloned()
}

/// One derived stream.
fn derived_stream(
    id: &str,
    rule: &LinkMirror,
    providers: Vec<String>,
    entry: &LinkCatalogueEntry,
    meta: Option<&LinkStreamMeta>,
) -> Stream {
    let input = GammityInput {
        id: DERIVED_INPUT.to_owned(),
        enabled: true,
        pnr: None,
        priority: None,
        timeout_s: None,
        from: providers,
        stream: None,
        stage: None,
        transport: gammity_config::model::LinkPull::Auto,
        latency_ms: None,
        mirror: rule.mirror,
        filter: rule.filter.clone(),
        url: None,
        peer: None,
        key: None,
        previous_key: None,
        publisher: None,
        allow_plaintext: false,
        ca: None,
    };
    let pick = |a: Option<&String>, b: &Option<String>| a.cloned().or_else(|| b.clone());
    Stream {
        id: id.to_owned(),
        name: pick(meta.and_then(|m| m.name.as_ref()), &entry.name),
        description: meta.and_then(|m| m.description.clone()),
        tags: if entry.tags.is_empty() {
            meta.map(|m| m.tags.clone()).unwrap_or_default()
        } else {
            entry.tags.clone()
        },
        category: pick(meta.and_then(|m| m.category.as_ref()), &entry.category),
        logo: web_url(meta.and_then(|m| m.logo_url.as_ref())),
        image: None,
        tvg_id: meta.and_then(|m| m.tvg_id.clone()),
        provisioned: None,
        enabled: true,
        on_demand: rule.on_demand.resolve(),
        inputs: vec![Input::Gammity(input)],
        backup: Default::default(),
        align: None,
        processing: Default::default(),
        transcode: None,
        epg: None,
        dvr: rule.dvr.clone(),
        quality: Default::default(),
        outputs: rule.outputs.clone(),
        scramble: None,
        play: rule.play.clone(),
        cluster: None,
        placement: None,
    }
}

/// The upstream's metadata for configured streams that pull over the link.
fn meta_parts(file: &Config, link: &LinkSnapshot, overlay: &mut Overlay) {
    for stream in file.streams.iter().filter(|s| s.enabled) {
        let Some(g) = stream.inputs.iter().find_map(|i| match i {
            Input::Gammity(g) if g.enabled && g.mirror.meta => Some(g),
            _ => None,
        }) else {
            continue;
        };
        let providers = providers_of(g, &stream.id, link);
        let at = g.upstream_stream(&stream.id);
        let Some((provider, d)) = providers.iter().find_map(|p| {
            link.upstreams
                .get(p)
                .filter(|u| effective_mirror(g, u).meta)
                .and_then(|u| u.descriptors.get(at))
                .map(|d| (p, d))
        }) else {
            continue;
        };
        let m = &d.stream;
        let fill = MetaFill {
            name: m.name.clone(),
            description: m.description.clone(),
            category: m.category.clone(),
            tags: m.tags.clone(),
            tvg_id: m.tvg_id.clone(),
            logo: web_url(m.logo_url.as_ref()),
        };
        if fill == MetaFill::default() {
            continue;
        }
        let shown =
            if provider.starts_with('@') && *provider == inline_upstream_id(&stream.id, &g.id) {
                "the inline upstream".to_owned()
            } else {
                format!("upstream \"{provider}\"")
            };
        overlay.parts.push(DerivedPart {
            stream: stream.id.clone(),
            part: Part::Meta(fill),
            origin: Origin::link(format!("metadata of {shown}"), vec![provider.clone()], None),
        });
    }
}

// ---- the guide ------------------------------------------------------------------------

/// How long a derived guide source waits before it asks the upstream again when nothing told
/// it to (the upstream's watch tells it sooner).
const EPG_REFRESH_S: u32 = 3600;

/// The id of the derived EPG source that mirrors the guide of upstream `upstream`. It starts
/// with `_`, which no configured source id may, so it never clashes with one. The anonymous
/// upstream of an inline `gammity` input (`@stream/input`) gets `_link_inline.stream.input`.
#[must_use]
pub fn epg_source_id(upstream: &str) -> String {
    match upstream.strip_prefix('@') {
        Some(inline) => format!("_link_inline.{}", inline.replace('/', ".")),
        None => format!("_link_{upstream}"),
    }
}

/// The character set a descriptor names (`utf-8`, `iso-8859-1`, `iso-6937`).
#[must_use]
pub fn epg_charset(name: &str) -> Option<EpgCharset> {
    match name {
        "utf-8" => Some(EpgCharset::Utf8),
        "iso-8859-1" => Some(EpgCharset::Iso8859_1),
        "iso-6937" => Some(EpgCharset::Iso6937),
        _ => None,
    }
}

/// The guide one `gammity` input mirrors.
struct MirroredEpg {
    /// The upstream that provides it (the first provider with a guide for the stream).
    upstream: String,
    /// The section for the stream.
    epg: StreamEpg,
}

/// The `epg` section a stream `own` with the `gammity` input `g` gets from its upstream, when
/// the upstream says it has a guide for the stream. `tvg` is the guide id the stream has
/// itself (`tvg_id`).
fn mirrored_epg(
    g: &GammityInput,
    own: &str,
    tvg: Option<&str>,
    link: &LinkSnapshot,
) -> Option<MirroredEpg> {
    if !g.enabled || !g.mirror.epg {
        return None;
    }
    let at = g.upstream_stream(own);
    let (upstream, descriptor, block, mirror) =
        providers_of(g, own, link).into_iter().find_map(|p| {
            let up = link.upstreams.get(&p)?;
            let mirror = effective_mirror(g, up);
            if !mirror.epg {
                return None;
            }
            let descriptor = up.descriptors.get(at)?;
            let block = descriptor.epg.as_ref().filter(|b| !b.channel.is_empty())?;
            Some((p, descriptor, block, mirror))
        })?;
    // The id the stream has in the playlist (`tvg-id`): its own, the upstream's (with
    // `mirror.meta`), else its id. The export writes the channel under it.
    let tvg = tvg
        .or(if mirror.meta {
            descriptor.stream.tvg_id.as_deref()
        } else {
            None
        })
        .unwrap_or(own);
    // A transport stream that carries EIT already is passed on: generating our own would send
    // two tables for the service. Unless this server's own filter on the input refuses some
    // of that EIT (task 15L.13): then the EIT is generated here, whole.
    use gammity_config::model::TableKind;
    let arrives =
        g.filter.passes_table(TableKind::EitPf) && g.filter.passes_table(TableKind::EitSchedule);
    let off = (block.eit_in_ts && arrives).then_some(false);
    Some(MirroredEpg {
        epg: StreamEpg {
            source: epg_source_id(&upstream),
            channel: block.channel.clone(),
            xmltv_id: (tvg != block.channel).then(|| tvg.to_owned()),
            language: Some(block.language.clone()).filter(|l| !l.is_empty()),
            present_following: off,
            schedule: off,
            schedule_days: Some(block.days).filter(|d| (1..=14).contains(d)),
            charset: block.charset.as_deref().and_then(epg_charset),
            max_bitrate_kbps: None,
        },
        upstream,
    })
}

/// The derived EPG source of `upstream` (`None` only for a URL that cannot be a source).
fn epg_source(upstream: &str, url: &str) -> Option<EpgSource> {
    serde_json::from_value(serde_json::json!({
        "id": epg_source_id(upstream),
        "type": "xmltv",
        "url": format!("{}{}/epg.xml.gz", url.trim_end_matches('/'), super::PREFIX),
        "link": upstream,
        "refresh_s": EPG_REFRESH_S,
    }))
    .ok()
}

/// The guide of the upstreams for the streams that mirror it, and the sources that carry it.
fn epg_parts(file: &Config, link: &LinkSnapshot, overlay: &mut Overlay) {
    // The upstreams at least one stream needs, by source id.
    let mut needed: BTreeMap<String, String> = BTreeMap::new();
    let mut parts = Vec::new();
    for stream in file.streams.iter().filter(|s| s.enabled && s.epg.is_none()) {
        let Some(m) = stream.inputs.iter().find_map(|i| match i {
            Input::Gammity(g) => mirrored_epg(g, &stream.id, stream.tvg_id.as_deref(), link),
            _ => None,
        }) else {
            continue;
        };
        needed.insert(m.epg.source.clone(), m.upstream.clone());
        parts.push(DerivedPart {
            stream: stream.id.clone(),
            origin: epg_origin(&m.upstream),
            part: Part::Epg(m.epg),
        });
    }
    // The streams of the mirror rules carry their section themselves.
    for derived in &mut overlay.streams {
        let stream = &mut derived.stream;
        let Some(m) = stream.inputs.iter().find_map(|i| match i {
            Input::Gammity(g) => mirrored_epg(g, &stream.id, stream.tvg_id.as_deref(), link),
            _ => None,
        }) else {
            continue;
        };
        needed.insert(m.epg.source.clone(), m.upstream.clone());
        stream.epg = Some(m.epg);
    }
    overlay.parts.extend(parts);
    for (id, upstream) in needed {
        let url = link
            .upstreams
            .get(&upstream)
            .map(|u| u.url.as_str())
            .unwrap_or_default();
        if let Some(source) = epg_source(&upstream, url) {
            debug_assert_eq!(source.id, id);
            overlay.epg_sources.push(DerivedEpgSource {
                source,
                origin: epg_origin(&upstream),
            });
        }
    }
}

fn epg_origin(upstream: &str) -> Origin {
    let shown = if upstream.starts_with('@') {
        "the inline upstream".to_owned()
    } else {
        format!("upstream \"{upstream}\"")
    };
    Origin::link(format!("guide of {shown}"), vec![upstream.to_owned()], None)
}

// ---- the preview ----------------------------------------------------------------------

/// The id of the derived preview output. A stream that has an output with this id keeps it.
pub const PREVIEW_OUTPUT: &str = "preview";

/// The upstream whose picture the stream `own` with the `gammity` input `g` shows: the first
/// provider whose descriptor for the stream has a `preview` block, when the input mirrors it.
fn mirrored_preview(g: &GammityInput, own: &str, link: &LinkSnapshot) -> Option<String> {
    if !g.enabled || !g.mirror.preview {
        return None;
    }
    let at = g.upstream_stream(own);
    providers_of(g, own, link).into_iter().find(|p| {
        link.upstreams.get(p).is_some_and(|u| {
            effective_mirror(g, u).preview
                && u.descriptors.get(at).is_some_and(|d| d.preview.is_some())
        })
    })
}

/// The output that shows the upstream's picture.
fn preview_output() -> Option<Output> {
    serde_json::from_value(serde_json::json!({
        "type": "preview",
        "id": PREVIEW_OUTPUT,
        "source": "link",
    }))
    .ok()
}

/// Whether a stream with `outputs` may get the derived preview output: it has no preview
/// output of its own (enabled or not) and nothing else uses the id.
fn takes_preview(outputs: &[Output]) -> bool {
    !outputs
        .iter()
        .any(|o| matches!(o, Output::Preview(_)) || o.id() == PREVIEW_OUTPUT)
}

/// The preview of the upstreams for the streams that mirror it.
fn preview_parts(file: &Config, link: &LinkSnapshot, overlay: &mut Overlay) {
    let Some(output) = preview_output() else {
        return;
    };
    let origin = |upstream: &str| {
        let shown = if upstream.starts_with('@') {
            "the inline upstream".to_owned()
        } else {
            format!("upstream \"{upstream}\"")
        };
        Origin::link(
            format!("preview of {shown}"),
            vec![upstream.to_owned()],
            None,
        )
    };
    for stream in file
        .streams
        .iter()
        .filter(|s| s.enabled && takes_preview(&s.outputs))
    {
        let Some(upstream) = stream.inputs.iter().find_map(|i| match i {
            Input::Gammity(g) => mirrored_preview(g, &stream.id, link),
            _ => None,
        }) else {
            continue;
        };
        overlay.parts.push(DerivedPart {
            stream: stream.id.clone(),
            origin: origin(&upstream),
            part: Part::Output(output.clone()),
        });
    }
    // The streams of the mirror rules carry their outputs themselves.
    for derived in &mut overlay.streams {
        let stream = &mut derived.stream;
        if !takes_preview(&stream.outputs) {
            continue;
        }
        let wanted = stream.inputs.iter().any(|i| match i {
            Input::Gammity(g) => mirrored_preview(g, &stream.id, link).is_some(),
            _ => false,
        });
        if wanted {
            stream.outputs.push(output.clone());
        }
    }
}

// ---- catch-up -------------------------------------------------------------------------

/// The `dvr` section of a stream whose catch-up is relayed from its upstream: no archive of
/// its own (`enabled: false`), every catch-up request relayed (`sync.mode: "proxy"`) from
/// the upstreams of its `gammity` inputs.
#[must_use]
pub fn proxy_dvr() -> StreamDvr {
    StreamDvr {
        enabled: false,
        sync: Some(DvrSync {
            from: DvrSyncFrom::default(),
            mode: DvrSyncMode::Proxy,
        }),
        ..StreamDvr::default()
    }
}

/// The `dvr` section of a stream that keeps a copy of its upstream's archive
/// (`mirror.dvr: "mirror"`, task 15L.9): an archive of its own (`enabled: true`) that the
/// mirror fills (`sync.mode: "mirror"`), kept as long as the upstream keeps its own
/// (`retention_h` of the descriptor, [`MIRROR_RETENTION_H`] when it names none).
#[must_use]
pub fn mirror_dvr(retention_h: Option<u32>) -> StreamDvr {
    StreamDvr {
        enabled: true,
        retention_h: Some(retention_h.unwrap_or(MIRROR_RETENTION_H)),
        sync: Some(DvrSync {
            from: DvrSyncFrom::default(),
            mode: DvrSyncMode::Mirror,
        }),
        ..StreamDvr::default()
    }
}

/// The retention of a derived mirror whose upstream names none (it limits its archive by size
/// only): a week.
pub const MIRROR_RETENTION_H: u32 = 168;

/// The upstream whose catch-up the stream `own` with the `gammity` input `g` takes over and
/// the section that does it: the first provider whose descriptor for the stream has a `dvr`
/// block, when the input mirrors it as `proxy` or `mirror`. (A mirror whose upstream does not
/// share the raw archive is derived all the same: its status says `not_shared`, and it never
/// relays instead.)
fn mirrored_dvr(g: &GammityInput, own: &str, link: &LinkSnapshot) -> Option<(String, StreamDvr)> {
    if !g.enabled || g.mirror.dvr == GammityDvrMirror::Off {
        return None;
    }
    let at = g.upstream_stream(own);
    providers_of(g, own, link).into_iter().find_map(|p| {
        let up = link.upstreams.get(&p)?;
        let dvr = effective_mirror(g, up).dvr;
        if dvr == GammityDvrMirror::Off {
            return None;
        }
        let block = up.descriptors.get(at)?.dvr.as_ref()?;
        let section = match dvr {
            GammityDvrMirror::Mirror => mirror_dvr(block.retention_h),
            _ => proxy_dvr(),
        };
        Some((p, section))
    })
}

/// The catch-up of the upstreams for the streams that relay or mirror it.
fn dvr_parts(file: &Config, link: &LinkSnapshot, overlay: &mut Overlay) {
    let origin = |upstream: &str| {
        let shown = if upstream.starts_with('@') {
            "the inline upstream".to_owned()
        } else {
            format!("upstream \"{upstream}\"")
        };
        Origin::link(
            format!("catch-up of {shown}"),
            vec![upstream.to_owned()],
            None,
        )
    };
    for stream in file.streams.iter().filter(|s| s.enabled && s.dvr.is_none()) {
        let Some((upstream, section)) = stream.inputs.iter().find_map(|i| match i {
            Input::Gammity(g) => mirrored_dvr(g, &stream.id, link),
            _ => None,
        }) else {
            continue;
        };
        overlay.parts.push(DerivedPart {
            stream: stream.id.clone(),
            origin: origin(&upstream),
            part: Part::Dvr(section),
        });
    }
    // The streams of the mirror rules carry their section themselves (a rule's own `dvr`
    // wins).
    for derived in &mut overlay.streams {
        let stream = &mut derived.stream;
        if stream.dvr.is_some() {
            continue;
        }
        let wanted = stream.inputs.iter().find_map(|i| match i {
            Input::Gammity(g) => mirrored_dvr(g, &stream.id, link),
            _ => None,
        });
        if let Some((_, section)) = wanted {
            stream.dvr = Some(section);
        }
    }
}

// ---- the task -------------------------------------------------------------------------

struct DeriverInner {
    store: ConfigStore,
    link: LinkState,
    extra: Mutex<DeriveExtra>,
    /// Serialises derivations.
    running: Mutex<()>,
    /// The overlay counter the runtime has applied last.
    applied: watch::Sender<u64>,
    /// The warnings logged last (logged again only when they appear anew).
    logged: Mutex<Vec<String>>,
}

impl fmt::Debug for DeriverInner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DeriverInner")
    }
}

/// Keeps the store's overlay in line with the config and the link state. Cheap to clone.
#[derive(Debug, Clone)]
pub struct Deriver {
    inner: Arc<DeriverInner>,
}

impl Deriver {
    /// A deriver for the config of `store` and the link state `link`.
    #[must_use]
    pub fn new(store: ConfigStore, link: LinkState) -> Self {
        Self {
            inner: Arc::new(DeriverInner {
                store,
                link,
                extra: Mutex::new(DeriveExtra::default()),
                running: Mutex::new(()),
                applied: watch::channel(0).0,
                logged: Mutex::new(Vec::new()),
            }),
        }
    }

    /// Replaces the extra derivers (the mirrored facilities, the cluster, tests).
    pub fn set_extra(&self, extra: DeriveExtra) {
        *self
            .inner
            .extra
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = extra;
    }

    /// Sets the cluster's stage derivation (task 15.7).
    pub fn set_stage(&self, stage: Arc<dyn StageSource>) {
        self.inner
            .extra
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .stage = Some(stage);
    }

    /// Derives now and sets the overlay. Returns whether the overlay changed and when the
    /// next stream that left a catalogue expires. Pure computation plus one swap; safe to
    /// call from the run loop.
    pub fn refresh_now(&self) -> (bool, Option<Duration>) {
        let _running = self
            .inner
            .running
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let store = &self.inner.store;
        let extra_base = self
            .inner
            .extra
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        // The file may change while the overlay is derived: the overlay is only set for the
        // file it was derived from (derive again otherwise).
        let (changed, next, streams, parts) = loop {
            let file = store.config();
            // The cluster part comes from the file the overlay is derived for (the shared
            // config moves it at run time).
            let extra = extra_base.clone().with_cluster_of(&file);
            if !is_active(&file) && extra.parts.is_empty() && extra.stage.is_none() {
                let current = store.overlay();
                if current.is_empty() && current.warnings.is_empty() {
                    return (false, None);
                }
                match store.set_overlay_for(&file, Overlay::default()) {
                    Some(changed) => return (changed, None),
                    None => continue,
                }
            }
            let snap = self.inner.link.snapshot();
            let overlay = derive(&file, &snap, &extra);
            let (streams, parts) = (overlay.streams.len(), overlay.parts.len());
            if let Some(changed) = store.set_overlay_for(&file, overlay) {
                break (changed, snap.next_expiry, streams, parts);
            }
        };
        if changed {
            // Warnings (of the derivation and of the merge) are logged once, when they appear.
            let state = store.effective_state();
            let mut logged = self
                .inner
                .logged
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            for w in &state.markers.warnings {
                if !logged.contains(w) {
                    tracing::warn!("link: {w}");
                }
            }
            logged.clone_from(&state.markers.warnings);
            tracing::info!(
                derived_streams = streams,
                derived_parts = parts,
                "derived config changed"
            );
        }
        (changed, next)
    }

    /// The runtime applied the effective config of overlay counter `generation`.
    pub fn mark_applied(&self, generation: u64) {
        self.inner
            .applied
            .send_modify(|n| *n = (*n).max(generation));
    }

    /// Waits until the runtime applied overlay counter `generation` (false after `timeout`).
    pub async fn wait_applied(&self, generation: u64, timeout: Duration) -> bool {
        let mut rx = self.inner.applied.subscribe();
        tokio::time::timeout(timeout, rx.wait_for(|n| *n >= generation))
            .await
            .is_ok_and(|r| r.is_ok())
    }

    /// A play request for a path nobody serves: reads the mirrored catalogues again (at
    /// most once a second), derives, and waits until the runtime applied a changed overlay.
    /// True when the request is worth trying again.
    pub async fn play_miss(&self) -> bool {
        if self
            .inner
            .store
            .config()
            .link
            .enabled_mirrors()
            .next()
            .is_none()
        {
            return false;
        }
        let overlay = || *self.inner.store.overlay_changes().borrow();
        // Taken first: the background deriver, woken by the fresh catalogue, may set the new
        // overlay before this request derives itself.
        let before = overlay();
        if self
            .inner
            .link
            .refresh_mirrors(Duration::from_secs(2))
            .await
        {
            self.refresh_now();
        }
        let now = overlay();
        let applied = *self.inner.applied.borrow();
        // Something new since this request came in, or a change that another request (or
        // the background deriver) made and the runtime has not applied yet.
        if now != before || applied < now {
            return self.wait_applied(now, Duration::from_secs(3)).await;
        }
        false
    }

    /// Follows the link state until `cancel`: derives when it moved (at most once per
    /// [`DEBOUNCE`]) and when a stream that left a catalogue expires.
    pub fn spawn(&self, cancel: CancellationToken) {
        let this = self.clone();
        let mut changes = self.inner.link.changes();
        tokio::spawn(async move {
            let mut last: Option<Instant> = None;
            let mut expiry: Option<Instant> = None;
            loop {
                tokio::select! {
                    () = cancel.cancelled() => return,
                    changed = changes.changed() => {
                        if changed.is_err() {
                            return;
                        }
                    }
                    () = sleep_until(expiry) => {}
                }
                if let Some(at) = last {
                    let wait = DEBOUNCE.saturating_sub(at.elapsed());
                    if !wait.is_zero() {
                        tokio::select! {
                            () = cancel.cancelled() => return,
                            () = tokio::time::sleep(wait) => {}
                        }
                    }
                }
                changes.borrow_and_update();
                let (_, next) = this.refresh_now();
                last = Some(Instant::now());
                expiry = next.map(|d| Instant::now() + d + Duration::from_millis(50));
            }
        });
    }
}

#[async_trait::async_trait]
impl crate::play::PlayMiss for Deriver {
    async fn refresh(&self) -> bool {
        self.play_miss().await
    }
}

/// Sleeps until `at`, or forever without one.
async fn sleep_until(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// Counts how many streams each rule derives, for `GET /api/v1/link`.
#[must_use]
pub fn streams_per_rule(markers: &gammity_config::Markers) -> HashMap<String, usize> {
    let mut out = HashMap::new();
    for origin in markers.streams.values() {
        if let Some(rule) = &origin.rule {
            *out.entry(rule.clone()).or_insert(0) += 1;
        }
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod ceiling_tests;
#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod cluster_tests;
#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod epg_tests;
#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod preview_tests;

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod dvr_tests;
#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests;
