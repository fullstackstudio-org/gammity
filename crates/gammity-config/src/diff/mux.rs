//! The diff of `multiplexes[]` (design addendum MUX-AD-11).
//!
//! Multiplexes are matched on `id`; a disabled multiplex counts as absent. How one multiplex
//! changes:
//!
//! | Change | Result |
//! |---|---|
//! | `name`, `description`, `tags`, `play` | [`MuxChange::UpdateMeta`] |
//! | `outputs` | [`MuxChange::ReconcileOutputs`] |
//! | a service added or removed; a service's `name`, `provider`, `type`, `lcn`, `visible` or `eit`; `tsid`, `onid`, `network_id`, `network_name`, `nit`, `time`, `si`, `eit`, `charset`, `provider` | [`MuxChange::UpdateLive`] |
//! | a service's `service_id`, `stream`, `pnr`, `pid_base` or `scramble` | [`MuxChange::UpdateLive`] with that service [`ServiceChange::Replaced`] |
//! | `bitrate_kbps`, `delay_ms`, `pids` | [`MuxChange::Restart`] |
//! | new or newly enabled / gone or disabled | [`MuxChange::Added`] / [`MuxChange::Removed`] |
//!
//! [`MuxChange::UpdateLive`] also covers the outputs: [`MuxDiff::outputs_changed`] says whether
//! they differ. When the NIT-relevant part of a multiplex changes (or it is added or removed),
//! every other multiplex of the same `network_id` that lists its network gets at least
//! [`MuxChange::UpdateLive`], so its NIT is rebuilt.

use std::fmt;

use crate::model::{Config, Multiplex, MuxService};

/// What happens to one multiplex.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MuxChange {
    /// Nothing changed.
    Unchanged,
    /// Only descriptive fields changed; nothing restarts.
    UpdateMeta,
    /// Only the outputs (and maybe descriptive fields) changed; the multiplex keeps running.
    ReconcileOutputs,
    /// Services and/or tables change while the multiplex keeps running. The outputs are
    /// reconciled too when [`MuxDiff::outputs_changed`] is set.
    UpdateLive,
    /// The multiplexer task restarts (bus and outputs stay).
    Restart,
    /// A new (or newly enabled) multiplex.
    Added,
    /// The multiplex is gone (or disabled).
    Removed,
}

impl MuxChange {
    /// Stable lowercase name, for logs and the API.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unchanged => "unchanged",
            Self::UpdateMeta => "update_meta",
            Self::ReconcileOutputs => "reconcile_outputs",
            Self::UpdateLive => "update_live",
            Self::Restart => "restart",
            Self::Added => "added",
            Self::Removed => "removed",
        }
    }

    /// Strength of a change when two causes apply to the same multiplex.
    fn rank(self) -> u8 {
        match self {
            Self::Unchanged => 0,
            Self::UpdateMeta => 1,
            Self::ReconcileOutputs => 2,
            Self::UpdateLive => 3,
            Self::Restart => 4,
            Self::Added | Self::Removed => 5,
        }
    }

    fn max(self, other: Self) -> Self {
        if other.rank() > self.rank() {
            other
        } else {
            self
        }
    }
}

impl fmt::Display for MuxChange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What happens to one service of a multiplex.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ServiceChange {
    /// A new service: a PID block is assigned and the stream is subscribed.
    Added,
    /// The service is gone: its block is released and the stream is dropped.
    Removed,
    /// `stream`, `pnr`, `pid_base` or `scramble` changed: only this service is taken down and
    /// put up again.
    Replaced,
    /// Only SI fields changed (`name`, `provider`, `type`, `lcn`, `visible`, `eit`): the
    /// affected tables get a new version.
    UpdatedSi,
}

impl ServiceChange {
    /// Stable lowercase name, for logs and the API.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Removed => "removed",
            Self::Replaced => "replaced",
            Self::UpdatedSi => "updated_si",
        }
    }
}

impl fmt::Display for ServiceChange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The change of one service (matched on `service_id`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServiceDiff {
    /// The `service_id` (the old one for a removal).
    pub service_id: u16,
    /// What happens to it.
    pub change: ServiceChange,
}

/// The change of one multiplex.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MuxDiff {
    /// Multiplex id.
    pub id: String,
    /// What happens to it.
    pub change: MuxChange,
    /// Whether the outputs differ (always true for [`MuxChange::Added`]).
    pub outputs_changed: bool,
    /// The changed services, removals first (empty for a multiplex that is added or removed).
    pub services: Vec<ServiceDiff>,
}

/// The enabled multiplex `id` of `c`.
fn enabled<'a>(c: &'a Config, id: &str) -> Option<&'a Multiplex> {
    c.multiplexes.iter().find(|m| m.enabled && m.id == id)
}

/// Compares the multiplexes of two configs: removals first, then in the order of the new config.
/// Multiplexes that are disabled in both configs are left out.
pub(super) fn multiplexes(old: &Config, new: &Config) -> Vec<MuxDiff> {
    let mut out = Vec::new();
    for o in old.multiplexes.iter().filter(|m| m.enabled) {
        if enabled(new, &o.id).is_none() {
            out.push(MuxDiff {
                id: o.id.clone(),
                change: MuxChange::Removed,
                outputs_changed: false,
                services: Vec::new(),
            });
        }
    }
    for n in new.multiplexes.iter().filter(|m| m.enabled) {
        out.push(match enabled(old, &n.id) {
            None => MuxDiff {
                id: n.id.clone(),
                change: MuxChange::Added,
                outputs_changed: true,
                services: Vec::new(),
            },
            Some(o) => mux_diff(o, n),
        });
    }
    refresh_networks(old, new, &mut out);
    out
}

/// Whether the part of a multiplex that other multiplexes put in their NIT differs.
fn nit_view_changed(old: &Multiplex, new: &Multiplex) -> bool {
    fn view(m: &Multiplex) -> impl PartialEq + '_ {
        (
            m.tsid,
            m.onid,
            m.network_id,
            m.network_name.as_deref(),
            m.charset,
            &m.nit,
            m.services
                .iter()
                .map(|s| (s.service_id, s.service_type, s.lcn, s.visible))
                .collect::<Vec<_>>(),
        )
    }
    view(old) != view(new)
}

/// Gives the multiplexes whose network changed at least [`MuxChange::UpdateLive`].
fn refresh_networks(old: &Config, new: &Config, diffs: &mut [MuxDiff]) {
    let mut networks: Vec<u16> = Vec::new();
    let mut note = |id: Option<u16>| {
        if let Some(id) = id
            && !networks.contains(&id)
        {
            networks.push(id);
        }
    };
    for d in diffs.iter() {
        let (o, n) = (enabled(old, &d.id), enabled(new, &d.id));
        match (d.change, o, n) {
            (MuxChange::Removed, Some(o), _) => note(o.network_id),
            (MuxChange::Added, _, Some(n)) => note(n.network_id),
            (_, Some(o), Some(n)) if nit_view_changed(o, n) => {
                note(o.network_id);
                note(n.network_id);
            }
            _ => {}
        }
    }
    for d in diffs.iter_mut() {
        if matches!(d.change, MuxChange::Added | MuxChange::Removed) {
            continue;
        }
        let Some(n) = enabled(new, &d.id) else {
            continue;
        };
        if n.lists_network() && n.network_id.is_some_and(|id| networks.contains(&id)) {
            d.change = d.change.max(MuxChange::UpdateLive);
        }
    }
}

/// How multiplex `old` becomes `new` (same id, both enabled).
fn mux_diff(old: &Multiplex, new: &Multiplex) -> MuxDiff {
    // Destructuring without `..` makes a new field a compile error here, so it cannot be
    // forgotten in the table above.
    let Multiplex {
        id: _,
        name: old_name,
        description: old_description,
        tags: old_tags,
        enabled: _,
        tsid: old_tsid,
        onid: old_onid,
        network_id: old_network_id,
        network_name: old_network_name,
        provider: old_provider,
        charset: old_charset,
        bitrate_kbps: old_bitrate,
        delay_ms: old_delay,
        pids: old_pids,
        si: old_si,
        nit: old_nit,
        eit: old_eit,
        time: old_time,
        services: old_services,
        custom_tables: old_custom_tables,
        outputs: old_outputs,
        play: old_play,
        cluster: old_cluster,
        placement: old_placement,
    } = old;
    let Multiplex {
        id: _,
        name,
        description,
        tags,
        enabled: _,
        tsid,
        onid,
        network_id,
        network_name,
        provider,
        charset,
        bitrate_kbps,
        delay_ms,
        pids,
        si,
        nit,
        eit,
        time,
        services,
        custom_tables,
        outputs,
        play,
        cluster,
        placement,
    } = new;

    let mut change = MuxChange::Unchanged;
    if (old_name, old_description, old_tags, old_play) != (name, description, tags, play) {
        change = change.max(MuxChange::UpdateMeta);
    }
    // Where it runs: on this node its push outputs change their gate (task 15.7).
    let outputs_changed =
        old_outputs != outputs || old_cluster != cluster || old_placement != placement;
    if outputs_changed {
        change = change.max(MuxChange::ReconcileOutputs);
    }
    let live = (
        old_tsid,
        old_onid,
        old_network_id,
        old_network_name,
        old_provider,
        old_charset,
        old_si,
        old_nit,
        old_eit,
        old_time,
        old_custom_tables,
    ) != (
        tsid,
        onid,
        network_id,
        network_name,
        provider,
        charset,
        si,
        nit,
        eit,
        time,
        custom_tables,
    );
    let service_changes = service_diffs(old_services, services);
    // The same services in another order: the tables are rebuilt in the new order.
    let reordered = old_services != services
        && service_changes.is_empty()
        && old_services
            .iter()
            .map(|s| s.service_id)
            .collect::<Vec<_>>()
            != services.iter().map(|s| s.service_id).collect::<Vec<_>>();
    if live || !service_changes.is_empty() || reordered {
        change = change.max(MuxChange::UpdateLive);
    }
    if (old_bitrate, old_delay, old_pids) != (bitrate_kbps, delay_ms, pids) {
        change = change.max(MuxChange::Restart);
    }
    MuxDiff {
        id: new.id.clone(),
        change,
        outputs_changed,
        services: service_changes,
    }
}

/// The changed services, matched on `service_id`: removals first, then in the new order.
fn service_diffs(old: &[MuxService], new: &[MuxService]) -> Vec<ServiceDiff> {
    let mut out = Vec::new();
    for o in old {
        if !new.iter().any(|n| n.service_id == o.service_id) {
            out.push(ServiceDiff {
                service_id: o.service_id,
                change: ServiceChange::Removed,
            });
        }
    }
    for n in new {
        let change = match old.iter().find(|o| o.service_id == n.service_id) {
            None => Some(ServiceChange::Added),
            Some(o) if o == n => None,
            Some(o) => Some(
                if (&o.stream, o.pnr, o.pid_base, &o.scramble)
                    != (&n.stream, n.pnr, n.pid_base, &n.scramble)
                {
                    ServiceChange::Replaced
                } else {
                    ServiceChange::UpdatedSi
                },
            ),
        };
        if let Some(change) = change {
            out.push(ServiceDiff {
                service_id: n.service_id,
                change,
            });
        }
    }
    out
}
