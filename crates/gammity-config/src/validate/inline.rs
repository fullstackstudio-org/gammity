//! Validation of inline transcoding (`streams[].transcode`, `outputs[].rendition`, AD-75).
//!
//! The rules of the inline sections run on the file config. Everything else (the transcoder,
//! its renditions, the ladders, the cluster placement) is checked on the lowered config by the
//! existing rules; [`file_issue`] maps those findings back to the file.

use super::{Issue, Validator};
use crate::inline::{InlineMap, RESERVED_RENDITIONS, SOURCE, TRANSCODE};
use crate::model::{Config, PassDrop, PsiMode};

/// What `stream` is told when a rendition id is reserved.
const RESERVED: &str = "is reserved (`source`, `transcode` and `all` name other parts of the \
                        stream): choose another rendition id";

/// `issue` (found on the lowered config) in the words of the file; `None` when it concerns
/// nothing the operator wrote (the generated input of a rendition stream, or the placement of
/// the transcoder beyond the one rule it inherits from the stream's placement).
pub(super) fn file_issue(map: &InlineMap, issue: Issue) -> Option<Issue> {
    if map.is_empty() {
        return Some(issue);
    }
    if map.is_internal_input(&issue.path) {
        return None;
    }
    let mut message = issue.message;
    if map.is_defaulted_placement(&issue.path) {
        // The stream's own placement is checked where it is written; of the defaulted copy
        // only the role of the group is news.
        if !message.contains("does not share the role") {
            return None;
        }
        message = format!(
            "transcode.placement is not set, so the transcoding runs in the ingest group of \
             placement: {message}; or set transcode.placement.group to a group with the role \
             transcode"
        );
    }
    Some(Issue {
        severity: issue.severity,
        path: map.file_path(&issue.path),
        message: map.file_text(&message),
    })
}

impl Validator {
    /// The rules of `streams[].transcode` and `outputs[].rendition` on the file config.
    pub(super) fn inline_transcoding(&mut self, c: &Config) {
        for (si, s) in c.streams.iter().enumerate() {
            let base = format!("streams[{si}]");
            let Some(t) = &s.transcode else {
                for (oi, o) in s.outputs.iter().enumerate() {
                    if o.rendition_setting().is_some() {
                        self.error(
                            &format!("{base}.outputs[{oi}].rendition"),
                            "only for a stream with transcode: this stream is not transcoded",
                        );
                    }
                }
                continue;
            };
            let tbase = format!("{base}.transcode");
            if let Some(profile) = &t.profile
                && c.transcode_profile(profile).is_none()
            {
                let ids: Vec<&str> = c.transcode_profiles.iter().map(|p| p.id.as_str()).collect();
                let message = super::unknown_reference(
                    profile,
                    "a transcode profile",
                    "Transcode profiles",
                    &ids,
                );
                self.error(&format!("{tbase}.profile"), message);
            }
            if !t.enabled {
                // A dormant section is still checked, so switching it on cannot fail later.
                self.stream_transcode_params(&tbase, t);
            }
            for (ri, r) in t.renditions.iter().enumerate() {
                if RESERVED_RENDITIONS.contains(&r.id.as_str()) {
                    self.error(&format!("{tbase}.renditions[{ri}].id"), RESERVED);
                }
            }
            let renditions = t.effective_renditions(c);
            if t.renditions.is_empty()
                && let Some(r) = renditions
                    .iter()
                    .find(|r| RESERVED_RENDITIONS.contains(&r.id.as_str()))
            {
                self.error(
                    &format!("{tbase}.profile"),
                    format!(
                        "the profile's rendition {:?} {RESERVED} (set renditions here)",
                        r.id
                    ),
                );
            }
            if renditions.is_empty() {
                self.error(
                    &format!("{tbase}.renditions"),
                    "at least one rendition is required (set it here or in the profile)",
                );
            }
            let ids: Vec<&str> = renditions.iter().map(|r| r.id.as_str()).collect();
            for (oi, o) in s.outputs.iter().enumerate() {
                let obase = format!("{base}.outputs[{oi}]");
                if let Some(r) = o.rendition_setting()
                    && r != SOURCE
                    && !ids.contains(&r)
                {
                    let mut choices = ids.clone();
                    choices.push(SOURCE);
                    let message = super::unknown_reference(
                        r,
                        "a rendition of this stream or `source`",
                        "Transcoding",
                        &choices,
                    );
                    self.error(&format!("{obase}.rendition"), message);
                }
                if !o.variants().is_empty() {
                    self.error(
                        &format!("{obase}.variants"),
                        "a transcoded stream builds its ABR ladder from its renditions: remove \
                         variants (an output without rendition offers every rendition)",
                    );
                }
                if t.enabled
                    && s.scramble.is_some()
                    && o.enabled()
                    && o.rendition_setting() == Some(SOURCE)
                {
                    self.warn(
                        &format!("{obase}.rendition"),
                        "the stream is scrambled, but the source is not (it feeds the \
                         transcoder): this output sends the untranscoded stream in the clear",
                    );
                }
            }
            if t.fallback == crate::model::TranscodeFallback::Auto {
                for (ii, i) in s.inputs.iter().enumerate() {
                    let source = match i {
                        crate::model::Input::Image(img) => {
                            crate::model::FallbackSource::Image(img.clone())
                        }
                        crate::model::Input::File(f) if f.looped => {
                            crate::model::FallbackSource::File(f.clone())
                        }
                        _ => continue,
                    };
                    if i.enabled() && !crate::inline::fallback_path_usable(&source) {
                        self.warn(
                            &format!("{base}.inputs[{ii}].path"),
                            "not an absolute path: this input cannot be the fallback of the \
                             transcoded stream while its transcoder is down (use an absolute \
                             path)",
                        );
                    }
                }
            }
            if s.processing.psi.mode == PsiMode::Passthrough {
                self.error(
                    &format!("{base}.processing.psi.mode"),
                    "\"passthrough\" cannot be combined with transcode: the transcoder writes \
                     new PSI; use \"regenerate\"",
                );
            }
            if t.enabled {
                let lost = [
                    ("eit", s.processing.psi.eit == Some(PassDrop::Pass), "EIT"),
                    ("nit", s.processing.psi.nit == PassDrop::Pass, "NIT"),
                ];
                for (field, passed, table) in lost {
                    if passed {
                        self.warn(
                            &format!("{base}.processing.psi.{field}"),
                            format!(
                                "the {table} of the input does not survive transcoding, so \
                                 \"pass\" sends none; generated tables (EIT from epg, a \
                                 generated TDT/TOT) work"
                            ),
                        );
                    }
                }
            }
        }
        for (ti, t) in c.transcoders.iter().enumerate() {
            if let Some(source) = c.stream(&t.source)
                && source.inline_transcode().is_some()
            {
                self.warn(
                    &format!("transcoders[{ti}].source"),
                    format!(
                        "stream {:?} is transcoded itself: this transcoder reads its first \
                         rendition and encodes it a second time",
                        t.source
                    ),
                );
            }
        }
        for (mi, m) in c.multiplexes.iter().enumerate() {
            for (oi, o) in m.outputs.iter().enumerate() {
                if o.rendition_setting().is_some() {
                    self.error(
                        &format!("multiplexes[{mi}].outputs[{oi}].rendition"),
                        "only for an output of a stream with transcode",
                    );
                }
            }
            for (k, svc) in m.services.iter().enumerate() {
                if let Some(problem) = part_reference_problem(c, &svc.stream, true) {
                    self.error(&format!("multiplexes[{mi}].services[{k}].stream"), problem);
                }
            }
        }
        for (si, s) in c.streams.iter().enumerate() {
            for (oi, o) in s.outputs.iter().enumerate() {
                for (vi, v) in o.variants().iter().enumerate() {
                    if let Some(problem) = part_reference_problem(c, v, true) {
                        self.error(
                            &format!("streams[{si}].outputs[{oi}].variants[{vi}]"),
                            problem,
                        );
                    }
                }
            }
        }
        for (si, s) in c.streams.iter().enumerate() {
            for (ii, i) in s.inputs.iter().enumerate() {
                if let crate::model::Input::Transcode(t) = i
                    && let Some(problem) = part_reference_problem(c, &t.transcoder, false)
                {
                    self.error(&format!("streams[{si}].inputs[{ii}].transcoder"), problem);
                }
            }
        }
        for (ti, t) in c.transcoders.iter().enumerate() {
            if let Some(problem) = part_reference_problem(c, &t.source, false) {
                self.error(&format!("transcoders[{ti}].source"), problem);
            }
        }
        for (ei, e) in c.epg.sources.iter().enumerate() {
            if let Some(stream) = &e.stream
                && let Some(problem) = part_reference_problem(c, stream, false)
            {
                self.error(&format!("epg.sources[{ei}].stream"), problem);
            }
        }
    }
}

/// What is wrong with a reference `id` to a part of an inline stream (`<stream>~<part>`), if
/// anything. A rendition address (`npo1~sd`, every rendition but the first) is valid where
/// `renditions` is true (a multiplex service, a ladder variant); the source and the
/// transcoder can never be referenced. References without `~` are left to the other rules.
fn part_reference_problem(c: &Config, id: &str, renditions: bool) -> Option<String> {
    let (parent, part) = id.split_once(crate::inline::SEPARATOR)?;
    let stream = c.stream(parent)?.inline_transcode()?;
    let ids: Vec<&str> = stream
        .effective_renditions(c)
        .iter()
        .skip(1)
        .map(|r| r.id.as_str())
        .collect();
    if renditions && ids.contains(&part) {
        return None;
    }
    Some(if part == SOURCE {
        format!(
            "{id:?} is stream {parent:?} before transcoding, which cannot be referenced: bind \
             an output of {parent:?} to it with rendition \"source\""
        )
    } else if part == TRANSCODE && !renditions {
        format!(
            "{id:?} is the transcoder of stream {parent:?}, which cannot be referenced: read \
             the stream {parent:?} itself, or bind one of its outputs to a rendition"
        )
    } else if renditions {
        format!(
            "{id:?} is not a rendition of stream {parent:?}: use {parent:?} for its first \
             rendition, or one of {}",
            ids.iter()
                .map(|r| format!("\"{parent}~{r}\""))
                .collect::<Vec<_>>()
                .join(", ")
        )
    } else {
        format!("name the stream {parent:?} itself: its parts cannot be referenced here")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_issue_without_inline_streams_is_unchanged() {
        let issue = Issue::error("streams[0].id", "x");
        assert_eq!(
            file_issue(&InlineMap::default(), issue.clone()),
            Some(issue)
        );
    }
}
