//! The notice stream of the per-viewer limit (`on_limit: "notice"`) for one RTSP player.
//!
//! The SDP of the session was fixed at `DESCRIBE`, so the notice stream has to fit it: the
//! player keeps its tracks, SSRCs, payload types, sequence numbers and RTP clocks
//! ([`super::session::Player::splice`] continues the time line). The notice transport stream
//! goes through a private [`MediaReader`] (it starts at the notice's first video keyframe,
//! which carries its parameter sets in-band). What fits:
//!
//! - **Video** (track 0, when set up): the notice stream must have video of the codec of the
//!   SDP (H.264 or H.265). Other parameter sets (resolution, profile) are fine: every
//!   keyframe carries them in-band and players take those over the `sprop-*` of the SDP.
//!   No video, or another codec, does not fit at all.
//! - **Audio** (track `1 + n`): the n-th audio track RTSP can carry of the notice stream, when
//!   its codec, sampling rate, channels and (AAC) AudioSpecificConfig equal those of the
//!   SDP; the RTP clock and depacketiser of the player depend on all of them. Otherwise the
//!   track stays silent (no packets; RTCP sender reports go on): picture without sound
//!   beats ending the notice, and sending audio the player decodes with the wrong
//!   configuration would be noise.
//! - A session without video whose audio tracks all stay silent does not fit.
//!
//! What does not fit is decided from the PMT of the notice stream before switching (then the
//! session just ends as with `kill_oldest`), and again on the notice stream itself (its PMT
//! may change, or was not known yet): then the notice session ends (`stream_stopped`).

use std::collections::VecDeque;
use std::sync::Arc;

use super::media::{AudioCodec, AudioDesc, Frame, MediaDesc, MediaReader, Readiness, VideoCodec};
use crate::notice::NoticeTs;

/// What the notice stream does to the set-up tracks of a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Fit {
    /// Not known yet (no PMT seen).
    Unknown,
    /// It cannot replace the stream of the SDP; why.
    Unfit(String),
    /// It fits; these set-up tracks stay silent.
    Fits { silent: Vec<u8> },
}

/// Judges the notice stream (its readiness, the codecs of its PMT and the audio described so
/// far) against the SDP `expected` for the set-up `tracks`.
pub(crate) fn judge_parts(
    expected: &MediaDesc,
    tracks: &[u8],
    readiness: &Readiness,
    codecs: Option<(Option<VideoCodec>, Vec<AudioCodec>)>,
    audio: &[Option<AudioDesc>],
) -> Fit {
    if let Readiness::Unsupported(why) = readiness {
        return Fit::Unfit(format!("the notice stream cannot be sent over RTSP: {why}"));
    }
    let Some((video, audio_codecs)) = codecs else {
        return Fit::Unknown;
    };
    let mut silent = Vec::new();
    let mut sounding = false;
    for &id in tracks {
        if id == 0 {
            let Some(want) = expected.video.as_ref().map(|v| v.codec) else {
                continue;
            };
            match video {
                None => return Fit::Unfit("the notice stream has no video".to_owned()),
                Some(have) if have != want => {
                    return Fit::Unfit(format!(
                        "the notice stream has {} video, the session {}",
                        video_name(have),
                        video_name(want)
                    ));
                }
                Some(_) => {}
            }
            continue;
        }
        let n = usize::from(id) - 1;
        let want = expected.audio.get(n).and_then(Option::as_ref);
        let fits = match (want, audio_codecs.get(n)) {
            (Some(want), Some(&codec)) if codec == want.codec => {
                // Not described yet (no frame of it so far): its frames are looked at one by
                // one anyway.
                audio
                    .get(n)
                    .and_then(Option::as_ref)
                    .is_none_or(|have| have == want)
            }
            _ => false,
        };
        if fits {
            sounding = true;
        } else {
            silent.push(id);
        }
    }
    if !tracks.contains(&0) && !sounding {
        return Fit::Unfit(
            "none of the audio tracks of the session fits the notice stream (codec, sampling \
             rate, channels)"
                .to_owned(),
        );
    }
    Fit::Fits { silent }
}

fn video_name(codec: VideoCodec) -> &'static str {
    match codec {
        VideoCodec::H264 => "H.264",
        VideoCodec::H265 => "H.265",
        VideoCodec::Av1 => "AV1",
    }
}

/// [`judge_parts`] for what `reader` knows.
fn judge(expected: &MediaDesc, tracks: &[u8], reader: &MediaReader) -> Fit {
    judge_parts(
        expected,
        tracks,
        reader.readiness(),
        reader.codecs(),
        &reader.desc().audio,
    )
}

/// Why the notice stream, judged by its latest PAT and PMT (`psi`, whole TS packets), cannot
/// replace the stream of the SDP; `None` when it can or it is not known yet.
pub(crate) fn precheck(psi: &[u8], expected: &MediaDesc, tracks: &[u8]) -> Option<String> {
    let mut reader = MediaReader::new();
    let mut frames = Vec::new();
    reader.push(psi, &mut frames);
    match judge(expected, tracks, &reader) {
        Fit::Unfit(why) => Some(why),
        Fit::Unknown | Fit::Fits { .. } => None,
    }
}

/// The next thing of a notice feed.
#[derive(Debug)]
pub(crate) enum Next {
    /// A frame for the player.
    Frame(Arc<Frame>),
    /// The notice ended (after `notice_s`, the notice stream stopped, the session closed).
    Ended,
    /// The notice stream turned out not to fit the session; why.
    Unfit(String),
}

/// The notice stream of one player, as frames of the set-up tracks that fit.
#[derive(Debug)]
pub(crate) struct NoticeFeed {
    ts: NoticeTs,
    reader: MediaReader,
    expected: Arc<MediaDesc>,
    tracks: Vec<u8>,
    ready: VecDeque<Frame>,
    scratch: Vec<Frame>,
    /// The silent tracks last logged.
    silent: Vec<u8>,
}

impl NoticeFeed {
    /// The feed of `ts` for a session described by `expected`, with the set-up `tracks`.
    pub(crate) fn new(ts: NoticeTs, expected: Arc<MediaDesc>, tracks: Vec<u8>) -> Self {
        Self {
            ts,
            reader: MediaReader::new(),
            expected,
            tracks,
            ready: VecDeque::new(),
            scratch: Vec::new(),
            silent: Vec::new(),
        }
    }

    /// Whether `frame` goes to the player: a set-up track, and for audio the same
    /// description as in the SDP.
    fn forwards(&self, frame: &Frame) -> bool {
        if !self.tracks.contains(&frame.track) {
            return false;
        }
        if frame.track == 0 {
            return true;
        }
        let n = usize::from(frame.track) - 1;
        matches!(
            (self.expected.audio.get(n), self.reader.desc().audio.get(n)),
            (Some(Some(want)), Some(Some(have))) if want == have
        )
    }

    /// The next frame. Cancel safe: the only wait is for the next chunk.
    pub(crate) async fn next(&mut self) -> Next {
        loop {
            while let Some(frame) = self.ready.pop_front() {
                if self.forwards(&frame) {
                    return Next::Frame(Arc::new(frame));
                }
            }
            let Some(chunk) = self.ts.recv().await else {
                return Next::Ended;
            };
            self.reader.push(&chunk, &mut self.scratch);
            match judge(&self.expected, &self.tracks, &self.reader) {
                Fit::Unfit(why) => return Next::Unfit(why),
                Fit::Fits { silent } if silent != self.silent => {
                    if !silent.is_empty() {
                        tracing::info!(
                            session = %self.ts.session().id(),
                            "RTSP notice: tracks {silent:?} stay silent (the notice stream has \
                             no audio there with the codec, sampling rate and channels of the \
                             session)"
                        );
                    }
                    self.silent = silent;
                }
                Fit::Fits { .. } | Fit::Unknown => {}
            }
            self.ready.extend(self.scratch.drain(..));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rtsp::media::VideoDesc;

    fn aac(rate: u32, channels: u16) -> AudioDesc {
        AudioDesc {
            codec: AudioCodec::Aac,
            rate,
            channels,
            asc: Some([0x11, 0x90]),
        }
    }

    fn sdp(video: Option<VideoCodec>, audio: Vec<AudioDesc>) -> MediaDesc {
        MediaDesc {
            has_video: video.is_some(),
            video: video.map(|codec| VideoDesc {
                codec,
                vps: Vec::new(),
                sps: vec![vec![0x67]],
                pps: vec![vec![0x68]],
            }),
            audio: audio.into_iter().map(Some).collect(),
            audio_slots: Vec::new(),
        }
    }

    fn judge(
        expected: &MediaDesc,
        tracks: &[u8],
        video: Option<VideoCodec>,
        audio: &[Option<AudioDesc>],
    ) -> Fit {
        let codecs = audio
            .iter()
            .map(|a| a.as_ref().map_or(AudioCodec::Aac, |a| a.codec))
            .collect();
        judge_parts(
            expected,
            tracks,
            &Readiness::Supported,
            Some((video, codecs)),
            audio,
        )
    }

    #[test]
    fn the_same_codecs_fit() {
        let want = sdp(Some(VideoCodec::H264), vec![aac(48_000, 2)]);
        assert_eq!(
            judge(
                &want,
                &[0, 1],
                Some(VideoCodec::H264),
                &[Some(aac(48_000, 2))]
            ),
            Fit::Fits { silent: vec![] }
        );
        // Audio not described yet: it may still fit.
        assert_eq!(
            judge(&want, &[0, 1], Some(VideoCodec::H264), &[None]),
            Fit::Fits { silent: vec![] }
        );
    }

    #[test]
    fn other_audio_stays_silent_and_other_video_does_not_fit() {
        let want = sdp(Some(VideoCodec::H264), vec![aac(48_000, 2), aac(48_000, 2)]);
        // Another sampling rate, and a second track the notice stream does not have.
        assert_eq!(
            judge(
                &want,
                &[0, 1, 2],
                Some(VideoCodec::H264),
                &[Some(aac(44_100, 2))]
            ),
            Fit::Fits { silent: vec![1, 2] }
        );
        assert!(matches!(
            judge(&want, &[0, 1], Some(VideoCodec::H265), &[Some(aac(48_000, 2))]),
            Fit::Unfit(why) if why.contains("H.265")
        ));
        assert!(matches!(
            judge(&want, &[0, 1], None, &[Some(aac(48_000, 2))]),
            Fit::Unfit(why) if why.contains("no video")
        ));
        // A session that did not set the video up does not care.
        assert_eq!(
            judge(&want, &[1], None, &[Some(aac(48_000, 2))]),
            Fit::Fits { silent: vec![] }
        );
    }

    #[test]
    fn audio_only_sessions_need_one_fitting_track() {
        let want = sdp(None, vec![aac(48_000, 2)]);
        assert!(matches!(
            judge(&want, &[1], Some(VideoCodec::H264), &[Some(aac(48_000, 1))]),
            Fit::Unfit(_)
        ));
        assert!(matches!(
            judge(&want, &[1], Some(VideoCodec::H264), &[]),
            Fit::Unfit(_)
        ));
    }

    #[test]
    fn unknown_and_unsupported() {
        let want = sdp(Some(VideoCodec::H264), vec![]);
        assert_eq!(
            judge_parts(&want, &[0], &Readiness::Unknown, None, &[]),
            Fit::Unknown
        );
        assert!(matches!(
            judge_parts(
                &want,
                &[0],
                &Readiness::Unsupported("Mpeg2 video".into()),
                None,
                &[]
            ),
            Fit::Unfit(_)
        ));
    }
}
