//! [`SiMonitor`]: follows the PAT, CAT, NIT actual, SDT actual and every PMT of the tuned
//! transponder and keeps an [`AdapterServices`] snapshot of them.
//!
//! The monitor gets copies of the packets on its PIDs from the DVR pump (through a bounded
//! channel; when it is full packets are dropped, never the stream). SI from the air is
//! hostile input: sections are reassembled by the bounded [`SectionAssembler`], parsed by the
//! panic-free parsers of `gammity-ts` (CRC checked), and the number of services is capped at
//! [`MAX_SERVICES`].
//!
//! The raw PMT and CAT sections and the CA descriptors are kept for conditional access
//! (DVB-AD-10): a [`CaHook`] hears about every new PMT and CAT version and every retune.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::Arc,
    time::Duration,
};

use gammity_config::model::Adapter;
use gammity_core::Demand;

use crate::{backend::TunerBackend, status::CiStatus};

use gammity_ts::{
    Cat, KnownDescriptor, Nit, Pat, Pmt, Sdt, SectionAssembler, TsPacket,
    descriptor::Descriptor,
    psi::{
        PsiError, TABLE_ID_CAT, TABLE_ID_NIT_ACTUAL, TABLE_ID_NIT_OTHER, TABLE_ID_PAT,
        TABLE_ID_PMT, TABLE_ID_SDT_ACTUAL, pmt::StreamKind,
    },
};

/// Most services (programs) kept per transponder.
pub const MAX_SERVICES: usize = 1024;
/// Most other networks whose NIT is kept (NIT other).
pub const MAX_OTHER_NETWORKS: usize = 32;

/// PID of the PAT.
pub const PAT_PID: u16 = 0x0000;
/// PID of the CAT.
pub const CAT_PID: u16 = 0x0001;
/// PID of the NIT.
pub const NIT_PID: u16 = 0x0010;
/// PID of the SDT (and BAT).
pub const SDT_PID: u16 = 0x0011;
/// PID of the EIT.
pub const EIT_PID: u16 = 0x0012;
/// PID of the TDT and TOT.
pub const TDT_PID: u16 = 0x0014;

/// Receives what conditional access needs. Every method has an empty default; `gammity-cas`
/// hangs `ca_pmt` handling (DVB-CI) on it. One hook per adapter task, made by a
/// [`CaHookFactory`]. The methods are called from the tasks of the adapter and must not
/// block.
pub trait CaHook: Send + Sync + 'static {
    /// The adapter config changed (also called once right after the hook was made).
    fn on_config(&self, adapter: &Arc<Adapter>) {
        let _ = adapter;
    }

    /// The union of the demand of the adapter's subscribers changed; `None`: no subscribers.
    fn on_demand(&self, demand: Option<&Demand>) {
        let _ = demand;
    }

    /// The adapter task stops for good: release every device.
    fn on_stop(&self) {}

    /// A new PMT version of program `pnr` (the raw section, CRC included).
    fn on_pmt(&self, pnr: u16, section: &[u8]) {
        let _ = (pnr, section);
    }

    /// A new CAT version (each raw section).
    fn on_cat(&self, sections: &[Arc<[u8]>]) {
        let _ = sections;
    }

    /// The adapter was (re)tuned: everything learned before is void.
    fn on_tune(&self) {}
}

/// The hook that does nothing (and the factory that makes it).
#[derive(Debug, Clone, Copy, Default)]
pub struct NoCaHook;

impl CaHook for NoCaHook {}

impl CaHookFactory for NoCaHook {
    fn hook(&self, _adapter: &Arc<Adapter>, _ctx: CaHookContext) -> Arc<dyn CaHook> {
        Arc::new(NoCaHook)
    }
}

/// Where a hook reports the state of the CI module of its adapter (it appears in
/// [`AdapterStatus::ci`](crate::AdapterStatus::ci)).
pub type CiStatusSink = Arc<dyn Fn(Option<CiStatus>) + Send + Sync>;

/// What a hook gets besides the config.
#[derive(Clone)]
pub struct CaHookContext {
    /// The backend, for the CA device.
    pub backend: Arc<dyn TunerBackend>,
    /// The CI status of the adapter.
    pub status: CiStatusSink,
    /// The length of one configured second.
    pub time_unit: Duration,
}

impl std::fmt::Debug for CaHookContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CaHookContext")
            .field("time_unit", &self.time_unit)
            .finish_non_exhaustive()
    }
}

/// Makes the [`CaHook`] of each adapter task.
pub trait CaHookFactory: Send + Sync + 'static {
    /// The hook of the task of `adapter`.
    fn hook(&self, adapter: &Arc<Adapter>, ctx: CaHookContext) -> Arc<dyn CaHook>;
}

/// A CA system and the PID of its ECMs (in a PMT) or EMMs (in the CAT).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CaPid {
    /// `CA_system_ID`.
    pub system_id: u16,
    /// The PID.
    pub pid: u16,
}

/// One elementary stream of a program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EsInfo {
    /// The PID.
    pub pid: u16,
    /// `stream_type`.
    pub stream_type: u8,
    /// What it carries.
    pub kind: StreamKind,
}

/// The PMT of a program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PmtInfo {
    /// `version_number`.
    pub version: u8,
    /// The PCR PID (`0x1FFF`: none).
    pub pcr_pid: u16,
    /// The elementary streams.
    pub streams: Vec<EsInfo>,
    /// The ECM PIDs of the CA descriptors (program and stream level).
    pub ecm: Vec<CaPid>,
    /// The raw section, CRC included.
    pub section: Arc<[u8]>,
}

impl PmtInfo {
    /// Every PID the program needs: PMT excluded, PCR (when real), streams and ECMs.
    pub fn pids(&self) -> impl Iterator<Item = u16> + '_ {
        std::iter::once(self.pcr_pid)
            .filter(|p| *p < 0x1FFF)
            .chain(self.streams.iter().map(|s| s.pid))
            .chain(self.ecm.iter().map(|c| c.pid))
    }
}

/// One service (program) of the transponder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceInfo {
    /// `program_number`.
    pub pnr: u16,
    /// The PMT PID from the PAT.
    pub pmt_pid: u16,
    /// The PMT, once it was seen.
    pub pmt: Option<PmtInfo>,
    /// The service name from the SDT.
    pub name: Option<String>,
    /// The provider name from the SDT.
    pub provider: Option<String>,
    /// `service_type` from the SDT.
    pub service_type: Option<u8>,
    /// `free_CA_mode` from the SDT.
    pub free_ca_mode: bool,
}

impl ServiceInfo {
    /// Whether the service is scrambled: `free_CA_mode` or CA descriptors in its PMT.
    #[must_use]
    pub fn scrambled(&self) -> bool {
        self.free_ca_mode || self.pmt.as_ref().is_some_and(|p| !p.ecm.is_empty())
    }

    /// The CA system ids of its PMT.
    #[must_use]
    pub fn ca_system_ids(&self) -> BTreeSet<u16> {
        self.pmt
            .iter()
            .flat_map(|p| p.ecm.iter().map(|c| c.system_id))
            .collect()
    }
}

/// The CAT.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatInfo {
    /// `version_number`.
    pub version: u8,
    /// The EMM PIDs of its CA descriptors.
    pub emm: Vec<CaPid>,
    /// The raw sections.
    pub sections: Vec<Arc<[u8]>>,
}

/// What is known about the tuned transponder.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AdapterServices {
    /// Counts tunes: a snapshot of an older tune is stale.
    pub generation: u64,
    /// `transport_stream_id` from the PAT.
    pub transport_stream_id: Option<u16>,
    /// `original_network_id` from the SDT actual.
    pub original_network_id: Option<u16>,
    /// The PAT version, once a complete PAT was seen.
    pub pat_version: Option<u8>,
    /// The SDT actual version, once complete.
    pub sdt_version: Option<u8>,
    /// The NIT PID announced in the PAT (program 0).
    pub network_pid: Option<u16>,
    /// The services of the PAT, by program number.
    pub services: BTreeMap<u16, ServiceInfo>,
    /// The CAT, if the transponder has one.
    pub cat: Option<CatInfo>,
    /// The NIT actual, once complete.
    pub nit: Option<Arc<Nit>>,
    /// The NIT other of every other network, by `network_id`, once complete (at most
    /// [`MAX_OTHER_NETWORKS`]).
    pub nit_other: BTreeMap<u16, Arc<Nit>>,
}

impl AdapterServices {
    /// The PMT PIDs of the PAT.
    #[must_use]
    pub fn pmt_pids(&self) -> BTreeSet<u16> {
        self.services.values().map(|s| s.pmt_pid).collect()
    }

    /// Whether every service of the PAT has its PMT.
    #[must_use]
    pub fn all_pmts_known(&self) -> bool {
        self.pat_version.is_some() && self.services.values().all(|s| s.pmt.is_some())
    }
}

/// A table that may span several sections.
trait Table: Sized {
    /// Identity and version: sections with the same key belong together.
    fn key(&self) -> (u32, u8);
    fn number(&self) -> u8;
    fn last(&self) -> u8;
    fn current(&self) -> bool;
    fn merge(sections: &[Self]) -> Result<Self, PsiError>;
}

impl Table for Pat {
    fn key(&self) -> (u32, u8) {
        (u32::from(self.transport_stream_id), self.version)
    }
    fn number(&self) -> u8 {
        self.section_number
    }
    fn last(&self) -> u8 {
        self.last_section_number
    }
    fn current(&self) -> bool {
        self.current_next
    }
    fn merge(sections: &[Self]) -> Result<Self, PsiError> {
        Pat::merge(sections)
    }
}

impl Table for Cat {
    fn key(&self) -> (u32, u8) {
        (0, self.version)
    }
    fn number(&self) -> u8 {
        self.section_number
    }
    fn last(&self) -> u8 {
        self.last_section_number
    }
    fn current(&self) -> bool {
        self.current_next
    }
    fn merge(sections: &[Self]) -> Result<Self, PsiError> {
        Cat::merge(sections)
    }
}

impl Table for Sdt {
    fn key(&self) -> (u32, u8) {
        (
            (u32::from(self.original_network_id) << 16) | u32::from(self.transport_stream_id),
            self.version,
        )
    }
    fn number(&self) -> u8 {
        self.section_number
    }
    fn last(&self) -> u8 {
        self.last_section_number
    }
    fn current(&self) -> bool {
        self.current_next
    }
    fn merge(sections: &[Self]) -> Result<Self, PsiError> {
        Sdt::merge(sections)
    }
}

impl Table for Nit {
    fn key(&self) -> (u32, u8) {
        (u32::from(self.network_id), self.version)
    }
    fn number(&self) -> u8 {
        self.section_number
    }
    fn last(&self) -> u8 {
        self.last_section_number
    }
    fn current(&self) -> bool {
        self.current_next
    }
    fn merge(sections: &[Self]) -> Result<Self, PsiError> {
        Nit::merge(sections)
    }
}

/// Collects the sections of one table version.
#[derive(Debug)]
struct Collector<T> {
    key: Option<(u32, u8)>,
    slots: Vec<Option<(T, Arc<[u8]>)>>,
    /// The version that was completed last: repetitions of it are skipped.
    done: Option<(u32, u8)>,
}

impl<T> Default for Collector<T> {
    fn default() -> Self {
        Self {
            key: None,
            slots: Vec::new(),
            done: None,
        }
    }
}

impl<T: Table> Collector<T> {
    /// Adds a parsed section; returns the merged table and its raw sections once complete.
    fn push(&mut self, table: T, raw: &[u8]) -> Option<(T, Vec<Arc<[u8]>>)> {
        if !table.current() {
            return None;
        }
        let key = table.key();
        if self.done == Some(key) {
            return None;
        }
        let count = usize::from(table.last()) + 1;
        if self.key != Some(key) || self.slots.len() != count {
            self.key = Some(key);
            self.slots = std::iter::repeat_with(|| None).take(count).collect();
        }
        let slot = self.slots.get_mut(usize::from(table.number()))?;
        *slot = Some((table, Arc::from(raw)));
        if self.slots.iter().any(Option::is_none) {
            return None;
        }
        let (tables, raws): (Vec<T>, Vec<Arc<[u8]>>) = std::mem::take(&mut self.slots)
            .into_iter()
            .flatten()
            .unzip();
        self.key = None;
        self.done = Some(key);
        T::merge(&tables).ok().map(|t| (t, raws))
    }
}

/// The SDT side of a service.
#[derive(Debug, Clone, Default)]
struct SdtEntry {
    name: Option<String>,
    provider: Option<String>,
    service_type: Option<u8>,
    free_ca_mode: bool,
}

fn ca_pids(descriptors: &[Descriptor]) -> impl Iterator<Item = CaPid> + '_ {
    descriptors.iter().filter_map(|d| match d.known() {
        Ok(Some(KnownDescriptor::Ca(ca))) => Some(CaPid {
            system_id: ca.ca_system_id,
            pid: ca.ca_pid,
        }),
        _ => None,
    })
}

/// See the [module documentation](self).
pub struct SiMonitor {
    hook: Arc<dyn CaHook>,
    generation: u64,
    assemblers: HashMap<u16, SectionAssembler>,
    pat: Collector<Pat>,
    cat: Collector<Cat>,
    sdt: Collector<Sdt>,
    nit: Collector<Nit>,
    nit_other: HashMap<u16, Collector<Nit>>,
    /// PMT PID -> the programs whose PMT it carries.
    pmt_pids: BTreeMap<u16, BTreeSet<u16>>,
    sdt_entries: BTreeMap<u16, SdtEntry>,
    services: AdapterServices,
    /// Sections completed by the packet being handled (reused buffer).
    pending: Vec<(u16, Vec<u8>)>,
    changed: bool,
    pids_changed: bool,
}

impl std::fmt::Debug for SiMonitor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SiMonitor")
            .field("generation", &self.generation)
            .field("services", &self.services.services.len())
            .finish_non_exhaustive()
    }
}

impl SiMonitor {
    /// A monitor that reports to `hook`.
    #[must_use]
    pub fn new(hook: Arc<dyn CaHook>) -> Self {
        let mut monitor = Self {
            hook,
            generation: 0,
            assemblers: HashMap::new(),
            pat: Collector::default(),
            cat: Collector::default(),
            sdt: Collector::default(),
            nit: Collector::default(),
            nit_other: HashMap::new(),
            pmt_pids: BTreeMap::new(),
            sdt_entries: BTreeMap::new(),
            services: AdapterServices::default(),
            pending: Vec::new(),
            changed: true,
            pids_changed: true,
        };
        monitor.reset_assemblers();
        monitor
    }

    fn reset_assemblers(&mut self) {
        self.assemblers.clear();
        for pid in [PAT_PID, CAT_PID, NIT_PID, SDT_PID] {
            self.assemblers.insert(pid, SectionAssembler::new());
        }
    }

    /// Forgets everything: the adapter tuned (generation `generation`).
    pub fn reset(&mut self, generation: u64) {
        self.generation = generation;
        self.reset_assemblers();
        self.pat = Collector::default();
        self.cat = Collector::default();
        self.sdt = Collector::default();
        self.nit = Collector::default();
        self.nit_other.clear();
        self.pmt_pids.clear();
        self.sdt_entries.clear();
        self.services = AdapterServices {
            generation,
            ..AdapterServices::default()
        };
        self.changed = true;
        self.pids_changed = true;
        self.hook.on_tune();
    }

    /// The PIDs whose packets the monitor needs.
    #[must_use]
    pub fn pids(&self) -> BTreeSet<u16> {
        self.assemblers.keys().copied().collect()
    }

    /// Whether [`Self::pids`] changed since the last call.
    pub fn take_pids_changed(&mut self) -> bool {
        std::mem::take(&mut self.pids_changed)
    }

    /// The current snapshot.
    #[must_use]
    pub fn services(&self) -> &AdapterServices {
        &self.services
    }

    /// A new snapshot if anything changed since the last call.
    pub fn take_update(&mut self) -> Option<Arc<AdapterServices>> {
        std::mem::take(&mut self.changed).then(|| Arc::new(self.services.clone()))
    }

    /// Feeds every packet of an aligned run of packets.
    pub fn push_chunk(&mut self, data: &[u8]) {
        for packet in data.as_chunks::<188>().0 {
            self.push_packet(packet);
        }
    }

    /// Feeds one packet; packets of other PIDs are ignored.
    pub fn push_packet(&mut self, packet: &[u8]) {
        let Some(packet) = TsPacket::from_slice(packet) else {
            return;
        };
        let pid = packet.pid();
        let Some(assembler) = self.assemblers.get_mut(&pid) else {
            return;
        };
        let mut pending = std::mem::take(&mut self.pending);
        assembler.push(&packet, |section| pending.push((pid, section.to_vec())));
        for (pid, section) in pending.drain(..) {
            self.section(pid, &section);
        }
        self.pending = pending;
    }

    fn section(&mut self, pid: u16, section: &[u8]) {
        let Some(&table_id) = section.first() else {
            return;
        };
        match (pid, table_id) {
            (PAT_PID, TABLE_ID_PAT) => {
                if let Some((pat, _)) = Pat::parse(section)
                    .ok()
                    .and_then(|t| self.pat.push(t, section))
                {
                    self.apply_pat(&pat);
                }
            }
            (CAT_PID, TABLE_ID_CAT) => {
                if let Some((cat, raws)) = Cat::parse(section)
                    .ok()
                    .and_then(|t| self.cat.push(t, section))
                {
                    let emm = ca_pids(&cat.descriptors).collect();
                    self.hook.on_cat(&raws);
                    self.services.cat = Some(CatInfo {
                        version: cat.version,
                        emm,
                        sections: raws,
                    });
                    self.changed = true;
                }
            }
            (NIT_PID, TABLE_ID_NIT_ACTUAL) => {
                if let Some((nit, _)) = Nit::parse(section)
                    .ok()
                    .and_then(|t| self.nit.push(t, section))
                {
                    self.services.nit = Some(Arc::new(nit));
                    self.changed = true;
                }
            }
            (NIT_PID, TABLE_ID_NIT_OTHER) => {
                let Ok(nit) = Nit::parse(section) else {
                    return;
                };
                let network = nit.network_id;
                if !self.nit_other.contains_key(&network)
                    && self.nit_other.len() >= MAX_OTHER_NETWORKS
                {
                    return;
                }
                if let Some((nit, _)) = self
                    .nit_other
                    .entry(network)
                    .or_default()
                    .push(nit, section)
                {
                    self.services.nit_other.insert(network, Arc::new(nit));
                    self.changed = true;
                }
            }
            (SDT_PID, TABLE_ID_SDT_ACTUAL) => {
                if let Some((sdt, _)) = Sdt::parse(section)
                    .ok()
                    .and_then(|t| self.sdt.push(t, section))
                {
                    self.apply_sdt(&sdt);
                }
            }
            (_, TABLE_ID_PMT) if self.pmt_pids.contains_key(&pid) => self.pmt(pid, section),
            _ => {}
        }
    }

    fn apply_pat(&mut self, pat: &Pat) {
        self.services.transport_stream_id = Some(pat.transport_stream_id);
        self.services.pat_version = Some(pat.version);
        self.services.network_pid = pat.network_pid();
        let mut pmt_pids: BTreeMap<u16, BTreeSet<u16>> = BTreeMap::new();
        let mut services = BTreeMap::new();
        for entry in pat.programs().take(MAX_SERVICES) {
            pmt_pids
                .entry(entry.pid)
                .or_default()
                .insert(entry.program_number);
            let old = self
                .services
                .services
                .remove(&entry.program_number)
                .filter(|s| s.pmt_pid == entry.pid);
            let mut info = old.unwrap_or(ServiceInfo {
                pnr: entry.program_number,
                pmt_pid: entry.pid,
                pmt: None,
                name: None,
                provider: None,
                service_type: None,
                free_ca_mode: false,
            });
            if let Some(sdt) = self.sdt_entries.get(&entry.program_number) {
                apply_sdt_entry(&mut info, sdt);
            }
            services.insert(entry.program_number, info);
        }
        self.services.services = services;
        // Assemblers follow the PMT PIDs; the fixed SI PIDs stay.
        let fixed = [PAT_PID, CAT_PID, NIT_PID, SDT_PID];
        self.assemblers
            .retain(|pid, _| fixed.contains(pid) || pmt_pids.contains_key(pid));
        for pid in pmt_pids.keys() {
            if !self.assemblers.contains_key(pid) {
                self.assemblers.insert(*pid, SectionAssembler::new());
                self.pids_changed = true;
            }
        }
        if self.pmt_pids.keys().ne(pmt_pids.keys()) {
            self.pids_changed = true;
        }
        self.pmt_pids = pmt_pids;
        self.changed = true;
    }

    fn apply_sdt(&mut self, sdt: &Sdt) {
        self.services.original_network_id = Some(sdt.original_network_id);
        self.services.sdt_version = Some(sdt.version);
        self.sdt_entries = sdt
            .services
            .iter()
            .take(MAX_SERVICES)
            .map(|s| {
                let descriptor = s.service_descriptor();
                (
                    s.service_id,
                    SdtEntry {
                        name: s.name(),
                        provider: s.provider(),
                        service_type: descriptor.map(|d| d.service_type),
                        free_ca_mode: s.free_ca_mode,
                    },
                )
            })
            .collect();
        for (pnr, info) in &mut self.services.services {
            match self.sdt_entries.get(pnr) {
                Some(entry) => apply_sdt_entry(info, entry),
                None => apply_sdt_entry(info, &SdtEntry::default()),
            }
        }
        self.changed = true;
    }

    fn pmt(&mut self, pid: u16, section: &[u8]) {
        let Ok(pmt) = Pmt::parse(section) else {
            return;
        };
        if !pmt.current_next
            || !self
                .pmt_pids
                .get(&pid)
                .is_some_and(|p| p.contains(&pmt.program_number))
        {
            return;
        }
        let Some(info) = self.services.services.get_mut(&pmt.program_number) else {
            return;
        };
        if info
            .pmt
            .as_ref()
            .is_some_and(|old| old.version == pmt.version && *old.section == *section)
        {
            return;
        }
        let ecm = ca_pids(&pmt.program_descriptors)
            .chain(pmt.streams.iter().flat_map(|s| ca_pids(&s.descriptors)))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        info.pmt = Some(PmtInfo {
            version: pmt.version,
            pcr_pid: pmt.pcr_pid,
            streams: pmt
                .streams
                .iter()
                .map(|s| EsInfo {
                    pid: s.pid,
                    stream_type: s.stream_type,
                    kind: s.kind(),
                })
                .collect(),
            ecm,
            section: Arc::from(section),
        });
        self.hook.on_pmt(pmt.program_number, section);
        self.changed = true;
    }
}

fn apply_sdt_entry(info: &mut ServiceInfo, entry: &SdtEntry) {
    info.name.clone_from(&entry.name);
    info.provider.clone_from(&entry.provider);
    info.service_type = entry.service_type;
    info.free_ca_mode = entry.free_ca_mode;
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::testing::{MptsSpec, ProgramSpec, build_mpts};

    #[derive(Default)]
    struct Recorder {
        calls: Mutex<Vec<String>>,
    }

    impl CaHook for Recorder {
        fn on_pmt(&self, pnr: u16, section: &[u8]) {
            self.calls
                .lock()
                .unwrap()
                .push(format!("pmt {pnr} v{}", (section[5] >> 1) & 0x1F));
        }
        fn on_cat(&self, sections: &[Arc<[u8]>]) {
            self.calls
                .lock()
                .unwrap()
                .push(format!("cat {}", sections.len()));
        }
        fn on_tune(&self) {
            self.calls.lock().unwrap().push("tune".to_owned());
        }
    }

    fn spec() -> MptsSpec {
        let mut a = ProgramSpec::new(101, 0x100, &[(0x1B, 0x101), (0x0F, 0x102)]);
        a.name = "One".to_owned();
        a.ecm = vec![(0x0B00, 0x150)];
        let b = ProgramSpec::new(102, 0x200, &[(0x02, 0x201)]);
        let mut spec = MptsSpec::new(vec![a, b]);
        spec.emm = vec![(0x0B00, 0x1F0)];
        spec
    }

    #[test]
    fn a_transponder_is_learned_from_its_tables() {
        let hook = Arc::new(Recorder::default());
        let mut m = SiMonitor::new(hook.clone());
        m.reset(1);
        let ts = build_mpts(&spec());
        m.push_chunk(&ts);
        let s = m.take_update().unwrap();
        assert_eq!(s.generation, 1);
        assert_eq!(s.transport_stream_id, Some(1));
        assert_eq!(s.original_network_id, Some(1));
        assert!(s.all_pmts_known());
        assert_eq!(s.pmt_pids(), BTreeSet::from([0x100, 0x200]));
        let one = &s.services[&101];
        assert_eq!(one.name.as_deref(), Some("One"));
        assert_eq!(one.service_type, Some(0x01));
        let pmt = one.pmt.as_ref().unwrap();
        assert_eq!(pmt.pcr_pid, 0x101);
        assert_eq!(
            pmt.streams.iter().map(|e| e.pid).collect::<Vec<_>>(),
            [0x101, 0x102]
        );
        assert_eq!(pmt.streams[0].kind, StreamKind::Video);
        assert_eq!(
            pmt.ecm,
            [CaPid {
                system_id: 0x0B00,
                pid: 0x150
            }]
        );
        assert!(one.scrambled());
        assert!(!s.services[&102].scrambled());
        assert_eq!(
            s.cat.as_ref().unwrap().emm,
            [CaPid {
                system_id: 0x0B00,
                pid: 0x1F0
            }]
        );
        assert!(m.pids().contains(&0x100) && m.pids().contains(&0x200));
        // Repetitions change nothing and do not reach the hook again.
        m.push_chunk(&ts);
        assert!(m.take_update().is_none());
        let calls = hook.calls.lock().unwrap().clone();
        assert_eq!(calls[0], "tune");
        assert!(calls.contains(&"pmt 101 v0".to_owned()));
        assert!(calls.contains(&"pmt 102 v0".to_owned()));
        assert_eq!(calls.iter().filter(|c| c.starts_with("cat")).count(), 1);
    }

    #[test]
    fn a_new_pmt_version_replaces_the_old_one() {
        let mut m = SiMonitor::new(Arc::new(NoCaHook));
        let mut spec = spec();
        m.push_chunk(&build_mpts(&spec));
        m.take_update();
        spec.programs[1].version = 1;
        spec.programs[1].streams.push((0x04, 0x202));
        let mut ts = build_mpts(&spec);
        // A second build starts its counters at 0 again: shift them so they are no duplicates.
        for p in ts.as_chunks_mut::<188>().0 {
            p[3] = (p[3] & 0xF0) | ((p[3] + 8) & 0x0F);
        }
        m.push_chunk(&ts);
        let s = m.take_update().unwrap();
        let pmt = s.services[&102].pmt.as_ref().unwrap();
        assert_eq!(pmt.version, 1);
        assert_eq!(pmt.pids().collect::<Vec<_>>(), [0x201, 0x201, 0x202]);
    }

    #[test]
    fn a_reset_forgets_the_transponder() {
        let mut m = SiMonitor::new(Arc::new(NoCaHook));
        m.push_chunk(&build_mpts(&spec()));
        assert!(!m.services().services.is_empty());
        m.take_pids_changed();
        m.reset(7);
        assert!(m.take_pids_changed());
        let s = m.take_update().unwrap();
        assert_eq!(s.generation, 7);
        assert!(s.services.is_empty());
        assert_eq!(m.pids(), BTreeSet::from([0x00, 0x01, 0x10, 0x11]));
    }

    #[test]
    fn garbage_is_ignored() {
        let mut m = SiMonitor::new(Arc::new(NoCaHook));
        m.take_update();
        // Packets on PID 0 with random payload, and short buffers.
        let mut packet = [0xA5u8; 188];
        packet[0] = 0x47;
        packet[1] = 0x40;
        packet[2] = 0x00;
        packet[3] = 0x10;
        for cc in 0..32u8 {
            packet[3] = 0x10 | (cc & 0x0F);
            m.push_packet(&packet);
        }
        m.push_packet(&[0x47, 0x00]);
        assert!(m.take_update().is_none());
    }

    #[test]
    fn the_service_count_is_capped() {
        let programs: Vec<ProgramSpec> = (1..=1100u16)
            .map(|pnr| ProgramSpec::new(pnr, 0x100 + pnr, &[]))
            .collect();
        let mut spec = MptsSpec::new(programs);
        spec.with_pmts = false;
        spec.with_sdt = false;
        let mut m = SiMonitor::new(Arc::new(NoCaHook));
        m.push_chunk(&build_mpts(&spec));
        assert_eq!(m.services().services.len(), MAX_SERVICES);
    }
}
