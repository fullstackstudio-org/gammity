//! Validation of the `variants` of HLS and DASH outputs: ABR ladders (AD-36, task 13.9).

use std::collections::HashSet;

use super::Validator;
use crate::model::{Config, HlsContainer, Input, Output, OutputDrm, Stream};

/// The transcoder that feeds `stream`: the one of its first enabled input by priority, when
/// that is a `transcode` input (the outputs of such a stream cut on the ladder's grid).
fn ladder_transcoder(stream: &Stream) -> Option<&str> {
    stream
        .inputs
        .iter()
        .enumerate()
        .filter(|(_, i)| i.enabled())
        .min_by_key(|(n, i)| {
            let position = u32::try_from(*n + 1).unwrap_or(u32::MAX);
            (i.priority().unwrap_or(position), *n)
        })
        .and_then(|(_, i)| match i {
            Input::Transcode(t) => Some(t.transcoder.as_str()),
            _ => None,
        })
}

/// What a ladder output needs from the outputs of its variants.
#[derive(Clone, Copy)]
enum Kind {
    Hls(HlsContainer),
    Dash,
}

impl Kind {
    fn label(self) -> &'static str {
        match self {
            Self::Hls(HlsContainer::Ts) => "HLS output with TS segments",
            Self::Hls(HlsContainer::Fmp4) => "HLS output with fMP4 segments",
            Self::Dash => "DASH output",
        }
    }

    /// `(segment_s, split_at_cues, drm)` of the first enabled output of `stream` of this kind
    /// (the one a ladder serves as the variant).
    fn matching(self, stream: &Stream) -> Option<(u32, bool, Option<&OutputDrm>)> {
        stream.outputs.iter().find_map(|o| match (o, self) {
            (Output::Hls(h), Self::Hls(c)) if h.enabled && h.container == c => {
                Some((h.segment_s, h.split_at_cues, h.drm.as_ref()))
            }
            (Output::Dash(d), Self::Dash) if d.enabled => {
                Some((d.segment_s, d.split_at_cues, d.drm.as_ref()))
            }
            _ => None,
        })
    }
}

/// A `drm` for a message.
fn describe_drm(drm: Option<&OutputDrm>) -> String {
    match drm {
        None => "no drm".to_owned(),
        Some(d) => format!(
            "drm {{ provider {:?}, scheme {}, systems [{}], rotate_s {} }}",
            d.provider,
            d.scheme.as_str(),
            d.systems
                .iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(", "),
            d.rotate_s
        ),
    }
}

impl Validator {
    /// `variants` of every HLS and DASH output, and `open_gop` of the transcoders whose
    /// renditions are listed in a ladder.
    pub(super) fn ladders(&mut self, c: &Config) {
        let mut ladder_transcoders: HashSet<&str> = HashSet::new();
        for (si, s) in c.streams.iter().enumerate() {
            for (oi, o) in s.outputs.iter().enumerate() {
                let (kind, variants, segment_s, split, drm) = match o {
                    Output::Hls(h) => (
                        Kind::Hls(h.container),
                        &h.variants,
                        h.segment_s,
                        h.split_at_cues,
                        h.drm.as_ref(),
                    ),
                    Output::Dash(d) => (
                        Kind::Dash,
                        &d.variants,
                        d.segment_s,
                        d.split_at_cues,
                        d.drm.as_ref(),
                    ),
                    _ => continue,
                };
                if variants.is_empty() {
                    continue;
                }
                let base = format!("streams[{si}].outputs[{oi}].variants");
                let own = ladder_transcoder(s);
                if let Some(t) = own {
                    ladder_transcoders.insert(t);
                }
                if matches!(kind, Kind::Dash) && own.is_none() {
                    self.error(
                        &base,
                        "a DASH ladder must be fed by a transcoder: this stream's first input \
                         must be a transcode input",
                    );
                }
                let mut seen = HashSet::new();
                for (vi, v) in variants.iter().enumerate() {
                    let path = format!("{base}[{vi}]");
                    if v == &s.id {
                        self.error(
                            &path,
                            "names this output's own stream, which is always listed",
                        );
                        continue;
                    }
                    if !seen.insert(v.as_str()) {
                        self.error(&path, format!("stream {v:?} is listed twice"));
                        continue;
                    }
                    let Some(vs) = c.stream(v) else {
                        let message = self.unknown_stream(v);
                        self.error(&path, message);
                        continue;
                    };
                    let Some((their_segment_s, their_split, their_drm)) = kind.matching(vs) else {
                        self.error(
                            &path,
                            format!("stream {v:?} has no enabled {}", kind.label()),
                        );
                        continue;
                    };
                    if their_drm != drm {
                        // A member without the same protection is a clear (or differently
                        // keyed) rendition inside a protected ladder.
                        self.error(
                            &path,
                            format!(
                                "the {} of stream {v:?} has {}, this output {}: ladder members \
                                 must use the same drm (provider, scheme, systems, rotate_s)",
                                kind.label(),
                                describe_drm(their_drm),
                                describe_drm(drm)
                            ),
                        );
                    }
                    let theirs = ladder_transcoder(vs);
                    if let Some(t) = theirs {
                        ladder_transcoders.insert(t);
                    }
                    let aligned = own.is_some() && own == theirs;
                    match kind {
                        Kind::Dash if !aligned => self.error(
                            &path,
                            format!(
                                "stream {v:?} is not a rendition of the transcoder that feeds \
                                 this stream: DASH representations must be aligned"
                            ),
                        ),
                        Kind::Hls(_) if !aligned => self.warn(
                            &path,
                            format!(
                                "stream {v:?} is not a rendition of the transcoder that feeds \
                                 this stream: its keyframes and segments are not aligned with \
                                 the other variants (players may stall when they switch)"
                            ),
                        ),
                        _ => {}
                    }
                    if aligned && their_segment_s != segment_s {
                        let message = format!(
                            "the {} of stream {v:?} has segment_s {their_segment_s}, this \
                             output {segment_s}: ladder members must use the same segment length",
                            kind.label()
                        );
                        match kind {
                            Kind::Dash => self.error(&path, message),
                            Kind::Hls(_) => self.warn(&path, message),
                        }
                    }
                    if aligned && their_split != split {
                        self.warn(
                            &path,
                            format!(
                                "the {} of stream {v:?} has split_at_cues {their_split}, this \
                                 output {split}: members that split at cues and members that do \
                                 not cut differently and are numbered apart, so they are not \
                                 aligned around cues",
                                kind.label()
                            ),
                        );
                    }
                }
            }
        }
        for (ti, t) in c.transcoders.iter().enumerate() {
            if !ladder_transcoders.contains(t.id.as_str()) {
                continue;
            }
            let profile = t.profile.as_deref().and_then(|p| c.transcode_profile(p));
            if t.open_gop.or(profile.and_then(|p| p.open_gop)) == Some(true) {
                self.error(
                    &format!("transcoders[{ti}].open_gop"),
                    "open GOPs are not allowed for a transcoder whose renditions form an ABR \
                     ladder (variants): every segment must start with a keyframe",
                );
            }
        }
    }
}
