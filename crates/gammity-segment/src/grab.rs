//! [`KeyframeGrabber`]: keeps the latest decodable fragment of a stream's video, for the JPEG
//! preview (AD-7).
//!
//! A fragment is the latest PAT and PMT, followed by the video PID only, starting at a
//! keyframe (IDR, IRAP, MPEG-2 I picture or a recovery point with parameter sets) and ending
//! after [`PICTURES`] pictures or [`KeyframeGrabber::new`]'s byte limit, whichever comes
//! first. That is little data (the keyframe and a few pictures) however long the group of
//! pictures is, so unlike the [`Cutter`](crate::Cutter) it holds on to a fragment even
//! for encoders with a GOP of many seconds, and it keeps nothing but video.
//!
//! Only complete fragments are published: [`KeyframeGrabber::fragment`] returns the previous
//! one while the next is still being collected, and nothing once the latest is older than the
//! `max_age` asked for (the stream stopped, the picture would be a frozen one).

use std::time::{Duration, Instant};

use bytes::Bytes;
use gammity_ts::packet::TS_PACKET_SIZE;
use gammity_ts::{KeyframeScanner, TsPacket};

use crate::psi::{ProgramInfo, PsiTracker};

/// Pictures in a fragment: the keyframe and the ones after it. A decoder that delays its
/// output (frame threading, reordering) still has enough to emit the first picture.
pub const PICTURES: u32 = 4;

/// Bytes fed to the grabber at a time by [`first_fragment`] (whole TS packets).
const FEED_CHUNK: usize = 348 * TS_PACKET_SIZE;

/// The first keyframe fragment of `ts` (PAT/PMT, then the video of the first keyframe and the
/// pictures after it), or `None` when `ts` holds no keyframe with its parameter sets or
/// no PAT/PMT before it. Used for pictures of archived segments: only the start of `ts` is
/// scanned, so the cost does not depend on the length of the segment.
#[must_use]
pub fn first_fragment(ts: &Bytes, max_bytes: usize) -> Option<Vec<Bytes>> {
    let mut grabber = KeyframeGrabber::new(max_bytes);
    let whole = ts.len() / TS_PACKET_SIZE * TS_PACKET_SIZE;
    let mut at = 0;
    while at < whole {
        let end = (at + FEED_CHUNK).min(whole);
        grabber.push(&ts.slice(at..end));
        if grabber.latest.is_some() {
            break;
        }
        at = end;
    }
    grabber.flush();
    grabber.fragment(std::time::Duration::MAX)
}

/// A fragment being collected.
#[derive(Debug)]
struct Capture {
    /// PAT/PMT packets at the time the keyframe started.
    psi: Bytes,
    /// Video packets from the keyframe on.
    video: Vec<u8>,
    /// Pictures (PES starts) in `video`.
    pictures: u32,
}

/// A finished fragment.
#[derive(Debug)]
struct Fragment {
    psi: Bytes,
    video: Bytes,
    at: Instant,
}

/// Collects keyframe fragments; see the module documentation.
#[derive(Debug)]
pub struct KeyframeGrabber {
    psi: PsiTracker,
    program: Option<ProgramInfo>,
    scanner: Option<KeyframeScanner>,
    max_bytes: usize,
    /// Video packets of the PES in progress, until the scanner has judged it.
    candidate: Option<Vec<u8>>,
    capture: Option<Capture>,
    latest: Option<Fragment>,
}

impl KeyframeGrabber {
    /// A grabber whose fragments hold at most `max_bytes` of video.
    #[must_use]
    pub fn new(max_bytes: usize) -> Self {
        Self {
            psi: PsiTracker::new(),
            program: None,
            scanner: None,
            max_bytes: max_bytes.max(TS_PACKET_SIZE) / TS_PACKET_SIZE * TS_PACKET_SIZE,
            candidate: None,
            capture: None,
            latest: None,
        }
    }

    /// The program the fragments are made from, once its PMT was seen.
    #[must_use]
    pub fn program(&self) -> Option<&ProgramInfo> {
        self.program.as_ref()
    }

    /// Bytes held: the finished fragment and the one in progress.
    #[must_use]
    pub fn buffered_bytes(&self) -> usize {
        self.latest
            .as_ref()
            .map_or(0, |f| f.psi.len() + f.video.len())
            + self.capture.as_ref().map_or(0, |c| c.video.len())
            + self.candidate.as_ref().map_or(0, Vec::len)
    }

    /// The latest finished fragment (PAT/PMT, then video), if it is at most `max_age` old.
    #[must_use]
    pub fn fragment(&self, max_age: Duration) -> Option<Vec<Bytes>> {
        let f = self.latest.as_ref().filter(|f| f.at.elapsed() <= max_age)?;
        Some(vec![f.psi.clone(), f.video.clone()])
    }

    /// Feeds the next chunk of the stream (whole TS packets).
    pub fn push(&mut self, data: &Bytes) {
        for raw in data.as_chunks::<TS_PACKET_SIZE>().0 {
            self.packet(raw);
        }
    }

    /// Publishes the fragment being collected as it is (fewer than [`PICTURES`] pictures are
    /// fine: the data ended, as at the end of an archived segment).
    pub fn flush(&mut self) {
        self.finish();
    }

    /// The input has a gap (the bus dropped chunks): what was being collected is unusable.
    pub fn discontinuity(&mut self) {
        self.candidate = None;
        self.capture = None;
    }

    fn packet(&mut self, raw: &[u8; TS_PACKET_SIZE]) {
        let packet = TsPacket::new(raw);
        let pid = packet.pid();
        if self.psi.is_psi_pid(pid) && self.psi.push(raw) {
            self.on_program_change();
        }
        if self.program.and_then(|p| p.video_pid) != Some(pid) {
            return;
        }
        if let Some(capture) = &mut self.capture {
            if packet.pusi() {
                if capture.pictures >= PICTURES {
                    self.finish();
                    // This packet starts a picture of its own; it is judged below.
                } else {
                    capture.pictures += 1;
                    capture.video.extend_from_slice(raw);
                    return;
                }
            } else {
                capture.video.extend_from_slice(raw);
                if capture.video.len() >= self.max_bytes {
                    self.finish();
                }
                return;
            }
        }
        self.scan(raw, &packet);
    }

    /// A video packet while no fragment is being collected: look for a keyframe.
    fn scan(&mut self, raw: &[u8; TS_PACKET_SIZE], packet: &TsPacket<'_>) {
        if packet.pusi() {
            self.candidate = Some(Vec::new());
        }
        let Some(candidate) = &mut self.candidate else {
            return;
        };
        candidate.extend_from_slice(raw);
        let Some(scanner) = &mut self.scanner else {
            return;
        };
        let Some(info) = scanner.push(packet) else {
            return;
        };
        let Some(video) = self.candidate.take() else {
            return;
        };
        let keyframe = info.is_random_access_point() || info.random_access_indicator;
        let psi = self.psi.packets();
        if keyframe && !psi.is_empty() {
            self.capture = Some(Capture {
                psi,
                video,
                pictures: 1,
            });
        }
    }

    fn finish(&mut self) {
        let Some(mut capture) = self.capture.take() else {
            return;
        };
        capture.video.truncate(self.max_bytes);
        self.latest = Some(Fragment {
            psi: capture.psi,
            video: Bytes::from(capture.video),
            at: Instant::now(),
        });
    }

    fn on_program_change(&mut self) {
        self.program = self.psi.program().copied();
        let codec = self.program.and_then(|p| p.video).map(|(_, c)| c);
        if self.scanner.as_ref().map(KeyframeScanner::codec) != codec {
            self.scanner = codec.map(KeyframeScanner::new);
        }
        self.candidate = None;
        self.capture = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{Synth, VIDEO_PID, chunks};

    fn feed(grabber: &mut KeyframeGrabber, data: &[u8]) {
        for c in chunks(data) {
            grabber.push(&c);
        }
    }

    /// PUSI packets on `pid` in the fragment parts.
    fn starts(fragment: &[Bytes], pid: u16) -> usize {
        fragment
            .iter()
            .flat_map(|p| p.as_chunks::<TS_PACKET_SIZE>().0)
            .map(TsPacket::new)
            .filter(|p| p.pid() == pid && p.pusi())
            .count()
    }

    #[test]
    fn fragment_is_psi_then_a_keyframe_and_three_pictures_of_video() {
        let mut g = KeyframeGrabber::new(1 << 20);
        let mut synth = Synth::video(25, 25);
        assert!(g.fragment(Duration::from_secs(60)).is_none());
        feed(&mut g, &synth.frames(40));
        let f = g.fragment(Duration::from_secs(60)).expect("fragment");
        assert_eq!(f.len(), 2);
        // PAT and PMT first.
        let psi: Vec<u16> = f[0]
            .as_chunks::<TS_PACKET_SIZE>()
            .0
            .iter()
            .map(|p| TsPacket::new(p).pid())
            .collect();
        assert_eq!(psi[0], 0);
        assert_eq!(psi.len(), 2);
        // Video only, starting at the keyframe (NAL 0x65 after the PES header).
        let video = &f[1];
        assert!(
            video
                .as_chunks::<TS_PACKET_SIZE>()
                .0
                .iter()
                .all(|p| TsPacket::new(p).pid() == VIDEO_PID)
        );
        let first = TsPacket::new(video.as_chunks::<TS_PACKET_SIZE>().0.first().unwrap());
        assert!(first.pusi());
        assert!(video.windows(5).any(|w| w == [0, 0, 0, 1, 0x65]));
        assert_eq!(starts(&f, VIDEO_PID), PICTURES as usize);
    }

    #[test]
    fn a_long_gop_still_gives_a_fragment() {
        // The segment cutter loses its keyframe after twice the target; this does not.
        let mut g = KeyframeGrabber::new(1 << 20);
        let mut synth = Synth::video(25, 500);
        feed(&mut g, &synth.frames(300));
        let f = g.fragment(Duration::from_secs(60)).expect("fragment");
        assert_eq!(starts(&f, VIDEO_PID), PICTURES as usize);
        // Memory stays small: one fragment, not the group of pictures.
        assert!(g.buffered_bytes() < 8 * TS_PACKET_SIZE * PICTURES as usize + 400);
    }

    #[test]
    fn nothing_before_the_fragment_is_complete_and_nothing_when_it_is_old() {
        let mut g = KeyframeGrabber::new(1 << 20);
        let mut synth = Synth::video(25, 25);
        // Keyframe and two more pictures: still collecting.
        feed(&mut g, &synth.frames(3));
        assert!(g.fragment(Duration::from_secs(60)).is_none());
        feed(&mut g, &synth.frames(10));
        assert!(g.fragment(Duration::from_secs(60)).is_some());
        std::thread::sleep(Duration::from_millis(30));
        assert!(g.fragment(Duration::from_millis(5)).is_none());
    }

    #[test]
    fn a_gap_drops_the_fragment_in_progress_but_not_the_finished_one() {
        let mut g = KeyframeGrabber::new(1 << 20);
        let mut synth = Synth::video(25, 25);
        feed(&mut g, &synth.frames(10));
        let before = g.fragment(Duration::from_secs(60)).unwrap();
        // The next keyframe starts (frame 25) but a gap hits before it is complete.
        feed(&mut g, &synth.frames(16));
        g.discontinuity();
        assert_eq!(
            g.buffered_bytes(),
            before.iter().map(Bytes::len).sum::<usize>()
        );
    }

    #[test]
    fn video_longer_than_the_limit_is_truncated_to_whole_packets() {
        let mut g = KeyframeGrabber::new(5 * TS_PACKET_SIZE + 17);
        let mut synth = Synth::video(25, 25);
        feed(&mut g, &synth.frames(30));
        let f = g.fragment(Duration::from_secs(60)).expect("fragment");
        assert!(f[1].len() <= 5 * TS_PACKET_SIZE);
        assert_eq!(f[1].len() % TS_PACKET_SIZE, 0);
    }

    #[test]
    fn radio_has_no_fragment() {
        let mut g = KeyframeGrabber::new(1 << 20);
        let mut synth = Synth::radio(25);
        feed(&mut g, &synth.frames(100));
        assert!(g.fragment(Duration::from_secs(60)).is_none());
        assert_eq!(g.buffered_bytes(), 0);
    }

    #[test]
    fn first_fragment_is_the_first_keyframe_of_a_segment() {
        let mut synth = Synth::video(25, 25);
        let data = Bytes::from(synth.frames(80));
        let f = first_fragment(&data, 1 << 20).expect("fragment");
        assert_eq!(starts(&f, VIDEO_PID), PICTURES as usize);
        // The first keyframe, not the later ones: the grabber stopped after the first.
        assert!(f[1].len() < data.len() / 4);
    }

    #[test]
    fn first_fragment_of_a_short_segment_is_flushed() {
        let mut synth = Synth::video(25, 25);
        // A keyframe and one more picture: fewer than PICTURES.
        let data = Bytes::from(synth.frames(2));
        let f = first_fragment(&data, 1 << 20).expect("fragment");
        assert_eq!(starts(&f, VIDEO_PID), 2);
    }

    #[test]
    fn first_fragment_needs_a_keyframe() {
        let mut synth = Synth::video(25, 25);
        let all = synth.frames(40);
        // Drop everything up to the second keyframe's predecessor: the stream then starts
        // with delta pictures and PSI is missing too.
        let data = Bytes::from(all[188 * 2..188 * 3].to_vec());
        assert!(first_fragment(&data, 1 << 20).is_none());
        assert!(first_fragment(&Bytes::new(), 1 << 20).is_none());
        assert!(first_fragment(&Bytes::from(vec![0u8; 100]), 1 << 20).is_none());
        let mut radio = Synth::radio(25);
        assert!(first_fragment(&Bytes::from(radio.frames(50)), 1 << 20).is_none());
    }
}
