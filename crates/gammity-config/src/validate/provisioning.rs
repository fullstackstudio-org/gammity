//! Validation of `provisioning.sources` and the `provisioned` marker of streams
//! (docs/hooks-source-discover.md).

use std::collections::HashMap;

use super::hooks::Wanted;
use super::{ID_RULE, Validator, unknown_reference, valid_id};
use crate::model::{
    Config, DiscoverSource, MAX_PROVISION_CHANNELS, MAX_PROVISION_IGNORE, MetadataSource,
    ProvisionApply, ProvisionField, ProvisionOnMissing, ProvisioningSource, Stream,
};

/// What an `id_prefix` must look like: `^[a-z0-9][a-z0-9_-]{0,15}$`.
const PREFIX_RULE: &str = "must be 1 to 16 characters: lower case letters, digits, '_' and '-', \
                           starting with a letter or digit";

/// Whether `key` is a valid channel key: `^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$`.
pub(crate) fn valid_channel_key(key: &str) -> bool {
    let mut chars = key.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphanumeric())
        && key.len() <= 64
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// Whether `prefix` is a valid `id_prefix`.
fn valid_prefix(prefix: &str) -> bool {
    let mut chars = prefix.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_lowercase() || c.is_ascii_digit())
        && prefix.len() <= 16
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '-'))
}

impl Validator {
    pub(super) fn provisioning(&mut self, c: &Config) {
        let mut seen: HashMap<&str, usize> = HashMap::new();
        let mut prefixes: HashMap<String, usize> = HashMap::new();
        for (i, source) in c.provisioning.sources.iter().enumerate() {
            let base = format!("provisioning.sources[{i}]");
            if !valid_id(source.id()) {
                self.error(&format!("{base}.id"), ID_RULE);
            } else if let Some(first) = seen.insert(source.id(), i) {
                self.error(
                    &format!("{base}.id"),
                    format!(
                        "source id {:?} also appears in provisioning.sources[{first}]",
                        source.id()
                    ),
                );
            }
            match source {
                ProvisioningSource::Discover(s) => {
                    self.discover_source(&base, c, s);
                    let prefix = s.id_prefix();
                    if let Some(first) = prefixes.insert(prefix.clone(), i) {
                        self.error(
                            &format!("{base}.id_prefix"),
                            format!(
                                "the prefix {prefix:?} is also used by \
                                 provisioning.sources[{first}]: two sources would make streams \
                                 with the same ids"
                            ),
                        );
                    }
                }
                ProvisioningSource::Metadata(s) => self.metadata_source(&base, c, s),
            }
        }
        for (i, stream) in c.streams.iter().enumerate() {
            self.provisioned(&format!("streams[{i}]"), c, stream);
        }
    }

    /// A `metadata` source: the keys it shares with `discover`, and the ones it refuses
    /// because it never makes, disables or removes a stream.
    fn metadata_source(&mut self, base: &str, c: &Config, s: &MetadataSource) {
        if s.hook.is_empty() {
            self.error(
                &format!("{base}.hook"),
                "is required: the id of a stream_metadata endpoint in hooks.endpoints",
            );
        } else {
            self.hook_reference(
                &format!("{base}.hook"),
                &s.hook,
                Wanted::StreamMetadata,
                "the source keeps its last answer",
            );
        }
        self.hook_params(&format!("{base}.params"), &s.params);
        if s.refresh_s != 0 {
            self.range(
                &format!("{base}.refresh_s"),
                s.refresh_s.into(),
                60,
                604_800,
            );
        }
        for (name, set) in [
            ("template", s.template.is_some()),
            ("id_prefix", s.id_prefix.is_some()),
            ("on_missing", s.on_missing.is_some()),
            ("max_missing_pct", s.max_missing_pct.is_some()),
            ("ignore", !s.ignore.is_empty()),
        ] {
            if set {
                self.error(
                    &format!("{base}.{name}"),
                    "only valid for sources of type \"discover\": a metadata source never \
                     makes, disables or removes a stream",
                );
            }
        }
        let mut fields = Vec::new();
        for (k, field) in s.fields.iter().enumerate() {
            let path = format!("{base}.fields[{k}]");
            if fields.contains(field) {
                self.error(&path, format!("{:?} is listed twice", field.as_str()));
            }
            if matches!(field, ProvisionField::Inputs | ProvisionField::Tags) {
                self.error(
                    &path,
                    format!(
                        "{:?} cannot be owned by a metadata source: it only carries name, \
                         description, category, logo, tvg_id, service_name and provider",
                        field.as_str()
                    ),
                );
            }
            fields.push(*field);
        }
        self.stream_selectors(base, "streams", c, &s.streams);
    }

    fn discover_source(&mut self, base: &str, c: &Config, s: &DiscoverSource) {
        if s.hook.is_empty() {
            self.error(
                &format!("{base}.hook"),
                "is required: the id of a source_discover endpoint in hooks.endpoints",
            );
        } else {
            self.hook_reference(
                &format!("{base}.hook"),
                &s.hook,
                Wanted::SourceDiscover,
                "the source keeps its last answer",
            );
        }
        self.hook_params(&format!("{base}.params"), &s.params);
        if s.refresh_s != 0 {
            self.range(
                &format!("{base}.refresh_s"),
                s.refresh_s.into(),
                60,
                604_800,
            );
        }
        self.range(
            &format!("{base}.max_missing_pct"),
            s.max_missing_pct.into(),
            0,
            100,
        );
        self.range(
            &format!("{base}.max_channels"),
            s.max_channels.into(),
            1,
            MAX_PROVISION_CHANNELS.into(),
        );
        if let Some(prefix) = &s.id_prefix
            && !valid_prefix(prefix)
        {
            self.error(&format!("{base}.id_prefix"), PREFIX_RULE);
        } else if s.id_prefix.is_none() && !valid_prefix(&s.id_prefix()) {
            self.error(
                &format!("{base}.id_prefix"),
                format!(
                    "the default prefix {:?} is not valid: set id_prefix. It {PREFIX_RULE}",
                    s.id_prefix()
                ),
            );
        }
        self.discover_template(base, c, s);
        let mut fields = Vec::new();
        for (k, field) in s.fields.iter().enumerate() {
            if fields.contains(field) {
                self.error(
                    &format!("{base}.fields[{k}]"),
                    format!("{:?} is listed twice", field.as_str()),
                );
            }
            fields.push(*field);
        }
        if s.ignore.len() > MAX_PROVISION_IGNORE {
            self.error(
                &format!("{base}.ignore"),
                format!(
                    "at most {MAX_PROVISION_IGNORE} keys are allowed (got {})",
                    s.ignore.len()
                ),
            );
        }
        for (k, key) in s.ignore.iter().enumerate() {
            if !valid_channel_key(key) {
                self.error(
                    &format!("{base}.ignore[{k}]"),
                    "must be a channel key: letters, digits, '.', '_' and '-', starting with a \
                     letter or digit (at most 64 characters)",
                );
            }
        }
        if s.apply == ProvisionApply::Auto && s.on_missing == ProvisionOnMissing::Remove {
            self.warn(
                &format!("{base}.on_missing"),
                "\"remove\" together with apply \"auto\" deletes streams without anyone looking \
                 (the max_missing_pct guard still holds); \"disable\" can be undone, a removal \
                 cannot",
            );
        }
    }

    /// The template of a `discover` source: an existing stream that is disabled and not
    /// itself provisioned.
    fn discover_template(&mut self, base: &str, c: &Config, s: &DiscoverSource) {
        let path = format!("{base}.template");
        if s.template.is_empty() {
            self.error(
                &path,
                "is required: the id of a disabled stream that new channels are copied from",
            );
            return;
        }
        let Some(template) = c.streams.iter().find(|t| t.id == s.template) else {
            let ids: Vec<&str> = c.streams.iter().map(|t| t.id.as_str()).collect();
            self.error(
                &path,
                unknown_reference(&s.template, "a stream", "Streams", &ids),
            );
            return;
        };
        if template.enabled {
            self.error(
                &path,
                format!(
                    "stream {:?} is enabled: a template is never started, so disable it",
                    s.template
                ),
            );
        }
        if template.provisioned.is_some() {
            self.error(
                &path,
                format!(
                    "stream {:?} was made by provisioning itself: pick a stream of your own",
                    s.template
                ),
            );
        }
    }

    /// The `provisioned` marker of a stream.
    fn provisioned(&mut self, base: &str, c: &Config, stream: &Stream) {
        let Some(p) = &stream.provisioned else {
            return;
        };
        if !valid_channel_key(&p.key) {
            self.error(
                &format!("{base}.provisioned.key"),
                "must be a channel key: letters, digits, '.', '_' and '-', starting with a \
                 letter or digit (at most 64 characters)",
            );
        }
        if !c.provisioning.sources.iter().any(|s| s.id() == p.source) {
            self.warn(
                &format!("{base}.provisioned.source"),
                format!(
                    "provisioning source {:?} is not configured: the stream stays as it is, \
                     nothing keeps it in step",
                    p.source
                ),
            );
        }
    }
}
