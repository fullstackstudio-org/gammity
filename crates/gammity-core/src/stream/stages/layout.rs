//! PID selection and output PID layout (task 2.2).
//!
//! [`PidRef`] is the core-side form of a PID selector from the config (`drop_pids`,
//! `keep_pids`, `pid_map[].from`): a literal PID or a role (`video`, `audio:nld`, `audio#1`,
//! `codec:h264`, ...). Roles are resolved against the PMT of the selected program every time a
//! new plan is built, so they follow PMT changes and input switches.
//!
//! [`resolve`] turns a spec plus the input program into a [`Layout`]: which elementary streams
//! pass (in output order) and the output PID of every one of them, of the PMT and of a
//! dedicated PCR PID.
//!
//! # Rules
//!
//! - Filtering: a stream passes when it is listed in `keep_pids` (if that is not empty), is
//!   not listed in `drop_pids` and survives `languages`.
//! - `languages.audio`: only audio streams whose language is in the list pass, ordered by the
//!   list (first preferred language first; streams of the same language keep their PMT order).
//!   When no audio stream matches, all audio passes in PMT order, so a stream never goes silent
//!   because of a missing or wrong language descriptor. `languages.subtitle` does the same for
//!   DVB subtitles, except that nothing passes when nothing matches.
//! - `pid_map`: a selector that matches several streams renumbers the first one (PMT order);
//!   an input PID that is already mapped by an earlier entry is not mapped again. A selector
//!   that matches nothing leaves the entry inactive (a warning, no error) until a PMT brings
//!   a matching stream.
//! - Compound selectors ([`PidRef::Select`]) match the streams that have the kind and, when
//!   given, the codec and the language; a position picks the n-th of those. Languages compare
//!   case-insensitively and treat the ISO 639-2 bibliographic and terminology codes as equal
//!   (`ger` is `deu`), also in `languages`.
//! - Fallbacks ([`PidRef::First`]): the first alternative that matches at least one PID of
//!   the program (an elementary stream, the PMT PID or the PCR PID) is used, the rest are
//!   ignored; when none does, the last one is used as it is (so a literal PID still counts).
//!   In `pid_map` an alternative counts when it matches a stream that no earlier entry mapped.
//!   Every new PMT chooses again, so a preferred stream that appears later wins again.
//! - [`PidLayout::Normalize`]: PMT `0x100`, video `0x101+n`, audio `0x110+n`, DVB subtitles
//!   `0x120+n`, teletext `0x130+n`, everything else `0x140+n`, where `n` counts the passing
//!   streams of that role in output order. A PCR PID that is not an elementary stream gets
//!   `0x1F0`. Explicit `pid_map` entries win; normalized numbers skip the PIDs they occupy.

use std::sync::Arc;

use gammity_ts::packet::PID_NULL;
use gammity_ts::{Codec, PmtStream, StreamKind};

use crate::analyzer::psi::PidSet;
use crate::stream::stages::{InputProgram, ProcessingSpec};

/// A three-letter ISO 639-2 language code (compared case-insensitively).
pub type Lang = [u8; 3];

/// Selects PIDs of the selected program, by number or by role.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PidRef {
    /// A literal input PID.
    Pid(u16),
    /// The PMT PID of the program.
    Pmt,
    /// The PCR PID of the program.
    Pcr,
    /// Every video stream.
    Video,
    /// Every audio stream.
    Audio,
    /// Audio streams in this language.
    AudioLang(Lang),
    /// The n-th audio stream of the input PMT, counted from 0.
    AudioIndex(u32),
    /// The n-th video stream of the input PMT, counted from 0.
    VideoIndex(u32),
    /// The n-th teletext stream of the input PMT, counted from 0 (DVB subtitles not counted).
    TeletextIndex(u32),
    /// The n-th DVB subtitle stream of the input PMT, counted from 0 (teletext not counted).
    SubtitleIndex(u32),
    /// Every DVB subtitle stream.
    Subtitle,
    /// DVB subtitle streams in this language.
    SubtitleLang(Lang),
    /// Every teletext stream.
    Teletext,
    /// Every stream of this codec.
    Codec(Codec),
    /// Every SCTE-35 cue stream (stream type `0x86`).
    Scte35,
    /// Every other private data stream: not video, audio, a DVB subtitle, teletext or
    /// SCTE-35.
    Data,
    /// A compound selector: kind plus optional codec, language and position.
    Select(StreamSelect),
    /// Fallbacks: the first alternative that matches a PID of the program (never nested).
    First(Arc<[PidRef]>),
}

/// The kind a compound selector starts with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectKind {
    /// Video streams.
    Video,
    /// Audio streams.
    Audio,
    /// DVB subtitle streams.
    Subtitle,
    /// Teletext streams.
    Teletext,
    /// Private data streams other than SCTE-35.
    Data,
    /// SCTE-35 cue streams.
    Scte35,
}

/// A compound selector: every stream of `kind` that also has `codec` and `lang` (when given);
/// with `index` only the `index`-th of those (counted from 0, PMT order).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamSelect {
    /// The kind of stream.
    pub kind: SelectKind,
    /// The codec, if the selector names one.
    pub codec: Option<Codec>,
    /// The language, if the selector names one (ISO 639-2; bibliographic and terminology
    /// codes are equal: `dut` matches `nld`).
    pub lang: Option<Lang>,
    /// The position among the matching streams, counted from 0.
    pub index: Option<u32>,
}

impl StreamSelect {
    /// Every stream of `kind`.
    #[must_use]
    pub const fn kind(kind: SelectKind) -> Self {
        Self {
            kind,
            codec: None,
            lang: None,
            index: None,
        }
    }
}

impl From<u16> for PidRef {
    fn from(pid: u16) -> Self {
        Self::Pid(pid)
    }
}

/// Codec names accepted by the `codec:<name>` selector, with the codec they select.
pub const CODEC_NAMES: &[(&str, Codec)] = &[
    ("mpeg1video", Codec::Mpeg1Video),
    ("mpeg2video", Codec::Mpeg2Video),
    ("mpeg4video", Codec::Mpeg4Video),
    ("h264", Codec::H264),
    ("hevc", Codec::Hevc),
    ("mp1", Codec::Mpeg1Audio),
    ("mp2", Codec::Mpeg2Audio),
    ("aac", Codec::AacAdts),
    ("aac_latm", Codec::AacLatm),
    ("ac3", Codec::Ac3),
    ("eac3", Codec::Eac3),
    ("dts", Codec::Dts),
    ("dvb_subtitle", Codec::DvbSubtitle),
    ("teletext", Codec::Teletext),
];

/// The codec for a `codec:<name>` selector name.
#[must_use]
pub fn codec_by_name(name: &str) -> Option<Codec> {
    CODEC_NAMES
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, c)| *c)
}

/// Output PID layout (`processing.pid_layout`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PidLayout {
    /// Keep the input PIDs, except where `pid_map` changes them.
    #[default]
    Preserve,
    /// Assign output PIDs by role (see the module docs).
    Normalize,
}

/// Language preferences (`processing.languages`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Languages {
    /// Audio languages to keep, most preferred first. Empty keeps all audio.
    pub audio: Vec<Lang>,
    /// Subtitle languages to keep, most preferred first. Empty keeps all subtitles.
    pub subtitle: Vec<Lang>,
}

/// Normalized PID of the PMT.
pub const NORMALIZED_PMT_PID: u16 = 0x100;
/// Normalized PID of a PCR PID that is not an elementary stream.
pub const NORMALIZED_PCR_PID: u16 = 0x1F0;

fn normalized_base(kind: StreamKind) -> u16 {
    match kind {
        StreamKind::Video => 0x101,
        StreamKind::Audio => 0x110,
        StreamKind::Subtitle => 0x120,
        StreamKind::Teletext => 0x130,
        StreamKind::Data => 0x140,
    }
}

/// ISO 639-2 bibliographic codes with their terminology code: both name the same language.
const BIBLIOGRAPHIC: &[(&[u8; 3], &[u8; 3])] = &[
    (b"alb", b"sqi"),
    (b"arm", b"hye"),
    (b"baq", b"eus"),
    (b"bur", b"mya"),
    (b"chi", b"zho"),
    (b"cze", b"ces"),
    (b"dut", b"nld"),
    (b"fre", b"fra"),
    (b"geo", b"kat"),
    (b"ger", b"deu"),
    (b"gre", b"ell"),
    (b"ice", b"isl"),
    (b"mac", b"mkd"),
    (b"mao", b"mri"),
    (b"may", b"msa"),
    (b"per", b"fas"),
    (b"rum", b"ron"),
    (b"slo", b"slk"),
    (b"tib", b"bod"),
    (b"wel", b"cym"),
];

/// A language code in lowercase, with a bibliographic ISO 639-2 code replaced by its
/// terminology code (`ger` becomes `deu`).
#[must_use]
pub fn canonical_lang(code: [u8; 3]) -> [u8; 3] {
    let lower = code.map(|b| b.to_ascii_lowercase());
    BIBLIOGRAPHIC
        .iter()
        .find(|(b, _)| **b == lower)
        .map_or(lower, |(_, t)| **t)
}

/// Whether two language codes name the same language (case-insensitive; `dut` equals `nld`).
#[must_use]
pub fn lang_eq(a: Lang, b: [u8; 3]) -> bool {
    canonical_lang(a) == canonical_lang(b)
}

fn stream_lang(s: &PmtStream) -> Option<[u8; 3]> {
    s.language().map(|l| l.0)
}

/// Facts about the input program that selectors are matched against.
struct Facts<'a> {
    input: &'a InputProgram,
    kinds: Vec<StreamKind>,
    codecs: Vec<Codec>,
    langs: Vec<Option<[u8; 3]>>,
}

impl<'a> Facts<'a> {
    fn new(input: &'a InputProgram) -> Self {
        let streams = &input.pmt.streams;
        let codecs: Vec<Codec> = streams.iter().map(PmtStream::codec).collect();
        Self {
            input,
            kinds: codecs.iter().map(|c| c.kind()).collect(),
            codecs,
            langs: streams.iter().map(stream_lang).collect(),
        }
    }

    /// Whether `pid` is a PID of the program: an elementary stream, the PMT or the PCR PID.
    fn present(&self, pid: u16) -> bool {
        pid == self.input.pmt_pid
            || (pid == self.input.pmt.pcr_pid && pid != PID_NULL)
            || self.input.pmt.streams.iter().any(|s| s.pid == pid)
    }

    /// The index of the alternative of `alts` that is used: the first whose matches (passed
    /// through `keep`) contain a PID of the program, else the last. `out` holds its matches
    /// (only those `keep` passes for one that matched).
    fn choose(
        &self,
        alts: &[PidRef],
        keep: impl Fn(u16) -> bool,
        out: &mut Vec<u16>,
    ) -> Option<usize> {
        let last = alts.len().checked_sub(1)?;
        for (i, alt) in alts.iter().enumerate() {
            self.matches(alt, out);
            out.retain(|p| self.present(*p) && keep(*p));
            if !out.is_empty() {
                return Some(i);
            }
        }
        if let Some(alt) = alts.get(last) {
            self.matches(alt, out);
            out.retain(|p| keep(*p));
        }
        Some(last)
    }

    /// Input PIDs matched by `r`, in PMT order (PMT and PCR PIDs for those selectors).
    fn matches(&self, r: &PidRef, out: &mut Vec<u16>) {
        out.clear();
        let pmt = &self.input.pmt;
        match *r {
            PidRef::First(ref alts) => {
                self.choose(alts, |_| true, out);
            }
            PidRef::Pid(pid) => out.push(pid),
            PidRef::Pmt => out.push(self.input.pmt_pid),
            PidRef::Pcr => {
                if pmt.pcr_pid != PID_NULL {
                    out.push(pmt.pcr_pid);
                }
            }
            PidRef::AudioIndex(n) => self.nth_of(n, |k| k == StreamKind::Audio, out),
            PidRef::VideoIndex(n) => self.nth_of(n, |k| k == StreamKind::Video, out),
            PidRef::TeletextIndex(n) => self.nth_of(n, |k| k == StreamKind::Teletext, out),
            PidRef::SubtitleIndex(n) => self.nth_of(n, |k| k == StreamKind::Subtitle, out),
            PidRef::Select(sel) => {
                let mut matching = pmt
                    .streams
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| self.select_matches(sel, *i))
                    .map(|(_, s)| s.pid);
                match sel.index {
                    Some(n) => out.extend(matching.nth(usize::try_from(n).unwrap_or(usize::MAX))),
                    None => out.extend(matching),
                }
            }
            _ => {
                for (i, s) in pmt.streams.iter().enumerate() {
                    if self.stream_matches(r, i) {
                        out.push(s.pid);
                    }
                }
            }
        }
    }

    /// The PID of the `n`-th stream (counted from 0, PMT order) whose kind passes `want`.
    fn nth_of(&self, n: u32, want: impl Fn(StreamKind) -> bool, out: &mut Vec<u16>) {
        let nth = self
            .input
            .pmt
            .streams
            .iter()
            .zip(&self.kinds)
            .filter(|(_, k)| want(**k))
            .nth(usize::try_from(n).unwrap_or(usize::MAX));
        if let Some((s, _)) = nth {
            out.push(s.pid);
        }
    }

    /// Whether stream `i` has the kind, codec and language of `sel` (the position is applied
    /// by the caller).
    fn select_matches(&self, sel: StreamSelect, i: usize) -> bool {
        let kind_ok = match sel.kind {
            SelectKind::Video => self.stream_matches(&PidRef::Video, i),
            SelectKind::Audio => self.stream_matches(&PidRef::Audio, i),
            SelectKind::Subtitle => self.stream_matches(&PidRef::Subtitle, i),
            SelectKind::Teletext => self.stream_matches(&PidRef::Teletext, i),
            SelectKind::Data => self.stream_matches(&PidRef::Data, i),
            SelectKind::Scte35 => self.stream_matches(&PidRef::Scte35, i),
        };
        kind_ok
            && sel.codec.is_none_or(|c| self.codecs.get(i) == Some(&c))
            && sel.lang.is_none_or(|l| {
                self.langs
                    .get(i)
                    .copied()
                    .flatten()
                    .is_some_and(|x| lang_eq(l, x))
            })
    }

    fn stream_matches(&self, r: &PidRef, i: usize) -> bool {
        let kind = self.kinds.get(i).copied();
        let lang = self.langs.get(i).copied().flatten();
        match *r {
            PidRef::Video => kind == Some(StreamKind::Video),
            PidRef::Audio => kind == Some(StreamKind::Audio),
            PidRef::AudioLang(l) => {
                kind == Some(StreamKind::Audio) && lang.is_some_and(|x| lang_eq(l, x))
            }
            PidRef::Subtitle => kind == Some(StreamKind::Subtitle),
            PidRef::SubtitleLang(l) => {
                kind == Some(StreamKind::Subtitle) && lang.is_some_and(|x| lang_eq(l, x))
            }
            PidRef::Teletext => kind == Some(StreamKind::Teletext),
            PidRef::Codec(c) => self.codecs.get(i) == Some(&c),
            PidRef::Scte35 => {
                self.codecs.get(i) == Some(&Codec::Other(gammity_ts::scte35::STREAM_TYPE))
            }
            PidRef::Data => {
                kind == Some(StreamKind::Data)
                    && self.codecs.get(i) != Some(&Codec::Other(gammity_ts::scte35::STREAM_TYPE))
            }
            PidRef::Pid(_)
            | PidRef::Pmt
            | PidRef::Pcr
            | PidRef::AudioIndex(_)
            | PidRef::VideoIndex(_)
            | PidRef::TeletextIndex(_)
            | PidRef::SubtitleIndex(_)
            | PidRef::Select(_)
            | PidRef::First(_) => false,
        }
    }

    fn set_of(&self, refs: &[PidRef]) -> PidSet {
        let mut set = PidSet::default();
        let mut buf = Vec::new();
        for r in refs {
            self.matches(r, &mut buf);
            for &pid in &buf {
                set.insert(pid);
            }
        }
        set
    }
}

/// Input PIDs matched by `r` against `input`, in PMT order (for a position selector at most
/// one). `pid_map` maps the first of them.
#[must_use]
pub fn select_pids(r: &PidRef, input: &InputProgram) -> Vec<u16> {
    let mut out = Vec::new();
    Facts::new(input).matches(r, &mut out);
    out
}

/// The input PIDs of the program `r` matches against `input` (literal PIDs that are not in
/// the program left out): what makes a fallback alternative count as matching.
#[must_use]
pub fn present_pids(r: &PidRef, input: &InputProgram) -> Vec<u16> {
    let facts = Facts::new(input);
    let mut out = Vec::new();
    facts.matches(r, &mut out);
    out.retain(|p| facts.present(*p));
    out
}

/// The index of the alternative of a [`PidRef::First`] that is used against `input` (the
/// first that matches a PID of the program, else the last); `None` for any other selector.
#[must_use]
pub fn chosen_alternative(r: &PidRef, input: &InputProgram) -> Option<usize> {
    match r {
        PidRef::First(alts) => Facts::new(input).choose(alts, |_| true, &mut Vec::new()),
        _ => None,
    }
}

/// Input PIDs matched by `refs` against `input` (for passthrough mode, which only drops).
#[must_use]
pub(crate) fn matched_pids(refs: &[PidRef], input: Option<&InputProgram>) -> PidSet {
    match input {
        Some(input) => Facts::new(input).set_of(refs),
        None => {
            let mut set = PidSet::default();
            for r in refs {
                // Without a PMT nothing can be matched; a fallback counts by its first
                // alternative.
                let r = match r {
                    PidRef::First(alts) => alts.first().unwrap_or(r),
                    other => other,
                };
                if let PidRef::Pid(pid) = r {
                    set.insert(*pid);
                }
            }
            set
        }
    }
}

/// One elementary stream of the output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LaidOutStream {
    /// Index into the input PMT's streams.
    pub index: usize,
    /// Input PID.
    pub input_pid: u16,
    /// Proposed output PID (collisions are resolved by the PSI builder).
    pub output_pid: u16,
}

/// Result of [`resolve`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    /// Passing streams in output order.
    pub streams: Vec<LaidOutStream>,
    /// Proposed output PMT PID.
    pub pmt_pid: u16,
    /// Input PIDs that pass the filters (streams and a dedicated PCR PID alike).
    pub(crate) passing: PidSet,
    /// Explicit `pid_map` result: input PID -> output PID.
    pub explicit: Vec<(u16, u16)>,
    /// Proposed output PID of a PCR PID that is not one of the passing streams.
    pub pcr_pid: Option<u16>,
}

impl Layout {
    /// The explicitly mapped output PID of an input PID.
    #[must_use]
    pub fn explicit(&self, pid: u16) -> Option<u16> {
        self.explicit
            .iter()
            .find(|(from, _)| *from == pid)
            .map(|(_, to)| *to)
    }
}

/// Per-role counters of the normalized layout.
#[derive(Default)]
struct Counters([u16; 5]);

impl Counters {
    /// The next free normalized PID of `kind`, skipping `reserved` PIDs.
    fn next(&mut self, kind: StreamKind, reserved: &PidSet) -> u16 {
        let idx = match kind {
            StreamKind::Video => 0,
            StreamKind::Audio => 1,
            StreamKind::Subtitle => 2,
            StreamKind::Teletext => 3,
            StreamKind::Data => 4,
        };
        let base = normalized_base(kind);
        let Some(counter) = self.0.get_mut(idx) else {
            return base;
        };
        loop {
            let pid = base.saturating_add(*counter);
            *counter += 1;
            if !reserved.contains(pid) || pid >= PID_NULL - 1 {
                return pid;
            }
        }
    }
}

/// Resolves selectors, languages and the PID layout against the input program.
#[must_use]
pub fn resolve(spec: &ProcessingSpec, input: &InputProgram) -> Layout {
    let facts = Facts::new(input);
    let pmt = &input.pmt;

    // Explicit rewrites first: the first matching input PID per entry.
    let mut explicit: Vec<(u16, u16)> = Vec::new();
    let mut buf = Vec::new();
    for m in &spec.pid_map {
        if !(0x0010..PID_NULL).contains(&m.to) {
            continue;
        }
        let unmapped = |p: u16| !explicit.iter().any(|(f, _)| *f == p);
        match &m.from {
            // Fallbacks: the first alternative with a stream that is not mapped yet.
            PidRef::First(alts) => {
                facts.choose(alts, unmapped, &mut buf);
            }
            other => facts.matches(other, &mut buf),
        }
        if let Some(&from) = buf.iter().find(|p| unmapped(**p)) {
            explicit.push((from, m.to));
        } else if !matches!(m.from, PidRef::Pid(_)) {
            // Not an error: the entry comes back when a PMT with such a stream arrives.
            tracing::warn!(
                program = pmt.program_number,
                selector = ?m.from,
                to = m.to,
                "pid_map: the selector matches no (unmapped) stream of the program; the entry is inactive"
            );
        }
    }

    let keep = (!spec.keep_pids.is_empty()).then(|| facts.set_of(&spec.keep_pids));
    let drop = facts.set_of(&spec.drop_pids);
    let filters_pass =
        |pid: u16| keep.as_ref().is_none_or(|k| k.contains(pid)) && !drop.contains(pid);

    // Language filters and preference order.
    let mut order: Vec<usize> = (0..pmt.streams.len())
        .filter(|&i| pmt.streams.get(i).is_some_and(|s| filters_pass(s.pid)))
        .collect();
    for (kind, prefs, fallback_all) in [
        (StreamKind::Audio, &spec.languages.audio, true),
        (StreamKind::Subtitle, &spec.languages.subtitle, false),
    ] {
        if prefs.is_empty() {
            continue;
        }
        let rank = |i: usize| -> Option<usize> {
            let lang = facts.langs.get(i).copied().flatten()?;
            prefs.iter().position(|p| lang_eq(*p, lang))
        };
        let slots: Vec<usize> = order
            .iter()
            .enumerate()
            .filter(|(_, i)| facts.kinds.get(**i) == Some(&kind))
            .map(|(pos, _)| pos)
            .collect();
        let mut chosen: Vec<usize> = slots
            .iter()
            .filter_map(|&pos| order.get(pos).copied())
            .filter(|&i| rank(i).is_some())
            .collect();
        if chosen.is_empty() && fallback_all {
            continue;
        }
        chosen.sort_by_key(|&i| rank(i).unwrap_or(usize::MAX));
        // Fill the role's slots with the chosen streams in preference order, drop the rest.
        let mut chosen_iter = chosen.into_iter();
        let mut remove = Vec::new();
        for &pos in &slots {
            match chosen_iter.next() {
                Some(i) => {
                    if let Some(slot) = order.get_mut(pos) {
                        *slot = i;
                    }
                }
                None => remove.push(pos),
            }
        }
        for pos in remove.into_iter().rev() {
            order.remove(pos);
        }
    }

    let mut reserved = PidSet::default();
    for (_, to) in &explicit {
        reserved.insert(*to);
    }
    let normalize = spec.pid_layout == PidLayout::Normalize;
    let mut counters = Counters::default();
    let mut passing = PidSet::default();
    let mut streams = Vec::with_capacity(order.len());
    for i in order {
        let Some(s) = pmt.streams.get(i) else {
            continue;
        };
        let kind = facts.kinds.get(i).copied().unwrap_or(StreamKind::Data);
        let output_pid = match explicit.iter().find(|(f, _)| *f == s.pid) {
            Some((_, to)) => *to,
            None if normalize => counters.next(kind, &reserved),
            None => s.pid,
        };
        passing.insert(s.pid);
        streams.push(LaidOutStream {
            index: i,
            input_pid: s.pid,
            output_pid,
        });
    }

    let pmt_pid = match explicit.iter().find(|(f, _)| *f == input.pmt_pid) {
        Some((_, to)) => *to,
        None if normalize => NORMALIZED_PMT_PID,
        None => input.pmt_pid,
    };
    let pcr_pid = (pmt.pcr_pid != PID_NULL && !streams.iter().any(|s| s.input_pid == pmt.pcr_pid))
        .then(|| match explicit.iter().find(|(f, _)| *f == pmt.pcr_pid) {
            Some((_, to)) => *to,
            None if normalize && !pmt.streams.iter().any(|s| s.pid == pmt.pcr_pid) => {
                NORMALIZED_PCR_PID
            }
            None if normalize => {
                // A dropped stream that carries the PCR: keep its normalized role number.
                let kind = pmt
                    .streams
                    .iter()
                    .position(|s| s.pid == pmt.pcr_pid)
                    .and_then(|i| facts.kinds.get(i).copied())
                    .unwrap_or(StreamKind::Data);
                counters.next(kind, &reserved)
            }
            None => pmt.pcr_pid,
        });
    if pmt.pcr_pid != PID_NULL && filters_pass(pmt.pcr_pid) {
        passing.insert(pmt.pcr_pid);
    }

    Layout {
        streams,
        pmt_pid,
        passing,
        explicit,
        pcr_pid,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stream::stages::PidMapping;
    use gammity_ts::descriptor::tag;
    use gammity_ts::{Descriptor, Pmt};

    fn lang(code: &[u8; 3]) -> Descriptor {
        let mut d = code.to_vec();
        d.push(0);
        Descriptor::new(tag::ISO_639_LANGUAGE, d).expect("descriptor")
    }

    fn es(stream_type: u8, pid: u16, l: Option<&[u8; 3]>) -> PmtStream {
        PmtStream {
            stream_type,
            pid,
            descriptors: l.map(lang).into_iter().collect(),
        }
    }

    fn program(pmt_pid: u16, streams: Vec<PmtStream>) -> InputProgram {
        InputProgram {
            transport_stream_id: 1,
            pmt_pid,
            pmt: Pmt {
                program_number: 1,
                version: 0,
                current_next: true,
                section_number: 0,
                last_section_number: 0,
                pcr_pid: streams.first().map_or(PID_NULL, |s| s.pid),
                program_descriptors: Vec::new(),
                streams,
            },
        }
    }

    fn sample() -> InputProgram {
        program(
            0x1000,
            vec![
                es(0x1B, 0x200, None),
                es(0x03, 0x201, Some(b"eng")),
                es(0x03, 0x202, Some(b"nld")),
                es(0x0F, 0x203, Some(b"deu")),
            ],
        )
    }

    fn out(l: &Layout) -> Vec<(u16, u16)> {
        l.streams
            .iter()
            .map(|s| (s.input_pid, s.output_pid))
            .collect()
    }

    #[test]
    fn selectors_resolve_against_the_pmt() {
        let input = sample();
        let f = Facts::new(&input);
        let mut buf = Vec::new();
        for (r, want) in [
            (PidRef::Video, vec![0x200]),
            (PidRef::Audio, vec![0x201, 0x202, 0x203]),
            (PidRef::AudioLang(*b"NLD"), vec![0x202]),
            (PidRef::AudioIndex(2), vec![0x203]),
            (PidRef::AudioIndex(3), vec![]),
            (PidRef::Codec(Codec::AacAdts), vec![0x203]),
            (PidRef::Pmt, vec![0x1000]),
            (PidRef::Pcr, vec![0x200]),
            (PidRef::Teletext, vec![]),
            (PidRef::Data, vec![]),
        ] {
            f.matches(&r, &mut buf);
            assert_eq!(buf, want, "{r:?}");
        }
    }

    #[test]
    fn teletext_and_subtitle_indexes_count_their_own_kind() {
        let private = |pid: u16, tag: u8| PmtStream {
            stream_type: 0x06,
            pid,
            descriptors: vec![Descriptor::new(tag, vec![b'n', b'l', b'd', 0, 0, 1, 0, 1]).unwrap()],
        };
        // Teletext, two DVB subtitle streams, teletext again.
        let input = program(
            0x1000,
            vec![
                es(0x1B, 0x200, None),
                private(0x210, tag::TELETEXT),
                private(0x211, tag::SUBTITLING),
                private(0x212, tag::SUBTITLING),
                private(0x213, tag::TELETEXT),
            ],
        );
        let f = Facts::new(&input);
        let mut buf = Vec::new();
        for (r, want) in [
            (PidRef::TeletextIndex(0), vec![0x210]),
            (PidRef::TeletextIndex(1), vec![0x213]),
            (PidRef::TeletextIndex(2), vec![]),
            (PidRef::SubtitleIndex(0), vec![0x211]),
            (PidRef::SubtitleIndex(1), vec![0x212]),
            (PidRef::SubtitleIndex(2), vec![]),
        ] {
            f.matches(&r, &mut buf);
            assert_eq!(buf, want, "{r:?}");
        }
    }

    #[test]
    fn languages_filter_and_order_audio() {
        let spec = ProcessingSpec {
            languages: Languages {
                audio: vec![*b"nld", *b"eng"],
                subtitle: Vec::new(),
            },
            ..ProcessingSpec::default()
        };
        let l = resolve(&spec, &sample());
        assert_eq!(
            out(&l),
            vec![(0x200, 0x200), (0x202, 0x202), (0x201, 0x201)]
        );
        // No match at all: every audio stream stays.
        let spec = ProcessingSpec {
            languages: Languages {
                audio: vec![*b"fra"],
                subtitle: Vec::new(),
            },
            ..ProcessingSpec::default()
        };
        assert_eq!(resolve(&spec, &sample()).streams.len(), 4);
    }

    #[test]
    fn normalize_assigns_by_role_and_respects_pid_map() {
        let spec = ProcessingSpec {
            pid_layout: PidLayout::Normalize,
            drop_pids: vec![PidRef::AudioLang(*b"eng")],
            pid_map: vec![PidMapping {
                from: PidRef::Codec(Codec::AacAdts),
                to: 0x110,
            }],
            ..ProcessingSpec::default()
        };
        let l = resolve(&spec, &sample());
        assert_eq!(l.pmt_pid, NORMALIZED_PMT_PID);
        // The explicit target 0x110 is skipped by the normalized audio numbering.
        assert_eq!(
            out(&l),
            vec![(0x200, 0x101), (0x202, 0x111), (0x203, 0x110)]
        );
        assert_eq!(l.pcr_pid, None, "PCR is the (kept) video stream");
    }

    #[test]
    fn keep_by_selector_and_pid_map_first_match() {
        let spec = ProcessingSpec {
            keep_pids: vec![PidRef::Video, PidRef::AudioIndex(0)],
            pid_map: vec![PidMapping {
                from: PidRef::Audio,
                to: 0x300,
            }],
            ..ProcessingSpec::default()
        };
        let l = resolve(&spec, &sample());
        assert_eq!(out(&l), vec![(0x200, 0x200), (0x201, 0x300)]);
    }

    fn sel(
        kind: SelectKind,
        codec: Option<Codec>,
        lang: Option<&[u8; 3]>,
        index: Option<u32>,
    ) -> PidRef {
        PidRef::Select(StreamSelect {
            kind,
            codec,
            lang: lang.copied(),
            index,
        })
    }

    /// Video, MPEG-1 audio eng and nld, AAC deu (as `ger`), AAC nld (as `dut`), MPEG-2 audio nld.
    fn multi_audio() -> InputProgram {
        program(
            0x1000,
            vec![
                es(0x1B, 0x200, None),
                es(0x03, 0x201, Some(b"eng")),
                es(0x03, 0x202, Some(b"nld")),
                es(0x0F, 0x203, Some(b"ger")),
                es(0x0F, 0x204, Some(b"dut")),
                es(0x04, 0x205, Some(b"nld")),
            ],
        )
    }

    #[test]
    fn compound_selectors_match_every_given_part() {
        let input = multi_audio();
        for (r, want) in [
            (
                sel(SelectKind::Audio, Some(Codec::AacAdts), None, None),
                vec![0x203, 0x204],
            ),
            // `dut` in the PMT equals `nld` in the selector, and the other way round.
            (
                sel(SelectKind::Audio, Some(Codec::AacAdts), Some(b"nld"), None),
                vec![0x204],
            ),
            (
                sel(SelectKind::Audio, None, Some(b"deu"), None),
                vec![0x203],
            ),
            (
                sel(SelectKind::Audio, None, Some(b"dut"), None),
                vec![0x202, 0x204, 0x205],
            ),
            (PidRef::AudioLang(*b"ger"), vec![0x203]),
            // The position counts the streams that match the rest.
            (
                sel(SelectKind::Audio, None, Some(b"nld"), Some(1)),
                vec![0x204],
            ),
            (sel(SelectKind::Audio, None, Some(b"nld"), Some(3)), vec![]),
            (sel(SelectKind::Video, None, None, Some(0)), vec![0x200]),
            (
                sel(SelectKind::Video, Some(Codec::Hevc), None, None),
                vec![],
            ),
            (
                sel(SelectKind::Audio, None, None, None),
                vec![0x201, 0x202, 0x203, 0x204, 0x205],
            ),
            (sel(SelectKind::Teletext, None, None, None), vec![]),
        ] {
            assert_eq!(select_pids(&r, &input), want, "{r:?}");
        }
        assert_eq!(canonical_lang(*b"GER"), *b"deu");
        assert!(lang_eq(*b"FRE", *b"fra"));
        assert!(!lang_eq(*b"nld", *b"eng"));
    }

    #[test]
    fn pid_map_selector_maps_the_first_match_and_filters_match_all() {
        let input = multi_audio();
        let spec = ProcessingSpec {
            pid_map: vec![
                PidMapping {
                    from: sel(SelectKind::Audio, Some(Codec::AacAdts), None, None),
                    to: 0x300,
                },
                // Matches nothing: the entry is inactive, nothing else changes.
                PidMapping {
                    from: sel(SelectKind::Audio, None, Some(b"fra"), None),
                    to: 0x301,
                },
                PidMapping {
                    from: sel(SelectKind::Audio, None, Some(b"nld"), Some(0)),
                    to: 0x302,
                },
            ],
            ..ProcessingSpec::default()
        };
        let l = resolve(&spec, &input);
        assert_eq!(l.explicit, vec![(0x203, 0x300), (0x202, 0x302)]);
        assert_eq!(
            out(&l),
            vec![
                (0x200, 0x200),
                (0x201, 0x201),
                (0x202, 0x302),
                (0x203, 0x300),
                (0x204, 0x204),
                (0x205, 0x205),
            ]
        );
        // A filter drops every stream that matches all parts: MPEG-1 audio in Dutch only.
        let spec = ProcessingSpec {
            drop_pids: vec![sel(
                SelectKind::Audio,
                Some(Codec::Mpeg1Audio),
                Some(b"nld"),
                None,
            )],
            ..ProcessingSpec::default()
        };
        let passing: Vec<u16> = resolve(&spec, &input)
            .streams
            .iter()
            .map(|s| s.input_pid)
            .collect();
        assert_eq!(passing, vec![0x200, 0x201, 0x203, 0x204, 0x205]);
    }

    #[test]
    fn pid_map_selector_follows_a_new_pmt() {
        let spec = ProcessingSpec {
            pid_map: vec![PidMapping {
                from: sel(SelectKind::Audio, Some(Codec::AacAdts), Some(b"nld"), None),
                to: 0x300,
            }],
            ..ProcessingSpec::default()
        };
        assert_eq!(
            resolve(&spec, &multi_audio()).explicit,
            vec![(0x204, 0x300)]
        );
        // The provider moves the Dutch AAC track to another PID: the mapping follows.
        let moved = program(
            0x1000,
            vec![
                es(0x1B, 0x200, None),
                es(0x0F, 0x210, Some(b"eng")),
                es(0x0F, 0x211, Some(b"nld")),
            ],
        );
        assert_eq!(resolve(&spec, &moved).explicit, vec![(0x211, 0x300)]);
        // And it goes inactive while no such track exists.
        let none = program(0x1000, vec![es(0x1B, 0x200, None)]);
        assert!(resolve(&spec, &none).explicit.is_empty());
    }

    fn first(alts: Vec<PidRef>) -> PidRef {
        PidRef::First(alts.into())
    }

    #[test]
    fn a_fallback_uses_the_first_alternative_that_matches() {
        let input = multi_audio();
        let aac_fra = sel(SelectKind::Audio, Some(Codec::AacAdts), Some(b"fra"), None);
        let aac_nld = sel(SelectKind::Audio, Some(Codec::AacAdts), Some(b"nld"), None);
        let nld = sel(SelectKind::Audio, None, Some(b"nld"), None);
        let audio0 = PidRef::AudioIndex(0);
        for (alts, want, chosen) in [
            // The preferred alternative matches: the fallbacks are ignored.
            (vec![aac_nld.clone(), nld.clone()], vec![0x204], 0),
            // The first alternative is absent: the second is used, all of its matches.
            (
                vec![aac_fra.clone(), nld.clone()],
                vec![0x202, 0x204, 0x205],
                1,
            ),
            (
                vec![aac_fra.clone(), aac_fra.clone(), audio0],
                vec![0x201],
                2,
            ),
            // A literal PID counts only when the program has it, except as the last resort.
            (vec![PidRef::Pid(0x999), aac_nld.clone()], vec![0x204], 1),
            (vec![PidRef::Pid(0x203), aac_nld], vec![0x203], 0),
            (vec![aac_fra.clone(), PidRef::Pid(0x999)], vec![0x999], 1),
            (vec![aac_fra.clone(), PidRef::Pmt], vec![0x1000], 1),
            // Nothing matches: the last alternative's (empty) result.
            (vec![aac_fra, PidRef::Teletext], vec![], 1),
        ] {
            let r = first(alts);
            assert_eq!(select_pids(&r, &input), want, "{r:?}");
            assert_eq!(chosen_alternative(&r, &input), Some(chosen), "{r:?}");
        }
        assert_eq!(chosen_alternative(&nld, &input), None);
        assert_eq!(present_pids(&PidRef::Pid(0x999), &input), Vec::<u16>::new());
        assert_eq!(present_pids(&PidRef::Pid(0x200), &input), vec![0x200]);
    }

    #[test]
    fn fallbacks_in_keep_and_drop_resolve_per_entry_and_union() {
        let input = multi_audio();
        let passing = |spec: &ProcessingSpec| -> Vec<u16> {
            resolve(spec, &input)
                .streams
                .iter()
                .map(|s| s.input_pid)
                .collect()
        };
        let spec = ProcessingSpec {
            keep_pids: vec![
                PidRef::Video,
                // No French audio: the Dutch AAC track is kept instead.
                first(vec![
                    PidRef::AudioLang(*b"fra"),
                    sel(SelectKind::Audio, Some(Codec::AacAdts), Some(b"nld"), None),
                ]),
                first(vec![PidRef::AudioLang(*b"eng"), PidRef::AudioIndex(1)]),
            ],
            ..ProcessingSpec::default()
        };
        assert_eq!(passing(&spec), vec![0x200, 0x201, 0x204]);
        let spec = ProcessingSpec {
            drop_pids: vec![first(vec![
                PidRef::Subtitle,
                sel(SelectKind::Audio, Some(Codec::Mpeg2Audio), None, None),
                PidRef::Audio,
            ])],
            ..ProcessingSpec::default()
        };
        assert_eq!(passing(&spec), vec![0x200, 0x201, 0x202, 0x203, 0x204]);
        // Without a PMT (passthrough before the first one) a fallback counts by its first
        // alternative.
        let refs = [first(vec![PidRef::Pid(0x300), PidRef::Pid(0x301)])];
        let set = matched_pids(&refs, None);
        assert!(set.contains(0x300) && !set.contains(0x301));
    }

    #[test]
    fn pid_map_with_a_fallback_maps_the_first_alternative_with_an_unmapped_stream() {
        let input = multi_audio();
        let aac_nld = sel(SelectKind::Audio, Some(Codec::AacAdts), Some(b"nld"), None);
        let spec = ProcessingSpec {
            pid_map: vec![
                PidMapping {
                    from: first(vec![PidRef::AudioLang(*b"fra"), aac_nld.clone()]),
                    to: 0x300,
                },
                // The Dutch AAC track is mapped already: the fallback takes the next Dutch one.
                PidMapping {
                    from: first(vec![aac_nld, PidRef::AudioLang(*b"nld")]),
                    to: 0x301,
                },
                // Nothing matches: inactive.
                PidMapping {
                    from: first(vec![PidRef::AudioLang(*b"fra"), PidRef::Teletext]),
                    to: 0x302,
                },
            ],
            ..ProcessingSpec::default()
        };
        assert_eq!(
            resolve(&spec, &input).explicit,
            vec![(0x204, 0x300), (0x202, 0x301)]
        );
    }

    #[test]
    fn a_fallback_switches_back_when_the_preferred_stream_appears() {
        let spec = ProcessingSpec {
            pid_map: vec![PidMapping {
                from: first(vec![
                    sel(SelectKind::Audio, Some(Codec::AacAdts), Some(b"nld"), None),
                    PidRef::AudioIndex(0),
                ]),
                to: 0x300,
            }],
            keep_pids: vec![
                PidRef::Video,
                first(vec![PidRef::AudioLang(*b"nld"), PidRef::AudioIndex(0)]),
            ],
            ..ProcessingSpec::default()
        };
        // The provider sends English only: the fallback (first audio track) is used.
        let english = program(
            0x1000,
            vec![es(0x1B, 0x200, None), es(0x0F, 0x210, Some(b"eng"))],
        );
        let l = resolve(&spec, &english);
        assert_eq!(l.explicit, vec![(0x210, 0x300)]);
        assert_eq!(out(&l), vec![(0x200, 0x200), (0x210, 0x300)]);
        // A later PMT brings the Dutch AAC track: the preferred alternative wins again.
        let both = program(
            0x1000,
            vec![
                es(0x1B, 0x200, None),
                es(0x0F, 0x210, Some(b"eng")),
                es(0x0F, 0x211, Some(b"nld")),
            ],
        );
        let l = resolve(&spec, &both);
        assert_eq!(l.explicit, vec![(0x211, 0x300)]);
        assert_eq!(out(&l), vec![(0x200, 0x200), (0x211, 0x300)]);
        // And back to the fallback when it disappears.
        assert_eq!(resolve(&spec, &english).explicit, vec![(0x210, 0x300)]);
    }

    #[test]
    fn codec_names_are_unique() {
        for (i, (n, c)) in CODEC_NAMES.iter().enumerate() {
            assert_eq!(codec_by_name(n), Some(*c));
            assert!(CODEC_NAMES[..i].iter().all(|(m, _)| m != n));
        }
    }
}
