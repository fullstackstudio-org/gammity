//! HLS checks: an own media playlist parser, segment downloads and per-segment durations
//! measured with `ffprobe -show_packets`.

use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// One segment entry of a media playlist.
#[derive(Debug, Clone, PartialEq)]
pub struct PlaylistSegment {
    /// `#EXTINF` duration in seconds.
    pub duration: f64,
    /// The URI line.
    pub uri: String,
    /// Preceded by `#EXT-X-DISCONTINUITY`.
    pub discontinuity: bool,
}

/// A parsed HLS media playlist.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MediaPlaylist {
    /// `#EXT-X-VERSION`.
    pub version: u32,
    /// `#EXT-X-TARGETDURATION`.
    pub target_duration: u64,
    /// `#EXT-X-MEDIA-SEQUENCE`.
    pub media_sequence: u64,
    /// `#EXT-X-DISCONTINUITY-SEQUENCE` (0 when absent).
    pub discontinuity_sequence: u64,
    /// The segments in order.
    pub segments: Vec<PlaylistSegment>,
    /// `#EXT-X-ENDLIST` seen.
    pub endlist: bool,
}

/// Parses a media playlist strictly: panics on anything malformed.
pub fn parse_playlist(text: &str) -> MediaPlaylist {
    let mut lines = text.lines();
    assert_eq!(
        lines.next(),
        Some("#EXTM3U"),
        "playlist must start with #EXTM3U"
    );
    let mut p = MediaPlaylist::default();
    let mut pending: Option<(f64, bool)> = None;
    let mut discontinuity = false;
    for line in lines {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let num = |prefix: &str| -> Option<u64> {
            line.strip_prefix(prefix).map(|v| v.parse().expect(line))
        };
        if let Some(v) = num("#EXT-X-VERSION:") {
            p.version = u32::try_from(v).unwrap();
        } else if let Some(v) = num("#EXT-X-TARGETDURATION:") {
            p.target_duration = v;
        } else if let Some(v) = num("#EXT-X-MEDIA-SEQUENCE:") {
            p.media_sequence = v;
        } else if let Some(v) = num("#EXT-X-DISCONTINUITY-SEQUENCE:") {
            p.discontinuity_sequence = v;
        } else if line == "#EXT-X-DISCONTINUITY" {
            discontinuity = true;
        } else if line == "#EXT-X-ENDLIST" {
            p.endlist = true;
        } else if let Some(v) = line.strip_prefix("#EXTINF:") {
            let (d, _title) = v.split_once(',').expect("EXTINF needs a comma");
            let (_, decimals) = d.split_once('.').expect("EXTINF with decimals");
            assert_eq!(decimals.len(), 3, "EXTINF with 3 decimals: {line}");
            pending = Some((d.parse().expect(line), std::mem::take(&mut discontinuity)));
        } else if [
            "#EXT-X-PROGRAM-DATE-TIME:",
            "#EXT-X-DATERANGE:",
            "#EXT-X-CUE-OUT",
            "#EXT-X-CUE-IN",
        ]
        .iter()
        .any(|t| line.starts_with(t))
        {
            // SCTE-35 ad markers (`ad_markers`); checked by the tests that turn them on.
        } else if line.starts_with("#EXT-X-SERVER-CONTROL:") {
            // Delta playlist support (`CAN-SKIP-UNTIL`); this client never asks for a skip.
        } else if line.starts_with('#') {
            panic!("unexpected tag {line}");
        } else {
            let (duration, discontinuity) = pending.take().expect("URI without EXTINF");
            p.segments.push(PlaylistSegment {
                duration,
                uri: line.to_owned(),
                discontinuity,
            });
        }
    }
    assert!(pending.is_none(), "EXTINF without URI");
    p
}

/// Response of [`get`].
#[derive(Debug)]
pub struct Reply {
    /// Status code.
    pub status: u16,
    /// Raw header block.
    pub head: String,
    /// Body.
    pub body: Vec<u8>,
}

impl Reply {
    /// A header value (case-insensitive name).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.head.lines().find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.trim().eq_ignore_ascii_case(name).then(|| v.trim())
        })
    }
}

/// A complete `GET` with a `User-Agent`, read until the server closes.
pub async fn get(port: u16, path: &str, user_agent: &str) -> std::io::Result<Reply> {
    get_with(port, path, user_agent, &[]).await
}

/// Like [`get`], with extra request headers.
pub async fn get_with(
    port: u16,
    path: &str,
    user_agent: &str,
    headers: &[(&str, &str)],
) -> std::io::Result<Reply> {
    let mut s = TcpStream::connect(("127.0.0.1", port)).await?;
    let extra: String = headers
        .iter()
        .map(|(k, v)| format!("{k}: {v}\r\n"))
        .collect();
    s.write_all(
        format!(
            "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nUser-Agent: {user_agent}\r\n{extra}{}Connection: close\r\n\r\n",
            if headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("authorization")) {
                String::new()
            } else {
                crate::auth::header_for(path)
            }
        )
        .as_bytes(),
    )
    .await?;
    let mut raw = Vec::new();
    tokio::time::timeout(Duration::from_secs(20), s.read_to_end(&mut raw))
        .await
        .map_err(|_| std::io::Error::other("timeout"))??;
    let end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| std::io::Error::other("no head"))?;
    let head = String::from_utf8_lossy(&raw[..end]).into_owned();
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| std::io::Error::other("bad status"))?;
    Ok(Reply {
        status,
        head,
        body: raw[end + 4..].to_vec(),
    })
}

/// Polls the playlist until it lists at least `min_segments` segments and returns it.
pub async fn wait_playlist(
    port: u16,
    path: &str,
    min_segments: usize,
    timeout: Duration,
) -> (Reply, MediaPlaylist) {
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(r) = get(port, path, "gammity-e2e").await
            && r.status == 200
        {
            let p = parse_playlist(&String::from_utf8_lossy(&r.body));
            if p.segments.len() >= min_segments {
                return (r, p);
            }
        }
        assert!(
            Instant::now() < deadline,
            "playlist {path} did not list {min_segments} segments within {timeout:?}"
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// Video timing of one segment file as ffprobe sees it: the first PTS and the end of the last
/// frame (largest PTS plus its duration), in seconds, and the number of video packets.
pub fn ffprobe_video_span(path: &Path) -> (f64, f64, usize) {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_packets",
            "-show_entries",
            "packet=pts_time,duration_time",
            "-of",
            "csv=p=0",
        ])
        .arg(path)
        .output()
        .expect("run ffprobe");
    assert!(
        out.status.success(),
        "ffprobe failed on {}: {}",
        path.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    let mut first = f64::MAX;
    let mut end = f64::MIN;
    let mut n = 0;
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let mut f = line.split(',');
        let (Some(pts), Some(dur)) = (f.next(), f.next()) else {
            continue;
        };
        let (Ok(pts), Ok(dur)) = (pts.trim().parse::<f64>(), dur.trim().parse::<f64>()) else {
            continue;
        };
        first = first.min(pts);
        end = end.max(pts + dur);
        n += 1;
    }
    (first, end, n)
}

/// Generates a test clip with ffmpeg: `seconds` of 25 fps H.264 (a keyframe every second)
/// and AAC, as MPEG-TS.
pub fn generate_clip(path: &Path, seconds: u32) {
    let status = Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
        ])
        .arg(format!("testsrc=duration={seconds}:size=320x180:rate=25"))
        .args(["-f", "lavfi", "-i"])
        .arg(format!("sine=frequency=440:duration={seconds}"))
        .args([
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-g",
            "25",
            "-keyint_min",
            "25",
            "-sc_threshold",
            "0",
            "-b:v",
            "300k",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-b:a",
            "64k",
            "-f",
            "mpegts",
        ])
        .arg(path)
        .status()
        .expect("run ffmpeg");
    assert!(status.success(), "ffmpeg could not generate the clip");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_live_playlist() {
        let p = parse_playlist(
            "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:4\n#EXT-X-MEDIA-SEQUENCE:7\n\
             #EXT-X-DISCONTINUITY-SEQUENCE:1\n#EXTINF:4.000,\n7.ts\n#EXT-X-DISCONTINUITY\n\
             #EXTINF:3.960,\n8.ts?token=a\n",
        );
        assert_eq!(p.version, 3);
        assert_eq!(p.target_duration, 4);
        assert_eq!(p.media_sequence, 7);
        assert_eq!(p.discontinuity_sequence, 1);
        assert_eq!(p.segments.len(), 2);
        assert!(!p.segments[0].discontinuity);
        assert!(p.segments[1].discontinuity);
        assert_eq!(p.segments[1].uri, "8.ts?token=a");
        assert!((p.segments[1].duration - 3.96).abs() < 1e-9);
        assert!(!p.endlist);
    }
}
