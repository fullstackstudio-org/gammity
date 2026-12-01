//! BISS scrambling of one `udp` or `srt` output (Astra's `#biss=`), as a decorator around the
//! factory of the real output.
//!
//! [`ScrambledOutputFactory`] wraps an [`OutputFactory`]. Its output reads the publisher bus
//! itself, copies every chunk, follows PAT and PMT ([`PesTracker`]), scrambles the selected
//! elementary streams with the fixed key (`transport_scrambling_control = 10`, even) and hands
//! the result to the real output over a small bus of its own. PSI, SI and every other PID stay
//! untouched; the PMT is not changed (BISS has no CA signalling). The `Output` trait and the
//! supervisor do not change, and the same decorator works on the output of a multiplex.
//!
//! Fail-closed: until the PAT and every PMT are known, packets of PIDs that are not PSI/SI are
//! dropped, so nothing of an elementary stream leaves in clear. Lag of the publisher bus is
//! counted on the output's counters (the real output only sees its own, lossless bus).

use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;
use gammity_config::model::{OutputScramble, ScramblePids};
use gammity_core::bus::{BusTx, RecvError, STREAM_BUS_CAPACITY};
use gammity_core::stats::Counter;
use gammity_core::{Output, OutputCtx, OutputError, OutputFactory, TsChunk};
use gammity_csa::{Key, PACKET_SIZE, Packet, Parity, scramble_packets_where};

use super::psi::PesTracker;
use crate::descramble::biss;

/// Counters of one scrambled output (shared over restarts of the output).
#[derive(Debug, Default)]
pub struct ScrambledOutputStats {
    /// Packets scrambled.
    pub scrambled: Counter,
    /// Packets forwarded unchanged (PSI/SI, PIDs not selected, packets without payload).
    pub clear: Counter,
    /// Packets dropped because the PSI was not known yet (fail-closed).
    pub dropped: Counter,
}

/// Scrambles whole chunks of a transport stream with one BISS key: the packet work of
/// [`ScrambledOutputFactory`], without any I/O.
pub struct BissScrambler {
    key: Key,
    tracker: PesTracker,
    scratch: Vec<Packet>,
    stats: Arc<ScrambledOutputStats>,
}

impl fmt::Debug for BissScrambler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BissScrambler")
            .field("ready", &self.tracker.ready())
            .finish_non_exhaustive()
    }
}

impl BissScrambler {
    /// A scrambler with `key` for the elementary streams `pids` selects.
    #[must_use]
    pub fn new(key: Key, pids: ScramblePids, stats: Arc<ScrambledOutputStats>) -> Self {
        Self {
            key,
            tracker: PesTracker::new(pids),
            scratch: Vec::new(),
            stats,
        }
    }

    /// Forgets the PSI (after the bus lagged: PMTs may have changed meanwhile).
    pub fn reset(&mut self) {
        self.tracker.reset();
    }

    /// The scrambled copy of `data` (whole packets); `None` when every packet was dropped.
    pub fn process(&mut self, data: &[u8]) -> Option<Bytes> {
        let (packets, _) = data.as_chunks::<PACKET_SIZE>();
        self.scratch.clear();
        for p in packets {
            self.tracker.observe(p);
            let pid = u16::from_be_bytes([p[1], p[2]]) & 0x1FFF;
            if !self.tracker.ready() && !self.tracker.is_signalling(pid) {
                self.stats.dropped.inc();
                continue;
            }
            self.scratch.push(*p);
        }
        if self.scratch.is_empty() {
            return None;
        }
        let tracker = &self.tracker;
        let stats = scramble_packets_where(&mut self.scratch, &self.key, Parity::Even, |p| {
            tracker.scrambles(u16::from_be_bytes([p[1], p[2]]) & 0x1FFF)
        });
        self.stats.scrambled.add(stats.scrambled as u64);
        self.stats
            .clear
            .add((stats.skipped + stats.already_scrambled + stats.invalid) as u64);
        Some(Bytes::copy_from_slice(self.scratch.as_flattened()))
    }
}

/// See the [module docs](self).
pub struct ScrambledOutputFactory {
    inner: Arc<dyn OutputFactory>,
    key: Key,
    pids: ScramblePids,
    stats: Arc<ScrambledOutputStats>,
}

impl fmt::Debug for ScrambledOutputFactory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScrambledOutputFactory")
            .field("inner", &self.inner)
            .field("pids", &self.pids)
            .finish_non_exhaustive()
    }
}

impl ScrambledOutputFactory {
    /// Wraps `inner` with the scrambling of `scramble`. Fails (without key material in the
    /// message) when the key cannot be resolved or parsed; the output must then not run.
    pub fn from_config(
        inner: Arc<dyn OutputFactory>,
        scramble: &OutputScramble,
    ) -> Result<Self, String> {
        match scramble {
            OutputScramble::Biss(b) => {
                let text = b
                    .key
                    .resolve()
                    .map_err(|e| format!("BISS key unusable: {e}"))?;
                let key = biss::mode1_key(&text, b.checksum)
                    .map_err(|e| format!("BISS key unusable: {e}"))?;
                Ok(Self::new(inner, key, b.pids))
            }
        }
    }

    /// Wraps `inner`, scrambling the streams `pids` selects with `key`.
    #[must_use]
    pub fn new(inner: Arc<dyn OutputFactory>, key: Key, pids: ScramblePids) -> Self {
        Self {
            inner,
            key,
            pids,
            stats: Arc::new(ScrambledOutputStats::default()),
        }
    }

    /// The counters (shared by every output this factory creates).
    #[must_use]
    pub fn stats(&self) -> &Arc<ScrambledOutputStats> {
        &self.stats
    }
}

impl OutputFactory for ScrambledOutputFactory {
    fn create(&self) -> Result<Box<dyn Output>, OutputError> {
        Ok(Box::new(ScrambledOutput {
            inner: self.inner.create()?,
            scrambler: BissScrambler::new(self.key.clone(), self.pids, Arc::clone(&self.stats)),
        }))
    }
}

struct ScrambledOutput {
    inner: Box<dyn Output>,
    scrambler: BissScrambler,
}

#[async_trait]
impl Output for ScrambledOutput {
    async fn run(self: Box<Self>, ctx: OutputCtx) -> Result<(), OutputError> {
        let Self {
            inner,
            mut scrambler,
        } = *self;
        let OutputCtx {
            stream_id,
            output_id,
            mut bus,
            status,
            cancel,
            stats,
            gate,
        } = ctx;
        let tx = BusTx::new(STREAM_BUS_CAPACITY);
        let inner_ctx = OutputCtx {
            stream_id,
            output_id,
            bus: tx.subscribe(),
            status,
            cancel: cancel.clone(),
            stats: Arc::clone(&stats),
            gate,
        };
        let inner = inner.run(inner_ctx);
        tokio::pin!(inner);
        let pump = async move {
            loop {
                let received = tokio::select! {
                    biased;
                    () = cancel.cancelled() => break,
                    r = bus.recv() => r,
                };
                match received {
                    Ok(chunk) => {
                        if let Some(data) = scrambler.process(chunk.data()) {
                            tx.send(TsChunk::new_unchecked(data, chunk.recv()));
                        }
                    }
                    Err(RecvError::Lagged(n)) => {
                        stats.lag_events.inc();
                        stats.dropped_chunks.add(n);
                        scrambler.reset();
                    }
                    Err(RecvError::Closed) => break,
                }
            }
            // Dropping `tx` closes the inner bus: the real output ends like on the stream bus.
            drop(tx);
        };
        tokio::select! {
            r = &mut inner => return r,
            () = pump => {}
        }
        inner.await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gammity_csa::{KeyPair, descramble_packets};
    use gammity_ts::{Pat, PatEntry, Pmt, PmtStream, SectionPacketizer};

    fn section_packets(pid: u16, section: &[u8]) -> Vec<Packet> {
        let mut out = Vec::new();
        SectionPacketizer::new(pid)
            .expect("pid")
            .packetize(section, 0, &mut out);
        out.as_chunks::<188>().0.to_vec()
    }

    fn es(pid: u16, n: u8) -> Packet {
        let mut p = [n; 188];
        p[0] = 0x47;
        p[1] = (pid >> 8) as u8;
        p[2] = pid as u8;
        p[3] = 0x10 | (n & 0x0F);
        p
    }

    #[test]
    fn scrambles_av_after_the_psi_and_drops_before() {
        let key = Key::from_session_word([1, 2, 3, 4, 5, 6]);
        let stats = Arc::new(ScrambledOutputStats::default());
        let mut s = BissScrambler::new(key.clone(), ScramblePids::Av, Arc::clone(&stats));
        // Before the PSI nothing of an elementary stream gets out.
        assert_eq!(s.process(&es(0x101, 1)), None);
        assert_eq!(stats.dropped.get(), 1);

        let pat = Pat::new(
            1,
            0,
            vec![PatEntry {
                program_number: 1,
                pid: 0x100,
            }],
        )
        .to_section()
        .expect("pat");
        let pmt = Pmt {
            program_number: 1,
            version: 0,
            current_next: true,
            section_number: 0,
            last_section_number: 0,
            pcr_pid: 0x101,
            program_descriptors: Vec::new(),
            streams: vec![
                PmtStream {
                    stream_type: 0x02,
                    pid: 0x101,
                    descriptors: Vec::new(),
                },
                PmtStream {
                    stream_type: 0x06,
                    pid: 0x103,
                    descriptors: Vec::new(),
                },
            ],
        }
        .to_section()
        .expect("pmt");
        let mut input: Vec<Packet> = section_packets(0, &pat);
        input.extend(section_packets(0x100, &pmt));
        input.push(es(0x101, 2));
        input.push(es(0x103, 3));
        let out = s.process(input.as_flattened()).expect("output");
        let (out, _) = out.as_chunks::<188>();
        assert_eq!(out.len(), input.len());
        assert_eq!(&out[..2], &input[..2], "PSI unchanged");
        assert_eq!(out[2][3] >> 6, 0b10, "video scrambled even");
        assert_eq!(out[3], input[3], "private data stays clear with pids=av");
        let mut back = out.to_vec();
        descramble_packets(&mut back, &KeyPair::same(key));
        assert_eq!(back, input);
        assert_eq!(stats.scrambled.get(), 1);
    }
}
