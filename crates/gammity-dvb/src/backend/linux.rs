//! The Linux DVB API v5 backend: `/dev/dvb/adapter{N}/frontend{M}`, `demux{M}` and `dvr{M}`.
//!
//! - The frontend is opened `O_RDWR | O_NONBLOCK`; tuning is `DTV_CLEAR` followed by one
//!   `FE_SET_PROPERTY` with the properties of the system and `DTV_TUNE`, after checking that
//!   the frontend lists the system (`DTV_ENUM_DELSYS`).
//! - Every PID filter is its own demux descriptor (`DMX_SET_PES_FILTER` with
//!   `DMX_OUT_TS_TAP`): the packets of all filters come out of the one DVR. The whole TS is one
//!   filter on PID `0x2000`.
//! - The DVR is read through [`AsyncFd`] on the tokio runtime.
//! - Signal values come from the DVBv5 statistics, with the legacy ioctls as fallback.
//!
//! Device paths are only ever built from the adapter and frontend numbers, never from text.

use std::{
    collections::BTreeMap,
    ffi::CString,
    io,
    os::fd::{AsFd, OwnedFd},
    path::Path,
};

use async_trait::async_trait;
use tokio::io::unix::AsyncFd;

use gammity_config::model::CiTsNode;

use super::{
    CaDevice, CaSlotInfo, CiTsPipe, DeviceInfo, DeviceRef, FeStatus, FilterOutcome, FilterPlan,
    FrontendInfo, SecStep, SignalReading, TsReader, TsSink, TsSource, Tuner, TunerBackend,
    WHOLE_TS_PID,
};
use crate::{
    detect,
    params::{DeliverySystem, TuneProps},
    sys,
    uapi::{self, BerTracker, DmxPesFilterParams, DtvProperty, DvbDiseqcMasterCmd},
};

/// Highest adapter or frontend number a path is built for.
const MAX_INDEX: u32 = 255;
/// The DVR buffer when nothing else is asked for (the config default, 4 MiB).
const DEFAULT_DVR_BUFFER: usize = 4096 * 1024;

/// `/dev/dvb/adapter{adapter}/{node}{frontend}`.
fn node_path(dev: DeviceRef, node: &str) -> io::Result<CString> {
    if dev.adapter > MAX_INDEX || dev.frontend > MAX_INDEX {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "adapter and frontend numbers must be at most 255",
        ));
    }
    CString::new(format!(
        "/dev/dvb/adapter{}/{node}{}",
        dev.adapter, dev.frontend
    ))
    .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid device path"))
}

/// The real thing.
#[derive(Debug, Clone, Copy, Default)]
pub struct LinuxBackend;

impl LinuxBackend {
    /// The backend.
    #[must_use]
    pub fn new() -> Self {
        Self
    }
}

/// Asks a frontend for its capabilities, opening it read-only (allowed while another process
/// has it open for tuning).
fn query_frontend(dev: DeviceRef) -> io::Result<FrontendInfo> {
    let fd = sys::open(
        &node_path(dev, "frontend")?,
        libc::O_RDONLY | libc::O_NONBLOCK,
    )?;
    frontend_info(&fd)
}

fn frontend_info(fd: &OwnedFd) -> io::Result<FrontendInfo> {
    let info = sys::fe_get_info(fd.as_fd())?;
    let mut props = [DtvProperty::query(uapi::DTV_ENUM_DELSYS)];
    let systems = match sys::fe_get_property(fd.as_fd(), &mut props) {
        Ok(()) => props[0]
            .buffer()
            .into_iter()
            .filter_map(|v| uapi::delivery_system_from(u32::from(v)))
            .collect(),
        // A driver older than DVBv5.5: the frontend type says it.
        Err(_) => match info.fe_type {
            uapi::FE_QPSK => vec![DeliverySystem::DvbS],
            1 => vec![DeliverySystem::DvbCAnnexA],
            2 => vec![DeliverySystem::DvbT],
            _ => Vec::new(),
        },
    };
    let (frequency_min_khz, frequency_max_khz) = info.range_khz();
    Ok(FrontendInfo {
        name: info.name(),
        systems,
        frequency_min_khz,
        frequency_max_khz,
    })
}

impl TunerBackend for LinuxBackend {
    fn probe(&self) -> Vec<DeviceInfo> {
        detect::probe_sysfs(Path::new(detect::SYSFS_DVB), &query_frontend)
    }

    fn holders(&self) -> Vec<(DeviceRef, String)> {
        detect::frontend_holders(Path::new("/proc"), std::process::id())
    }

    fn open(&self, dev: &DeviceRef) -> io::Result<Box<dyn Tuner>> {
        let frontend = sys::open(
            &node_path(*dev, "frontend")?,
            libc::O_RDWR | libc::O_NONBLOCK,
        )?;
        let info = frontend_info(&frontend)?;
        Ok(Box::new(LinuxTuner {
            dev: *dev,
            frontend,
            info,
            filters: BTreeMap::new(),
            dvr_buffer: DEFAULT_DVR_BUFFER,
            ber: BerTracker::default(),
        }))
    }

    fn open_ca(&self, adapter: u32, device: u32) -> io::Result<Box<dyn CaDevice>> {
        let dev = DeviceRef {
            adapter,
            frontend: device,
        };
        let fd = sys::open(&node_path(dev, "ca")?, libc::O_RDWR | libc::O_NONBLOCK)?;
        Ok(Box::new(LinuxCa { fd }))
    }

    fn open_ci_ts(&self, adapter: u32, node: CiTsNode, device: u32) -> io::Result<CiTsPipe> {
        let dev = DeviceRef {
            adapter,
            frontend: device,
        };
        let fd = sys::open(
            &node_path(dev, node.as_str())?,
            libc::O_RDWR | libc::O_NONBLOCK,
        )?;
        let write = sys::dup(fd.as_fd())?;
        Ok(CiTsPipe {
            sink: Box::new(LinuxTsSink { fd: write }),
            reader: TsReader::new(LinuxDvr {
                pending: Some(fd),
                fd: None,
            }),
        })
    }
}

/// `/dev/dvb/adapterN/caM` of a link-layer CI slot: `read`/`write` carry the slot id and the
/// transport connection id in front of each TPDU.
#[derive(Debug)]
struct LinuxCa {
    fd: OwnedFd,
}

/// The largest message read from a CA device.
const CA_READ_MAX: usize = 4096;

fn millis(timeout: std::time::Duration) -> i32 {
    i32::try_from(timeout.as_millis()).unwrap_or(i32::MAX)
}

impl CaDevice for LinuxCa {
    fn reset(&mut self) -> io::Result<()> {
        sys::ioctl_value(self.fd.as_fd(), uapi::CA_RESET, 1)
    }

    fn slot_info(&mut self) -> io::Result<CaSlotInfo> {
        let info = sys::ca_get_slot_info(self.fd.as_fd(), 0)?;
        Ok(CaSlotInfo {
            present: info.flags & uapi::CA_CI_MODULE_PRESENT != 0,
            ready: info.flags & uapi::CA_CI_MODULE_READY != 0,
            link_layer: info.slot_type & uapi::CA_CI_LINK != 0,
        })
    }

    fn send(&mut self, tcid: u8, tpdu: &[u8]) -> io::Result<()> {
        let mut message = Vec::with_capacity(tpdu.len() + 2);
        message.extend_from_slice(&[0, tcid]);
        message.extend_from_slice(tpdu);
        if !sys::poll_one(self.fd.as_fd(), true, 1000)? {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "the CA device takes no data",
            ));
        }
        let n = sys::write(self.fd.as_fd(), &message)?;
        if n == message.len() {
            Ok(())
        } else {
            Err(io::Error::other("short write to the CA device"))
        }
    }

    fn receive(
        &mut self,
        buf: &mut Vec<u8>,
        timeout: std::time::Duration,
    ) -> io::Result<Option<u8>> {
        if !sys::poll_one(self.fd.as_fd(), false, millis(timeout))? {
            return Ok(None);
        }
        let mut raw = [0u8; CA_READ_MAX];
        let n = match sys::read(self.fd.as_fd(), &mut raw) {
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(None),
            Err(e) => return Err(e),
        };
        if n < 2 {
            return Ok(None);
        }
        buf.clear();
        buf.extend_from_slice(&raw[2..n]);
        Ok(Some(raw[1]))
    }
}

/// The write side of a CI card's TS device (a second descriptor of the same open file).
#[derive(Debug)]
struct LinuxTsSink {
    fd: OwnedFd,
}

impl TsSink for LinuxTsSink {
    fn write_all(&mut self, mut data: &[u8], timeout: std::time::Duration) -> io::Result<()> {
        let deadline = std::time::Instant::now() + timeout;
        while !data.is_empty() {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() || !sys::poll_one(self.fd.as_fd(), true, millis(left))? {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "the CI card takes no data",
                ));
            }
            match sys::write(self.fd.as_fd(), data) {
                Ok(n) => data = &data[n.min(data.len())..],
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}

/// An opened frontend with its demux filters.
#[derive(Debug)]
struct LinuxTuner {
    dev: DeviceRef,
    frontend: OwnedFd,
    info: FrontendInfo,
    /// One demux descriptor per filtered PID.
    filters: BTreeMap<u16, OwnedFd>,
    dvr_buffer: usize,
    ber: BerTracker,
}

impl LinuxTuner {
    fn set_value(&self, nr: u32, value: u32) -> io::Result<()> {
        sys::ioctl_value(self.frontend.as_fd(), nr, libc::c_ulong::from(value))
    }

    fn open_filter(&self, pid: u16) -> io::Result<OwnedFd> {
        let fd = sys::open(&node_path(self.dev, "demux")?, libc::O_RDWR)?;
        sys::dmx_set_pes_filter(fd.as_fd(), &DmxPesFilterParams::ts_tap(pid))?;
        Ok(fd)
    }

    /// The legacy readings for whatever the statistics did not provide.
    fn legacy_signal(&self, reading: &mut SignalReading) {
        let fd = self.frontend.as_fd();
        if reading.signal_dbm.is_none() && reading.signal_pct.is_none() {
            reading.signal_pct = sys::read_u16(fd, uapi::FE_READ_SIGNAL_STRENGTH)
                .ok()
                .map(|v| uapi::relative_pct(u64::from(v)));
        }
        if reading.snr_db.is_none() && reading.snr_pct.is_none() {
            reading.snr_pct = sys::read_u16(fd, uapi::FE_READ_SNR)
                .ok()
                .map(|v| uapi::relative_pct(u64::from(v)));
        }
        // FE_READ_BER is a driver-specific count, not a rate: it is not reported as BER.
        if reading.unc_total.is_none() {
            reading.unc_total = sys::read_u32(fd, uapi::FE_READ_UNCORRECTED_BLOCKS)
                .ok()
                .map(u64::from);
        }
    }
}

/// Whether a failed filter means the card is gone rather than this one filter refused.
fn fatal_filter_error(err: &io::Error) -> bool {
    super::is_device_gone(err)
}

impl Tuner for LinuxTuner {
    fn info(&self) -> &FrontendInfo {
        &self.info
    }

    fn sec(&mut self, step: &SecStep) -> io::Result<()> {
        match step {
            SecStep::Tone(on) => self.set_value(
                uapi::FE_SET_TONE,
                if *on {
                    uapi::SEC_TONE_ON
                } else {
                    uapi::SEC_TONE_OFF
                },
            ),
            SecStep::Voltage(v) => self.set_value(uapi::FE_SET_VOLTAGE, uapi::voltage(*v)),
            SecStep::HighVoltage(on) => {
                self.set_value(uapi::FE_ENABLE_HIGH_LNB_VOLTAGE, u32::from(*on))
            }
            SecStep::Command(cmd) => {
                let cmd = DvbDiseqcMasterCmd::new(cmd.as_bytes()).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "DiSEqC command length")
                })?;
                sys::fe_diseqc_send(self.frontend.as_fd(), &cmd)
            }
            SecStep::Burst(b) => self.set_value(uapi::FE_DISEQC_SEND_BURST, uapi::burst(*b)),
            SecStep::Wait(_) => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "waits belong to the sequencer, not the tuner",
            )),
        }
    }

    fn tune(&mut self, props: &TuneProps) -> io::Result<()> {
        if !self.info.systems.contains(&props.system) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "the frontend {:?} does not support {:?}",
                    self.info.name, props.system
                ),
            ));
        }
        sys::fe_set_property(
            self.frontend.as_fd(),
            &mut [DtvProperty::new(uapi::DTV_CLEAR, 0)],
        )?;
        let mut list = uapi::tune_properties(&props.props);
        sys::fe_set_property(self.frontend.as_fd(), &mut list)?;
        self.ber = BerTracker::default();
        Ok(())
    }

    fn status(&mut self) -> io::Result<FeStatus> {
        sys::fe_read_status(self.frontend.as_fd()).map(uapi::fe_status)
    }

    fn signal(&mut self) -> io::Result<SignalReading> {
        let mut props = uapi::SIGNAL_STATS.map(DtvProperty::query);
        let mut reading = match sys::fe_get_property(self.frontend.as_fd(), &mut props) {
            Ok(()) => uapi::decode_signal(&props.map(|p| p.stats()), &mut self.ber),
            Err(err) if super::is_device_gone(&err) => return Err(err),
            // A driver without DVBv5 statistics: legacy values only.
            Err(_) => SignalReading::default(),
        };
        self.legacy_signal(&mut reading);
        Ok(reading)
    }

    fn apply_filters(&mut self, plan: &FilterPlan) -> io::Result<FilterOutcome> {
        let wanted: Vec<u16> = match plan {
            FilterPlan::WholeTs => vec![WHOLE_TS_PID],
            FilterPlan::Pids(set) => set.iter().copied().collect(),
        };
        // New filters first, then close the old ones: running PIDs never see a gap.
        let mut rejected = Vec::new();
        for pid in &wanted {
            if self.filters.contains_key(pid) {
                continue;
            }
            match self.open_filter(*pid) {
                Ok(fd) => {
                    self.filters.insert(*pid, fd);
                }
                Err(err) if fatal_filter_error(&err) => return Err(err),
                Err(_) => rejected.push(*pid),
            }
        }
        let whole_refused = matches!(plan, FilterPlan::WholeTs) && !rejected.is_empty();
        if !whole_refused {
            self.filters.retain(|pid, _| wanted.contains(pid));
        }
        Ok(FilterOutcome { rejected })
    }

    fn ts_reader(&mut self) -> io::Result<TsReader> {
        let fd = sys::open(
            &node_path(self.dev, "dvr")?,
            libc::O_RDONLY | libc::O_NONBLOCK,
        )?;
        if let Err(err) = sys::dmx_set_buffer_size(fd.as_fd(), self.dvr_buffer) {
            tracing::warn!(
                adapter = self.dev.adapter,
                frontend = self.dev.frontend,
                bytes = self.dvr_buffer,
                "cannot set the DVR buffer size: {err}"
            );
        }
        Ok(TsReader::new(LinuxDvr {
            pending: Some(fd),
            fd: None,
        }))
    }

    fn set_dvr_buffer(&mut self, bytes: usize) {
        self.dvr_buffer = bytes;
    }
}

/// The DVR device as a tokio reader. The [`AsyncFd`] is registered on first read, so the
/// reader can be created on the control thread and used on the runtime.
#[derive(Debug)]
struct LinuxDvr {
    pending: Option<OwnedFd>,
    fd: Option<AsyncFd<OwnedFd>>,
}

#[async_trait]
impl TsSource for LinuxDvr {
    async fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.fd.is_none() {
            let fd = self
                .pending
                .take()
                .ok_or_else(|| io::Error::other("the DVR is closed"))?;
            self.fd = Some(sys::register_readable(fd)?);
        }
        let Some(fd) = self.fd.as_ref() else {
            return Err(io::Error::other("the DVR is closed"));
        };
        loop {
            let mut guard = fd.readable().await?;
            match guard.try_io(|inner| sys::read(inner.get_ref().as_fd(), buf)) {
                Ok(result) => return result,
                Err(_would_block) => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_paths_come_from_numbers_only() {
        let dev = DeviceRef {
            adapter: 3,
            frontend: 1,
        };
        assert_eq!(
            node_path(dev, "frontend").unwrap().to_str().unwrap(),
            "/dev/dvb/adapter3/frontend1"
        );
        assert_eq!(
            node_path(dev, "dvr").unwrap().to_str().unwrap(),
            "/dev/dvb/adapter3/dvr1"
        );
        let too_big = DeviceRef {
            adapter: 256,
            frontend: 0,
        };
        assert_eq!(
            node_path(too_big, "frontend").unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn opening_a_missing_adapter_is_a_vanished_device() {
        // No test machine has adapter 63.
        let err = LinuxBackend::new()
            .open(&DeviceRef {
                adapter: 63,
                frontend: 0,
            })
            .err()
            .expect("no such adapter");
        assert!(super::super::is_device_gone(&err), "{err}");
    }

    #[test]
    fn probing_without_hardware_finds_nothing_or_real_cards() {
        // On the test VM there is no /sys/class/dvb; on a machine with cards every entry must
        // have numbers that parse back.
        for d in LinuxBackend::new().probe() {
            assert!(d.device.adapter <= MAX_INDEX);
        }
    }
}
