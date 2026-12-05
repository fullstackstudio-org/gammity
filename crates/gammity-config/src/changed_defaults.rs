//! Defaults that changed between versions (task 18.7).
//!
//! A setting that a config leaves out takes the default of the version that runs. When an update
//! changes such a default, a config that never set the value changes behaviour without anyone
//! having touched it. [`CHANGED_DEFAULTS`] lists those changes, and [`findings`] names the ones a
//! config is exposed to: the setting is not in the file. The remedy is to write the value down
//! ("pin" it): either the old value, to keep what ran before, or the new one.
//!
//! The check reads the config file as it is on disk (a parsed [`crate::Config`] does not remember
//! which values were written down, because values equal to the default are not serialised).
//! Add a line to the table whenever a release changes a default; lines of releases that are long
//! gone can be dropped.

use serde_json::Value;

/// One default that changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChangedDefault {
    /// Where the setting is, dotted, for example `settings.update.api`. `name[]` is every entry of a list.
    pub path: &'static str,
    /// The default before the change, as written in the config.
    pub from: &'static str,
    /// The default now.
    pub to: &'static str,
    /// The release that changed it.
    pub since: &'static str,
    /// What the change means for a config that leaves the setting out.
    pub effect: &'static str,
    /// The setting only matters when the section that holds it is there (`cluster`): a config
    /// without the section is not exposed to the change.
    pub needs_section: bool,
}

/// Every default that changed in a release, oldest first.
pub const CHANGED_DEFAULTS: &[ChangedDefault] = &[
    ChangedDefault {
        path: "settings.failover.warm_on_degraded",
        from: "true",
        to: "false",
        since: "0.2.0",
        effect: "A backup input is started only when the input on air is failing, no longer for a short blip.",
        needs_section: false,
    },
    ChangedDefault {
        path: "settings.update.api",
        from: "false",
        to: "true",
        since: "0.5.0",
        effect: "Admins can update gammity from the dashboard.",
        needs_section: false,
    },
    ChangedDefault {
        path: "cluster.dvr_fallback",
        from: "\"redirect\"",
        to: "\"proxy\"",
        since: "0.8.2",
        effect: "Catch-up of a recording on another node is fetched through the node the viewer asked instead of redirecting the viewer to that node's play_url (an encrypted archive is still redirected).",
        needs_section: true,
    },
    ChangedDefault {
        path: "settings.geoip.enabled",
        from: "true",
        to: "false",
        since: "0.8.3",
        effect: "The GeoIP database is no longer downloaded on the first start, and sessions have no country until you turn it on (`settings.geoip.enabled`). To keep the old behaviour write `\"geoip\": {\"enabled\": true}` under `settings`.",
        needs_section: false,
    },
    ChangedDefault {
        path: "streams[].processing.psi.mode",
        from: "\"regenerate\"",
        to: "\"auto\"",
        since: "0.8.4",
        effect: "A stream whose inputs are all dvb inputs without pnr (the whole transponder) and that needs no rebuilt tables now passes the PSI through, so its output carries every program of the transponder instead of only the first. Write \"regenerate\" to keep the first program only.",
        needs_section: false,
    },
];

/// A config that leaves out a setting whose default changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// The setting, with list positions: `streams[2].backup.warm_on_degraded`.
    pub path: String,
    /// The table line.
    pub change: ChangedDefault,
}

impl Finding {
    /// What to tell the operator, including how to pin the old value.
    #[must_use]
    pub fn message(&self) -> String {
        let c = &self.change;
        format!(
            "the default of {} changed from {} to {} in {}: {} It is not set in the config, so it follows the new default. \
             Set it to {} to keep the old behaviour; it stays listed while the config leaves it out.",
            self.path, c.from, c.to, c.since, c.effect, c.from
        )
    }
}

/// The settings of `root` (a parsed config file) that are left out although their default changed.
#[must_use]
pub fn findings(root: &Value) -> Vec<Finding> {
    let mut out = Vec::new();
    for change in CHANGED_DEFAULTS {
        let parts: Vec<&str> = change.path.split('.').collect();
        visit(root, &parts, "", change, &mut out);
    }
    out
}

fn join(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_owned()
    } else {
        format!("{path}.{key}")
    }
}

fn visit(
    node: &Value,
    parts: &[&str],
    path: &str,
    change: &ChangedDefault,
    out: &mut Vec<Finding>,
) {
    let Some((first, rest)) = parts.split_first() else {
        return;
    };
    let (key, each) = first
        .strip_suffix("[]")
        .map_or((*first, false), |k| (k, true));
    let child = node.get(key);
    let at = join(path, key);
    if rest.is_empty() && !each {
        // The setting itself: left out when the key is absent (or null).
        if child.is_none_or(Value::is_null) {
            out.push(Finding {
                path: at,
                change: *change,
            });
        }
        return;
    }
    match (child, each) {
        (Some(Value::Array(list)), true) => {
            for (i, item) in list.iter().enumerate() {
                visit(item, rest, &format!("{at}[{i}]"), change, out);
            }
        }
        (Some(v @ Value::Object(_)), false) => visit(v, rest, &at, change, out),
        // A section that is not there leaves every setting in it out, unless the change only
        // matters with the section.
        (None | Some(Value::Null), false) if !change.needs_section => {
            visit(&Value::Null, rest, &at, change, out);
        }
        _ => {}
    }
}

/// Whether a release `a` is older than `b` (`0.4.0` < `0.5.0`); versions that do not parse are equal.
#[must_use]
pub fn older(a: &str, b: &str) -> bool {
    fn parts(v: &str) -> Vec<u64> {
        v.split(['.', '-', '+'])
            .map_while(|p| p.parse::<u64>().ok())
            .collect()
    }
    parts(a) < parts(b)
}

/// The findings of releases newer than `previous` (the version that ran before this one), or all of
/// them when it is not known.
#[must_use]
pub fn findings_since(root: &Value, previous: Option<&str>) -> Vec<Finding> {
    findings(root)
        .into_iter()
        .filter(|f| previous.is_none_or(|p| older(p, f.change.since)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_setting_that_is_left_out_is_a_finding() {
        let found = findings(&json!({ "version": 1, "settings": { "failover": {} } }));
        let paths: Vec<_> = found.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(
            paths,
            [
                "settings.failover.warm_on_degraded",
                "settings.update.api",
                "settings.geoip.enabled"
            ]
        );
    }

    #[test]
    fn a_pinned_setting_is_not_a_finding_whatever_its_value() {
        let both = findings(&json!({
            "settings": { "failover": { "warm_on_degraded": true }, "update": { "api": false }, "geoip": { "enabled": true } }
        }));
        assert!(both.is_empty(), "{both:?}");
        let new_value = findings(&json!({
            "settings": { "failover": { "warm_on_degraded": false }, "update": { "api": true }, "geoip": { "enabled": false } }
        }));
        assert!(new_value.is_empty(), "{new_value:?}");
    }

    #[test]
    fn a_missing_section_leaves_its_settings_out() {
        assert_eq!(
            findings(&json!({})).len(),
            CHANGED_DEFAULTS
                .iter()
                .filter(|c| !c.needs_section && !c.path.contains("[]"))
                .count()
        );
    }

    #[test]
    fn the_catch_up_fallback_is_a_finding_only_in_a_cluster() {
        let paths =
            |v: Value| -> Vec<String> { findings(&v).into_iter().map(|f| f.path).collect() };
        assert!(!paths(json!({})).iter().any(|p| p == "cluster.dvr_fallback"));
        let cluster = json!({ "cluster": { "id": "a" } });
        assert!(paths(cluster).iter().any(|p| p == "cluster.dvr_fallback"));
        for pinned in ["redirect", "proxy", "off"] {
            let c = json!({ "cluster": { "id": "a", "dvr_fallback": pinned } });
            assert!(
                !paths(c).iter().any(|p| p == "cluster.dvr_fallback"),
                "{pinned}"
            );
        }
        let f = findings(&json!({ "cluster": {} }))
            .into_iter()
            .find(|f| f.path == "cluster.dvr_fallback")
            .unwrap();
        let m = f.message();
        assert!(
            m.contains("Set it to \"redirect\" to keep the old behaviour"),
            "{m}"
        );
    }

    #[test]
    fn message_says_how_to_keep_the_old_value() {
        let f = &findings(&json!({}))[1];
        let m = f.message();
        assert!(m.contains("settings.update.api"), "{m}");
        assert!(m.contains("changed from false to true in 0.5.0"), "{m}");
        assert!(
            m.contains("Set it to false to keep the old behaviour"),
            "{m}"
        );
    }

    #[test]
    fn versions_compare_by_number() {
        assert!(older("0.4.9", "0.5.0"));
        assert!(older("0.9.0", "0.10.0"));
        assert!(!older("0.5.0", "0.5.0"));
        assert!(!older("1.0.0", "0.5.0"));
    }

    #[test]
    fn only_changes_since_the_previous_release_count_when_it_is_known() {
        let root = json!({});
        assert_eq!(findings_since(&root, None).len(), 3);
        let cluster = json!({ "cluster": {} });
        assert_eq!(findings_since(&cluster, None).len(), 4);
        assert_eq!(findings_since(&cluster, Some("0.8.0")).len(), 2);
        assert_eq!(findings_since(&root, Some("0.4.0")).len(), 2);
        assert_eq!(findings_since(&root, Some("0.5.0")).len(), 1);
    }

    #[test]
    fn lists_are_visited_per_entry() {
        let change = ChangedDefault {
            path: "streams[].backup.mode",
            from: "a",
            to: "b",
            since: "9.9.9",
            effect: "",
            needs_section: false,
        };
        let mut out = Vec::new();
        visit(
            &json!({ "streams": [{ "backup": { "mode": "x" } }, { "id": "s2" }] }),
            &["streams[]", "backup", "mode"],
            "",
            &change,
            &mut out,
        );
        let paths: Vec<_> = out.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["streams[1].backup.mode"]);
    }
}
