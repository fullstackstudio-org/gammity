//! The SAT>IP client against the in-process fake server: setup, play, PID changes, keepalive,
//! teardown, a lost session, a refused tune, credentials, the signal from RTCP and RTP over
//! UDP and over TCP. Nothing here proves a real server: see docs/testing.md.

#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

use std::{
    collections::BTreeSet,
    io,
    sync::{Arc, atomic::AtomicBool},
    time::{Duration, Instant},
};

use gammity_config::model::Adapter;
use gammity_dvb::{
    DeviceRef, FeStatus, FilterOutcome, FilterPlan, SignalReading, TsReader, Tuner, TunerBackend,
    backend::satip::{
        SatipBackend,
        fake_server::{FakeSatipConfig, FakeSatipServer, ServedPids},
    },
    params::{TuneProps, prepare},
    testing::{MptsSpec, ProgramSpec, build_mpts, pids_of},
};

const DEV: DeviceRef = DeviceRef {
    adapter: 0,
    frontend: 0,
};

fn mpts() -> Vec<u8> {
    let mut spec = MptsSpec::new(vec![
        ProgramSpec::new(101, 0x100, &[(0x1B, 0x101), (0x0F, 0x102)]),
        ProgramSpec::new(102, 0x200, &[(0x1B, 0x201), (0x0F, 0x202)]),
    ]);
    spec.packets = 20_000;
    spec.bitrate_bps = 8_000_000;
    build_mpts(&spec)
}

async fn server(tweak: impl FnOnce(&mut FakeSatipConfig)) -> FakeSatipServer {
    let mut config = FakeSatipConfig::new(mpts());
    tweak(&mut config);
    FakeSatipServer::start(config).await.unwrap()
}

fn adapter(server: &FakeSatipServer, satip: serde_json::Value) -> Adapter {
    let mut section = serde_json::json!({ "host": "127.0.0.1", "port": server.port() });
    for (k, v) in satip.as_object().unwrap() {
        section[k] = v.clone();
    }
    serde_json::from_value(serde_json::json!({
        "id": "sat", "type": "satip", "satip": section,
        "tune": { "system": "dvbs2", "frequency_mhz": 11361.5, "polarization": "h",
                  "symbol_rate": 27500, "fec": "2/3", "modulation": "8psk",
                  "rolloff": "35", "pilot": "on" },
    }))
    .unwrap()
}

fn props(adapter: &Adapter) -> TuneProps {
    prepare(adapter).unwrap().props
}

const TUNE_QUERY: &str =
    "src=1&freq=11361.5&pol=h&ro=0.35&msys=dvbs2&mtype=8psk&plts=on&sr=27500&fec=23";

/// An opened tuner whose blocking calls run on the blocking pool.
struct Rig {
    tuner: Option<Box<dyn Tuner>>,
}

impl Rig {
    async fn open(adapter: &Adapter) -> io::Result<Self> {
        Self::open_with(adapter, Arc::new(AtomicBool::new(false))).await
    }

    async fn open_with(adapter: &Adapter, abort: Arc<AtomicBool>) -> io::Result<Self> {
        let backend =
            SatipBackend::for_adapter(adapter, tokio::runtime::Handle::current(), abort).unwrap();
        let tuner = tokio::task::spawn_blocking(move || backend.open(&DEV))
            .await
            .unwrap()?;
        Ok(Self { tuner: Some(tuner) })
    }

    async fn call<R: Send + 'static>(
        &mut self,
        f: impl FnOnce(&mut dyn Tuner) -> R + Send + 'static,
    ) -> R {
        let mut tuner = self.tuner.take().unwrap();
        let (tuner, result) = tokio::task::spawn_blocking(move || {
            let result = f(tuner.as_mut());
            (tuner, result)
        })
        .await
        .unwrap();
        self.tuner = Some(tuner);
        result
    }

    async fn tune(&mut self, props: TuneProps) -> io::Result<()> {
        self.call(move |t| t.tune(&props)).await
    }

    async fn filters(&mut self, plan: FilterPlan) -> io::Result<FilterOutcome> {
        self.call(move |t| t.apply_filters(&plan)).await
    }

    async fn status(&mut self) -> io::Result<FeStatus> {
        self.call(|t| t.status()).await
    }

    async fn signal(&mut self) -> io::Result<SignalReading> {
        self.call(|t| t.signal()).await
    }

    fn reader(&mut self) -> TsReader {
        self.tuner.as_mut().unwrap().ts_reader().unwrap()
    }

    fn close(&mut self) {
        self.tuner = None;
    }
}

fn plan(pids: &[u16]) -> FilterPlan {
    FilterPlan::from_pids(pids.iter().copied())
}

fn pid_set(pids: &[u16]) -> ServedPids {
    ServedPids::List(pids.iter().copied().collect())
}

async fn eventually(what: &str, timeout: Duration, mut f: impl FnMut() -> bool) {
    let start = Instant::now();
    while !f() {
        assert!(start.elapsed() < timeout, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Reads for `ms` milliseconds and returns the PIDs seen and the byte count.
async fn collect(reader: &mut TsReader, ms: u64) -> (BTreeSet<u16>, usize) {
    let end = Instant::now() + Duration::from_millis(ms);
    let mut pids = BTreeSet::new();
    let mut total = 0;
    let mut buf = vec![0u8; 32 * 1024];
    while let Ok(Ok(n)) = tokio::time::timeout(
        end.saturating_duration_since(Instant::now())
            .max(Duration::from_millis(1)),
        reader.read(&mut buf),
    )
    .await
    {
        assert_eq!(n % 188, 0, "whole TS packets only");
        pids.extend(pids_of(&buf[..n]));
        total += n;
        if Instant::now() >= end {
            break;
        }
    }
    (pids, total)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn setup_play_and_the_filtered_stream_over_udp() {
    let server = server(|_| {}).await;
    let adapter = adapter(&server, serde_json::json!({}));
    let mut rig = Rig::open(&adapter).await.unwrap();
    // The device before the tune: no PIDs wanted yet, nothing set up on the server.
    rig.filters(plan(&[0x00, 0x11, 0x100, 0x101]))
        .await
        .unwrap();
    assert_eq!(server.sessions(), 0, "the plan waits for the tune");
    rig.tune(props(&adapter)).await.unwrap();

    // SETUP with the exact query, then PLAY with the plan.
    assert_eq!(server.tunes(), [TUNE_QUERY]);
    let requests = server.requests();
    assert_eq!(requests[0], "OPTIONS *");
    assert!(
        requests[1].starts_with(&format!(
            "SETUP rtsp://127.0.0.1:{}/?src=1&freq=11361.5",
            server.port()
        )),
        "{requests:?}"
    );
    assert!(
        requests[2].ends_with("/stream=1?pids=0,17,256,257"),
        "{requests:?}"
    );
    assert_eq!(server.served_pids(), Some(pid_set(&[0, 17, 256, 257])));

    let mut reader = rig.reader();
    let (pids, bytes) = collect(&mut reader, 400).await;
    assert!(bytes > 100_000, "{bytes} bytes");
    assert_eq!(pids, [0, 17, 256, 257].into_iter().collect());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_same_over_tcp_interleaved() {
    let server = server(|_| {}).await;
    let adapter = adapter(&server, serde_json::json!({ "transport": "tcp" }));
    let mut rig = Rig::open(&adapter).await.unwrap();
    rig.filters(plan(&[0x00, 0x200])).await.unwrap();
    rig.tune(props(&adapter)).await.unwrap();
    let mut reader = rig.reader();
    let (pids, bytes) = collect(&mut reader, 400).await;
    assert!(bytes > 2_000, "{bytes} bytes");
    assert_eq!(pids, [0, 0x200].into_iter().collect());
    // Lock and signal come from the interleaved RTCP channel.
    eventually(
        "lock from the RTCP APP packet",
        Duration::from_secs(3),
        || server.served_pids().is_some(),
    )
    .await;
    loop {
        if rig.status().await.unwrap().lock {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let reading = rig.signal().await.unwrap();
    assert_eq!(reading.signal_pct, Some(78.0));
    assert_eq!(reading.snr_pct, Some(100.0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pid_changes_send_the_difference() {
    let server = server(|_| {}).await;
    let adapter = adapter(&server, serde_json::json!({}));
    let mut rig = Rig::open(&adapter).await.unwrap();
    rig.filters(plan(&[0, 17])).await.unwrap();
    rig.tune(props(&adapter)).await.unwrap();
    let mut reader = rig.reader();

    rig.filters(plan(&[0, 17, 0x100, 0x101])).await.unwrap();
    assert!(
        server
            .requests()
            .last()
            .unwrap()
            .ends_with("?addpids=256,257")
    );
    assert_eq!(server.served_pids(), Some(pid_set(&[0, 17, 256, 257])));

    rig.filters(plan(&[0, 0x200])).await.unwrap();
    assert!(
        server
            .requests()
            .last()
            .unwrap()
            .ends_with("?addpids=512&delpids=17,256,257")
    );
    assert_eq!(server.served_pids(), Some(pid_set(&[0, 512])));

    // The same plan again is no request at all.
    let before = server.requests().len();
    rig.filters(plan(&[0, 0x200])).await.unwrap();
    assert_eq!(server.requests().len(), before);

    // The whole TS and back.
    rig.filters(FilterPlan::WholeTs).await.unwrap();
    assert!(server.requests().last().unwrap().ends_with("?pids=all"));
    assert_eq!(server.served_pids(), Some(ServedPids::All));
    let (pids, _) = collect(&mut reader, 300).await;
    assert!(pids.len() > 5, "{pids:x?}");
    rig.filters(plan(&[0, 0x100])).await.unwrap();
    assert!(server.requests().last().unwrap().ends_with("?pids=0,256"));
    // Data queued before the change drains first.
    let allowed: BTreeSet<u16> = [0, 0x100].into_iter().collect();
    let start = Instant::now();
    loop {
        let (pids, _) = collect(&mut reader, 200).await;
        if !pids.is_empty() && pids.is_subset(&allowed) {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(5), "{pids:x?}");
    }

    // Nothing at all.
    rig.filters(FilterPlan::none()).await.unwrap();
    assert!(server.requests().last().unwrap().ends_with("?pids=none"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retune_is_a_play_with_the_new_query_on_the_session() {
    let server = server(|_| {}).await;
    let adapter = adapter(&server, serde_json::json!({ "fe": 2 }));
    let mut rig = Rig::open(&adapter).await.unwrap();
    rig.filters(plan(&[0, 17])).await.unwrap();
    rig.tune(props(&adapter)).await.unwrap();
    assert_eq!(server.tunes().len(), 1);
    assert!(server.tunes()[0].starts_with("src=1&fe=2&freq=11361.5&"));

    let other: Adapter = serde_json::from_value(serde_json::json!({
        "id": "sat", "type": "satip", "satip": { "host": "127.0.0.1", "fe": 2 },
        "tune": { "system": "dvbs2", "frequency_mhz": 12188, "polarization": "v",
                  "symbol_rate": 30000 },
    }))
    .unwrap();
    rig.tune(props(&other)).await.unwrap();
    assert_eq!(server.sessions(), 1, "the same session");
    assert_eq!(server.requests_of("SETUP").len(), 1);
    let query = "src=1&fe=2&freq=12188&pol=v&msys=dvbs2&sr=30000";
    assert_eq!(server.tunes()[1], query);
    assert_eq!(server.current_query().unwrap(), query);
    // The PIDs travel with the retune.
    assert!(server.requests().last().unwrap().ends_with("&pids=0,17"));
    assert_eq!(server.served_pids(), Some(pid_set(&[0, 17])));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn keepalive_is_options_on_the_session_and_teardown_ends_it() {
    // The shortest session timeout the client accepts is 5 s: a keepalive every 2 s.
    let server = server(|c| c.session_timeout_s = 5).await;
    let adapter = adapter(&server, serde_json::json!({}));
    let mut rig = Rig::open(&adapter).await.unwrap();
    rig.filters(plan(&[0])).await.unwrap();
    rig.tune(props(&adapter)).await.unwrap();
    let keepalives = |s: &FakeSatipServer| {
        s.requests_of("OPTIONS")
            .iter()
            .filter(|r| r.contains("/stream="))
            .count()
    };
    assert_eq!(keepalives(&server), 0);
    eventually("a keepalive", Duration::from_secs(5), || {
        keepalives(&server) >= 1
    })
    .await;
    assert_eq!(server.sessions(), 1);
    assert!(rig.status().await.is_ok());

    rig.close();
    eventually("the teardown", Duration::from_secs(3), || {
        server.sessions() == 0
    })
    .await;
    assert_eq!(server.requests_of("TEARDOWN").len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_forgotten_session_is_found_by_the_keepalive() {
    let server = server(|c| c.session_timeout_s = 5).await;
    let adapter = adapter(&server, serde_json::json!({}));
    let mut rig = Rig::open(&adapter).await.unwrap();
    rig.filters(plan(&[0])).await.unwrap();
    rig.tune(props(&adapter)).await.unwrap();
    assert!(rig.status().await.is_ok());
    server.forget_sessions();
    let start = Instant::now();
    let err = loop {
        match rig.status().await {
            Ok(_) => {
                assert!(start.elapsed() < Duration::from_secs(6), "never noticed");
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(err) => break err,
        }
    };
    assert_eq!(err.kind(), io::ErrorKind::ConnectionAborted);
    assert!(err.to_string().contains("session"), "{err}");
    // Every later call says the same, and the reader ends with the reason.
    assert!(rig.signal().await.is_err());
    let mut reader = rig.reader();
    let mut buf = vec![0u8; 4096];
    let err = loop {
        match reader.read(&mut buf).await {
            Ok(_) => continue,
            Err(err) => break err,
        }
    };
    assert_eq!(err.kind(), io::ErrorKind::ConnectionAborted);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dropped_connection_ends_the_tuner_at_once() {
    let server = server(|_| {}).await;
    let adapter = adapter(&server, serde_json::json!({}));
    let mut rig = Rig::open(&adapter).await.unwrap();
    rig.filters(plan(&[0])).await.unwrap();
    rig.tune(props(&adapter)).await.unwrap();
    server.drop_connections();
    let start = Instant::now();
    loop {
        if rig.status().await.is_err() {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(3), "not noticed");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let err = rig.filters(plan(&[0, 1])).await.unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::ConnectionAborted);
    // A new tuner on the same server works.
    let mut again = Rig::open(&adapter).await.unwrap();
    again.filters(plan(&[0])).await.unwrap();
    again.tune(props(&adapter)).await.unwrap();
    assert_eq!(server.sessions(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_tune_carries_the_reason_of_the_server() {
    let server = server(|c| c.refuse_tune = Some((404, "Not Found".to_owned()))).await;
    let adapter = adapter(&server, serde_json::json!({}));
    let mut rig = Rig::open(&adapter).await.unwrap();
    rig.filters(plan(&[0])).await.unwrap();
    let err = rig.tune(props(&adapter)).await.unwrap_err();
    assert!(
        err.to_string().contains("refused the tune: 404 Not Found"),
        "{err}"
    );
    assert_eq!(server.sessions(), 0);
    // The connection is fine: once the server accepts, the same tuner tunes.
    server.refuse_tunes(None);
    rig.tune(props(&adapter)).await.unwrap();
    assert_eq!(server.sessions(), 1);
    // A refused retune leaves the session as it is.
    server.refuse_tunes(Some((503, "Service Unavailable")));
    let err = rig.tune(props(&adapter)).await.unwrap_err();
    assert!(err.to_string().contains("503 Service Unavailable"), "{err}");
    assert_eq!(server.sessions(), 1);
    assert!(rig.status().await.is_ok());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_free_frontend_is_a_refusal() {
    let server = server(|c| c.frontends = 1).await;
    let adapter = adapter(&server, serde_json::json!({}));
    let mut first = Rig::open(&adapter).await.unwrap();
    first.filters(plan(&[0])).await.unwrap();
    first.tune(props(&adapter)).await.unwrap();
    let mut second = Rig::open(&adapter).await.unwrap();
    second.filters(plan(&[0])).await.unwrap();
    let err = second.tune(props(&adapter)).await.unwrap_err();
    assert!(err.to_string().contains("503 Service Unavailable"), "{err}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tuning_without_a_satip_query_is_refused_before_it_is_sent() {
    let server = server(|_| {}).await;
    let adapter = adapter(&server, serde_json::json!({}));
    let mut rig = Rig::open(&adapter).await.unwrap();
    let wrong: Adapter = serde_json::from_value(serde_json::json!({
        "id": "sat", "type": "satip", "satip": { "host": "127.0.0.1" },
        "tune": { "system": "dvbs2", "frequency_mhz": 11778, "polarization": "v",
                  "symbol_rate": 27500, "fec": "1/4" },
    }))
    .unwrap();
    let err = rig.tune(props(&wrong)).await.unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    assert!(err.to_string().contains("code rate 1/4"), "{err}");
    assert!(server.requests_of("SETUP").is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn credentials_are_sent_when_the_server_asks() {
    let server = server(|c| c.credentials = Some(("tv".to_owned(), "s3cret".to_owned()))).await;

    // No credentials configured: a readable refusal.
    let anonymous = adapter(&server, serde_json::json!({}));
    let err = Rig::open(&anonymous).await.err().unwrap();
    assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    assert!(err.to_string().contains("asks for credentials"), "{err}");

    // Wrong credentials.
    let wrong = adapter(
        &server,
        serde_json::json!({ "username": "tv", "password": "nope" }),
    );
    let err = Rig::open(&wrong).await.err().unwrap();
    assert!(err.to_string().contains("refused the credentials"), "{err}");

    // Right ones: every request after the challenge carries them.
    let right = adapter(
        &server,
        serde_json::json!({ "username": "tv", "password": "s3cret" }),
    );
    let mut rig = Rig::open(&right).await.unwrap();
    rig.filters(plan(&[0])).await.unwrap();
    rig.tune(props(&right)).await.unwrap();
    assert_eq!(server.sessions(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_that_cannot_be_reached_is_a_readable_error() {
    // A port nothing listens on.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let adapter: Adapter = serde_json::from_value(serde_json::json!({
        "id": "sat", "type": "satip", "satip": { "host": "127.0.0.1", "port": port },
        "tune": { "system": "dvbt", "frequency_mhz": 474 },
    }))
    .unwrap();
    let err = Rig::open(&adapter).await.err().unwrap();
    assert_eq!(err.kind(), io::ErrorKind::ConnectionRefused);
    assert!(
        err.to_string()
            .contains("cannot connect to the SAT>IP server 127.0.0.1"),
        "{err}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_silent_server_times_out_and_an_abort_cuts_the_wait_short() {
    // Accepts the connection and never answers.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = listener.accept().await {
            held.push(stream);
        }
    });
    let adapter: Adapter = serde_json::from_value(serde_json::json!({
        "id": "sat", "type": "satip", "satip": { "host": "127.0.0.1", "port": port, "timeout_s": 1 },
        "tune": { "system": "dvbt", "frequency_mhz": 474 },
    }))
    .unwrap();
    let start = Instant::now();
    let err = Rig::open(&adapter).await.err().unwrap();
    assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    assert!(start.elapsed() < Duration::from_secs(4));

    let abort = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&abort);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        flag.store(true, std::sync::atomic::Ordering::SeqCst);
    });
    let start = Instant::now();
    let err = Rig::open_with(&adapter, abort).await.err().unwrap();
    assert_eq!(err.kind(), io::ErrorKind::Interrupted);
    assert!(
        start.elapsed() < Duration::from_millis(900),
        "{:?}",
        start.elapsed()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_that_refuses_pid_lists_makes_the_adapter_fall_back_to_the_whole_ts() {
    let server = server(|c| c.max_pids = Some(3)).await;
    let adapter = adapter(&server, serde_json::json!({}));
    let mut rig = Rig::open(&adapter).await.unwrap();
    rig.filters(plan(&[0, 17])).await.unwrap();
    rig.tune(props(&adapter)).await.unwrap();
    let outcome = rig.filters(plan(&[0, 17, 100, 101, 102])).await.unwrap();
    assert_eq!(outcome.rejected, [0, 17, 100, 101, 102]);
    assert_eq!(server.served_pids(), Some(pid_set(&[0, 17])), "unchanged");
    let outcome = rig.filters(FilterPlan::WholeTs).await.unwrap();
    assert!(outcome.is_complete());
    assert_eq!(server.served_pids(), Some(ServedPids::All));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_signal_follows_the_reports() {
    let server = server(|c| {
        c.lock = false;
        c.level = 40;
        c.quality = 3;
    })
    .await;
    let adapter = adapter(&server, serde_json::json!({}));
    let mut rig = Rig::open(&adapter).await.unwrap();
    rig.filters(plan(&[0])).await.unwrap();
    rig.tune(props(&adapter)).await.unwrap();

    // Signal without lock.
    let start = Instant::now();
    loop {
        let status = rig.status().await.unwrap();
        if status.signal {
            assert!(!status.lock);
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(3));
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let reading = rig.signal().await.unwrap();
    assert_eq!(reading.signal_pct, Some(16.0));
    assert_eq!(reading.snr_pct, Some(20.0));
    assert_eq!(
        (reading.signal_dbm, reading.snr_db, reading.ber),
        (None, None, None)
    );

    // Lock.
    server.set_lock(true);
    server.set_level(255);
    loop {
        let status = rig.status().await.unwrap();
        if status.lock {
            assert_eq!(
                status.bits(),
                ["signal", "carrier", "viterbi", "sync", "lock"]
            );
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(5));
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(rig.signal().await.unwrap().signal_pct, Some(100.0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_without_rtcp_counts_data_as_lock() {
    let server = server(|c| c.rtcp_interval = None).await;
    let adapter = adapter(&server, serde_json::json!({}));
    let mut rig = Rig::open(&adapter).await.unwrap();
    rig.filters(plan(&[0, 17])).await.unwrap();
    rig.tune(props(&adapter)).await.unwrap();
    assert!(!rig.status().await.unwrap().lock, "no data yet");
    let mut reader = rig.reader();
    let (_, bytes) = collect(&mut reader, 300).await;
    assert!(bytes > 0);
    // Lock by data only after a grace period without any report.
    assert!(!rig.status().await.unwrap().lock);
    let start = Instant::now();
    while !rig.status().await.unwrap().lock {
        let _ = collect(&mut reader, 100).await;
        assert!(start.elapsed() < Duration::from_secs(6), "never locked");
    }
}
