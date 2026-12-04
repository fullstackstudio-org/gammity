//! SRT bonding gammity to gammity: stream `src` pushes with a bonded SRT caller output over
//! two loopback paths, each through a UDP proxy; stream `dst` takes it with a bonded SRT
//! listener input and sends it on over UDP to the test. One path is cut (100 % loss in both
//! directions) while the stream runs:
//!
//! - `broadcast`: not a single packet may go missing (no continuity error on the input, no
//!   gap in the UDP output), and the status shows the cut path as no longer active;
//! - `backup`: the stream fails over to the standby path and keeps flowing.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gammity::engine::Engine;
use gammity_config::ConfigStore;
use gammity_core::{BondPathState, BondSnapshot, StreamId, TaskTracker};
use tokio::net::UdpSocket;

const TS: usize = 188;

fn free_udp_port() -> u16 {
    std::net::UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn fixture(name: &str) -> String {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name)
        .display()
        .to_string()
}

/// A UDP proxy for one path; `cut` drops everything in both directions.
async fn proxy(target: SocketAddr) -> (u16, Arc<AtomicBool>) {
    let front = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let back = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    back.connect(target).await.unwrap();
    let port = front.local_addr().unwrap().port();
    let cut = Arc::new(AtomicBool::new(false));
    let client: Arc<Mutex<Option<SocketAddr>>> = Arc::default();
    {
        let (front, back, cut, client) = (
            Arc::clone(&front),
            Arc::clone(&back),
            Arc::clone(&cut),
            Arc::clone(&client),
        );
        tokio::spawn(async move {
            let mut buf = vec![0u8; 2048];
            loop {
                let Ok((n, from)) = front.recv_from(&mut buf).await else {
                    continue;
                };
                *client.lock().unwrap() = Some(from);
                if !cut.load(Ordering::Relaxed) {
                    let _ = back.send(&buf[..n]).await;
                }
            }
        });
    }
    {
        let cut = Arc::clone(&cut);
        tokio::spawn(async move {
            let mut buf = vec![0u8; 2048];
            loop {
                // A datagram sent before the target listens draws an ICMP "port unreachable",
                // which a connected UDP socket reports on its next receive: not fatal.
                let Ok(n) = back.recv(&mut buf).await else {
                    continue;
                };
                let to = *client.lock().unwrap();
                if let Some(to) = to
                    && !cut.load(Ordering::Relaxed)
                {
                    let _ = front.send_to(&buf[..n], to).await;
                }
            }
        });
    }
    (port, cut)
}

/// What the UDP receiver of `dst` saw.
#[derive(Debug, Default)]
struct Seen {
    packets: u64,
    last_cc: HashMap<u16, u8>,
    cc_errors: u64,
    last_at: Option<Instant>,
    max_gap: Duration,
}

impl Seen {
    fn datagram(&mut self, data: &[u8], now: Instant) {
        if let Some(last) = self.last_at {
            self.max_gap = self.max_gap.max(now - last);
        }
        self.last_at = Some(now);
        for p in data.chunks(TS) {
            if p.len() != TS || p[0] != 0x47 {
                continue;
            }
            self.packets += 1;
            let pid = (u16::from(p[1] & 0x1F) << 8) | u16::from(p[2]);
            if pid == 0x1FFF || (p[3] >> 4) & 0x1 == 0 {
                continue;
            }
            let cc = p[3] & 0x0F;
            if let Some(last) = self.last_cc.insert(pid, cc)
                && cc != (last + 1) & 0x0F
                && cc != last
            {
                self.cc_errors += 1;
            }
        }
    }
}

async fn receiver() -> (u16, Arc<Mutex<Seen>>) {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let port = socket.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Seen::default()));
    let s = Arc::clone(&seen);
    tokio::spawn(async move {
        let mut buf = vec![0u8; 65536];
        while let Ok(n) = socket.recv(&mut buf).await {
            s.lock().unwrap().datagram(&buf[..n], Instant::now());
        }
    });
    (port, seen)
}

struct Setup {
    engine: Engine,
    cuts: Vec<Arc<AtomicBool>>,
    seen: Arc<Mutex<Seen>>,
    _dir: PathBuf,
}

async fn setup(mode: &str) -> Setup {
    if std::env::var_os("BOND_LOG").is_some() {
        let _ = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::DEBUG)
            .with_test_writer()
            .try_init();
    }
    let listen = [free_udp_port(), free_udp_port()];
    let mut proxies = Vec::new();
    for p in listen {
        proxies.push(proxy(SocketAddr::from(([127, 0, 0, 1], p))).await);
    }
    let (out_port, seen) = receiver().await;
    let config = format!(
        r#"{{ "version": 1, "streams": [
            {{ "id": "src",
               "inputs": [{{ "type": "file", "id": "f", "path": "{file}" }}],
               "outputs": [{{ "type": "srt", "id": "bond", "mode": "caller", "bonding": "{mode}",
                   "latency_ms": 300, "connect_timeout_s": 2,
                   "paths": [ {{ "host": "127.0.0.1", "port": {p0}, "weight": 10 }},
                              {{ "host": "127.0.0.1", "port": {p1}, "weight": 5 }} ] }}] }},
            {{ "id": "dst",
               "inputs": [{{ "type": "srt", "id": "bond", "mode": "listener", "bonding": "{mode}",
                   "latency_ms": 300, "timeout_s": 10,
                   "paths": [ {{ "host": "127.0.0.1", "port": {l0} }},
                              {{ "host": "127.0.0.1", "port": {l1} }} ] }}],
               "outputs": [{{ "type": "udp", "id": "u", "address": "127.0.0.1", "port": {out_port} }}] }}
        ] }}"#,
        file = fixture("h264_aac_spts.ts"),
        p0 = proxies[0].0,
        p1 = proxies[1].0,
        l0 = listen[0],
        l1 = listen[1],
    );
    let dir =
        std::env::temp_dir().join(format!("gammity-srt-bonding-{mode}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("gammity.json");
    std::fs::write(&path, config).unwrap();
    let store = ConfigStore::open(&path).expect("open");
    let mut engine = Engine::new(store.boot_settings(), TaskTracker::new());
    engine.apply(store.config()).await;
    Setup {
        engine,
        cuts: proxies.into_iter().map(|(_, cut)| cut).collect(),
        seen,
        _dir: dir,
    }
}

fn input_bond(engine: &Engine) -> Option<BondSnapshot> {
    let streams = engine.runtime().streams();
    let dst = streams.get(&StreamId::new("dst"))?;
    dst.inputs[0].factory.as_ref()?.bond_report()?.get()
}

fn output_bond(engine: &Engine) -> Option<BondSnapshot> {
    let src = engine.view().stream(&StreamId::new("src"))?;
    src.outputs
        .iter()
        .find(|o| o.id.as_str() == "bond")?
        .stats
        .bond
        .get()
}

fn input_cc_errors(engine: &Engine) -> u64 {
    let streams = engine.runtime().streams();
    streams
        .get(&StreamId::new("dst"))
        .and_then(|s| {
            s.inputs[0]
                .analyzer
                .as_ref()
                .map(|a| a.snapshot().cc_errors)
        })
        .unwrap_or(0)
}

fn states(b: Option<&BondSnapshot>) -> Vec<BondPathState> {
    b.map(|b| b.paths.iter().map(|p| p.state).collect())
        .unwrap_or_default()
}

/// Waits until both paths are up on both sides and data flows.
async fn wait_up(s: &Setup) {
    let up = |st: Vec<BondPathState>| {
        st.len() == 2
            && st
                .iter()
                .all(|p| matches!(p, BondPathState::Active | BondPathState::Standby))
    };
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let i = input_bond(&s.engine);
        let o = output_bond(&s.engine);
        if up(states(i.as_ref())) && up(states(o.as_ref())) && s.seen.lock().unwrap().packets > 2000
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "paths never came up: input {:?}, output {:?}, {} packets out",
            states(i.as_ref()),
            states(o.as_ref()),
            s.seen.lock().unwrap().packets
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn broadcast_bonding_has_no_gap_when_a_path_is_cut() {
    let mut s = setup("broadcast").await;
    wait_up(&s).await;
    // Settle, then measure from a clean point.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let cc_before = input_cc_errors(&s.engine);
    let (out_cc_before, packets_before) = {
        let seen = s.seen.lock().unwrap();
        (seen.cc_errors, seen.packets)
    };
    {
        let mut seen = s.seen.lock().unwrap();
        seen.max_gap = Duration::ZERO;
    }
    s.cuts[0].store(true, Ordering::Relaxed);
    tokio::time::sleep(Duration::from_secs(6)).await;

    let cc_after = input_cc_errors(&s.engine);
    let (out_cc_after, max_gap, packets) = {
        let seen = s.seen.lock().unwrap();
        (seen.cc_errors, seen.max_gap, seen.packets)
    };
    assert_eq!(cc_after, cc_before, "continuity errors on the input");
    assert_eq!(
        out_cc_after, out_cc_before,
        "continuity errors in the output"
    );
    assert!(max_gap < Duration::from_millis(250), "gap of {max_gap:?}");
    // The fixture runs at about 200 kbit/s: some 130 packets a second.
    assert!(
        packets > packets_before + 500,
        "{packets_before} -> {packets} packets"
    );
    // The other path carries on; libsrt gives the cut one up after its idle timeout and 16
    // timer expirations (some seconds), and the status shows that.
    let o = states(output_bond(&s.engine).as_ref());
    assert_eq!(o.get(1), Some(&BondPathState::Active), "{o:?}");
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let o = states(output_bond(&s.engine).as_ref());
        if o.first() != Some(&BondPathState::Active) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the cut path stays active: {o:?}"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    s.engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn backup_bonding_fails_over_when_the_main_path_is_cut() {
    let mut s = setup("backup").await;
    wait_up(&s).await;
    // Path 1 (weight 10) carries. libsrt may run the standby path alongside it for a while
    // (it activates it whenever the main path looks unstable, as a sparse stream can).
    let o = states(output_bond(&s.engine).as_ref());
    assert_eq!(o.first(), Some(&BondPathState::Active), "{o:?}");
    let before = s.seen.lock().unwrap().packets;
    {
        let mut seen = s.seen.lock().unwrap();
        seen.max_gap = Duration::ZERO;
    }
    s.cuts[0].store(true, Ordering::Relaxed);
    tokio::time::sleep(Duration::from_secs(5)).await;
    let (after, max_gap) = {
        let seen = s.seen.lock().unwrap();
        (seen.packets, seen.max_gap)
    };
    assert!(after > before + 400, "no failover: {before} -> {after}");
    let o = states(output_bond(&s.engine).as_ref());
    assert_eq!(o.get(1), Some(&BondPathState::Active), "{o:?}");
    eprintln!("backup failover: largest gap in the output {max_gap:?}");
    assert!(max_gap < Duration::from_secs(1), "gap of {max_gap:?}");
    s.engine.shutdown().await;
}
