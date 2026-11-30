//! Identity of the service and of its tracks: program number, service name and provider, and
//! the language of a track (AD-63).
//!
//! The MPEG-TS muxer takes the program number from `-mpegts_service_id`, the SDT texts from
//! `-metadata service_name=` and `service_provider=`, and the language of a stream from
//! `-metadata:s:a:<n> language=`. Everything here is one argv item per value, so a name with
//! spaces or semicolons needs no quoting.

use super::{OutputTarget, SourceFacts};

/// What `output::muxer` needs to write the identity of a rendition.
pub(super) struct Identity<'a> {
    /// What is known about the source service.
    pub facts: &'a SourceFacts,
    /// First PID ffmpeg uses for PMTs, when the default (0x1000) would clash with a kept PID.
    pub pmt_start_pid: Option<u16>,
}

/// A text for the SDT: it must not hold control characters.
fn clean(text: Option<&str>) -> Option<&str> {
    text.filter(|t| !t.is_empty() && !t.chars().any(char::is_control))
}

impl Identity<'_> {
    /// The muxer arguments that carry the identity.
    ///
    /// The service name is the one of the output target when it has one, else the one of the
    /// source, else `<transcoder>-<rendition>`; the provider is the target's, else the source's,
    /// else `gammity`. The program number is the source's.
    pub(super) fn args(
        &self,
        transcoder: &str,
        rendition: &str,
        target: &OutputTarget,
    ) -> Vec<String> {
        let name = clean(target.service_name.as_deref())
            .or_else(|| clean(self.facts.service_name.as_deref()))
            .map_or_else(|| format!("{transcoder}-{rendition}"), str::to_owned);
        let provider = clean(target.service_provider.as_deref())
            .or_else(|| clean(self.facts.service_provider.as_deref()))
            .unwrap_or("gammity")
            .to_owned();
        let mut args = Vec::new();
        if let Some(pnr) = self.facts.pnr.filter(|p| *p != 0) {
            args.push("-mpegts_service_id".to_owned());
            args.push(pnr.to_string());
        }
        if let Some(pid) = self.pmt_start_pid {
            args.push("-mpegts_pmt_start_pid".to_owned());
            args.push(pid.to_string());
        }
        args.push("-metadata".to_owned());
        args.push(format!("service_provider={provider}"));
        args.push("-metadata".to_owned());
        args.push(format!("service_name={name}"));
        args
    }
}

/// `-metadata:s:a:<index> language=<lang>` (every audio stream when `index` is `None`) when
/// `language` is three lowercase letters.
pub(super) fn language_args(index: Option<usize>, language: Option<&str>) -> Vec<String> {
    match language {
        Some(l) if l.len() == 3 && l.bytes().all(|b| b.is_ascii_lowercase()) => vec![
            index.map_or_else(
                || "-metadata:s:a".to_owned(),
                |i| format!("-metadata:s:a:{i}"),
            ),
            format!("language={l}"),
        ],
        _ => Vec::new(),
    }
}
