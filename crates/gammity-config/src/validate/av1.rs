//! Outputs of streams fed by an AV1 rendition (task 13.10): what cannot carry AV1 is refused,
//! what few players or servers take is warned about.

use super::Validator;
use crate::model::{Config, HlsContainer, Input, Output, Stream, Video, VideoCodec};

/// The id of an enabled `transcode` input of `stream` whose rendition is encoded as AV1.
fn av1_input<'a>(c: &Config, stream: &'a Stream) -> Option<&'a str> {
    stream.inputs.iter().filter(|i| i.enabled()).find_map(|i| {
        let Input::Transcode(t) = i else {
            return None;
        };
        let transcoder = c.transcoders.iter().find(|x| x.id == t.transcoder)?;
        let profile = transcoder
            .profile
            .as_deref()
            .and_then(|p| c.transcode_profile(p));
        let renditions = crate::profile::renditions_lenient(
            &transcoder.renditions,
            profile,
            &transcoder.rendition_overrides,
        );
        renditions
            .iter()
            .find(|r| r.id == t.rendition)
            .is_some_and(|r| matches!(&r.video, Video::Encode(v) if v.codec == VideoCodec::Av1))
            .then_some(t.id.as_str())
    })
}

impl Validator {
    /// The outputs of streams with an AV1 rendition as input.
    pub(super) fn av1_outputs(&mut self, c: &Config) {
        for (si, s) in c.streams.iter().enumerate() {
            let Some(input) = av1_input(c, s) else {
                continue;
            };
            for (oi, o) in s.outputs.iter().enumerate() {
                if !o.enabled() {
                    continue;
                }
                let path = format!("streams[{si}].outputs[{oi}]");
                match o {
                    Output::Hls(h) if h.drm.is_some() => self.error(
                        &format!("{path}.drm"),
                        format!(
                            "input {input:?} is AV1, which gammity cannot encrypt (common \
                             encryption of AV1 is not supported): leave drm out or encode \
                             H.264 or HEVC"
                        ),
                    ),
                    Output::Dash(d) if d.drm.is_some() => self.error(
                        &format!("{path}.drm"),
                        format!(
                            "input {input:?} is AV1, which gammity cannot encrypt (common \
                             encryption of AV1 is not supported): leave drm out or encode \
                             H.264 or HEVC"
                        ),
                    ),
                    Output::Hls(h) if h.container == HlsContainer::Ts => self.warn(
                        &format!("{path}.container"),
                        format!(
                            "input {input:?} is AV1: few players read AV1 in TS segments \
                             (Safari, hls.js and ffmpeg do not); use container \"fmp4\""
                        ),
                    ),
                    Output::Rtsp(_) => self.error(
                        &path,
                        format!(
                            "input {input:?} is AV1, which the RTSP server cannot send (H.264 \
                             and H.265 only)"
                        ),
                    ),
                    Output::Rtmp(_) => self.warn(
                        &path,
                        format!(
                            "input {input:?} is AV1: it goes out over enhanced RTMP (av01), \
                             which the server must accept (YouTube does; many servers and \
                             players take H.264 only)"
                        ),
                    ),
                    Output::Preview(_) => self.warn(
                        &path,
                        format!(
                            "input {input:?} is AV1: ffmpeg does not read AV1 in MPEG-TS, so \
                             no preview images are made"
                        ),
                    ),
                    _ => {}
                }
            }
        }
    }
}
