//! Inserting re-encoded subtitles into TS outputs (`subtitles.insert`).
//!
//! An output with inserts gets the stream through a [`SubtitleInserter`] instead of straight
//! from the stream bus ([`InsertingFactory`] wraps the output's own factory): a small task
//! reads the bus, passes every packet on, and adds per insert a PID with subtitles
//! re-encoded from a subtitle track of the stream. The HTTP-TS output is not wrapped: its
//! clients never read the output's bus, so it runs the inserter itself and serves its
//! clients from the result (see [`crate::http_ts`]).
//!
//! Per insert:
//!
//! - the source track is decoded by the subtitle [`Extractor`] (teletext and CEA-608 at
//!   once, DVB subtitles through the OCR service, whose results arrive a little later);
//! - every change of the screen becomes one PES: an EBU teletext subtitle page
//!   ([`gammity_ts::teletext_encode`]) or a DVB subtitle display set drawn with the embedded
//!   font ([`gammity_segment::subtitles::render`]), with the PTS of the source;
//! - the PMT is rewritten: the inserted PIDs are added with their descriptor (0x56 teletext
//!   with the page as a subtitle page, 0x59 subtitling) and the version number is moved on.
//!
//! The inserter works on the output side of the stream, after PSI regeneration, filtering
//! and PID remapping, so source PIDs and the PIDs it chooses are those of the outgoing
//! stream. A PID is the configured one, else the first free PID after the program's
//! elementary streams.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use gammity_config::model::{SubtitleInsert, SubtitleTrack};
use gammity_core::bus::{BusTx, RecvError};
use gammity_core::{Output, OutputCtx, OutputError, OutputFactory, TsChunk};
use gammity_segment::subtitles::render::Renderer;
use gammity_segment::subtitles::{Extractor, Source, SourceUpdate, Wanted};
use gammity_ts::descriptor::{Descriptor, tag};
use gammity_ts::dvbsub::{DisplayDefinition, encode as dvb_encode};
use gammity_ts::packet::TS_PACKET_SIZE;
use gammity_ts::psi::pat::Pat;
use gammity_ts::psi::pmt::{Pmt, PmtStream};
use gammity_ts::{SectionAssembler, SectionPacketizer, TsPacket, teletext_encode};

/// Chunks the private bus between the inserter and the output holds.
const BUS_CAPACITY: usize = 256;
/// Composition page of inserted DVB subtitles.
const DVB_PAGE: u16 = 1;
/// Page time-out of inserted DVB subtitles, seconds. Every change of the source sends a new
/// page (a cleared screen too), so this only removes a page whose source went silent.
const DVB_TIMEOUT_S: u8 = 60;

/// What to insert, from the config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InsertSpec {
    /// Output format.
    pub kind: InsertKind,
    /// Source pattern ([`Source::matches`]).
    pub from: Source,
    /// Language for the descriptor.
    pub language: Option<String>,
    /// Fixed PID.
    pub pid: Option<u16>,
}

/// The format an insert is encoded in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InsertKind {
    /// Teletext subtitles on this page.
    Teletext {
        /// Page number, 100..=899.
        page: u16,
    },
    /// DVB bitmap subtitles.
    Dvb,
}

fn source_of(t: &SubtitleTrack) -> Source {
    match t {
        SubtitleTrack::Teletext { page, .. } => Source::Teletext { page: *page },
        SubtitleTrack::Cea608 { channel, .. } => Source::Cea608 { channel: *channel },
        SubtitleTrack::Dvb { pid, .. } => Source::DvbSubtitle {
            pid: pid.unwrap_or(0),
            composition_page: 0,
        },
    }
}

impl InsertSpec {
    /// The spec of a configured insert.
    #[must_use]
    pub fn from_config(c: &SubtitleInsert) -> Self {
        let (kind, from) = match c {
            SubtitleInsert::Teletext { page, from, .. } => {
                (InsertKind::Teletext { page: *page }, from)
            }
            SubtitleInsert::Dvb { from, .. } => (InsertKind::Dvb, from),
        };
        Self {
            kind,
            from: source_of(from),
            language: c.language().or(from.language()).map(str::to_owned),
            pid: c.pid(),
        }
    }
}

#[derive(Debug)]
struct Target {
    spec: InsertSpec,
    pid: u16,
    cc: u8,
    version: u8,
    language: String,
}

/// Re-encodes subtitle tracks into PIDs of the stream; see the module documentation.
#[derive(Debug)]
pub struct SubtitleInserter {
    targets: Vec<Target>,
    extractor: Extractor,
    renderer: Renderer,
    pat: SectionAssembler,
    pmt_pid: Option<u16>,
    pmt: SectionAssembler,
    /// The original PMT section and our rewrite of it.
    pmt_in: Vec<u8>,
    pmt_out: Option<Vec<u8>>,
    pmt_cc: u8,
    updates: Vec<SourceUpdate>,
}

fn language_bytes(lang: &str) -> [u8; 3] {
    let b = lang.as_bytes();
    if b.len() == 3 && b.iter().all(u8::is_ascii_lowercase) {
        [b[0], b[1], b[2]]
    } else {
        *b"und"
    }
}

/// Packetizes a PES into TS packets on `pid`, stuffing the last one with an adaptation
/// field.
fn packetize_pes(pid: u16, cc: &mut u8, pes: &[u8], out: &mut Vec<u8>) {
    let mut rest = pes;
    let mut first = true;
    while !rest.is_empty() {
        let take = rest.len().min(TS_PACKET_SIZE - 4);
        let pusi = if first { 0x40 } else { 0 };
        first = false;
        let stuffing = TS_PACKET_SIZE - 4 - take;
        let afc = if stuffing > 0 { 0x30 } else { 0x10 };
        out.extend_from_slice(&[0x47, pusi | ((pid >> 8) as u8 & 0x1F), pid as u8, afc | *cc]);
        if stuffing > 0 {
            out.push((stuffing - 1) as u8);
            if stuffing > 1 {
                out.push(0x00);
                out.extend(std::iter::repeat_n(0xFF, stuffing - 2));
            }
        }
        out.extend_from_slice(&rest[..take]);
        rest = &rest[take..];
        *cc = (*cc + 1) & 0x0F;
    }
}

impl SubtitleInserter {
    /// An inserter for `specs` on stream `stream` (for the OCR counters).
    #[must_use]
    pub fn new(specs: &[InsertSpec], stream: &str) -> Self {
        let mut wanted = Wanted::default();
        for s in specs {
            match s.from {
                Source::Teletext { page } => wanted.pages.push(page),
                Source::Cea608 { channel } => wanted.cc.push(channel),
                Source::DvbSubtitle { .. } => wanted.dvb.push(s.from),
            }
        }
        let mut extractor = Extractor::new(wanted);
        extractor.set_ocr_key(stream);
        Self {
            targets: specs
                .iter()
                .map(|s| Target {
                    spec: s.clone(),
                    pid: 0,
                    cc: 0,
                    version: 0,
                    language: "und".to_owned(),
                })
                .collect(),
            extractor,
            renderer: Renderer::new(),
            pat: SectionAssembler::new(),
            pmt_pid: None,
            pmt: SectionAssembler::new(),
            pmt_in: Vec::new(),
            pmt_out: None,
            pmt_cc: 0,
            updates: Vec::new(),
        }
    }

    /// The PIDs subtitles are inserted on (0 until the PMT is known), in config order.
    #[must_use]
    pub fn pids(&self) -> Vec<u16> {
        self.targets.iter().map(|t| t.pid).collect()
    }

    /// Why OCR is not running for a DVB source, if one is wanted and it cannot.
    #[must_use]
    pub fn ocr_status(&self) -> Option<&str> {
        self.extractor.ocr_status()
    }

    /// Passes the packets of `chunk` to `out`, with the PMT rewritten and the subtitle
    /// packets that became ready appended.
    pub fn push(&mut self, chunk: &[u8], out: &mut Vec<u8>) {
        for raw in chunk.as_chunks::<TS_PACKET_SIZE>().0 {
            self.extractor.push(raw, &mut self.updates);
            let packet = TsPacket::new(raw);
            let pid = packet.pid();
            if pid == 0 {
                self.on_pat(&packet);
            } else if Some(pid) == self.pmt_pid {
                if self.on_pmt(&packet, out) {
                    continue;
                }
                if self.pmt_out.is_some() {
                    // A PMT packet of a section in progress: our rewrite replaces it.
                    continue;
                }
            }
            out.extend_from_slice(raw);
        }
        self.extractor.poll(&mut self.updates);
        self.emit(out);
    }

    /// Waits up to `limit` for outstanding OCR results and emits them (tests).
    pub fn drain(&mut self, limit: Duration, out: &mut Vec<u8>) {
        self.extractor.drain(limit, &mut self.updates);
        self.emit(out);
    }

    fn on_pat(&mut self, packet: &TsPacket<'_>) {
        let mut pmt_pid = None;
        self.pat.push(packet, |section| {
            if let Ok(pat) = Pat::parse(section) {
                pmt_pid = pat
                    .entries
                    .iter()
                    .find(|e| e.program_number != 0)
                    .map(|e| e.pid);
            }
        });
        if let Some(p) = pmt_pid
            && self.pmt_pid != Some(p)
        {
            self.pmt_pid = Some(p);
            self.pmt.reset();
            self.pmt_in.clear();
            self.pmt_out = None;
        }
    }

    /// Feeds a PMT packet; when a section completes, writes our rewrite and returns true.
    fn on_pmt(&mut self, packet: &TsPacket<'_>, out: &mut Vec<u8>) -> bool {
        let mut done: Option<Vec<u8>> = None;
        self.pmt
            .push(packet, |section| done = Some(section.to_vec()));
        let Some(section) = done else {
            return false;
        };
        if section != self.pmt_in {
            self.pmt_out = Pmt::parse(&section).ok().and_then(|pmt| self.rewrite(pmt));
            self.pmt_in = section;
        }
        let (Some(pid), Some(rewritten)) = (self.pmt_pid, &self.pmt_out) else {
            return false;
        };
        if let Ok(p) = SectionPacketizer::new(pid) {
            self.pmt_cc = p.packetize(rewritten, self.pmt_cc, out);
            return true;
        }
        false
    }

    /// Chooses the PIDs and returns the PMT section with the inserted streams.
    fn rewrite(&mut self, mut pmt: Pmt) -> Option<Vec<u8>> {
        let mut used: Vec<u16> = pmt.streams.iter().map(|s| s.pid).collect();
        used.push(pmt.pcr_pid);
        if let Some(p) = self.pmt_pid {
            used.push(p);
        }
        let next_free =
            |used: &[u16], from: u16| (from.max(0x20)..=0x1FFE).find(|p| !used.contains(p));
        let base = pmt.streams.iter().map(|s| s.pid).max().unwrap_or(0x100);
        let available = self.extractor.available().to_vec();
        for t in &mut self.targets {
            let keep = t.pid != 0 && !used.contains(&t.pid);
            let pid = match t.spec.pid {
                Some(p) => p,
                None if keep => t.pid,
                None => next_free(&used, base + 1)?,
            };
            if pid != t.pid {
                t.cc = 0;
            }
            t.pid = pid;
            used.push(pid);
            t.language = t
                .spec
                .language
                .clone()
                .or_else(|| {
                    available
                        .iter()
                        .find(|a| t.spec.from.matches(&a.source))
                        .and_then(|a| a.language.clone())
                })
                .unwrap_or_else(|| "und".to_owned());
            let lang = language_bytes(&t.language);
            let descriptor = match t.spec.kind {
                InsertKind::Teletext { page } => {
                    let magazine = ((page / 100) % 8) as u8;
                    let units = page % 100;
                    let bcd = (((units / 10) << 4) | (units % 10)) as u8;
                    // teletext_type 2: subtitle page.
                    Descriptor::new(
                        tag::TELETEXT,
                        vec![lang[0], lang[1], lang[2], 2 << 3 | magazine, bcd],
                    )
                }
                InsertKind::Dvb => {
                    let mut d = lang.to_vec();
                    d.push(0x10); // normal subtitles, no aspect ratio
                    d.extend_from_slice(&DVB_PAGE.to_be_bytes());
                    d.extend_from_slice(&DVB_PAGE.to_be_bytes());
                    Descriptor::new(tag::SUBTITLING, d)
                }
            }
            .ok()?;
            pmt.streams.retain(|s| s.pid != pid);
            pmt.streams.push(PmtStream {
                stream_type: 0x06,
                pid,
                descriptors: vec![descriptor],
            });
        }
        pmt.version = (pmt.version + 1) & 0x1F;
        pmt.to_section().ok()
    }

    /// Encodes the ready screen updates of the targets' sources.
    fn emit(&mut self, out: &mut Vec<u8>) {
        if self.pmt_out.is_none() {
            // Without our PMT nobody would know the PIDs: wait for it.
            self.updates.clear();
            return;
        }
        let mut updates = std::mem::take(&mut self.updates);
        for u in updates.drain(..) {
            for t in &mut self.targets {
                if t.pid == 0 || !t.spec.from.matches(&u.source) {
                    continue;
                }
                let pes = match t.spec.kind {
                    InsertKind::Teletext { page } => teletext_encode::pes_for_screen(
                        u.update.pts,
                        page,
                        &u.update.screen,
                        Some(&t.language),
                    ),
                    InsertKind::Dvb => {
                        let d = DisplayDefinition::default();
                        let regions: Vec<dvb_encode::Region> = self
                            .renderer
                            .render(&u.update.screen, d)
                            .into_iter()
                            .collect();
                        t.version = (t.version + 1) & 0x0F;
                        let payload = dvb_encode::display_set(
                            DVB_PAGE,
                            t.version,
                            DVB_TIMEOUT_S,
                            d,
                            &regions,
                        );
                        dvb_encode::pes(u.update.pts, &payload)
                    }
                };
                packetize_pes(t.pid, &mut t.cc, &pes, out);
            }
        }
        self.updates = updates;
    }
}

/// Wraps the factory of a TS output so its stream passes a [`SubtitleInserter`].
#[derive(Debug)]
pub struct InsertingFactory {
    inner: Arc<dyn OutputFactory>,
    specs: Vec<InsertSpec>,
    stream: String,
}

impl InsertingFactory {
    /// `inner` with the inserts of `config` on stream `stream`.
    #[must_use]
    pub fn new(inner: Arc<dyn OutputFactory>, config: &[SubtitleInsert], stream: &str) -> Self {
        Self {
            inner,
            specs: config.iter().map(InsertSpec::from_config).collect(),
            stream: stream.to_owned(),
        }
    }
}

impl OutputFactory for InsertingFactory {
    fn create(&self) -> Result<Box<dyn Output>, OutputError> {
        Ok(Box::new(InsertingOutput {
            inner: self.inner.create()?,
            specs: self.specs.clone(),
            stream: self.stream.clone(),
        }))
    }

    fn capture_feed(&self) -> gammity_core::CaptureFeed {
        self.inner.capture_feed()
    }
}

struct InsertingOutput {
    inner: Box<dyn Output>,
    specs: Vec<InsertSpec>,
    stream: String,
}

#[async_trait]
impl Output for InsertingOutput {
    async fn run(self: Box<Self>, ctx: OutputCtx) -> Result<(), OutputError> {
        let OutputCtx {
            stream_id,
            output_id,
            mut bus,
            status,
            cancel,
            stats,
            gate,
        } = ctx;
        let tx = BusTx::new(BUS_CAPACITY);
        let rx = tx.subscribe();
        let pump_cancel = cancel.child_token();
        let stop = pump_cancel.clone();
        let mut inserter = SubtitleInserter::new(&self.specs, &self.stream);
        let pump = tokio::spawn(async move {
            let mut out = Vec::new();
            loop {
                let chunk = tokio::select! {
                    biased;
                    () = stop.cancelled() => return,
                    r = bus.recv() => r,
                };
                match chunk {
                    Ok(chunk) => {
                        out.clear();
                        inserter.push(chunk.data(), &mut out);
                        if !out.is_empty() {
                            tx.send(TsChunk::new_unchecked(
                                Bytes::copy_from_slice(&out),
                                chunk.recv(),
                            ));
                        }
                    }
                    Err(RecvError::Lagged(_)) => {}
                    Err(RecvError::Closed) => return,
                }
            }
        });
        let result = self
            .inner
            .run(OutputCtx {
                stream_id,
                output_id,
                bus: rx,
                status,
                cancel,
                stats,
                gate,
            })
            .await;
        pump_cancel.cancel();
        let _ = pump.await;
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pes_packetization_stuffs_the_last_packet() {
        let pes = vec![0xAB; 400];
        let mut out = Vec::new();
        let mut cc = 14;
        packetize_pes(0x123, &mut cc, &pes, &mut out);
        assert_eq!(out.len(), 3 * TS_PACKET_SIZE);
        assert_eq!(cc, 1);
        let mut payload = Vec::new();
        for (i, raw) in out.as_chunks::<TS_PACKET_SIZE>().0.iter().enumerate() {
            let p = TsPacket::new(raw);
            assert_eq!(p.pid(), 0x123);
            assert_eq!(p.pusi(), i == 0);
            payload.extend_from_slice(p.payload().unwrap());
        }
        assert_eq!(payload, pes);
    }

    #[test]
    fn spec_from_config() {
        let c = SubtitleInsert::Dvb {
            from: SubtitleTrack::Teletext {
                page: 888,
                language: Some("nld".into()),
            },
            language: None,
            pid: Some(0x400),
        };
        let s = InsertSpec::from_config(&c);
        assert_eq!(s.kind, InsertKind::Dvb);
        assert_eq!(s.from, Source::Teletext { page: 888 });
        assert_eq!(s.language.as_deref(), Some("nld"));
        assert_eq!(s.pid, Some(0x400));
    }
}
