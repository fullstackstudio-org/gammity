//! Builders for the regenerated PSI/SI of the output: PAT, PMT (with descriptor hooks) and the
//! SDT of the one outgoing service.
//!
//! [`build_output`] turns the [`Layout`] of the selected program into the [`PidTable`] and the
//! output PAT/PMT, so table and PSI always agree. [`build_sdt`] builds the SDT actual from the
//! live service settings ([`LiveService`]), what the input SDT said about the service
//! ([`InputService`]) and the output ids.
//!
//! # PCR on a dropped PID
//!
//! When the PCR PID of the program is dropped (by `drop_pids`, `keep_pids` or `languages`) the
//! program would lose its clock. Instead of dropping those packets the table marks the PID
//! [`PidAction::PcrOnly`]: packets that carry a PCR are rewritten to adaptation-field-only
//! packets that keep just the PCR (and the discontinuity flag), all other packets of the PID
//! are dropped. The output PMT keeps pointing its `PCR_PID` at that (possibly remapped) PID.

use std::fmt;
use std::sync::Arc;

use arc_swap::ArcSwap;
use gammity_ts::descriptor::ServiceDescriptor;
use gammity_ts::packet::{PID_CAT, PID_NULL};
use gammity_ts::psi::{PID_EIT, PID_NIT, PID_SDT, PID_TDT};
use gammity_ts::text::{Charset, DvbString, encode_bounded};
use gammity_ts::{
    Cat, KnownDescriptor, Pat, PatEntry, Pmt, PmtStream, Sdt, SdtService, StreamKind,
};

use crate::analyzer::psi::PidSet;
use crate::stream::stages::ca::{
    CaMode, ecm_pids, is_scrambled_program, remap_ca_descriptors, strip_ca_descriptors,
};
use crate::stream::stages::eit_feed::EitFeed;
use crate::stream::stages::filter_remap::{PidAction, PidTable};
use crate::stream::stages::layout::{Layout, resolve};
use crate::stream::stages::{
    EitPolicy, InputProgram, OutputPsi, ProcessingSpec, SiPolicy, TdtPolicy,
};

/// Hook into the regenerated PMT, to add or remove descriptors (CAS will add CA descriptors
/// here). Called on every rebuild of the output PMT, never on the packet path.
pub trait PmtHook: Send + Sync + fmt::Debug + 'static {
    /// Adjusts the descriptors of the output PMT. `input` is the PMT of the input program,
    /// `output` the regenerated one with output PIDs. A hook must only change descriptors: the
    /// program number, PCR PID and the list of streams and their PIDs are fixed by the layout.
    fn rewrite_pmt(&self, input: &Pmt, output: &mut Pmt);
}

/// Output PIDs must not be PSI/reserved PIDs or the null PID.
fn usable_out_pid(pid: u16) -> bool {
    (0x0010..PID_NULL).contains(&pid)
}

/// CA data the PSI builder needs besides the spec: the CA mode in force for the input on air
/// and the input CAT (for the EMM PIDs).
#[derive(Debug, Clone, Copy, Default)]
pub struct CaContext<'a> {
    /// `Strip` or `Pass` (an unresolved `Auto` counts as `Pass`).
    pub mode: CaMode,
    /// The CAT of the input, if known.
    pub cat: Option<&'a Cat>,
}

/// First PID tried for an ECM PID that has to move (MUX-AD-6 keeps 0x1F00..0x1FFE for ECM/EMM).
const CA_PID_RANGE_START: u16 = 0x1F00;

/// [`build_output_with`] for an input that does not descramble and an unknown CAT.
pub fn build_output(
    spec: &ProcessingSpec,
    input: &InputProgram,
    hooks: &[Arc<dyn PmtHook>],
) -> (PidTable, OutputPsi, Option<u16>) {
    let ca = CaContext {
        mode: spec.ca.effective(false),
        cat: None,
    };
    build_output_with(spec, input, hooks, ca)
}

/// Builds the PID table and the regenerated PAT/PMT for `input` (regenerate mode).
///
/// Selectors, languages and the PID layout are resolved by [`resolve`]. An output PID that
/// collides with one already in use (or is reserved) drops the later stream, with a warning.
/// SI that passes (`cat`, `nit`, `tdt` set to `pass`) is forwarded unchanged on its own PID;
/// SDT and EIT are never forwarded as they are (the SDT is regenerated, the EIT rewritten by
/// the selector). Returns the table, the output PSI and the output PCR PID.
///
/// For a program with CA descriptors `ca.mode` decides (see [`super::ca`]): `Strip` removes
/// the CA descriptors and drops the CAT; `Pass` forwards every ECM PID the descriptors name (an
/// ECM PID that collides with an output PID moves to a free PID from 0x1F00, and the
/// descriptors follow), the CAT and the EMM PIDs it names.
pub fn build_output_with(
    spec: &ProcessingSpec,
    input: &InputProgram,
    hooks: &[Arc<dyn PmtHook>],
    ca: CaContext<'_>,
) -> (PidTable, OutputPsi, Option<u16>) {
    build_output_with_layout(spec, input, &resolve(spec, input), hooks, ca)
}

/// [`build_output`] with a layout decided by the caller instead of [`resolve`] (the
/// multiplexer assigns PIDs from its own blocks). `layout` must describe `input`.
pub fn build_output_with_layout(
    spec: &ProcessingSpec,
    input: &InputProgram,
    layout: &Layout,
    hooks: &[Arc<dyn PmtHook>],
    ca: CaContext<'_>,
) -> (PidTable, OutputPsi, Option<u16>) {
    let pmt = &input.pmt;
    let mut table = PidTable::drop_all();
    let mut used = PidSet::default();

    // SI PIDs we generate or forward ourselves are never available to elementary streams.
    for pid in [PID_NIT, PID_SDT, PID_EIT, 0x0013, PID_TDT] {
        used.insert(pid);
    }
    // The selector never copies input EIT packets; it appends rewritten ones, which must then
    // pass `filter_remap`.
    for (pid, pass) in [
        (PID_CAT, spec.tables.cat == SiPolicy::Pass),
        (PID_NIT, spec.tables.nit == SiPolicy::Pass),
        (PID_EIT, spec.tables.eit == EitPolicy::Pass),
        (PID_TDT, spec.tables.tdt == TdtPolicy::Pass),
    ] {
        if pass {
            table.set(pid, PidAction::Forward(pid));
        }
    }

    let mut pmt_pid = layout.pmt_pid;
    if !usable_out_pid(pmt_pid) || used.contains(pmt_pid) {
        pmt_pid = input.pmt_pid;
    }
    // The PMT PID is only known at runtime, so a remap target can land on it. The elementary
    // streams (and the PCR) keep the PID they were asked for; the PMT moves to a free one.
    let mut wanted = PidSet::default();
    for s in &layout.streams {
        wanted.insert(s.output_pid);
    }
    if let Some(p) = layout.pcr_pid {
        wanted.insert(p);
    }
    if wanted.contains(pmt_pid) {
        let moved = (0x1000..PID_NULL).find(|p| !wanted.contains(*p) && *p != pmt_pid);
        if let Some(free) = moved {
            tracing::warn!(
                program = pmt.program_number,
                from = pmt_pid,
                to = free,
                "a PID remap target equals the output PMT PID; the PMT moved to a free PID"
            );
            pmt_pid = free;
        }
    }
    used.insert(pmt_pid);

    let mut streams = Vec::with_capacity(layout.streams.len());
    for s in &layout.streams {
        let out = s.output_pid;
        if !usable_out_pid(out) || used.contains(out) {
            tracing::warn!(
                input_pid = s.input_pid,
                output_pid = out,
                "output PID collides or is reserved; stream dropped"
            );
            continue;
        }
        let Some(input_stream) = pmt.streams.get(s.index) else {
            continue;
        };
        used.insert(out);
        table.set(s.input_pid, PidAction::Forward(out));
        streams.push(PmtStream {
            pid: out,
            ..input_stream.clone()
        });
    }

    let pcr_pid = if pmt.pcr_pid == PID_NULL {
        None
    } else {
        match table.get(pmt.pcr_pid) {
            PidAction::Forward(out) if pmt.streams.iter().any(|s| s.pid == pmt.pcr_pid) => {
                Some(out)
            }
            _ => {
                let is_es = pmt.streams.iter().any(|s| s.pid == pmt.pcr_pid);
                let out = layout.pcr_pid.unwrap_or(pmt.pcr_pid);
                if !usable_out_pid(out) || used.contains(out) {
                    tracing::warn!(
                        input_pid = pmt.pcr_pid,
                        output_pid = out,
                        "PCR PID collides or is reserved; program sent without PCR"
                    );
                    None
                } else {
                    used.insert(out);
                    // A dedicated PCR PID that passes is forwarded whole; a dropped one (or
                    // a dropped stream that carries the PCR) keeps only its PCR packets.
                    let action = if !is_es && layout.passing.contains(pmt.pcr_pid) {
                        PidAction::Forward(out)
                    } else {
                        PidAction::PcrOnly(out)
                    };
                    table.set(pmt.pcr_pid, action);
                    Some(out)
                }
            }
        }
    };

    let scrambled = is_scrambled_program(pmt);
    let strip = ca.mode == CaMode::Strip;
    let mut ecm_out: Vec<(u16, u16)> = Vec::new();
    if scrambled && strip {
        table.set(PID_CAT, PidAction::Drop);
    } else if scrambled {
        for ecm in ecm_pids(pmt) {
            let out = if usable_out_pid(ecm) && !used.contains(ecm) {
                Some(ecm)
            } else {
                (CA_PID_RANGE_START..PID_NULL).find(|p| !used.contains(*p))
            };
            match out {
                Some(out) => {
                    used.insert(out);
                    table.set(ecm, PidAction::Forward(out));
                    ecm_out.push((ecm, out));
                }
                None => tracing::warn!(pid = ecm, "no free PID for an ECM stream; dropped"),
            }
        }
        table.set(PID_CAT, PidAction::Forward(PID_CAT));
        for d in ca.cat.map(Cat::ca_descriptors).unwrap_or_default() {
            let emm = d.ca_pid;
            if usable_out_pid(emm) && !used.contains(emm) {
                used.insert(emm);
                table.set(emm, PidAction::Forward(emm));
            }
        }
    }

    let mut program_descriptors = pmt.program_descriptors.clone();
    if spec.scte35.insert {
        add_scte35_stream(
            spec.scte35.pid,
            &mut streams,
            &mut program_descriptors,
            &mut used,
        );
    }

    let program_number = spec.set_pnr.unwrap_or(pmt.program_number);
    let transport_stream_id = spec.set_tsid.unwrap_or(input.transport_stream_id);
    let mut out_pmt = Pmt {
        program_number,
        version: 0,
        current_next: true,
        section_number: 0,
        last_section_number: 0,
        pcr_pid: pcr_pid.unwrap_or(PID_NULL),
        program_descriptors,
        streams,
    };
    if scrambled && strip {
        strip_ca_descriptors(&mut out_pmt);
    } else if scrambled {
        remap_ca_descriptors(&mut out_pmt, |pid| {
            ecm_out.iter().find(|(i, _)| *i == pid).map(|&(_, o)| o)
        });
    }
    for hook in hooks {
        let before: Vec<u16> = out_pmt.streams.iter().map(|s| s.pid).collect();
        let (number, pcr) = (out_pmt.program_number, out_pmt.pcr_pid);
        hook.rewrite_pmt(pmt, &mut out_pmt);
        // Hooks may only touch descriptors; undo anything else.
        out_pmt.program_number = number;
        out_pmt.pcr_pid = pcr;
        if out_pmt
            .streams
            .iter()
            .map(|s| s.pid)
            .ne(before.iter().copied())
        {
            tracing::warn!(hook = ?hook, "PMT hook changed the stream list; ignored");
            out_pmt.streams.retain(|s| before.contains(&s.pid));
        }
    }
    let pat = Pat::new(
        transport_stream_id,
        0,
        vec![PatEntry {
            program_number,
            pid: pmt_pid,
        }],
    );
    (
        table,
        OutputPsi {
            pat,
            pmt_pid,
            pmt: out_pmt,
        },
        pcr_pid,
    )
}

/// Adds the SCTE-35 stream for cue insertion on `pid` (`processing.scte35.insert`): when no
/// output stream uses `pid` yet, a stream type `0x86` entry; an existing SCTE-35 stream on
/// `pid` (passed through from the input) is used as it is. Either way the program loop gets
/// the `CUEI` registration descriptor when it lacks one. A PID taken by another stream (or
/// reserved) disables insertion, with a warning.
fn add_scte35_stream(
    pid: u16,
    streams: &mut Vec<PmtStream>,
    program_descriptors: &mut Vec<gammity_ts::Descriptor>,
    used: &mut PidSet,
) {
    use gammity_ts::scte35;
    match streams.iter().find(|s| s.pid == pid) {
        Some(s) if scte35::is_scte35_stream(s) => {}
        Some(_) => {
            tracing::warn!(
                pid,
                "processing.scte35.pid is used by another stream; no cue insertion"
            );
            return;
        }
        None if !usable_out_pid(pid) || used.contains(pid) => {
            tracing::warn!(
                pid,
                "processing.scte35.pid is reserved or taken; no cue insertion"
            );
            return;
        }
        None => {
            used.insert(pid);
            streams.push(PmtStream {
                stream_type: scte35::STREAM_TYPE,
                pid,
                descriptors: Vec::new(),
            });
        }
    }
    let registered = program_descriptors.iter().any(|d| {
        d.tag == gammity_ts::descriptor::tag::REGISTRATION && d.data.get(..4) == Some(b"CUEI")
    });
    if !registered {
        program_descriptors.push(scte35::cuei_registration());
    }
}

/// Service settings from the config (`processing.service`), changeable while the stream runs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ServiceSpec {
    /// Service name; `None` passes the name of the input SDT through.
    pub name: Option<String>,
    /// Provider name; `None` passes the provider of the input SDT through.
    pub provider: Option<String>,
    /// DVB service type; `None` passes the type of the input SDT through.
    pub service_type: Option<u8>,
    /// Name used when neither the config nor the input SDT names the service (the stream's
    /// display name).
    pub fallback_name: String,
    /// The stream scrambles its output itself (Simulcrypt): `free_CA_mode` is set in the SDT.
    pub scrambled: bool,
}

/// Shared, live [`ServiceSpec`] of one stream. The owner keeps one handle per stream across
/// config reloads and replaces the value on every reload; a running pipeline picks the change
/// up on its next batch, so a change of the service name needs no stream restart and only
/// moves the SDT version. Reading is lock-free.
#[derive(Debug, Clone, Default)]
pub struct LiveService(Arc<ArcSwap<ServiceSpec>>);

impl LiveService {
    /// Creates a handle holding `spec`.
    pub fn new(spec: ServiceSpec) -> Self {
        Self(Arc::new(ArcSwap::from_pointee(spec)))
    }

    /// Replaces the value (no-op when it is unchanged, so readers see no change).
    pub fn set(&self, spec: ServiceSpec) {
        if **self.0.load() != spec {
            self.0.store(Arc::new(spec));
        }
    }

    /// The current value.
    pub fn get(&self) -> Arc<ServiceSpec> {
        self.0.load_full()
    }

    /// Whether `seen` is still the current value (cheap; no reference count change).
    pub(crate) fn is_current(&self, seen: &Arc<ServiceSpec>) -> bool {
        Arc::ptr_eq(&*self.0.load(), seen)
    }
}

/// What the input SDT actual says about the selected service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputService {
    /// `original_network_id` of the input SDT.
    pub original_network_id: u16,
    /// The service descriptor (names kept in their input encoding), if any.
    pub descriptor: Option<ServiceDescriptor>,
    /// `EIT_schedule_flag`.
    pub eit_schedule: bool,
    /// `EIT_present_following_flag`.
    pub eit_present_following: bool,
    /// `free_CA_mode`.
    pub free_ca_mode: bool,
}

impl InputService {
    /// Extracts the entry of `service_id` from an SDT actual section.
    pub fn from_sdt(sdt: &Sdt, service_id: u16) -> Option<Self> {
        let s = sdt.service(service_id)?;
        Some(Self {
            original_network_id: sdt.original_network_id,
            descriptor: s.service_descriptor(),
            eit_schedule: s.eit_schedule,
            eit_present_following: s.eit_present_following,
            free_ca_mode: s.free_ca_mode,
        })
    }
}

/// `original_network_id` used when neither the config nor the input SDT gives one.
pub const DEFAULT_ONID: u16 = 1;

/// Encodes config text: ISO 6937 (the DVB default table, readable by every receiver) when it
/// can represent the text, otherwise UTF-8. At most `budget` bytes.
fn encode_text(text: &str, budget: usize) -> DvbString {
    let (bytes, _) = encode_bounded(text, Charset::Iso6937, budget);
    let s = DvbString(bytes);
    if s.decode() == text {
        return s;
    }
    DvbString(encode_bounded(text, Charset::Utf8, budget).0)
}

/// Service type derived from the components when nothing else names one.
fn derived_service_type(pmt: &Pmt) -> u8 {
    let kinds: Vec<StreamKind> = pmt.streams.iter().map(PmtStream::kind).collect();
    if kinds.contains(&StreamKind::Video) {
        0x01
    } else if kinds.contains(&StreamKind::Audio) {
        0x02
    } else {
        0x0C
    }
}

/// Builds the SDT actual of the output: one service (the output program) with a service
/// descriptor whose fields come from `live`, else from the input SDT, else from the fallback
/// name / the components. The EIT flags follow `generated` (the generated EIT, when the EIT
/// policy is [`EitPolicy::Generate`]); with [`EitPolicy::Pass`] they are as the input had them,
/// otherwise they are off.
pub fn build_sdt(
    spec: &ProcessingSpec,
    live: &ServiceSpec,
    input: Option<&InputService>,
    out: &OutputPsi,
    generated: Option<&EitFeed>,
) -> Sdt {
    let input_desc = input.and_then(|i| i.descriptor.as_ref());
    let service_type = live
        .service_type
        .or(input_desc.map(|d| d.service_type))
        .unwrap_or_else(|| derived_service_type(&out.pmt));
    // service_type + two length bytes; the rest is shared by provider and name.
    let budget = 255 - 3;
    let provider = match (&live.provider, input_desc) {
        (Some(p), _) => encode_text(p, budget / 2),
        (None, Some(d)) => d.provider_name.clone(),
        (None, None) => DvbString::default(),
    };
    let left = budget.saturating_sub(provider.0.len());
    let name = match (&live.name, input_desc) {
        (Some(n), _) => encode_text(n, left),
        (None, Some(d)) if d.service_name.0.len() <= left => d.service_name.clone(),
        _ => encode_text(&live.fallback_name, left),
    };
    let descriptor = KnownDescriptor::Service(ServiceDescriptor {
        service_type,
        provider_name: provider,
        service_name: name,
    })
    .to_descriptor();
    let eit_pass = spec.tables.eit == EitPolicy::Pass;
    let (eit_schedule, eit_present_following) = match (spec.tables.eit, generated) {
        (EitPolicy::Generate, Some(feed)) => (feed.schedule, feed.present_following),
        (EitPolicy::Generate, None) => (false, false),
        _ => (
            eit_pass && input.is_some_and(|i| i.eit_schedule),
            eit_pass && input.is_some_and(|i| i.eit_present_following),
        ),
    };
    Sdt {
        actual: true,
        transport_stream_id: out.pat.transport_stream_id,
        original_network_id: spec
            .set_onid
            .or(input.map(|i| i.original_network_id))
            .unwrap_or(DEFAULT_ONID),
        version: 0,
        current_next: true,
        section_number: 0,
        last_section_number: 0,
        services: vec![SdtService {
            service_id: out.pmt.program_number,
            eit_schedule,
            eit_present_following,
            running_status: 4,
            free_ca_mode: live.scrambled || input.is_some_and(|i| i.free_ca_mode),
            descriptors: descriptor.into_iter().collect(),
        }],
    }
}

/// Whether the first SDT can be published. The input SDT supplies more than the service
/// descriptor (original network id, EIT flags, free CA mode), so the builder waits for it
/// whenever the input carries one; only when none arrives within the carousel's grace period
/// is the SDT built from configuration and fallbacks alone. Publishing before the input SDT
/// would bump the version a moment later when it arrives.
pub fn sdt_ready(_live: &ServiceSpec, input: Option<&InputService>) -> bool {
    input.is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stream::stages::PidMapping;
    use crate::stream::stages::layout::{PidLayout, PidRef};
    use gammity_ts::Descriptor;

    fn input() -> InputProgram {
        let es = |stream_type, pid| PmtStream {
            stream_type,
            pid,
            descriptors: Vec::new(),
        };
        InputProgram {
            transport_stream_id: 9,
            pmt_pid: 0x1000,
            pmt: Pmt {
                program_number: 5,
                version: 3,
                current_next: true,
                section_number: 0,
                last_section_number: 0,
                pcr_pid: 0x100,
                program_descriptors: Vec::new(),
                streams: vec![es(0x1B, 0x100), es(0x0F, 0x101), es(0x0F, 0x102)],
            },
        }
    }

    fn map(from: u16, to: u16) -> PidMapping {
        PidMapping {
            from: PidRef::Pid(from),
            to,
        }
    }

    #[test]
    fn drop_and_remap_update_pmt_and_table() {
        let spec = ProcessingSpec {
            drop_pids: vec![PidRef::Pid(0x102)],
            pid_map: vec![map(0x100, 0x200), map(0x1000, 0x50)],
            ..ProcessingSpec::default()
        };
        let (t, psi, pcr) = build_output(&spec, &input(), &[]);
        assert_eq!(t.get(0x100), PidAction::Forward(0x200));
        assert_eq!(t.get(0x101), PidAction::Forward(0x101));
        assert_eq!(t.get(0x102), PidAction::Drop);
        assert_eq!(t.get(0x1000), PidAction::Drop, "PMT is regenerated");
        assert_eq!(pcr, Some(0x200));
        assert_eq!(psi.pmt_pid, 0x50);
        assert_eq!(psi.pat.pmt_pid(5), Some(0x50));
        assert_eq!(psi.pat.transport_stream_id, 9);
        assert_eq!(psi.pmt.pcr_pid, 0x200);
        let pids: Vec<u16> = psi.pmt.streams.iter().map(|s| s.pid).collect();
        assert_eq!(pids, vec![0x200, 0x101]);
    }

    #[test]
    fn remap_onto_the_pmt_pid_moves_the_pmt_instead_of_dropping_the_pcr() {
        // The input PMT sits on 0x1000; the video (the PCR PID) is remapped onto it.
        let spec = ProcessingSpec {
            pid_map: vec![map(0x100, 0x1000)],
            ..ProcessingSpec::default()
        };
        let (t, psi, pcr) = build_output(&spec, &input(), &[]);
        assert_eq!(t.get(0x100), PidAction::Forward(0x1000));
        assert_eq!(pcr, Some(0x1000), "the program keeps its PCR");
        assert_eq!(psi.pmt.pcr_pid, 0x1000);
        assert_eq!(psi.pmt.streams.len(), 3, "no stream is lost");
        assert_ne!(psi.pmt_pid, 0x1000, "the PMT moved");
        assert_eq!(psi.pmt_pid, 0x1001, "to the next free PID from 0x1000");
        assert_eq!(psi.pat.pmt_pid(5), Some(psi.pmt_pid));
        let out: Vec<u16> = psi.pmt.streams.iter().map(|s| s.pid).collect();
        assert!(!out.contains(&psi.pmt_pid));
    }

    #[test]
    fn dropped_pcr_pid_becomes_pcr_only_and_collisions_drop() {
        let spec = ProcessingSpec {
            keep_pids: vec![PidRef::Pid(0x101), PidRef::Pid(0x102)],
            pid_map: vec![map(0x102, 0x101)],
            ..ProcessingSpec::default()
        };
        let (t, psi, pcr) = build_output(&spec, &input(), &[]);
        assert_eq!(t.get(0x100), PidAction::PcrOnly(0x100));
        assert_eq!(t.get(0x102), PidAction::Drop, "collides with 0x101");
        assert_eq!(pcr, Some(0x100));
        assert_eq!(psi.pmt.pcr_pid, 0x100);
        assert_eq!(psi.pmt.streams.len(), 1);
    }

    #[test]
    fn set_pnr_and_tsid_rewrite_pat_and_pmt() {
        let spec = ProcessingSpec {
            set_pnr: Some(77),
            set_tsid: Some(500),
            ..ProcessingSpec::default()
        };
        let (_, psi, _) = build_output(&spec, &input(), &[]);
        assert_eq!(psi.pat.transport_stream_id, 500);
        assert_eq!(psi.pat.pmt_pid(77), Some(0x1000));
        assert_eq!(psi.pmt.program_number, 77);
    }

    #[test]
    fn normalize_gives_identical_pmt_for_different_input_pids() {
        let spec = ProcessingSpec {
            pid_layout: PidLayout::Normalize,
            set_pnr: Some(1),
            ..ProcessingSpec::default()
        };
        let mut other = input();
        other.pmt_pid = 0x0500;
        other.pmt.program_number = 33;
        other.pmt.pcr_pid = 0x0700;
        for (s, pid) in other.pmt.streams.iter_mut().zip([0x0700, 0x0701, 0x0702]) {
            s.pid = pid;
        }
        let (_, a, _) = build_output(&spec, &input(), &[]);
        let (_, b, _) = build_output(&spec, &other, &[]);
        assert_eq!(a.pmt_pid, 0x100);
        assert_eq!(a.pmt.to_section().unwrap(), b.pmt.to_section().unwrap());
        let pids: Vec<u16> = a.pmt.streams.iter().map(|s| s.pid).collect();
        assert_eq!(pids, vec![0x101, 0x110, 0x111]);
    }

    #[test]
    fn dvb_subtitles_and_teletext_keep_their_descriptors_through_remap_and_normalize() {
        let subtitling = Descriptor::new(0x59, vec![b'n', b'l', b'd', 0x10, 0, 1, 0, 1]).unwrap();
        let teletext = Descriptor::new(0x56, vec![b'n', b'l', b'd', 0x10, 0x88]).unwrap();
        let mut program = input();
        program.pmt.streams.push(PmtStream {
            stream_type: 0x06,
            pid: 0x103,
            descriptors: vec![subtitling.clone()],
        });
        program.pmt.streams.push(PmtStream {
            stream_type: 0x06,
            pid: 0x104,
            descriptors: vec![teletext.clone()],
        });
        for spec in [
            ProcessingSpec::default(),
            ProcessingSpec {
                pid_map: vec![map(0x103, 0x300)],
                ..ProcessingSpec::default()
            },
            ProcessingSpec {
                pid_layout: PidLayout::Normalize,
                ..ProcessingSpec::default()
            },
        ] {
            let (t, psi, _) = build_output(&spec, &program, &[]);
            let sub = psi
                .pmt
                .streams
                .iter()
                .find(|s| s.descriptors.contains(&subtitling))
                .expect("DVB subtitles listed with their descriptor");
            assert_eq!(sub.stream_type, 0x06);
            let ttx = psi
                .pmt
                .streams
                .iter()
                .find(|s| s.descriptors.contains(&teletext))
                .expect("teletext listed with its descriptor");
            assert_eq!(t.get(0x103), PidAction::Forward(sub.pid));
            assert_eq!(t.get(0x104), PidAction::Forward(ttx.pid));
            if spec.pid_layout == PidLayout::Normalize {
                assert_eq!((sub.pid, ttx.pid), (0x120, 0x130));
            }
        }
        // `drop_pids` by role removes them, `keep_pids` by role keeps only them.
        let spec = ProcessingSpec {
            drop_pids: vec![PidRef::Subtitle],
            ..ProcessingSpec::default()
        };
        let (t, _, _) = build_output(&spec, &program, &[]);
        assert_eq!(t.get(0x103), PidAction::Drop);
        assert_eq!(t.get(0x104), PidAction::Forward(0x104));
    }

    #[derive(Debug)]
    struct AddCa;

    impl PmtHook for AddCa {
        fn rewrite_pmt(&self, _input: &Pmt, output: &mut Pmt) {
            output
                .program_descriptors
                .push(Descriptor::new(0x09, vec![0x0B, 0x00, 0xE1, 0x00]).unwrap());
            output.program_number = 999; // not allowed; undone
        }
    }

    #[test]
    fn pmt_hooks_add_descriptors() {
        let hooks: Vec<Arc<dyn PmtHook>> = vec![Arc::new(AddCa)];
        let (_, psi, _) = build_output(&ProcessingSpec::default(), &input(), &hooks);
        assert_eq!(psi.pmt.program_descriptors.len(), 1);
        assert_eq!(psi.pmt.program_number, 5);
    }

    #[test]
    fn sdt_takes_config_then_input_then_fallback() {
        let spec = ProcessingSpec {
            set_onid: Some(0x2000),
            ..ProcessingSpec::default()
        };
        let (_, out, _) = build_output(&spec, &input(), &[]);
        let input_service = InputService {
            original_network_id: 7,
            descriptor: Some(ServiceDescriptor::new(0x19, "In P", "In N", Charset::Utf8)),
            eit_schedule: true,
            eit_present_following: true,
            free_ca_mode: false,
        };
        let live = ServiceSpec {
            name: Some("Mine".into()),
            fallback_name: "fb".into(),
            ..ServiceSpec::default()
        };
        let sdt = build_sdt(&spec, &live, Some(&input_service), &out, None);
        let s = &sdt.services[0];
        assert_eq!(s.service_id, 5);
        assert_eq!(sdt.original_network_id, 0x2000);
        assert_eq!(sdt.transport_stream_id, 9);
        assert_eq!(s.name().as_deref(), Some("Mine"));
        assert_eq!(s.provider().as_deref(), Some("In P"));
        assert_eq!(s.service_descriptor().unwrap().service_type, 0x19);
        assert!(s.eit_present_following, "EIT passes by default");
        // Roundtrip through the wire format.
        let parsed = Sdt::parse(&sdt.to_section().unwrap()).unwrap();
        assert_eq!(parsed.services[0].name().as_deref(), Some("Mine"));
        assert!(!s.free_ca_mode);
        // A stream that scrambles itself sets free_CA_mode.
        let scrambled = ServiceSpec {
            scrambled: true,
            ..live
        };
        let sdt = build_sdt(&spec, &scrambled, Some(&input_service), &out, None);
        assert!(sdt.services[0].free_ca_mode);

        let none = ServiceSpec {
            fallback_name: "Fallback".into(),
            ..ServiceSpec::default()
        };
        assert!(!sdt_ready(&none, None));
        let sdt = build_sdt(&ProcessingSpec::default(), &none, None, &out, None);
        assert_eq!(sdt.services[0].name().as_deref(), Some("Fallback"));
        assert_eq!(sdt.original_network_id, DEFAULT_ONID);
        assert_eq!(
            sdt.services[0].service_descriptor().unwrap().service_type,
            0x01
        );
    }

    #[test]
    fn live_service_change_is_seen() {
        let live = LiveService::new(ServiceSpec::default());
        let seen = live.get();
        live.set(ServiceSpec::default());
        assert!(live.is_current(&seen), "same value: no change");
        live.set(ServiceSpec {
            name: Some("x".into()),
            ..ServiceSpec::default()
        });
        assert!(!live.is_current(&seen));
    }
}
