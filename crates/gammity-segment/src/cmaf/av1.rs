//! AV1 in CMAF: the `av01` sample entry with its `av1C` (the "AV1 Codec ISO Media File Format
//! Binding" of the AOM) and the `av01.P.LLT.DD` codecs string.
//!
//! The samples are the temporal units in the low-overhead format of section 5 of the AV1
//! specification (OBUs with `obu_size`) without temporal delimiters; the sequence header OBU
//! stays in the key frames (allowed by the binding) and is the `configOBUs` of `av1C`.

use gammity_ts::av1::{self, SequenceHeader};

/// The decoder configuration of an AV1 track.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Av1Config {
    /// The sequence header OBU (section 5 layout, with its size field).
    pub sequence_header: Vec<u8>,
    /// Its fields.
    pub seq: SequenceHeader,
}

impl Av1Config {
    /// The `AV1CodecConfigurationRecord`.
    pub fn av1c(&self) -> Vec<u8> {
        av1::av1c(&self.sequence_header, &self.seq)
    }

    /// The codecs string `av01.<profile>.<level><tier>.<bit depth>`, for example
    /// `av01.0.08M.08` (main profile, level 4.0, main tier, 8 bits).
    pub fn codecs(&self) -> String {
        let depth = match (self.seq.high_bitdepth, self.seq.twelve_bit) {
            (true, true) => 12,
            (true, false) => 10,
            (false, _) => 8,
        };
        format!(
            "av01.{}.{:02}{}.{depth:02}",
            self.seq.profile,
            self.seq.level_idx0,
            if self.seq.tier0 { 'H' } else { 'M' }
        )
    }

    /// The picture size: the maximum frame size of the sequence.
    pub fn dimensions(&self) -> (u32, u32) {
        (self.seq.max_width, self.seq.max_height)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// The sequence header ffmpeg's libsvtav1 writes for 160x90 main profile 8-bit 4:2:0.
    const SEQ: [u8; 13] = [
        0x0a, 0x0b, 0x02, 0x00, 0x00, 0x05, 0x1d, 0xa7, 0xec, 0x80, 0x5f, 0x00, 0x08,
    ];

    #[test]
    fn codecs_string_and_record() {
        let obus = av1::parse_obus(&SEQ).unwrap();
        let (obu, seq) = av1::find_sequence_header(&obus).unwrap();
        let c = Av1Config {
            sequence_header: obu,
            seq,
        };
        assert_eq!(c.dimensions(), (160, 90));
        let codecs = c.codecs();
        assert!(codecs.starts_with("av01.0."), "{codecs}");
        assert!(codecs.ends_with("M.08"), "{codecs}");
        assert_eq!(
            codecs,
            format!("av01.0.{:02}M.08", seq.level_idx0),
            "level from the sequence header"
        );
        let record = c.av1c();
        assert_eq!(record[0], 0x81);
        assert_eq!(&record[4..], &SEQ);

        let ten = Av1Config {
            seq: SequenceHeader {
                high_bitdepth: true,
                level_idx0: 9,
                tier0: true,
                ..seq
            },
            ..c
        };
        assert_eq!(ten.codecs(), "av01.0.09H.10");
    }
}
