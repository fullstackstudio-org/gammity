//! Parser for HLS playlists (RFC 8216): master playlists and media playlists.
//!
//! The parser is line based and forgiving: unknown tags and comments are skipped, `\r\n` and
//! a UTF-8 byte order mark are accepted, attribute lists honour quoted strings (a comma inside
//! quotes does not split). It only extracts what the HLS input needs. Encryption
//! (`#EXT-X-KEY` with a method other than `NONE`) and fMP4 (`#EXT-X-MAP`) are recognised and
//! reported as [`MediaPlaylist::unsupported`], not decoded.

use std::time::Duration;

/// Longest segment duration accepted; a larger value is a broken playlist.
const MAX_SEGMENT_S: f64 = 3600.0;

/// A parsed playlist.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Playlist {
    /// Lists variant streams.
    Master(MasterPlaylist),
    /// Lists media segments.
    Media(MediaPlaylist),
}

/// One `#EXT-X-STREAM-INF` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Variant {
    /// URI of the media playlist, exactly as written (may be relative).
    pub(crate) uri: String,
    /// `BANDWIDTH` in bits per second (`AVERAGE-BANDWIDTH` when absent, else 0).
    pub(crate) bandwidth: u64,
    /// `RESOLUTION` as width and height.
    pub(crate) resolution: Option<(u32, u32)>,
    /// `CODECS` attribute.
    pub(crate) codecs: Option<String>,
}

/// A master playlist.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct MasterPlaylist {
    /// Variants in playlist order.
    pub(crate) variants: Vec<Variant>,
}

/// One segment of a media playlist.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct MediaSegment {
    /// Media sequence number (`EXT-X-MEDIA-SEQUENCE` plus the position).
    pub(crate) sequence: u64,
    /// URI exactly as written (may be relative).
    pub(crate) uri: String,
    /// `EXTINF` duration.
    pub(crate) duration: Duration,
    /// An `#EXT-X-DISCONTINUITY` precedes this segment.
    pub(crate) discontinuity: bool,
}

/// A media playlist.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct MediaPlaylist {
    /// `EXT-X-TARGETDURATION` in seconds (the longest segment when absent).
    pub(crate) target_duration: Duration,
    /// Sequence number of the first segment.
    pub(crate) media_sequence: u64,
    /// Segments in playlist order.
    pub(crate) segments: Vec<MediaSegment>,
    /// `#EXT-X-ENDLIST` is present: no more segments will be added (VOD or finished event).
    pub(crate) end_list: bool,
    /// What the playlist uses that this input cannot play, if anything.
    pub(crate) unsupported: Option<&'static str>,
}

impl MediaPlaylist {
    /// Sequence number after the last segment.
    pub(crate) fn next_sequence(&self) -> u64 {
        self.media_sequence + self.segments.len() as u64
    }
}

/// Why a playlist could not be parsed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum ParseError {
    /// The first line is not `#EXTM3U`.
    #[error("not an HLS playlist (no #EXTM3U)")]
    NotAPlaylist,
    /// A tag value is unusable.
    #[error("invalid {tag}: {value}")]
    Invalid {
        /// The tag.
        tag: &'static str,
        /// The offending value (truncated).
        value: String,
    },
    /// Neither variants nor segments were found.
    #[error("playlist lists no variants and no segments")]
    Empty,
}

fn invalid(tag: &'static str, value: &str) -> ParseError {
    ParseError::Invalid {
        tag,
        value: value.chars().take(64).collect(),
    }
}

/// Parses the text of a playlist.
pub(crate) fn parse(text: &str) -> Result<Playlist, ParseError> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    if lines.next() != Some("#EXTM3U") {
        return Err(ParseError::NotAPlaylist);
    }

    let mut master = MasterPlaylist::default();
    let mut media = MediaPlaylist::default();
    let mut pending_variant: Option<Variant> = None;
    let mut pending_duration: Option<Duration> = None;
    let mut pending_discontinuity = false;
    let mut longest = Duration::ZERO;
    let mut target_seen = false;

    for line in lines {
        if let Some(tag) = line.strip_prefix('#') {
            if !tag.starts_with("EXT") {
                continue; // a comment
            }
            let (name, value) = tag.split_once(':').unwrap_or((tag, ""));
            match name {
                "EXT-X-STREAM-INF" => pending_variant = Some(variant(value)?),
                "EXT-X-TARGETDURATION" => {
                    let secs: f64 = value
                        .trim()
                        .parse()
                        .map_err(|_| invalid("EXT-X-TARGETDURATION", value))?;
                    media.target_duration = seconds(secs, "EXT-X-TARGETDURATION", value)?;
                    target_seen = true;
                }
                "EXT-X-MEDIA-SEQUENCE" => {
                    media.media_sequence = value
                        .trim()
                        .parse()
                        .map_err(|_| invalid("EXT-X-MEDIA-SEQUENCE", value))?;
                }
                "EXTINF" => {
                    let secs = value.split(',').next().unwrap_or_default().trim();
                    let secs: f64 = secs.parse().map_err(|_| invalid("EXTINF", value))?;
                    pending_duration = Some(seconds(secs, "EXTINF", value)?);
                }
                "EXT-X-DISCONTINUITY" => pending_discontinuity = true,
                "EXT-X-ENDLIST" => media.end_list = true,
                "EXT-X-KEY" => {
                    let method = attributes(value)
                        .into_iter()
                        .find(|(k, _)| k == "METHOD")
                        .map(|(_, v)| v);
                    match method.as_deref() {
                        Some("NONE") => {}
                        Some("AES-128") => {
                            media
                                .unsupported
                                .get_or_insert("AES-128 encrypted segments");
                        }
                        _ => {
                            media.unsupported.get_or_insert("encrypted segments");
                        }
                    }
                }
                "EXT-X-MAP" => {
                    media.unsupported.get_or_insert("fMP4 segments (EXT-X-MAP)");
                }
                _ => {}
            }
            continue;
        }

        // A URI line: the media playlist of a variant, or a segment.
        if let Some(mut v) = pending_variant.take() {
            v.uri = line.to_owned();
            master.variants.push(v);
        } else {
            let duration = pending_duration.take().unwrap_or(media.target_duration);
            longest = longest.max(duration);
            media.segments.push(MediaSegment {
                sequence: media.media_sequence + media.segments.len() as u64,
                uri: line.to_owned(),
                duration,
                discontinuity: std::mem::take(&mut pending_discontinuity),
            });
        }
    }

    if !master.variants.is_empty() {
        return Ok(Playlist::Master(master));
    }
    if media.segments.is_empty() && !target_seen && !media.end_list {
        return Err(ParseError::Empty);
    }
    if !target_seen {
        media.target_duration = longest;
    }
    Ok(Playlist::Media(media))
}

fn seconds(secs: f64, tag: &'static str, value: &str) -> Result<Duration, ParseError> {
    if secs.is_finite() && (0.0..=MAX_SEGMENT_S).contains(&secs) {
        Ok(Duration::from_secs_f64(secs))
    } else {
        Err(invalid(tag, value))
    }
}

fn variant(attrs: &str) -> Result<Variant, ParseError> {
    let mut v = Variant {
        uri: String::new(),
        bandwidth: 0,
        resolution: None,
        codecs: None,
    };
    let mut average = None;
    for (key, value) in attributes(attrs) {
        match key.as_str() {
            "BANDWIDTH" => {
                v.bandwidth = value
                    .parse()
                    .map_err(|_| invalid("EXT-X-STREAM-INF BANDWIDTH", &value))?;
            }
            "AVERAGE-BANDWIDTH" => average = value.parse().ok(),
            "RESOLUTION" => {
                v.resolution = value
                    .split_once(['x', 'X'])
                    .and_then(|(w, h)| Some((w.trim().parse().ok()?, h.trim().parse().ok()?)));
            }
            "CODECS" => v.codecs = Some(value),
            _ => {}
        }
    }
    if v.bandwidth == 0 {
        v.bandwidth = average.unwrap_or(0);
    }
    Ok(v)
}

/// Splits an attribute list (`KEY=value,KEY="quoted, value"`) into pairs; quotes are removed.
/// Pieces without `=` are ignored.
fn attributes(list: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut rest = list.trim();
    while !rest.is_empty() {
        let Some((key, after)) = rest.split_once('=') else {
            break;
        };
        let key = key.trim().to_ascii_uppercase();
        let after = after.trim_start();
        let (value, tail) = if let Some(quoted) = after.strip_prefix('"') {
            match quoted.split_once('"') {
                Some((v, t)) => (v, t),
                None => (quoted, ""),
            }
        } else {
            match after.split_once(',') {
                Some((v, t)) => (v.trim(), t),
                None => (after.trim(), ""),
            }
        };
        out.push((key, value.to_owned()));
        rest = tail.trim_start().trim_start_matches(',').trim_start();
    }
    out
}

/// Which variant of a master playlist to play.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Choice {
    Highest,
    Lowest,
    MaxBandwidth(u64),
    Index(usize),
}

impl MasterPlaylist {
    /// Picks a variant. `MaxBandwidth` takes the best variant that fits and falls back to the
    /// lowest one when none does; ties go to the earlier entry. `None` when the index does not
    /// exist.
    pub(crate) fn choose(&self, choice: Choice) -> Option<&Variant> {
        let by_bw = |a: &&Variant, b: &&Variant| a.bandwidth.cmp(&b.bandwidth);
        match choice {
            Choice::Highest => self.variants.iter().rev().max_by(by_bw),
            Choice::Lowest => self.variants.iter().min_by(by_bw),
            Choice::MaxBandwidth(max) => self
                .variants
                .iter()
                .rev()
                .filter(|v| v.bandwidth <= max)
                .max_by(by_bw)
                .or_else(|| self.variants.iter().min_by(by_bw)),
            Choice::Index(i) => self.variants.get(i),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MASTER: &str = "#EXTM3U\n#EXT-X-VERSION:3\n\
#EXT-X-STREAM-INF:BANDWIDTH=1500000,RESOLUTION=1280x720,CODECS=\"avc1.4d401f,mp4a.40.2\"\nmid/index.m3u8\n\
#EXT-X-STREAM-INF:AVERAGE-BANDWIDTH=400000,RESOLUTION=640x360\nlow.m3u8\n\
#EXT-X-STREAM-INF:BANDWIDTH=4000000,RESOLUTION=1920x1080\n/abs/high.m3u8\n\
#EXT-X-I-FRAME-STREAM-INF:BANDWIDTH=90000,URI=\"iframe.m3u8\"\n";

    fn master() -> MasterPlaylist {
        match parse(MASTER).unwrap() {
            Playlist::Master(m) => m,
            Playlist::Media(_) => panic!("expected a master playlist"),
        }
    }

    #[test]
    fn master_attributes() {
        let m = master();
        assert_eq!(m.variants.len(), 3);
        assert_eq!(m.variants[0].uri, "mid/index.m3u8");
        assert_eq!(m.variants[0].bandwidth, 1_500_000);
        assert_eq!(m.variants[0].resolution, Some((1280, 720)));
        assert_eq!(
            m.variants[0].codecs.as_deref(),
            Some("avc1.4d401f,mp4a.40.2")
        );
        assert_eq!(
            m.variants[1].bandwidth, 400_000,
            "AVERAGE-BANDWIDTH fallback"
        );
        assert_eq!(m.variants[2].uri, "/abs/high.m3u8");
    }

    #[test]
    fn variant_choice() {
        let m = master();
        let uri = |c| m.choose(c).map(|v| v.uri.as_str());
        assert_eq!(uri(Choice::Highest), Some("/abs/high.m3u8"));
        assert_eq!(uri(Choice::Lowest), Some("low.m3u8"));
        assert_eq!(uri(Choice::MaxBandwidth(2_000_000)), Some("mid/index.m3u8"));
        assert_eq!(uri(Choice::MaxBandwidth(4_000_000)), Some("/abs/high.m3u8"));
        assert_eq!(
            uri(Choice::MaxBandwidth(1)),
            Some("low.m3u8"),
            "nothing fits: the lowest"
        );
        assert_eq!(uri(Choice::Index(1)), Some("low.m3u8"));
        assert_eq!(uri(Choice::Index(3)), None);
    }

    #[test]
    fn media_playlist_fields() {
        let text = "\u{feff}#EXTM3U\r\n#EXT-X-VERSION:3\r\n#EXT-X-TARGETDURATION:4\r\n\
#EXT-X-MEDIA-SEQUENCE:100\r\n# a comment\r\n#EXTINF:4.000,title\r\na.ts\r\n\
#EXTINF:3.5,\r\n#EXT-X-DISCONTINUITY\r\nb.ts?x=1\r\n#EXT-X-PROGRAM-DATE-TIME:2026-01-01T00:00:00Z\r\n\
#EXTINF:4,\r\nhttp://other.example/c.ts\r\n";
        let Playlist::Media(m) = parse(text).unwrap() else {
            panic!("expected media");
        };
        assert_eq!(m.target_duration, Duration::from_secs(4));
        assert_eq!(m.media_sequence, 100);
        assert!(!m.end_list);
        assert_eq!(m.unsupported, None);
        assert_eq!(m.next_sequence(), 103);
        let seqs: Vec<u64> = m.segments.iter().map(|s| s.sequence).collect();
        assert_eq!(seqs, [100, 101, 102]);
        assert_eq!(m.segments[1].duration, Duration::from_millis(3500));
        assert!(!m.segments[0].discontinuity);
        assert!(
            m.segments[1].discontinuity,
            "applies to the next segment only"
        );
        assert!(!m.segments[2].discontinuity);
        assert_eq!(m.segments[1].uri, "b.ts?x=1");
    }

    #[test]
    fn endlist_and_missing_target_duration() {
        let Playlist::Media(m) =
            parse("#EXTM3U\n#EXTINF:2.0,\na.ts\n#EXTINF:3.0,\nb.ts\n#EXT-X-ENDLIST\n").unwrap()
        else {
            panic!("expected media");
        };
        assert!(m.end_list);
        assert_eq!(m.target_duration, Duration::from_secs(3), "longest segment");
    }

    #[test]
    fn unsupported_features_are_flagged_not_rejected() {
        let aes = "#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXT-X-KEY:METHOD=AES-128,URI=\"k.key\",IV=0x01\n#EXTINF:4,\na.ts\n";
        let Playlist::Media(m) = parse(aes).unwrap() else {
            panic!("expected media");
        };
        assert_eq!(m.unsupported, Some("AES-128 encrypted segments"));

        let sample = "#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"k\"\n#EXTINF:4,\na.ts\n";
        let Playlist::Media(m) = parse(sample).unwrap() else {
            panic!("expected media");
        };
        assert_eq!(m.unsupported, Some("encrypted segments"));

        let none = "#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXT-X-KEY:METHOD=NONE\n#EXTINF:4,\na.ts\n";
        let Playlist::Media(m) = parse(none).unwrap() else {
            panic!("expected media");
        };
        assert_eq!(m.unsupported, None);

        let map =
            "#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:4,\na.m4s\n";
        let Playlist::Media(m) = parse(map).unwrap() else {
            panic!("expected media");
        };
        assert_eq!(m.unsupported, Some("fMP4 segments (EXT-X-MAP)"));
    }

    #[test]
    fn rejects_garbage() {
        assert_eq!(parse("<html>").unwrap_err(), ParseError::NotAPlaylist);
        assert_eq!(parse("").unwrap_err(), ParseError::NotAPlaylist);
        assert_eq!(parse("#EXTM3U\n").unwrap_err(), ParseError::Empty);
        assert!(matches!(
            parse("#EXTM3U\n#EXTINF:abc,\na.ts\n"),
            Err(ParseError::Invalid { tag: "EXTINF", .. })
        ));
        assert!(matches!(
            parse("#EXTM3U\n#EXTINF:-1,\na.ts\n"),
            Err(ParseError::Invalid { .. })
        ));
        assert!(matches!(
            parse("#EXTM3U\n#EXTINF:NaN,\na.ts\n"),
            Err(ParseError::Invalid { .. })
        ));
        assert!(matches!(
            parse("#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:-3\n#EXTINF:1,\na.ts\n"),
            Err(ParseError::Invalid { .. })
        ));
    }

    #[test]
    fn attribute_lists_honour_quotes() {
        let a = attributes("A=1,B=\"x,y=z\",C=3 ,d=4");
        assert_eq!(
            a,
            [
                ("A".to_owned(), "1".to_owned()),
                ("B".to_owned(), "x,y=z".to_owned()),
                ("C".to_owned(), "3".to_owned()),
                ("D".to_owned(), "4".to_owned()),
            ]
        );
        assert!(attributes("garbage").is_empty());
        assert_eq!(attributes("A=\"open").len(), 1);
    }
}
