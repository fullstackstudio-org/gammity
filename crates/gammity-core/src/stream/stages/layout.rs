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
//!   an input PID that is already mapped by an earlier entry is not mapped again.
//! - [`PidLayout::Normalize`]: PMT `0x100`, video `0x101+n`, audio `0x110+n`, DVB subtitles
//!   `0x120+n`, teletext `0x130+n`, everything else `0x140+n`, where `n` counts the passing
//!   streams of that role in output order. A PCR PID that is not an elementary stream gets
//!   `0x1F0`. Explicit `pid_map` entries win; normalized numbers skip the PIDs they occupy.

use gammity_ts::packet::PID_NULL;
use gammity_ts::{Codec, PmtStream, StreamKind};

use crate::analyzer::psi::PidSet;
use crate::stream::stages::{InputProgram, ProcessingSpec};

/// A three-letter ISO 639-2 language code (compared case-insensitively).
pub type Lang = [u8; 3];

/// Selects PIDs of the selected program, by number or by role.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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

fn lang_eq(a: Lang, b: [u8; 3]) -> bool {
    a.eq_ignore_ascii_case(&b)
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

    /// Input PIDs matched by `r`, in PMT order (PMT and PCR PIDs for those selectors).
    fn matches(&self, r: PidRef, out: &mut Vec<u16>) {
        out.clear();
        let pmt = &self.input.pmt;
        match r {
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

    fn stream_matches(&self, r: PidRef, i: usize) -> bool {
        let kind = self.kinds.get(i).copied();
        let lang = self.langs.get(i).copied().flatten();
        match r {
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
            | PidRef::SubtitleIndex(_) => false,
        }
    }

    fn set_of(&self, refs: &[PidRef]) -> PidSet {
        let mut set = PidSet::default();
        let mut buf = Vec::new();
        for &r in refs {
            self.matches(r, &mut buf);
            for &pid in &buf {
                set.insert(pid);
            }
        }
        set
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
        facts.matches(m.from, &mut buf);
        if let Some(&from) = buf.iter().find(|p| !explicit.iter().any(|(f, _)| f == *p)) {
            explicit.push((from, m.to));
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
            f.matches(r, &mut buf);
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
            f.matches(r, &mut buf);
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

    #[test]
    fn codec_names_are_unique() {
        for (i, (n, c)) in CODEC_NAMES.iter().enumerate() {
            assert_eq!(codec_by_name(n), Some(*c));
            assert!(CODEC_NAMES[..i].iter().all(|(m, _)| m != n));
        }
    }
}
