//! PES packet header parsing (ISO/IEC 13818-1 2.4.3.6), without allocation.

use std::fmt;

/// `stream_id` values with special meaning.
pub mod stream_id {
    /// Program stream map.
    pub const PROGRAM_STREAM_MAP: u8 = 0xBC;
    /// Private stream 1 (AC-3, DVB subtitles, teletext, ...).
    pub const PRIVATE_STREAM_1: u8 = 0xBD;
    /// Padding stream.
    pub const PADDING: u8 = 0xBE;
    /// Private stream 2.
    pub const PRIVATE_STREAM_2: u8 = 0xBF;
    /// ECM stream.
    pub const ECM: u8 = 0xF0;
    /// EMM stream.
    pub const EMM: u8 = 0xF1;
    /// DSM-CC stream.
    pub const DSMCC: u8 = 0xF2;
    /// ITU-T H.222.1 type E stream.
    pub const H222_1_TYPE_E: u8 = 0xF8;
    /// Program stream directory.
    pub const PROGRAM_STREAM_DIRECTORY: u8 = 0xFF;

    /// Whether a PES packet with this `stream_id` carries the optional PES header
    /// (flags, header length, PTS/DTS, ...).
    #[must_use]
    pub fn has_optional_header(id: u8) -> bool {
        !matches!(
            id,
            PROGRAM_STREAM_MAP
                | PADDING
                | PRIVATE_STREAM_2
                | ECM
                | EMM
                | DSMCC
                | H222_1_TYPE_E
                | PROGRAM_STREAM_DIRECTORY
        )
    }

    /// Whether this `stream_id` is an MPEG video stream (0xE0..=0xEF).
    #[must_use]
    pub fn is_video(id: u8) -> bool {
        id & 0xF0 == 0xE0
    }

    /// Whether this `stream_id` is an MPEG audio stream (0xC0..=0xDF).
    #[must_use]
    pub fn is_audio(id: u8) -> bool {
        id & 0xE0 == 0xC0
    }
}

/// Number of fixed bytes before the optional header fields (start code, id, length,
/// two flag bytes, header data length).
pub const PES_FIXED_HEADER_LEN: usize = 9;

/// Error returned by [`PesHeader::parse`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PesError {
    /// The data does not start with the `00 00 01` packet start code prefix.
    NoStartCode,
    /// The data ends inside the header.
    Truncated,
    /// A field has a value the format does not allow.
    Malformed(&'static str),
}

impl fmt::Display for PesError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoStartCode => write!(f, "no PES start code"),
            Self::Truncated => write!(f, "PES header truncated"),
            Self::Malformed(what) => write!(f, "malformed PES {what}"),
        }
    }
}

impl std::error::Error for PesError {}

/// The parsed header of a PES packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PesHeader {
    /// `stream_id`.
    pub stream_id: u8,
    /// `PES_packet_length` (0 = unbounded, allowed for video in TS).
    pub packet_length: u16,
    /// 2-bit `PES_scrambling_control` (0 if there is no optional header).
    pub scrambling: u8,
    /// `PES_priority`.
    pub priority: bool,
    /// `data_alignment_indicator`.
    pub data_alignment: bool,
    /// `PTS`, 33 bits in 90 kHz units.
    pub pts: Option<u64>,
    /// `DTS`, 33 bits in 90 kHz units.
    pub dts: Option<u64>,
    /// `PES_header_data_length` (0 if there is no optional header).
    pub header_data_length: u8,
    /// Offset of the first payload byte from the start of the PES packet.
    pub payload_offset: usize,
}

/// Reads a 33-bit timestamp from its 5-byte encoding (marker bits are not checked).
fn timestamp(b: [u8; 5]) -> u64 {
    (u64::from(b[0] >> 1 & 0x07) << 30)
        | (u64::from(b[1]) << 22)
        | (u64::from(b[2] >> 1) << 15)
        | (u64::from(b[3]) << 7)
        | u64::from(b[4] >> 1)
}

/// Encodes a 33-bit timestamp with the 4-bit `prefix` and marker bits.
#[must_use]
pub fn encode_timestamp(prefix: u8, ts: u64) -> [u8; 5] {
    let ts = ts & 0x1_FFFF_FFFF;
    [
        (prefix << 4) | ((ts >> 29) as u8 & 0x0E) | 0x01,
        (ts >> 22) as u8,
        ((ts >> 14) as u8 & 0xFE) | 0x01,
        (ts >> 7) as u8,
        ((ts << 1) as u8 & 0xFE) | 0x01,
    ]
}

impl PesHeader {
    /// Parses the PES header at the start of `data` (normally the payload of a TS packet
    /// with `payload_unit_start_indicator` set). Only the header has to be present.
    pub fn parse(data: &[u8]) -> Result<Self, PesError> {
        let fixed = data.get(..6).ok_or(PesError::Truncated)?;
        let [p0, p1, p2, stream_id, l0, l1] =
            <[u8; 6]>::try_from(fixed).map_err(|_| PesError::Truncated)?;
        if [p0, p1, p2] != [0, 0, 1] {
            return Err(PesError::NoStartCode);
        }
        let packet_length = u16::from_be_bytes([l0, l1]);
        let mut header = Self {
            stream_id,
            packet_length,
            scrambling: 0,
            priority: false,
            data_alignment: false,
            pts: None,
            dts: None,
            header_data_length: 0,
            payload_offset: 6,
        };
        if !stream_id::has_optional_header(stream_id) {
            return Ok(header);
        }
        let opt = data
            .get(6..PES_FIXED_HEADER_LEN)
            .ok_or(PesError::Truncated)?;
        let [f0, f1, header_data_length] =
            <[u8; 3]>::try_from(opt).map_err(|_| PesError::Truncated)?;
        if f0 & 0xC0 != 0x80 {
            return Err(PesError::Malformed("optional header marker"));
        }
        let fields = data
            .get(PES_FIXED_HEADER_LEN..PES_FIXED_HEADER_LEN + usize::from(header_data_length))
            .ok_or(PesError::Truncated)?;
        let ts_at = |at: usize| -> Result<u64, PesError> {
            fields
                .get(at..at + 5)
                .and_then(|b| <[u8; 5]>::try_from(b).ok())
                .map(timestamp)
                .ok_or(PesError::Malformed("PES_header_data_length"))
        };
        match f1 >> 6 {
            0b00 => {}
            0b10 => header.pts = Some(ts_at(0)?),
            0b11 => {
                header.pts = Some(ts_at(0)?);
                header.dts = Some(ts_at(5)?);
            }
            _ => return Err(PesError::Malformed("PTS_DTS_flags")),
        }
        header.scrambling = (f0 >> 4) & 0x03;
        header.priority = f0 & 0x08 != 0;
        header.data_alignment = f0 & 0x04 != 0;
        header.header_data_length = header_data_length;
        header.payload_offset = PES_FIXED_HEADER_LEN + usize::from(header_data_length);
        Ok(header)
    }

    /// Length of the PES payload if the packet length is bounded.
    #[must_use]
    pub fn payload_length(&self) -> Option<usize> {
        (self.packet_length != 0)
            .then(|| (usize::from(self.packet_length) + 6).checked_sub(self.payload_offset))
            .flatten()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn video_header(pts: u64, dts: Option<u64>) -> Vec<u8> {
        let mut h = vec![0, 0, 1, 0xE0, 0, 0, 0x84];
        match dts {
            Some(dts) => {
                h.extend_from_slice(&[0xC0, 10]);
                h.extend_from_slice(&encode_timestamp(0x3, pts));
                h.extend_from_slice(&encode_timestamp(0x1, dts));
            }
            None => {
                h.extend_from_slice(&[0x80, 5]);
                h.extend_from_slice(&encode_timestamp(0x2, pts));
            }
        }
        h
    }

    #[test]
    fn pts_and_dts() {
        let max = (1u64 << 33) - 1;
        let h = PesHeader::parse(&video_header(max, Some(0x1_2345_6789))).expect("parse");
        assert_eq!(h.stream_id, 0xE0);
        assert_eq!(h.packet_length, 0);
        assert_eq!(h.pts, Some(max));
        assert_eq!(h.dts, Some(0x1_2345_6789));
        assert!(h.data_alignment);
        assert_eq!(h.payload_offset, 19);
        assert_eq!(h.payload_length(), None);

        let h = PesHeader::parse(&video_header(90_000, None)).expect("parse");
        assert_eq!(h.pts, Some(90_000));
        assert_eq!(h.dts, None);
        assert_eq!(h.payload_offset, 14);
    }

    #[test]
    fn audio_header_with_length() {
        // Audio PES with PTS 90000 (1 s) and a bounded length.
        let data = [
            0x00, 0x00, 0x01, 0xC0, 0x01, 0x3A, 0x80, 0x80, 0x05, 0x21, 0x00, 0x05, 0xBF, 0x21,
        ];
        let h = PesHeader::parse(&data).expect("parse");
        assert!(stream_id::is_audio(h.stream_id));
        assert!(!stream_id::is_video(h.stream_id));
        assert_eq!(h.pts, Some(90_000));
        assert_eq!(encode_timestamp(0x2, 90_000), data[9..14]);
        assert_eq!(h.payload_length(), Some(0x13A + 6 - 14));
    }

    #[test]
    fn streams_without_optional_header() {
        let h = PesHeader::parse(&[0, 0, 1, 0xBE, 0, 10]).expect("parse");
        assert_eq!(h.payload_offset, 6);
        assert_eq!(h.payload_length(), Some(10));
        assert_eq!(h.pts, None);
    }

    #[test]
    fn errors() {
        assert_eq!(PesHeader::parse(&[0, 0, 1]), Err(PesError::Truncated));
        assert_eq!(
            PesHeader::parse(&[0, 0, 2, 0xE0, 0, 0]),
            Err(PesError::NoStartCode)
        );
        assert_eq!(
            PesHeader::parse(&[0, 0, 1, 0xE0, 0, 0, 0x80]),
            Err(PesError::Truncated)
        );
        assert_eq!(
            PesHeader::parse(&[0, 0, 1, 0xE0, 0, 0, 0x40, 0x80, 0]),
            Err(PesError::Malformed("optional header marker"))
        );
        assert_eq!(
            PesHeader::parse(&[0, 0, 1, 0xE0, 0, 0, 0x80, 0x40, 0]),
            Err(PesError::Malformed("PTS_DTS_flags"))
        );
        assert_eq!(
            PesHeader::parse(&[0, 0, 1, 0xE0, 0, 0, 0x80, 0x80, 2, 0x21, 0]),
            Err(PesError::Malformed("PES_header_data_length"))
        );
        assert_eq!(
            PesHeader::parse(&[0, 0, 1, 0xE0, 0, 0, 0x80, 0x80, 5, 0x21]),
            Err(PesError::Truncated)
        );
    }
}
