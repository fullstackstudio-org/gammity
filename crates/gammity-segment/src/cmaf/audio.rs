//! Audio frame parsing: AAC in ADTS, AC-3, E-AC-3, Opus and MPEG-1/2 audio (layer I-III).
//!
//! The PES payload of an audio stream is a sequence of frames, each with a sync word and a
//! header that gives its length. [`parse_frame`] reads one frame at the start of a buffer;
//! the caller skips a byte when it reports [`Parsed::Invalid`] (resynchronisation) and keeps
//! the rest for the next PES when it reports [`Parsed::Incomplete`].

use super::nal::BitReader;

/// The audio codecs the remuxer handles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AudioCodec {
    /// AAC with ADTS headers.
    Aac,
    /// AC-3.
    Ac3,
    /// E-AC-3.
    Eac3,
    /// Opus in MPEG-TS access units (with the control header of the "Opus in MPEG-TS" mapping).
    Opus,
    /// MPEG-1/2 audio layer I, II or III.
    Mpeg,
}

/// The decoder configuration of an audio track.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioConfig {
    /// AAC.
    Aac {
        /// `AudioSpecificConfig` (two bytes).
        asc: [u8; 2],
        /// Audio object type (2 = AAC LC).
        object_type: u8,
    },
    /// AC-3.
    Ac3 {
        /// Body of the `dac3` box.
        dac3: [u8; 3],
    },
    /// E-AC-3.
    Eac3 {
        /// Body of the `dec3` box.
        dec3: [u8; 5],
    },
    /// Opus (mono or stereo: channel mapping family 0).
    Opus {
        /// Body of the `dOps` box.
        dops: [u8; 11],
    },
    /// MPEG audio.
    Mpeg {
        /// `objectTypeIndication` in the `esds`: 0x6B (MPEG-1) or 0x69 (MPEG-2 half rate).
        oti: u8,
    },
}

/// One frame and the track parameters its header gives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioFrame {
    /// Bytes of the whole frame (header included).
    pub len: usize,
    /// Bytes of header to strip before the frame goes into the MP4 sample (ADTS only).
    pub strip: usize,
    /// Audio samples (per channel) in the frame.
    pub samples: u32,
    /// Sampling rate in Hz.
    pub sample_rate: u32,
    /// Channels (LFE included).
    pub channels: u16,
    /// Bit rate in bits per second, if the header gives it.
    pub bitrate: u32,
    /// The configuration this frame implies.
    pub config: AudioConfig,
    /// An E-AC-3 dependent substream frame (belongs to the preceding independent frame).
    pub dependent: bool,
}

/// Result of [`parse_frame`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Parsed {
    /// A complete frame starts at the beginning of the buffer.
    Frame(AudioFrame),
    /// The buffer may start a frame but holds too few bytes.
    Incomplete,
    /// No valid frame header at the beginning of the buffer.
    Invalid,
}

const AAC_RATES: [u32; 13] = [
    96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350,
];

/// Parses the frame at the start of `data`.
pub fn parse_frame(codec: AudioCodec, data: &[u8]) -> Parsed {
    match codec {
        AudioCodec::Aac => adts(data),
        AudioCodec::Ac3 | AudioCodec::Eac3 => ac3_family(data),
        AudioCodec::Opus => opus(data),
        AudioCodec::Mpeg => mpeg(data),
    }
}

fn need(data: &[u8], n: usize) -> Option<&[u8]> {
    data.get(..n)
}

fn adts(data: &[u8]) -> Parsed {
    let Some(h) = need(data, 7) else {
        return if data.first().is_none_or(|b| *b == 0xFF) {
            Parsed::Incomplete
        } else {
            Parsed::Invalid
        };
    };
    if h[0] != 0xFF || h[1] & 0xF6 != 0xF0 {
        return Parsed::Invalid;
    }
    let protection_absent = h[1] & 1 == 1;
    let profile = h[2] >> 6;
    let sfi = (h[2] >> 2) & 0x0F;
    let channel_config = ((h[2] & 1) << 2) | (h[3] >> 6);
    let len = (usize::from(h[3] & 3) << 11) | (usize::from(h[4]) << 3) | usize::from(h[5] >> 5);
    let blocks = u32::from(h[6] & 3) + 1;
    let strip = if protection_absent { 7 } else { 9 };
    let Some(&sample_rate) = AAC_RATES.get(usize::from(sfi)) else {
        return Parsed::Invalid;
    };
    if len <= strip || profile == 3 {
        return Parsed::Invalid;
    }
    if data.len() < len {
        return Parsed::Incomplete;
    }
    let object_type = profile + 1;
    let asc =
        ((u16::from(object_type) << 11) | (u16::from(sfi) << 7) | (u16::from(channel_config) << 3))
            .to_be_bytes();
    let channels = match channel_config {
        0 => 2,
        7 => 8,
        c => u16::from(c),
    };
    let samples = 1024 * blocks;
    Parsed::Frame(AudioFrame {
        len,
        strip,
        samples,
        sample_rate,
        channels,
        bitrate: (len as u64 * 8 * u64::from(sample_rate) / u64::from(samples)) as u32,
        config: AudioConfig::Aac { asc, object_type },
        dependent: false,
    })
}

/// Opus is always decoded at 48 kHz; the packager's sample clock is 48 kHz too.
const OPUS_RATE: u32 = 48_000;
/// Samples a decoder drops at the start of an Opus stream when nothing says otherwise: the
/// 6.5 ms of look-ahead of libopus at 48 kHz.
const OPUS_PRE_SKIP: u16 = 312;
/// Longest Opus packet: 120 ms at 48 kHz.
const OPUS_MAX_SAMPLES: u32 = 5760;

/// Samples per frame (at 48 kHz) of the Opus configuration in the TOC byte.
fn opus_frame_samples(toc: u8) -> u32 {
    match toc >> 3 {
        // SILK-only, narrow, medium and wide band: 10, 20, 40 and 60 ms.
        c @ 0..=11 => [480, 960, 1920, 2880][usize::from(c % 4)],
        // Hybrid: 10 and 20 ms.
        c @ 12..=15 => [480, 960][usize::from(c % 2)],
        // CELT-only: 2.5, 5, 10 and 20 ms.
        c => [120, 240, 480, 960][usize::from(c % 4)],
    }
}

/// One Opus access unit in MPEG-TS: a control header (an 11-bit prefix `0x3FF`, trim and
/// extension flags, the size of the packet in 0xFF-extended bytes, and the optional trim and
/// extension fields) followed by one Opus packet. The sample duration comes from the TOC byte
/// of the packet and the channel count from its stereo bit.
fn opus(data: &[u8]) -> Parsed {
    let Some(&[b0, b1]) = data.get(..2).map(<&[u8; 2]>::try_from).and_then(Result::ok) else {
        return if data.first().is_none_or(|b| *b == 0x7F) {
            Parsed::Incomplete
        } else {
            Parsed::Invalid
        };
    };
    if b0 != 0x7F || b1 & 0xE0 != 0xE0 {
        return Parsed::Invalid;
    }
    let (start_trim, end_trim, extension) = (b1 & 0x10 != 0, b1 & 0x08 != 0, b1 & 0x04 != 0);
    let mut pos = 2;
    let mut size = 0usize;
    loop {
        let Some(&b) = data.get(pos) else {
            return Parsed::Incomplete;
        };
        pos += 1;
        size += usize::from(b);
        if b != 0xFF {
            break;
        }
        if size > 1 << 16 {
            return Parsed::Invalid;
        }
    }
    pos += 2 * usize::from(start_trim) + 2 * usize::from(end_trim);
    if extension {
        let Some(&len) = data.get(pos) else {
            return Parsed::Incomplete;
        };
        pos += 1 + usize::from(len);
    }
    if size == 0 {
        return Parsed::Invalid;
    }
    let len = pos + size;
    let Some(packet) = data.get(pos..len) else {
        return Parsed::Incomplete;
    };
    let toc = packet[0];
    let frames = match toc & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => match packet.get(1) {
            Some(b) => u32::from(b & 0x3F),
            None => return Parsed::Invalid,
        },
    };
    let samples = opus_frame_samples(toc) * frames;
    if frames == 0 || samples > OPUS_MAX_SAMPLES {
        return Parsed::Invalid;
    }
    let channels: u8 = if toc & 4 != 0 { 2 } else { 1 };
    let [pre0, pre1] = OPUS_PRE_SKIP.to_be_bytes();
    let [r0, r1, r2, r3] = OPUS_RATE.to_be_bytes();
    Parsed::Frame(AudioFrame {
        len,
        strip: pos,
        samples,
        sample_rate: OPUS_RATE,
        channels: u16::from(channels),
        bitrate: 0,
        // Version 0, channels, pre-skip, input rate, output gain 0, mapping family 0.
        config: AudioConfig::Opus {
            dops: [0, channels, pre0, pre1, r0, r1, r2, r3, 0, 0, 0],
        },
        dependent: false,
    })
}

const AC3_BITRATES: [u32; 19] = [
    32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 448, 512, 576, 640,
];
const AC3_CHANNELS: [u16; 8] = [2, 1, 2, 3, 3, 4, 4, 5];

fn ac3_family(data: &[u8]) -> Parsed {
    let Some(h) = need(data, 8) else {
        return match data {
            [] | [0x0B] | [0x0B, 0x77, ..] => Parsed::Incomplete,
            _ => Parsed::Invalid,
        };
    };
    if h[0] != 0x0B || h[1] != 0x77 {
        return Parsed::Invalid;
    }
    let bsid = h[5] >> 3;
    if bsid <= 10 {
        ac3(data, h)
    } else if bsid <= 16 {
        eac3(data, h)
    } else {
        Parsed::Invalid
    }
}

fn ac3(data: &[u8], h: &[u8]) -> Parsed {
    let fscod = h[4] >> 6;
    let frmsizecod = h[4] & 0x3F;
    let Some(&kbps) = AC3_BITRATES.get(usize::from(frmsizecod >> 1)) else {
        return Parsed::Invalid;
    };
    let (sample_rate, words) = match fscod {
        0 => (48000, kbps * 2),
        1 => (
            44100,
            kbps * 1536 * 1000 / (44100 * 16) + u32::from(frmsizecod & 1),
        ),
        2 => (32000, kbps * 3),
        _ => return Parsed::Invalid,
    };
    let len = words as usize * 2;
    if data.len() < len {
        return Parsed::Incomplete;
    }
    let bsid = h[5] >> 3;
    let bsmod = h[5] & 7;
    let mut r = BitReader::new(&h[6..]);
    let Some(acmod) = r.bits(3).map(|v| v as u8) else {
        return Parsed::Invalid;
    };
    if acmod & 1 == 1 && acmod != 1 {
        r.bits(2);
    }
    if acmod & 4 != 0 {
        r.bits(2);
    }
    if acmod == 2 {
        r.bits(2);
    }
    let lfeon = r.bit().unwrap_or(false);
    let bit_rate_code = frmsizecod >> 1;
    // fscod(2) bsid(5) bsmod(3) acmod(3) lfeon(1) bit_rate_code(5) reserved(5)
    let bits: u32 = (u32::from(fscod) << 22)
        | (u32::from(bsid) << 17)
        | (u32::from(bsmod) << 14)
        | (u32::from(acmod) << 11)
        | (u32::from(lfeon) << 10)
        | (u32::from(bit_rate_code) << 5);
    let b = bits.to_be_bytes();
    Parsed::Frame(AudioFrame {
        len,
        strip: 0,
        samples: 1536,
        sample_rate,
        channels: AC3_CHANNELS[usize::from(acmod)] + u16::from(lfeon),
        bitrate: kbps * 1000,
        config: AudioConfig::Ac3 {
            dac3: [b[1], b[2], b[3]],
        },
        dependent: false,
    })
}

fn eac3(data: &[u8], h: &[u8]) -> Parsed {
    let mut r = BitReader::new(&h[2..]);
    let (Some(strmtyp), Some(_substream), Some(frmsiz), Some(fscod)) =
        (r.bits(2), r.bits(3), r.bits(11), r.bits(2))
    else {
        return Parsed::Invalid;
    };
    let (sample_rate, blocks) = if fscod == 3 {
        let Some(fscod2) = r.bits(2) else {
            return Parsed::Invalid;
        };
        let rate = match fscod2 {
            0 => 24000,
            1 => 22050,
            2 => 16000,
            _ => return Parsed::Invalid,
        };
        (rate, 6)
    } else {
        let Some(numblkscod) = r.bits(2) else {
            return Parsed::Invalid;
        };
        (
            [48000, 44100, 32000][fscod as usize],
            [1, 2, 3, 6][numblkscod as usize],
        )
    };
    let (Some(acmod), Some(lfeon), Some(bsid)) = (r.bits(3), r.bit(), r.bits(5)) else {
        return Parsed::Invalid;
    };
    let len = (frmsiz as usize + 1) * 2;
    if strmtyp == 3 || len < 8 {
        return Parsed::Invalid;
    }
    if data.len() < len {
        return Parsed::Incomplete;
    }
    let samples = blocks * 256;
    let bitrate = (len as u64 * 8 * u64::from(sample_rate) / u64::from(samples)) as u32;
    let data_rate = (bitrate / 1000).min(0x1FFF);
    // data_rate(13) num_ind_sub(3) | fscod(2) bsid(5) reserved(1) asvc(1) bsmod(3) acmod(3)
    // lfeon(1) reserved(3) num_dep_sub(4) reserved(1)
    let first = (data_rate << 3) as u16;
    let sub: u32 = ((fscod.min(3)) << 22) | (bsid << 17) | (acmod << 9) | (u32::from(lfeon) << 8);
    let f = first.to_be_bytes();
    let s = sub.to_be_bytes();
    Parsed::Frame(AudioFrame {
        len,
        strip: 0,
        samples,
        sample_rate,
        channels: AC3_CHANNELS[acmod as usize & 7] + u16::from(lfeon),
        bitrate,
        config: AudioConfig::Eac3 {
            dec3: [f[0], f[1], s[1], s[2], s[3]],
        },
        dependent: strmtyp == 1,
    })
}

const MPEG_BITRATES: [[u32; 15]; 5] = [
    // MPEG-1 layer I, II, III
    [
        0, 32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448,
    ],
    [
        0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384,
    ],
    [
        0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
    ],
    // MPEG-2/2.5 layer I, layer II/III
    [
        0, 32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256,
    ],
    [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160],
];

fn mpeg(data: &[u8]) -> Parsed {
    let Some(h) = need(data, 4) else {
        return match data {
            [] | [0xFF] => Parsed::Incomplete,
            [0xFF, b, ..] if b & 0xE0 == 0xE0 => Parsed::Incomplete,
            _ => Parsed::Invalid,
        };
    };
    if h[0] != 0xFF || h[1] & 0xE0 != 0xE0 {
        return Parsed::Invalid;
    }
    let version = (h[1] >> 3) & 3; // 3 = MPEG-1, 2 = MPEG-2, 0 = MPEG-2.5
    let layer = (h[1] >> 1) & 3; // 3 = I, 2 = II, 1 = III
    let br_index = usize::from(h[2] >> 4);
    let sr_index = usize::from((h[2] >> 2) & 3);
    let padding = u32::from((h[2] >> 1) & 1);
    let mode = h[3] >> 6;
    if version == 1 || layer == 0 || br_index == 0 || br_index == 15 || sr_index == 3 {
        return Parsed::Invalid;
    }
    let mpeg1 = version == 3;
    let table = match (mpeg1, layer) {
        (true, 3) => 0,
        (true, 2) => 1,
        (true, _) => 2,
        (false, 3) => 3,
        (false, _) => 4,
    };
    let kbps = MPEG_BITRATES[table][br_index];
    let base_rate = [44100, 48000, 32000][sr_index];
    let sample_rate = match version {
        3 => base_rate,
        2 => base_rate / 2,
        _ => base_rate / 4,
    };
    let bps = kbps * 1000;
    let (len, samples) = match layer {
        3 => ((12 * bps / sample_rate + padding) * 4, 384),
        2 => (144 * bps / sample_rate + padding, 1152),
        _ if mpeg1 => (144 * bps / sample_rate + padding, 1152),
        _ => (72 * bps / sample_rate + padding, 576),
    };
    let len = len as usize;
    if len < 4 {
        return Parsed::Invalid;
    }
    if data.len() < len {
        return Parsed::Incomplete;
    }
    Parsed::Frame(AudioFrame {
        len,
        strip: 0,
        samples,
        sample_rate,
        channels: if mode == 3 { 1 } else { 2 },
        bitrate: bps,
        config: AudioConfig::Mpeg {
            oti: if mpeg1 { 0x6B } else { 0x69 },
        },
        dependent: false,
    })
}

impl AudioConfig {
    /// The codecs string (`mp4a.40.2`, `ac-3`, `ec-3`, `opus`, `mp4a.6B`).
    pub fn codecs(&self) -> String {
        match self {
            Self::Aac { object_type, .. } => format!("mp4a.40.{object_type}"),
            Self::Ac3 { .. } => "ac-3".to_owned(),
            Self::Eac3 { .. } => "ec-3".to_owned(),
            Self::Opus { .. } => "opus".to_owned(),
            Self::Mpeg { oti } => format!("mp4a.{oti:02X}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adts_header() {
        // AAC LC, 48 kHz (index 3), mono, frame length 20, protection absent.
        let len = 20usize;
        let mut f = vec![
            0xFF,
            0xF1,
            (1 << 6) | (3 << 2),
            (1 << 6) | ((len >> 11) as u8 & 3),
            (len >> 3) as u8,
            ((len & 7) as u8) << 5 | 0x1F,
            0xFC,
        ];
        f.resize(len, 0);
        let Parsed::Frame(fr) = parse_frame(AudioCodec::Aac, &f) else {
            panic!("no frame");
        };
        assert_eq!(
            (fr.len, fr.strip, fr.samples, fr.sample_rate),
            (20, 7, 1024, 48000)
        );
        assert_eq!(fr.config.codecs(), "mp4a.40.2");
        assert_eq!(
            fr.config,
            AudioConfig::Aac {
                asc: [0x11, 0x88],
                object_type: 2
            }
        );
        assert_eq!(parse_frame(AudioCodec::Aac, &f[..10]), Parsed::Incomplete);
        assert_eq!(parse_frame(AudioCodec::Aac, &f[1..]), Parsed::Invalid);
    }

    #[test]
    fn mpeg_layer2_header() {
        // MPEG-1 layer II, 192 kbit/s (index 10), 48 kHz (index 1), stereo.
        let mut f = vec![0xFF, 0xFD, 0xA4, 0x00];
        f.resize(576, 0);
        let Parsed::Frame(fr) = parse_frame(AudioCodec::Mpeg, &f) else {
            panic!("no frame");
        };
        assert_eq!(
            (fr.len, fr.samples, fr.sample_rate, fr.channels),
            (576, 1152, 48000, 2)
        );
        assert_eq!(fr.config.codecs(), "mp4a.6B");
    }

    #[test]
    fn ac3_header() {
        // 48 kHz, 192 kbit/s (frmsizecod 20), bsid 8, acmod 2 (stereo), no LFE.
        let mut f = vec![0x0B, 0x77, 0, 0, 20, 8 << 3, 0b0100_0000, 0];
        f.resize(768, 0);
        let Parsed::Frame(fr) = parse_frame(AudioCodec::Ac3, &f) else {
            panic!("no frame");
        };
        assert_eq!((fr.len, fr.samples, fr.channels), (768, 1536, 2));
        let AudioConfig::Ac3 { dac3 } = fr.config else {
            panic!("not ac-3");
        };
        // fscod 0, bsid 8, bsmod 0, acmod 2, lfe 0, bit_rate_code 10.
        assert_eq!(dac3, [0x10, 0x11, 0x40]);
    }

    /// One Opus access unit as it travels in MPEG-TS.
    fn opus_unit(toc: u8, payload: usize, flags: u8, extra: &[u8]) -> Vec<u8> {
        let mut f = vec![0x7F, 0xE0 | flags];
        let mut size = payload + 1;
        while size >= 0xFF {
            f.push(0xFF);
            size -= 0xFF;
        }
        f.push(size as u8);
        f.extend_from_slice(extra);
        f.push(toc);
        f.resize(f.len() + payload, 0x55);
        f
    }

    #[test]
    fn opus_access_units() {
        // CELT full band, 20 ms (config 31), stereo, one frame.
        let f = opus_unit(31 << 3 | 4, 99, 0, &[]);
        let Parsed::Frame(fr) = parse_frame(AudioCodec::Opus, &f) else {
            panic!("no frame");
        };
        assert_eq!(
            (fr.len, fr.strip, fr.samples, fr.sample_rate, fr.channels),
            (f.len(), 3, 960, 48000, 2)
        );
        assert_eq!(fr.config.codecs(), "opus");
        let AudioConfig::Opus { dops } = fr.config else {
            panic!("not opus");
        };
        // Version 0, 2 channels, pre-skip 312, 48000 Hz, gain 0, family 0.
        assert_eq!(dops, [0, 2, 0x01, 0x38, 0, 0, 0xBB, 0x80, 0, 0, 0]);
        // A packet over 254 bytes has a two-byte size; the trim fields are skipped.
        let f = opus_unit(15 << 3, 600, 0x10 | 0x08, &[0, 0, 0, 0]);
        let Parsed::Frame(fr) = parse_frame(AudioCodec::Opus, &f) else {
            panic!("no frame");
        };
        // Hybrid full band, 20 ms (config 15), mono; size bytes 0xFF 0xFF 0x5B, 4 trim bytes.
        assert_eq!(
            (fr.len, fr.strip, fr.samples, fr.channels),
            (f.len(), 9, 960, 1)
        );
        // Two frames of 10 ms (code 1) and a code-3 packet of three 20 ms frames.
        let f = opus_unit(26 << 3 | 1, 10, 0, &[]);
        let Parsed::Frame(fr) = parse_frame(AudioCodec::Opus, &f) else {
            panic!("no frame");
        };
        assert_eq!(fr.samples, 960);
        let mut f = opus_unit(31 << 3 | 3, 10, 0, &[]);
        f[4] = 3;
        let Parsed::Frame(fr) = parse_frame(AudioCodec::Opus, &f) else {
            panic!("no frame");
        };
        assert_eq!(fr.samples, 2880);
        // Short, wrong, and a packet that is not complete yet.
        assert_eq!(parse_frame(AudioCodec::Opus, &[0x7F]), Parsed::Incomplete);
        assert_eq!(parse_frame(AudioCodec::Opus, &[]), Parsed::Incomplete);
        assert_eq!(
            parse_frame(AudioCodec::Opus, &[0x12, 0x34, 5]),
            Parsed::Invalid
        );
        assert_eq!(
            parse_frame(AudioCodec::Opus, &[0x7F, 0x00, 5]),
            Parsed::Invalid
        );
        let f = opus_unit(31 << 3, 99, 0, &[]);
        assert_eq!(parse_frame(AudioCodec::Opus, &f[..50]), Parsed::Incomplete);
        // A packet of 130 ms is not Opus.
        let mut g = opus_unit(31 << 3 | 3, 10, 0, &[]);
        g[4] = 40;
        assert_eq!(parse_frame(AudioCodec::Opus, &g), Parsed::Invalid);
    }

    #[test]
    fn garbage_never_panics() {
        let mut seed = 7u32;
        for codec in [
            AudioCodec::Aac,
            AudioCodec::Ac3,
            AudioCodec::Eac3,
            AudioCodec::Opus,
            AudioCodec::Mpeg,
        ] {
            for n in 0..2000 {
                let mut buf = vec![0u8; n % 40];
                for b in &mut buf {
                    seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                    *b = (seed >> 16) as u8;
                }
                if let Some(b) = buf.first_mut() {
                    *b = [0xFF, 0x0B, 0x7F][n % 3];
                }
                let _ = parse_frame(codec, &buf);
            }
        }
    }
}
