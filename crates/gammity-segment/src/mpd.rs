//! The dynamic DASH manifest (MPD) for the segments of a [`CmafStore`](crate::cmaf::CmafStore).
//!
//! - `type="dynamic"` with `availabilityStartTime` (wall clock of timeline 0), `publishTime`,
//!   `minimumUpdatePeriod` (one segment), `timeShiftBufferDepth` (the window) and
//!   `suggestedPresentationDelay` (three segments, at most the window).
//! - One `Period` per [`Period`](crate::cmaf::Period) that still has segments in the window,
//!   with `start` on the timeline.
//! - One `AdaptationSet` per track: the video track, and every audio track on its own
//!   (audio tracks differ in language or codec, so they are not switchable
//!   representations of each other). Language from the PMT.
//! - `SegmentTemplate` with `$RepresentationID$/init.mp4` and `$RepresentationID$/$Number$.m4s`
//!   (the representation id is the track key) and a `SegmentTimeline` per track, in the
//!   track's timescale; `presentationTimeOffset` is the period start in that timescale.
//! - One text `AdaptationSet` per subtitle track and text format: WebVTT in fMP4 (`wvtt`)
//!   and/or TTML in fMP4 (`stpp`, IMSC1 text profile; [`MpdOptions::text_ttml`]), timescale
//!   90 kHz, with a `SegmentTimeline` of the subtitle segments of the period (they lag one
//!   segment behind the media, see [`crate::subtitles`]). The two formats of a track are
//!   separate representations (`sub0_{period}` and `sub0t_{period}`), so their URLs differ.
//! - `UTCTiming` with `urn:mpeg:dash:utc:direct:2014`: the server time is in the manifest
//!   itself (the manifest is never cached).
//!
//! URIs are relative, so the manifest works behind any path prefix; a query string (a
//! token) can be appended to every URI.

use std::fmt::Write as _;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::cmaf::{CmafSegment, Period, TrackInfo, TrackKind};
use crate::cutter::PTS_HZ;
use crate::subtitles::{SubtitleSegment, SubtitleTrack, stpp, wvtt};

/// Inputs of [`render`] besides the segments.
#[derive(Debug, Clone, Copy)]
pub struct MpdOptions<'a> {
    /// Target segment duration in seconds.
    pub segment_s: u32,
    /// Segments in the window.
    pub window: usize,
    /// Current time (`publishTime`, `UTCTiming`).
    pub now: SystemTime,
    /// Appended to every segment URI as is (for example `?token=abc`; empty for none).
    pub uri_suffix: &'a str,
    /// Subtitle tracks (a text adaptation set each per format).
    pub subtitle_tracks: &'a [SubtitleTrack],
    /// Offer the subtitle tracks as WebVTT in fMP4 (`wvtt`).
    pub text_wvtt: bool,
    /// Offer the subtitle tracks as TTML in fMP4 (`stpp`).
    pub text_ttml: bool,
    /// Subtitle segments (oldest first); a period lists those of its own segments.
    pub subtitle_segments: &'a [Arc<SubtitleSegment>],
    /// The URL of the ClearKey licence endpoint (relative to the manifest or absolute), written
    /// with [`Self::uri_suffix`] as the `dashif:laurl` of the ClearKey `ContentProtection` of
    /// encrypted periods (AD-67). `None` writes no licence URL.
    pub clearkey_licence: Option<&'a str>,
}

/// The format of a text representation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextFormat {
    /// WebVTT in fMP4 (`wvtt`).
    Wvtt,
    /// TTML in fMP4 (`stpp`).
    Ttml,
}

impl TextFormat {
    /// The codecs string.
    #[must_use]
    pub fn codecs(self) -> &'static str {
        match self {
            Self::Wvtt => wvtt::CODECS,
            Self::Ttml => stpp::CODECS,
        }
    }
}

/// The representation id (and path element) of the WebVTT representation of subtitle track
/// `name` in period `period`.
#[must_use]
pub fn subtitle_key(name: &str, period: u64) -> String {
    text_key(name, TextFormat::Wvtt, period)
}

/// The representation id (and path element) of subtitle track `name` in `format`:
/// `sub0_{period}` for WebVTT, `sub0t_{period}` for TTML.
#[must_use]
pub fn text_key(name: &str, format: TextFormat, period: u64) -> String {
    match format {
        TextFormat::Wvtt => format!("{name}_{period}"),
        TextFormat::Ttml => format!("{name}t_{period}"),
    }
}

/// Splits a WebVTT subtitle representation id into the track name and the period id.
#[must_use]
pub fn parse_subtitle_key(key: &str) -> Option<(&str, u64)> {
    match parse_text_key(key)? {
        (name, TextFormat::Wvtt, period) => Some((name, period)),
        (_, TextFormat::Ttml, _) => None,
    }
}

/// Splits a text representation id (`sub0_{period}`, `sub0t_{period}`) into the track name,
/// the format and the period id.
#[must_use]
pub fn parse_text_key(key: &str) -> Option<(&str, TextFormat, u64)> {
    let (name, period) = key.rsplit_once('_')?;
    let period = period.parse().ok()?;
    let (name, format) = match name.strip_suffix('t') {
        Some(n) => (n, TextFormat::Ttml),
        None => (name, TextFormat::Wvtt),
    };
    let n = name.strip_prefix("sub")?;
    if n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((name, format, period))
}

fn text_adaptation_set(
    out: &mut String,
    id: usize,
    track: &SubtitleTrack,
    format: TextFormat,
    period: &Period,
    segments: &[&Arc<SubtitleSegment>],
    suffix: &str,
) {
    let _ = write!(
        out,
        "    <AdaptationSet id=\"{id}\" contentType=\"text\" mimeType=\"application/mp4\" \
         segmentAlignment=\"true\""
    );
    if let Some(lang) = track.language_tag() {
        let _ = write!(out, " lang=\"{}\"", escape(&lang));
    }
    out.push_str(">\n");
    let role = if track.hearing_impaired
        || matches!(track.source, crate::subtitles::Source::Cea608 { .. })
    {
        "caption"
    } else {
        "subtitle"
    };
    let _ = writeln!(
        out,
        "      <Role schemeIdUri=\"urn:mpeg:dash:role:2011\" value=\"{role}\"/>"
    );
    let _ = writeln!(out, "      <Label>{}</Label>", escape(&track.label));
    let key = text_key(&track.name, format, period.id);
    let start_number = segments.first().map_or(0, |s| s.sequence);
    let suffix = escape(suffix);
    let _ = writeln!(
        out,
        "      <Representation id=\"{}\" codecs=\"{}\" bandwidth=\"1000\">",
        escape(&key),
        format.codecs()
    );
    let _ = writeln!(
        out,
        "        <SegmentTemplate timescale=\"{}\" presentationTimeOffset=\"{}\" \
         startNumber=\"{start_number}\" initialization=\"$RepresentationID$/init.mp4{suffix}\" \
         media=\"$RepresentationID$/$Number$.m4s{suffix}\">",
        wvtt::TIMESCALE,
        period.start_in(wvtt::TIMESCALE)
    );
    out.push_str("          <SegmentTimeline>\n");
    let mut runs: Vec<(u64, u64, u32)> = Vec::new();
    let mut next = None;
    for s in segments {
        match runs.last_mut() {
            Some((_, d, r)) if next == Some(s.local_start) && *d == s.duration_90k => *r += 1,
            _ => runs.push((s.local_start, s.duration_90k, 0)),
        }
        next = Some(s.local_start + s.duration_90k);
    }
    for (t, d, r) in runs {
        if r > 0 {
            let _ = writeln!(out, "            <S t=\"{t}\" d=\"{d}\" r=\"{r}\"/>");
        } else {
            let _ = writeln!(out, "            <S t=\"{t}\" d=\"{d}\"/>");
        }
    }
    out.push_str("          </SegmentTimeline>\n        </SegmentTemplate>\n");
    out.push_str("      </Representation>\n    </AdaptationSet>\n");
}

/// Formats a time as `xs:dateTime` in UTC with milliseconds (`2026-11-28T12:00:00.000Z`).
pub fn xs_datetime(t: SystemTime) -> String {
    let d = t.duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = d.as_secs() as i64;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Civil from days (Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60,
        d.subsec_millis()
    )
}

/// Formats seconds as an `xs:duration` (`PT4S`, `PT12.5S`).
pub fn xs_duration(secs: f64) -> String {
    let ms = (secs.max(0.0) * 1000.0).round() as u64;
    if ms.is_multiple_of(1000) {
        format!("PT{}S", ms / 1000)
    } else {
        let s = format!("{}.{:03}", ms / 1000, ms % 1000);
        format!("PT{}S", s.trim_end_matches('0'))
    }
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 { a } else { gcd(b, a % b) }
}

/// Peak bit rate of a track over the segments that have it.
fn bandwidth(track: usize, timescale: u32, segments: &[&Arc<CmafSegment>]) -> u64 {
    segments
        .iter()
        .filter_map(|s| s.fragments.get(track))
        .filter(|f| f.duration > 0)
        .map(|f| f.data.len() as u64 * 8 * u64::from(timescale) / f.duration)
        .max()
        .unwrap_or(0)
        .max(1000)
}

/// The `SegmentTimeline` entries (`t`, `d`, `r`) of a track.
fn timeline(track: usize, segments: &[&Arc<CmafSegment>]) -> Vec<(u64, u64, u32)> {
    let mut out: Vec<(u64, u64, u32)> = Vec::new();
    let mut next = None;
    for f in segments.iter().filter_map(|s| s.fragments.get(track)) {
        match out.last_mut() {
            Some((_, d, r)) if next == Some(f.base_time) && *d == f.duration => *r += 1,
            _ => out.push((f.base_time, f.duration, 0)),
        }
        next = Some(f.end());
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn adaptation_set(
    out: &mut String,
    id: usize,
    index: usize,
    track: &TrackInfo,
    period: &Period,
    segments: &[&Arc<CmafSegment>],
    suffix: &str,
    licence: Option<&str>,
) {
    adaptation_set_head(out, id, track);
    content_protection(out, period, licence, suffix);
    representation(
        out,
        index,
        track,
        period,
        segments,
        suffix,
        &track.key,
        "$RepresentationID$",
    );
    out.push_str("    </AdaptationSet>\n");
}

/// The `ContentProtection` elements of an adaptation set of an encrypted period (AD-67):
/// `mp4protection` with the scheme and `cenc:default_KID` (the key id of the init
/// segments' `tenc`), then one element per signalled system with its `cenc:pssh` (ClearKey:
/// also the `dashif:laurl` of `licence`; PlayReady: also `mspr:pro`). Nothing for a clear
/// period.
fn content_protection(out: &mut String, period: &Period, licence: Option<&str>, suffix: &str) {
    use crate::cmaf::encrypt::{DrmSystem, base64, uuid};
    let Some(enc) = &period.drm else {
        return;
    };
    // Keys of a key provider rotate on the wall clock (AD-67): the manifest names no key of
    // them (each fragment carries its own `pssh`), so no period key is looked at.
    let signalled =
        (!(enc.rotates() && enc.has_source())).then(|| enc.key_period(period.start_90k));
    let key_period = signalled.unwrap_or(0);
    // With rotating keys the manifest names no key: the key of each fragment is in its `seig`
    // group and `pssh` (players that read key ids from the manifest would not follow).
    let default_kid = match enc.kid(key_period) {
        Some(kid) if !enc.rotates() => format!(" cenc:default_KID=\"{}\"", uuid(&kid)),
        _ => String::new(),
    };
    let _ = writeln!(
        out,
        "      <ContentProtection schemeIdUri=\"urn:mpeg:dash:mp4protection:2011\" \
         value=\"{}\"{default_kid}/>",
        enc.scheme().as_str(),
    );
    for &system in enc.systems() {
        if system == DrmSystem::FairPlay {
            continue;
        }
        let pssh = signalled.and_then(|p| enc.pssh(system, p));
        if signalled.is_some() && pssh.is_none() {
            continue;
        }
        let _ = writeln!(
            out,
            "      <ContentProtection schemeIdUri=\"{}\" value=\"{}\">",
            system.dash_scheme(),
            system.dash_value()
        );
        // With rotating keys the `pssh` of each key comes in the fragments: a `pssh` in the
        // manifest would name only the first key, and players (Shaka) then ignore the ones in
        // the segments.
        if let Some(pssh) = pssh.filter(|_| !enc.rotates()) {
            let _ = writeln!(out, "        <cenc:pssh>{}</cenc:pssh>", base64(&pssh));
        }
        match system {
            DrmSystem::ClearKey => {
                if let Some(url) = licence {
                    let _ = writeln!(
                        out,
                        "        <dashif:laurl>{}</dashif:laurl>",
                        escape(&format!("{url}{suffix}"))
                    );
                }
            }
            DrmSystem::PlayReady => {
                if let Some(pro) = signalled.and_then(|p| enc.system_data(system, p)) {
                    let _ = writeln!(out, "        <mspr:pro>{}</mspr:pro>", base64(&pro));
                }
            }
            DrmSystem::Widevine | DrmSystem::FairPlay => {}
        }
        out.push_str("      </ContentProtection>\n");
    }
}

fn adaptation_set_head(out: &mut String, id: usize, track: &TrackInfo) {
    let kind = track.kind.as_str();
    let _ = write!(
        out,
        "    <AdaptationSet id=\"{id}\" contentType=\"{kind}\" mimeType=\"{kind}/mp4\" \
         segmentAlignment=\"true\""
    );
    if let Some(lang) = &track.language {
        let _ = write!(out, " lang=\"{}\"", escape(lang));
    }
    out.push_str(">\n");
}

/// One `Representation` of track `index` of `period`; its files are `{path}/init.mp4` and
/// `{path}/$Number$.m4s`.
#[allow(clippy::too_many_arguments)]
fn representation(
    out: &mut String,
    index: usize,
    track: &TrackInfo,
    period: &Period,
    segments: &[&Arc<CmafSegment>],
    suffix: &str,
    id: &str,
    path: &str,
) {
    representation_head(out, id, track, bandwidth(index, track.timescale, segments));
    let start_number = segments.first().map_or(0, |s| s.sequence);
    let suffix = escape(suffix);
    let path = escape(path);
    let _ = writeln!(
        out,
        "        <SegmentTemplate timescale=\"{}\" presentationTimeOffset=\"{}\" \
         startNumber=\"{start_number}\" initialization=\"{path}/init.mp4{suffix}\" \
         media=\"{path}/$Number$.m4s{suffix}\">",
        track.timescale,
        period.start_in(track.timescale)
    );
    out.push_str("          <SegmentTimeline>\n");
    for (t, d, r) in timeline(index, segments) {
        if r > 0 {
            let _ = writeln!(out, "            <S t=\"{t}\" d=\"{d}\" r=\"{r}\"/>");
        } else {
            let _ = writeln!(out, "            <S t=\"{t}\" d=\"{d}\"/>");
        }
    }
    out.push_str("          </SegmentTimeline>\n        </SegmentTemplate>\n");
    out.push_str("      </Representation>\n");
}

/// The start tag of a `Representation` of `track` (with its video or audio attributes and,
/// for audio, the `AudioChannelConfiguration`).
fn representation_head(out: &mut String, id: &str, track: &TrackInfo, bandwidth: u64) {
    let _ = write!(
        out,
        "      <Representation id=\"{}\" codecs=\"{}\" bandwidth=\"{}\"",
        escape(id),
        escape(&track.codecs),
        bandwidth
    );
    match track.kind {
        TrackKind::Video => {
            if let Some((w, h)) = track.entry.dimensions() {
                let _ = write!(out, " width=\"{w}\" height=\"{h}\"");
            }
            if let Some((sw, sh)) = track.entry.sar() {
                let _ = write!(out, " sar=\"{sw}:{sh}\"");
            }
            if track.frame_duration > 0 {
                let num = u64::from(track.timescale);
                let den = u64::from(track.frame_duration);
                let g = gcd(num, den).max(1);
                if den / g == 1 {
                    let _ = write!(out, " frameRate=\"{}\"", num / g);
                } else {
                    let _ = write!(out, " frameRate=\"{}/{}\"", num / g, den / g);
                }
            }
            out.push_str(">\n");
        }
        TrackKind::Audio => {
            if let Some(rate) = track.sample_rate() {
                let _ = write!(out, " audioSamplingRate=\"{rate}\"");
            }
            out.push_str(">\n");
            if let Some(ch) = track.channels() {
                let _ = writeln!(
                    out,
                    "        <AudioChannelConfiguration schemeIdUri=\
                     \"urn:mpeg:dash:23003:3:audio_channel_configuration:2011\" value=\"{ch}\"/>"
                );
            }
        }
    }
}

/// A further member of an ABR ladder in a manifest ([`render_ladder`]).
#[derive(Debug, Clone, Copy)]
pub struct LadderMember<'a> {
    /// Stream id of the member: its files are below `v/{stream}/` and its representation
    /// ids are `{stream}.{track key}`.
    pub stream: &'a str,
    /// Its window of segments, oldest first.
    pub segments: &'a [Arc<CmafSegment>],
}

/// Renders the manifest for `segments` (oldest first, as returned by
/// [`CmafStore::playlist_segments`](crate::cmaf::CmafStore::playlist_segments)).
pub fn render(segments: &[Arc<CmafSegment>], opts: &MpdOptions<'_>) -> String {
    render_with(segments, opts, &|_, _| String::new())
}

/// [`render`] with extra elements at the start of every `Period` (an SCTE-35
/// `EventStream`): `period_head` gets the period and its listed segments and returns whole
/// lines (or nothing).
pub fn render_with(
    segments: &[Arc<CmafSegment>],
    opts: &MpdOptions<'_>,
    period_head: &dyn Fn(&Period, &[&Arc<CmafSegment>]) -> String,
) -> String {
    render_ladder(segments, &[], opts, period_head)
}

/// The manifest of an ABR ladder (AD-36): the periods and tracks of `segments` (the owning
/// output, the first member), plus one more `Representation` per further member in the
/// video adaptation set (`segmentAlignment="true"`: the members are cut on one grid,
/// numbered alike and share one timeline). A member is listed in a period with its segments
/// of that period's range (those of its newest period there); a member without such
/// segments is left out of that period. Audio and text adaptation sets are those of
/// the owning output. Without further members this is exactly [`render_with`].
pub fn render_ladder(
    segments: &[Arc<CmafSegment>],
    members: &[LadderMember<'_>],
    opts: &MpdOptions<'_>,
    period_head: &dyn Fn(&Period, &[&Arc<CmafSegment>]) -> String,
) -> String {
    render_inner(segments, members, opts, period_head, None)
}

/// The periods of another output spliced in after the segments of a manifest
/// ([`render_spliced`]): the notice stream of the per-viewer limit, for a viewer whose
/// session was switched to it.
#[derive(Debug, Clone, Copy)]
pub struct Splice<'a> {
    /// The other output's segments from the splice point on, oldest first.
    pub segments: &'a [Arc<CmafSegment>],
    /// The start of the splice point on the other output's 90 kHz timeline.
    pub from_90k: u64,
    /// Where the splice point lies on the manifest's timeline, in seconds (the end of the
    /// manifest's own last segment).
    pub at_secs: f64,
    /// The manifest's `availabilityStartTime` (kept when its own segments are gone).
    pub availability_start: SystemTime,
    /// The directory of the other output's files, relative to the manifest (`notice`):
    /// its representations are `{dir}.{track key}` with files below `{dir}/{track key}/`.
    pub dir: &'a str,
}

/// [`render_with`] for `segments` (the manifest's own, up to the splice point) followed by
/// the periods of `splice`: one `Period` per period of the other output, id `{dir}{id}`, the
/// first starting at [`Splice::at_secs`] with the `presentationTimeOffset` of the splice
/// point, the later ones as far after it as on the other output's timeline. They carry the
/// other output's video and audio tracks (no text tracks, no event streams).
pub fn render_spliced(
    segments: &[Arc<CmafSegment>],
    opts: &MpdOptions<'_>,
    period_head: &dyn Fn(&Period, &[&Arc<CmafSegment>]) -> String,
    splice: &Splice<'_>,
) -> String {
    render_inner(segments, &[], opts, period_head, Some(splice))
}

/// The spliced periods of [`render_spliced`].
fn spliced_periods(out: &mut String, splice: &Splice<'_>, suffix: &str, licence: Option<&str>) {
    let mut i = 0;
    while i < splice.segments.len() {
        let period = &splice.segments[i].period;
        let group: Vec<&Arc<CmafSegment>> = splice.segments[i..]
            .iter()
            .take_while(|s| Arc::ptr_eq(&s.period, period))
            .collect();
        i += group.len();
        // The first period starts at the splice point: its offset is the splice point's.
        let from = period.start_90k.max(splice.from_90k);
        let mut shown = Period::clone(period);
        shown.start_90k = from;
        let start = splice.at_secs + (from - splice.from_90k) as f64 / PTS_HZ as f64;
        let _ = writeln!(
            out,
            "  <Period id=\"{}{}\" start=\"{}\">",
            escape(splice.dir),
            period.id,
            xs_duration(start)
        );
        for (index, track) in shown.tracks.iter().enumerate() {
            adaptation_set_head(out, index + 1, track);
            content_protection(out, &shown, licence, suffix);
            representation(
                out,
                index,
                track,
                &shown,
                &group,
                suffix,
                &format!("{}.{}", splice.dir, track.key),
                &format!("{}/{}", splice.dir, track.key),
            );
            out.push_str("    </AdaptationSet>\n");
        }
        out.push_str("  </Period>\n");
    }
}

fn render_inner(
    segments: &[Arc<CmafSegment>],
    members: &[LadderMember<'_>],
    opts: &MpdOptions<'_>,
    period_head: &dyn Fn(&Period, &[&Arc<CmafSegment>]) -> String,
    splice: Option<&Splice<'_>>,
) -> String {
    let mut out = String::with_capacity(2048 + segments.len() * 200);
    let ast = match splice {
        Some(s) => s.availability_start,
        None => segments.last().map_or(opts.now, |s| s.availability_start),
    };
    let segment_s = f64::from(opts.segment_s.max(1));
    let depth = segment_s * opts.window.max(1) as f64;
    let delay = (segment_s * 3.0).min(depth);
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    // The namespaces of the `ContentProtection` children, when a period is encrypted.
    let drm_ns = if segments
        .iter()
        .chain(splice.map(|s| s.segments).unwrap_or_default())
        .any(|s| s.period.drm.is_some())
    {
        " xmlns:cenc=\"urn:mpeg:cenc:2013\" xmlns:dashif=\"https://dashif.org/CPS\" \
         xmlns:mspr=\"urn:microsoft:playready\""
    } else {
        ""
    };
    let _ = writeln!(
        out,
        "<MPD xmlns=\"urn:mpeg:dash:schema:mpd:2011\"{drm_ns} \
         profiles=\"urn:mpeg:dash:profile:isoff-live:2011\" type=\"dynamic\" \
         availabilityStartTime=\"{}\" publishTime=\"{}\" minimumUpdatePeriod=\"{}\" \
         minBufferTime=\"{}\" timeShiftBufferDepth=\"{}\" suggestedPresentationDelay=\"{}\">",
        xs_datetime(ast),
        xs_datetime(opts.now),
        xs_duration(segment_s),
        xs_duration(segment_s),
        xs_duration(depth),
        xs_duration(delay),
    );
    let mut i = 0;
    while i < segments.len() {
        let period = &segments[i].period;
        let group: Vec<&Arc<CmafSegment>> = segments[i..]
            .iter()
            .take_while(|s| Arc::ptr_eq(&s.period, period))
            .collect();
        i += group.len();
        let _ = writeln!(
            out,
            "  <Period id=\"p{}\" start=\"{}\">",
            period.id,
            xs_duration(period.start_secs())
        );
        out.push_str(&period_head(period, &group));
        let first = group.first().map_or(0, |s| s.sequence);
        let last = group.last().map_or(0, |s| s.sequence);
        for (index, track) in period.tracks.iter().enumerate() {
            if members.is_empty() || track.kind != TrackKind::Video {
                adaptation_set(
                    &mut out,
                    index + 1,
                    index,
                    track,
                    period,
                    &group,
                    opts.uri_suffix,
                    opts.clearkey_licence,
                );
                continue;
            }
            adaptation_set_head(&mut out, index + 1, track);
            content_protection(&mut out, period, opts.clearkey_licence, opts.uri_suffix);
            representation(
                &mut out,
                index,
                track,
                period,
                &group,
                opts.uri_suffix,
                &track.key,
                &track.key,
            );
            for m in members {
                // The member's segments of this period's range, of its newest period there (a
                // member that joined later started its own period later; the timeline is the
                // same, so they are placed with this period's offset).
                let in_range: Vec<&Arc<CmafSegment>> = m
                    .segments
                    .iter()
                    .filter(|s| (first..=last).contains(&s.sequence))
                    .collect();
                let Some(newest) = in_range.last().map(|s| s.period.id) else {
                    continue;
                };
                let theirs: Vec<&Arc<CmafSegment>> = in_range
                    .into_iter()
                    .filter(|s| s.period.id == newest)
                    .collect();
                let Some((i, t)) = theirs.first().and_then(|s| {
                    s.period
                        .tracks
                        .iter()
                        .enumerate()
                        .find(|(_, t)| t.kind == TrackKind::Video)
                }) else {
                    continue;
                };
                representation(
                    &mut out,
                    i,
                    t,
                    period,
                    &theirs,
                    opts.uri_suffix,
                    &format!("{}.{}", m.stream, t.key),
                    &format!("v/{}/{}", m.stream, t.key),
                );
            }
            out.push_str("    </AdaptationSet>\n");
        }
        let texts: Vec<&Arc<SubtitleSegment>> = opts
            .subtitle_segments
            .iter()
            .filter(|s| (first..=last).contains(&s.sequence))
            .collect();
        if !texts.is_empty() {
            let formats = [
                (opts.text_wvtt, TextFormat::Wvtt),
                (opts.text_ttml, TextFormat::Ttml),
            ];
            let mut id = period.tracks.len() + 1;
            for (_, format) in formats.into_iter().filter(|(on, _)| *on) {
                for track in opts.subtitle_tracks {
                    text_adaptation_set(
                        &mut out,
                        id,
                        track,
                        format,
                        period,
                        &texts,
                        opts.uri_suffix,
                    );
                    id += 1;
                }
            }
        }
        out.push_str("  </Period>\n");
    }
    if let Some(splice) = splice {
        spliced_periods(&mut out, splice, opts.uri_suffix, opts.clearkey_licence);
    }
    let _ = writeln!(
        out,
        "  <UTCTiming schemeIdUri=\"urn:mpeg:dash:utc:direct:2014\" value=\"{}\"/>",
        xs_datetime(opts.now)
    );
    out.push_str("</MPD>\n");
    out
}

/// The `SegmentTimeline` entries (`t`, `d`, `r`) of the segments of an archive period in
/// `timescale`: each segment from its start on the archive timeline, lasting until the next
/// one starts (the last one: its indexed duration).
fn archive_timeline(
    segments: &[crate::archive_playlist::Fmp4Segment],
    timescale: u32,
) -> Vec<(u64, u64, u32)> {
    use crate::cmaf::archive::time_in;
    let mut out: Vec<(u64, u64, u32)> = Vec::new();
    for (i, s) in segments.iter().enumerate() {
        let t = time_in(s.time_90k, timescale);
        let own = time_in(u64::from(s.duration_90k), timescale);
        let d = segments
            .get(i + 1)
            .map(|n| time_in(n.time_90k, timescale).saturating_sub(t))
            .filter(|d| *d > 0)
            .unwrap_or(own);
        match out.last_mut() {
            Some((lt, ld, r)) if *lt + *ld * (u64::from(*r) + 1) == t && *ld == d => *r += 1,
            _ => out.push((t, d, 0)),
        }
    }
    out
}

/// Renders the manifest of an fMP4 catch-up (AD-68): `type="static"` for a closed range
/// (VOD, with `mediaPresentationDuration`), else `type="dynamic"` with the Unix epoch plus
/// [`Fmp4Manifest::delay_s`] as `availabilityStartTime` (so the periods start at their
/// wall-clock time and the manifest stays valid while it grows). One `Period` per archive
/// period, one `AdaptationSet` per track as in the live manifest, and a `SegmentList` per
/// representation: the fragments are named by their wall-clock start
/// (`{track}/{start_ms}.m4s`), which no `SegmentTemplate` can express, with a
/// `SegmentTimeline` on the archive timeline and `presentationTimeOffset` at the period's
/// first segment. Encrypted periods get the `ContentProtection` elements of the live manifest
/// (without a ClearKey licence URL).
///
/// [`Fmp4Manifest`]: crate::archive_playlist::Fmp4Manifest
#[must_use]
pub fn render_archive(m: &crate::archive_playlist::Fmp4Manifest<'_>) -> String {
    use crate::archive_playlist::{
        ArchivePlaylistKind, fmp4_bandwidth, fragment_init_uri, fragment_uri,
    };
    use crate::cmaf::archive::time_in;
    let segments: usize = m.periods.iter().map(|p| p.segments.len()).sum();
    let mut out = String::with_capacity(2048 + segments * (80 + m.uri_suffix.len()) * 2);
    let target = m.target_s() as f64;
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    let drm_ns = if m.periods.iter().any(|p| p.first.period.drm.is_some()) {
        " xmlns:cenc=\"urn:mpeg:cenc:2013\" xmlns:dashif=\"https://dashif.org/CPS\" \
         xmlns:mspr=\"urn:microsoft:playready\""
    } else {
        ""
    };
    let dynamic = m.kind != ArchivePlaylistKind::Vod;
    if dynamic {
        let ast = UNIX_EPOCH + std::time::Duration::from_secs(m.delay_s);
        let _ = writeln!(
            out,
            "<MPD xmlns=\"urn:mpeg:dash:schema:mpd:2011\"{drm_ns} \
             profiles=\"urn:mpeg:dash:profile:isoff-live:2011\" type=\"dynamic\" \
             availabilityStartTime=\"{}\" publishTime=\"{}\" minimumUpdatePeriod=\"{}\" \
             minBufferTime=\"{}\" timeShiftBufferDepth=\"{}\" suggestedPresentationDelay=\"{}\">",
            xs_datetime(ast),
            xs_datetime(m.now),
            xs_duration(target),
            xs_duration(target),
            xs_duration(m.depth_s.max(target)),
            xs_duration((target * 3.0).min(m.depth_s.max(target))),
        );
    } else {
        let total: f64 = m.periods.iter().map(|p| p.duration_s()).sum();
        let _ = writeln!(
            out,
            "<MPD xmlns=\"urn:mpeg:dash:schema:mpd:2011\"{drm_ns} \
             profiles=\"urn:mpeg:dash:profile:isoff-live:2011\" type=\"static\" \
             mediaPresentationDuration=\"{}\" minBufferTime=\"{}\">",
            xs_duration(total),
            xs_duration(target),
        );
    }
    let suffix = escape(m.uri_suffix);
    for p in m.periods {
        let period = &p.first.period;
        let from = p.from_ms();
        if dynamic {
            let _ = writeln!(
                out,
                "  <Period id=\"p{from}\" start=\"{}\">",
                xs_duration(p.start_s)
            );
        } else {
            let _ = writeln!(
                out,
                "  <Period id=\"p{from}\" start=\"{}\" duration=\"{}\">",
                xs_duration(p.start_s),
                xs_duration(p.duration_s())
            );
        }
        for (index, track) in period.tracks.iter().enumerate() {
            adaptation_set_head(&mut out, index + 1, track);
            content_protection(&mut out, period, None, m.uri_suffix);
            representation_head(&mut out, &track.name, track, fmp4_bandwidth(p, index));
            let name = escape(&track.name);
            let _ = writeln!(
                out,
                "        <SegmentList timescale=\"{}\" presentationTimeOffset=\"{}\">",
                track.timescale,
                time_in(period.start_90k, track.timescale)
            );
            let _ = writeln!(
                out,
                "          <Initialization sourceURL=\"{name}/{}{suffix}\"/>",
                fragment_init_uri(from)
            );
            out.push_str("          <SegmentTimeline>\n");
            for (t, d, r) in archive_timeline(p.segments, track.timescale) {
                if r > 0 {
                    let _ = writeln!(out, "            <S t=\"{t}\" d=\"{d}\" r=\"{r}\"/>");
                } else {
                    let _ = writeln!(out, "            <S t=\"{t}\" d=\"{d}\"/>");
                }
            }
            out.push_str("          </SegmentTimeline>\n");
            for s in p.segments {
                let _ = writeln!(
                    out,
                    "          <SegmentURL media=\"{name}/{}{suffix}\"/>",
                    fragment_uri(s.start_ms)
                );
            }
            out.push_str("        </SegmentList>\n      </Representation>\n    </AdaptationSet>\n");
        }
        out.push_str("  </Period>\n");
    }
    if dynamic {
        let _ = writeln!(
            out,
            "  <UTCTiming schemeIdUri=\"urn:mpeg:dash:utc:direct:2014\" value=\"{}\"/>",
            xs_datetime(m.now)
        );
    }
    out.push_str("</MPD>\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn formats_times() {
        let t = UNIX_EPOCH + Duration::from_millis(1_764_331_200_123);
        assert_eq!(xs_datetime(t), "2025-11-28T12:00:00.123Z");
        assert_eq!(xs_datetime(UNIX_EPOCH), "1970-01-01T00:00:00.000Z");
        let leap = UNIX_EPOCH + Duration::from_secs(951_782_400); // 2000-02-29
        assert_eq!(xs_datetime(leap), "2000-02-29T00:00:00.000Z");
        assert_eq!(xs_duration(4.0), "PT4S");
        assert_eq!(xs_duration(12.5), "PT12.5S");
        assert_eq!(xs_duration(0.04), "PT0.04S");
    }

    fn audio_period(drm: Option<crate::cmaf::encrypt::Encryptor>) -> Arc<Period> {
        use crate::cmaf::audio::AudioConfig;
        use crate::cmaf::boxes::SampleEntry;
        Arc::new(Period {
            id: 100,
            ordinal: 0,
            start_90k: 0,
            tracks: vec![TrackInfo {
                name: "audio0".into(),
                key: "audio0_100".into(),
                kind: TrackKind::Audio,
                pid: 0x101,
                codecs: "mp4a.40.2".into(),
                timescale: 48_000,
                language: None,
                entry: SampleEntry::Audio {
                    config: AudioConfig::Aac {
                        asc: [0x11, 0x90],
                        object_type: 2,
                    },
                    sample_rate: 48_000,
                    channels: 2,
                },
                frame_duration: 0,
                init: bytes::Bytes::from_static(b"init"),
            }],
            drm: drm.map(|e| crate::cmaf::encrypt::SharedEncryptor(Arc::new(e))),
        })
    }

    fn segment(period: &Arc<Period>) -> Arc<CmafSegment> {
        Arc::new(CmafSegment {
            sequence: 100,
            period: Arc::clone(period),
            fragments: vec![crate::cmaf::TrackFragment {
                data: bytes::Bytes::from_static(&[0; 100]),
                base_time: 0,
                duration: 192_000,
                samples: 1,
                source_dts: 0,
            }],
            start_90k: 0,
            duration_90k: 360_000,
            availability_start: UNIX_EPOCH,
            key_period: None,
            key_uri: None,
            drm_period: period.drm.as_ref().map(|_| 0),
        })
    }

    fn opts(licence: Option<&str>) -> MpdOptions<'_> {
        MpdOptions {
            segment_s: 4,
            window: 5,
            now: UNIX_EPOCH + Duration::from_secs(10),
            uri_suffix: "?t=1&u=2",
            subtitle_tracks: &[],
            text_wvtt: false,
            text_ttml: false,
            subtitle_segments: &[],
            clearkey_licence: licence,
        }
    }

    #[test]
    fn a_spliced_manifest_goes_on_with_the_periods_of_the_other_output() {
        let old = audio_period(None);
        let ours = vec![segment(&old)];
        // The other output: a period that started before the splice point (at 1 s) and
        // segments from 9 s (its timeline) on, then a period of its own at 13 s.
        let mut theirs_period = Period::clone(&audio_period(None));
        theirs_period.id = 500;
        theirs_period.start_90k = 90_000;
        theirs_period.tracks[0].key = "audio0_500".into();
        let theirs_period = Arc::new(theirs_period);
        let mut second = Period::clone(&theirs_period);
        second.id = 502;
        second.start_90k = 13 * 90_000;
        second.tracks[0].key = "audio0_502".into();
        let second = Arc::new(second);
        let at = |period: &Arc<Period>, sequence: u64, secs: u64| {
            let mut s = CmafSegment::clone(&segment(period));
            s.sequence = sequence;
            s.start_90k = secs * 90_000;
            s.fragments[0].base_time = secs * 48_000;
            s.availability_start = UNIX_EPOCH + Duration::from_secs(99);
            Arc::new(s)
        };
        let notice = vec![
            at(&theirs_period, 500, 9),
            at(&theirs_period, 501, 11),
            at(&second, 502, 13),
        ];
        let splice = Splice {
            segments: &notice,
            from_90k: 9 * 90_000,
            at_secs: 4.0,
            availability_start: UNIX_EPOCH,
            dir: "notice",
        };
        let xml = render_spliced(&ours, &opts(None), &|_, _| String::new(), &splice);
        well_formed(&xml);
        assert!(xml.contains("availabilityStartTime=\"1970-01-01T00:00:00.000Z\""));
        assert!(xml.contains("<Period id=\"p100\" start=\"PT0S\">"), "{xml}");
        // The first spliced period starts where ours ends, with the offset of the splice
        // point; the next one 4 s later, as on the other output's timeline.
        assert!(
            xml.contains("<Period id=\"notice500\" start=\"PT4S\">"),
            "{xml}"
        );
        assert!(xml.contains("presentationTimeOffset=\"432000\""), "{xml}");
        assert!(
            xml.contains("<Period id=\"notice502\" start=\"PT8S\">"),
            "{xml}"
        );
        assert!(xml.contains("presentationTimeOffset=\"624000\""), "{xml}");
        assert!(xml.contains("<Representation id=\"notice.audio0_500\""));
        assert!(xml.contains(
            "initialization=\"notice/audio0_500/init.mp4?t=1&amp;u=2\" \
             media=\"notice/audio0_500/$Number$.m4s?t=1&amp;u=2\""
        ));
        assert!(xml.contains("startNumber=\"500\""));
        // Without segments of its own the manifest keeps its availability start time.
        let xml = render_spliced(&[], &opts(None), &|_, _| String::new(), &splice);
        well_formed(&xml);
        assert!(!xml.contains("p100"));
        assert!(xml.contains("availabilityStartTime=\"1970-01-01T00:00:00.000Z\""));
    }

    /// The manifest is well-formed XML (every element closed, namespaces declared).
    fn well_formed(xml: &str) {
        let mut reader = quick_xml::Reader::from_str(xml);
        let mut depth = 0i32;
        loop {
            match reader.read_event() {
                Ok(quick_xml::events::Event::Start(_)) => depth += 1,
                Ok(quick_xml::events::Event::End(_)) => depth -= 1,
                Ok(quick_xml::events::Event::Eof) => break,
                Ok(_) => {}
                Err(e) => panic!("{e}: {xml}"),
            }
        }
        assert_eq!(depth, 0, "{xml}");
    }

    #[test]
    fn encrypted_periods_get_content_protection() {
        use crate::cmaf::encrypt::{Scheme, test_encryptor};
        let p = audio_period(Some(test_encryptor(Scheme::Cenc, 1, 0)));
        let xml = render(&[segment(&p)], &opts(Some("clearkey")));
        well_formed(&xml);
        assert!(xml.contains(
            "<MPD xmlns=\"urn:mpeg:dash:schema:mpd:2011\" xmlns:cenc=\"urn:mpeg:cenc:2013\" \
             xmlns:dashif=\"https://dashif.org/CPS\" xmlns:mspr=\"urn:microsoft:playready\" "
        ));
        let expected = "      <ContentProtection schemeIdUri=\"urn:mpeg:dash:mp4protection:2011\" \
             value=\"cenc\" cenc:default_KID=\"01010101-0101-0101-0101-010101010101\"/>\n\
             \x20     <ContentProtection schemeIdUri=\"urn:uuid:e2719d58-a985-b3c9-781a-b030af78d30e\" \
             value=\"ClearKey1.0\">\n\
             \x20       <cenc:pssh>AAAANHBzc2gBAAAAEHfv7MCyTQKs4zweUuL7SwAAAAEBAQEBAQEBAQEBAQEBAQEBAAAAAA==</cenc:pssh>\n\
             \x20       <dashif:laurl>clearkey?t=1&amp;u=2</dashif:laurl>\n\
             \x20     </ContentProtection>\n\
             \x20     <ContentProtection schemeIdUri=\"urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed\" \
             value=\"Widevine\">\n\
             \x20       <cenc:pssh>AAAAInBzc2gAAAAA7e+LqXnWSs6jyCfc1R0h7QAAAAIIAQ==</cenc:pssh>\n\
             \x20     </ContentProtection>\n\
             \x20     <ContentProtection schemeIdUri=\"urn:uuid:9a04f079-9840-4286-ab92-e65be0885f95\" \
             value=\"MSPR 2.0\">\n\
             \x20       <cenc:pssh>AAAAInBzc2gAAAAAmgTweZhAQoarkuZb4IhflQAAAAKquw==</cenc:pssh>\n\
             \x20       <mspr:pro>qrs=</mspr:pro>\n\
             \x20     </ContentProtection>\n\
             \x20     <Representation id=\"audio0_100\"";
        assert!(xml.contains(expected), "{xml}");
        // cbcs, no licence URL.
        let p = audio_period(Some(test_encryptor(Scheme::Cbcs, 1, 0)));
        let xml = render(&[segment(&p)], &opts(None));
        well_formed(&xml);
        assert!(xml.contains("value=\"cbcs\" cenc:default_KID="), "{xml}");
        assert!(!xml.contains("laurl"), "{xml}");
        // Rotating keys: the manifest names no key (no default_KID, no pssh), so players take
        // the key of each fragment from its pssh; the licence URL stays.
        let p = audio_period(Some(test_encryptor(Scheme::Cenc, 2, 4)));
        let xml = render(&[segment(&p)], &opts(Some("clearkey")));
        well_formed(&xml);
        assert!(
            xml.contains("mp4protection:2011\" value=\"cenc\"/>"),
            "{xml}"
        );
        assert!(
            !xml.contains("default_KID") && !xml.contains("cenc:pssh"),
            "{xml}"
        );
        assert!(xml.contains("<dashif:laurl>"), "{xml}");
        // A clear manifest is unchanged: no namespaces, no protection.
        let xml = render(&[segment(&audio_period(None))], &opts(Some("clearkey")));
        assert!(!xml.contains("cenc") && !xml.contains("ContentProtection"));
    }

    /// Keys from a key provider (CPIX): the provider's `pssh` boxes as they came (PlayReady
    /// version 1 with the key id), the PlayReady object from the PlayReady box, and nothing
    /// for FairPlay (an HLS-only system).
    #[test]
    fn provider_keys_signal_widevine_and_playready_golden() {
        use crate::cmaf::boxes::pssh_box;
        use crate::cmaf::encrypt::{
            ContentKey, DrmSystem, MapSource, PLAYREADY_SYSTEM_ID, PeriodKey, Scheme,
            WIDEVINE_SYSTEM_ID, source_encryptor,
        };
        let key = PeriodKey::new(
            ContentKey::new([3; 16], [4; 16]),
            vec![
                (
                    DrmSystem::Widevine,
                    pssh_box(&WIDEVINE_SYSTEM_ID, &[], &[0x12, 3]),
                ),
                (
                    DrmSystem::PlayReady,
                    pssh_box(&PLAYREADY_SYSTEM_ID, &[[3; 16]], &[0xaa, 3]),
                ),
            ],
            vec![(DrmSystem::FairPlay, "skd://x/3".into())],
            None,
        );
        let enc = source_encryptor(
            Scheme::Cbcs,
            0,
            vec![
                DrmSystem::Widevine,
                DrmSystem::PlayReady,
                DrmSystem::FairPlay,
            ],
            MapSource::new(vec![(0, key)]),
            [0; 16],
        );
        enc.prepare(0).unwrap();
        let p = audio_period(Some(enc));
        let xml = render(&[segment(&p)], &opts(None));
        well_formed(&xml);
        let expected = "      <ContentProtection schemeIdUri=\"urn:mpeg:dash:mp4protection:2011\" \
             value=\"cbcs\" cenc:default_KID=\"03030303-0303-0303-0303-030303030303\"/>\n\
             \x20     <ContentProtection schemeIdUri=\"urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed\" \
             value=\"Widevine\">\n\
             \x20       <cenc:pssh>AAAAInBzc2gAAAAA7e+LqXnWSs6jyCfc1R0h7QAAAAISAw==</cenc:pssh>\n\
             \x20     </ContentProtection>\n\
             \x20     <ContentProtection schemeIdUri=\"urn:uuid:9a04f079-9840-4286-ab92-e65be0885f95\" \
             value=\"MSPR 2.0\">\n\
             \x20       <cenc:pssh>AAAANnBzc2gBAAAAmgTweZhAQoarkuZb4IhflQAAAAEDAwMDAwMDAwMDAwMDAwMDAAAAAqoD</cenc:pssh>\n\
             \x20       <mspr:pro>qgM=</mspr:pro>\n\
             \x20     </ContentProtection>\n\
             \x20     <Representation id=\"audio0_100\"";
        assert!(xml.contains(expected), "{xml}");
        assert!(
            !xml.contains("FairPlay") && !xml.contains("94ce86fb"),
            "{xml}"
        );
    }

    /// Rotating keys of a key provider (wall-clock periods): the manifest still names every
    /// DASH system, without a key (no default_KID, no pssh, no mspr:pro), whatever periods
    /// were prepared.
    #[test]
    fn rotating_provider_keys_signal_systems_without_a_key() {
        use crate::cmaf::encrypt::{DrmSystem, MapSource, Scheme, source_encryptor};
        let enc = source_encryptor(
            Scheme::Cenc,
            60,
            vec![
                DrmSystem::Widevine,
                DrmSystem::PlayReady,
                DrmSystem::FairPlay,
            ],
            MapSource::new(Vec::new()),
            [0; 16],
        );
        let p = audio_period(Some(enc));
        let xml = render(&[segment(&p)], &opts(None));
        well_formed(&xml);
        assert!(
            xml.contains("mp4protection:2011\" value=\"cenc\"/>"),
            "{xml}"
        );
        assert!(xml.contains("value=\"Widevine\">"), "{xml}");
        assert!(xml.contains("value=\"MSPR 2.0\">"), "{xml}");
        assert!(
            !xml.contains("cenc:pssh") && !xml.contains("mspr:pro") && !xml.contains("default_KID"),
            "{xml}"
        );
        assert!(!xml.contains("FairPlay"), "{xml}");
    }
}
