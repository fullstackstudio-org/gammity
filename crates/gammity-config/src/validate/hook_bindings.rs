//! Validation of the round 3 hooks: the endpoints `input_select`, `play_redirect`,
//! `stream_metadata`, `scte35_decide`, `alert_enrich`, `record_done` and `config_changed`, and
//! the bindings that name them (`backup.select`, `processing.scte35.decide`,
//! `cluster.balancer.redirect`, `monitoring.exporters[].enrich`).

use super::hooks::Wanted;
use super::{ID_RULE, Validator, valid_id};
use crate::model::{
    AlertEnrichHook, Config, ConfigChangedHook, Exporter, PlayRedirectHook, RecordDoneHook, Stream,
};

/// Largest `cache_s` of a `play_redirect` or `alert_enrich` endpoint: one hour.
const MAX_SHORT_CACHE_S: u64 = 3600;

impl Validator {
    /// The keys of a `play_redirect` endpoint.
    pub(super) fn play_redirect(&mut self, base: &str, e: &PlayRedirectHook) {
        self.range(
            &format!("{base}.cache_s"),
            e.cache_s.into(),
            0,
            MAX_SHORT_CACHE_S,
        );
        let mut seen = Vec::new();
        for (k, key) in e.cache_key.iter().enumerate() {
            if seen.contains(key) {
                self.error(
                    &format!("{base}.cache_key[{k}]"),
                    format!("{:?} is listed twice", key.as_str()),
                );
            }
            seen.push(*key);
        }
    }

    /// The keys of an `alert_enrich` endpoint.
    pub(super) fn alert_enrich_endpoint(&mut self, base: &str, e: &AlertEnrichHook) {
        self.range(
            &format!("{base}.cache_s"),
            e.cache_s.into(),
            0,
            MAX_SHORT_CACHE_S,
        );
    }

    /// The keys of a `record_done` endpoint.
    pub(super) fn record_done(&mut self, base: &str, c: &Config, e: &RecordDoneHook) {
        self.notify_limits(
            base,
            e.max_concurrency,
            [e.batch_max, e.batch_ms, e.spool_mb, e.max_age_s],
        );
        self.stream_selectors(base, "streams", c, &e.streams);
        let mut seen = Vec::new();
        for (k, unit) in e.units.iter().enumerate() {
            if seen.contains(unit) {
                self.error(
                    &format!("{base}.units[{k}]"),
                    format!("{:?} is listed twice", unit.as_str()),
                );
            }
            seen.push(*unit);
        }
    }

    /// The keys of a `config_changed` endpoint.
    pub(super) fn config_changed(&mut self, base: &str, e: &ConfigChangedHook) {
        self.notify_limits(
            base,
            e.max_concurrency,
            [e.batch_max, e.batch_ms, e.spool_mb, e.max_age_s],
        );
        let mut seen = Vec::new();
        for (k, origin) in e.origins.iter().enumerate() {
            if seen.contains(origin) {
                self.error(
                    &format!("{base}.origins[{k}]"),
                    format!("{:?} is listed twice", origin.as_str()),
                );
            }
            seen.push(*origin);
        }
    }

    /// The keys every notify endpoint has: `max_concurrency` is refused and the batch and
    /// spool settings are in range. `limits` is `[batch_max, batch_ms, spool_mb, max_age_s]`.
    pub(super) fn notify_limits(
        &mut self,
        base: &str,
        max_concurrency: Option<u32>,
        limits: [u32; 4],
    ) {
        if max_concurrency.is_some() {
            self.error(
                &format!("{base}.max_concurrency"),
                "is not accepted: batches are delivered one at a time, in order",
            );
        }
        let [batch_max, batch_ms, spool_mb, max_age_s] = limits;
        self.range(
            &format!("{base}.batch_max"),
            batch_max.into(),
            1,
            crate::model::MAX_SESSION_BATCH.into(),
        );
        self.range(&format!("{base}.batch_ms"), batch_ms.into(), 100, 60_000);
        self.range(&format!("{base}.spool_mb"), spool_mb.into(), 1, 4096);
        self.range(&format!("{base}.max_age_s"), max_age_s.into(), 60, 604_800);
    }

    /// A list of stream ids and `tag:<tag>` selectors (`key` names the list in the paths).
    pub(super) fn stream_selectors(
        &mut self,
        base: &str,
        key: &str,
        c: &Config,
        selectors: &[String],
    ) {
        for (k, selector) in selectors.iter().enumerate() {
            let path = format!("{base}.{key}[{k}]");
            if let Some(tag) = selector.strip_prefix("tag:") {
                if tag.trim().is_empty() {
                    self.error(&path, "a tag selector needs a tag: tag:<tag>");
                }
            } else if !valid_id(selector) {
                self.error(&path, format!("a stream id or tag:<tag>. {ID_RULE}"));
            } else if !c.streams.iter().any(|s| &s.id == selector) {
                self.warn(
                    &path,
                    format!("stream {selector:?} does not exist (yet): nothing matches it"),
                );
            }
        }
    }

    /// `streams[].backup.select`.
    pub(super) fn backup_select(&mut self, base: &str, s: &Stream) {
        let Some(select) = &s.backup.select else {
            return;
        };
        let path = format!("{base}.backup.select");
        self.hook_reference(
            &format!("{path}.hook"),
            &select.hook,
            Wanted::InputSelect,
            "the stream fails over by its own rules",
        );
        self.hook_params(&format!("{path}.params"), &select.params);
        if select.refresh_s != 0 {
            self.range(
                &format!("{path}.refresh_s"),
                select.refresh_s.into(),
                10,
                3600,
            );
        }
        if s.inputs.len() < 2 {
            self.warn(
                &path,
                "the stream has one input: there is nothing for the hook to choose between",
            );
        }
    }

    /// `streams[].processing.scte35.decide`.
    pub(super) fn scte35_decide(&mut self, base: &str, s: &Stream) {
        let Some(decide) = s.processing.scte35.as_ref().and_then(|x| x.decide.as_ref()) else {
            return;
        };
        let path = format!("{base}.processing.scte35.decide");
        self.hook_reference(
            &format!("{path}.hook"),
            &decide.hook,
            Wanted::Scte35Decide,
            "every ad break passes",
        );
        self.hook_params(&format!("{path}.params"), &decide.params);
        self.range(
            &format!("{path}.max_break_s"),
            decide.max_break_s.into(),
            1,
            3600,
        );
        if let Some(slate) = &decide.slate
            && !s.inputs.iter().any(|i| i.id() == slate)
        {
            let ids: Vec<&str> = s.inputs.iter().map(|i| i.id()).collect();
            self.error(
                &format!("{path}.slate"),
                super::unknown_reference(slate, "an input of this stream", "Inputs", &ids),
            );
        }
        if s.inputs.len() < 2 {
            self.warn(
                &path,
                "the stream has one input: a break has no other input to switch to",
            );
        }
    }

    /// `cluster.balancer.redirect`; `balancers` is whether any node has the balancer role.
    pub(super) fn balancer_redirect(&mut self, c: &Config, balancers: bool) {
        let Some(redirect) = c
            .cluster
            .as_ref()
            .and_then(|x| x.balancer.redirect.as_ref())
        else {
            return;
        };
        let path = "cluster.balancer.redirect";
        self.hook_reference(
            &format!("{path}.hook"),
            &redirect.hook,
            Wanted::PlayRedirect,
            "the balancer uses its own choice",
        );
        if !balancers {
            self.warn(
                path,
                "no node has the balancer role: the hook is never asked",
            );
        }
    }

    /// `monitoring.exporters[].enrich`.
    pub(super) fn exporter_enrich(&mut self, base: &str, e: &Exporter) {
        let Some(enrich) = e.enrich() else {
            return;
        };
        self.hook_reference(
            &format!("{base}.enrich.hook"),
            &enrich.hook,
            Wanted::AlertEnrich,
            "alerts are sent unchanged",
        );
    }
}
