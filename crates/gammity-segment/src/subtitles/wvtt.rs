//! WebVTT in fragmented MP4 (ISO/IEC 14496-30, sample entry `wvtt`), for DASH.
//!
//! The track timescale is 90 kHz, so segment times are the output timeline itself. A media
//! segment covers its media segment exactly: the time is split at every cue start and end
//! into samples; a sample holds one `vttc` box per cue on screen (`payl` with the text,
//! `sttg` with the settings), or a `vtte` box when nothing is shown.

use super::webvtt::{cue_settings, cue_text};
use super::{SubtitleSegment, SubtitleTrack};
use crate::cmaf::boxes::{BoxWriter, FLAGS_SYNC, SampleInfo, TRACK_ID, media_segment};

/// Timescale of the text tracks.
pub const TIMESCALE: u32 = 90_000;

/// The codecs string of the text tracks.
pub const CODECS: &str = "wvtt";

fn language_code(lang: Option<&str>) -> u16 {
    let code = lang
        .filter(|l| l.len() == 3 && l.bytes().all(|b| b.is_ascii_lowercase()))
        .unwrap_or("und");
    code.bytes()
        .fold(0u16, |acc, b| (acc << 5) | u16::from(b - 0x60))
}

/// The init segment of a WebVTT text track.
#[must_use]
pub fn init(track: &SubtitleTrack) -> Vec<u8> {
    init_with(track, b"text", b"nmhd", |w| {
        w.begin(b"wvtt");
        w.zeros(6);
        w.u16(1); // data_reference_index
        w.begin(b"vttC");
        w.bytes(b"WEBVTT");
        w.end();
        w.begin(b"vlab");
        w.bytes(track.label.as_bytes());
        w.end();
        w.end(); // wvtt
    })
}

/// The init segment of a subtitle track: the movie and track boxes around the sample
/// entry that `entry` writes. `handler` is the handler type of the media (`text`, `subt`)
/// and `media_header` the box of its media information (`nmhd`, `sthd`; empty full boxes).
pub(super) fn init_with(
    track: &SubtitleTrack,
    handler: &[u8; 4],
    media_header: &[u8; 4],
    entry: impl FnOnce(&mut BoxWriter),
) -> Vec<u8> {
    const MATRIX: [u32; 9] = [0x0001_0000, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000];
    let mut w = BoxWriter::new();
    w.begin(b"ftyp");
    w.bytes(b"iso6");
    w.u32(0);
    for brand in [b"iso6", b"cmfc", b"dash"] {
        w.bytes(brand);
    }
    w.end();
    w.begin(b"moov");
    w.begin_full(b"mvhd", 0, 0);
    w.u32(0);
    w.u32(0);
    w.u32(1000);
    w.u32(0);
    w.u32(0x0001_0000);
    w.u16(0x0100);
    w.zeros(10);
    for m in MATRIX {
        w.u32(m);
    }
    w.zeros(24);
    w.u32(TRACK_ID + 1);
    w.end();
    w.begin(b"trak");
    w.begin_full(b"tkhd", 0, 0x3);
    w.u32(0);
    w.u32(0);
    w.u32(TRACK_ID);
    w.u32(0);
    w.u32(0);
    w.zeros(8);
    w.u16(0);
    w.u16(0);
    w.u16(0);
    w.u16(0);
    for m in MATRIX {
        w.u32(m);
    }
    w.u32(0);
    w.u32(0);
    w.end();
    w.begin(b"mdia");
    w.begin_full(b"mdhd", 0, 0);
    w.u32(0);
    w.u32(0);
    w.u32(TIMESCALE);
    w.u32(0);
    w.u16(language_code(track.language.as_deref()));
    w.u16(0);
    w.end();
    w.begin_full(b"hdlr", 0, 0);
    w.u32(0);
    w.bytes(handler);
    w.zeros(12);
    w.bytes(b"SubtitleHandler\0");
    w.end();
    w.begin(b"minf");
    w.begin_full(media_header, 0, 0);
    w.end();
    w.begin(b"dinf");
    w.begin_full(b"dref", 0, 0);
    w.u32(1);
    w.begin_full(b"url ", 0, 1);
    w.end();
    w.end();
    w.end();
    w.begin(b"stbl");
    w.begin_full(b"stsd", 0, 0);
    w.u32(1);
    entry(&mut w);
    w.end(); // stsd
    for kind in [b"stts", b"stsc", b"stco"] {
        w.begin_full(kind, 0, 0);
        w.u32(0);
        w.end();
    }
    w.begin_full(b"stsz", 0, 0);
    w.u32(0);
    w.u32(0);
    w.end();
    w.end(); // stbl
    w.end(); // minf
    w.end(); // mdia
    w.end(); // trak
    w.begin(b"mvex");
    w.begin_full(b"trex", 0, 0);
    w.u32(TRACK_ID);
    w.u32(1);
    w.u32(0);
    w.u32(0);
    w.u32(0);
    w.end();
    w.end();
    w.end(); // moov
    w.finish()
}

/// The media segment of track `track` for `segment` (`tfdt` = the segment start on the
/// output timeline).
#[must_use]
pub fn fragment(segment: &SubtitleSegment, track: usize) -> Vec<u8> {
    let cues = segment.track_cues(track);
    let dur = segment.duration_90k.max(1);
    let mut cuts: Vec<u64> = vec![0, dur];
    for c in cues {
        cuts.push(c.start.min(dur));
        cuts.push(c.end.min(dur));
    }
    cuts.sort_unstable();
    cuts.dedup();
    let mut infos = Vec::new();
    let mut data = Vec::new();
    for w in cuts.windows(2) {
        let (from, to) = (w[0], w[1]);
        if to <= from {
            continue;
        }
        let mut sample = BoxWriter::new();
        let mut any = false;
        for c in cues.iter().filter(|c| c.start <= from && c.end >= to) {
            any = true;
            sample.begin(b"vttc");
            if let Some(s) = cue_settings(&c.screen) {
                sample.begin(b"sttg");
                sample.bytes(s.as_bytes());
                sample.end();
            }
            sample.begin(b"payl");
            sample.bytes(cue_text(&c.screen).as_bytes());
            sample.end();
            sample.end();
        }
        if !any {
            sample.begin(b"vtte");
            sample.end();
        }
        let bytes = sample.finish();
        infos.push(SampleInfo {
            duration: u32::try_from(to - from).unwrap_or(u32::MAX),
            size: u32::try_from(bytes.len()).unwrap_or(u32::MAX),
            flags: FLAGS_SYNC,
            cts_offset: 0,
        });
        data.extend_from_slice(&bytes);
    }
    media_segment(
        segment.sequence as u32,
        segment.local_start,
        &infos,
        &data,
        false,
    )
}
