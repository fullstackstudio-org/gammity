//! API forms of the quality monitoring state (`gammity_output::quality`).

use gammity_output::quality::{
    IncidentKind, LoudnessState, QualityLevel, QualitySnapshot, TrackSnapshot,
};

use crate::dto::{
    LufsPoint, LufsSeries, QualityBadge, QualityCounts, QualityIncident, QualityInfo, QualityState,
    QualityTrack, StreamQualityReport,
};

/// The DTO form of a level.
#[must_use]
pub fn state(level: QualityLevel) -> QualityState {
    match level {
        QualityLevel::Unavailable => QualityState::Unavailable,
        QualityLevel::Black => QualityState::Black,
        QualityLevel::Frozen => QualityState::Frozen,
        QualityLevel::Silent => QualityState::Silent,
        QualityLevel::Loud => QualityState::Loud,
        QualityLevel::Quiet => QualityState::Quiet,
        QualityLevel::Ok => QualityState::Ok,
    }
}

/// Since when the current level holds.
fn since(s: &QualitySnapshot) -> Option<u64> {
    match s.level {
        QualityLevel::Black => s.black_since_ms,
        QualityLevel::Frozen => s.frozen_since_ms,
        QualityLevel::Silent => s.silent_since_ms,
        QualityLevel::Loud | QualityLevel::Quiet => s.loudness_since_ms,
        QualityLevel::Ok | QualityLevel::Unavailable => None,
    }
}

/// The stream table badge.
#[must_use]
pub fn badge(s: &QualitySnapshot) -> QualityBadge {
    QualityBadge {
        state: state(s.level),
        since_ms: since(s),
    }
}

fn round(v: Option<f64>) -> Option<f64> {
    v.filter(|x| x.is_finite())
        .map(|x| (x * 10.0).round() / 10.0)
}

fn loudness(l: LoudnessState) -> String {
    l.as_str().to_owned()
}

fn track(t: &TrackSnapshot) -> QualityTrack {
    QualityTrack {
        pid: t.pid,
        language: t.language.clone(),
        codec: t.codec.clone(),
        silent_since_ms: t.silent_since_ms,
        momentary_lufs: round(t.momentary_lufs),
        short_term_lufs: round(t.short_term_lufs),
        integrated_lufs: round(t.integrated_lufs),
        true_peak_dbtp: round(t.true_peak_dbtp),
        loudness: loudness(t.loudness),
        loudness_since_ms: t.loudness_since_ms,
    }
}

fn counts(s: &QualitySnapshot) -> QualityCounts {
    QualityCounts {
        black: s.count(IncidentKind::Black),
        freeze: s.count(IncidentKind::Freeze),
        silence: s.count(IncidentKind::Silence),
        loudness: s.count(IncidentKind::Loudness),
    }
}

/// The state in the stream status.
#[must_use]
pub fn info(s: &QualitySnapshot) -> QualityInfo {
    QualityInfo {
        state: state(s.level),
        reason: s.reason.clone(),
        video: video_mode(s),
        audio: audio_mode(s),
        video_pid: s.video_pid,
        black_since_ms: s.black_since_ms,
        frozen_since_ms: s.frozen_since_ms,
        silent_since_ms: s.silent_since_ms,
        loudness_since_ms: s.loudness_since_ms,
        tracks: s.tracks.iter().map(track).collect(),
        incidents_total: counts(s),
        dropped_chunks: s.dropped_chunks,
        restarts: s.restarts,
    }
}

fn video_mode(s: &QualitySnapshot) -> String {
    use gammity_config::model::VideoCheck as V;
    match s.video {
        V::Off => "off",
        V::Keyframes => "keyframes",
        V::Full => "full",
    }
    .to_owned()
}

fn audio_mode(s: &QualitySnapshot) -> String {
    use gammity_config::model::AudioCheck as A;
    match s.audio {
        A::Off => "off",
        A::Silence => "silence",
        A::Loudness => "loudness",
    }
    .to_owned()
}

/// `GET /streams/{id}/quality`.
#[must_use]
pub fn report(stream: &str, s: &QualitySnapshot) -> StreamQualityReport {
    StreamQualityReport {
        stream: stream.to_owned(),
        quality: info(s),
        incidents: s
            .incidents
            .iter()
            .map(|i| QualityIncident {
                kind: i.kind.as_str().to_owned(),
                pid: i.pid,
                loudness: i.loudness.map(loudness),
                started_ms: i.started_ms,
                ended_ms: i.ended_ms,
                detail: i.detail.clone(),
            })
            .collect(),
        loudness_history: s
            .tracks
            .iter()
            .map(|t| LufsSeries {
                pid: t.pid,
                points: t
                    .history
                    .iter()
                    .map(|&(at_ms, lufs)| LufsPoint {
                        at_ms,
                        lufs: lufs.map(|v| (f64::from(v) * 10.0).round() / 10.0),
                    })
                    .collect(),
            })
            .collect(),
        target_lufs: s.target_lufs,
        tolerance_lu: s.tolerance_lu,
    }
}
