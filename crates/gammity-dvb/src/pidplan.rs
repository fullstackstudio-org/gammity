//! [`plan`]: which PIDs the demux passes, from the subscribers' [`Demand`] and the PAT and
//! PMTs of the transponder (DVB-AD-5, DVB-AD-6).
//!
//! - Always (also without subscribers): `0x0000`, `0x0001`, `0x0010`, `0x0011`, `0x0014` and
//!   every PMT PID of the PAT, so the service list stays current.
//! - Per wanted program: its PMT PID, PCR PID, elementary streams and ECM PIDs, plus the EIT
//!   (`0x0012`) once at least one program is wanted.
//! - Every PID of [`Demand::pids`].
//! - With T2-MI (`t2mi` on the adapter) the subscribers' demand is about the inner stream, which
//!   no hardware filter can select from: the plan is the PAT and the T2-MI PID of the outer TS
//!   (the PID is configured, so the outer PMT is not needed), or the whole TS in budget mode.
//! - The whole TS (`0x2000`) when a subscriber wants every program (`programs: None`), in
//!   budget mode (`pid_filter: off`) with at least one subscriber, or when the plan would need
//!   more than `max_filters` PIDs.
//!
//! `Demand::pids: None` adds no PIDs: it is what every program subscriber sends
//! ([`Demand::programs`]), so it cannot mean "every PID" here; a subscriber that wants the
//! whole transport stream says so with `programs: None` ([`Demand::all`]).

use std::collections::BTreeSet;

use gammity_config::model::PidFilterMode;
use gammity_core::Demand;

use crate::{
    backend::FilterPlan,
    si::{AdapterServices, CAT_PID, EIT_PID, NIT_PID, PAT_PID, SDT_PID, TDT_PID},
};

/// The PIDs filtered even without subscribers (PMT PIDs come on top).
pub const BASE_PIDS: [u16; 5] = [PAT_PID, CAT_PID, NIT_PID, SDT_PID, TDT_PID];

/// What a plan is computed from.
#[derive(Debug, Clone, Copy)]
pub struct PlanInput<'a> {
    /// The union of the subscribers' demand; `None` without subscribers.
    pub demand: Option<&'a Demand>,
    /// The tables of the transponder.
    pub services: &'a AdapterServices,
    /// The configured filter mode.
    pub mode: PidFilterMode,
    /// Most PID filters before the whole TS is taken.
    pub max_filters: usize,
    /// The PID that carries T2-MI, when the adapter decapsulates it. `services` then describes
    /// the inner stream.
    pub t2mi_pid: Option<u16>,
}

/// Why the plan is what it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanReason {
    /// Filters per PID.
    Pids,
    /// A subscriber wants every program.
    WholeTsDemanded,
    /// Budget mode (`pid_filter: off`).
    BudgetMode,
    /// More PIDs than filters: the fallback to the whole TS.
    TooManyPids {
        /// PIDs the plan needed.
        count: usize,
        /// Filters allowed.
        max: usize,
    },
}

impl PlanReason {
    /// Whether this is a fallback (reported as a `filter_fallback` event).
    #[must_use]
    pub fn is_fallback(self) -> bool {
        matches!(self, Self::TooManyPids { .. })
    }
}

/// A computed plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Planned {
    /// The PIDs (or the whole TS).
    pub plan: FilterPlan,
    /// Why.
    pub reason: PlanReason,
}

/// The plan of an adapter with T2-MI: PAT and the T2-MI PID, or everything in budget mode
/// while somebody listens.
fn plan_t2mi(input: &PlanInput<'_>, pid: u16) -> Planned {
    if input.demand.is_some() && input.mode == PidFilterMode::Off {
        return Planned {
            plan: FilterPlan::WholeTs,
            reason: PlanReason::BudgetMode,
        };
    }
    Planned {
        plan: FilterPlan::Pids(BTreeSet::from([PAT_PID, pid & 0x1FFF])),
        reason: PlanReason::Pids,
    }
}

/// The PIDs the program subscribers and the base need, before any fallback.
#[must_use]
pub fn wanted_pids(demand: Option<&Demand>, services: &AdapterServices) -> BTreeSet<u16> {
    let mut pids: BTreeSet<u16> = BASE_PIDS.into_iter().collect();
    pids.extend(services.pmt_pids());
    if let Some(d) = demand {
        if let Some(programs) = &d.programs {
            if !programs.is_empty() {
                pids.insert(EIT_PID);
            }
            for pnr in programs {
                let Some(service) = services.services.get(pnr) else {
                    // Not in the PAT (yet): nothing to filter for it.
                    continue;
                };
                pids.insert(service.pmt_pid);
                if let Some(pmt) = &service.pmt {
                    pids.extend(pmt.pids());
                }
            }
        }
        if let Some(extra) = &d.pids {
            pids.extend(extra.iter().copied().filter(|p| *p < 0x1FFF));
        }
    }
    pids
}

/// Computes the filter plan. See the [module documentation](self).
#[must_use]
pub fn plan(input: &PlanInput<'_>) -> Planned {
    if let Some(pid) = input.t2mi_pid {
        return plan_t2mi(input, pid);
    }
    if let Some(d) = input.demand {
        if d.programs.is_none() {
            return Planned {
                plan: FilterPlan::WholeTs,
                reason: PlanReason::WholeTsDemanded,
            };
        }
        if input.mode == PidFilterMode::Off {
            return Planned {
                plan: FilterPlan::WholeTs,
                reason: PlanReason::BudgetMode,
            };
        }
    }
    let pids = wanted_pids(input.demand, input.services);
    if pids.len() > input.max_filters {
        return Planned {
            plan: FilterPlan::WholeTs,
            reason: PlanReason::TooManyPids {
                count: pids.len(),
                max: input.max_filters,
            },
        };
    }
    Planned {
        plan: FilterPlan::Pids(pids),
        reason: PlanReason::Pids,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::si::{NoCaHook, SiMonitor};
    use crate::testing::{MptsSpec, ProgramSpec, build_mpts};

    fn services() -> AdapterServices {
        let mut a = ProgramSpec::new(101, 0x100, &[(0x1B, 0x101), (0x0F, 0x102)]);
        a.ecm = vec![(0x0B00, 0x150)];
        let b = ProgramSpec::new(102, 0x200, &[(0x1B, 0x201), (0x03, 0x202)]);
        let c = ProgramSpec::new(103, 0x300, &[(0x1B, 0x301)]);
        let mut m = SiMonitor::new(Arc::new(NoCaHook));
        m.push_chunk(&build_mpts(&MptsSpec::new(vec![a, b, c])));
        m.services().clone()
    }

    fn pids(list: &[u16]) -> FilterPlan {
        FilterPlan::Pids(list.iter().copied().collect())
    }

    fn input<'a>(demand: Option<&'a Demand>, services: &'a AdapterServices) -> PlanInput<'a> {
        PlanInput {
            demand,
            services,
            mode: PidFilterMode::Auto,
            max_filters: 64,
            t2mi_pid: None,
        }
    }

    const BASE: [u16; 8] = [0x00, 0x01, 0x10, 0x11, 0x14, 0x100, 0x200, 0x300];

    #[test]
    fn without_subscribers_only_the_base_is_filtered() {
        let s = services();
        let p = plan(&input(None, &s));
        assert_eq!(p.plan, pids(&BASE));
        assert_eq!(p.reason, PlanReason::Pids);
        // Budget mode without subscribers: still only the base.
        let p = plan(&PlanInput {
            mode: PidFilterMode::Off,
            ..input(None, &s)
        });
        assert_eq!(p.plan, pids(&BASE));
    }

    #[test]
    fn programs_add_their_pids_and_the_eit() {
        let s = services();
        let d = Demand::programs([101, 102]);
        let mut expected = BASE.to_vec();
        expected.extend([0x12, 0x101, 0x102, 0x150, 0x201, 0x202]);
        assert_eq!(plan(&input(Some(&d), &s)).plan, pids(&expected));
        let d = Demand::programs([102]);
        let mut expected = BASE.to_vec();
        expected.extend([0x12, 0x201, 0x202]);
        assert_eq!(plan(&input(Some(&d), &s)).plan, pids(&expected));
    }

    #[test]
    fn unknown_programs_and_extra_pids() {
        let s = services();
        let d = Demand {
            programs: Some(BTreeSet::from([999])),
            pids: Some(BTreeSet::from([0x1F0, 0x1FFF])),
            ..Demand::default()
        };
        let mut expected = BASE.to_vec();
        expected.extend([0x12, 0x1F0]);
        assert_eq!(plan(&input(Some(&d), &s)).plan, pids(&expected));
        // An EPG-like tap: no programs, only PIDs (no EIT added for it).
        let d = Demand {
            programs: Some(BTreeSet::new()),
            pids: Some(BTreeSet::from([0x12])),
            ..Demand::default()
        };
        let mut expected = BASE.to_vec();
        expected.push(0x12);
        assert_eq!(plan(&input(Some(&d), &s)).plan, pids(&expected));
    }

    #[test]
    fn whole_ts_cases() {
        let s = services();
        let all = Demand::all();
        let p = plan(&input(Some(&all), &s));
        assert_eq!(
            (p.plan, p.reason),
            (FilterPlan::WholeTs, PlanReason::WholeTsDemanded)
        );
        let one = Demand::programs([101]);
        let p = plan(&PlanInput {
            mode: PidFilterMode::Off,
            ..input(Some(&one), &s)
        });
        assert_eq!(
            (p.plan, p.reason),
            (FilterPlan::WholeTs, PlanReason::BudgetMode)
        );
        let p = plan(&PlanInput {
            max_filters: 10,
            ..input(Some(&one), &s)
        });
        assert_eq!(p.plan, FilterPlan::WholeTs);
        assert_eq!(p.reason, PlanReason::TooManyPids { count: 12, max: 10 });
        assert!(p.reason.is_fallback());
        // `on` behaves like `auto`; only the logging differs.
        let p = plan(&PlanInput {
            mode: PidFilterMode::On,
            ..input(Some(&one), &s)
        });
        assert_eq!(p.reason, PlanReason::Pids);
    }

    #[test]
    fn t2mi_filters_the_pat_and_the_t2mi_pid_only() {
        fn t2mi_plan<'a>(
            demand: Option<&'a Demand>,
            mode: PidFilterMode,
            services: &'a AdapterServices,
        ) -> Planned {
            plan(&PlanInput {
                t2mi_pid: Some(0x1000),
                mode,
                ..input(demand, services)
            })
        }
        let s = services();
        // The inner programs do not matter for the hardware filter.
        let demands = [None, Some(Demand::all()), Some(Demand::programs([101]))];
        for demand in &demands {
            let p = t2mi_plan(demand.as_ref(), PidFilterMode::Auto, &s);
            assert_eq!(p.plan, pids(&[0x00, 0x1000]));
            assert_eq!(p.reason, PlanReason::Pids);
        }
        // Budget mode takes everything, but only while somebody listens.
        assert_eq!(
            t2mi_plan(None, PidFilterMode::Off, &s).plan,
            pids(&[0x00, 0x1000])
        );
        let all = Demand::all();
        let p = t2mi_plan(Some(&all), PidFilterMode::Off, &s);
        assert_eq!(
            (p.plan, p.reason),
            (FilterPlan::WholeTs, PlanReason::BudgetMode)
        );
    }

    #[test]
    fn an_empty_transponder_plans_the_base() {
        let s = AdapterServices::default();
        let d = Demand::programs([101]);
        let mut expected = BASE_PIDS.to_vec();
        expected.push(0x12);
        assert_eq!(plan(&input(Some(&d), &s)).plan, pids(&expected));
    }
}
