//! Component filters: which components of a stream travel down the chain, by
//! type, per output, per link peer, per `gammity` input and mirror rule, and for the cluster.
//!
//! One vocabulary for every level: the role selectors of [`PidSelector`] (`video`, `audio`,
//! `audio:<lang>`, `audio#<n>`, `subtitle`, `subtitle:<lang>`, `teletext`, `scte35`, `data`,
//! `codec:<name>`) plus the table kinds `eit` (both kinds), `eit_pf`, `eit_schedule`, `sdt`,
//! `nit`, `tdt`, `tot` and `ca` (CAT, ECM and EMM PIDs and the CA descriptors; `cat` is
//! accepted as another name). PID numbers are not part of it: a filter follows the PMT, so a
//! component that moves to another PID stays filtered. Literal PIDs belong in
//! `processing.drop_pids`.

use std::{borrow::Cow, fmt, str::FromStr};

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::pid::PidSelector;

/// A table kind of the component vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum TableKind {
    /// EIT present/following (table ids 0x4E/0x4F).
    EitPf,
    /// EIT schedule (table ids 0x50..=0x6F).
    EitSchedule,
    /// SDT actual and other (0x42/0x46). The BAT on the same PID stays.
    Sdt,
    /// NIT (PID 0x10, and the network entry of the PAT).
    Nit,
    /// TDT (0x70).
    Tdt,
    /// TOT (0x73).
    Tot,
    /// Conditional access: the CAT, the ECM and EMM PIDs and every CA descriptor in the PMT.
    Ca,
}

impl TableKind {
    /// Every table kind, in a fixed order.
    pub const ALL: [Self; 7] = [
        Self::EitPf,
        Self::EitSchedule,
        Self::Sdt,
        Self::Nit,
        Self::Tdt,
        Self::Tot,
        Self::Ca,
    ];

    /// The name in the config.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::EitPf => "eit_pf",
            Self::EitSchedule => "eit_schedule",
            Self::Sdt => "sdt",
            Self::Nit => "nit",
            Self::Tdt => "tdt",
            Self::Tot => "tot",
            Self::Ca => "ca",
        }
    }
}

/// One component of the vocabulary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Component {
    /// Elementary streams selected by role (never a PID number, `pmt` or `pcr`).
    Es(PidSelector),
    /// A table kind.
    Table(TableKind),
    /// Both EIT kinds (`"eit"`).
    Eit,
}

impl Component {
    /// The table kinds this component names (empty for an elementary stream selector).
    #[must_use]
    pub fn tables(&self) -> &'static [TableKind] {
        match self {
            Self::Es(_) => &[],
            Self::Eit => &[TableKind::EitPf, TableKind::EitSchedule],
            Self::Table(t) => match t {
                TableKind::EitPf => &[TableKind::EitPf],
                TableKind::EitSchedule => &[TableKind::EitSchedule],
                TableKind::Sdt => &[TableKind::Sdt],
                TableKind::Nit => &[TableKind::Nit],
                TableKind::Tdt => &[TableKind::Tdt],
                TableKind::Tot => &[TableKind::Tot],
                TableKind::Ca => &[TableKind::Ca],
            },
        }
    }
}

const COMPONENT_HELP: &str = "use video, audio, subtitle, teletext, scte35 or data (optionally with :<codec>, :<lang> and #<n>, like audio:aac:nld), codec:<name>, eit, eit_pf, eit_schedule, sdt, nit, tdt, tot or ca";

impl FromStr for Component {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let table = match s {
            "eit" => return Ok(Self::Eit),
            "eit_pf" => Some(TableKind::EitPf),
            "eit_schedule" => Some(TableKind::EitSchedule),
            "sdt" => Some(TableKind::Sdt),
            "nit" => Some(TableKind::Nit),
            "tdt" => Some(TableKind::Tdt),
            "tot" => Some(TableKind::Tot),
            "ca" | "cat" => Some(TableKind::Ca),
            _ => None,
        };
        if let Some(t) = table {
            return Ok(Self::Table(t));
        }
        match s.parse::<PidSelector>() {
            Ok(PidSelector::Pid(_)) | Err(_) if s.bytes().all(|b| b.is_ascii_digit()) => {
                Err(format!(
                    "unknown component {s:?}: a filter selects components by type, not by PID number (use processing.drop_pids for a PID); {COMPONENT_HELP}"
                ))
            }
            Ok(PidSelector::Pmt | PidSelector::Pcr) => Err(format!(
                "unknown component {s:?}: the PAT, the PMT and the PCR always pass; {COMPONENT_HELP}"
            )),
            Ok(PidSelector::Fallback(alts))
                if alts.iter().any(|a| {
                    matches!(a, PidSelector::Pid(_) | PidSelector::Pmt | PidSelector::Pcr)
                }) =>
            {
                Err(format!(
                    "invalid component {s:?}: a fallback alternative must be a stream selector, not a PID number, pmt or pcr; {COMPONENT_HELP}"
                ))
            }
            Ok(sel) => Ok(Self::Es(sel)),
            Err(_) => Err(format!("unknown component {s:?}: {COMPONENT_HELP}")),
        }
    }
}

impl fmt::Display for Component {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Es(sel) => sel.fmt(f),
            Self::Eit => f.write_str("eit"),
            Self::Table(t) => f.write_str(t.as_str()),
        }
    }
}

impl Serialize for Component {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Component {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        match value {
            serde_json::Value::String(s) => s.parse().map_err(serde::de::Error::custom),
            serde_json::Value::Number(n) => Err(serde::de::Error::custom(format!(
                "unknown component {n}: a filter selects components by type, not by PID number (use processing.drop_pids for a PID); {COMPONENT_HELP}"
            ))),
            _ => Err(serde::de::Error::custom(format!(
                "a component must be a string: {COMPONENT_HELP}"
            ))),
        }
    }
}

impl JsonSchema for Component {
    fn schema_name() -> Cow<'static, str> {
        "Component".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "description": "A component by type: an elementary stream selector (`video`, `audio`, `subtitle`, `teletext`, `scte35`, `data` (other private streams), optionally followed by `:<codec>`, `:<language>` and `#<position>` counted from 0, like `audio:nld`, `audio:aac:nld` or `audio#1`; or `codec:<name>`; alternatives separated by `|` are fallbacks, the first that matches a stream is used: `audio:aac:nld | audio#0`), or a table kind: `eit` (both kinds), `eit_pf`, `eit_schedule`, `sdt`, `nit`, `tdt`, `tot`, `ca` (CAT, ECM/EMM PIDs and CA descriptors; `cat` is another name).",
            "type": "string",
            "pattern": "^(eit|eit_pf|eit_schedule|sdt|nit|tdt|tot|ca|cat|([Cc][Oo][Dd][Ee][Cc]:[A-Za-z0-9_.-]+|([Vv]ideo|[Aa]udio|[Ss]ubtitle|[Tt]eletext|[Dd]ata|[Ss][Cc][Tt][Ee]35)(:[A-Za-z0-9_.-]+){0,2}(#[0-9]+)?)( *\\| *([Cc][Oo][Dd][Ee][Cc]:[A-Za-z0-9_.-]+|([Vv]ideo|[Aa]udio|[Ss]ubtitle|[Tt]eletext|[Dd]ata|[Ss][Cc][Tt][Ee]35)(:[A-Za-z0-9_.-]+){0,2}(#[0-9]+)?))*)$"
        })
    }
}

/// Which components pass: `{ "drop": [...] }` removes the listed components, `{ "keep": [...] }`
/// removes everything that is not listed (the PAT, the PMT and the PCR always pass). A filter
/// only removes, it never adds. Both lists at once are refused by the validation; an empty
/// filter changes nothing.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ComponentFilter {
    /// Components to remove.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub drop: Vec<Component>,
    /// The only components that pass.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keep: Vec<Component>,
}

impl ComponentFilter {
    /// True when the filter changes nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.drop.is_empty() && self.keep.is_empty()
    }

    /// A filter that removes `components`.
    #[must_use]
    pub fn dropping(components: Vec<Component>) -> Self {
        Self {
            drop: components,
            keep: Vec::new(),
        }
    }

    /// Whether the filter lets the table kind `t` through.
    #[must_use]
    pub fn passes_table(&self, t: TableKind) -> bool {
        let named = |list: &[Component]| list.iter().any(|c| c.tables().contains(&t));
        !named(&self.drop) && (self.keep.is_empty() || named(&self.keep))
    }

    /// Whether the filter removes elementary streams by role.
    #[must_use]
    pub fn selects_streams(&self) -> bool {
        !self.keep.is_empty() || self.drop.iter().any(|c| matches!(c, Component::Es(_)))
    }
}

/// The per-stream cluster settings (`streams[].cluster`): the hook of intra-cluster
/// replication. Replication is not built yet; the setting is accepted and shown,
/// and takes effect when the cluster data plane copies streams between nodes.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StreamCluster {
    /// The components replication copies to other nodes. Absent or empty: the filter of the
    /// stream's `link` output. A replica cannot serve what the filter removes.
    #[serde(default, skip_serializing_if = "ComponentFilter::is_empty")]
    pub filter: ComponentFilter,
    /// The cluster nodes that run the stream: on any other node it is kept in the
    /// config but not started. Empty: every node that has it. A stream that a node holds
    /// through the shared config can so be limited to the nodes meant to run it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nodes: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn components_roundtrip() {
        for text in [
            "video",
            "audio",
            "audio:nld",
            "audio#1",
            "subtitle",
            "subtitle:eng",
            "teletext",
            "scte35",
            "data",
            "codec:h264",
            "eit",
            "eit_pf",
            "eit_schedule",
            "sdt",
            "nit",
            "tdt",
            "tot",
            "ca",
        ] {
            let c: Component = serde_json::from_value(serde_json::json!(text)).unwrap();
            assert_eq!(serde_json::to_value(&c).unwrap(), serde_json::json!(text));
        }
        let cat: Component = serde_json::from_value(serde_json::json!("cat")).unwrap();
        assert_eq!(cat, Component::Table(TableKind::Ca));
    }

    #[test]
    fn components_refuse_pids_and_garbage() {
        for v in [
            serde_json::json!(256),
            serde_json::json!("256"),
            serde_json::json!("pmt"),
            serde_json::json!("pcr"),
            serde_json::json!("epg"),
            serde_json::json!("audio:xx"),
            serde_json::json!(true),
        ] {
            assert!(
                serde_json::from_value::<Component>(v.clone()).is_err(),
                "{v}"
            );
        }
        let e = serde_json::from_value::<Component>(serde_json::json!(256))
            .unwrap_err()
            .to_string();
        assert!(e.contains("drop_pids"), "{e}");
    }

    #[test]
    fn table_passing() {
        let f: ComponentFilter =
            serde_json::from_value(serde_json::json!({ "drop": ["eit", "scte35"] })).unwrap();
        assert!(!f.passes_table(TableKind::EitPf));
        assert!(!f.passes_table(TableKind::EitSchedule));
        assert!(f.passes_table(TableKind::Sdt));
        assert!(f.selects_streams());
        let k: ComponentFilter =
            serde_json::from_value(serde_json::json!({ "keep": ["video", "eit_pf"] })).unwrap();
        assert!(k.passes_table(TableKind::EitPf));
        assert!(!k.passes_table(TableKind::EitSchedule));
        assert!(!k.passes_table(TableKind::Tdt));
        assert!(ComponentFilter::default().is_empty());
        assert!(
            serde_json::from_value::<ComponentFilter>(serde_json::json!({ "drop": ["x"] }))
                .is_err()
        );
    }
}
