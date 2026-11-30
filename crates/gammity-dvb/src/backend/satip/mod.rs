//! SAT>IP client backend (AD-38): a frontend of a SAT>IP server on the network as a
//! [`Tuner`], so an adapter of `type: "satip"` streams, scans and reports status like a local
//! card.
//!
//! - [`query`]: the tuning query of the RTSP `SETUP` URL and the `pids=` parameters of `PLAY`
//!   (SAT>IP specification 1.2.2), built from the typed tune parameters;
//! - `session`: the async task that owns the RTSP connection (`SETUP`, `PLAY`, keepalive,
//!   `TEARDOWN`, digest or basic authentication through `gammity-rtsp`) and receives RTP over
//!   UDP (accepted only from the server) or interleaved in the RTSP connection;
//! - [`rtcp`]: the RTP header and the RTCP APP packet `SES1` with lock, level and quality;
//! - [`fake_server`]: an in-process SAT>IP server for tests.
//!
//! The adapter's control thread keeps blocking [`Tuner`] calls (DVB-AD-4); here each call is a
//! command to the session task plus a wait for its answer, bounded by the RTSP timeout of the
//! adapter and cut short when the adapter stops.
//!
//! **Untested on hardware.** There is no SAT>IP server in the development setup: everything is
//! verified against [`fake_server`], which follows the specification as it is understood.
//!
//! What does not exist over SAT>IP: SEC (LNB, DiSEqC and Unicable are the server's business;
//! [`Tuner::sec`] ignores its steps), hardware CI, signal values in dBm or dB, error counters.

pub mod fake_server;
pub mod query;
pub mod rtcp;
mod session;

use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use bytes::Bytes;
use gammity_config::model::{Adapter, AdapterType, Satip};
use gammity_rtsp::auth::Credentials;
use tokio::sync::mpsc;

pub use query::{Query, QueryError};
pub use session::{Settings, Stats};

use self::session::{Cmd, Link, RtpSource, Session};
use crate::{
    backend::{
        DeviceInfo, DeviceRef, FeStatus, FilterOutcome, FilterPlan, FrontendInfo, SecStep,
        SignalReading, TsReader, Tuner, TunerBackend,
    },
    params::{DeliverySystem, TuneProps},
};

/// How often a blocked call looks at the abort flag.
const SLICE: Duration = Duration::from_millis(50);
/// The device every SAT>IP adapter shows up as (the frontend on the server is `fe`).
const DEVICE: DeviceRef = DeviceRef {
    adapter: 0,
    frontend: 0,
};

/// The SAT>IP backend of one adapter: opens a session on its server.
#[derive(Clone)]
pub struct SatipBackend {
    settings: Settings,
    source: u8,
    fe: Option<u8>,
    runtime: tokio::runtime::Handle,
    abort: Arc<AtomicBool>,
}

impl std::fmt::Debug for SatipBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SatipBackend")
            .field("settings", &self.settings)
            .field("source", &self.source)
            .field("fe", &self.fe)
            .finish_non_exhaustive()
    }
}

impl SatipBackend {
    /// The backend for the server of `adapter`. `runtime` runs the session task; `abort` cuts
    /// every blocked call short when the adapter stops.
    ///
    /// # Errors
    ///
    /// `InvalidInput` for an adapter that is not `satip` or has no `satip` section, or a
    /// password that cannot be resolved.
    pub fn for_adapter(
        adapter: &Adapter,
        runtime: tokio::runtime::Handle,
        abort: Arc<AtomicBool>,
    ) -> io::Result<Self> {
        let invalid = |m: String| io::Error::new(io::ErrorKind::InvalidInput, m);
        let (AdapterType::Satip, Some(satip)) = (adapter.kind, adapter.satip.as_ref()) else {
            return Err(invalid(format!(
                "adapter {} is not a SAT>IP adapter",
                adapter.id
            )));
        };
        let credentials = credentials(satip).map_err(invalid)?;
        Ok(Self {
            settings: Settings {
                host: satip.host.clone(),
                port: satip.port,
                transport: satip.transport,
                credentials,
                timeout: Duration::from_secs(u64::from(satip.timeout_s.max(1))),
                label: format!("{}:{}", satip.host, satip.port),
            },
            source: satip.source,
            fe: satip.fe,
            runtime,
            abort,
        })
    }
}

fn credentials(satip: &Satip) -> Result<Option<Credentials>, String> {
    let Some(user) = &satip.username else {
        return Ok(None);
    };
    let password = match &satip.password {
        Some(p) => p
            .resolve()
            .map_err(|e| format!("satip.password: {e}"))?
            .into_owned(),
        None => String::new(),
    };
    Ok(Some(Credentials {
        user: user.clone(),
        password,
    }))
}

impl TunerBackend for SatipBackend {
    fn probe(&self) -> Vec<DeviceInfo> {
        // No discovery: the server is configured, and what it has is known once connected.
        Vec::new()
    }

    /// Connects to the server and checks that it speaks RTSP. Blocks the calling thread for
    /// at most the adapter's RTSP timeout; the thread must not belong to the runtime.
    fn open(&self, _dev: &DeviceRef) -> io::Result<Box<dyn Tuner>> {
        let link = Link::new();
        let (data_tx, data_rx) = mpsc::channel(session::QUEUE);
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let settings = self.settings.clone();
        let task_link = Arc::clone(&link);
        self.runtime.spawn(async move {
            match Session::connect(settings, task_link, data_tx).await {
                Ok(session) => {
                    let _ = ready_tx.send(Ok(()));
                    session.run(cmd_rx).await;
                }
                Err(err) => {
                    let _ = ready_tx.send(Err(err));
                }
            }
        });
        let timeout = self.settings.timeout + Duration::from_secs(1);
        wait(&ready_rx, timeout, &self.abort)?;
        Ok(Box::new(SatipTuner {
            info: FrontendInfo {
                name: format!("SAT>IP {}", self.settings.label),
                systems: vec![
                    DeliverySystem::DvbS,
                    DeliverySystem::DvbS2,
                    DeliverySystem::DvbT,
                    DeliverySystem::DvbT2,
                    DeliverySystem::DvbCAnnexA,
                ],
                frequency_min_khz: 0,
                frequency_max_khz: u64::from(u32::MAX),
            },
            cmd: cmd_tx,
            link,
            data: Some(data_rx),
            source: self.source,
            fe: self.fe,
            // SETUP and PLAY of one command, each with the RTSP timeout.
            timeout: self.settings.timeout * 2 + Duration::from_secs(1),
            abort: Arc::clone(&self.abort),
        }))
    }
}

/// Waits for the answer of the session task in slices, so that an adapter that stops is not
/// kept waiting for a server that does not answer.
fn wait<T>(
    rx: &std::sync::mpsc::Receiver<io::Result<T>>,
    timeout: Duration,
    abort: &AtomicBool,
) -> io::Result<T> {
    let deadline = Instant::now() + timeout;
    loop {
        match rx.recv_timeout(SLICE) {
            Ok(result) => return result,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if abort.load(Ordering::SeqCst) {
                    return Err(io::Error::new(
                        io::ErrorKind::Interrupted,
                        "adapter stopping",
                    ));
                }
                if Instant::now() >= deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "the SAT>IP server did not answer in time",
                    ));
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                return Err(io::Error::new(
                    io::ErrorKind::ConnectionAborted,
                    "the SAT>IP session task ended",
                ));
            }
        }
    }
}

/// One session on a SAT>IP server. Dropping it ends the session (`TEARDOWN`).
pub struct SatipTuner {
    info: FrontendInfo,
    cmd: mpsc::UnboundedSender<Cmd>,
    link: Arc<Link>,
    data: Option<mpsc::Receiver<Bytes>>,
    source: u8,
    fe: Option<u8>,
    timeout: Duration,
    abort: Arc<AtomicBool>,
}

impl std::fmt::Debug for SatipTuner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SatipTuner")
            .field("name", &self.info.name)
            .finish_non_exhaustive()
    }
}

impl SatipTuner {
    /// The counters of the session.
    #[must_use]
    pub fn stats(&self) -> &Stats {
        &self.link.stats
    }

    fn ask<T>(
        &self,
        make: impl FnOnce(std::sync::mpsc::Sender<io::Result<T>>) -> Cmd,
    ) -> io::Result<T> {
        let (tx, rx) = std::sync::mpsc::channel();
        self.cmd.send(make(tx)).map_err(|_| {
            io::Error::new(
                io::ErrorKind::ConnectionAborted,
                self.link
                    .dead()
                    .unwrap_or_else(|| "the SAT>IP session ended".to_owned()),
            )
        })?;
        wait(&rx, self.timeout, &self.abort)
    }

    fn lost(&self) -> Option<io::Error> {
        self.link
            .dead()
            .map(|reason| io::Error::new(io::ErrorKind::ConnectionAborted, reason))
    }
}

impl Tuner for SatipTuner {
    fn info(&self) -> &FrontendInfo {
        &self.info
    }

    fn sec(&mut self, _step: &SecStep) -> io::Result<()> {
        // The server drives the LNB and the switches.
        Ok(())
    }

    fn tune(&mut self, props: &TuneProps) -> io::Result<()> {
        let query = Query::from_props(props, self.source, self.fe)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e.to_string()))?
            .render();
        self.ask(|reply| Cmd::Tune { query, reply })
    }

    fn status(&mut self) -> io::Result<FeStatus> {
        match self.lost() {
            Some(err) => Err(err),
            None => Ok(self.link.fe_status()),
        }
    }

    fn signal(&mut self) -> io::Result<SignalReading> {
        match self.lost() {
            Some(err) => Err(err),
            None => Ok(self.link.reading()),
        }
    }

    fn apply_filters(&mut self, plan: &FilterPlan) -> io::Result<FilterOutcome> {
        let plan = plan.clone();
        self.ask(|reply| Cmd::Filters { plan, reply })
    }

    fn ts_reader(&mut self) -> io::Result<TsReader> {
        let rx = self
            .data
            .take()
            .ok_or_else(|| io::Error::other("the DVR of this tuner was already taken"))?;
        Ok(TsReader::new(RtpSource::new(rx, Arc::clone(&self.link))))
    }
}

/// The device a SAT>IP adapter shows up as in logs.
#[must_use]
pub fn device() -> DeviceRef {
    DEVICE
}
