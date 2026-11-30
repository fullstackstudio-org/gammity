//! Outputs: one MPEG-TS per rendition on a unix socket, with stable muxer settings.

use std::collections::BTreeMap;

use super::{BuildError, MAX_SOCKET_PATH, OutputTarget};
use crate::profile::ResolvedTranscoder;

/// Matches every rendition of the transcoder with its target and checks the targets.
pub(super) fn resolve_targets<'a>(
    t: &ResolvedTranscoder,
    outputs: &'a [OutputTarget],
) -> Result<BTreeMap<String, &'a OutputTarget>, BuildError> {
    let mut map = BTreeMap::new();
    for rendition in &t.renditions {
        let target = outputs
            .iter()
            .find(|o| o.rendition == rendition.id)
            .ok_or_else(|| BuildError::MissingOutput {
                rendition: rendition.id.clone(),
            })?;
        let invalid = |reason| BuildError::InvalidOutput {
            rendition: rendition.id.clone(),
            reason,
        };
        if target.path.is_empty() {
            return Err(invalid("the socket path is empty"));
        }
        if target.path.len() > MAX_SOCKET_PATH {
            return Err(invalid(
                "the socket path is longer than a unix socket allows",
            ));
        }
        if target.path.bytes().any(|b| b == 0 || b.is_ascii_control()) {
            return Err(invalid("the socket path has control characters"));
        }
        for text in [&target.service_name, &target.service_provider]
            .into_iter()
            .flatten()
        {
            if text.chars().any(char::is_control) {
                return Err(invalid("service metadata has control characters"));
            }
        }
        map.insert(rendition.id.clone(), target);
    }
    Ok(map)
}

/// The output URL of a target.
pub(super) fn url(target: &OutputTarget) -> String {
    format!("unix:{}", target.path)
}

/// The muxer options of one output.
///
/// The set is fixed so a rendition always looks the same on the wire: the PCR every 40 ms, PAT
/// and PMT repeated every 100 ms and again before every keyframe (`+resend_headers`, so a
/// reader that joins late finds the tables at once), the SDT every 500 ms with the service
/// name and provider, and the program number of the source (see `metadata`).
pub(super) fn muxer(
    transcoder: &str,
    rendition: &str,
    target: &OutputTarget,
    identity: &super::metadata::Identity<'_>,
) -> Vec<String> {
    let mut args: Vec<String> = [
        "-f",
        "mpegts",
        "-mpegts_flags",
        "+resend_headers",
        "-pcr_period",
        "40",
        "-pat_period",
        "0.1",
        "-sdt_period",
        "0.5",
    ]
    .map(String::from)
    .to_vec();
    args.extend(identity.args(transcoder, rendition, target));
    args
}
