//! The tuner backends: the traits the adapter layer talks to, and the data types that cross
//! them. One implementation per backend kind: the Linux DVB API (later), [`fake`] (tests and
//! development without a card), [`satip`] (a frontend of a SAT>IP server).
//!
//! All [`Tuner`] calls are blocking and run on the adapter's control thread; waiting between
//! SEC steps is the sequencer's job ([`crate::diseqc::run_sequence`]), never the backend's.

use std::{collections::BTreeSet, io, time::Duration};

use async_trait::async_trait;
use gammity_config::model::{CiTsNode, ToneBurst};

use crate::params::{DeliverySystem, TuneProps};

pub mod fake;
#[cfg(target_os = "linux")]
pub mod linux;
pub mod satip;

/// The message of an adapter on a platform without the Linux DVB API.
pub const REQUIRES_LINUX: &str = "DVB requires Linux";

/// The backend for real hardware on this platform: the Linux DVB API on Linux, elsewhere a
/// backend that finds nothing and fails every open with [`REQUIRES_LINUX`].
#[must_use]
pub fn system_backend() -> std::sync::Arc<dyn TunerBackend> {
    #[cfg(target_os = "linux")]
    {
        std::sync::Arc::new(linux::LinuxBackend::new())
    }
    #[cfg(not(target_os = "linux"))]
    {
        std::sync::Arc::new(UnsupportedBackend)
    }
}

/// The backend of platforms without the Linux DVB API.
#[derive(Debug, Clone, Copy, Default)]
pub struct UnsupportedBackend;

impl TunerBackend for UnsupportedBackend {
    fn probe(&self) -> Vec<DeviceInfo> {
        Vec::new()
    }

    fn open(&self, _dev: &DeviceRef) -> io::Result<Box<dyn Tuner>> {
        Err(io::Error::new(io::ErrorKind::Unsupported, REQUIRES_LINUX))
    }
}

/// Why a backend specification was refused.
#[derive(Debug, thiserror::Error)]
pub enum BackendSpecError {
    /// Not `linux` and not `fake:<path>`.
    #[error("unknown DVB backend {0:?}: expected `linux` or `fake:<scenario.json>`")]
    Unknown(String),
    /// The fake scenario could not be loaded.
    #[error(transparent)]
    Scenario(#[from] fake::ScenarioError),
}

/// The backend a specification names, as given in `GAMMITY_DVB_BACKEND`: `fake:<path to
/// scenario.json>` for the fake backend, `linux` (or nothing) for [`system_backend`].
///
/// # Errors
///
/// [`BackendSpecError`] for an unknown kind or a scenario that cannot be loaded.
pub fn backend_from_spec(
    spec: Option<&str>,
) -> Result<std::sync::Arc<dyn TunerBackend>, BackendSpecError> {
    backend_from_spec_with(spec, None)
}

/// Like [`backend_from_spec`]; a fake backend gets `cams` to make its scripted CAMs behave.
///
/// # Errors
///
/// See [`backend_from_spec`].
pub fn backend_from_spec_with(
    spec: Option<&str>,
    cams: Option<std::sync::Arc<dyn fake::FakeCaFactory>>,
) -> Result<std::sync::Arc<dyn TunerBackend>, BackendSpecError> {
    match spec.map(str::trim) {
        None | Some("" | "linux") => Ok(system_backend()),
        Some(s) => match s.strip_prefix("fake:") {
            Some(path) => {
                let backend = fake::FakeBackend::from_file(std::path::Path::new(path))?;
                if let Some(cams) = cams {
                    backend.set_ca_factory(cams);
                }
                Ok(std::sync::Arc::new(backend))
            }
            None => Err(BackendSpecError::Unknown(s.to_owned())),
        },
    }
}

/// The PID that asks the demux for the whole transport stream.
pub const WHOLE_TS_PID: u16 = 0x2000;

/// Which frontend: `/dev/dvb/adapter{adapter}/frontend{frontend}` on Linux.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DeviceRef {
    /// The adapter number.
    pub adapter: u32,
    /// The frontend number.
    pub frontend: u32,
}

/// A frontend found by [`TunerBackend::probe`].
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceInfo {
    /// Where it is.
    pub device: DeviceRef,
    /// The name the driver reports.
    pub name: String,
    /// The delivery systems it can tune.
    pub systems: Vec<DeliverySystem>,
    /// Lowest frequency in kHz (for satellite: the intermediate frequency).
    pub frequency_min_khz: u64,
    /// Highest frequency in kHz.
    pub frequency_max_khz: u64,
    /// A stable sysfs path of the card, if known.
    pub device_path: Option<String>,
    /// Whether the device nodes can be opened by this process.
    pub accessible: bool,
    /// Why not, when `accessible` is false (for example a hint to join the `video` group).
    pub access_error: Option<String>,
}

/// What an opened frontend can do.
#[derive(Debug, Clone, PartialEq)]
pub struct FrontendInfo {
    /// The name the driver reports.
    pub name: String,
    /// The delivery systems it can tune.
    pub systems: Vec<DeliverySystem>,
    /// Lowest frequency in kHz.
    pub frequency_min_khz: u64,
    /// Highest frequency in kHz.
    pub frequency_max_khz: u64,
}

/// The LNB supply voltage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Voltage {
    /// No power.
    Off,
    /// 13 V.
    V13,
    /// 18 V.
    V18,
}

/// A DiSEqC master command of 3 to 6 bytes (framing, address, command, data).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiseqcCommand {
    bytes: [u8; 6],
    len: u8,
}

impl DiseqcCommand {
    /// A command from its bytes; `None` unless there are 3 to 6.
    #[must_use]
    pub fn new(bytes: &[u8]) -> Option<Self> {
        if !(3..=6).contains(&bytes.len()) {
            return None;
        }
        let mut buf = [0u8; 6];
        buf[..bytes.len()].copy_from_slice(bytes);
        Some(Self {
            bytes: buf,
            len: u8::try_from(bytes.len()).ok()?,
        })
    }

    /// A command of exactly four bytes (what the computed DiSEqC commands are).
    #[must_use]
    pub fn from_four(bytes: [u8; 4]) -> Self {
        Self {
            bytes: [bytes[0], bytes[1], bytes[2], bytes[3], 0, 0],
            len: 4,
        }
    }

    /// The command bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..usize::from(self.len)]
    }
}

/// One step of the sequence that precedes a satellite tune (SEC: satellite equipment control).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecStep {
    /// The 22 kHz tone on or off.
    Tone(bool),
    /// The LNB supply voltage.
    Voltage(Voltage),
    /// Add 1 V to the supply voltage (`FE_ENABLE_HIGH_LNB_VOLTAGE`).
    HighVoltage(bool),
    /// A DiSEqC master command.
    Command(DiseqcCommand),
    /// A tone burst (mini-DiSEqC).
    Burst(ToneBurst),
    /// Wait. Executed by the sequencer; a backend never sees it.
    Wait(Duration),
}

/// The frontend status bits (`FE_READ_STATUS`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FeStatus {
    /// Something above the noise floor.
    pub signal: bool,
    /// A carrier was found.
    pub carrier: bool,
    /// The inner code is locked (Viterbi).
    pub viterbi: bool,
    /// Frame sync found.
    pub sync: bool,
    /// Everything is locked.
    pub lock: bool,
    /// The tune timed out in the driver.
    pub timedout: bool,
}

impl FeStatus {
    /// All bits set except `timedout`: a lock.
    #[must_use]
    pub fn locked() -> Self {
        Self {
            signal: true,
            carrier: true,
            viterbi: true,
            sync: true,
            lock: true,
            timedout: false,
        }
    }

    /// The names of the set bits, in the order `signal`, `carrier`, `viterbi`, `sync`, `lock`,
    /// `timedout`.
    #[must_use]
    pub fn bits(&self) -> Vec<&'static str> {
        [
            (self.signal, "signal"),
            (self.carrier, "carrier"),
            (self.viterbi, "viterbi"),
            (self.sync, "sync"),
            (self.lock, "lock"),
            (self.timedout, "timedout"),
        ]
        .into_iter()
        .filter_map(|(set, name)| set.then_some(name))
        .collect()
    }
}

/// Signal quality as the driver reports it. A field the driver does not provide is `None`;
/// values are never converted between scales (dB stays dB, percent stays percent).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct SignalReading {
    /// Signal strength in dBm.
    pub signal_dbm: Option<f64>,
    /// Signal strength in percent (relative scale).
    pub signal_pct: Option<f64>,
    /// Signal-to-noise ratio in dB.
    pub snr_db: Option<f64>,
    /// Signal-to-noise ratio in percent (relative scale).
    pub snr_pct: Option<f64>,
    /// Bit error rate.
    pub ber: Option<f64>,
    /// Uncorrected blocks since the tune.
    pub unc_total: Option<u64>,
}

/// Which PIDs the demux passes to the DVR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FilterPlan {
    /// The whole transport stream (PID `0x2000`).
    WholeTs,
    /// Only these PIDs.
    Pids(BTreeSet<u16>),
}

impl FilterPlan {
    /// A plan for these PIDs; the whole-TS PID `0x2000` among them makes it the whole TS. PIDs
    /// above 13 bits are dropped.
    #[must_use]
    pub fn from_pids(pids: impl IntoIterator<Item = u16>) -> Self {
        let mut set = BTreeSet::new();
        for pid in pids {
            if pid == WHOLE_TS_PID {
                return Self::WholeTs;
            }
            if pid < WHOLE_TS_PID {
                set.insert(pid);
            }
        }
        Self::Pids(set)
    }

    /// A plan that passes nothing.
    #[must_use]
    pub fn none() -> Self {
        Self::Pids(BTreeSet::new())
    }

    /// Whether a packet with `pid` passes.
    #[must_use]
    pub fn passes(&self, pid: u16) -> bool {
        match self {
            Self::WholeTs => true,
            Self::Pids(set) => set.contains(&pid),
        }
    }

    /// The number of PIDs; 1 for the whole TS (one demux filter).
    #[must_use]
    pub fn len(&self) -> usize {
        match self {
            Self::WholeTs => 1,
            Self::Pids(set) => set.len(),
        }
    }

    /// Whether nothing passes.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        matches!(self, Self::Pids(set) if set.is_empty())
    }
}

/// What [`Tuner::apply_filters`] managed to do.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FilterOutcome {
    /// PIDs the driver refused a filter for (too many filters, for example).
    pub rejected: Vec<u16>,
}

impl FilterOutcome {
    /// Whether every filter was accepted.
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.rejected.is_empty()
    }
}

/// A source of transport stream bytes: the DVR of a tuner. Reads wait until data arrives.
#[async_trait]
pub trait TsSource: Send {
    /// Reads into `buf`; returns the number of bytes (a multiple of 188 for filtered data), 0
    /// at the end of the stream.
    async fn read(&mut self, buf: &mut [u8]) -> io::Result<usize>;
}

/// The DVR of an opened tuner, as an async reader.
pub struct TsReader {
    source: Box<dyn TsSource>,
}

impl std::fmt::Debug for TsReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TsReader")
    }
}

impl TsReader {
    /// Wraps a source.
    #[must_use]
    pub fn new(source: impl TsSource + 'static) -> Self {
        Self {
            source: Box::new(source),
        }
    }

    /// Reads into `buf`; see [`TsSource::read`].
    ///
    /// # Errors
    ///
    /// Whatever the source reports.
    pub async fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.source.read(buf).await
    }
}

/// The state of the CI slot of a CA device (`CA_GET_SLOT_INFO`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CaSlotInfo {
    /// A module is in the slot.
    pub present: bool,
    /// The module finished its own start-up (the CIS was read).
    pub ready: bool,
    /// The kernel runs the EN 50221 link layer (`CA_CI_LINK`); the only kind supported.
    pub link_layer: bool,
}

/// A CA device with one CI slot (slot 0), as the Linux DVB API offers it: the kernel runs
/// the link layer, the caller talks transport protocol data units (TPDUs) tagged with their
/// transport connection id. All calls block (at most the given timeout) and run on the
/// caller's own thread, never on the runtime.
pub trait CaDevice: Send {
    /// Resets the slot (`CA_RESET`); the module starts over.
    ///
    /// # Errors
    ///
    /// The driver error.
    fn reset(&mut self) -> io::Result<()>;

    /// The state of the slot.
    ///
    /// # Errors
    ///
    /// The driver error.
    fn slot_info(&mut self) -> io::Result<CaSlotInfo>;

    /// Sends one TPDU on transport connection `tcid`.
    ///
    /// # Errors
    ///
    /// The driver error (also when the module is gone).
    fn send(&mut self, tcid: u8, tpdu: &[u8]) -> io::Result<()>;

    /// Waits at most `timeout` for one TPDU from the module; on success `buf` holds it and
    /// the result is its transport connection id. `Ok(None)`: nothing arrived.
    ///
    /// # Errors
    ///
    /// The driver error.
    fn receive(&mut self, buf: &mut Vec<u8>, timeout: Duration) -> io::Result<Option<u8>>;
}

/// Where a transport stream is written to a CI card (blocking writes, own thread).
pub trait TsSink: Send {
    /// Writes all of `data` (whole packets); waits at most `timeout` for room.
    ///
    /// # Errors
    ///
    /// The driver error; [`io::ErrorKind::TimedOut`] when the card took nothing in time.
    fn write_all(&mut self, data: &[u8], timeout: Duration) -> io::Result<()>;
}

/// The TS device of an external CI card: written with the scrambled stream, read back
/// descrambled.
pub struct CiTsPipe {
    /// Where the stream goes in.
    pub sink: Box<dyn TsSink>,
    /// Where it comes back.
    pub reader: TsReader,
}

impl std::fmt::Debug for CiTsPipe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CiTsPipe")
    }
}

/// The error of a backend without CI support.
#[must_use]
pub fn ci_unsupported() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "this DVB backend has no CI support",
    )
}

/// Creates tuners and lists hardware. One implementation per backend kind.
pub trait TunerBackend: Send + Sync + 'static {
    /// The frontends this backend can see.
    fn probe(&self) -> Vec<DeviceInfo>;

    /// Opens the CA device `device` of adapter `adapter` (`/dev/dvb/adapterN/caM`). Only
    /// called for adapters with an enabled `ci` section.
    ///
    /// # Errors
    ///
    /// The open error; [`ci_unsupported`] by default.
    fn open_ca(&self, adapter: u32, device: u32) -> io::Result<Box<dyn CaDevice>> {
        let _ = (adapter, device);
        Err(ci_unsupported())
    }

    /// Opens the TS device `node` + `device` of the CI card on adapter `adapter`
    /// (`/dev/dvb/adapterN/ciM` or `secM`). Must be called inside the tokio runtime.
    ///
    /// # Errors
    ///
    /// The open error; [`ci_unsupported`] by default.
    fn open_ci_ts(&self, adapter: u32, node: CiTsNode, device: u32) -> io::Result<CiTsPipe> {
        let _ = (adapter, node, device);
        Err(ci_unsupported())
    }

    /// Opens a frontend together with its demux and DVR.
    ///
    /// # Errors
    ///
    /// The I/O error of the open; [`is_device_gone`] tells a vanished card.
    fn open(&self, dev: &DeviceRef) -> io::Result<Box<dyn Tuner>>;

    /// Other processes that hold a frontend open, as `comm (pid)`: a hint for the devices
    /// listing and for the reason of an `EBUSY`. May be incomplete. None by default.
    fn holders(&self) -> Vec<(DeviceRef, String)> {
        Vec::new()
    }
}

/// One opened frontend plus demux plus DVR. All calls are blocking and run on the adapter's
/// control thread.
pub trait Tuner: Send {
    /// What the frontend can do.
    fn info(&self) -> &FrontendInfo;

    /// Performs one SEC step ([`SecStep::Wait`] excluded: the sequencer waits).
    ///
    /// # Errors
    ///
    /// The I/O error of the ioctl.
    fn sec(&mut self, step: &SecStep) -> io::Result<()>;

    /// Starts tuning; lock is polled with [`Tuner::status`].
    ///
    /// # Errors
    ///
    /// The I/O error of the ioctl, or `InvalidInput` for a delivery system the frontend lacks.
    fn tune(&mut self, props: &TuneProps) -> io::Result<()>;

    /// The lock status.
    ///
    /// # Errors
    ///
    /// The I/O error of the ioctl.
    fn status(&mut self) -> io::Result<FeStatus>;

    /// The signal quality.
    ///
    /// # Errors
    ///
    /// The I/O error of the ioctl.
    fn signal(&mut self) -> io::Result<SignalReading>;

    /// Makes the demux pass exactly the PIDs of `plan`: new filters are opened before old ones
    /// are closed, so running streams see no gap.
    ///
    /// # Errors
    ///
    /// The I/O error of the ioctl; a refused single filter is reported in the outcome.
    fn apply_filters(&mut self, plan: &FilterPlan) -> io::Result<FilterOutcome>;

    /// The DVR as an async reader. Call once per open.
    ///
    /// # Errors
    ///
    /// The I/O error of the open.
    fn ts_reader(&mut self) -> io::Result<TsReader>;

    /// Sets the size of the kernel DVR buffer for the next [`Tuner::ts_reader`]. Backends
    /// without such a buffer ignore it.
    fn set_dvr_buffer(&mut self, bytes: usize) {
        let _ = bytes;
    }
}

/// The error of a card that is no longer there (`ENODEV`).
#[must_use]
pub fn device_gone_error() -> io::Error {
    io::Error::from_raw_os_error(libc::ENODEV)
}

/// Whether `err` means the device vanished (`ENODEV`, or not found).
#[must_use]
pub fn is_device_gone(err: &io::Error) -> bool {
    err.raw_os_error() == Some(libc::ENODEV) || err.kind() == io::ErrorKind::NotFound
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diseqc_commands_hold_three_to_six_bytes() {
        assert!(DiseqcCommand::new(&[0xE0, 0x10]).is_none());
        assert!(DiseqcCommand::new(&[0; 7]).is_none());
        let c = DiseqcCommand::new(&[0xE0, 0x10, 0x38, 0xF0]).unwrap();
        assert_eq!(c.as_bytes(), [0xE0, 0x10, 0x38, 0xF0]);
        assert_eq!(
            DiseqcCommand::new(&[1, 2, 3, 4, 5, 6])
                .unwrap()
                .as_bytes()
                .len(),
            6
        );
    }

    #[test]
    fn filter_plans() {
        let p = FilterPlan::from_pids([0, 0x11, 0x11, 0x100]);
        assert_eq!(p.len(), 3);
        assert!(p.passes(0x11) && !p.passes(0x12));
        assert_eq!(
            FilterPlan::from_pids([0, WHOLE_TS_PID]),
            FilterPlan::WholeTs
        );
        assert!(FilterPlan::WholeTs.passes(0x1FFF));
        assert!(FilterPlan::none().is_empty());
        // PIDs are 13 bits.
        assert_eq!(FilterPlan::from_pids([0x4000]), FilterPlan::none());
    }

    #[test]
    fn status_bits_are_named() {
        assert_eq!(
            FeStatus::locked().bits(),
            ["signal", "carrier", "viterbi", "sync", "lock"]
        );
        assert!(FeStatus::default().bits().is_empty());
    }

    #[test]
    fn device_gone_detection() {
        assert!(is_device_gone(&device_gone_error()));
        assert!(is_device_gone(&io::Error::from(io::ErrorKind::NotFound)));
        assert!(!is_device_gone(&io::Error::from(
            io::ErrorKind::PermissionDenied
        )));
    }
}
