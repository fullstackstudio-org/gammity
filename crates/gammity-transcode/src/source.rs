//! The `transcode` source (AD-35) and what the manager needs to know about a source stream.
//!
//! A rendition becomes an ordinary stream through an input of type `transcode`: its
//! [`TranscodeSourceFactory`] subscribes to the rendition bus in the [`TranscoderManager`].
//! While the source runs (the stream that has the input runs it, on air or as a standby), the
//! rendition has demand and the manager keeps the worker running; when the last source of a
//! transcoder stops, the worker stops after the linger time.
//!
//! The manager reads the source stream through [`SourceLookup`], which the binary implements on
//! top of the supervisor and the analyzers: the stream bus (the feeder reads it), the PSI
//! snapshot (written to ffmpeg first so it finds the tables at once) and the [`SourceFacts`]
//! from the stream's PAT and PMT ([`facts_from_psi`]).

use std::fmt;

use async_trait::async_trait;
use gammity_config::model::{CAPTURE_RENDITION, CaptureInput};
use gammity_core::analyzer::psi::PsiSnapshot as AnalyzerPsi;
use gammity_core::{
    RecvError, Source, SourceCtx, SourceError, SourceFactory, SourceKey, SourceStatus, StreamBusTx,
    TsChunk,
};
use gammity_ts::psi::pmt::{PmtStream, StreamKind};

use crate::command::{
    SourceAudio, SourceCodec, SourceFacts, SourceSubtitle, SourceTracks, SubtitleKind,
};
use crate::manager::TranscoderManager;

/// A source stream as the manager sees it.
#[derive(Debug, Clone)]
pub struct SourceView {
    /// The stream bus: the feeder writes what arrives here to ffmpeg.
    pub bus: StreamBusTx,
    /// The latest PAT and PMT packets, written to ffmpeg before the first chunk.
    pub psi: Vec<TsChunk>,
    /// What is known about the source. `None` while the stream is not on air or has no PMT
    /// yet: the manager does not start a worker then.
    pub facts: Option<SourceFacts>,
    /// Whether the stream is on its main input (the enabled input with the highest
    /// priority), or has a single input. The transcoder takes the track layout of its
    /// renditions from the main (task 13.12): a fallback is mapped onto it.
    pub primary: bool,
}

/// Where the manager finds the source streams of the transcoders.
pub trait SourceLookup: Send + Sync + fmt::Debug + 'static {
    /// The stream `id`, or `None` when it does not exist (not configured or disabled).
    fn lookup(&self, id: &str) -> Option<SourceView>;

    /// Called about once a second while a worker needs `id`: an on-demand source stream must
    /// keep running (or be started) for its transcoder. The default does nothing.
    fn keep_awake(&self, id: &str) {
        let _ = id;
    }
}

/// The facts of the program `pnr` (or the first program) of a parsed PAT/PMT tree. `None`
/// when the program's PMT has not been received.
///
/// Video geometry (size, frame rate, SAR, field order) is not in the PSI; it stays unknown
/// and the command builder uses expressions ffmpeg evaluates at run time instead.
#[must_use]
pub fn facts_from_psi(psi: &AnalyzerPsi, pnr: Option<u16>) -> Option<SourceFacts> {
    let entry = match pnr {
        Some(pnr) => psi.pmt(pnr)?,
        None => psi.pmts.first()?,
    };
    let pmt = &entry.pmt;
    let mut tracks = SourceTracks::default();
    let mut video_codec = None;
    for stream in &pmt.streams {
        match stream.kind() {
            StreamKind::Video => {
                if tracks.video_pid.is_none() {
                    tracks.video_pid = Some(stream.pid);
                    video_codec = Some(source_codec(stream.codec()));
                }
            }
            StreamKind::Audio => tracks.audio.push(SourceAudio {
                pid: stream.pid,
                language: language(stream),
                channels: None,
            }),
            StreamKind::Subtitle => tracks.subtitles.push(SourceSubtitle {
                pid: stream.pid,
                kind: SubtitleKind::Dvb,
            }),
            StreamKind::Teletext => tracks.subtitles.push(SourceSubtitle {
                pid: stream.pid,
                kind: SubtitleKind::Teletext,
            }),
            StreamKind::Data => {
                tracks.data.push(stream.pid);
                if gammity_ts::scte35::is_scte35_stream(stream) {
                    tracks.scte35.push(stream.pid);
                }
            }
        }
    }
    Some(SourceFacts {
        pnr: Some(pmt.program_number),
        video_codec,
        tracks: Some(tracks),
        ..SourceFacts::default()
    })
}

/// The decoder-relevant codec of a PMT video stream.
fn source_codec(codec: gammity_ts::psi::pmt::Codec) -> SourceCodec {
    use gammity_ts::psi::pmt::Codec;
    match codec {
        Codec::Mpeg1Video | Codec::Mpeg2Video => SourceCodec::Mpeg2,
        Codec::H264 => SourceCodec::H264,
        Codec::Hevc => SourceCodec::Hevc,
        _ => SourceCodec::Other,
    }
}

/// The ISO 639-2 code of a stream, if it is three lowercase ASCII letters.
fn language(stream: &PmtStream) -> Option<String> {
    let lang = stream.language()?;
    let code = lang.as_str()?.to_ascii_lowercase();
    (code.len() == 3 && code.bytes().all(|b| b.is_ascii_lowercase())).then_some(code)
}

/// The [`SourceFactory`] of a `transcode` input.
#[derive(Debug, Clone)]
pub struct TranscodeSourceFactory {
    manager: TranscoderManager,
    transcoder: String,
    rendition: String,
    /// The factory of a `capture` input (AD-74): the key and the report differ.
    capture: Option<(String, String)>,
}

impl TranscodeSourceFactory {
    /// The factory for `rendition` of `transcoder`. The ids are checked by the validation;
    /// a rendition that does not exist (any more) makes the source fail and retry.
    #[must_use]
    pub fn new(manager: &TranscoderManager, transcoder: &str, rendition: &str) -> Self {
        Self {
            manager: manager.clone(),
            transcoder: transcoder.to_owned(),
            rendition: rendition.to_owned(),
            capture: None,
        }
    }

    /// The factory of the `capture` input `input` of stream `stream` (AD-74): its worker is the
    /// manager's `capture:<stream>:<input>` entry and its one rendition is `main`.
    #[must_use]
    pub fn capture(manager: &TranscoderManager, stream: &str, input: &str) -> Self {
        Self {
            manager: manager.clone(),
            transcoder: CaptureInput::transcoder_id(stream, input),
            rendition: CAPTURE_RENDITION.to_owned(),
            capture: Some((stream.to_owned(), input.to_owned())),
        }
    }
}

impl SourceFactory for TranscodeSourceFactory {
    fn key(&self) -> SourceKey {
        if let Some((stream, input)) = &self.capture {
            return SourceKey::public(format!("capture://{stream}/{input}"));
        }
        // Ids are `[a-z0-9_-]`: nothing secret, nothing to normalise.
        SourceKey::public(format!(
            "transcode://{}/{}",
            self.transcoder, self.rendition
        ))
    }

    fn create(&self) -> Result<Box<dyn Source>, SourceError> {
        Ok(Box::new(TranscodeSource {
            factory: self.clone(),
        }))
    }

    fn capture_report(&self) -> Option<gammity_core::capture::CaptureReport> {
        self.capture.as_ref()?;
        self.manager.capture_report(&self.transcoder)
    }
}

/// One running `transcode` source: a subscriber of a rendition bus.
#[derive(Debug)]
struct TranscodeSource {
    factory: TranscodeSourceFactory,
}

#[async_trait]
impl Source for TranscodeSource {
    async fn run(self: Box<Self>, ctx: SourceCtx) -> Result<(), SourceError> {
        let f = &self.factory;
        ctx.set_status(SourceStatus::Connecting);
        let mut lease = f
            .manager
            .subscribe(&f.transcoder, &f.rendition)
            .map_err(|e| SourceError::Other(e.to_string()))?;
        let mut running = false;
        loop {
            let chunk = tokio::select! {
                () = ctx.cancel.cancelled() => return Ok(()),
                c = lease.recv() => c,
            };
            match chunk {
                Ok(chunk) => {
                    if !running {
                        ctx.set_status(SourceStatus::Running);
                        running = true;
                    }
                    ctx.publish(chunk);
                }
                // The registry's stream sees the gap as a continuity problem; nothing to do.
                Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => {
                    return Err(SourceError::Other(format!(
                        "rendition {:?} of transcoder {:?} was removed",
                        f.rendition, f.transcoder
                    )));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gammity_ts::descriptor::Descriptor;
    use gammity_ts::psi::pat::{Pat, PatEntry};
    use gammity_ts::psi::pmt::Pmt;

    fn stream(stream_type: u8, pid: u16, descriptors: Vec<Descriptor>) -> PmtStream {
        PmtStream {
            stream_type,
            pid,
            descriptors,
        }
    }

    #[test]
    fn facts_list_the_tracks_with_pids_and_languages() {
        let iso = |code: &[u8; 3]| {
            let mut data = code.to_vec();
            data.push(0);
            Descriptor::new(0x0A, data).expect("descriptor")
        };
        let pmt = Pmt {
            program_number: 7,
            version: 0,
            current_next: true,
            section_number: 0,
            last_section_number: 0,
            pcr_pid: 0x100,
            program_descriptors: Vec::new(),
            streams: vec![
                stream(0x1B, 0x100, Vec::new()),
                stream(0x04, 0x101, vec![iso(b"DUT")]),
                stream(0x81, 0x102, vec![iso(b"eng")]),
                stream(0x86, 0x1F0, Vec::new()),
            ],
        };
        let psi = AnalyzerPsi {
            pat: Some(Pat::new(
                1,
                0,
                vec![PatEntry {
                    program_number: 7,
                    pid: 0x1000,
                }],
            )),
            pmts: vec![gammity_core::analyzer::psi::PmtEntry { pid: 0x1000, pmt }],
        };
        let facts = facts_from_psi(&psi, None).unwrap();
        assert_eq!(facts.pnr, Some(7));
        let tracks = facts.tracks.unwrap();
        assert_eq!(tracks.video_pid, Some(0x100));
        assert_eq!(
            tracks.audio,
            vec![
                SourceAudio {
                    pid: 0x101,
                    language: Some("dut".into()),
                    channels: None
                },
                SourceAudio {
                    pid: 0x102,
                    language: Some("eng".into()),
                    channels: None
                },
            ]
        );
        assert_eq!(tracks.data, vec![0x1F0]);
        assert_eq!(tracks.scte35, vec![0x1F0]);
        assert!(facts_from_psi(&psi, Some(8)).is_none());
        assert!(facts_from_psi(&AnalyzerPsi::default(), None).is_none());
    }
}
