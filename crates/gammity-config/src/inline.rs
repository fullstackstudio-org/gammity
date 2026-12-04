//! Inline stream transcoding (AD-75): the lowering of `streams[].transcode`.
//!
//! A stream with an enabled `transcode` section is what the operator sees and edits: one id,
//! one page, the same play URLs as before transcoding was switched on. The runtime does not
//! know such a stream. [`lower`] turns it into the entities the engine already runs
//! (AD-34..AD-36), with reserved internal ids:
//!
//! ```text
//! streams[] { id: "npo1", inputs, processing, transcode { renditions: [hd, sd] }, outputs }
//!   | lower()
//! stream     npo1~source     inputs, backup, align, the input side of processing     (hidden)
//! transcoder npo1~transcode  source npo1~source, renditions hd, sd            (hidden)
//! stream     npo1            transcode input (hd), outputs, ladder variants   (the stream)
//! stream     npo1~sd         transcode input (sd), member outputs             (hidden)
//! ```
//!
//! The first rendition is the **primary** one and keeps the stream's id; the other parts are
//! `<stream>~<part>`. A `~` never occurs in a configured id, so these ids cannot clash with
//! configured ones. The [`InlineMap`] that comes with the lowered config says which lowered
//! entity belongs to which stream, and maps validation paths of the lowered config back to
//! paths of the file.
//!
//! The lowering is pure, deterministic and total (it never fails; what is invalid is reported
//! by validation). Without an enabled `transcode` section it returns the same `Arc`, and it is
//! idempotent: a lowered config has no `transcode` sections left.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

pub mod convert;

pub use convert::{
    Blocker, BlockerCode, Change, Content, Conversion, ConvertError, ConvertOptions, Note,
    NoteCode, Target, to_inline, to_inline_with, to_standalone, to_standalone_with, url_map,
};

use crate::ids::is_valid_id;
use crate::model::{
    Config, FallbackInput, FallbackSource, Input, Output, Processing, Stream, StreamCluster,
    StreamTranscode, TranscodeFallback, TranscodeInput, TranscodeRecord, Transcoder,
    TranscoderPlacement, Video,
};

/// The separator between a stream id and the part of an inline stream.
pub const SEPARATOR: char = '~';
/// The part name (and the `outputs[].rendition` value) of the stream before transcoding.
pub const SOURCE: &str = "source";
/// The part name of the transcoder of an inline stream.
pub const TRANSCODE: &str = "transcode";
/// Rendition ids an inline stream cannot use: they name other parts, or every rendition.
pub const RESERVED_RENDITIONS: [&str; 3] = [SOURCE, TRANSCODE, "all"];
/// The id of the internal input of a rendition stream.
pub const INPUT_ID: &str = "transcode";
/// The id of the internal fallback input of a rendition stream (AD-75a).
pub const FALLBACK_INPUT_ID: &str = "fallback";

/// The internal id of part `part` of stream `parent`: `<parent>~<part>`.
#[must_use]
pub fn part_id(parent: &str, part: &str) -> String {
    format!("{parent}{SEPARATOR}{part}")
}

/// The parent stream and the part of internal id `id` (`"npo1~sd"` -> `("npo1", "sd")`);
/// `None` for an id without the separator (a configured id, or the primary rendition).
///
/// Internal ids are built from validated ids and the fixed separator only, and a configured id
/// can never contain the separator, so this is exact without the [`InlineMap`]. The runtime
/// uses it where a part must act for its parent (the archive name, the owning stream of a
/// transcoder) and no map is at hand.
#[must_use]
pub fn split_part(id: &str) -> Option<(&str, &str)> {
    id.split_once(SEPARATOR)
}

/// The stream id `id` belongs to: the parent of an internal id, else `id` itself.
#[must_use]
pub fn owner_id(id: &str) -> &str {
    split_part(id).map_or(id, |(parent, _)| parent)
}

/// One rendition of an inline stream and the lowered stream that carries it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineRendition {
    /// The rendition id.
    pub id: String,
    /// The lowered stream: the parent id for the primary rendition, else `<parent>~<id>`.
    pub stream: String,
}

/// The lowered entities of one inline stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineStream {
    /// The stream id as configured.
    pub parent: String,
    /// Its index in `streams[]` of the file (the primary rendition has the same index in the
    /// lowered config).
    pub file_index: usize,
    /// The stream before the transcoder: `<parent>~source`.
    pub source: String,
    /// The transcoder: `<parent>~transcode`.
    pub transcoder: String,
    /// The renditions that have a stream, primary first.
    pub renditions: Vec<InlineRendition>,
    /// The transcoder's placement is not configured but defaults to the ingest group of the
    /// stream's placement.
    pub placement_defaulted: bool,
}

impl InlineStream {
    /// The lowered stream ids of this stream: primary, source, the other renditions.
    #[must_use]
    pub fn parts(&self) -> Vec<&str> {
        let mut out = Vec::with_capacity(self.renditions.len() + 1);
        out.extend(self.renditions.first().map(|r| r.stream.as_str()));
        out.push(self.source.as_str());
        out.extend(self.renditions.iter().skip(1).map(|r| r.stream.as_str()));
        out
    }
}

/// The role of a lowered entity of an inline stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role<'a> {
    /// The stream before transcoding.
    Source,
    /// A rendition stream; `primary` is the one that keeps the stream's id.
    Rendition {
        /// The rendition id.
        rendition: &'a str,
        /// Whether it is the primary (first) rendition.
        primary: bool,
    },
    /// The transcoder.
    Transcoder,
}

/// Where a lowered stream comes from, for mapping paths.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PartIndex {
    group: usize,
    /// `None` for the source, else the index of the rendition in `renditions`.
    rendition: Option<usize>,
    /// The file index (in the parent's `outputs`) of every lowered output.
    outputs: Vec<usize>,
}

/// Which lowered entities belong to which inline stream (AD-75), and the mapping of lowered
/// validation paths back to the file. Empty when nothing is transcoded inline.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InlineMap {
    streams: Vec<InlineStream>,
    /// Lowered stream index -> its part.
    stream_parts: BTreeMap<usize, PartIndex>,
    /// Lowered transcoder index -> the inline stream it belongs to.
    transcoders: BTreeMap<usize, usize>,
}

impl InlineMap {
    /// Whether no stream is transcoded inline.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.streams.is_empty()
    }

    /// The inline streams, in file order.
    #[must_use]
    pub fn streams(&self) -> &[InlineStream] {
        &self.streams
    }

    /// The inline stream `parent`.
    #[must_use]
    pub fn stream(&self, parent: &str) -> Option<&InlineStream> {
        self.streams.iter().find(|s| s.parent == parent)
    }

    /// The inline stream a lowered stream or transcoder `id` belongs to (the primary rendition
    /// belongs to the stream with its own id).
    #[must_use]
    pub fn parent_of(&self, id: &str) -> Option<&str> {
        self.owner(id).map(|(s, _)| s.parent.as_str())
    }

    /// The lowered stream ids of `parent`: primary, source, the other renditions. Empty when
    /// `parent` is not transcoded inline.
    #[must_use]
    pub fn parts(&self, parent: &str) -> Vec<&str> {
        self.stream(parent)
            .map(InlineStream::parts)
            .unwrap_or_default()
    }

    /// The role of lowered stream or transcoder `id`.
    #[must_use]
    pub fn role(&self, id: &str) -> Option<Role<'_>> {
        self.owner(id).map(|(_, role)| role)
    }

    /// The source part of `parent`.
    #[must_use]
    pub fn source(&self, parent: &str) -> Option<&str> {
        self.stream(parent).map(|s| s.source.as_str())
    }

    /// The transcoder of `parent`.
    #[must_use]
    pub fn transcoder(&self, parent: &str) -> Option<&str> {
        self.stream(parent).map(|s| s.transcoder.as_str())
    }

    /// Whether `id` is an internal id (a part other than the primary rendition, or a
    /// transcoder): never shown as an entity of its own.
    #[must_use]
    pub fn is_hidden(&self, id: &str) -> bool {
        matches!(
            self.role(id),
            Some(Role::Source | Role::Transcoder | Role::Rendition { primary: false, .. })
        )
    }

    /// The internal stream and transcoder ids, for the one allowance of validation.
    #[must_use]
    pub fn hidden_ids(&self) -> HashSet<&str> {
        let mut out = HashSet::new();
        for s in &self.streams {
            out.insert(s.source.as_str());
            out.insert(s.transcoder.as_str());
            for r in s.renditions.iter().skip(1) {
                out.insert(r.stream.as_str());
            }
        }
        out
    }

    fn owner(&self, id: &str) -> Option<(&InlineStream, Role<'_>)> {
        self.streams.iter().find_map(|s| {
            if s.source == id {
                return Some((s, Role::Source));
            }
            if s.transcoder == id {
                return Some((s, Role::Transcoder));
            }
            s.renditions
                .iter()
                .enumerate()
                .find(|(_, r)| r.stream == id)
                .map(|(k, r)| {
                    (
                        s,
                        Role::Rendition {
                            rendition: r.id.as_str(),
                            primary: k == 0,
                        },
                    )
                })
        })
    }

    /// Whether `path` (of the lowered config) is in the internal `transcode` input of a
    /// rendition stream: generated, so nothing there is the operator's to fix.
    #[must_use]
    pub fn is_internal_input(&self, path: &str) -> bool {
        indexed(path, "streams").is_some_and(|(n, rest)| {
            self.stream_parts
                .get(&n)
                .is_some_and(|p| p.rendition.is_some() && rest.starts_with(".inputs"))
        })
    }

    /// Whether `path` (of the lowered config) is in the placement of a transcoder that
    /// defaults to the ingest group of its stream.
    #[must_use]
    pub fn is_defaulted_placement(&self, path: &str) -> bool {
        indexed(path, "transcoders").is_some_and(|(n, rest)| {
            rest.starts_with(".placement")
                && self
                    .transcoders
                    .get(&n)
                    .is_some_and(|g| self.streams[*g].placement_defaulted)
        })
    }

    /// The path in the file of `path` in the lowered config. Paths outside the lowered
    /// entities come back unchanged.
    #[must_use]
    pub fn file_path(&self, path: &str) -> String {
        if let Some((n, rest)) = indexed(path, "streams")
            && let Some(part) = self.stream_parts.get(&n)
        {
            let base = format!("streams[{}]", self.streams[part.group].file_index);
            if let Some((k, tail)) = rest.strip_prefix('.').and_then(|r| indexed(r, "outputs")) {
                let file_k = part.outputs.get(k).copied().unwrap_or(k);
                // `variants` of a ladder are generated: the output itself is the place.
                let tail = if tail.starts_with(".variants") {
                    ""
                } else {
                    tail
                };
                return format!("{base}.outputs[{file_k}]{tail}");
            }
            if let Some(r) = part.rendition
                && rest.starts_with(".inputs")
            {
                return format!("{base}.transcode.renditions[{r}]");
            }
            return format!("{base}{rest}");
        }
        if let Some((n, rest)) = indexed(path, "transcoders")
            && let Some(group) = self.transcoders.get(&n)
        {
            let s = &self.streams[*group];
            let base = format!("streams[{}]", s.file_index);
            return if rest == ".id" {
                format!("{base}.id")
            } else if rest.starts_with(".source") {
                base
            } else if rest.starts_with(".enabled") {
                format!("{base}.enabled")
            } else if s.placement_defaulted && rest.starts_with(".placement") {
                format!("{base}.transcode.placement")
            } else {
                format!("{base}.transcode{rest}")
            };
        }
        path.to_owned()
    }

    /// `text` (a validation message about the lowered config) in the words of the file: the
    /// lowered paths in it are mapped with [`InlineMap::file_path`], and quoted internal ids
    /// become a description (`"npo1~sd"` -> `"npo1 (rendition sd)"`).
    #[must_use]
    pub fn file_text(&self, text: &str) -> String {
        if self.is_empty() {
            return text.to_owned();
        }
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(at) = next_path(rest) {
            out.push_str(&rest[..at]);
            let token_len = rest[at..]
                .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '[' | ']')))
                .unwrap_or(rest.len() - at);
            let mut token = &rest[at..at + token_len];
            // A sentence may end right after a path.
            while let Some(t) = token.strip_suffix('.') {
                token = t;
            }
            out.push_str(&self.file_path(token));
            rest = &rest[at + token.len()..];
        }
        out.push_str(rest);
        let mut labels: Vec<(String, String)> = Vec::new();
        for s in &self.streams {
            labels.push((s.source.clone(), format!("{} (source)", s.parent)));
            labels.push((s.transcoder.clone(), format!("{} (transcoder)", s.parent)));
            for r in s.renditions.iter().skip(1) {
                labels.push((
                    r.stream.clone(),
                    format!("{} (rendition {})", s.parent, r.id),
                ));
            }
        }
        for (id, label) in labels {
            out = out.replace(&format!("\"{id}\""), &format!("\"{label}\""));
        }
        out
    }
}

/// The start of the next `streams[` or `transcoders[` path in `text` that is not part of a
/// longer key (such as `link.upstreams[`).
fn next_path(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut from = 0;
    loop {
        let candidates = ["streams[", "transcoders["]
            .iter()
            .filter_map(|k| text[from..].find(k).map(|at| from + at));
        let at = candidates.min()?;
        let starts_word = at == 0 || {
            let b = bytes[at - 1];
            !(b.is_ascii_alphanumeric() || b == b'_' || b == b'.')
        };
        if starts_word {
            return Some(at);
        }
        from = at + 1;
    }
}

/// `key[N]rest` -> `(N, rest)`.
fn indexed<'a>(path: &'a str, key: &str) -> Option<(usize, &'a str)> {
    let rest = path.strip_prefix(key)?.strip_prefix('[')?;
    let end = rest.find(']')?;
    let n = rest[..end].parse().ok()?;
    Some((n, &rest[end + 1..]))
}

/// A config with its inline streams lowered, and the map of what was lowered.
#[derive(Debug, Clone)]
pub struct Lowered {
    /// The lowered config: the input itself when nothing is transcoded inline.
    pub config: Arc<Config>,
    /// What was lowered.
    pub map: Arc<InlineMap>,
}

/// Lowers every stream with an enabled `transcode` section (AD-75). Pure, deterministic and
/// total. Without such a stream the result is `file` itself (the same `Arc`).
#[must_use]
pub fn lower(file: &Arc<Config>) -> Lowered {
    match lower_config(file) {
        Some((config, map)) => Lowered {
            config: Arc::new(config),
            map: Arc::new(map),
        },
        None => Lowered {
            config: Arc::clone(file),
            map: Arc::new(InlineMap::default()),
        },
    }
}

/// The lowering of `file` ([`lower`]); `None` when nothing is transcoded inline.
#[must_use]
pub fn lower_config(file: &Config) -> Option<(Config, InlineMap)> {
    let lowerable = |s: &Stream| {
        s.inline_transcode()
            .is_some_and(|t| !t.effective_renditions(file).is_empty())
    };
    if !file.streams.iter().any(lowerable) {
        return None;
    }
    let mut config = file.clone();
    let mut map = InlineMap::default();
    let mut appended: Vec<(Stream, PartIndex)> = Vec::new();
    let mut transcoders: Vec<Transcoder> = Vec::new();
    for (i, s) in file.streams.iter().enumerate() {
        let Some(t) = s.inline_transcode().filter(|_| lowerable(s)) else {
            continue;
        };
        let group = map.streams.len();
        let lowered = lower_stream(file, s, t);
        map.streams.push(InlineStream {
            parent: s.id.clone(),
            file_index: i,
            source: lowered.source.0.id.clone(),
            transcoder: lowered.transcoder.id.clone(),
            renditions: lowered
                .renditions
                .iter()
                .map(|(rid, stream, _)| InlineRendition {
                    id: rid.clone(),
                    stream: stream.id.clone(),
                })
                .collect(),
            placement_defaulted: lowered.placement_defaulted,
        });
        let mut renditions = lowered.renditions.into_iter().enumerate();
        if let Some((_, (_, primary, outputs))) = renditions.next() {
            config.streams[i] = primary;
            map.stream_parts.insert(
                i,
                PartIndex {
                    group,
                    rendition: Some(0),
                    outputs,
                },
            );
        }
        let (source, source_outputs) = lowered.source;
        appended.push((
            source,
            PartIndex {
                group,
                rendition: None,
                outputs: source_outputs,
            },
        ));
        for (k, (_, stream, outputs)) in renditions {
            appended.push((
                stream,
                PartIndex {
                    group,
                    rendition: Some(k),
                    outputs,
                },
            ));
        }
        transcoders.push(lowered.transcoder);
    }
    for (stream, part) in appended {
        map.stream_parts.insert(config.streams.len(), part);
        config.streams.push(stream);
    }
    for (group, t) in transcoders.into_iter().enumerate() {
        map.transcoders.insert(config.transcoders.len(), group);
        config.transcoders.push(t);
    }
    Some((config, map))
}

/// The lowered entities of one stream.
struct LoweredStream {
    /// The source part and the file index of each of its outputs.
    source: (Stream, Vec<usize>),
    transcoder: Transcoder,
    /// `(rendition id, stream, file index of each output)`, primary first.
    renditions: Vec<(String, Stream, Vec<usize>)>,
    placement_defaulted: bool,
}

/// The renditions of `t` that get a stream of their own: the first (the primary, always), then
/// every later one with a valid, unreserved id that is not taken yet.
fn rendition_ids(config: &Config, t: &StreamTranscode) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for (k, r) in t.effective_renditions(config).iter().enumerate() {
        let usable = k == 0
            || (is_valid_id(&r.id)
                && !RESERVED_RENDITIONS.contains(&r.id.as_str())
                && !out.contains(&r.id));
        if usable {
            out.push(r.id.clone());
        }
    }
    out
}

/// A part of `s` with the fields every part shares (`enabled`, `on_demand`, `play`, the nodes
/// of `cluster`) and nothing else.
fn bare_part(s: &Stream, id: String) -> Stream {
    Stream {
        id,
        name: None,
        description: None,
        tags: Vec::new(),
        category: None,
        logo: None,
        image: None,
        tvg_id: None,
        provisioned: None,
        enabled: s.enabled,
        on_demand: s.on_demand.clone(),
        inputs: Vec::new(),
        backup: crate::model::Backup::default(),
        align: None,
        processing: Processing::default(),
        transcode: None,
        epg: None,
        dvr: None,
        quality: crate::model::StreamQuality::default(),
        outputs: Vec::new(),
        scramble: None,
        play: s.play.clone(),
        cluster: s
            .cluster
            .as_ref()
            .filter(|c| !c.nodes.is_empty())
            .map(|c| StreamCluster {
                nodes: c.nodes.clone(),
                ..StreamCluster::default()
            }),
        placement: None,
    }
}

fn lower_stream(config: &Config, s: &Stream, t: &StreamTranscode) -> LoweredStream {
    let source_id = part_id(&s.id, SOURCE);
    let transcoder_id = part_id(&s.id, TRANSCODE);
    let ids = rendition_ids(config, t);
    let p = &s.processing;

    // The stream before the transcoder: inputs, redundancy and the input side of processing.
    let mut source = bare_part(s, source_id.clone());
    source.inputs.clone_from(&s.inputs);
    source.backup = s.backup.clone();
    // Alignment sits on the input side, in front of the transcoder (never on a rendition).
    source.align.clone_from(&s.align);
    source.processing = Processing {
        ca: p.ca,
        keep_pids: p.keep_pids.clone(),
        drop_pids: p.drop_pids.clone(),
        languages: p.languages.clone(),
        scte35: p.scte35.clone(),
        timestamps: p.timestamps,
        // Identity reaches the renditions through the transcoder (AD-63).
        service: p.service.clone(),
        set_pnr: p.set_pnr,
        ..Processing::default()
    };
    source.placement.clone_from(&s.placement);
    if t.record == TranscodeRecord::Source {
        source.dvr.clone_from(&s.dvr);
    }

    // The renditions: the primary keeps the stream's id and its descriptive fields.
    let mut renditions: Vec<(String, Stream, Vec<usize>)> = ids
        .iter()
        .enumerate()
        .map(|(k, rid)| {
            let id = if k == 0 {
                s.id.clone()
            } else {
                part_id(&s.id, rid)
            };
            let mut r = bare_part(s, id);
            r.cluster.clone_from(&s.cluster);
            r.inputs = vec![Input::Transcode(TranscodeInput {
                id: INPUT_ID.to_owned(),
                enabled: true,
                pnr: None,
                priority: None,
                timeout_s: None,
                transcoder: transcoder_id.clone(),
                rendition: rid.clone(),
            })];
            r.processing = Processing {
                psi: p.psi.clone(),
                set_pnr: p.set_pnr,
                set_tsid: p.set_tsid,
                set_onid: p.set_onid,
                service: p.service.clone(),
                pid_layout: p.pid_layout,
                pid_map: p.pid_map.clone(),
                ..Processing::default()
            };
            // The EIT feed goes out on every rendition (EIT of the input does not survive
            // ffmpeg): a ladder member, a TS output bound to a rendition and a multiplex
            // service naming a rendition address carry the guide of the stream. The channel
            // of an XMLTV export is the stream, so only the primary rendition keeps its
            // `xmltv_id` (two streams cannot share one, and the parts are no channels).
            r.epg.clone_from(&s.epg);
            if k > 0
                && let Some(epg) = r.epg.as_mut()
            {
                epg.xmltv_id = None;
            }
            if k == 0 {
                r.name.clone_from(&s.name);
                r.description.clone_from(&s.description);
                r.tags.clone_from(&s.tags);
                r.category.clone_from(&s.category);
                r.logo.clone_from(&s.logo);
                r.image.clone_from(&s.image);
                r.tvg_id.clone_from(&s.tvg_id);
                r.quality = s.quality.clone();
                r.scramble.clone_from(&s.scramble);
                if t.record == TranscodeRecord::Output {
                    r.dvr.clone_from(&s.dvr);
                }
            }
            (rid.clone(), r, Vec::new())
        })
        .collect();

    // The fallback of every encoded rendition (AD-75a), rendered without the worker: the
    // stream's own fallback input, else its per-stream or the global fallback, after the
    // rendition in priority.
    if let Some(source) = fallback_source(config, s, t) {
        let encoded = t.effective_renditions(config);
        for (rid, r, _) in &mut renditions {
            let copies_video = encoded
                .iter()
                .find(|x| &x.id == rid)
                .is_some_and(|x| matches!(x.video, Video::Copy(_)));
            if copies_video {
                continue;
            }
            r.backup = rendition_backup();
            r.inputs.push(Input::Fallback(FallbackInput {
                id: FALLBACK_INPUT_ID.to_owned(),
                enabled: true,
                priority: Some(2),
                transcoder: transcoder_id.clone(),
                rendition: rid.clone(),
                source: source.clone(),
            }));
        }
    }

    // The outputs, by `rendition`.
    let ladder = renditions.len() >= 2;
    let member_ids: Vec<String> = renditions
        .iter()
        .skip(1)
        .map(|(_, r, _)| r.id.clone())
        .collect();
    let mut source_outputs: Vec<usize> = Vec::new();
    // Ladder copies come first on a member, so a ladder finds them as its variant.
    let mut copies: Vec<Vec<(usize, Output)>> = vec![Vec::new(); renditions.len()];
    let mut bound: Vec<Vec<(usize, Output)>> = vec![Vec::new(); renditions.len()];
    for (oi, o) in s.outputs.iter().enumerate() {
        let mut out = o.clone();
        out.set_rendition(None);
        match o.rendition_setting() {
            Some(SOURCE) => {
                source.outputs.push(out);
                source_outputs.push(oi);
            }
            Some(rid) => {
                // An unknown rendition is a validation error; the primary carries it meanwhile.
                let k = ids.iter().position(|x| x == rid).unwrap_or(0);
                bound[k].push((oi, out));
            }
            None if ladder && matches!(o, Output::Hls(_) | Output::Dash(_)) => {
                for slot in copies.iter_mut().skip(1) {
                    slot.push((oi, ladder_copy(o)));
                }
                set_variants(&mut out, member_ids.clone());
                bound[0].push((oi, out));
            }
            None => bound[0].push((oi, out)),
        }
    }
    for (k, (_, r, indices)) in renditions.iter_mut().enumerate() {
        for (oi, o) in copies[k].drain(..).chain(bound[k].drain(..)) {
            r.outputs.push(o);
            indices.push(oi);
        }
        if k > 0 && !r.outputs.is_empty() {
            r.scramble.clone_from(&s.scramble);
        }
    }

    // The transcoder: every `transcode_params!` field as written (the profile is resolved by
    // the existing resolver).
    let defaulted = (t.placement.is_none() && config.cluster.is_some())
        .then_some(s.placement.as_ref())
        .flatten()
        .map(|sp| TranscoderPlacement {
            group: sp.ingest.clone(),
            priority: sp.priority,
            cpu: None,
            zone: None,
            gpu_upgrade: true,
        });
    let placement_defaulted = defaulted.is_some();
    let transcoder = Transcoder {
        id: transcoder_id,
        enabled: s.enabled,
        source: source_id,
        profile: t.profile.clone(),
        rendition_overrides: t.rendition_overrides.clone(),
        placement: t.placement.clone().or(defaulted),
        hw: t.hw,
        device: t.device.clone(),
        decode: t.decode,
        deinterlace: t.deinterlace,
        deinterlace_rate: t.deinterlace_rate,
        crop: t.crop,
        gop_s: t.gop_s,
        gop_frames: t.gop_frames,
        open_gop: t.open_gop,
        fps: t.fps,
        logo: t.logo.clone(),
        burn: t.burn.clone(),
        on_full: t.on_full,
        audio: t.audio.clone(),
        audio_tracks: t.audio_tracks.clone(),
        subtitles: t.subtitles,
        data: t.data,
        renditions: t.renditions.clone(),
    };
    LoweredStream {
        source: (source, source_outputs),
        transcoder,
        renditions,
        placement_defaulted,
    }
}

/// Whether the renderer can read `source` (AD-75a): a picture given as `url`, or an absolute
/// local path. A relative path would depend on the working directory of the service.
#[must_use]
pub fn fallback_path_usable(source: &FallbackSource) -> bool {
    let path = match source {
        FallbackSource::Image(i) => match &i.path {
            Some(p) => p.as_str(),
            None => return i.url.is_some(),
        },
        FallbackSource::File(f) => f.path.as_str(),
    };
    std::path::Path::new(path).is_absolute()
}

/// The failover of a rendition stream with a fallback, whatever `settings.failover` says
/// (AD-75a; a rendition without one has a single input and keeps the defaults, like a
/// hand-made rendition stream): its only inputs are the worker and the internal fallback, so it fails over to the fallback when the
/// worker stops (active mode), comes back to the worker as soon as that delivers again, and
/// never keeps the fallback loop running while the worker is on air (no warm standby). The
/// stream's own `backup` belongs to `~source`, in front of the transcoder.
fn rendition_backup() -> crate::model::Backup {
    crate::model::Backup {
        mode: Some(crate::model::BackupMode::Active),
        warm_standby: Some(false),
        warm_on_degraded: Some(false),
        ..crate::model::Backup::default()
    }
}

/// The fallback of stream `s` (AD-75a): with `transcode.fallback: "auto"`, its enabled `image`
/// or looping `file` input with the lowest priority (the highest number; the position counts
/// where no priority is set, a later input wins a tie). Without such an input, the fallback in
/// force for the stream ([`crate::fallback::resolve`]: its `backup.fallback`, else
/// `settings.failover.fallback`) when that is a picture or a looping file; a fallback of
/// another stream cannot be rendered without the worker.
fn fallback_source(config: &Config, s: &Stream, t: &StreamTranscode) -> Option<FallbackSource> {
    if t.fallback == TranscodeFallback::Off {
        return None;
    }
    own_fallback_source(s).or_else(|| {
        let source = match crate::fallback::resolve(config, s).input? {
            Input::Image(img) => FallbackSource::Image(img),
            Input::File(f) if f.looped => FallbackSource::File(f),
            _ => return None,
        };
        fallback_path_usable(&source).then_some(source)
    })
}

/// The stream's own fallback candidate among its inputs (see [`fallback_source`]).
fn own_fallback_source(s: &Stream) -> Option<FallbackSource> {
    s.inputs
        .iter()
        .enumerate()
        .filter(|(_, i)| i.enabled())
        .filter_map(|(n, i)| {
            let source = match i {
                Input::Image(img) => FallbackSource::Image(img.clone()),
                Input::File(f) if f.looped => FallbackSource::File(f.clone()),
                _ => return None,
            };
            // The renderer reads local files by absolute path only (validation warns).
            if !fallback_path_usable(&source) {
                return None;
            }
            let priority = i
                .priority()
                .unwrap_or_else(|| u32::try_from(n + 1).unwrap_or(u32::MAX));
            Some(((priority, n), source))
        })
        .max_by_key(|(key, _)| *key)
        .map(|(_, source)| source)
}

/// The copy of a ladder output on a member rendition stream: same id and settings, no
/// `variants` and no `push` (the ladder output pushes, a copy would upload over it), and the
/// default path of the member unless the path is a template.
fn ladder_copy(o: &Output) -> Output {
    let mut copy = o.clone();
    copy.set_rendition(None);
    match &mut copy {
        Output::Hls(h) => {
            h.variants.clear();
            h.push = None;
            if h.path.as_deref().is_some_and(|p| !p.contains("{id}")) {
                h.path = None;
            }
        }
        Output::Dash(d) => {
            d.variants.clear();
            d.push = None;
            if d.path.as_deref().is_some_and(|p| !p.contains("{id}")) {
                d.path = None;
            }
        }
        _ => {}
    }
    copy
}

fn set_variants(o: &mut Output, variants: Vec<String>) {
    match o {
        Output::Hls(h) => h.variants = variants,
        Output::Dash(d) => d.variants = variants,
        _ => {}
    }
}
