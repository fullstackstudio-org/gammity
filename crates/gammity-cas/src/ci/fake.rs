//! [`FakeCam`]: a CAM in software, for tests and development without hardware (CAS-AD-11).
//!
//! It plays the module side of EN 50221 against [`CiHost`](super::host::CiHost): the slot
//! (present, ready after a short start-up), the transport connection, the sessions it opens
//! (resource manager, then application information and conditional access support, and as
//! scripted date-time and MMI), and the `ca_pmt` list. It records every `ca_pmt` it gets.
//!
//! Descrambling uses a test format that is no real CA system: a "scrambled" packet has
//! `transport_scrambling_control` `10` and its payload XORed with [`FAKE_MASK`]
//! ([`fake_scramble`]). The CAM undoes that for the elementary streams of the programs in its
//! list with `ok_descrambling` (at most `max_programs` of them, lowest program numbers first):
//! in the DVR of a tuner with the CAM in its slot ([`FakeCamFactory::descramble`]) and in the
//! TS loop of an external CI card ([`FakeCamFactory`]'s `open_ci_ts`).
//!
//! The binary installs [`FakeCamFactory`] in the fake DVB backend
//! (`GAMMITY_DVB_BACKEND=fake:<scenario>` with `cams[]`); tests drive the CAM through
//! [`FakeCamHandle`] (remove, insert, self-reset).

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    io,
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use async_trait::async_trait;
use gammity_dvb::{
    CaDevice, CaSlotInfo, CiTsPipe, TsSink,
    backend::{
        TsReader, TsSource,
        fake::{CamScript, FakeCaFactory},
    },
};

use super::codec::{
    self, A_APP_INFO, A_APP_INFO_ENQ, A_CA_INFO, A_CA_INFO_ENQ, A_CA_PMT, A_CLOSE_MMI, A_DATE_TIME,
    A_DATE_TIME_ENQ, A_DISPLAY_CONTROL, A_DISPLAY_REPLY, A_MENU_LAST, A_PROFILE, A_PROFILE_CHANGE,
    A_PROFILE_ENQ, AppInfo, CMD_NOT_SELECTED, CMD_OK_DESCRAMBLING, CaPmt, ListManagement,
    RES_APPLICATION_INFO, RES_CA_SUPPORT, RES_DATE_TIME, RES_MMI, RES_RESOURCE_MANAGER,
    S_CLOSE_REQUEST, S_OPEN_REQUEST, S_OPEN_RESPONSE, S_SESSION_NUMBER, SB_DATA_AVAILABLE, SS_OK,
    T_CREATE_TC, T_CTC_REPLY, T_DATA_LAST, T_DATA_MORE, T_DTC_REPLY, T_RCV, T_SB,
};

/// The XOR mask of the fake scrambling (no real CA system).
pub const FAKE_MASK: u8 = 0xA7;
/// How long a module takes from insertion or reset to ready.
pub const START_UP: Duration = Duration::from_millis(200);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn payload_start(packet: &[u8]) -> Option<usize> {
    if packet.len() != 188 || packet[0] != 0x47 {
        return None;
    }
    let afc = (packet[3] >> 4) & 0x03;
    match afc {
        0b01 => Some(4),
        0b11 => {
            let start = 5 + usize::from(packet[4]);
            (start < 188).then_some(start)
        }
        _ => None,
    }
}

/// "Scrambles" one packet in the test format (no-op for packets without payload).
pub fn fake_scramble(packet: &mut [u8]) {
    let Some(start) = payload_start(packet) else {
        return;
    };
    for b in &mut packet[start..] {
        *b ^= FAKE_MASK;
    }
    packet[3] = (packet[3] & 0x3F) | 0x80;
}

/// Undoes [`fake_scramble`] on a scrambled packet.
pub fn fake_descramble(packet: &mut [u8]) {
    if packet.len() != 188 || packet[3] & 0xC0 == 0 {
        return;
    }
    let Some(start) = payload_start(packet) else {
        return;
    };
    for b in &mut packet[start..] {
        *b ^= FAKE_MASK;
    }
    packet[3] &= 0x3F;
}

fn pid_of(packet: &[u8]) -> u16 {
    (u16::from(packet[1] & 0x1F) << 8) | u16::from(packet[2])
}

/// The module state.
#[derive(Debug)]
struct Module {
    script: CamScript,
    present: bool,
    ready_at: Instant,
    connected: bool,
    /// SPDUs waiting for `T_RCV`.
    outbox: VecDeque<Vec<u8>>,
    /// Responses for the host to read.
    inbox: VecDeque<Vec<u8>>,
    sessions: BTreeMap<u16, u32>,
    to_open: VecDeque<u32>,
    fragments: Vec<u8>,
    ca_pmts: Vec<CaPmt>,
    active: BTreeMap<u16, Vec<u16>>,
    date_times: u64,
    mmi_closed: u64,
    resets: u64,
}

impl Module {
    fn new(script: CamScript) -> Self {
        Self {
            present: script.present,
            script,
            ready_at: Instant::now() + START_UP,
            connected: false,
            outbox: VecDeque::new(),
            inbox: VecDeque::new(),
            sessions: BTreeMap::new(),
            to_open: VecDeque::new(),
            fragments: Vec::new(),
            ca_pmts: Vec::new(),
            active: BTreeMap::new(),
            date_times: 0,
            mmi_closed: 0,
            resets: 0,
        }
    }

    fn ready(&self) -> bool {
        self.present && Instant::now() >= self.ready_at
    }

    /// The module starts over (reset by the host, by itself, or reinserted).
    fn restart(&mut self) {
        self.connected = false;
        self.outbox.clear();
        self.inbox.clear();
        self.sessions.clear();
        self.to_open.clear();
        self.fragments.clear();
        self.active.clear();
        self.ready_at = Instant::now() + START_UP;
        self.resets += 1;
    }

    fn status_byte(&self, tcid: u8) -> [u8; 4] {
        let sb = if self.outbox.is_empty() {
            0
        } else {
            SB_DATA_AVAILABLE
        };
        [T_SB, 2, tcid, sb]
    }

    fn respond(&mut self, mut data: Vec<u8>, tcid: u8) {
        data.extend_from_slice(&self.status_byte(tcid));
        self.inbox.push_back(data);
    }

    fn command(&mut self, tpdu: &[u8]) {
        let Some(t) = codec::parse_tpdus(tpdu).into_iter().next() else {
            return;
        };
        match t.tag {
            T_CREATE_TC => {
                self.connected = true;
                self.outbox.push_back(open_request(RES_RESOURCE_MANAGER));
                self.respond(vec![T_CTC_REPLY, 1, t.tcid], t.tcid);
            }
            T_DATA_LAST | T_DATA_MORE if self.connected => {
                self.fragments.extend_from_slice(&t.data);
                if t.tag == T_DATA_LAST && !self.fragments.is_empty() {
                    let spdu = std::mem::take(&mut self.fragments);
                    self.spdu(&spdu);
                }
                self.respond(Vec::new(), t.tcid);
            }
            T_RCV if self.connected => {
                let data = match self.outbox.pop_front() {
                    Some(spdu) => codec::command_tpdu(T_DATA_LAST, t.tcid, &spdu),
                    None => Vec::new(),
                };
                self.respond(data, t.tcid);
            }
            T_DTC_REPLY => self.connected = false,
            _ => {}
        }
    }

    fn send(&mut self, session: u16, tag: u32, body: &[u8]) {
        self.outbox
            .push_back(codec::session_apdu(session, &codec::apdu(tag, body)));
    }

    fn session_of(&self, resource: u32) -> Option<u16> {
        self.sessions
            .iter()
            .find(|(_, r)| codec::resource_class_type(**r) == codec::resource_class_type(resource))
            .map(|(s, _)| *s)
    }

    fn spdu(&mut self, data: &[u8]) {
        match data.first().copied() {
            Some(S_OPEN_RESPONSE) if data.len() >= 9 => {
                let status = data[2];
                let resource = u32::from_be_bytes([data[3], data[4], data[5], data[6]]);
                let session = u16::from_be_bytes([data[7], data[8]]);
                if status == SS_OK {
                    self.sessions.insert(session, resource);
                    self.opened(session, resource);
                }
                if let Some(next) = self.to_open.pop_front() {
                    self.outbox.push_back(open_request(next));
                }
            }
            Some(S_SESSION_NUMBER) if data.len() >= 4 => {
                let session = u16::from_be_bytes([data[2], data[3]]);
                let Some(resource) = self.sessions.get(&session).copied() else {
                    return;
                };
                for (tag, body) in codec::parse_apdus(&data[4..]) {
                    self.apdu(session, resource, tag, &body);
                }
            }
            Some(S_CLOSE_REQUEST) if data.len() >= 4 => {
                let session = u16::from_be_bytes([data[2], data[3]]);
                self.sessions.remove(&session);
                self.outbox.push_back(codec::close_response(SS_OK, session));
            }
            _ => {}
        }
    }

    fn opened(&mut self, session: u16, resource: u32) {
        match codec::resource_class_type(resource) {
            r if r == codec::resource_class_type(RES_DATE_TIME) => {
                let interval = self.script.date_time_s.unwrap_or(0);
                self.send(session, A_DATE_TIME_ENQ, &[interval]);
            }
            r if r == codec::resource_class_type(RES_MMI) => {
                // set_mmi_mode high level, then a menu.
                self.send(session, A_DISPLAY_CONTROL, &[0x01, 0x01]);
                let mut menu = vec![2u8];
                menu.extend(codec::apdu(codec::A_TEXT_LAST, b"Fake CAM menu"));
                menu.extend(codec::apdu(codec::A_TEXT_LAST, b""));
                menu.extend(codec::apdu(codec::A_TEXT_LAST, b""));
                menu.extend(codec::apdu(codec::A_TEXT_LAST, b"Information"));
                menu.extend(codec::apdu(codec::A_TEXT_LAST, b"Settings"));
                self.send(session, A_MENU_LAST, &menu);
            }
            _ => {}
        }
    }

    fn apdu(&mut self, session: u16, resource: u32, tag: u32, body: &[u8]) {
        let class = codec::resource_class_type(resource);
        if class == codec::resource_class_type(RES_RESOURCE_MANAGER) {
            match tag {
                A_PROFILE_ENQ => self.send(session, A_PROFILE, &[]),
                A_PROFILE_CHANGE => self.send(session, A_PROFILE_ENQ, &[]),
                A_PROFILE
                    if self.session_of(RES_CA_SUPPORT).is_none() && self.to_open.is_empty() =>
                {
                    let mut list = vec![RES_APPLICATION_INFO, RES_CA_SUPPORT];
                    if self.script.date_time_s.is_some() {
                        list.push(RES_DATE_TIME);
                    }
                    if self.script.menu {
                        list.push(RES_MMI);
                    }
                    self.to_open.extend(list);
                    if let Some(first) = self.to_open.pop_front() {
                        self.outbox.push_back(open_request(first));
                    }
                }
                _ => {}
            }
        } else if class == codec::resource_class_type(RES_APPLICATION_INFO) {
            if tag == A_APP_INFO_ENQ {
                let info = AppInfo {
                    app_type: 1,
                    manufacturer: 0xFFFF,
                    code: 0x0001,
                    name: self.script.name.clone(),
                };
                self.send(session, A_APP_INFO, &codec::app_info_body(&info));
            }
        } else if class == codec::resource_class_type(RES_CA_SUPPORT) {
            match tag {
                A_CA_INFO_ENQ => {
                    let body: Vec<u8> = self
                        .script
                        .caids
                        .iter()
                        .flat_map(|c| c.to_be_bytes())
                        .collect();
                    self.send(session, A_CA_INFO, &body);
                }
                A_CA_PMT => {
                    if let Some(pmt) = codec::parse_ca_pmt(body) {
                        self.ca_pmt(pmt);
                    }
                }
                _ => {}
            }
        } else if class == codec::resource_class_type(RES_DATE_TIME) {
            if tag == A_DATE_TIME {
                self.date_times += 1;
            }
        } else if class == codec::resource_class_type(RES_MMI) {
            match tag {
                A_CLOSE_MMI => self.mmi_closed += 1,
                A_DISPLAY_REPLY => {}
                _ => {}
            }
        }
    }

    fn ca_pmt(&mut self, pmt: CaPmt) {
        if matches!(pmt.list, ListManagement::Only | ListManagement::First) {
            self.active.clear();
        }
        match pmt.cmd {
            Some(CMD_OK_DESCRAMBLING) => {
                self.active.insert(pmt.pnr, pmt.pids.clone());
            }
            Some(CMD_NOT_SELECTED) => {
                self.active.remove(&pmt.pnr);
            }
            _ => {}
        }
        self.ca_pmts.push(pmt);
    }

    fn descrambles(&self, pid: u16) -> bool {
        let limit = self.script.max_programs.unwrap_or(usize::MAX);
        self.ready()
            && self
                .active
                .values()
                .take(limit)
                .any(|pids| pids.contains(&pid))
    }

    fn descramble(&self, data: &mut [u8]) {
        if self.active.is_empty() {
            return;
        }
        for packet in data.as_chunks_mut::<188>().0 {
            if packet[3] & 0xC0 != 0 && self.descrambles(pid_of(packet)) {
                fake_descramble(packet);
            }
        }
    }
}

fn open_request(resource: u32) -> Vec<u8> {
    let mut out = vec![S_OPEN_REQUEST, 4];
    out.extend_from_slice(&resource.to_be_bytes());
    out
}

#[derive(Debug)]
struct Inner {
    module: Mutex<Module>,
    wake: Condvar,
}

/// A fake CAM (see the [module documentation](self)).
#[derive(Debug, Clone)]
pub struct FakeCam {
    inner: Arc<Inner>,
}

/// Control and inspection of a [`FakeCam`] (the same object).
pub type FakeCamHandle = FakeCam;

impl FakeCam {
    /// A CAM that behaves as `script` says.
    #[must_use]
    pub fn new(script: CamScript) -> Self {
        Self {
            inner: Arc::new(Inner {
                module: Mutex::new(Module::new(script)),
                wake: Condvar::new(),
            }),
        }
    }

    fn module(&self) -> MutexGuard<'_, Module> {
        lock(&self.inner.module)
    }

    /// Takes the module out of the slot.
    pub fn remove(&self) {
        let mut m = self.module();
        m.present = false;
        m.restart();
    }

    /// Puts the module (back) in the slot; it is ready after [`START_UP`].
    pub fn insert(&self) {
        let mut m = self.module();
        if !m.present {
            m.present = true;
            m.restart();
        }
    }

    /// The module resets itself (not ready for [`START_UP`]).
    pub fn self_reset(&self) {
        self.module().restart();
    }

    /// Every `ca_pmt` received so far.
    #[must_use]
    pub fn ca_pmts(&self) -> Vec<CaPmt> {
        self.module().ca_pmts.clone()
    }

    /// Forgets the recorded `ca_pmt`s.
    pub fn clear_ca_pmts(&self) {
        self.module().ca_pmts.clear();
    }

    /// The programs in the module's list with `ok_descrambling`.
    #[must_use]
    pub fn active_programs(&self) -> Vec<u16> {
        self.module().active.keys().copied().collect()
    }

    /// Date-time answers received.
    #[must_use]
    pub fn date_times(&self) -> u64 {
        self.module().date_times
    }

    /// `close_mmi` received.
    #[must_use]
    pub fn mmi_closed(&self) -> u64 {
        self.module().mmi_closed
    }

    /// Times the module started over.
    #[must_use]
    pub fn resets(&self) -> u64 {
        self.module().resets
    }

    /// Descrambles the packets of `data` it is asked to (in place).
    pub fn descramble(&self, data: &mut [u8]) {
        self.module().descramble(data);
    }

    /// The CA device of this CAM.
    #[must_use]
    pub fn device(&self) -> Box<dyn CaDevice> {
        Box::new(FakeCaDevice { cam: self.clone() })
    }
}

/// The CA device of a [`FakeCam`].
#[derive(Debug)]
struct FakeCaDevice {
    cam: FakeCam,
}

impl CaDevice for FakeCaDevice {
    fn reset(&mut self) -> io::Result<()> {
        self.cam.module().restart();
        Ok(())
    }

    fn slot_info(&mut self) -> io::Result<CaSlotInfo> {
        let m = self.cam.module();
        Ok(CaSlotInfo {
            present: m.present,
            ready: m.ready(),
            link_layer: true,
        })
    }

    fn send(&mut self, tcid: u8, tpdu: &[u8]) -> io::Result<()> {
        let _ = tcid;
        let mut m = self.cam.module();
        if !m.present {
            return Err(io::Error::other("no module in the slot"));
        }
        if m.ready() {
            m.command(tpdu);
        }
        drop(m);
        self.cam.inner.wake.notify_all();
        Ok(())
    }

    fn receive(&mut self, buf: &mut Vec<u8>, timeout: Duration) -> io::Result<Option<u8>> {
        let m = self.cam.module();
        let (mut m, _) = self
            .cam
            .inner
            .wake
            .wait_timeout_while(m, timeout, |m| m.inbox.is_empty())
            .unwrap_or_else(PoisonError::into_inner);
        match m.inbox.pop_front() {
            Some(data) => {
                buf.clear();
                buf.extend_from_slice(&data);
                Ok(Some(super::host::TCID))
            }
            None => Ok(None),
        }
    }
}

/// The [`FakeCaFactory`] of the fake DVB backend: one [`FakeCam`] per scripted CAM, kept over
/// reopens.
#[derive(Debug, Default)]
pub struct FakeCamFactory {
    cams: Mutex<HashMap<(u32, u32), FakeCam>>,
}

impl FakeCamFactory {
    /// A factory without CAMs yet (they appear when opened).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn cam_for(&self, script: &CamScript) -> FakeCam {
        lock(&self.cams)
            .entry((script.adapter, script.device))
            .or_insert_with(|| FakeCam::new(script.clone()))
            .clone()
    }

    /// The CAM of adapter `adapter`, device `device`, once it was opened.
    #[must_use]
    pub fn cam(&self, adapter: u32, device: u32) -> Option<FakeCamHandle> {
        lock(&self.cams).get(&(adapter, device)).cloned()
    }
}

impl FakeCaFactory for FakeCamFactory {
    fn open_ca(&self, script: &CamScript) -> io::Result<Box<dyn CaDevice>> {
        Ok(self.cam_for(script).device())
    }

    fn open_ci_ts(&self, script: &CamScript) -> io::Result<CiTsPipe> {
        let cam = self.cam_for(script);
        let (tx, rx) = tokio::sync::mpsc::channel(1024);
        Ok(CiTsPipe {
            sink: Box::new(FakeTsSink { cam, tx }),
            reader: TsReader::new(FakeTsReader {
                rx,
                pending: Vec::new(),
            }),
        })
    }

    fn descramble(&self, adapter: u32, data: &mut [u8]) {
        let cams: Vec<FakeCam> = lock(&self.cams)
            .iter()
            .filter(|((a, _), _)| *a == adapter)
            .map(|(_, c)| c.clone())
            .collect();
        for cam in cams {
            cam.descramble(data);
        }
    }
}

/// The input of a fake external CI card: what is written comes back descrambled.
struct FakeTsSink {
    cam: FakeCam,
    tx: tokio::sync::mpsc::Sender<Vec<u8>>,
}

impl TsSink for FakeTsSink {
    fn write_all(&mut self, data: &[u8], timeout: Duration) -> io::Result<()> {
        let mut copy = data.to_vec();
        self.cam.descramble(&mut copy);
        let deadline = Instant::now() + timeout;
        loop {
            match self.tx.try_send(copy) {
                Ok(()) => return Ok(()),
                Err(tokio::sync::mpsc::error::TrySendError::Full(back)) => {
                    if Instant::now() >= deadline {
                        return Err(io::Error::new(io::ErrorKind::TimedOut, "CI card full"));
                    }
                    copy = back;
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                    return Err(io::Error::other("the CI card was closed"));
                }
            }
        }
    }
}

/// The output of a fake external CI card.
struct FakeTsReader {
    rx: tokio::sync::mpsc::Receiver<Vec<u8>>,
    pending: Vec<u8>,
}

#[async_trait]
impl TsSource for FakeTsReader {
    async fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pending.is_empty() {
            match self.rx.recv().await {
                Some(data) => self.pending = data,
                None => return Ok(0),
            }
        }
        let n = self.pending.len().min(buf.len());
        buf[..n].copy_from_slice(&self.pending[..n]);
        self.pending.drain(..n);
        Ok(n)
    }
}
