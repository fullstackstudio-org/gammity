//! Validation of cluster alignment (`settings.align`, `streams[].align`).

use super::{Validator, unknown_reference};
use crate::ids::is_valid_id;
use crate::model::{
    AlignDefaults, Cluster, Config, Input, StreamAlign, aligned_stable_delay_s,
    aligned_stable_max_delay_s, effective_align,
};

impl Validator {
    /// The ranges of the defaults and of every stream, the references of `with`, and the
    /// combinations that work but are probably not meant.
    pub(super) fn aligns(&mut self, c: &Config) {
        self.align_defaults(&c.settings.align);
        let mut memory_mb: u64 = 0;
        let mut aligned = 0_usize;
        for (i, s) in c.streams.iter().enumerate() {
            let Some(a) = &s.align else {
                continue;
            };
            let base = format!("streams[{i}]");
            self.stream_align_values(&format!("{base}.align"), a, &c.settings.align);
            self.stream_align_with(c, &format!("{base}.align"), a);
            if let Some(key) = &a.key
                && !is_valid_id(key)
            {
                self.error(
                    &format!("{base}.align.key"),
                    format!(
                        "{key:?} is not a valid key: use lowercase letters, digits, `_` and `-` (at most 64 characters)"
                    ),
                );
            }
            for input in &s.inputs {
                let Input::Transcode(t) = input else {
                    continue;
                };
                let hint = c.transcoders.iter().find(|x| x.id == t.transcoder).map_or(
                    "align the source stream of that transcoder instead".to_owned(),
                    |x| format!("align the source stream {} instead", x.source),
                );
                self.error(
                    &format!("{base}.align"),
                    format!(
                        "a stream that reads a transcoder cannot be aligned: {hint} (the output of a transcoder is aligned by the stream in front of it)"
                    ),
                );
                break;
            }
            let Some(eff) = effective_align(s, &c.settings) else {
                continue;
            };
            for (j, input) in s.inputs.iter().enumerate() {
                if let Some(stable) = input.stable() {
                    let delay = aligned_stable_delay_s(stable, &eff);
                    let max_delay = aligned_stable_max_delay_s(stable, &eff);
                    if delay >= eff.max_s {
                        self.error(
                            &format!("{base}.inputs[{j}].stable.delay_s"),
                            format!(
                                "the stable buffer is {delay} s, but a server never buffers more than align.max_s ({} s) in total and the alignment needs room above it: lower stable.delay_s or raise align.max_s",
                                eff.max_s
                            ),
                        );
                    } else if max_delay >= eff.max_s {
                        self.error(
                            &format!("{base}.inputs[{j}].stable.max_delay_s"),
                            format!(
                                "the stable buffer may grow to {max_delay} s, but a server never buffers more than align.max_s ({} s) in total: set stable.max_delay_s to at most {} s or raise align.max_s",
                                eff.max_s,
                                eff.max_s - 1
                            ),
                        );
                    }
                }
                if matches!(input, Input::Hls(_)) && input.stable().is_none() && eff.min_s < 10 {
                    self.warn(
                        &format!("{base}.inputs[{j}]"),
                        format!(
                            "an HLS input without stable mode delivers in bursts: with align.min_s {} s the alignment buffer can run dry between segments; use stable mode or an align.min_s of at least 10 s",
                            eff.min_s
                        ),
                    );
                }
            }
            if s.processing.timestamps == crate::model::Timestamps::Passthrough {
                self.warn(
                    &format!("{base}.processing.timestamps"),
                    "timestamps are folded at alignment steps: an aligned stream keeps PCR, PTS and DTS continuous over every wait, skip and timeline jump of its alignment buffer, so the output does not carry the source timestamps unchanged",
                );
            }
            if s.on_demand.is_some() {
                self.warn(
                    &format!("{base}.on_demand"),
                    "an aligned stream that starts on demand delivers its first byte one alignment delay after the start",
                );
            }
            if c.cluster.is_none() {
                self.warn(
                    &format!("{base}.align"),
                    "there is no cluster section: the stream plays with a fixed delay of align.min_s and has nothing to align with",
                );
            } else if c.cluster.as_ref().is_some_and(|k| k.standby.is_some()) {
                self.warn(
                    &format!("{base}.align"),
                    "alignment has no effect yet on a hot-standby pair (cluster.standby)",
                );
            }
            if s.enabled {
                aligned += 1;
                memory_mb += u64::from(eff.max_s) * u64::from(eff.max_bitrate_mbps) / 8;
            }
        }
        let budget_mb = u64::from(c.settings.align.memory_mb);
        if memory_mb > budget_mb {
            self.warn(
                "settings.align",
                format!(
                    "in the worst case the alignment buffers of {aligned} streams hold {memory_mb} MB (max_s times max_bitrate_mbps per stream), more than settings.align.memory_mb ({budget_mb} MB): streams beyond the budget play with their shortest delay (state no_memory); lower max_s or max_bitrate_mbps, or raise memory_mb"
                ),
            );
        }
    }

    fn align_defaults(&mut self, a: &AlignDefaults) {
        self.range("settings.align.min_s", a.min_s.into(), 1, 60);
        self.range("settings.align.max_s", a.max_s.into(), 2, 120);
        if a.max_s <= a.min_s {
            self.error(
                "settings.align.max_s",
                format!(
                    "must be above min_s ({} s), got {} s: a server must be allowed to buffer more than the minimum",
                    a.min_s, a.max_s
                ),
            );
        }
        self.range(
            "settings.align.max_bitrate_mbps",
            a.max_bitrate_mbps.into(),
            1,
            200,
        );
        self.range(
            "settings.align.tolerance_ms",
            a.tolerance_ms.into(),
            50,
            2000,
        );
        self.range("settings.align.slew_ppm", a.slew_ppm.into(), 0, 20_000);
        self.range(
            "settings.align.raise_after_s",
            a.raise_after_s.into(),
            10,
            3600,
        );
        self.range("settings.align.memory_mb", a.memory_mb.into(), 64, 65_536);
    }

    fn stream_align_values(&mut self, base: &str, a: &StreamAlign, g: &AlignDefaults) {
        let check = |this: &mut Self, name: &str, v: Option<u32>, min: u64, max: u64| {
            if let Some(v) = v {
                this.range(&format!("{base}.{name}"), v.into(), min, max);
            }
        };
        check(self, "min_s", a.min_s, 1, 60);
        check(self, "max_s", a.max_s, 2, 120);
        check(self, "max_bitrate_mbps", a.max_bitrate_mbps, 1, 200);
        check(self, "tolerance_ms", a.tolerance_ms, 50, 2000);
        check(self, "slew_ppm", a.slew_ppm, 0, 20_000);
        check(self, "raise_after_s", a.raise_after_s, 10, 3600);
        let min = a.min_s.unwrap_or(g.min_s);
        let max = a.max_s.unwrap_or(g.max_s);
        if max <= min {
            // Report on the field the stream wrote; max_s first.
            let (field, other) = if a.max_s.is_some() {
                ("max_s", "min_s")
            } else if a.min_s.is_some() {
                ("min_s", "max_s")
            } else {
                // Neither is written: the defaults themselves are wrong, reported there.
                return;
            };
            self.error(
                &format!("{base}.{field}"),
                format!(
                    "max_s ({max} s) must be above min_s ({min} s): a server must be allowed to buffer more than the minimum (see {other})"
                ),
            );
        }
    }

    fn stream_align_with(&mut self, c: &Config, base: &str, a: &StreamAlign) {
        let cluster: Option<&Cluster> = c.cluster.as_ref();
        let available: Vec<&str> = cluster.map_or_else(Vec::new, |k| {
            k.nodes
                .iter()
                .map(|n| n.id.as_str())
                .chain(k.groups.iter().map(|g| g.id.as_str()))
                .collect()
        });
        for (k, name) in a.with.iter().enumerate() {
            let path = format!("{base}.with[{k}]");
            if available.contains(&name.as_str()) {
                continue;
            }
            if c.link.upstreams.iter().any(|u| u.id == *name) {
                self.error(
                    &path,
                    format!(
                        "{name:?} is a link upstream: alignment works between the nodes of one cluster, not across a link"
                    ),
                );
            } else {
                self.error(
                    &path,
                    unknown_reference(name, "a cluster node or group", "Cluster", &available),
                );
            }
        }
        if cluster.is_some()
            && !a.with.is_empty()
            && a.with.iter().all(|w| available.contains(&w.as_str()))
            && crate::model::resolve_align_with(cluster, &a.with).is_empty()
        {
            self.warn(
                &format!("{base}.with"),
                "names no other node than this one: there is nothing to align with",
            );
        }
    }
}
