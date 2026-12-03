//! The converter between the two ways of transcoding (AD-75, task 13.13b.8).
//!
//! - [`to_inline`] turns a standalone transcoder (`transcoders[]` with a source stream and one
//!   stream per rendition) into transcoding of the source stream itself (`streams[].transcode`).
//! - [`to_standalone`] does the reverse: the lowering of an inline stream, written out with
//!   readable ids (`tv1`, transcoder `tv1`, renditions `tv1-<rendition>`).
//!
//! Both are **pure**: they take a config and return the proposed one together with a report;
//! nothing is written. The caller shows the report in the review dialog and saves the result
//! through the normal config write (one audit entry, by the acting user).
//!
//! The invariant is URL stability: for every enabled output before the conversion, its
//! effective HTTP path, RTMP play name or push destination exists after it and delivers the
//! same content (the stream before transcoding, or the same rendition). [`url_map`] computes
//! that set; the converters check it themselves and refuse (a [`BlockerCode::UrlLost`]
//! blocker) instead of proposing a change that would break a viewer. Whatever cannot be
//! converted without losing something is a [`Blocker`], not a best effort; what changes
//! without breaking anything is a [`Note`].

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::{RESERVED_RENDITIONS, Role, SEPARATOR, SOURCE, lower, lower_config, part_id};
use crate::ids::is_valid_id;
use crate::model::{
    Backup, Config, Input, Output, Processing, Rendition, RtmpOutputMode, Stream, StreamQuality,
    StreamTranscode, TranscodeFallback, TranscodeRecord, Transcoder,
};
use crate::rename::{IdKind, IdRename, rename_id_json, rename_ids_json};
use crate::validate::validate;

/// Why a conversion is refused, as a stable code for clients.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockerCode {
    /// The transcoder or the stream has no usable rendition.
    NoRenditions,
    /// A rendition id is reserved, not a valid id or used twice.
    RenditionId,
    /// The source stream of the transcoder does not exist.
    SourceMissing,
    /// The source stream already has a `transcode` section.
    SourceTranscoded,
    /// The transcoder is disabled: its renditions would vanish.
    TranscoderDisabled,
    /// Two streams carry the same rendition.
    RenditionShared,
    /// A rendition stream has inputs besides the transcode input.
    RenditionStreamInputs,
    /// A rendition stream has settings of its own that the parts of an inline stream cannot
    /// keep (processing, backup, EPG, access policy, placement, ...).
    RenditionStreamSettings,
    /// A rendition stream has a DVR archive that would no longer be served. Confirmable.
    RenditionDvr,
    /// A ladder that is not all renditions of the transcoder.
    LadderSubset,
    /// A ladder whose master is not on the first rendition.
    LadderElsewhere,
    /// A rendition stream is referenced from a place that cannot name a rendition address.
    ReferenceToRendition,
    /// The untranscoded source is referenced from a place that would read the transcoded
    /// stream after the conversion.
    ReferenceToSource,
    /// The stream has no (enabled) `transcode` section.
    NotTranscoded,
    /// A readable id the conversion would create is taken or too long.
    IdClash,
    /// The archive of the stream would change its name. Confirmable.
    ArchiveRenamed,
    /// The result does not validate.
    Invalid,
    /// A URL or destination that works before the conversion would not work after it (a
    /// self-check of the converter).
    UrlLost,
}

impl BlockerCode {
    /// Whether the operator may confirm the blocker (it then becomes a note).
    #[must_use]
    pub fn confirmable(self) -> bool {
        matches!(self, Self::RenditionDvr | Self::ArchiveRenamed)
    }
}

/// What changes without breaking anything, as a stable code for clients.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoteCode {
    /// Stream ids that sessions, metrics and tokens name now name something else.
    IdsChange,
    /// An output of a ladder member keeps its own URL next to the ladder's.
    KeptMemberUrl,
    /// Processing of the source stream now applies after the transcoder.
    ProcessingMoves,
    /// Scrambling now applies to the transcoded outputs only.
    ScrambleMoves,
    /// The transcoder now runs in the ingest group of the stream.
    PlacementDefault,
    /// The `/{stream}/shoutcast` address follows the stream id.
    ShoutcastAlias,
    /// A `link` output is offered under another stream id.
    LinkStreamId,
    /// A DRM content id with `{stream}` is another one.
    DrmContentId,
    /// Descriptive fields of a rendition stream are not kept.
    MetadataDropped,
    /// A rendition of the transcoder has no stream and no output.
    UnusedRendition,
    /// A DVR archive is no longer served (confirmed).
    DvrDropped,
    /// The archive of the stream gets another name (confirmed).
    ArchiveRenamed,
    /// A reference to the stream is kept; it means something else now.
    ReferenceKept,
    /// Two outputs that served the same URL became one.
    OutputsMerged,
    /// The renditions no longer send the stream's fallback while the transcoder is down
    /// (`transcode.fallback`, AD-75a, exists only for a stream that is transcoded itself).
    FallbackDropped,
}

/// One thing that changes, for the review dialog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Change {
    /// The place in the proposed config.
    pub path: String,
    /// What changes there.
    pub message: String,
}

/// A reason the conversion is refused (it is still proposed, so the dialog can show what it
/// would do; a client must not write it while there are blockers).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Blocker {
    /// The kind of problem.
    pub code: BlockerCode,
    /// The place in the config the problem is at.
    pub path: String,
    /// What is wrong, in the words of the operator.
    pub message: String,
    /// Whether the operator can confirm it (`ConvertOptions::confirm`).
    pub confirmable: bool,
}

/// Something that changes without breaking anything.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Note {
    /// The kind of note.
    pub code: NoteCode,
    /// The place in the config the note is about.
    pub path: String,
    /// What changes, in the words of the operator.
    pub message: String,
}

/// What the operator confirmed in the review dialog.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConvertOptions {
    /// Confirmable blockers that are accepted; each becomes a note.
    #[serde(default)]
    pub confirm: Vec<BlockerCode>,
}

/// The result of a conversion: the proposed config and what the operator must know.
#[derive(Debug, Clone, PartialEq)]
pub struct Conversion {
    /// The proposed config. Only to be written when there are no blockers.
    pub config: Config,
    /// What changes, in order.
    pub changes: Vec<Change>,
    /// What stops the conversion.
    pub blockers: Vec<Blocker>,
    /// What changes without breaking anything.
    pub notes: Vec<Note>,
}

impl Conversion {
    /// Whether the proposal may be written: no blocker is left.
    #[must_use]
    pub fn applicable(&self) -> bool {
        self.blockers.is_empty()
    }
}

/// Why no conversion could be made at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConvertError {
    /// There is no transcoder with this id in `transcoders[]`.
    UnknownTranscoder(String),
    /// There is no stream with this id.
    UnknownStream(String),
    /// The edited config does not load (a bug of the converter).
    Internal(String),
}

impl fmt::Display for ConvertError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownTranscoder(id) => write!(f, "transcoder {id:?} does not exist"),
            Self::UnknownStream(id) => write!(f, "stream {id:?} does not exist"),
            Self::Internal(e) => write!(f, "the converted config does not load: {e}"),
        }
    }
}

impl std::error::Error for ConvertError {}

// --- The URLs of a config --------------------------------------------------------------------

/// Where an output can be reached.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Target {
    /// An HTTP path (`/hls/tv1`, an explicit `path`).
    Http(String),
    /// The play name of an RTMP listener output.
    Rtmp(String),
    /// The destination of a push output: its settings without id, path and rendition.
    Push(String),
}

impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Http(p) => f.write_str(p),
            Self::Rtmp(n) => write!(f, "rtmp play name {n}"),
            Self::Push(d) => write!(f, "push {d}"),
        }
    }
}

/// What a target delivers, independent of the ids of the streams and of the model.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Content {
    /// A stream that is not a rendition: the untranscoded source of a transcoder (named by
    /// the stream's own id) or any other stream.
    Plain {
        /// The stream.
        stream: String,
    },
    /// One rendition of the transcoder that reads `root`.
    Rendition {
        /// The stream the transcoder reads.
        root: String,
        /// The rendition id.
        rendition: String,
    },
}

impl fmt::Display for Content {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Plain { stream } => write!(f, "stream {stream}"),
            Self::Rendition { root, rendition } => write!(f, "rendition {rendition} of {root}"),
        }
    }
}

/// Every enabled output of `config` (inline streams lowered) as the pair of where it is
/// reached and what it delivers. Ladder copies on the members of an inline stream are not in
/// it: they are generated, not something an operator addressed.
#[must_use]
pub fn url_map(config: &Config) -> BTreeSet<(Target, Content)> {
    let lowered = lower(&Arc::new(config.clone()));
    let (c, map) = (&lowered.config, &lowered.map);
    let mut out = BTreeSet::new();
    for s in &c.streams {
        let content = content_of(c, s);
        let copies = ladder_copies(c, map, s);
        for o in &s.outputs {
            if !o.enabled() || copies.contains(o.id()) {
                continue;
            }
            if let Some(path) = o.http_path(&s.id) {
                out.insert((Target::Http(path), content.clone()));
            }
            if let Output::Rtmp(r) = o
                && r.mode == RtmpOutputMode::Listener
            {
                out.insert((Target::Rtmp(r.play_name(&s.id).to_owned()), content.clone()));
            }
            if o.is_push() {
                out.insert((Target::Push(destination(o)), content.clone()));
            }
        }
    }
    out
}

/// The ids of the generated ladder copies on `s`: on a non-primary rendition part of an inline
/// stream, the outputs that carry the id of a ladder output of the primary stream.
fn ladder_copies(c: &Config, map: &super::InlineMap, s: &Stream) -> HashSet<String> {
    let Some(Role::Rendition { primary: false, .. }) = map.role(&s.id) else {
        return HashSet::new();
    };
    let Some(parent) = map.parent_of(&s.id).and_then(|p| c.stream(p)) else {
        return HashSet::new();
    };
    parent
        .outputs
        .iter()
        .filter(|o| !o.variants().is_empty())
        .map(|o| o.id().to_owned())
        .collect()
}

/// What `stream` delivers: the transcode input it is fed by (the first enabled one by
/// priority), else itself.
fn content_of(c: &Config, stream: &Stream) -> Content {
    let first = stream
        .inputs
        .iter()
        .enumerate()
        .filter(|(_, i)| i.enabled())
        .min_by_key(|(n, i)| {
            let position = u32::try_from(*n + 1).unwrap_or(u32::MAX);
            (i.priority().unwrap_or(position), *n)
        })
        .map(|(_, i)| i);
    match first {
        Some(Input::Transcode(t)) => Content::Rendition {
            root: c
                .transcoder(&t.transcoder)
                .map_or_else(|| t.transcoder.clone(), |tr| base_id(&tr.source)),
            rendition: t.rendition.clone(),
        },
        _ => Content::Plain {
            stream: base_id(&stream.id),
        },
    }
}

/// `tv1~source` -> `tv1`.
fn base_id(id: &str) -> String {
    id.split(SEPARATOR).next().unwrap_or(id).to_owned()
}

/// The destination of a push output: its canonical JSON without what does not address it.
fn destination(o: &Output) -> String {
    let mut v = serde_json::to_value(o).unwrap_or(Value::Null);
    if let Value::Object(m) = &mut v {
        for key in ["id", "rendition", "variants", "path", "enabled"] {
            m.remove(key);
        }
    }
    v.to_string()
}

// --- Output edits ----------------------------------------------------------------------------

/// `o` with `edit` applied to its JSON form (an output that does not survive the edit is
/// returned unchanged).
fn edit_output(o: &Output, edit: impl FnOnce(&mut Map<String, Value>)) -> Output {
    let mut v = serde_json::to_value(o).unwrap_or(Value::Null);
    if let Value::Object(m) = &mut v {
        edit(m);
    }
    serde_json::from_value(v).unwrap_or_else(|_| o.clone())
}

fn set_key(m: &mut Map<String, Value>, key: &str, value: Option<&str>) {
    match value {
        Some(v) => {
            m.insert(key.to_owned(), Value::String(v.to_owned()));
        }
        None => {
            m.remove(key);
        }
    }
}

/// `o` bound to `rendition` (`None`: unbound, the ladder default) with no `variants`.
fn bound(o: &Output, rendition: Option<&str>) -> Output {
    edit_output(o, |m| {
        set_key(m, "rendition", rendition);
        m.remove("variants");
    })
}

/// `o` with the fields that name its address pinned to what they are on stream `old_id`, when
/// stream `new_id` would change them: the HTTP `path` and the play name of an RTMP listener.
fn pin(o: &Output, old_id: &str, new_id: &str) -> Output {
    let mut out = o.clone();
    if let (Some(old), Some(new)) = (o.http_path(old_id), o.http_path(new_id))
        && old != new
    {
        out = edit_output(&out, |m| set_key(m, "path", Some(&old)));
    }
    if let Output::Rtmp(r) = o
        && r.mode == RtmpOutputMode::Listener
        && r.play_name(old_id) != r.play_name(new_id)
    {
        let name = r.play_name(old_id).to_owned();
        out = edit_output(&out, |m| set_key(m, "name", Some(&name)));
    }
    out
}

fn renamed_output(o: &Output, id: &str) -> Output {
    edit_output(o, |m| set_key(m, "id", Some(id)))
}

fn has_key(o: &Output, key: &str) -> bool {
    serde_json::to_value(o)
        .ok()
        .and_then(|v| v.get(key).map(|k| !k.is_null()))
        .unwrap_or(false)
}

fn is_ladder_kind(o: &Output) -> bool {
    matches!(o, Output::Hls(_) | Output::Dash(_))
}

fn same_kind(a: &Output, b: &Output) -> bool {
    a.kind() == b.kind()
        && match (a, b) {
            (Output::Hls(x), Output::Hls(y)) => x.container == y.container,
            _ => true,
        }
}

/// Notes about an output that moves to another stream id: what is derived from the id.
fn id_dependent_notes(
    r: &mut Report<'_>,
    o: &Output,
    path: &str,
    old_stream: &str,
    new_stream: &str,
) {
    if old_stream == new_stream {
        return;
    }
    if has_key(o, "drm") {
        r.note(
            NoteCode::DrmContentId,
            path,
            format!(
                "the output uses drm: a content id with {{stream}} names {new_stream:?} now \
                 instead of {old_stream:?}, so the keys change"
            ),
        );
    }
    if matches!(o, Output::Icecast(_)) {
        r.note(
            NoteCode::ShoutcastAlias,
            path,
            format!(
                "the address /{old_stream}/shoutcast follows the stream id: it is \
                 /{new_stream}/shoutcast now"
            ),
        );
    }
    if matches!(o, Output::Link(_)) {
        r.note(
            NoteCode::LinkStreamId,
            path,
            format!(
                "peers of the gammity link see this output under {new_stream:?} instead of \
                 {old_stream:?}"
            ),
        );
    }
}

// --- The report ------------------------------------------------------------------------------

struct Report<'o> {
    options: &'o ConvertOptions,
    changes: Vec<Change>,
    blockers: Vec<Blocker>,
    notes: Vec<Note>,
}

impl<'o> Report<'o> {
    fn new(options: &'o ConvertOptions) -> Self {
        Self {
            options,
            changes: Vec::new(),
            blockers: Vec::new(),
            notes: Vec::new(),
        }
    }

    fn blocker(&mut self, code: BlockerCode, path: impl Into<String>, message: impl Into<String>) {
        let blocker = Blocker {
            code,
            path: path.into(),
            message: message.into(),
            confirmable: code.confirmable(),
        };
        if !self.blockers.contains(&blocker) {
            self.blockers.push(blocker);
        }
    }

    /// A blocker the operator may confirm: when confirmed it is the note `confirmed` instead.
    fn confirmable(
        &mut self,
        code: BlockerCode,
        confirmed: NoteCode,
        path: impl Into<String>,
        message: impl Into<String>,
    ) {
        if self.options.confirm.contains(&code) {
            self.note(confirmed, path, message);
        } else {
            self.blocker(code, path, message);
        }
    }

    fn note(&mut self, code: NoteCode, path: impl Into<String>, message: impl Into<String>) {
        let note = Note {
            code,
            path: path.into(),
            message: message.into(),
        };
        if !self.notes.contains(&note) {
            self.notes.push(note);
        }
    }

    fn change(&mut self, path: impl Into<String>, message: impl Into<String>) {
        self.changes.push(Change {
            path: path.into(),
            message: message.into(),
        });
    }

    /// The conversion with `config` as the proposal, after the checks on the result: it must
    /// validate, and every URL of `before` must still be served.
    fn finish(mut self, before: &Config, config: Config) -> Conversion {
        let before_errors: HashSet<String> = validate(before)
            .into_iter()
            .filter(crate::Issue::is_error)
            .map(|i| i.message)
            .collect();
        for issue in validate(&config) {
            if issue.is_error() && !before_errors.contains(&issue.message) {
                self.blocker(BlockerCode::Invalid, issue.path, issue.message);
            }
        }
        let after = url_map(&config);
        for (target, content) in url_map(before).difference(&after) {
            self.blocker(
                BlockerCode::UrlLost,
                "",
                format!("{target} ({content}) would no longer be served"),
            );
        }
        Conversion {
            config,
            changes: self.changes,
            blockers: self.blockers,
            notes: self.notes,
        }
    }

    /// A refused conversion that proposes nothing new.
    fn refuse(self, config: &Config) -> Conversion {
        Conversion {
            config: config.clone(),
            changes: self.changes,
            blockers: self.blockers,
            notes: self.notes,
        }
    }
}

// --- Shared pieces ---------------------------------------------------------------------------

/// The renditions in force for `t`: its own, else those of its profile with its overrides.
fn effective_renditions<'a>(
    config: &'a Config,
    t: &'a Transcoder,
) -> std::borrow::Cow<'a, [Rendition]> {
    crate::profile::renditions_lenient(
        &t.renditions,
        t.profile
            .as_deref()
            .and_then(|p| config.transcode_profile(p)),
        &t.rendition_overrides,
    )
}

fn to_value(config: &Config) -> Value {
    serde_json::to_value(config).unwrap_or(Value::Null)
}

fn from_value(value: Value) -> Result<Config, ConvertError> {
    serde_json::from_value::<Config>(value)
        .map(Config::resolved)
        .map_err(|e| ConvertError::Internal(e.to_string()))
}

/// The places that name stream `id` (outside the entry itself).
fn reference_places(json: &Value, id: &str) -> Vec<String> {
    let mut probe = json.clone();
    rename_id_json(&mut probe, &IdKind::Stream, id, "\u{1}probe")
        .into_iter()
        .skip(1)
        .collect()
}

/// Changes every reference to stream `old` to `new`; the places that changed.
fn rewrite(json: &mut Value, old: &str, new: &str) -> Vec<String> {
    rename_ids_json(
        json,
        &[IdRename {
            kind: IdKind::Stream,
            old: old.to_owned(),
            new: new.to_owned(),
        }],
        false,
    )
}

fn is_mux_service(place: &str) -> bool {
    place.starts_with("multiplexes[") && place.ends_with(".stream")
}

fn is_variant(place: &str) -> bool {
    place.contains(".variants[")
}

/// An output id for an output moved onto a stream that has the ids `taken`.
fn unique_output_id(taken: &HashSet<String>, id: &str, rendition: &str) -> String {
    if !taken.contains(id) {
        return id.to_owned();
    }
    let base = format!("{id}-{rendition}");
    if !taken.contains(&base) {
        return base;
    }
    (2..)
        .map(|n| format!("{base}-{n}"))
        .find(|c| !taken.contains(c))
        .unwrap_or(base)
}

/// What on a rendition stream cannot be kept: its settings that the parts of an inline stream
/// take from the stream itself.
fn rendition_stream_problems(s: &Stream, source: &Stream) -> Vec<&'static str> {
    let mut out = Vec::new();
    if s.processing != Processing::default() {
        out.push("processing");
    }
    if s.backup != Backup::default() {
        out.push("backup");
    }
    if s.epg.is_some() {
        out.push("epg");
    }
    if s.play.is_some() {
        out.push("play");
    }
    if s.placement.is_some() {
        out.push("placement");
    }
    if s.scramble.is_some() {
        out.push("scramble");
    }
    if s.quality != StreamQuality::default() {
        out.push("quality");
    }
    if s.cluster.is_some() {
        out.push("cluster");
    }
    if s.on_demand != source.on_demand {
        out.push("on_demand");
    }
    if s.enabled != source.enabled {
        out.push("enabled");
    }
    out
}

/// The descriptive fields of `s` that are set.
fn descriptive(s: &Stream) -> Vec<&'static str> {
    [
        ("name", s.name.is_some()),
        ("description", s.description.is_some()),
        ("tags", !s.tags.is_empty()),
        ("category", s.category.is_some()),
        ("logo", s.logo.is_some()),
        ("image", s.image.is_some()),
        ("tvg_id", s.tvg_id.is_some()),
    ]
    .into_iter()
    .filter_map(|(name, set)| set.then_some(name))
    .collect()
}

/// Whether the descriptive field `field` of the source stream is empty (so the first
/// rendition stream's value can fill it).
fn fillable(src: &Stream, field: &str) -> bool {
    match field {
        "name" => src.name.is_none(),
        "description" => src.description.is_none(),
        "category" => src.category.is_none(),
        "logo" => src.logo.is_none(),
        "image" => src.image.is_none(),
        "tvg_id" => src.tvg_id.is_none(),
        _ => false,
    }
}

// --- To inline -------------------------------------------------------------------------------

/// The standalone transcoder `transcoder_id` as transcoding of its source stream.
///
/// The source stream gets `transcode` (the transcoder's fields), the outputs of the rendition
/// streams move onto it with `rendition` set and an explicit `path` equal to their old
/// effective one, the outputs of the source stream get `rendition: "source"` and keep their
/// paths, a ladder (`variants`) becomes one output without `rendition`, references to the
/// rendition streams are rewritten where a rendition address is valid, and the transcoder and
/// the rendition streams are removed.
///
/// # Errors
///
/// [`ConvertError::UnknownTranscoder`] when `transcoder_id` is not in `transcoders[]`.
pub fn to_inline(config: &Config, transcoder_id: &str) -> Result<Conversion, ConvertError> {
    to_inline_with(config, transcoder_id, &ConvertOptions::default())
}

/// [`to_inline`] with confirmed blockers.
///
/// # Errors
///
/// As [`to_inline`].
#[allow(clippy::too_many_lines)]
pub fn to_inline_with(
    config: &Config,
    transcoder_id: &str,
    options: &ConvertOptions,
) -> Result<Conversion, ConvertError> {
    let t = config
        .transcoder(transcoder_id)
        .ok_or_else(|| ConvertError::UnknownTranscoder(transcoder_id.to_owned()))?;
    let mut r = Report::new(options);
    let ti = config
        .transcoders
        .iter()
        .position(|x| x.id == t.id)
        .unwrap_or(0);
    let tpath = format!("transcoders[{ti}]");

    // The renditions.
    let ladder = effective_renditions(config, t);
    let rids: Vec<&str> = ladder.iter().map(|x| x.id.as_str()).collect();
    if rids.is_empty() {
        r.blocker(
            BlockerCode::NoRenditions,
            format!("{tpath}.renditions"),
            "the transcoder has no renditions (set them here or in its profile)",
        );
        return Ok(r.refuse(config));
    }
    let mut seen = HashSet::new();
    for (k, rid) in rids.iter().enumerate() {
        if RESERVED_RENDITIONS.contains(rid) || !is_valid_id(rid) || !seen.insert(*rid) {
            r.blocker(
                BlockerCode::RenditionId,
                format!("{tpath}.renditions[{k}].id"),
                format!(
                    "rendition id {rid:?} cannot be used on a stream: it is reserved (source, \
                     transcode, all), not a valid id or used twice"
                ),
            );
        }
    }

    // The source stream.
    let Some(si) = config.streams.iter().position(|s| s.id == t.source) else {
        r.blocker(
            BlockerCode::SourceMissing,
            format!("{tpath}.source"),
            format!("the source stream {:?} does not exist", t.source),
        );
        return Ok(r.refuse(config));
    };
    let src = &config.streams[si];
    let spath = format!("streams[{si}]");
    if src.transcode.is_some() {
        r.blocker(
            BlockerCode::SourceTranscoded,
            format!("{spath}.transcode"),
            format!(
                "stream {:?} already has a transcode section: a stream is transcoded once",
                src.id
            ),
        );
    }
    if !t.enabled {
        r.blocker(
            BlockerCode::TranscoderDisabled,
            format!("{tpath}.enabled"),
            "the transcoder is disabled: enable it first, a disabled transcoder has no inline form",
        );
    }

    // The rendition streams: the streams fed by this transcoder.
    let mut carriers: Vec<(usize, usize)> = Vec::new(); // (stream index, rendition index)
    let mut owner: BTreeMap<usize, usize> = BTreeMap::new(); // rendition index -> stream index
    for (i, s) in config.streams.iter().enumerate() {
        let fed: Vec<&str> = s
            .inputs
            .iter()
            .filter_map(|inp| match inp {
                Input::Transcode(x) if x.transcoder == t.id => Some(x.rendition.as_str()),
                _ => None,
            })
            .collect();
        let Some(&first) = fed.first() else {
            continue;
        };
        let path = format!("streams[{i}].inputs");
        if i == si {
            r.blocker(
                BlockerCode::RenditionStreamInputs,
                path,
                "the source stream reads its own transcoder",
            );
            continue;
        }
        if s.inputs.len() != 1 {
            r.blocker(
                BlockerCode::RenditionStreamInputs,
                path,
                format!(
                    "stream {:?} has inputs besides the transcode input: a rendition of an \
                     inline stream is fed by the transcoder only (backup inputs belong on the \
                     source stream; keep the separate streams if this stream is a channel of \
                     its own)",
                    s.id
                ),
            );
            continue;
        }
        let Some(k) = rids.iter().position(|x| *x == first) else {
            r.blocker(
                BlockerCode::RenditionStreamInputs,
                path,
                format!(
                    "stream {:?} reads rendition {first:?}, which the transcoder does not have",
                    s.id
                ),
            );
            continue;
        };
        if let Some(other) = owner.get(&k) {
            r.blocker(
                BlockerCode::RenditionShared,
                path,
                format!(
                    "streams {:?} and {:?} both carry rendition {:?}: inline, a rendition \
                     belongs to one stream",
                    config.streams[*other].id, s.id, rids[k]
                ),
            );
            continue;
        }
        owner.insert(k, i);
        carriers.push((i, k));
    }
    carriers.sort_by_key(|(_, k)| *k);

    // What each rendition stream has that cannot be kept.
    for &(i, k) in &carriers {
        let s = &config.streams[i];
        let problems = rendition_stream_problems(s, src);
        if !problems.is_empty() {
            r.blocker(
                BlockerCode::RenditionStreamSettings,
                format!("streams[{i}]"),
                format!(
                    "rendition stream {:?} has settings of its own ({}): the parts of an \
                     inline stream take them from the stream; the separate streams are what \
                     such a setup is for",
                    s.id,
                    problems.join(", ")
                ),
            );
        }
        if s.dvr.is_some() {
            r.confirmable(
                BlockerCode::RenditionDvr,
                NoteCode::DvrDropped,
                format!("streams[{i}].dvr"),
                format!(
                    "stream {:?} records an archive: after the conversion it is no longer \
                     served (the files stay on disk under the old name); the stream records \
                     with the dvr of the source stream",
                    s.id
                ),
            );
        }
        let lost: Vec<&str> = descriptive(s)
            .into_iter()
            .filter(|f| k > 0 || !fillable(src, f))
            .collect();
        if !lost.is_empty() {
            r.note(
                NoteCode::MetadataDropped,
                format!("streams[{i}]"),
                format!(
                    "{} of rendition stream {:?} are not kept",
                    lost.join(", "),
                    s.id
                ),
            );
        }
    }
    for (k, rid) in rids.iter().enumerate() {
        if !owner.contains_key(&k) {
            r.note(
                NoteCode::UnusedRendition,
                format!("{tpath}.renditions[{k}]"),
                format!(
                    "rendition {rid:?} has no stream: it is still encoded, but nothing is sent"
                ),
            );
        }
    }

    // Ladders: only "all renditions, master on the first" has an inline form.
    let member_ids: BTreeSet<&str> = (1..rids.len())
        .filter_map(|k| owner.get(&k).map(|i| config.streams[*i].id.as_str()))
        .collect();
    let members_complete = (1..rids.len()).all(|k| owner.contains_key(&k));
    let mut masters: BTreeSet<usize> = BTreeSet::new(); // output indexes on the first rendition
    let mut ladder_streams: Vec<(usize, Option<usize>)> =
        carriers.iter().map(|(i, k)| (*i, Some(*k))).collect();
    ladder_streams.push((si, None));
    for (i, k) in ladder_streams {
        for (oi, o) in config.streams[i].outputs.iter().enumerate() {
            if o.variants().is_empty() {
                continue;
            }
            let path = format!("streams[{i}].outputs[{oi}].variants");
            if k != Some(0) {
                r.blocker(
                    BlockerCode::LadderElsewhere,
                    path,
                    format!(
                        "output {:?} of stream {:?} is a ladder master, but only the first \
                         rendition can carry the ladder of an inline stream",
                        o.id(),
                        config.streams[i].id
                    ),
                );
                continue;
            }
            let have: BTreeSet<&str> = o.variants().iter().map(String::as_str).collect();
            if have == member_ids && members_complete {
                masters.insert(oi);
            } else {
                r.blocker(
                    BlockerCode::LadderSubset,
                    path,
                    format!(
                        "the ladder {:?} is not made of all other renditions of the \
                         transcoder: an inline ladder always offers every rendition",
                        o.id()
                    ),
                );
            }
        }
    }
    let first_stream = carriers.iter().find(|(_, k)| *k == 0).map(|(i, _)| *i);
    let master_outputs: Vec<&Output> = first_stream
        .map(|i| {
            masters
                .iter()
                .map(|oi| &config.streams[i].outputs[*oi])
                .collect()
        })
        .unwrap_or_default();

    // The outputs of the new stream: the source's, then those of the renditions in order.
    let mut taken: HashSet<String> = src.outputs.iter().map(|o| o.id().to_owned()).collect();
    let mut outputs: Vec<Output> = Vec::new();
    let source_part = part_id(&src.id, SOURCE);
    for o in &src.outputs {
        let path = format!("{spath}.outputs[{}]", outputs.len());
        outputs.push(bound(&pin(o, &src.id, &source_part), Some(SOURCE)));
        r.change(
            path.clone(),
            format!(
                "output {:?} of the source stream is bound to the source",
                o.id()
            ),
        );
        id_dependent_notes(&mut r, o, &path, &src.id, &source_part);
    }
    for &(i, k) in &carriers {
        let rs = &config.streams[i];
        let new_stream = if k == 0 {
            src.id.clone()
        } else {
            part_id(&src.id, rids[k])
        };
        for (oi, o) in rs.outputs.iter().enumerate() {
            let is_master = k == 0 && masters.contains(&oi);
            let pinned = pin(o, &rs.id, &new_stream);
            let out = if is_master {
                bound(&pinned, None)
            } else {
                bound(&pinned, Some(rids[k]))
            };
            let id = unique_output_id(&taken, o.id(), rids[k]);
            taken.insert(id.clone());
            let out = if id == o.id() {
                out
            } else {
                renamed_output(&out, &id)
            };
            let path = format!("{spath}.outputs[{}]", outputs.len());
            let what = if is_master {
                format!(
                    "output {:?} of {:?} is now the ladder of every rendition",
                    o.id(),
                    rs.id
                )
            } else {
                format!(
                    "output {:?} of {:?} is bound to rendition {:?}",
                    o.id(),
                    rs.id,
                    rids[k]
                )
            };
            r.change(
                path.clone(),
                if id == o.id() {
                    what
                } else {
                    format!("{what}, renamed {id:?} (the id was taken)")
                },
            );
            if k >= 1
                && is_ladder_kind(o)
                && master_outputs.iter().any(|m| same_kind(m, o))
                && let (Some(old), Some(new)) = (o.http_path(&rs.id), o.http_path(&new_stream))
            {
                r.note(
                    NoteCode::KeptMemberUrl,
                    path.clone(),
                    format!(
                        "the ladder member URL {old} is kept as output {id:?} (rendition \
                         {:?}); the ladder offers the same rendition at {new}. Remove the \
                         output when nothing uses {old}",
                        rids[k]
                    ),
                );
            }
            id_dependent_notes(&mut r, o, &path, &rs.id, &new_stream);
            outputs.push(out);
        }
    }

    // References to the streams that go away or change meaning.
    let json0 = to_value(config);
    let mut json = json0.clone();
    let removed: Vec<&str> = carriers
        .iter()
        .map(|(i, _)| config.streams[*i].id.as_str())
        .collect();
    let inside_removed = |place: &str| {
        removed
            .iter()
            .any(|id| place.starts_with(&format!("streams[{id}]")))
            || place.starts_with(&format!("transcoders[{}]", t.id))
    };
    for &(i, k) in &carriers {
        let id = &config.streams[i].id;
        let new = if k == 0 {
            src.id.clone()
        } else {
            part_id(&src.id, rids[k])
        };
        for place in reference_places(&json0, id) {
            if inside_removed(&place) {
                continue;
            }
            if k > 0 && !is_mux_service(&place) && !is_variant(&place) {
                r.blocker(
                    BlockerCode::ReferenceToRendition,
                    place.clone(),
                    format!(
                        "{place} names rendition stream {id:?}; a rendition other than the \
                         first has an address ({new:?}) only in a multiplex service or a \
                         ladder variant"
                    ),
                );
            }
            r.change(place, format!("names {new:?} instead of {id:?}"));
        }
        rewrite(&mut json, id, &new);
    }
    for place in reference_places(&json0, &src.id) {
        if inside_removed(&place) || place.starts_with(&format!("streams[{}]", src.id)) {
            continue;
        }
        if is_mux_service(&place)
            || place.contains(".inputs[")
            || place.starts_with("transcoders[")
            || is_variant(&place)
        {
            r.blocker(
                BlockerCode::ReferenceToSource,
                place.clone(),
                format!(
                    "{place} reads stream {:?} before transcoding; after the conversion that \
                     id is the transcoded stream",
                    src.id
                ),
            );
        } else {
            r.note(
                NoteCode::ReferenceKept,
                place.clone(),
                format!(
                    "{place} names stream {:?}, which is the transcoded stream after the \
                     conversion",
                    src.id
                ),
            );
        }
    }

    let mut c1 = from_value(json)?;
    c1.transcoders.retain(|x| x.id != t.id);
    c1.streams.retain(|s| !removed.contains(&s.id.as_str()));
    let Some(mut ns) = c1.stream(&src.id).cloned() else {
        return Ok(r.refuse(config));
    };

    // The stream itself.
    ns.transcode = Some(StreamTranscode {
        enabled: t.enabled,
        profile: t.profile.clone(),
        rendition_overrides: t.rendition_overrides.clone(),
        record: if src.dvr.is_some() {
            TranscodeRecord::Source
        } else {
            TranscodeRecord::Output
        },
        placement: t.placement.clone(),
        // A transcoder of `transcoders[]` has no worker-independent fallback; the stream gets
        // the default (AD-75a), which only acts when it has an image or looping file input.
        fallback: TranscodeFallback::default(),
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
    });
    r.change(
        format!("{spath}.transcode"),
        format!(
            "stream {:?} is transcoded itself with the settings of transcoder {:?}{}",
            src.id,
            t.id,
            if src.dvr.is_some() {
                "; its archive keeps recording the source (record: source)"
            } else {
                ""
            }
        ),
    );
    if let Some(i) = first_stream {
        let primary = &config.streams[i];
        let mut filled = Vec::new();
        if ns.name.is_none() && primary.name.is_some() {
            ns.name.clone_from(&primary.name);
            filled.push("name");
        }
        if ns.description.is_none() && primary.description.is_some() {
            ns.description.clone_from(&primary.description);
            filled.push("description");
        }
        if ns.category.is_none() && primary.category.is_some() {
            ns.category.clone_from(&primary.category);
            filled.push("category");
        }
        if ns.logo.is_none() && primary.logo.is_some() {
            ns.logo.clone_from(&primary.logo);
            filled.push("logo");
        }
        if ns.image.is_none() && primary.image.is_some() {
            ns.image.clone_from(&primary.image);
            filled.push("image");
        }
        if ns.tvg_id.is_none() && primary.tvg_id.is_some() {
            ns.tvg_id.clone_from(&primary.tvg_id);
            filled.push("tvg_id");
        }
        if !filled.is_empty() {
            r.change(
                spath.clone(),
                format!(
                    "{} taken from the first rendition stream {:?}",
                    filled.join(", "),
                    primary.id
                ),
            );
        }
    }
    ns.outputs = outputs;
    if let Some(slot) = c1.streams.iter_mut().find(|s| s.id == src.id) {
        *slot = ns;
    }

    // Notes about what moves.
    let p = &src.processing;
    let defaults = Processing::default();
    if p.psi != defaults.psi
        || p.set_tsid.is_some()
        || p.set_onid.is_some()
        || p.pid_layout != defaults.pid_layout
        || !p.pid_map.is_empty()
    {
        r.note(
            NoteCode::ProcessingMoves,
            format!("{spath}.processing"),
            "psi, set_tsid, set_onid, pid_layout and pid_map of the source stream now apply to \
             every rendition, after the transcoder, and no longer to the untranscoded stream",
        );
    }
    if src.scramble.is_some() {
        r.note(
            NoteCode::ScrambleMoves,
            format!("{spath}.scramble"),
            "scrambling now applies to the transcoded outputs; outputs bound to the source \
             are sent in the clear",
        );
    }
    if config.cluster.is_some() && src.placement.is_some() && t.placement.is_none() {
        r.note(
            NoteCode::PlacementDefault,
            format!("{spath}.transcode.placement"),
            "the transcoder had no placement: it now runs in the ingest group of the stream's \
             placement",
        );
    }
    if !carriers.is_empty() {
        let moved: Vec<String> = carriers
            .iter()
            .map(|(i, k)| {
                let new = if *k == 0 {
                    src.id.clone()
                } else {
                    part_id(&src.id, rids[*k])
                };
                format!("{} -> {new}", config.streams[*i].id)
            })
            .collect();
        r.note(
            NoteCode::IdsChange,
            spath,
            format!(
                "the rendition streams are gone: sessions, metrics, events and tokens that \
                 name them now name the stream or its rendition address ({}); stream {:?} \
                 itself is now the transcoded stream",
                moved.join(", "),
                src.id
            ),
        );
    }
    Ok(r.finish(config, c1))
}

// --- To standalone ---------------------------------------------------------------------------

/// The inline stream `stream_id` as a standalone transcoder with rendition streams.
///
/// The result is the lowering of the stream with readable ids: the source stream keeps the
/// stream's id, the transcoder gets the same id, the renditions are `<stream>-<rendition>`.
/// Every output keeps its address through an explicit `path` (or RTMP play name) where the new
/// stream id would change it.
///
/// # Errors
///
/// [`ConvertError::UnknownStream`] when there is no stream `stream_id`.
pub fn to_standalone(config: &Config, stream_id: &str) -> Result<Conversion, ConvertError> {
    to_standalone_with(config, stream_id, &ConvertOptions::default())
}

/// [`to_standalone`] with confirmed blockers.
///
/// # Errors
///
/// As [`to_standalone`].
#[allow(clippy::too_many_lines)]
pub fn to_standalone_with(
    config: &Config,
    stream_id: &str,
    options: &ConvertOptions,
) -> Result<Conversion, ConvertError> {
    let pi = config
        .streams
        .iter()
        .position(|s| s.id == stream_id)
        .ok_or_else(|| ConvertError::UnknownStream(stream_id.to_owned()))?;
    let p = &config.streams[pi];
    let ppath = format!("streams[{pi}]");
    let mut r = Report::new(options);
    let Some(t) = p.transcode.as_ref() else {
        r.blocker(
            BlockerCode::NotTranscoded,
            format!("{ppath}.transcode"),
            format!("stream {stream_id:?} has no transcode section"),
        );
        return Ok(r.refuse(config));
    };
    if !t.enabled {
        r.blocker(
            BlockerCode::NotTranscoded,
            format!("{ppath}.transcode.enabled"),
            format!(
                "transcoding of stream {stream_id:?} is switched off: it runs untranscoded, so \
                 there is nothing to convert; switch it on first"
            ),
        );
        return Ok(r.refuse(config));
    }

    // The renditions that get a stream (the lowering skips the unusable ones).
    let mut usable: Vec<&str> = Vec::new();
    let ladder = t.effective_renditions(config);
    for (k, rend) in ladder.iter().enumerate() {
        let ok = k == 0
            || (is_valid_id(&rend.id)
                && !RESERVED_RENDITIONS.contains(&rend.id.as_str())
                && !usable.contains(&rend.id.as_str()));
        if ok {
            usable.push(rend.id.as_str());
        } else {
            r.blocker(
                BlockerCode::RenditionId,
                format!("{ppath}.transcode.renditions[{k}].id"),
                format!(
                    "rendition id {:?} cannot name a stream: it is reserved, not a valid id or \
                     used twice",
                    rend.id
                ),
            );
        }
    }
    let Some(&first) = usable.first() else {
        r.blocker(
            BlockerCode::NoRenditions,
            format!("{ppath}.transcode.renditions"),
            "the stream has no rendition (set renditions or a profile)",
        );
        return Ok(r.refuse(config));
    };
    let readable = |rid: &str| format!("{stream_id}-{rid}");

    // Readable ids must be free.
    for rid in &usable {
        let id = readable(rid);
        if id.len() > 64 {
            r.blocker(
                BlockerCode::IdClash,
                format!("{ppath}.transcode.renditions"),
                format!("the rendition stream id {id:?} is longer than 64 characters"),
            );
        } else if config.streams.iter().any(|s| s.id == id)
            || config.multiplexes.iter().any(|m| m.id == id)
        {
            r.blocker(
                BlockerCode::IdClash,
                format!("{ppath}.transcode.renditions"),
                format!(
                    "the rendition stream id {id:?} is already used by another stream or \
                     multiplex"
                ),
            );
        }
    }
    if config.transcoders.iter().any(|x| x.id == stream_id) {
        r.blocker(
            BlockerCode::IdClash,
            format!("{ppath}.id"),
            format!("a transcoder {stream_id:?} exists already: it would get the id of the stream"),
        );
    }

    // References elsewhere follow the content: `tv1` was the first rendition and `tv1~sd` a
    // further one. The EIT sources of the EPG read an input signal, which stays on the stream
    // that has the inputs.
    let mut json = to_value(config);
    let epg_streams: Vec<Option<String>> = config
        .epg
        .sources
        .iter()
        .map(|s| s.stream.clone())
        .collect();
    let rewrites = usable
        .iter()
        .skip(1)
        .map(|rid| (part_id(stream_id, rid), readable(rid)))
        .chain(std::iter::once((stream_id.to_owned(), readable(first))));
    for (old, new) in rewrites {
        for place in rewrite(&mut json, &old, &new) {
            if !place.starts_with(&format!("streams[{stream_id}]"))
                && !place.starts_with("epg.sources[")
            {
                r.change(place, format!("names {new:?} (it named {old:?})"));
            }
        }
    }
    if let Some(sources) = json
        .pointer_mut("/epg/sources")
        .and_then(Value::as_array_mut)
    {
        for (src, original) in sources.iter_mut().zip(&epg_streams) {
            if let (Some(obj), Some(stream)) = (src.as_object_mut(), original) {
                obj.insert("stream".to_owned(), Value::String(stream.clone()));
            }
        }
    }
    let cfg1 = from_value(json)?;

    // The lowering of this stream alone.
    let others: Vec<String> = cfg1
        .streams
        .iter()
        .filter(|s| s.id != stream_id && s.transcode.as_ref().is_some_and(|t| t.enabled))
        .map(|s| s.id.clone())
        .collect();
    let mut tmp = cfg1;
    for s in &mut tmp.streams {
        if others.contains(&s.id)
            && let Some(t) = &mut s.transcode
        {
            t.enabled = false;
        }
    }
    let Some((mut lowered, map)) = lower_config(&tmp) else {
        return Ok(r.refuse(config));
    };
    for s in &mut lowered.streams {
        if others.contains(&s.id)
            && let Some(t) = &mut s.transcode
        {
            t.enabled = true;
        }
    }
    let Some(group) = map.stream(stream_id) else {
        return Ok(r.refuse(config));
    };

    // The readable id of every lowered part.
    let mut ids: BTreeMap<String, String> = BTreeMap::new();
    ids.insert(group.source.clone(), stream_id.to_owned());
    for rend in &group.renditions {
        ids.insert(rend.stream.clone(), readable(&rend.id));
    }
    let primary_old = group
        .renditions
        .first()
        .map(|x| x.stream.clone())
        .unwrap_or_default();
    let master_ids: HashSet<String> = lowered
        .stream(&primary_old)
        .map(|s| {
            s.outputs
                .iter()
                .filter(|o| !o.variants().is_empty())
                .map(|o| o.id().to_owned())
                .collect()
        })
        .unwrap_or_default();

    let mut pinned: Vec<(String, String, String)> = Vec::new(); // (new stream, output id, old address)
    let mut moved: Vec<(String, String, String)> = Vec::new(); // (new stream, output id, old stream)
    let mut merged: Vec<(String, String)> = Vec::new();
    let mut fallback_dropped = false;
    for s in &mut lowered.streams {
        let old = s.id.clone();
        let Some(new) = ids.get(&old).cloned() else {
            continue;
        };
        let member = matches!(map.role(&old), Some(Role::Rendition { primary: false, .. }));
        let mut copies: Vec<Output> = Vec::new();
        let mut real: Vec<Output> = Vec::new();
        for o in std::mem::take(&mut s.outputs) {
            if member && master_ids.contains(o.id()) {
                // Generated: its address is derived, not an operator's.
                copies.push(o);
                continue;
            }
            let mut out = pin(&o, &old, &new);
            if let Some(address) = o.http_path(&old)
                && o.http_path(&new).as_deref() != Some(address.as_str())
            {
                pinned.push((new.clone(), o.id().to_owned(), address));
            }
            if !o.variants().is_empty() {
                // The ladder members, by their readable ids.
                let mapped: Vec<Value> = o
                    .variants()
                    .iter()
                    .map(|v| Value::String(ids.get(v).cloned().unwrap_or_else(|| v.clone())))
                    .collect();
                out = edit_output(&out, |m| {
                    m.insert("variants".to_owned(), Value::Array(mapped));
                });
            }
            moved.push((new.clone(), o.id().to_owned(), old.clone()));
            real.push(out);
        }
        for c in &copies {
            moved.push((new.clone(), c.id().to_owned(), old.clone()));
        }
        // A real output that serves the address of a generated copy (a former conversion kept
        // it as the member URL) is the copy now.
        let mut kept: Vec<Output> = Vec::new();
        for o in real {
            let twin = copies.iter().any(|c| {
                same_kind(c, &o)
                    && !c.is_push()
                    && !o.is_push()
                    && c.http_path(&new).is_some()
                    && c.http_path(&new) == o.http_path(&new)
            });
            if twin {
                merged.push((new.clone(), o.id().to_owned()));
            } else {
                kept.push(o);
            }
        }
        s.outputs = copies.into_iter().chain(kept).collect();
        s.id = new;
        // The worker-independent fallback (AD-75a) is an input of the lowering only: a config
        // file cannot name it, and a transcoder of `transcoders[]` has none.
        let before = s.inputs.len();
        s.inputs.retain(|i| !matches!(i, Input::Fallback(_)));
        if s.inputs.len() != before {
            fallback_dropped = true;
        }
        for inp in &mut s.inputs {
            if let Input::Transcode(x) = inp
                && x.transcoder == group.transcoder
            {
                x.transcoder = stream_id.to_owned();
            }
        }
    }
    for tr in &mut lowered.transcoders {
        if tr.id == group.transcoder {
            tr.id = stream_id.to_owned();
            tr.source = stream_id.to_owned();
        }
    }

    // What the operator sees.
    r.change(
        format!("{ppath}.transcode"),
        format!(
            "the transcoding of {stream_id:?} becomes transcoder {stream_id:?}; stream \
             {stream_id:?} is its source (untranscoded) and the renditions are streams {}",
            usable
                .iter()
                .map(|rid| format!("{:?}", readable(rid)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    );
    for (n, s) in lowered.streams.iter().enumerate() {
        for (oi, o) in s.outputs.iter().enumerate() {
            let path = format!("streams[{n}].outputs[{oi}]");
            if let Some((_, _, address)) = pinned
                .iter()
                .find(|(stream, id, _)| *stream == s.id && id == o.id())
            {
                r.change(path.clone(), format!("keeps its address {address}"));
            }
            if let Some((_, _, old_stream)) = moved
                .iter()
                .find(|(stream, id, _)| *stream == s.id && id == o.id())
            {
                id_dependent_notes(&mut r, o, &path, old_stream, &s.id);
            }
        }
    }
    for (stream, output) in &merged {
        r.note(
            NoteCode::OutputsMerged,
            format!("streams[{stream}].outputs[{output}]"),
            format!(
                "output {output:?} of {stream:?} served the address of the generated ladder \
                 member output: they are one output now"
            ),
        );
    }
    if let Some(primary) = lowered.streams.iter().find(|s| s.id == readable(first))
        && primary.dvr.is_some()
    {
        r.confirmable(
            BlockerCode::ArchiveRenamed,
            NoteCode::ArchiveRenamed,
            format!("{ppath}.dvr"),
            format!(
                "the archive of {stream_id:?} would be named {:?} after the conversion: the \
                 files stay on disk under the old name and are no longer served (set \
                 transcode.record to \"source\" to keep the archive on {stream_id:?})",
                primary.id
            ),
        );
    }
    if fallback_dropped {
        r.note(
            NoteCode::FallbackDropped,
            format!("{ppath}.transcode.fallback"),
            format!(
                "while transcoder {stream_id:?} is down, the rendition streams go off air: the \
                 stream's fallback is sent per rendition only by a stream that is transcoded \
                 itself (give each rendition stream a backup input to keep a picture)"
            ),
        );
    }
    r.note(
        NoteCode::IdsChange,
        ppath,
        format!(
            "stream {stream_id:?} is the untranscoded source now: sessions, metrics, events and \
             tokens that named it name the first rendition stream {:?}",
            readable(first)
        ),
    );
    Ok(r.finish(config, lowered))
}
