//! Role-based normalization of the source feed (task 13.12): a fallback goes through the
//! transcoder without changing the renditions.
//!
//! The command builder maps the source tracks by PID (`-map 0:i:<pid>`), and ffmpeg opens one
//! decoder per PID when it starts. A failover inside the source stream (main to a slate or a
//! looping file) brings other PIDs, another program number and other track counts, so without
//! help the worker had to be restarted and the renditions changed their PMT.
//!
//! The [`Normalizer`] sits in the feeder, in front of the timeline rewriter, and makes ffmpeg see
//! one fixed program, the [`Layout`] (the main's PAT and PMT):
//!
//! - It reads the PAT and PMT of whatever the source currently carries and maps its tracks onto
//!   the layout by **role**, never by PID: the video by order; audio by language first, then by
//!   order (an audio track only takes the place of one with the same codec); DVB subtitles by
//!   language, then order; teletext, SCTE-35 and other data by order. A track of the source that
//!   has no place in the layout (an extra audio language of the fallback) is dropped.
//! - Mapped packets get the layout's PID and a continuity counter of their own per PID, so a
//!   switch is not a discontinuity for ffmpeg. The source's own PAT and PMT are dropped: the
//!   layout's PAT and PMT are written instead (every time the source sends its PAT, so at the
//!   source's repetition rate). Other SI (`0x01..=0x1F`: CAT, NIT, SDT, EIT, TDT) passes
//!   unchanged.
//! - An audio track of the layout that the source lacks gets **silence** in the layout's codec,
//!   with the sample rate and channel count learned from the track while it was there: MPEG-1/2
//!   Layer II and AAC (ADTS) frames are built here (a frame without allocated bits / without
//!   spectral data decodes to digital silence); AC-3 and E-AC-3 frames are rendered by ffmpeg
//!   once and handed in ([`Normalizer::new`]). The silent frames follow the source's video clock
//!   (DTS, else PCR), so they land on the timeline the rewriter folds afterwards. A subtitle,
//!   teletext or data track the source lacks just carries nothing: it stays in the PMT.
//! - A change of the video codec cannot be hidden from a running decoder: [`Normalizer::take_restart`]
//!   then says why the worker must start again (with the same layout, so the renditions keep
//!   their PMT; only the decoder changes).

use std::collections::{HashMap, HashSet};

use gammity_core::TsChunk;
use gammity_core::analyzer::psi::{PmtEntry, PsiSnapshot as AnalyzerPsi};
use gammity_ts::es_mux::{AacConfig, adts};
use gammity_ts::packet::{TS_PACKET_SIZE, TsPacket, set_cc, set_pid};
use gammity_ts::pes::encode_timestamp;
use gammity_ts::psi::pat::{Pat, PatEntry};
use gammity_ts::psi::pmt::{Codec, Pmt, PmtStream, StreamKind};
use gammity_ts::section::{SectionAssembler, SectionPacketizer};

use crate::command::SourceFacts;

/// 33-bit timestamps.
const TS_WRAP: u64 = 1 << 33;
/// A silent track resynchronises to the video clock when it is further away than this (90 kHz,
/// 2 s): the source switched or looped.
const RESYNC: u64 = 180_000;
/// The layout's PAT and PMT are written at least once per this many packets, also when the
/// source sends no PAT of its own.
const PSI_EVERY: usize = 2_000;

/// The broad role of a track.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Role {
    Video,
    Audio,
    Subtitle,
    Teletext,
    Scte35,
    Data,
}

/// One elementary stream of a program, as the normalizer compares it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Track {
    role: Role,
    pid: u16,
    /// The codec, with the MPEG-1/2 variants folded together.
    codec: Codec,
    language: Option<String>,
    stream_type: u8,
}

fn class(codec: Codec) -> Codec {
    match codec {
        Codec::Mpeg2Audio => Codec::Mpeg1Audio,
        Codec::Mpeg1Video => Codec::Mpeg2Video,
        other => other,
    }
}

fn tracks_of(pmt: &Pmt) -> Vec<Track> {
    pmt.streams
        .iter()
        .map(|s| {
            let codec = s.codec();
            let role = match s.kind() {
                StreamKind::Video => Role::Video,
                StreamKind::Audio => Role::Audio,
                StreamKind::Subtitle => Role::Subtitle,
                StreamKind::Teletext => Role::Teletext,
                StreamKind::Data if gammity_ts::scte35::is_scte35_stream(s) => Role::Scte35,
                StreamKind::Data => Role::Data,
            };
            Track {
                role,
                pid: s.pid,
                codec: class(codec),
                language: language(s),
                stream_type: s.stream_type,
            }
        })
        .collect()
}

fn language(stream: &PmtStream) -> Option<String> {
    let lang = stream.language()?;
    let code = lang.as_str()?.to_ascii_lowercase();
    (code.len() == 3 && code.bytes().all(|b| b.is_ascii_lowercase())).then_some(code)
}

/// The fixed program ffmpeg sees: the PAT entry and PMT of the main (see the module docs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    transport_stream_id: u16,
    pmt_pid: u16,
    pmt: Pmt,
}

impl Layout {
    /// The layout of program `pnr` (or the first program) in PSI packets (a stream's PAT/PMT
    /// snapshot). `None` when the PAT or that PMT is not in them.
    #[must_use]
    pub fn from_psi(chunks: &[TsChunk], pnr: Option<u16>) -> Option<Self> {
        let mut pat_asm = SectionAssembler::new();
        let mut pat = None;
        for packet in packets(chunks) {
            if packet.pid() == 0 {
                pat_asm.push(&packet, |s| {
                    if let Ok(p) = Pat::parse(s) {
                        pat = Some(p);
                    }
                });
            }
        }
        let pat = pat?;
        let (program, pmt_pid) = choose_program(&pat, pnr)?;
        let mut pmt_asm = SectionAssembler::new();
        let mut pmt = None;
        for packet in packets(chunks) {
            if packet.pid() == pmt_pid {
                pmt_asm.push(&packet, |s| {
                    if let Ok(p) = Pmt::parse(s)
                        && p.program_number == program
                    {
                        pmt = Some(p);
                    }
                });
            }
        }
        Some(Self {
            transport_stream_id: pat.transport_stream_id,
            pmt_pid,
            pmt: pmt?,
        })
    }

    fn tracks(&self) -> Vec<Track> {
        tracks_of(&self.pmt)
    }

    /// Whether `other` has the same tracks in the same roles: video codec, audio codecs and
    /// languages, subtitle kinds and languages, data tracks. PIDs and the program number do not
    /// count (the normalizer maps those).
    #[must_use]
    pub fn same_structure(&self, other: &Self) -> bool {
        let key = |t: &Track| (t.role, t.codec, t.language.clone());
        let a: Vec<_> = self.tracks().iter().map(key).collect();
        let b: Vec<_> = other.tracks().iter().map(key).collect();
        a == b
    }

    /// This layout with the video stream(s) declared as `current` declares them (stream type
    /// and descriptors), keeping the PIDs: the decoder ffmpeg opens follows the source while
    /// the tracks stay.
    #[must_use]
    pub fn with_video_of(&self, current: &Self) -> Self {
        let mut out = self.clone();
        let theirs: Vec<&PmtStream> = current
            .pmt
            .streams
            .iter()
            .filter(|s| s.kind() == StreamKind::Video)
            .collect();
        let mut k = 0;
        for s in &mut out.pmt.streams {
            if s.kind() == StreamKind::Video {
                if let Some(t) = theirs.get(k)
                    && class(t.codec()) != class(s.codec())
                {
                    s.stream_type = t.stream_type;
                    s.descriptors.clone_from(&t.descriptors);
                }
                k += 1;
            }
        }
        out
    }

    /// The source facts of this layout (tracks with the layout's PIDs, the program number),
    /// with the service identity of `base`.
    #[must_use]
    pub fn facts(&self, base: &SourceFacts) -> SourceFacts {
        let psi = AnalyzerPsi {
            pat: Some(Pat::new(
                self.transport_stream_id,
                0,
                vec![PatEntry {
                    program_number: self.pmt.program_number,
                    pid: self.pmt_pid,
                }],
            )),
            pmts: vec![PmtEntry {
                pid: self.pmt_pid,
                pmt: self.pmt.clone(),
            }],
        };
        let mut facts = crate::source::facts_from_psi(&psi, None).unwrap_or_default();
        facts.service_name.clone_from(&base.service_name);
        facts.service_provider.clone_from(&base.service_provider);
        facts
    }

    /// The silence ffmpeg must render for this layout: `(codec, multichannel)` of its AC-3 and
    /// E-AC-3 tracks (stereo and 5.1 both, since the channel count is learned later).
    #[must_use]
    pub fn rendered_silence(&self) -> Vec<(SilenceCodec, bool)> {
        let mut out = Vec::new();
        for t in self.tracks() {
            let codec = match t.codec {
                Codec::Ac3 => SilenceCodec::Ac3,
                Codec::Eac3 => SilenceCodec::Eac3,
                _ => continue,
            };
            for multi in [false, true] {
                if !out.contains(&(codec, multi)) {
                    out.push((codec, multi));
                }
            }
        }
        out
    }
}

/// The audio codecs whose silence ffmpeg renders.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SilenceCodec {
    /// AC-3.
    Ac3,
    /// E-AC-3.
    Eac3,
}

impl SilenceCodec {
    /// The ffmpeg encoder and raw muxer name.
    #[must_use]
    pub fn ffmpeg_name(self) -> &'static str {
        match self {
            Self::Ac3 => "ac3",
            Self::Eac3 => "eac3",
        }
    }
}

/// The ffmpeg arguments that render one second of AC-3/E-AC-3 silence to stdout.
#[must_use]
pub fn silence_render_args(codec: SilenceCodec, multichannel: bool) -> Vec<String> {
    let layout = if multichannel { "5.1" } else { "stereo" };
    let bitrate = if multichannel { "384k" } else { "192k" };
    [
        "-hide_banner",
        "-nostdin",
        "-v",
        "error",
        "-f",
        "lavfi",
        "-i",
        &format!("anullsrc=r=48000:cl={layout}"),
        "-t",
        "1",
        "-c:a",
        codec.ffmpeg_name(),
        "-b:a",
        bitrate,
        "-f",
        codec.ffmpeg_name(),
        "pipe:1",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect()
}

/// The last complete syncframe of an AC-3 or E-AC-3 elementary stream (what
/// [`silence_render_args`] makes ffmpeg write). `None` when there is none.
#[must_use]
pub fn last_syncframe(es: &[u8]) -> Option<Vec<u8>> {
    let mut at = 0;
    let mut last = None;
    while at + 6 <= es.len() {
        if es[at] != 0x0B || es[at + 1] != 0x77 {
            at += 1;
            continue;
        }
        let len = syncframe_len(&es[at..])?;
        if len == 0 || at + len > es.len() {
            break;
        }
        last = Some(es[at..at + len].to_vec());
        at += len;
    }
    last
}

/// Bytes of the AC-3/E-AC-3 syncframe at the start of `f`.
fn syncframe_len(f: &[u8]) -> Option<usize> {
    let bsid = f.get(5)? >> 3;
    if bsid > 10 {
        // E-AC-3: frmsiz + 1 words.
        let words = ((usize::from(f[2] & 0x07) << 8) | usize::from(f[3])) + 1;
        return Some(words * 2);
    }
    // AC-3: by fscod and frmsizecod.
    const KBPS: [usize; 19] = [
        32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 448, 512, 576, 640,
    ];
    let fscod = f[4] >> 6;
    let code = usize::from(f[4] & 0x3F);
    let kbps = *KBPS.get(code / 2)?;
    Some(match fscod {
        0 => kbps * 4,
        1 => (kbps * 1000 * 1536 / 44_100 / 8) + (code & 1),
        2 => kbps * 6,
        _ => return None,
    })
}

fn packets(chunks: &[TsChunk]) -> impl Iterator<Item = TsPacket<'_>> {
    chunks
        .iter()
        .flat_map(|c| c.data().as_chunks::<TS_PACKET_SIZE>().0)
        .map(TsPacket::new)
        .filter(TsPacket::has_sync)
}

/// The program to follow in a PAT: `pnr` when it is there, else the first program.
fn choose_program(pat: &Pat, pnr: Option<u16>) -> Option<(u16, u16)> {
    let programs = || pat.entries.iter().filter(|e| e.program_number != 0);
    pnr.and_then(|n| programs().find(|e| e.program_number == n))
        .or_else(|| programs().next())
        .map(|e| (e.program_number, e.pid))
}

/// What the normalizer learned about an audio track of the layout while the source had it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AudioParams {
    /// MPEG audio Layer II: version bits (3 = MPEG-1, 2 = MPEG-2), sampling index, mono.
    Mp2 { version: u8, rate: u8, mono: bool },
    /// AAC in ADTS.
    Aac(AacConfig),
    /// AC-3/E-AC-3: more than two channels.
    Ac3 { multichannel: bool },
}

/// A silent track: where its next frame goes.
#[derive(Debug, Clone, Copy, Default)]
struct Silence {
    /// PTS of the first frame since the last resynchronisation.
    base: Option<u64>,
    /// Samples written since `base`.
    samples: u64,
}

/// The per-run normalizer; see the module docs.
#[derive(Debug)]
pub struct Normalizer {
    layout: Layout,
    tracks: Vec<Track>,
    /// The layout's PAT and PMT, as packets without continuity counters.
    pat_section: Vec<u8>,
    pmt_section: Vec<u8>,
    pat_cc: u8,
    pmt_cc: u8,
    since_psi: usize,
    /// The source's PAT and PMT.
    pat_asm: SectionAssembler,
    pmt_asm: SectionAssembler,
    source_pmt_pid: Option<u16>,
    source_pmt: Option<Vec<u8>>,
    /// Source PID -> layout PID.
    map: HashMap<u16, u16>,
    /// Layout tracks (by index) the source currently has.
    present: HashSet<usize>,
    /// Next continuity counter per layout PID.
    cc: HashMap<u16, u8>,
    /// PES stream id per layout audio PID, as the source used it.
    stream_ids: HashMap<u16, u8>,
    params: HashMap<u16, AudioParams>,
    silence: HashMap<u16, Silence>,
    /// Rendered AC-3/E-AC-3 silence.
    rendered: HashMap<(SilenceCodec, bool), Vec<u8>>,
    /// The source's clock (90 kHz): the video's DTS, else the PCR.
    clock: Option<u64>,
    clock_from_video: bool,
    restart: Option<String>,
    /// The layout tracks the source lacked at the last mapping, and the tracks without a
    /// silence of their codec (logged once).
    warned: HashSet<u16>,
    switches: u64,
}

impl Normalizer {
    /// A normalizer that presents `layout` to ffmpeg. `rendered` holds AC-3/E-AC-3 silent
    /// syncframes by `(codec, multichannel)`.
    #[must_use]
    pub fn new(layout: Layout, rendered: HashMap<(SilenceCodec, bool), Vec<u8>>) -> Self {
        let pat = Pat::new(
            layout.transport_stream_id,
            0,
            vec![PatEntry {
                program_number: layout.pmt.program_number,
                pid: layout.pmt_pid,
            }],
        );
        let pat_section = pat.to_section().unwrap_or_default();
        let pmt_section = layout.pmt.to_section().unwrap_or_default();
        let tracks = layout.tracks();
        Self {
            layout,
            tracks,
            pat_section,
            pmt_section,
            pat_cc: 0,
            pmt_cc: 0,
            since_psi: PSI_EVERY,
            pat_asm: SectionAssembler::new(),
            pmt_asm: SectionAssembler::new(),
            source_pmt_pid: None,
            source_pmt: None,
            map: HashMap::new(),
            present: HashSet::new(),
            cc: HashMap::new(),
            stream_ids: HashMap::new(),
            params: HashMap::new(),
            silence: HashMap::new(),
            rendered,
            clock: None,
            clock_from_video: false,
            restart: None,
            warned: HashSet::new(),
            switches: 0,
        }
    }

    /// Why the worker must restart (the source's video codec changed), once.
    pub fn take_restart(&mut self) -> Option<String> {
        self.restart.take()
    }

    /// How often the source's program changed (failovers seen).
    #[must_use]
    pub fn switches(&self) -> u64 {
        self.switches
    }

    /// Normalizes `data` (whole TS packets) and appends the result to `out`.
    pub fn push(&mut self, data: &[u8], out: &mut Vec<u8>) {
        if self.since_psi >= PSI_EVERY {
            self.write_psi(out);
        }
        for raw in data.as_chunks::<TS_PACKET_SIZE>().0 {
            let packet = TsPacket::new(raw);
            if !packet.has_sync() {
                continue;
            }
            self.since_psi += 1;
            let pid = packet.pid();
            if pid == 0 {
                let mut pat = None;
                self.pat_asm.push(&packet, |s| {
                    if let Ok(p) = Pat::parse(s) {
                        pat = Some(p);
                    }
                });
                if packet.pusi() {
                    self.write_psi(out);
                }
                if let Some(pat) = pat {
                    self.on_pat(&pat);
                }
                continue;
            }
            if Some(pid) == self.source_pmt_pid {
                let mut section = None;
                self.pmt_asm.push(&packet, |s| section = Some(s.to_vec()));
                if let Some(s) = section {
                    self.on_pmt(s);
                }
                continue;
            }
            if let Some(&to) = self.map.get(&pid) {
                self.observe(&packet, to);
                let mut p = *raw;
                let _ = set_pid(&mut p, to);
                let next = self.cc.entry(to).or_insert(0);
                if packet.has_payload() {
                    let _ = set_cc(&mut p, *next);
                    *next = (*next + 1) & 0x0F;
                } else {
                    let _ = set_cc(&mut p, next.wrapping_sub(1) & 0x0F);
                }
                out.extend_from_slice(&p);
            } else if (0x01..=0x1F).contains(&pid) {
                out.extend_from_slice(raw);
            } else if !self.clock_from_video
                && let Some(pcr) = packet.pcr()
            {
                // An unmapped PCR PID still drives the silence when there is no video.
                self.clock = Some(pcr.base % TS_WRAP);
            }
        }
        self.write_silence(out);
    }

    fn write_psi(&mut self, out: &mut Vec<u8>) {
        self.since_psi = 0;
        if let Ok(p) = SectionPacketizer::new(0) {
            self.pat_cc = p.packetize(&self.pat_section, self.pat_cc, out);
        }
        if let Ok(p) = SectionPacketizer::new(self.layout.pmt_pid) {
            self.pmt_cc = p.packetize(&self.pmt_section, self.pmt_cc, out);
        }
    }

    fn on_pat(&mut self, pat: &Pat) {
        let Some((_, pid)) = choose_program(pat, Some(self.layout.pmt.program_number)) else {
            return;
        };
        if self.source_pmt_pid != Some(pid) {
            self.source_pmt_pid = Some(pid);
            self.pmt_asm.reset();
        }
    }

    fn on_pmt(&mut self, section: Vec<u8>) {
        if self.source_pmt.as_deref() == Some(section.as_slice()) {
            return;
        }
        let Ok(pmt) = Pmt::parse(&section) else {
            return;
        };
        let first = self.source_pmt.is_none();
        self.source_pmt = Some(section);
        if !first {
            self.switches += 1;
            tracing::info!(
                program = pmt.program_number,
                tracks = pmt.streams.len(),
                "the source's program changed; its tracks are mapped onto the transcoder's layout"
            );
        }
        self.remap(&pmt);
    }

    /// Maps the tracks of the source program `pmt` onto the layout by role.
    fn remap(&mut self, pmt: &Pmt) {
        let theirs = tracks_of(pmt);
        let mut taken = vec![false; theirs.len()];
        let mut chosen: Vec<Option<usize>> = vec![None; self.tracks.len()];

        // Pass 1: audio and subtitles with the same language (and codec).
        for (i, mine) in self.tracks.iter().enumerate() {
            if !matches!(mine.role, Role::Audio | Role::Subtitle) || mine.language.is_none() {
                continue;
            }
            if let Some(j) = (0..theirs.len()).find(|&j| {
                !taken[j]
                    && theirs[j].role == mine.role
                    && theirs[j].codec == mine.codec
                    && theirs[j].language == mine.language
            }) {
                taken[j] = true;
                chosen[i] = Some(j);
            }
        }
        // Pass 2: everything else by order within its role (same codec for audio and video,
        // same stream type for data).
        for (i, mine) in self.tracks.iter().enumerate() {
            if chosen[i].is_some() {
                continue;
            }
            let fits = |t: &Track| {
                t.role == mine.role
                    && match mine.role {
                        Role::Audio => t.codec == mine.codec,
                        Role::Data => t.stream_type == mine.stream_type,
                        _ => true,
                    }
            };
            if let Some(j) = (0..theirs.len()).find(|&j| !taken[j] && fits(&theirs[j])) {
                taken[j] = true;
                chosen[i] = Some(j);
            }
        }

        let mut map = HashMap::new();
        let mut present = HashSet::new();
        for (i, c) in chosen.iter().enumerate() {
            let mine = &self.tracks[i];
            match c {
                Some(j) => {
                    let t = &theirs[*j];
                    if mine.role == Role::Video && t.codec != mine.codec {
                        self.restart = Some(format!(
                            "the video codec of the source changed ({:?} to {:?})",
                            mine.codec, t.codec
                        ));
                    }
                    map.insert(t.pid, mine.pid);
                    present.insert(i);
                }
                None if mine.role == Role::Audio && self.warned.insert(mine.pid) => {
                    tracing::info!(
                        pid = mine.pid,
                        "the source lacks an audio track of the transcoder's layout; silence is generated"
                    );
                }
                None => {}
            }
        }
        // The PCR: when the source carries it on a PID of its own and the layout does too.
        let layout_pids: HashSet<u16> = self.tracks.iter().map(|t| t.pid).collect();
        if !map.contains_key(&pmt.pcr_pid)
            && pmt.pcr_pid != 0x1FFF
            && !layout_pids.contains(&self.layout.pmt.pcr_pid)
            && self.layout.pmt.pcr_pid != 0x1FFF
        {
            map.insert(pmt.pcr_pid, self.layout.pmt.pcr_pid);
        }
        // Silent tracks start on the new source's clock.
        for (i, t) in self.tracks.iter().enumerate() {
            if t.role == Role::Audio && !present.contains(&i) {
                self.silence.insert(t.pid, Silence::default());
            } else {
                self.silence.remove(&t.pid);
            }
        }
        if map != self.map {
            self.clock = None;
            self.clock_from_video = false;
        }
        self.map = map;
        self.present = present;
    }

    /// Learns the clock (video) and the audio parameters from a mapped packet.
    fn observe(&mut self, packet: &TsPacket<'_>, to: u16) {
        let Some(track) = self.tracks.iter().find(|t| t.pid == to) else {
            return;
        };
        let role = track.role;
        let codec = track.codec;
        if role == Role::Video
            && let Some(pcr) = packet.pcr()
            && !self.clock_from_video
        {
            self.clock = Some(pcr.base % TS_WRAP);
        }
        if !packet.pusi() {
            return;
        }
        let Some(payload) = packet.payload() else {
            return;
        };
        if payload.len() < 9 || payload[..3] != [0, 0, 1] {
            return;
        }
        let flags = payload[7];
        let header_len = 9 + usize::from(payload[8]);
        let read_ts = |at: usize| -> Option<u64> {
            let q = payload.get(at..at + 5)?;
            Some(
                (u64::from(q[0] & 0x0E) << 29)
                    | (u64::from(q[1]) << 22)
                    | (u64::from(q[2] & 0xFE) << 14)
                    | (u64::from(q[3]) << 7)
                    | u64::from(q[4] >> 1),
            )
        };
        match role {
            Role::Video => {
                let ts = match flags >> 6 {
                    3 => read_ts(14),
                    2 => read_ts(9),
                    _ => None,
                };
                if let Some(ts) = ts {
                    self.clock = Some(ts);
                    self.clock_from_video = true;
                }
            }
            Role::Audio => {
                self.stream_ids.insert(to, payload[3]);
                if let Some(es) = payload.get(header_len..)
                    && let Some(p) = audio_params(codec, es)
                {
                    self.params.insert(to, p);
                }
            }
            _ => {}
        }
    }

    /// Writes the silent frames that are due up to the clock.
    fn write_silence(&mut self, out: &mut Vec<u8>) {
        let Some(clock) = self.clock else {
            return;
        };
        let pids: Vec<u16> = self.silence.keys().copied().collect();
        for pid in pids {
            let Some(track) = self.tracks.iter().find(|t| t.pid == pid).cloned() else {
                continue;
            };
            let Some((frame, samples, rate)) = self.silent_frame(&track) else {
                if self.warned.insert(pid | 0x8000) {
                    tracing::warn!(
                        pid,
                        codec = ?track.codec,
                        "no silence can be made for this audio codec; the track carries nothing while the source lacks it"
                    );
                }
                continue;
            };
            let stream_id = self
                .stream_ids
                .get(&pid)
                .copied()
                .unwrap_or(match track.codec {
                    Codec::Ac3 | Codec::Eac3 => 0xBD,
                    _ => 0xC0,
                });
            let mut state = self.silence.get(&pid).copied().unwrap_or_default();
            let mut written = 0;
            loop {
                let base = match state.base {
                    Some(b) => b,
                    None => {
                        state.base = Some(clock);
                        state.samples = 0;
                        clock
                    }
                };
                let pts = (base + state.samples * 90_000 / u64::from(rate)) % TS_WRAP;
                // `clock - pts`, the short way around the wrap.
                let behind = (clock + TS_WRAP - pts) % TS_WRAP;
                let late = behind <= TS_WRAP / 2;
                let distance = if late { behind } else { TS_WRAP - behind };
                if distance > RESYNC {
                    if state.samples == 0 {
                        break;
                    }
                    state.base = None;
                    continue;
                }
                // Due when the frame starts at or before the clock.
                if !late {
                    break;
                }
                let cc = self.cc.entry(pid).or_insert(0);
                write_pes(out, pid, cc, stream_id, pts, &frame);
                state.samples += u64::from(samples);
                written += 1;
                if written > 200 {
                    // Never more than a few seconds at once.
                    state.base = None;
                    break;
                }
            }
            self.silence.insert(pid, state);
        }
    }

    /// A silent frame for `track`: bytes, samples and sample rate.
    fn silent_frame(&self, track: &Track) -> Option<(Vec<u8>, u32, u32)> {
        let learned = self.params.get(&track.pid).copied();
        match track.codec {
            Codec::Mpeg1Audio => {
                let (version, rate, mono) = match learned {
                    Some(AudioParams::Mp2 {
                        version,
                        rate,
                        mono,
                    }) => (version, rate, mono),
                    _ => (3, 1, false),
                };
                mp2_silence(version, rate, mono)
            }
            Codec::AacAdts => {
                let config = match learned {
                    Some(AudioParams::Aac(c)) => c,
                    _ => AacConfig::lc(48_000, 2)?,
                };
                let raw = aac_silence(config.channels)?;
                let mut frame = Vec::with_capacity(raw.len() + 7);
                let lc = AacConfig {
                    object_type: 2,
                    ..config
                };
                adts(&lc, &raw, &mut frame).then_some(())?;
                Some((frame, 1024, lc.sample_rate()))
            }
            Codec::Ac3 | Codec::Eac3 => {
                let codec = if track.codec == Codec::Ac3 {
                    SilenceCodec::Ac3
                } else {
                    SilenceCodec::Eac3
                };
                let multi = matches!(learned, Some(AudioParams::Ac3 { multichannel: true }));
                let frame = self.rendered.get(&(codec, multi))?.clone();
                Some((frame, 1536, 48_000))
            }
            _ => None,
        }
    }
}

/// The parameters of the audio frame at the start of `es`.
fn audio_params(codec: Codec, es: &[u8]) -> Option<AudioParams> {
    match codec {
        Codec::Mpeg1Audio => {
            let h = es.get(..4)?;
            if h[0] != 0xFF || h[1] & 0xE0 != 0xE0 || (h[1] >> 1) & 3 != 2 {
                return None;
            }
            let version = (h[1] >> 3) & 3;
            let rate = (h[2] >> 2) & 3;
            if version == 1 || version == 0 || rate == 3 {
                return None;
            }
            Some(AudioParams::Mp2 {
                version,
                rate,
                mono: h[3] >> 6 == 3,
            })
        }
        Codec::AacAdts => {
            let h = es.get(..7)?;
            if h[0] != 0xFF || h[1] & 0xF6 != 0xF0 {
                return None;
            }
            let object_type = (h[2] >> 6) + 1;
            let frequency_index = (h[2] >> 2) & 0x0F;
            let channels = ((h[2] & 1) << 2) | (h[3] >> 6);
            ((1..=7).contains(&channels) && frequency_index <= 12).then_some(AudioParams::Aac(
                AacConfig {
                    object_type,
                    frequency_index,
                    channels,
                },
            ))
        }
        Codec::Ac3 | Codec::Eac3 => {
            let h = es.get(..7)?;
            if h[0] != 0x0B || h[1] != 0x77 {
                return None;
            }
            let bsid = h[5] >> 3;
            let acmod = if bsid > 10 {
                (h[4] >> 1) & 7
            } else {
                h[6] >> 5
            };
            Some(AudioParams::Ac3 {
                multichannel: acmod > 2,
            })
        }
        _ => None,
    }
}

/// A silent MPEG audio Layer II frame (64 kbit/s; no bit allocation, so every sample is
/// zero): bytes, samples, sample rate.
fn mp2_silence(version: u8, rate: u8, mono: bool) -> Option<(Vec<u8>, u32, u32)> {
    const MPEG1: [u32; 3] = [44_100, 48_000, 32_000];
    const MPEG2: [u32; 3] = [22_050, 24_000, 16_000];
    let (hz, bitrate_index) = match version {
        3 => (*MPEG1.get(usize::from(rate))?, 4_u8), // 64 kbit/s
        2 => (*MPEG2.get(usize::from(rate))?, 8_u8), // 64 kbit/s
        _ => return None,
    };
    let len = usize::try_from(144 * 64_000 / hz).ok()?;
    let mut frame = vec![0_u8; len];
    frame[0] = 0xFF;
    frame[1] = 0xE0 | (version << 3) | 0x04 | 0x01; // Layer II, no CRC
    frame[2] = (bitrate_index << 4) | (rate << 2);
    frame[3] = if mono { 0xC0 } else { 0x00 };
    Some((frame, 1152, hz))
}

/// Writes `value` as `bits` bits.
struct BitWriter {
    out: Vec<u8>,
    used: u32,
}

impl BitWriter {
    fn new() -> Self {
        Self {
            out: Vec::new(),
            used: 0,
        }
    }

    fn put(&mut self, value: u32, bits: u32) {
        for i in (0..bits).rev() {
            if self.used.is_multiple_of(8) {
                self.out.push(0);
            }
            let bit = u8::from((value >> i) & 1 == 1);
            if let Some(last) = self.out.last_mut() {
                *last |= bit << (7 - (self.used % 8));
            }
            self.used += 1;
        }
    }
}

/// One `individual_channel_stream` without spectral data (ISO/IEC 14496-3 4.4.2.7): a long
/// window with `max_sfb = 0`.
fn silent_ics(w: &mut BitWriter) {
    w.put(100, 8); // global_gain
    w.put(0, 1); // ics_reserved_bit
    w.put(0, 2); // window_sequence: ONLY_LONG
    w.put(0, 1); // window_shape
    w.put(0, 6); // max_sfb
    w.put(0, 1); // predictor_data_present
    w.put(0, 3); // pulse, tns, gain control: absent
}

/// A silent AAC-LC `raw_data_block` for a channel configuration (1..=7).
fn aac_silence(channels: u8) -> Option<Vec<u8>> {
    // SCE = single channel, CPE = channel pair, LFE.
    let elements: &[u8] = match channels {
        1 => b"S",
        2 => b"C",
        3 => b"SC",
        4 => b"SCS",
        5 => b"SCC",
        6 => b"SCCL",
        7 => b"SCCCL",
        _ => return None,
    };
    let mut w = BitWriter::new();
    let (mut sce, mut cpe, mut lfe) = (0, 0, 0);
    for e in elements {
        match e {
            b'S' => {
                w.put(0, 3);
                w.put(sce, 4);
                sce += 1;
                silent_ics(&mut w);
            }
            b'L' => {
                w.put(3, 3);
                w.put(lfe, 4);
                lfe += 1;
                silent_ics(&mut w);
            }
            _ => {
                w.put(1, 3);
                w.put(cpe, 4);
                cpe += 1;
                w.put(0, 1); // common_window
                silent_ics(&mut w);
                silent_ics(&mut w);
            }
        }
    }
    w.put(7, 3); // ID_END
    Some(w.out)
}

/// Writes one audio PES with `pts` carrying `payload` as TS packets of `pid`.
fn write_pes(out: &mut Vec<u8>, pid: u16, cc: &mut u8, stream_id: u8, pts: u64, payload: &[u8]) {
    let mut pes = Vec::with_capacity(14 + payload.len());
    pes.extend_from_slice(&[0, 0, 1, stream_id]);
    let len = u16::try_from(8 + payload.len()).unwrap_or(0);
    pes.extend_from_slice(&len.to_be_bytes());
    pes.extend_from_slice(&[0x84, 0x80, 0x05]);
    pes.extend_from_slice(&encode_timestamp(0x2, pts));
    pes.extend_from_slice(payload);
    let mut rest = pes.as_slice();
    let mut first = true;
    while !rest.is_empty() {
        let take = rest.len().min(TS_PACKET_SIZE - 4);
        let pusi = if first { 0x40 } else { 0x00 };
        first = false;
        let mut p = [0xFF_u8; TS_PACKET_SIZE];
        p[0] = 0x47;
        p[1] = pusi | ((pid >> 8) as u8 & 0x1F);
        p[2] = pid as u8;
        if take == TS_PACKET_SIZE - 4 {
            p[3] = 0x10 | *cc;
            p[4..].copy_from_slice(&rest[..take]);
        } else {
            // Adaptation field stuffing in front of a short payload.
            let af = TS_PACKET_SIZE - 4 - take; // adaptation_field_length + 1
            p[3] = 0x30 | *cc;
            p[4] = u8::try_from(af - 1).unwrap_or(0);
            if af > 1 {
                p[5] = 0x00;
            }
            p[4 + af..].copy_from_slice(&rest[..take]);
        }
        *cc = (*cc + 1) & 0x0F;
        out.extend_from_slice(&p);
        rest = &rest[take..];
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use gammity_ts::descriptor::Descriptor;
    use std::time::Instant;

    fn iso(code: &[u8; 3]) -> Descriptor {
        let mut data = code.to_vec();
        data.push(0);
        Descriptor::new(0x0A, data).expect("descriptor")
    }

    fn stream(stream_type: u8, pid: u16, descriptors: Vec<Descriptor>) -> PmtStream {
        PmtStream {
            stream_type,
            pid,
            descriptors,
        }
    }

    fn pmt(program: u16, pcr: u16, streams: Vec<PmtStream>) -> Pmt {
        Pmt {
            program_number: program,
            version: 0,
            current_next: true,
            section_number: 0,
            last_section_number: 0,
            pcr_pid: pcr,
            program_descriptors: Vec::new(),
            streams,
        }
    }

    /// PAT + PMT packets of a program.
    fn psi(program: u16, pmt_pid: u16, pmt: &Pmt) -> Vec<u8> {
        let mut out = Vec::new();
        let pat = Pat::new(
            1,
            0,
            vec![PatEntry {
                program_number: program,
                pid: pmt_pid,
            }],
        );
        SectionPacketizer::new(0)
            .unwrap()
            .packetize(&pat.to_section().unwrap(), 0, &mut out);
        SectionPacketizer::new(pmt_pid)
            .unwrap()
            .packetize(&pmt.to_section().unwrap(), 0, &mut out);
        out
    }

    fn chunk(data: Vec<u8>) -> TsChunk {
        TsChunk::new_unchecked(Bytes::from(data), Instant::now())
    }

    /// A video PES start with a DTS on `pid`.
    fn video_packet(pid: u16, cc: u8, pts: u64) -> Vec<u8> {
        let mut p = vec![0xFF_u8; TS_PACKET_SIZE];
        p[0] = 0x47;
        p[1] = 0x40 | (pid >> 8) as u8;
        p[2] = pid as u8;
        p[3] = 0x10 | cc;
        p[4..13].copy_from_slice(&[0, 0, 1, 0xE0, 0, 0, 0x80, 0x80, 5]);
        p[13..18].copy_from_slice(&encode_timestamp(0x2, pts));
        p
    }

    fn main_layout() -> (Pmt, Layout) {
        let main = pmt(
            7,
            0x1E1,
            vec![
                stream(0x1B, 0x1E1, Vec::new()),
                stream(0x0F, 0x1E2, vec![iso(b"eng")]),
                stream(0x03, 0x1E3, vec![iso(b"dut")]),
                stream(
                    0x06,
                    0x1E4,
                    vec![Descriptor::new(0x56, vec![b'd', b'u', b't', 0x09, 0x00]).unwrap()],
                ),
            ],
        );
        let layout = Layout::from_psi(&[chunk(psi(7, 0x40, &main))], None).unwrap();
        (main, layout)
    }

    fn pids_of(data: &[u8]) -> Vec<u16> {
        data.as_chunks::<TS_PACKET_SIZE>()
            .0
            .iter()
            .map(|p| TsPacket::new(p).pid())
            .collect()
    }

    #[test]
    fn the_layout_comes_from_the_psi_snapshot() {
        let (main, layout) = main_layout();
        assert_eq!(layout.pmt, main);
        assert_eq!(layout.pmt_pid, 0x40);
        let facts = layout.facts(&SourceFacts::default());
        assert_eq!(facts.pnr, Some(7));
        let tracks = facts.tracks.unwrap();
        assert_eq!(tracks.video_pid, Some(0x1E1));
        assert_eq!(tracks.audio.len(), 2);
        assert!(Layout::from_psi(&[], None).is_none());
    }

    #[test]
    fn a_fallback_is_mapped_by_role_and_its_extra_tracks_are_dropped() {
        let (_, layout) = main_layout();
        let mut n = Normalizer::new(layout, HashMap::new());
        // The fallback: H.264 on 0x100, MP2 "dut" on 0x101 (takes the Dutch place although it
        // comes first), AAC without language on 0x102, an extra MP2 "fra" on 0x103.
        let fallback = pmt(
            1,
            0x100,
            vec![
                stream(0x1B, 0x100, Vec::new()),
                stream(0x03, 0x101, vec![iso(b"dut")]),
                stream(0x0F, 0x102, Vec::new()),
                stream(0x03, 0x103, vec![iso(b"fra")]),
            ],
        );
        let mut out = Vec::new();
        n.push(&psi(1, 0x1000, &fallback), &mut out);
        let pids = pids_of(&out);
        // Only the layout's PAT and PMT, never the fallback's.
        assert!(pids.contains(&0x40) && !pids.contains(&0x1000), "{pids:x?}");
        assert_eq!(n.map.get(&0x100), Some(&0x1E1));
        assert_eq!(n.map.get(&0x101), Some(&0x1E3));
        assert_eq!(n.map.get(&0x102), Some(&0x1E2));
        assert!(!n.map.contains_key(&0x103));
        assert!(n.take_restart().is_none());

        out.clear();
        let mut data = video_packet(0x100, 3, 90_000);
        data.extend(video_packet(0x103, 0, 90_000));
        n.push(&data, &mut out);
        let pids = pids_of(&out);
        assert_eq!(pids, vec![0x1E1], "{pids:x?}");
        // Our own continuity counter: the first packet of the PID is 0.
        assert_eq!(TsPacket::from_slice(&out[..188]).unwrap().cc(), 0);
    }

    #[test]
    fn a_missing_audio_track_gets_silence_on_the_video_clock() {
        let (_, layout) = main_layout();
        let mut n = Normalizer::new(layout, HashMap::new());
        // The slate: video and one MP2 track; the AAC "eng" track is missing.
        let slate = pmt(
            1,
            0x100,
            vec![
                stream(0x1B, 0x100, Vec::new()),
                stream(0x03, 0x101, Vec::new()),
            ],
        );
        let mut out = Vec::new();
        n.push(&psi(1, 0x1000, &slate), &mut out);
        assert_eq!(n.map.get(&0x101), Some(&0x1E3));
        out.clear();
        n.push(&video_packet(0x100, 0, 900_000), &mut out);
        out.clear();
        // One second later: about 47 AAC frames on 0x1E2, PTS from 900000 on.
        n.push(&video_packet(0x100, 1, 990_000), &mut out);
        let silent: Vec<&[u8; TS_PACKET_SIZE]> = out
            .as_chunks::<TS_PACKET_SIZE>()
            .0
            .iter()
            .filter(|p| TsPacket::new(p).pid() == 0x1E2)
            .collect();
        assert!((46..=48).contains(&silent.len()), "{}", silent.len());
        let first = TsPacket::new(silent[0]);
        let payload = first.payload().unwrap();
        assert_eq!(&payload[..4], &[0, 0, 1, 0xC0]);
        let es = &payload[14..];
        assert_eq!(&es[..2], &[0xFF, 0xF1]);
        // Stereo silence: ADTS header plus the CPE block.
        assert_eq!(&es[7..], &aac_silence(2).unwrap()[..]);
    }

    #[test]
    fn learned_parameters_shape_the_silence() {
        let (_, layout) = main_layout();
        let mut n = Normalizer::new(layout, HashMap::new());
        // The main itself first: an MP2 mono 44.1 kHz frame on the Dutch track.
        let main = layout_pmt(&n);
        let mut out = Vec::new();
        n.push(&psi(7, 0x40, &main), &mut out);
        let mut p = vec![0xFF_u8; TS_PACKET_SIZE];
        p[0] = 0x47;
        p[1] = 0x40 | 0x01;
        p[2] = 0xE3;
        p[3] = 0x10;
        p[4..13].copy_from_slice(&[0, 0, 1, 0xC0, 0, 0, 0x80, 0x80, 5]);
        p[13..18].copy_from_slice(&encode_timestamp(0x2, 1000));
        p[18..22].copy_from_slice(&[0xFF, 0xFD, 0x40, 0xC0]);
        n.push(&p, &mut out);
        assert_eq!(
            n.params.get(&0x1E3),
            Some(&AudioParams::Mp2 {
                version: 3,
                rate: 0,
                mono: true
            })
        );
        let track = n.tracks.iter().find(|t| t.pid == 0x1E3).unwrap().clone();
        let (frame, samples, hz) = n.silent_frame(&track).unwrap();
        assert_eq!((frame.len(), samples, hz), (208, 1152, 44_100));
        assert_eq!(&frame[..4], &[0xFF, 0xFD, 0x40, 0xC0]);
    }

    fn layout_pmt(n: &Normalizer) -> Pmt {
        n.layout.pmt.clone()
    }

    #[test]
    fn a_new_video_codec_asks_for_a_restart() {
        let (_, layout) = main_layout();
        let mut n = Normalizer::new(layout.clone(), HashMap::new());
        let mpeg2 = pmt(1, 0x100, vec![stream(0x02, 0x100, Vec::new())]);
        let mut out = Vec::new();
        n.push(&psi(1, 0x1000, &mpeg2), &mut out);
        assert!(n.take_restart().unwrap().contains("video codec"));
        assert!(n.take_restart().is_none());
        // The restarted worker declares the new codec on the layout's video PID.
        let current = Layout::from_psi(&[chunk(psi(1, 0x1000, &mpeg2))], None).unwrap();
        let next = layout.with_video_of(&current);
        assert_eq!(next.pmt.streams[0].pid, 0x1E1);
        assert_eq!(next.pmt.streams[0].stream_type, 0x02);
        assert_eq!(next.pmt.streams.len(), 4);
        assert!(!next.same_structure(&layout));
        assert!(layout.same_structure(&layout.with_video_of(&layout)));
    }

    #[test]
    fn the_structure_ignores_pids_but_not_tracks() {
        let (main, layout) = main_layout();
        let mut moved = main.clone();
        for (i, s) in moved.streams.iter_mut().enumerate() {
            s.pid = 0x300 + u16::try_from(i).unwrap();
        }
        moved.program_number = 9;
        let other = Layout::from_psi(&[chunk(psi(9, 0x50, &moved))], None).unwrap();
        assert!(layout.same_structure(&other));
        let mut fewer = main;
        fewer.streams.pop();
        let other = Layout::from_psi(&[chunk(psi(7, 0x40, &fewer))], None).unwrap();
        assert!(!layout.same_structure(&other));
    }

    #[test]
    fn silent_frames_have_the_right_shape() {
        let (mp2, samples, hz) = mp2_silence(3, 1, false).unwrap();
        assert_eq!((mp2.len(), samples, hz), (192, 1152, 48_000));
        assert_eq!(&mp2[..4], &[0xFF, 0xFD, 0x44, 0x00]);
        assert!(mp2[4..].iter().all(|b| *b == 0));
        assert_eq!(aac_silence(1).unwrap(), vec![0x00, 0xC8, 0x00, 0x07]);
        assert_eq!(
            aac_silence(2).unwrap(),
            vec![0x20, 0x64, 0x00, 0x01, 0x90, 0x00, 0x0E]
        );
        assert!(aac_silence(0).is_none());
        // A PES of one short frame fits one packet with stuffing.
        let mut out = Vec::new();
        let mut cc = 5;
        write_pes(&mut out, 0x101, &mut cc, 0xC0, 1234, &[1, 2, 3]);
        assert_eq!(out.len(), TS_PACKET_SIZE);
        assert_eq!(cc, 6);
        let p = TsPacket::from_slice(&out).unwrap();
        assert_eq!(p.payload().unwrap()[14..], [1, 2, 3]);
    }

    #[test]
    fn syncframes_are_cut_from_a_rendered_stream() {
        // Two AC-3 frames at 48 kHz, 192 kbit/s (768 bytes each).
        let mut frame = vec![0_u8; 768];
        frame[..6].copy_from_slice(&[0x0B, 0x77, 0, 0, 0x14, 0x40]);
        let mut es = frame.clone();
        frame[100] = 1;
        es.extend_from_slice(&frame);
        es.extend_from_slice(&[0x0B, 0x77, 0, 0]); // truncated
        assert_eq!(last_syncframe(&es).unwrap(), frame);
        assert!(last_syncframe(&[1, 2, 3]).is_none());
    }
}
