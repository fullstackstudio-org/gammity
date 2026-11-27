//! Helpers shared by the integration tests.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use gammity_core::{
    Demand, RecvError, SourceFactory, SourceRegistry, SourceStatus, SourceSubscription, TaskTracker,
};
use gammity_ts::packet::{TS_PACKET_SIZE, TsPacket};
use gammity_ts::pcr::PCR_HZ;

/// The h264+aac SPTS fixture of the workspace.
pub fn fixture() -> Vec<u8> {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/h264_aac_spts.ts"
    );
    let data = std::fs::read(path).expect("fixture present");
    assert!(data.len().is_multiple_of(TS_PACKET_SIZE));
    data
}

/// Duration of a TS file measured from its first and last PCR (of the first PCR PID).
pub fn pcr_span(data: &[u8]) -> Duration {
    let mut pid = None;
    let mut first = None;
    let mut last = None;
    for raw in data.as_chunks::<TS_PACKET_SIZE>().0 {
        let p = TsPacket::new(raw);
        if let Some(pcr) = p.pcr()
            && pid.is_none_or(|x| x == p.pid())
        {
            pid = Some(p.pid());
            first.get_or_insert(pcr);
            last = Some(pcr);
        }
    }
    let ticks = last.unwrap().ticks_since(first.unwrap());
    Duration::from_secs_f64(ticks as f64 / PCR_HZ as f64)
}

pub fn registry() -> SourceRegistry {
    SourceRegistry::new(TaskTracker::new())
}

pub fn subscribe(registry: &SourceRegistry, factory: impl SourceFactory) -> SourceSubscription {
    let factory: Arc<dyn SourceFactory> = Arc::new(factory);
    registry
        .subscribe(&factory, Demand::all())
        .expect("subscribe")
}

/// Waits until the source reports `Running`.
pub async fn wait_running(sub: &SourceSubscription) {
    let mut status = sub.status();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if *status.borrow_and_update() == SourceStatus::Running {
                return;
            }
            status.changed().await.expect("status channel open");
        }
    })
    .await
    .expect("source did not reach Running");
}

/// Collects the bytes of published chunks until `want` bytes arrived; returns them together
/// with the arrival time of the first and the last chunk.
pub async fn collect(
    sub: &mut SourceSubscription,
    want: usize,
    timeout: Duration,
) -> (Vec<u8>, Option<Instant>, Option<Instant>) {
    let mut out = Vec::with_capacity(want);
    let (mut first, mut last) = (None, None);
    let deadline = tokio::time::Instant::now() + timeout;
    while out.len() < want {
        match tokio::time::timeout_at(deadline, sub.rx().recv()).await {
            Ok(Ok(chunk)) => {
                let now = Instant::now();
                first.get_or_insert(now);
                last = Some(now);
                out.extend_from_slice(chunk.data());
            }
            Ok(Err(RecvError::Lagged(n))) => panic!("test receiver lagged by {n}"),
            Ok(Err(RecvError::Closed)) => panic!("source bus closed"),
            Err(_) => break,
        }
    }
    (out, first, last)
}

/// A free loopback UDP port (bound and released again).
pub fn free_udp_port() -> u16 {
    let s = std::net::UdpSocket::bind("127.0.0.1:0").expect("bind");
    s.local_addr().expect("addr").port()
}
