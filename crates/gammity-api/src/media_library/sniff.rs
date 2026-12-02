//! Recognising the files of the media library by their content, never by the name or the
//! content type the client gave.

/// A file format the library accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// PNG picture.
    Png,
    /// JPEG picture.
    Jpeg,
    /// MPEG transport stream.
    Ts,
    /// MP4 (ISO base media file); converted to a transport stream when stored.
    Mp4,
}

impl Format {
    /// The name in the API.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpeg",
            Self::Ts => "ts",
            Self::Mp4 => "mp4",
        }
    }

    /// The file extension of the stored file.
    #[must_use]
    pub fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Ts | Self::Mp4 => "ts",
        }
    }

    /// Whether the format is a picture.
    #[must_use]
    pub fn is_picture(self) -> bool {
        matches!(self, Self::Png | Self::Jpeg)
    }
}

/// How many bytes [`sniff`] needs.
pub const HEAD: usize = 16;

/// The format named by the first bytes of a file, or `None`. A transport stream is only
/// suspected here (a sync byte); [`ts_looks_valid`] checks more of it.
#[must_use]
pub fn sniff(head: &[u8]) -> Option<Format> {
    if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(Format::Png)
    } else if head.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(Format::Jpeg)
    } else if head.len() >= 12 && &head[4..8] == b"ftyp" {
        Some(Format::Mp4)
    } else if head.first() == Some(&0x47) {
        Some(Format::Ts)
    } else {
        None
    }
}

/// Whether `data` starts with transport stream packets: a sync byte every 188 bytes, for the
/// first few packets (at least two).
#[must_use]
pub fn ts_looks_valid(data: &[u8]) -> bool {
    let packets = (data.len() / 188).min(8);
    packets >= 2 && (0..packets).all(|i| data[i * 188] == 0x47)
}

/// The size of a picture, read from its headers.
#[must_use]
pub fn picture_size(format: Format, data: &[u8]) -> Option<(u32, u32)> {
    let (w, h) = match format {
        Format::Png => png_size(data)?,
        Format::Jpeg => jpeg_size(data)?,
        _ => return None,
    };
    (w > 0 && h > 0).then_some((w, h))
}

fn be32(d: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(d.get(at..at + 4)?.try_into().ok()?))
}

fn be16(d: &[u8], at: usize) -> Option<u32> {
    Some(u32::from(u16::from_be_bytes(
        d.get(at..at + 2)?.try_into().ok()?,
    )))
}

fn png_size(d: &[u8]) -> Option<(u32, u32)> {
    if d.get(12..16)? != b"IHDR" {
        return None;
    }
    Some((be32(d, 16)?, be32(d, 20)?))
}

fn jpeg_size(d: &[u8]) -> Option<(u32, u32)> {
    let mut i = 2;
    loop {
        if *d.get(i)? != 0xFF {
            return None;
        }
        // Fill bytes.
        while *d.get(i + 1)? == 0xFF {
            i += 1;
        }
        let marker = *d.get(i + 1)?;
        match marker {
            // Start of frame (not DHT, JPG, DAC): height then width.
            0xC0..=0xCF if !matches!(marker, 0xC4 | 0xC8 | 0xCC) => {
                return Some((be16(d, i + 7)?, be16(d, i + 5)?));
            }
            // Markers without a length.
            0x01 | 0xD0..=0xD8 => i += 2,
            // Start of scan or end of image before any frame header.
            0xD9 | 0xDA => return None,
            _ => i += 2 + usize::try_from(be16(d, i + 2)?).ok()?,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(w: u32, h: u32) -> Vec<u8> {
        let mut d = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        d.extend_from_slice(&w.to_be_bytes());
        d.extend_from_slice(&h.to_be_bytes());
        d.extend_from_slice(&[8, 2, 0, 0, 0]);
        d
    }

    #[test]
    fn formats_come_from_the_content() {
        assert_eq!(sniff(&png(1, 1)), Some(Format::Png));
        assert_eq!(sniff(&[0xFF, 0xD8, 0xFF, 0xE0, 0, 0]), Some(Format::Jpeg));
        assert_eq!(sniff(b"\0\0\0\x18ftypmp42\0\0\0\0"), Some(Format::Mp4));
        assert_eq!(sniff(&[0x47, 0x40, 0, 0x10]), Some(Format::Ts));
        assert_eq!(sniff(b"<html>not media</html>"), None);
        assert_eq!(sniff(b"RIFF....WEBPVP8 "), None);
        assert_eq!(sniff(&[]), None);
    }

    #[test]
    fn a_transport_stream_needs_packets() {
        let mut ts = vec![0u8; 188 * 4];
        for i in 0..4 {
            ts[i * 188] = 0x47;
        }
        assert!(ts_looks_valid(&ts));
        ts[188] = 0;
        assert!(!ts_looks_valid(&ts));
        assert!(!ts_looks_valid(&[0x47; 100]));
    }

    #[test]
    fn picture_sizes() {
        assert_eq!(picture_size(Format::Png, &png(640, 360)), Some((640, 360)));
        assert_eq!(picture_size(Format::Png, &png(0, 360)), None);
        // JPEG: SOI, an APP0 segment, then SOF0 with 480 high and 720 wide.
        let jpeg = [
            0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x04, 0x00, 0x00, 0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x01,
            0xE0, 0x02, 0xD0, 0x01, 0x01, 0x11, 0x00,
        ];
        assert_eq!(picture_size(Format::Jpeg, &jpeg), Some((720, 480)));
        assert_eq!(picture_size(Format::Jpeg, &jpeg[..10]), None);
    }
}
