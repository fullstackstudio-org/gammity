//! Multivariant HLS playlists of ABR ladders (AD-36): the variants, measured from their
//! segments, and the playlist that lists them from the highest bandwidth to the lowest.
//!
//! - TS ([`render_ts_master`]): every variant is a TS media playlist with its audio muxed
//!   in; the subtitle renditions (if any) are those of the output that owns the playlist.
//! - fMP4 ([`render_cmaf_master`]): every variant is the video playlist of a member; the
//!   audio renditions (every audio track and language) are those of the first member (the
//!   output that owns the playlist), shared by all variants through the group `aud`.
//!
//! `BANDWIDTH` is the peak bit rate over the segments of the window, `AVERAGE-BANDWIDTH`
//! the mean (bytes over duration), and the variants are ordered by the mean (it settles
//! faster than the peak after a start); `CODECS`, `RESOLUTION` and `FRAME-RATE` come from the
//! decoder configurations of the newest segment.

use std::fmt::Write as _;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use crate::cmaf::{CmafSegment, Packaged, Packager, PackagerConfig, TrackInfo, TrackKind};
use crate::cutter::{PTS_HZ, Segment};
use crate::hls_playlist::{SUBTITLE_GROUP, cmaf_playlist_name, subtitle_renditions};
use crate::store::StoredSegment;
use crate::subtitles::SubtitleTrack;

/// What a variant's decoder configurations say about it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct VariantInfo {
    /// RFC 6381 codecs: the video (or main) track first, then the first audio track.
    pub codecs: Vec<String>,
    /// Width and height of the video.
    pub resolution: Option<(u32, u32)>,
    /// Frames per second of the video.
    pub frame_rate: Option<f64>,
}

impl VariantInfo {
    /// The facts of the main track (video, else the first audio track) of a track list, plus
    /// the codec of the first audio track when `with_audio`.
    fn of_tracks(tracks: &[TrackInfo], with_audio: bool) -> Option<Self> {
        let main = tracks
            .iter()
            .find(|t| t.kind == TrackKind::Video)
            .or_else(|| tracks.first())?;
        let mut codecs = vec![main.codecs.clone()];
        if with_audio
            && main.kind == TrackKind::Video
            && let Some(a) = tracks.iter().find(|t| t.kind == TrackKind::Audio)
        {
            codecs.push(a.codecs.clone());
        }
        Some(Self {
            codecs,
            resolution: main.entry.dimensions(),
            frame_rate: (main.kind == TrackKind::Video && main.frame_duration > 0)
                .then(|| f64::from(main.timescale) / f64::from(main.frame_duration)),
        })
    }

    /// The facts of a clear TS segment: it is remuxed once to read its decoder
    /// configurations. `None` when the program cannot be remuxed (MPEG-2 video: the
    /// variant is then listed without `CODECS`).
    #[must_use]
    pub fn from_ts(segment: &Segment) -> Option<Self> {
        let mut packager = Packager::new(PackagerConfig {
            target: Duration::from_secs(6),
        });
        match packager.push(segment, 0, SystemTime::now()) {
            Packaged::Segment(s) => Self::of_tracks(&s.period.tracks, true),
            _ => None,
        }
    }
}

/// One variant of a ladder's multivariant playlist.
#[derive(Debug, Clone, PartialEq)]
pub struct LadderVariant {
    /// URI of its media playlist, relative to the multivariant playlist.
    pub uri: String,
    /// Peak bit rate (bit/s).
    pub bandwidth: u64,
    /// Mean bit rate (bit/s).
    pub average_bandwidth: u64,
    /// What its decoder configurations say (`None`: not known).
    pub info: Option<VariantInfo>,
}

/// `(peak, mean)` bit rate of a run of `(bytes, duration in timescale units)`. The peak
/// leaves out segments shorter than half the longest one (a partial first segment after a
/// start or a discontinuity says little about the rate).
fn rates(items: impl Iterator<Item = (u64, u64)>, timescale: u64) -> (u64, u64) {
    let items: Vec<(u64, u64)> = items.filter(|(_, d)| *d > 0).collect();
    let longest = items.iter().map(|(_, d)| *d).max().unwrap_or(0);
    let (mut peak, mut bytes, mut duration) = (0_u64, 0_u64, 0_u64);
    for &(b, d) in &items {
        if d * 2 >= longest {
            peak = peak.max(b * 8 * timescale / d);
        }
        bytes += b;
        duration += d;
    }
    let mean = (bytes * 8 * timescale).checked_div(duration).unwrap_or(0);
    (peak.max(1000), mean.max(1000))
}

/// The variant of a TS output: its media playlist `uri` and its window of segments.
#[must_use]
pub fn ts_variant(
    uri: String,
    segments: &[Arc<StoredSegment>],
    info: Option<VariantInfo>,
) -> LadderVariant {
    let (bandwidth, average_bandwidth) = rates(
        segments
            .iter()
            .map(|s| (s.len() as u64, s.segment.duration_90k)),
        PTS_HZ,
    );
    LadderVariant {
        uri,
        bandwidth,
        average_bandwidth,
        info,
    }
}

/// `(peak, mean)` bit rate of the track with logical name `name` over `segments`.
fn track_rates(segments: &[Arc<CmafSegment>], name: &str) -> Option<(u64, u64)> {
    let mut timescale = None;
    let items: Vec<(u64, u64)> = segments
        .iter()
        .filter_map(|s| {
            let (i, t) = s.period.track_named(name)?;
            timescale = Some(u64::from(t.timescale));
            s.fragments
                .get(i)
                .map(|f| (f.data.len() as u64, f.duration))
        })
        .collect();
    Some(rates(items.into_iter(), timescale?))
}

/// The main track's name of a member (video, else the first audio track).
fn main_track(latest: &CmafSegment) -> Option<&TrackInfo> {
    let tracks = &latest.period.tracks;
    tracks
        .iter()
        .find(|t| t.kind == TrackKind::Video)
        .or_else(|| tracks.first())
}

/// The variant of an fMP4 member: the playlist of its main track (`{prefix}video.m3u8`),
/// measured over its window of `segments` (oldest first, not empty).
#[must_use]
pub fn cmaf_variant(prefix: &str, segments: &[Arc<CmafSegment>]) -> Option<LadderVariant> {
    let latest = segments.last()?;
    let main = main_track(latest)?;
    let (bandwidth, average_bandwidth) = track_rates(segments, &main.name)?;
    Some(LadderVariant {
        uri: format!("{prefix}{}", cmaf_playlist_name(&main.name)),
        bandwidth,
        average_bandwidth,
        info: VariantInfo::of_tracks(std::slice::from_ref(main), false),
    })
}

fn sort(variants: &mut [LadderVariant]) {
    variants.sort_by(|a, b| {
        b.average_bandwidth
            .cmp(&a.average_bandwidth)
            .then(b.bandwidth.cmp(&a.bandwidth))
    });
}

fn stream_inf(out: &mut String, v: &LadderVariant, extra: &str, uri_suffix: &str) {
    let _ = write!(
        out,
        "#EXT-X-STREAM-INF:BANDWIDTH={},AVERAGE-BANDWIDTH={}",
        v.bandwidth, v.average_bandwidth
    );
    if let Some(info) = &v.info {
        if !info.codecs.is_empty() {
            let _ = write!(out, ",CODECS=\"{}\"", info.codecs.join(","));
        }
        if let Some((w, h)) = info.resolution {
            let _ = write!(out, ",RESOLUTION={w}x{h}");
        }
        if let Some(fps) = info.frame_rate {
            let _ = write!(out, ",FRAME-RATE={fps:.3}");
        }
    }
    let _ = writeln!(out, "{extra}\n{}{uri_suffix}", v.uri);
}

/// The multivariant playlist of a TS ladder: `variants` (in any order; listed from the
/// highest bandwidth down), the subtitle renditions `subs` of the owning output.
#[must_use]
pub fn render_ts_master(
    mut variants: Vec<LadderVariant>,
    subs: &[SubtitleTrack],
    uri_suffix: &str,
) -> String {
    sort(&mut variants);
    let mut out = String::from("#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-INDEPENDENT-SEGMENTS\n");
    out.push_str(&subtitle_renditions(subs, uri_suffix));
    let extra = if subs.is_empty() {
        String::new()
    } else {
        format!(",SUBTITLES=\"{SUBTITLE_GROUP}\"")
    };
    for v in &variants {
        stream_inf(&mut out, v, &extra, uri_suffix);
    }
    out
}

/// The multivariant playlist of an fMP4 ladder. `own` is the window of the owning output
/// (the first member): its audio tracks are the audio renditions of every variant.
/// `variants` are the members' video variants ([`cmaf_variant`]), the owning output's own
/// included. `None` when `own` is empty.
#[must_use]
pub fn render_cmaf_master(
    own: &[Arc<CmafSegment>],
    mut variants: Vec<LadderVariant>,
    subs: &[SubtitleTrack],
    uri_suffix: &str,
) -> Option<String> {
    let latest = own.last()?;
    let period = &latest.period;
    let audio: Vec<&TrackInfo> = period
        .tracks
        .iter()
        .filter(|t| t.kind == TrackKind::Audio)
        .collect();
    let has_video = period.tracks.iter().any(|t| t.kind == TrackKind::Video);
    let with_audio = has_video && !audio.is_empty();
    let mut out = String::from("#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-INDEPENDENT-SEGMENTS\n");
    out.push_str(&crate::hls_playlist::session_keys(latest, uri_suffix));
    out.push_str(&subtitle_renditions(subs, uri_suffix));
    let (mut audio_peak, mut audio_mean) = (0, 0);
    if with_audio {
        for (n, t) in audio.iter().enumerate() {
            let name = t.language.clone().unwrap_or_else(|| t.name.clone());
            let _ = write!(
                out,
                "#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aud\",NAME=\"{name}\""
            );
            if let Some(lang) = &t.language {
                let _ = write!(out, ",LANGUAGE=\"{lang}\"");
            }
            let default = if n == 0 { "YES" } else { "NO" };
            let _ = write!(out, ",DEFAULT={default},AUTOSELECT=YES");
            if let Some(ch) = t.channels() {
                let _ = write!(out, ",CHANNELS=\"{ch}\"");
            }
            let _ = writeln!(out, ",URI=\"{}{uri_suffix}\"", cmaf_playlist_name(&t.name));
            if let Some((peak, mean)) = track_rates(own, &t.name) {
                audio_peak = audio_peak.max(peak);
                audio_mean = audio_mean.max(mean);
            }
        }
    }
    let mut extra = String::new();
    if with_audio {
        extra.push_str(",AUDIO=\"aud\"");
    }
    if !subs.is_empty() {
        let _ = write!(extra, ",SUBTITLES=\"{SUBTITLE_GROUP}\"");
    }
    for v in &mut variants {
        if with_audio {
            v.bandwidth += audio_peak;
            v.average_bandwidth += audio_mean;
            if let Some(info) = v.info.as_mut() {
                info.codecs.push(audio[0].codecs.clone());
            }
        }
    }
    sort(&mut variants);
    for v in &variants {
        stream_inf(&mut out, v, &extra, uri_suffix);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn variant(uri: &str, peak: u64, codecs: &str, res: (u32, u32)) -> LadderVariant {
        LadderVariant {
            uri: uri.to_owned(),
            bandwidth: peak,
            average_bandwidth: peak * 9 / 10,
            info: Some(VariantInfo {
                codecs: codecs.split(',').map(str::to_owned).collect(),
                resolution: Some(res),
                frame_rate: Some(25.0),
            }),
        }
    }

    #[test]
    fn ts_master_lists_the_variants_from_high_to_low() {
        let text = render_ts_master(
            vec![
                variant(
                    "v/low/media.m3u8",
                    800_000,
                    "avc1.42c01e,mp4a.40.2",
                    (640, 360),
                ),
                variant(
                    "media.m3u8",
                    5_000_000,
                    "avc1.640028,mp4a.40.2",
                    (1920, 1080),
                ),
                LadderVariant {
                    uri: "v/src/media.m3u8".to_owned(),
                    bandwidth: 2_000_000,
                    average_bandwidth: 1_500_000,
                    info: None,
                },
            ],
            &[],
            "?token=t",
        );
        assert_eq!(
            text,
            "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-INDEPENDENT-SEGMENTS\n\
             #EXT-X-STREAM-INF:BANDWIDTH=5000000,AVERAGE-BANDWIDTH=4500000,\
             CODECS=\"avc1.640028,mp4a.40.2\",RESOLUTION=1920x1080,FRAME-RATE=25.000\n\
             media.m3u8?token=t\n\
             #EXT-X-STREAM-INF:BANDWIDTH=2000000,AVERAGE-BANDWIDTH=1500000\n\
             v/src/media.m3u8?token=t\n\
             #EXT-X-STREAM-INF:BANDWIDTH=800000,AVERAGE-BANDWIDTH=720000,\
             CODECS=\"avc1.42c01e,mp4a.40.2\",RESOLUTION=640x360,FRAME-RATE=25.000\n\
             v/low/media.m3u8?token=t\n"
        );
    }

    #[test]
    fn rates_are_peak_and_mean() {
        let (peak, mean) = rates([(1000_u64, 90_000_u64), (3000, 90_000)].into_iter(), 90_000);
        assert_eq!(peak, 24_000);
        assert_eq!(mean, 16_000);
        // A short segment does not make the peak.
        let (peak, _) = rates([(5000_u64, 9_000_u64), (3000, 90_000)].into_iter(), 90_000);
        assert_eq!(peak, 24_000);
        assert_eq!(rates(std::iter::empty(), 90_000), (1000, 1000));
    }
}
