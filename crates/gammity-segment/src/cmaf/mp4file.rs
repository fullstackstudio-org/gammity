//! Whole MP4 files with several tracks, for the MP4 export of the archive (AD-68):
//!
//! - a **fragmented** file: `ftyp`, a `moov` with one `trak` per track and `mvex` (`mehd` with
//!   the duration when it is known, one `trex` per track), then `moof` + `mdat` pairs
//!   ([`fragment`]), one per track and archived segment;
//! - a **progressive** file: `ftyp`, a `moov` with the complete sample tables of every track
//!   ([`progressive_moov`]: `stts`, `ctts`, `stss`, `stsc`, `stsz`, `co64` and an edit list
//!   that keeps the tracks in sync), then one `mdat` with all samples.
//!
//! [`read_fragment`] reads back the samples of a media segment written by this crate (the
//! remuxed fragments the export is made of).
//!
//! Track ids count from 1 in the order of the tracks. Times and durations use version 1
//! boxes (64 bits), so files of any length are written the same way.

use std::ops::Range;

use super::boxes::{
    BoxWriter, FLAGS_SYNC, MATRIX, SampleEntry, SampleInfo, chunk_of_track, language_code,
    sample_entry,
};

/// Timescale of the movie header (milliseconds).
pub const MOVIE_TIMESCALE: u32 = 1000;

/// One track of a file.
#[derive(Debug, Clone, Copy)]
pub struct FileTrack<'a> {
    /// The decoder configuration.
    pub entry: &'a SampleEntry,
    /// The media timescale.
    pub timescale: u32,
    /// ISO 639-2 language.
    pub language: Option<&'a str>,
}

/// The sample tables of one track of a progressive file.
#[derive(Debug, Clone, Copy)]
pub struct ProgressiveTrack<'a> {
    /// The track.
    pub track: FileTrack<'a>,
    /// Its samples in decode order.
    pub samples: &'a [SampleInfo],
    /// Its chunks: offset of the first sample in the `mdat` payload and the number of
    /// samples, in order.
    pub chunks: &'a [(u64, u32)],
    /// How long after the start of the file the track's first sample is presented, in the
    /// movie timescale (an empty edit in front of the media).
    pub delay: u64,
}

fn ftyp(w: &mut BoxWriter, progressive: bool) {
    w.begin(b"ftyp");
    if progressive {
        w.bytes(b"isom");
        w.u32(0x200);
        for brand in [b"isom", b"iso2", b"avc1", b"mp41"] {
            w.bytes(brand);
        }
    } else {
        w.bytes(b"iso6");
        w.u32(0);
        for brand in [b"iso6", b"isom", b"mp41"] {
            w.bytes(brand);
        }
    }
    w.end();
}

fn mvhd(w: &mut BoxWriter, duration: u64, next_track: u32) {
    w.begin_full(b"mvhd", 1, 0);
    w.u64(0); // creation_time
    w.u64(0); // modification_time
    w.u32(MOVIE_TIMESCALE);
    w.u64(duration);
    w.u32(0x0001_0000); // rate
    w.u16(0x0100); // volume
    w.zeros(10);
    for m in MATRIX {
        w.u32(m);
    }
    w.zeros(24);
    w.u32(next_track);
    w.end();
}

/// The `trak` of track `track_id`; `tables` writes the sample tables (empty ones for a
/// fragmented file).
fn trak(
    w: &mut BoxWriter,
    track_id: u32,
    t: &FileTrack<'_>,
    movie_duration: u64,
    media_duration: u64,
    edit: Option<(u64, i64, u64)>,
    tables: &dyn Fn(&mut BoxWriter),
) {
    let entry = t.entry;
    w.begin(b"trak");
    w.begin_full(b"tkhd", 1, 0x3);
    w.u64(0);
    w.u64(0);
    w.u32(track_id);
    w.u32(0);
    w.u64(movie_duration);
    w.zeros(8);
    w.u16(0); // layer
    w.u16(0); // alternate_group
    w.u16(if entry.is_video() { 0 } else { 0x0100 });
    w.u16(0);
    for m in MATRIX {
        w.u32(m);
    }
    let (width, height) = entry.dimensions().unwrap_or((0, 0));
    let (sar_w, sar_h) = entry.sar().unwrap_or((1, 1));
    let display_w = if sar_h > 0 {
        u64::from(width) * u64::from(sar_w) / u64::from(sar_h)
    } else {
        u64::from(width)
    };
    w.u32((display_w.min(0xFFFF) as u32) << 16);
    w.u32(height.min(0xFFFF) << 16);
    w.end();
    if let Some((delay, media_time, duration)) = edit {
        w.begin(b"edts");
        w.begin_full(b"elst", 1, 0);
        let entries = if delay > 0 { 2 } else { 1 };
        w.u32(entries);
        if delay > 0 {
            w.u64(delay);
            w.u64(u64::MAX); // media_time -1: an empty edit
            w.u16(1);
            w.u16(0);
        }
        w.u64(duration);
        w.u64(media_time as u64);
        w.u16(1);
        w.u16(0);
        w.end();
        w.end();
    }
    w.begin(b"mdia");
    w.begin_full(b"mdhd", 1, 0);
    w.u64(0);
    w.u64(0);
    w.u32(t.timescale);
    w.u64(media_duration);
    w.u16(language_code(t.language));
    w.u16(0);
    w.end();
    w.begin_full(b"hdlr", 0, 0);
    w.u32(0);
    w.bytes(if entry.is_video() { b"vide" } else { b"soun" });
    w.zeros(12);
    w.bytes(if entry.is_video() {
        b"VideoHandler\0"
    } else {
        b"SoundHandler\0"
    });
    w.end();
    w.begin(b"minf");
    if entry.is_video() {
        w.begin_full(b"vmhd", 0, 1);
        w.zeros(8);
        w.end();
    } else {
        w.begin_full(b"smhd", 0, 0);
        w.zeros(4);
        w.end();
    }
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
    sample_entry(w, entry);
    w.end();
    tables(w);
    w.end(); // stbl
    w.end(); // minf
    w.end(); // mdia
    w.end(); // trak
}

fn empty_tables(w: &mut BoxWriter) {
    for kind in [b"stts", b"stsc", b"stco"] {
        w.begin_full(kind, 0, 0);
        w.u32(0);
        w.end();
    }
    w.begin_full(b"stsz", 0, 0);
    w.u32(0);
    w.u32(0);
    w.end();
}

/// The `ftyp` and `moov` of a fragmented file with `tracks`; `duration_ms` (when known) goes
/// into `mvhd` and `mehd`.
#[must_use]
pub fn fragmented_init(tracks: &[FileTrack<'_>], duration_ms: Option<u64>) -> Vec<u8> {
    let mut w = BoxWriter::new();
    ftyp(&mut w, false);
    w.begin(b"moov");
    let n = u32::try_from(tracks.len()).unwrap_or(u32::MAX);
    mvhd(&mut w, duration_ms.unwrap_or(0), n.saturating_add(1));
    for (i, t) in tracks.iter().enumerate() {
        let id = u32::try_from(i + 1).unwrap_or(u32::MAX);
        trak(&mut w, id, t, 0, 0, None, &empty_tables);
    }
    w.begin(b"mvex");
    if let Some(d) = duration_ms {
        w.begin_full(b"mehd", 1, 0);
        w.u64(d);
        w.end();
    }
    for i in 0..tracks.len() {
        w.begin_full(b"trex", 0, 0);
        w.u32(u32::try_from(i + 1).unwrap_or(u32::MAX));
        w.u32(1); // default_sample_description_index
        w.u32(0);
        w.u32(0);
        w.u32(0);
        w.end();
    }
    w.end(); // mvex
    w.end(); // moov
    w.finish()
}

/// A `moof` + `mdat` of track `track_id` of a fragmented file.
#[must_use]
pub fn fragment(
    track_id: u32,
    sequence: u32,
    base_decode_time: u64,
    samples: &[SampleInfo],
    data: &[&[u8]],
    video: bool,
) -> Vec<u8> {
    chunk_of_track(
        track_id,
        false,
        sequence,
        base_decode_time,
        samples,
        data,
        video,
        None,
    )
}

/// Run-length entries of `values`: `(count, value)`.
fn runs<T: PartialEq + Copy>(values: impl Iterator<Item = T>) -> Vec<(u32, T)> {
    let mut out: Vec<(u32, T)> = Vec::new();
    for v in values {
        match out.last_mut() {
            Some((n, last)) if *last == v => *n += 1,
            _ => out.push((1, v)),
        }
    }
    out
}

fn rescale(v: u64, from: u32, to: u32) -> u64 {
    if from == to || from == 0 {
        return v;
    }
    ((u128::from(v) * u128::from(to) + u128::from(from) / 2) / u128::from(from)) as u64
}

fn progressive_tables(w: &mut BoxWriter, p: &ProgressiveTrack<'_>, payload_base: u64) {
    let samples = p.samples;
    let stts = runs(samples.iter().map(|s| s.duration));
    w.begin_full(b"stts", 0, 0);
    w.u32(u32::try_from(stts.len()).unwrap_or(u32::MAX));
    for (n, d) in &stts {
        w.u32(*n);
        w.u32(*d);
    }
    w.end();
    if samples.iter().any(|s| s.cts_offset != 0) {
        let ctts = runs(samples.iter().map(|s| s.cts_offset));
        w.begin_full(b"ctts", 1, 0);
        w.u32(u32::try_from(ctts.len()).unwrap_or(u32::MAX));
        for (n, c) in &ctts {
            w.u32(*n);
            w.u32(*c as u32);
        }
        w.end();
    }
    if p.track.entry.is_video() && samples.iter().any(|s| s.flags != FLAGS_SYNC) {
        let sync: Vec<u32> = samples
            .iter()
            .enumerate()
            .filter(|(_, s)| s.flags == FLAGS_SYNC)
            .map(|(i, _)| u32::try_from(i + 1).unwrap_or(u32::MAX))
            .collect();
        w.begin_full(b"stss", 0, 0);
        w.u32(u32::try_from(sync.len()).unwrap_or(u32::MAX));
        for i in sync {
            w.u32(i);
        }
        w.end();
    }
    // `stsc`: a new entry only where the number of samples per chunk changes.
    let mut stsc: Vec<(u32, u32)> = Vec::new();
    for (i, (_, n)) in p.chunks.iter().enumerate() {
        if stsc.last().is_none_or(|(_, last)| last != n) {
            stsc.push((u32::try_from(i + 1).unwrap_or(u32::MAX), *n));
        }
    }
    w.begin_full(b"stsc", 0, 0);
    w.u32(u32::try_from(stsc.len()).unwrap_or(u32::MAX));
    for (first, n) in &stsc {
        w.u32(*first);
        w.u32(*n);
        w.u32(1);
    }
    w.end();
    w.begin_full(b"stsz", 0, 0);
    w.u32(0);
    w.u32(u32::try_from(samples.len()).unwrap_or(u32::MAX));
    for s in samples {
        w.u32(s.size);
    }
    w.end();
    w.begin_full(b"co64", 0, 0);
    w.u32(u32::try_from(p.chunks.len()).unwrap_or(u32::MAX));
    for (offset, _) in p.chunks {
        w.u64(payload_base + offset);
    }
    w.end();
}

/// The `ftyp` and `moov` of a progressive file: `payload_base` is the file offset of the
/// first byte of the `mdat` payload (the length of the result plus the `mdat` header; the
/// length does not depend on `payload_base`, so a first call with 0 measures it).
#[must_use]
pub fn progressive_moov(tracks: &[ProgressiveTrack<'_>], payload_base: u64) -> Vec<u8> {
    let mut w = BoxWriter::new();
    ftyp(&mut w, true);
    w.begin(b"moov");
    let durations: Vec<(u64, u64)> = tracks
        .iter()
        .map(|p| {
            let media: u64 = p.samples.iter().map(|s| u64::from(s.duration)).sum();
            let movie = rescale(media, p.track.timescale, MOVIE_TIMESCALE);
            (media, movie)
        })
        .collect();
    let total = tracks
        .iter()
        .zip(&durations)
        .map(|(p, (_, movie))| p.delay + movie)
        .max()
        .unwrap_or(0);
    let n = u32::try_from(tracks.len()).unwrap_or(u32::MAX);
    mvhd(&mut w, total, n.saturating_add(1));
    for (i, (p, (media, movie))) in tracks.iter().zip(&durations).enumerate() {
        let id = u32::try_from(i + 1).unwrap_or(u32::MAX);
        // The media starts at the presentation time of its first sample.
        let media_time = i64::from(p.samples.first().map_or(0, |s| s.cts_offset.max(0)));
        trak(
            &mut w,
            id,
            &p.track,
            p.delay + movie,
            *media,
            Some((p.delay, media_time, *movie)),
            &|w| progressive_tables(w, p, payload_base),
        );
    }
    w.end(); // moov
    w.finish()
}

/// The `mdat` header of a payload of `len` bytes (always the 64-bit form, 16 bytes).
#[must_use]
pub fn mdat_header(len: u64) -> [u8; 16] {
    let mut h = [0u8; 16];
    h[0..4].copy_from_slice(&1u32.to_be_bytes());
    h[4..8].copy_from_slice(b"mdat");
    h[8..16].copy_from_slice(&(len + 16).to_be_bytes());
    h
}

/// The samples of a media segment (`[styp] moof mdat`, one track, as this crate writes it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadFragment {
    /// `tfdt`.
    pub base_time: u64,
    /// The samples in order.
    pub samples: Vec<SampleInfo>,
    /// Where the sample data are in the segment (back to back).
    pub payload: Range<usize>,
}

fn be_u32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn be_u64(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

/// Boxes of `b[range]`: `(type, start, end)` with the header included.
fn boxes(b: &[u8], range: Range<usize>) -> Option<Vec<([u8; 4], usize, usize)>> {
    let mut out = Vec::new();
    let mut at = range.start;
    while at < range.end {
        let size = be_u32(b, at)? as usize;
        let kind: [u8; 4] = b.get(at + 4..at + 8)?.try_into().ok()?;
        if size < 8 || at + size > range.end {
            return None;
        }
        out.push((kind, at, at + size));
        at += size;
    }
    Some(out)
}

/// Reads the samples of a one-track media segment with a single `moof` (a fragment of the
/// packager); `None` when it is not one.
#[must_use]
pub fn read_fragment(b: &[u8]) -> Option<ReadFragment> {
    let top = boxes(b, 0..b.len())?;
    let (_, moof_start, moof_end) = *top.iter().find(|(k, _, _)| k == b"moof")?;
    let (_, mdat_start, mdat_end) = *top.iter().find(|(k, _, _)| k == b"mdat")?;
    let traf = boxes(b, moof_start + 8..moof_end)?
        .into_iter()
        .find(|(k, _, _)| k == b"traf")?;
    let mut base_time = None;
    let mut samples = Vec::new();
    let mut data_offset = None;
    for (kind, start, _) in boxes(b, traf.1 + 8..traf.2)? {
        let version = *b.get(start + 8)?;
        let flags = be_u32(b, start + 8)? & 0x00FF_FFFF;
        match &kind {
            b"tfdt" => {
                base_time = Some(if version == 1 {
                    be_u64(b, start + 12)?
                } else {
                    u64::from(be_u32(b, start + 12)?)
                });
            }
            b"trun" => {
                let count = be_u32(b, start + 12)? as usize;
                let mut at = start + 16;
                if flags & 0x1 != 0 {
                    data_offset = Some(be_u32(b, at)? as usize);
                    at += 4;
                }
                if flags & 0x4 != 0 {
                    at += 4;
                }
                for _ in 0..count.min(b.len()) {
                    let mut s = SampleInfo {
                        duration: 0,
                        size: 0,
                        flags: FLAGS_SYNC,
                        cts_offset: 0,
                    };
                    if flags & 0x100 != 0 {
                        s.duration = be_u32(b, at)?;
                        at += 4;
                    }
                    if flags & 0x200 != 0 {
                        s.size = be_u32(b, at)?;
                        at += 4;
                    }
                    if flags & 0x400 != 0 {
                        s.flags = be_u32(b, at)?;
                        at += 4;
                    }
                    if flags & 0x800 != 0 {
                        s.cts_offset = be_u32(b, at)? as i32;
                        at += 4;
                    }
                    samples.push(s);
                }
            }
            _ => {}
        }
    }
    let start = moof_start + data_offset.unwrap_or(mdat_start + 8 - moof_start);
    let len: usize = samples.iter().map(|s| s.size as usize).sum();
    if start < mdat_start + 8 || start + len > mdat_end {
        return None;
    }
    Some(ReadFragment {
        base_time: base_time?,
        samples,
        payload: start..start + len,
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::super::boxes::{FLAGS_NON_SYNC, media_segment};
    use super::*;

    fn audio_entry() -> SampleEntry {
        SampleEntry::Audio {
            config: super::super::audio::AudioConfig::Mpeg { oti: 0x6B },
            sample_rate: 48_000,
            channels: 2,
        }
    }

    #[test]
    fn a_fragment_reads_back() {
        let samples = [
            SampleInfo {
                duration: 3600,
                size: 3,
                flags: FLAGS_SYNC,
                cts_offset: 7200,
            },
            SampleInfo {
                duration: 3600,
                size: 2,
                flags: FLAGS_NON_SYNC,
                cts_offset: 0,
            },
        ];
        let seg = media_segment(9, 1 << 40, &samples, &[1, 2, 3, 4, 5], true);
        let read = read_fragment(&seg).unwrap();
        assert_eq!(read.base_time, 1 << 40);
        assert_eq!(read.samples, samples);
        assert_eq!(&seg[read.payload], &[1, 2, 3, 4, 5]);
    }

    #[test]
    fn progressive_moov_length_does_not_depend_on_the_base() {
        let entry = audio_entry();
        let samples = [SampleInfo {
            duration: 1152,
            size: 10,
            flags: FLAGS_SYNC,
            cts_offset: 0,
        }; 4];
        let p = ProgressiveTrack {
            track: FileTrack {
                entry: &entry,
                timescale: 48_000,
                language: Some("eng"),
            },
            samples: &samples,
            chunks: &[(0, 2), (20, 2)],
            delay: 40,
        };
        let a = progressive_moov(&[p], 0);
        let b = progressive_moov(&[p], 1 << 33);
        assert_eq!(a.len(), b.len());
        assert_ne!(a, b);
    }
}
