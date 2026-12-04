//! ISO BMFF box writing: CMAF init segments (`ftyp` + `moov` with `mvex`/`trex`) and media
//! segments (`styp` + `moof` + `mdat`), one track per file.

use super::audio::AudioConfig;
use super::av1::Av1Config;
use super::h264::AvcConfig;
use super::hevc::HevcConfig;

/// Track id used in every init and media segment (one track per file).
pub const TRACK_ID: u32 = 1;

/// `sample_flags` of a sync sample (`sample_depends_on` = 2).
pub const FLAGS_SYNC: u32 = 0x0200_0000;
/// `sample_flags` of a non-sync sample (`sample_depends_on` = 1, `is_non_sync_sample`).
pub const FLAGS_NON_SYNC: u32 = 0x0101_0000;

/// A byte buffer with nested box support.
#[derive(Debug, Default)]
pub struct BoxWriter {
    buf: Vec<u8>,
    open: Vec<usize>,
}

impl BoxWriter {
    /// An empty writer.
    pub fn new() -> Self {
        Self::default()
    }

    /// Starts a box; close it with [`Self::end`].
    pub fn begin(&mut self, kind: &[u8; 4]) {
        self.open.push(self.buf.len());
        self.buf.extend_from_slice(&[0, 0, 0, 0]);
        self.buf.extend_from_slice(kind);
    }

    /// Starts a full box with `version` and 24-bit `flags`.
    pub fn begin_full(&mut self, kind: &[u8; 4], version: u8, flags: u32) {
        self.begin(kind);
        self.u32((u32::from(version) << 24) | (flags & 0x00FF_FFFF));
    }

    /// Closes the innermost open box and writes its size.
    pub fn end(&mut self) {
        if let Some(start) = self.open.pop() {
            let size = u32::try_from(self.buf.len() - start).unwrap_or(u32::MAX);
            self.buf[start..start + 4].copy_from_slice(&size.to_be_bytes());
        }
    }

    /// Appends bytes.
    pub fn bytes(&mut self, b: &[u8]) {
        self.buf.extend_from_slice(b);
    }

    /// Appends a byte.
    pub fn u8(&mut self, v: u8) {
        self.buf.push(v);
    }

    /// Appends a big-endian u16.
    pub fn u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_be_bytes());
    }

    /// Appends a big-endian u32.
    pub fn u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_be_bytes());
    }

    /// Appends a big-endian u64.
    pub fn u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_be_bytes());
    }

    /// Appends `n` zero bytes.
    pub fn zeros(&mut self, n: usize) {
        self.buf.resize(self.buf.len() + n, 0);
    }

    /// Current length.
    pub fn len(&self) -> usize {
        self.buf.len()
    }

    /// True when nothing was written.
    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    /// Overwrites a u32 at `at` (for offsets known only later).
    pub fn patch_u32(&mut self, at: usize, v: u32) {
        if let Some(dst) = self.buf.get_mut(at..at + 4) {
            dst.copy_from_slice(&v.to_be_bytes());
        }
    }

    /// The written bytes (all boxes must be closed).
    pub fn finish(self) -> Vec<u8> {
        self.buf
    }
}

/// Decoder configuration of a track: what goes into the sample entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SampleEntry {
    /// H.264 (`avc1` + `avcC`).
    Avc(AvcConfig),
    /// HEVC (`hvc1` + `hvcC`).
    Hevc(HevcConfig),
    /// AV1 (`av01` + `av1C`).
    Av1(Av1Config),
    /// Audio.
    Audio {
        /// Codec configuration.
        config: AudioConfig,
        /// Sampling rate.
        sample_rate: u32,
        /// Channels.
        channels: u16,
    },
}

impl SampleEntry {
    /// The codecs string.
    pub fn codecs(&self) -> String {
        match self {
            Self::Avc(c) => c.codecs(),
            Self::Hevc(c) => c.codecs(),
            Self::Av1(c) => c.codecs(),
            Self::Audio { config, .. } => config.codecs(),
        }
    }

    /// True for video.
    pub fn is_video(&self) -> bool {
        !matches!(self, Self::Audio { .. })
    }

    /// Picture size, for video.
    pub fn dimensions(&self) -> Option<(u32, u32)> {
        match self {
            Self::Avc(c) => Some((c.info.width, c.info.height)),
            Self::Hevc(c) => Some((c.info.width, c.info.height)),
            Self::Av1(c) => Some(c.dimensions()),
            Self::Audio { .. } => None,
        }
    }

    /// Sample aspect ratio, for video.
    pub fn sar(&self) -> Option<(u16, u16)> {
        match self {
            Self::Avc(c) => Some(c.info.sar),
            Self::Hevc(_) | Self::Av1(_) => Some((1, 1)),
            Self::Audio { .. } => None,
        }
    }
}

pub(super) fn language_code(lang: Option<&str>) -> u16 {
    let code = lang
        .filter(|l| l.len() == 3 && l.bytes().all(|b| b.is_ascii_lowercase()))
        .unwrap_or("und");
    code.bytes()
        .fold(0u16, |acc, b| (acc << 5) | u16::from(b - 0x60))
}

pub(super) const MATRIX: [u32; 9] = [0x0001_0000, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000];

/// Writes the init segment of one track.
pub fn init_segment(entry: &SampleEntry, timescale: u32, language: Option<&str>) -> Vec<u8> {
    init_segment_protected(entry, timescale, language, None)
}

/// [`init_segment`] of an encrypted track (AD-67) when `protection` is set: the sample
/// entry becomes `encv`/`enca` with a `sinf` (`frma`, `schm`, `schi`/`tenc`) and the `pssh`
/// boxes of the protection go at the end of the `moov`.
pub fn init_segment_protected(
    entry: &SampleEntry,
    timescale: u32,
    language: Option<&str>,
    protection: Option<&InitProtection>,
) -> Vec<u8> {
    let mut w = BoxWriter::new();
    w.begin(b"ftyp");
    w.bytes(b"iso6");
    w.u32(0);
    for brand in [b"iso6", b"cmfc", b"dash", b"mp41"] {
        w.bytes(brand);
    }
    w.end();

    w.begin(b"moov");
    w.begin_full(b"mvhd", 0, 0);
    w.u32(0); // creation_time
    w.u32(0); // modification_time
    w.u32(1000); // timescale
    w.u32(0); // duration
    w.u32(0x0001_0000); // rate
    w.u16(0x0100); // volume
    w.zeros(10);
    for m in MATRIX {
        w.u32(m);
    }
    w.zeros(24);
    w.u32(TRACK_ID + 1); // next_track_ID
    w.end();

    w.begin(b"trak");
    w.begin_full(b"tkhd", 0, 0x3);
    w.u32(0);
    w.u32(0);
    w.u32(TRACK_ID);
    w.u32(0);
    w.u32(0); // duration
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

    w.begin(b"mdia");
    w.begin_full(b"mdhd", 0, 0);
    w.u32(0);
    w.u32(0);
    w.u32(timescale);
    w.u32(0);
    w.u16(language_code(language));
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
    let entry_start = w.len();
    sample_entry(&mut w, entry);
    if let Some(p) = protection {
        protect_entry(&mut w, entry_start, entry.is_video(), p);
    }
    w.end();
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
    w.u32(1); // default_sample_description_index
    w.u32(0);
    w.u32(0);
    w.u32(0);
    w.end();
    w.end();
    if let Some(p) = protection {
        w.bytes(&p.pssh);
    }
    w.end(); // moov
    w.finish()
}

fn visual_entry_header(w: &mut BoxWriter, width: u32, height: u32) {
    w.zeros(6);
    w.u16(1); // data_reference_index
    w.zeros(16);
    w.u16(width.min(0xFFFF) as u16);
    w.u16(height.min(0xFFFF) as u16);
    w.u32(0x0048_0000);
    w.u32(0x0048_0000);
    w.u32(0);
    w.u16(1); // frame_count
    w.zeros(32); // compressorname
    w.u16(0x0018);
    w.u16(0xFFFF);
}

fn pasp(w: &mut BoxWriter, sar: (u16, u16)) {
    if sar != (1, 1) && sar.0 > 0 && sar.1 > 0 {
        w.begin(b"pasp");
        w.u32(u32::from(sar.0));
        w.u32(u32::from(sar.1));
        w.end();
    }
}

fn descriptor(w: &mut BoxWriter, tag: u8, body: &[u8]) {
    w.u8(tag);
    // Four-byte size form, as most muxers write it.
    let len = body.len().min(0x0FFF_FFFF);
    w.bytes(&[
        0x80 | ((len >> 21) & 0x7F) as u8,
        0x80 | ((len >> 14) & 0x7F) as u8,
        0x80 | ((len >> 7) & 0x7F) as u8,
        (len & 0x7F) as u8,
    ]);
    w.bytes(body);
}

fn esds(w: &mut BoxWriter, oti: u8, dsi: Option<&[u8]>) {
    let mut dcd = vec![oti, (0x05 << 2) | 1, 0, 0, 0];
    dcd.extend_from_slice(&0u32.to_be_bytes()); // maxBitrate
    dcd.extend_from_slice(&0u32.to_be_bytes()); // avgBitrate
    if let Some(dsi) = dsi {
        let mut inner = BoxWriter::new();
        descriptor(&mut inner, 0x05, dsi);
        dcd.extend_from_slice(&inner.finish());
    }
    let mut es = BoxWriter::new();
    es.u16(0); // ES_ID
    es.u8(0); // flags
    descriptor(&mut es, 0x04, &dcd);
    descriptor(&mut es, 0x06, &[0x02]);
    let es = es.finish();
    w.begin_full(b"esds", 0, 0);
    descriptor(w, 0x03, &es);
    w.end();
}

pub(super) fn sample_entry(w: &mut BoxWriter, entry: &SampleEntry) {
    match entry {
        SampleEntry::Avc(c) => {
            w.begin(b"avc1");
            visual_entry_header(w, c.info.width, c.info.height);
            w.begin(b"avcC");
            w.bytes(&c.avcc());
            w.end();
            pasp(w, c.info.sar);
            w.end();
        }
        SampleEntry::Hevc(c) => {
            w.begin(b"hvc1");
            visual_entry_header(w, c.info.width, c.info.height);
            w.begin(b"hvcC");
            w.bytes(&c.hvcc());
            w.end();
            w.end();
        }
        SampleEntry::Av1(c) => {
            let (width, height) = c.dimensions();
            w.begin(b"av01");
            visual_entry_header(w, width, height);
            w.begin(b"av1C");
            w.bytes(&c.av1c());
            w.end();
            w.end();
        }
        SampleEntry::Audio {
            config,
            sample_rate,
            channels,
        } => {
            let kind = match config {
                AudioConfig::Ac3 { .. } => b"ac-3",
                AudioConfig::Eac3 { .. } => b"ec-3",
                AudioConfig::Opus { .. } => b"Opus",
                _ => b"mp4a",
            };
            w.begin(kind);
            w.zeros(6);
            w.u16(1);
            w.zeros(8);
            w.u16(*channels);
            w.u16(16);
            w.u16(0);
            w.u16(0);
            w.u32((*sample_rate).min(0xFFFF) << 16);
            match config {
                AudioConfig::Aac { asc, .. } => esds(w, 0x40, Some(asc)),
                AudioConfig::Mpeg { oti } => esds(w, *oti, None),
                AudioConfig::Ac3 { dac3 } => {
                    w.begin(b"dac3");
                    w.bytes(dac3);
                    w.end();
                }
                AudioConfig::Eac3 { dec3 } => {
                    w.begin(b"dec3");
                    w.bytes(dec3);
                    w.end();
                }
                AudioConfig::Opus { dops } => {
                    w.begin(b"dOps");
                    w.bytes(dops);
                    w.end();
                }
            }
            w.end();
        }
    }
}

/// One sample of a fragment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SampleInfo {
    /// Duration in track timescale units.
    pub duration: u32,
    /// Size in bytes.
    pub size: u32,
    /// `sample_flags`.
    pub flags: u32,
    /// Composition time offset (presentation minus decode time).
    pub cts_offset: i32,
}

/// Writes a media segment: `styp`, `moof` (`mfhd`, `traf` with `tfhd`, `tfdt`, `trun`) and
/// `mdat` holding `data` (the samples, back to back).
pub fn media_segment(
    sequence: u32,
    base_decode_time: u64,
    samples: &[SampleInfo],
    data: &[u8],
    video: bool,
) -> Vec<u8> {
    chunk(true, sequence, base_decode_time, samples, &[data], video)
}

/// Writes a CMAF chunk: `moof` + `mdat` (with `styp` in front when `styp` is set: the first
/// chunk of a segment), the `mdat` holding the `data` slices back to back. The sample data
/// is copied once, straight into the output. A segment of several chunks is the chunks one
/// after the other; [`media_segment`] is the one-chunk case.
pub fn chunk(
    styp: bool,
    sequence: u32,
    base_decode_time: u64,
    samples: &[SampleInfo],
    data: &[&[u8]],
    video: bool,
) -> Vec<u8> {
    chunk_protected(styp, sequence, base_decode_time, samples, data, video, None)
}

/// [`chunk`] of encrypted samples (AD-67) when `protection` is set: the `pssh` boxes of the
/// protection follow `mfhd`, and the `traf` gets `saiz`, `saio` and `senc` (plus a `seig`
/// sample group, `sbgp` + `sgpd`, when the protection names the key of the fragment).
pub fn chunk_protected(
    styp: bool,
    sequence: u32,
    base_decode_time: u64,
    samples: &[SampleInfo],
    data: &[&[u8]],
    video: bool,
    protection: Option<&FragmentProtection>,
) -> Vec<u8> {
    chunk_of_track(
        TRACK_ID,
        styp,
        sequence,
        base_decode_time,
        samples,
        data,
        video,
        protection,
    )
}

/// [`chunk_protected`] for track `track_id` (files with several tracks).
#[allow(clippy::too_many_arguments)]
pub(super) fn chunk_of_track(
    track_id: u32,
    styp: bool,
    sequence: u32,
    base_decode_time: u64,
    samples: &[SampleInfo],
    data: &[&[u8]],
    video: bool,
    protection: Option<&FragmentProtection>,
) -> Vec<u8> {
    let data_len: usize = data.iter().map(|d| d.len()).sum();
    let mut w = BoxWriter {
        buf: Vec::with_capacity(data_len + 128 + samples.len() * 16),
        open: Vec::new(),
    };
    if styp {
        w.begin(b"styp");
        w.bytes(b"msdh");
        w.u32(0);
        for brand in [b"msdh", b"cmfs", b"iso6"] {
            w.bytes(brand);
        }
        w.end();
    }
    let moof_start = w.len();
    w.begin(b"moof");
    w.begin_full(b"mfhd", 0, 0);
    w.u32(sequence);
    w.end();
    if let Some(p) = protection {
        w.bytes(&p.pssh);
    }
    w.begin(b"traf");
    // default-base-is-moof
    w.begin_full(b"tfhd", 0, 0x02_0000);
    w.u32(track_id);
    w.end();
    w.begin_full(b"tfdt", 1, 0);
    w.u64(base_decode_time);
    w.end();
    // data-offset, sample-duration, sample-size, sample-flags (+ cts offsets for video)
    let flags = 0x1 | 0x100 | 0x200 | 0x400 | if video { 0x800 } else { 0 };
    w.begin_full(b"trun", 0, flags);
    w.u32(u32::try_from(samples.len()).unwrap_or(u32::MAX));
    let data_offset_at = w.len();
    w.u32(0);
    for s in samples {
        w.u32(s.duration);
        w.u32(s.size);
        w.u32(s.flags);
        if video {
            w.u32(s.cts_offset.max(0) as u32);
        }
    }
    w.end(); // trun
    let saio = protection.and_then(|p| sample_encryption(&mut w, p, samples.len()));
    w.end(); // traf
    w.end(); // moof
    let moof_len = w.len() - moof_start;
    if let Some((saio_at, senc_data)) = saio {
        // `saio` offsets are relative to the base data offset: the moof (default-base-is-moof).
        w.patch_u32(
            saio_at,
            u32::try_from(senc_data - moof_start).unwrap_or(u32::MAX),
        );
    }
    w.patch_u32(
        data_offset_at,
        u32::try_from(moof_len + 8).unwrap_or(u32::MAX),
    );
    let mdat_len = u32::try_from(data_len + 8).unwrap_or(u32::MAX);
    w.u32(mdat_len);
    w.bytes(b"mdat");
    for d in data {
        w.bytes(d);
    }
    w.finish()
}

/// One subsample of an encrypted sample: `clear` bytes in the clear, then `protected`
/// encrypted bytes (ISO/IEC 23001-7, `senc`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Subsample {
    /// `BytesOfClearData`.
    pub clear: u16,
    /// `BytesOfProtectedData`.
    pub protected: u32,
}

/// The auxiliary information of one encrypted sample: its IV (empty with a constant IV)
/// and its subsamples (empty for full-sample encryption).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SampleAux {
    /// The per-sample IV (8 bytes for `cenc`, empty for `cbcs`).
    pub iv: Vec<u8>,
    /// The subsamples (video); empty when the whole sample is encrypted (audio).
    pub subsamples: Vec<Subsample>,
}

impl SampleAux {
    /// Size of the entry in `senc` (what `saiz` lists).
    pub fn size(&self, with_subsamples: bool) -> usize {
        self.iv.len()
            + if with_subsamples {
                2 + 6 * self.subsamples.len()
            } else {
                0
            }
    }
}

/// The key of a fragment as a `seig` sample group entry (key rotation, AD-67).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeigEntry {
    /// `crypt_byte_block` and `skip_byte_block` (`cbcs` video: 1 and 9; else 0 and 0).
    pub pattern: (u8, u8),
    /// `Per_Sample_IV_Size` (8 for `cenc`, 0 with a constant IV).
    pub iv_size: u8,
    /// The key id.
    pub kid: [u8; 16],
    /// The constant IV (when `iv_size` is 0).
    pub constant_iv: Option<[u8; 16]>,
}

impl SeigEntry {
    fn write(&self, w: &mut BoxWriter) {
        w.u8(0); // reserved
        w.u8((self.pattern.0 << 4) | (self.pattern.1 & 0x0F));
        w.u8(1); // isProtected
        w.u8(self.iv_size);
        w.bytes(&self.kid);
        if self.iv_size == 0
            && let Some(iv) = &self.constant_iv
        {
            w.u8(16);
            w.bytes(iv);
        }
    }
}

/// What makes a fragment an encrypted one (AD-67).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FragmentProtection {
    /// One entry per sample, in order.
    pub aux: Vec<SampleAux>,
    /// The samples have subsamples (`senc` flag 2): video.
    pub subsamples: bool,
    /// The key of the fragment as a sample group (key rotation), if any.
    pub seig: Option<SeigEntry>,
    /// Whole `pssh` boxes for the `moof` (key rotation), possibly empty.
    pub pssh: Vec<u8>,
}

/// What makes an init segment one of an encrypted track (AD-67).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitProtection {
    /// `schm` scheme type (`cenc` or `cbcs`).
    pub scheme: [u8; 4],
    /// The default key id (`tenc`).
    pub kid: [u8; 16],
    /// `default_Per_Sample_IV_Size` (8 for `cenc`, 0 with a constant IV).
    pub iv_size: u8,
    /// `default_crypt_byte_block` and `default_skip_byte_block`; present means a version 1
    /// `tenc` (which `cbcs` uses).
    pub pattern: Option<(u8, u8)>,
    /// `default_constant_IV` (when `iv_size` is 0).
    pub constant_iv: Option<[u8; 16]>,
    /// Whole `pssh` boxes for the `moov`.
    pub pssh: Vec<u8>,
}

/// Writes a `pssh` box: version 1 with the key ids when `kids` is not empty (the W3C common
/// format), else version 0.
pub fn pssh_box(system_id: &[u8; 16], kids: &[[u8; 16]], data: &[u8]) -> Vec<u8> {
    let mut w = BoxWriter::new();
    w.begin_full(b"pssh", u8::from(!kids.is_empty()), 0);
    w.bytes(system_id);
    if !kids.is_empty() {
        w.u32(u32::try_from(kids.len()).unwrap_or(u32::MAX));
        for kid in kids {
            w.bytes(kid);
        }
    }
    w.u32(u32::try_from(data.len()).unwrap_or(u32::MAX));
    w.bytes(data);
    w.end();
    w.finish()
}

/// A parsed `pssh` box (ISO/IEC 23001-7 8.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedPssh {
    /// The DRM system id.
    pub system_id: [u8; 16],
    /// The key ids of a version 1 box (empty for version 0).
    pub kids: Vec<[u8; 16]>,
    /// The system-specific data.
    pub data: Vec<u8>,
}

/// Parses one `pssh` box (the whole box, header included); `None` when it is not a
/// well-formed version 0 or 1 `pssh` box that fills `b` exactly.
#[must_use]
pub fn parse_pssh(b: &[u8]) -> Option<ParsedPssh> {
    fn u32_at(b: &[u8], at: usize) -> Option<u32> {
        Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
    }
    let size = u32_at(b, 0)? as usize;
    if size != b.len() || b.get(4..8)? != b"pssh" {
        return None;
    }
    let version = *b.get(8)?;
    if version > 1 {
        return None;
    }
    let system_id: [u8; 16] = b.get(12..28)?.try_into().ok()?;
    let mut at = 28;
    let mut kids = Vec::new();
    if version == 1 {
        let n = u32_at(b, at)? as usize;
        at += 4;
        if n > (b.len() - at) / 16 {
            return None;
        }
        for _ in 0..n {
            kids.push(b.get(at..at + 16)?.try_into().ok()?);
            at += 16;
        }
    }
    let len = u32_at(b, at)? as usize;
    at += 4;
    let data = b.get(at..at.checked_add(len)?)?.to_vec();
    if at + len != b.len() {
        return None;
    }
    Some(ParsedPssh {
        system_id,
        kids,
        data,
    })
}

/// Turns the sample entry that starts at `start` (the last box written) into an `encv` or
/// `enca` entry with a `sinf` that names the original type.
fn protect_entry(w: &mut BoxWriter, start: usize, video: bool, p: &InitProtection) {
    let mut original = [0u8; 4];
    original.copy_from_slice(&w.buf[start + 4..start + 8]);
    w.buf[start + 4..start + 8].copy_from_slice(if video { b"encv" } else { b"enca" });
    // Reopen the entry: `end` below writes its new size.
    w.open.push(start);
    w.begin(b"sinf");
    w.begin(b"frma");
    w.bytes(&original);
    w.end();
    w.begin_full(b"schm", 0, 0);
    w.bytes(&p.scheme);
    w.u32(0x0001_0000);
    w.end();
    w.begin(b"schi");
    w.begin_full(b"tenc", u8::from(p.pattern.is_some()), 0);
    w.u8(0); // reserved
    match p.pattern {
        Some((crypt, skip)) => w.u8((crypt << 4) | (skip & 0x0F)),
        None => w.u8(0),
    }
    w.u8(1); // default_isProtected
    w.u8(p.iv_size);
    w.bytes(&p.kid);
    if p.iv_size == 0
        && let Some(iv) = &p.constant_iv
    {
        w.u8(16);
        w.bytes(iv);
    }
    w.end(); // tenc
    w.end(); // schi
    w.end(); // sinf
    w.end(); // the sample entry
}

/// Writes the sample encryption boxes of a `traf` (`sbgp` + `sgpd` with a `seig` entry,
/// `saiz`, `saio`, `senc`). Returns where the `saio` offset goes and where the first
/// sample's entry in `senc` starts (both positions in the writer); `None` when the samples
/// have no auxiliary information (then only the sample group is written).
fn sample_encryption(
    w: &mut BoxWriter,
    p: &FragmentProtection,
    count: usize,
) -> Option<(usize, usize)> {
    let count32 = u32::try_from(count).unwrap_or(u32::MAX);
    if let Some(seig) = &p.seig {
        w.begin_full(b"sbgp", 0, 0);
        w.bytes(b"seig");
        w.u32(1);
        w.u32(count32);
        // The first entry of the `sgpd` of this fragment (a fragment-local index).
        w.u32(0x0001_0001);
        w.end();
        let mut entry = BoxWriter::new();
        seig.write(&mut entry);
        let entry = entry.finish();
        w.begin_full(b"sgpd", 1, 0);
        w.bytes(b"seig");
        w.u32(u32::try_from(entry.len()).unwrap_or(0));
        w.u32(1);
        w.bytes(&entry);
        w.end();
    }
    let sizes: Vec<usize> = p.aux.iter().map(|a| a.size(p.subsamples)).collect();
    if p.seig.is_none() && sizes.iter().all(|s| *s == 0) {
        // Full-sample encryption with a constant IV (`cbcs` audio): there is no auxiliary
        // information, so no `saiz`, `saio` or `senc` (the `tenc` defaults apply). With a
        // `seig` group they stay: Chromium then takes samples without `senc` for clear ones.
        return None;
    }
    let uniform = sizes
        .first()
        .copied()
        .filter(|f| sizes.iter().all(|s| s == f));
    w.begin_full(b"saiz", 0, 0);
    match uniform {
        Some(size) if size > 0 => {
            w.u8(u8::try_from(size).unwrap_or(u8::MAX));
            w.u32(count32);
        }
        _ => {
            w.u8(0);
            w.u32(count32);
            for s in &sizes {
                w.u8(u8::try_from(*s).unwrap_or(u8::MAX));
            }
        }
    }
    w.end();
    w.begin_full(b"saio", 0, 0);
    w.u32(1);
    let saio_at = w.len();
    w.u32(0);
    w.end();
    w.begin_full(b"senc", 0, if p.subsamples { 0x2 } else { 0 });
    w.u32(count32);
    let senc_data = w.len();
    for a in &p.aux {
        w.bytes(&a.iv);
        if p.subsamples {
            w.u16(u16::try_from(a.subsamples.len()).unwrap_or(u16::MAX));
            for s in &a.subsamples {
                w.u16(s.clear);
                w.u32(s.protected);
            }
        }
    }
    w.end();
    Some((saio_at, senc_data))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_is_packed_iso639() {
        // "und" = 0x55C4, "eng" = 0x15C7.
        assert_eq!(language_code(None), 0x55C4);
        assert_eq!(language_code(Some("eng")), 0x15C7);
        assert_eq!(language_code(Some("EN")), 0x55C4);
    }

    #[test]
    fn media_segment_offsets_point_at_the_data() {
        let samples = [
            SampleInfo {
                duration: 1024,
                size: 3,
                flags: FLAGS_SYNC,
                cts_offset: 0,
            },
            SampleInfo {
                duration: 1024,
                size: 2,
                flags: FLAGS_SYNC,
                cts_offset: 0,
            },
        ];
        let seg = media_segment(7, 48000, &samples, &[1, 2, 3, 4, 5], false);
        let styp = u32::from_be_bytes(seg[0..4].try_into().unwrap()) as usize;
        let moof = u32::from_be_bytes(seg[styp..styp + 4].try_into().unwrap()) as usize;
        assert_eq!(&seg[styp + 4..styp + 8], b"moof");
        assert_eq!(&seg[styp + moof + 4..styp + moof + 8], b"mdat");
        assert_eq!(&seg[styp + moof + 8..], &[1, 2, 3, 4, 5]);
        // trun data_offset is relative to the moof start.
        let trun = seg.windows(4).position(|w| w == b"trun").unwrap();
        let off = u32::from_be_bytes(seg[trun + 12..trun + 16].try_into().unwrap()) as usize;
        assert_eq!(off, moof + 8);
        // The same samples as a chunk from two slices: the same bytes.
        assert_eq!(
            chunk(true, 7, 48000, &samples, &[&[1, 2], &[3, 4, 5]], false),
            seg
        );
        // Without `styp` it is the moof and mdat alone.
        assert_eq!(
            chunk(false, 7, 48000, &samples, &[&[1, 2, 3, 4, 5]], false),
            seg[styp..]
        );
    }
}
