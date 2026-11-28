//! [`CiHost`]: the host side of EN 50221 for one CI slot, as a sans-IO state machine on a
//! caller-supplied clock.
//!
//! The caller feeds it the slot state ([`CiHost::slot`]), every TPDU the module sends
//! ([`CiHost::received`]) and device errors, and executes what [`CiHost::poll`] returns
//! (reset the slot, send a TPDU). Configuration (wanted programs, PMTs, retunes) comes in
//! through setters at any time.
//!
//! - **Slot**: a module that appears is waited for until it is ready, a transport connection
//!   is created (connection id 1); a module that goes away or stops being ready ends all
//!   sessions. A transport timeout (no response within [`RESPONSE_TIMEOUT`]) or no transport
//!   connection within [`CONNECT_TIMEOUT`] resets the slot. After a reset the slot must be
//!   ready again within [`READY_TIMEOUT`], else it is reset again.
//! - **Transport**: one command at a time; queued SPDUs are sent as `T_data_last`, an empty
//!   `T_data_last` polls every [`POLL_INTERVAL`], and `SB` with "data available" is followed
//!   by `T_RCV`. `T_data_more` fragments are joined.
//! - **Sessions**: the module opens them; the host offers resource manager, application
//!   information, conditional access support, date-time and MMI (others get "does not
//!   exist"). On open the host asks for the profile, the application info and the CA info.
//! - **Date-time**: answered at once and then every `response_interval` seconds.
//! - **MMI**: `display_control` is acknowledged; every menu, list, enquiry or text is logged
//!   and closed (`close_mmi`), so a module never waits for a person.
//! - **`ca_pmt`**: once the CA info is in and `ca_delay` has passed since the module became
//!   ready, the wanted programs (lowest program numbers first, at most `max_services`; the
//!   rest is `ci_limit`) are sent as one list (`only`, or `first`..`more`..`last`) with
//!   `ok_descrambling`. A full list is sent after the CA session opens, after a retune and
//!   when a program leaves the list; it waits (at most [`LIST_SETTLE`]) until every listed
//!   program's PMT is known. Afterwards a new program is sent as `add`, a new PMT version as
//!   `update`.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::Arc,
    time::{Duration, Instant},
};

use gammity_dvb::{CaSlotInfo, CiProgram, CiProgramState, CiState, CiStatus};

use super::codec::{
    self, A_APP_INFO, A_APP_INFO_ENQ, A_CA_INFO, A_CA_INFO_ENQ, A_CA_PMT, A_CA_PMT_REPLY,
    A_CLOSE_MMI, A_DATE_TIME, A_DATE_TIME_ENQ, A_DISPLAY_CONTROL, A_DISPLAY_REPLY, A_ENQ,
    A_LIST_LAST, A_LIST_MORE, A_MENU_LAST, A_MENU_MORE, A_PROFILE, A_PROFILE_CHANGE, A_PROFILE_ENQ,
    A_TEXT_LAST, A_TEXT_MORE, CMD_NOT_SELECTED, CMD_OK_DESCRAMBLING, HOST_RESOURCES,
    ListManagement, RES_APPLICATION_INFO, RES_CA_SUPPORT, RES_DATE_TIME, RES_MMI,
    RES_RESOURCE_MANAGER, SB_DATA_AVAILABLE, SS_NOT_EXIST, SS_OK, Spdu, T_CREATE_TC, T_CTC_REPLY,
    T_DATA_LAST, T_DATA_MORE, T_DELETE_TC, T_DTC_REPLY, T_RCV, T_SB,
};

/// The transport connection the host uses.
pub const TCID: u8 = 1;
/// How often an idle connection is polled.
pub const POLL_INTERVAL: Duration = Duration::from_millis(100);
/// How long the module may take to answer one command.
pub const RESPONSE_TIMEOUT: Duration = Duration::from_secs(3);
/// How long a ready module may take to open the transport connection.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a reset slot may take to become ready.
pub const READY_TIMEOUT: Duration = Duration::from_secs(10);
/// How long after a reset the ready flag is not trusted yet (it may still be the old one).
pub const RESET_SETTLE: Duration = Duration::from_millis(300);
/// How long a full `ca_pmt` list waits for missing PMTs.
pub const LIST_SETTLE: Duration = Duration::from_secs(2);
/// Largest `T_data_more` reassembly.
const MAX_SPDU: usize = 64 * 1024;

/// What the host wants done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostAction {
    /// Reset the slot (`CA_RESET`).
    Reset,
    /// Send this TPDU on connection [`TCID`].
    Send(Vec<u8>),
}

/// Settings of the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostConfig {
    /// Wait after module detection before the first `ca_pmt`.
    pub ca_delay: Duration,
    /// Most programs in the module.
    pub max_services: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Nothing known yet: the first slot reading decides.
    Start,
    /// No module.
    Empty,
    /// Reset issued at `since`: waiting for ready.
    Resetting { since: Instant },
    /// Present, not ready (inserted, or the module reset itself) since `since`.
    WaitReady { since: Instant },
    /// `Create_T_C` sent at `since`.
    Connecting { since: Instant },
    /// Transport connection open.
    Connected,
    /// The device failed; nothing until the caller recovers it.
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Resource {
    Manager,
    AppInfo,
    CaSupport,
    DateTime,
    Mmi,
}

impl Resource {
    fn of(id: u32) -> Option<(Self, u32)> {
        let class_type = codec::resource_class_type(id);
        let version = codec::resource_version(id);
        let ours = HOST_RESOURCES
            .iter()
            .find(|r| codec::resource_class_type(**r) == class_type)?;
        let max = if *ours == RES_APPLICATION_INFO { 3 } else { 1 };
        if version == 0 || version > max {
            return None;
        }
        let r = match *ours {
            RES_RESOURCE_MANAGER => Self::Manager,
            RES_APPLICATION_INFO => Self::AppInfo,
            RES_CA_SUPPORT => Self::CaSupport,
            RES_DATE_TIME => Self::DateTime,
            RES_MMI => Self::Mmi,
            _ => return None,
        };
        Some((r, id))
    }
}

/// See the [module documentation](self).
#[derive(Debug)]
pub struct CiHost {
    config: HostConfig,
    phase: Phase,
    // transport
    awaiting: Option<Instant>,
    receive_next: bool,
    last_command: Option<Instant>,
    fragments: Vec<u8>,
    out: VecDeque<Vec<u8>>,
    // sessions
    sessions: BTreeMap<u16, Resource>,
    next_session: u16,
    ca_session: Option<u16>,
    mmi_session: Option<u16>,
    date_time: Option<(u16, Duration, Instant)>,
    profile_changed: bool,
    // module
    ready_at: Option<Instant>,
    ca_info: bool,
    status: CiStatus,
    // programs
    wanted: BTreeSet<u16>,
    pmts: BTreeMap<u16, Arc<[u8]>>,
    sent: BTreeMap<u16, u8>,
    full_since: Option<Instant>,
    clock_unix: fn() -> u64,
    // actions
    out_reset: bool,
    pending: VecDeque<Vec<u8>>,
}

fn system_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn pmt_version(section: &[u8]) -> Option<u8> {
    section.get(5).map(|b| (b >> 1) & 0x1F)
}

impl CiHost {
    /// A host with nothing known about the slot yet.
    #[must_use]
    pub fn new(config: HostConfig) -> Self {
        Self {
            config,
            phase: Phase::Start,
            awaiting: None,
            receive_next: false,
            last_command: None,
            fragments: Vec::new(),
            out: VecDeque::new(),
            sessions: BTreeMap::new(),
            next_session: 1,
            ca_session: None,
            mmi_session: None,
            date_time: None,
            profile_changed: false,
            ready_at: None,
            ca_info: false,
            status: CiStatus::default(),
            wanted: BTreeSet::new(),
            pmts: BTreeMap::new(),
            sent: BTreeMap::new(),
            full_since: None,
            clock_unix: system_unix,
            out_reset: false,
            pending: VecDeque::new(),
        }
    }

    /// Uses `f` as the wall clock of `date_time` answers (tests).
    #[must_use]
    pub fn with_wall_clock(mut self, f: fn() -> u64) -> Self {
        self.clock_unix = f;
        self
    }

    /// New settings (apply at once).
    pub fn set_config(&mut self, config: HostConfig) {
        if config.max_services != self.config.max_services {
            self.full_since.get_or_insert(Instant::now());
        }
        self.config = config;
    }

    /// The programs the streams want descrambled.
    pub fn set_wanted(&mut self, wanted: BTreeSet<u16>, now: Instant) {
        if wanted == self.wanted {
            return;
        }
        self.wanted = wanted;
        let selected = self.selected();
        if self.sent.keys().any(|p| !selected.contains(p)) {
            // A program leaves the module: send the list again without it.
            self.full_since.get_or_insert(now);
        }
    }

    /// A PMT (raw section) of program `pnr`.
    pub fn set_pmt(&mut self, pnr: u16, section: Arc<[u8]>) {
        self.pmts.insert(pnr, section);
    }

    /// The adapter tuned again: every PMT is void and the next list is a new one.
    pub fn retune(&mut self, now: Instant) {
        self.pmts.clear();
        self.sent.clear();
        self.full_since = Some(now);
    }

    /// The device failed (`reason` for the status); the caller reopens it.
    pub fn device_error(&mut self, reason: String) {
        self.lost();
        self.phase = Phase::Failed;
        self.status.state = CiState::Error;
        self.status.error = Some(reason);
    }

    /// The device works again (reopened): start over.
    pub fn device_ok(&mut self) {
        if self.phase == Phase::Failed {
            self.phase = Phase::Start;
            self.status.error = None;
        }
    }

    /// The current status.
    #[must_use]
    pub fn status(&self) -> CiStatus {
        let mut status = self.status.clone();
        status.state = match self.phase {
            Phase::Start | Phase::Empty => CiState::NoModule,
            Phase::Resetting { .. } | Phase::WaitReady { .. } => CiState::Resetting,
            Phase::Connecting { .. } => CiState::Initialising,
            Phase::Connected if self.ca_info => CiState::Ready,
            Phase::Connected => CiState::Initialising,
            Phase::Failed => CiState::Error,
        };
        let limit = self.config.max_services.unwrap_or(usize::MAX);
        status.programs = self
            .wanted
            .iter()
            .enumerate()
            .map(|(i, pnr)| CiProgram {
                pnr: *pnr,
                state: if i >= limit {
                    CiProgramState::Limit
                } else if self.sent.contains_key(pnr) && status.state == CiState::Ready {
                    CiProgramState::Descrambling
                } else {
                    CiProgramState::Waiting
                },
            })
            .collect();
        status
    }

    /// A reading of the slot state.
    pub fn slot(&mut self, now: Instant, info: CaSlotInfo) {
        if !info.link_layer && info.present {
            if self.phase != Phase::Failed {
                self.device_error(
                    "the CA device has no link-layer CI slot (high-level CI is not supported)"
                        .to_owned(),
                );
            }
            return;
        }
        match self.phase {
            Phase::Failed => {}
            _ if !info.present => {
                if !matches!(self.phase, Phase::Empty | Phase::Start) {
                    tracing::info!("CI module removed");
                    self.lost();
                }
                self.phase = Phase::Empty;
            }
            Phase::Start => {
                // Start from a defined state: reset whatever is in the slot.
                self.phase = Phase::Resetting { since: now };
                self.out_reset = true;
            }
            Phase::Empty => {
                tracing::info!("CI module inserted");
                self.phase = Phase::WaitReady { since: now };
            }
            Phase::Resetting { since } | Phase::WaitReady { since } => {
                let settled = !matches!(self.phase, Phase::Resetting { .. })
                    || now.duration_since(since) >= RESET_SETTLE;
                if info.ready && settled {
                    self.ready_at = Some(now);
                    self.send_now(codec::command_tpdu(T_CREATE_TC, TCID, &[]), now);
                    self.phase = Phase::Connecting { since: now };
                }
            }
            Phase::Connecting { .. } | Phase::Connected => {
                if !info.ready {
                    tracing::warn!("the CI module reset itself");
                    self.lost();
                    self.status.resets += 1;
                    self.phase = Phase::WaitReady { since: now };
                }
            }
        }
    }

    /// Ends everything learned from the module.
    fn lost(&mut self) {
        self.awaiting = None;
        self.receive_next = false;
        self.fragments.clear();
        self.out.clear();
        self.sessions.clear();
        self.ca_session = None;
        self.mmi_session = None;
        self.date_time = None;
        self.profile_changed = false;
        self.ready_at = None;
        self.ca_info = false;
        self.sent.clear();
        self.full_since = None;
        self.pending.clear();
    }

    fn reset(&mut self, now: Instant, why: &str) {
        tracing::warn!("resetting the CI slot: {why}");
        self.lost();
        self.status.resets += 1;
        self.phase = Phase::Resetting { since: now };
        self.out_reset = true;
    }

    fn send_now(&mut self, tpdu: Vec<u8>, now: Instant) {
        self.pending.push_back(tpdu);
        self.awaiting = Some(now);
        self.last_command = Some(now);
    }

    /// One response from the module.
    pub fn received(&mut self, now: Instant, tpdu: &[u8]) {
        let objects = codec::parse_tpdus(tpdu);
        let mut complete = false;
        for t in objects {
            match t.tag {
                T_SB => {
                    complete = true;
                    self.receive_next = t.data.first().is_some_and(|v| v & SB_DATA_AVAILABLE != 0);
                }
                T_CTC_REPLY => {
                    if matches!(self.phase, Phase::Connecting { .. }) {
                        tracing::debug!("CI transport connection open");
                        self.phase = Phase::Connected;
                    }
                    complete = true;
                }
                T_DATA_MORE | T_DATA_LAST => {
                    if self.fragments.len() + t.data.len() <= MAX_SPDU {
                        self.fragments.extend_from_slice(&t.data);
                    }
                    if t.tag == T_DATA_LAST && !self.fragments.is_empty() {
                        let spdu = std::mem::take(&mut self.fragments);
                        self.spdu(now, &spdu);
                    }
                }
                T_DELETE_TC => {
                    // The module closes the connection: confirm and open a new one.
                    self.lost();
                    self.pending
                        .push_back(codec::command_tpdu(T_DTC_REPLY, TCID, &[]));
                    self.phase = Phase::WaitReady { since: now };
                    complete = true;
                }
                _ => {}
            }
        }
        if complete {
            self.awaiting = None;
        }
    }

    fn reply(&mut self, session: u16, apdu: &[u8]) {
        self.out.push_back(codec::session_apdu(session, apdu));
    }

    fn spdu(&mut self, now: Instant, data: &[u8]) {
        match codec::parse_spdu(data) {
            Some(Spdu::OpenRequest(resource)) => match Resource::of(resource) {
                Some((r, id)) => {
                    let session = self.next_session;
                    self.next_session = self.next_session.wrapping_add(1).max(1);
                    self.sessions.insert(session, r);
                    self.out.push_back(codec::open_response(SS_OK, id, session));
                    match r {
                        Resource::Manager => {
                            self.reply(session, &codec::apdu(A_PROFILE_ENQ, &[]));
                        }
                        Resource::AppInfo => {
                            self.reply(session, &codec::apdu(A_APP_INFO_ENQ, &[]));
                        }
                        Resource::CaSupport => {
                            self.ca_session = Some(session);
                            self.reply(session, &codec::apdu(A_CA_INFO_ENQ, &[]));
                        }
                        Resource::Mmi => self.mmi_session = Some(session),
                        Resource::DateTime => {}
                    }
                }
                None => {
                    tracing::debug!(resource = format!("{resource:08x}"), "CI resource refused");
                    self.out
                        .push_back(codec::open_response(SS_NOT_EXIST, resource, 0));
                }
            },
            Some(Spdu::CloseRequest(session)) => {
                self.close_session(session);
                self.out.push_back(codec::close_response(SS_OK, session));
            }
            Some(Spdu::CloseResponse(session)) => self.close_session(session),
            Some(Spdu::Apdu(session, apdus)) => {
                let Some(resource) = self.sessions.get(&session).copied() else {
                    return;
                };
                for (tag, body) in codec::parse_apdus(&apdus) {
                    self.apdu(now, session, resource, tag, &body);
                }
            }
            Some(Spdu::Other(_)) | None => {}
        }
    }

    fn close_session(&mut self, session: u16) {
        match self.sessions.remove(&session) {
            Some(Resource::CaSupport) => {
                self.ca_session = None;
                self.ca_info = false;
                self.sent.clear();
            }
            Some(Resource::Mmi) => self.mmi_session = None,
            Some(Resource::DateTime) => self.date_time = None,
            _ => {}
        }
    }

    fn apdu(&mut self, now: Instant, session: u16, resource: Resource, tag: u32, body: &[u8]) {
        match (resource, tag) {
            (Resource::Manager, A_PROFILE_ENQ) => {
                self.reply(session, &codec::profile(&HOST_RESOURCES));
            }
            (Resource::Manager, A_PROFILE) => {
                if !self.profile_changed {
                    self.profile_changed = true;
                    self.reply(session, &codec::apdu(A_PROFILE_CHANGE, &[]));
                }
            }
            (Resource::AppInfo, A_APP_INFO) => {
                if let Some(info) = codec::parse_app_info(body) {
                    tracing::info!(module = %info.name, "CI module identified");
                    self.status.module = Some(info.name);
                    self.status.manufacturer = Some((info.manufacturer, info.code));
                }
            }
            (Resource::CaSupport, A_CA_INFO) => {
                self.status.caids = codec::parse_ca_info(body);
                self.ca_info = true;
                self.sent.clear();
                self.full_since = Some(now);
            }
            (Resource::CaSupport, A_CA_PMT_REPLY) => {}
            (Resource::DateTime, A_DATE_TIME_ENQ) => {
                let interval = Duration::from_secs(u64::from(body.first().copied().unwrap_or(0)));
                self.date_time = Some((session, interval, now));
                self.send_date_time(session);
            }
            (Resource::Mmi, A_DISPLAY_CONTROL) => {
                let mode = body.get(1).copied().unwrap_or(1);
                // mmi_mode_ack.
                self.reply(session, &codec::apdu(A_DISPLAY_REPLY, &[0x01, mode]));
            }
            (
                Resource::Mmi,
                A_MENU_LAST | A_MENU_MORE | A_LIST_LAST | A_LIST_MORE | A_ENQ | A_TEXT_LAST
                | A_TEXT_MORE,
            ) => {
                let title = codec::mmi_title(tag, body);
                tracing::info!(title = %title, "CI module opened a menu; closing it");
                self.status.mmi_closed += 1;
                // close_mmi, immediately.
                self.reply(session, &codec::apdu(A_CLOSE_MMI, &[0x00]));
            }
            _ => {}
        }
    }

    fn send_date_time(&mut self, session: u16) {
        let body = codec::date_time_body((self.clock_unix)());
        self.reply(session, &codec::apdu(A_DATE_TIME, &body));
        self.status.date_times += 1;
    }

    /// The wanted programs that fit (lowest program numbers first).
    fn selected(&self) -> Vec<u16> {
        let limit = self.config.max_services.unwrap_or(usize::MAX);
        self.wanted.iter().copied().take(limit).collect()
    }

    fn ca_pmt(&mut self, session: u16, pnr: u16, list: ListManagement, cmd: u8) -> bool {
        let Some(section) = self.pmts.get(&pnr).cloned() else {
            return false;
        };
        let Some(body) = codec::ca_pmt_body(&section, list, cmd) else {
            return false;
        };
        tracing::debug!(pnr, list = ?list, "ca_pmt");
        self.reply(session, &codec::apdu(A_CA_PMT, &body));
        self.status.ca_pmts += 1;
        true
    }

    fn programs(&mut self, now: Instant) {
        let Some(session) = self.ca_session else {
            return;
        };
        let Some(ready) = self.ready_at else {
            return;
        };
        if !self.ca_info || now.duration_since(ready) < self.config.ca_delay {
            return;
        }
        let selected = self.selected();
        if let Some(since) = self.full_since {
            let all_known = selected.iter().all(|p| self.pmts.contains_key(p));
            if !all_known && now.duration_since(since) < LIST_SETTLE {
                return;
            }
            let list: Vec<u16> = selected
                .iter()
                .copied()
                .filter(|p| self.pmts.contains_key(p))
                .collect();
            if list.is_empty() {
                // Nothing left: tell the module to stop what it had.
                let old: Vec<u16> = self
                    .sent
                    .keys()
                    .copied()
                    .filter(|p| self.pmts.contains_key(p))
                    .collect();
                for (i, pnr) in old.iter().enumerate() {
                    self.ca_pmt(
                        session,
                        *pnr,
                        ListManagement::of_list(i, old.len()),
                        CMD_NOT_SELECTED,
                    );
                }
            }
            self.sent.clear();
            for (i, pnr) in list.iter().enumerate() {
                if self.ca_pmt(
                    session,
                    *pnr,
                    ListManagement::of_list(i, list.len()),
                    CMD_OK_DESCRAMBLING,
                ) {
                    let version = self.pmts.get(pnr).and_then(|s| pmt_version(s)).unwrap_or(0);
                    self.sent.insert(*pnr, version);
                }
            }
            self.full_since = None;
            return;
        }
        for pnr in selected {
            let Some(version) = self.pmts.get(&pnr).and_then(|s| pmt_version(s)) else {
                continue;
            };
            let list = match self.sent.get(&pnr) {
                None => ListManagement::Add,
                Some(v) if *v != version => ListManagement::Update,
                Some(_) => continue,
            };
            if self.ca_pmt(session, pnr, list, CMD_OK_DESCRAMBLING) {
                self.sent.insert(pnr, version);
            }
        }
    }

    /// Timers and queued work; returns what to do now.
    pub fn poll(&mut self, now: Instant) -> Vec<HostAction> {
        let mut actions = Vec::new();
        if std::mem::take(&mut self.out_reset) {
            actions.push(HostAction::Reset);
        }
        match self.phase {
            Phase::Resetting { since } | Phase::WaitReady { since }
                if now.duration_since(since) >= READY_TIMEOUT =>
            {
                self.reset(now, "the module did not become ready");
                actions.push(HostAction::Reset);
                self.out_reset = false;
            }
            Phase::Connecting { since } if now.duration_since(since) >= CONNECT_TIMEOUT => {
                self.reset(now, "no transport connection");
                actions.push(HostAction::Reset);
                self.out_reset = false;
            }
            _ => {}
        }
        if let Some(at) = self.awaiting
            && now.duration_since(at) >= RESPONSE_TIMEOUT
            && matches!(self.phase, Phase::Connected)
        {
            self.reset(now, "the module stopped answering");
            actions.push(HostAction::Reset);
            self.out_reset = false;
        }
        if self.phase == Phase::Connected {
            if let Some((session, interval, last)) = self.date_time
                && !interval.is_zero()
                && now.duration_since(last) >= interval
            {
                self.date_time = Some((session, interval, now));
                self.send_date_time(session);
            }
            self.programs(now);
            if self.awaiting.is_none() {
                let tpdu = if self.receive_next {
                    self.receive_next = false;
                    Some(codec::command_tpdu(T_RCV, TCID, &[]))
                } else if let Some(spdu) = self.out.pop_front() {
                    Some(codec::command_tpdu(T_DATA_LAST, TCID, &spdu))
                } else if self
                    .last_command
                    .is_none_or(|t| now.duration_since(t) >= POLL_INTERVAL)
                {
                    Some(codec::command_tpdu(T_DATA_LAST, TCID, &[]))
                } else {
                    None
                };
                if let Some(tpdu) = tpdu {
                    self.send_now(tpdu, now);
                }
            }
        }
        actions.extend(self.pending.drain(..).map(HostAction::Send));
        actions
    }

    /// When the host wants to be polled next at the latest.
    #[must_use]
    pub fn next_wakeup(&self) -> Duration {
        if self.awaiting.is_none() && (self.receive_next || !self.out.is_empty()) {
            Duration::ZERO
        } else {
            Duration::from_millis(20)
        }
    }

    /// The session list (tests and debugging).
    #[must_use]
    pub fn session_count(&self) -> usize {
        self.sessions.len()
    }
}
