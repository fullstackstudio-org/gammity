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

/// A resolver for the `input.resolve` tests of the drivers: answers request `n` (from 0)
/// with `answer(n)` and records the reason and status of every request.
pub struct Scripted {
    pub seen: std::sync::Mutex<Vec<(gammity_core::ResolveReason, Option<u16>)>>,
    answer: Box<dyn Fn(usize) -> gammity_core::ResolveOutcome + Send + Sync>,
}

impl Scripted {
    pub fn new(
        answer: impl Fn(usize) -> gammity_core::ResolveOutcome + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            seen: std::sync::Mutex::default(),
            answer: Box::new(answer),
        })
    }

    pub fn reasons(&self) -> Vec<gammity_core::ResolveReason> {
        self.seen.lock().unwrap().iter().map(|(r, _)| *r).collect()
    }
}

#[async_trait::async_trait]
impl gammity_core::InputResolver for Scripted {
    async fn resolve(&self, r: gammity_core::ResolveRequest) -> gammity_core::ResolveOutcome {
        let n = {
            let mut seen = self.seen.lock().unwrap();
            seen.push((r.reason, r.status));
            seen.len() - 1
        };
        (self.answer)(n)
    }
}

/// A resolved target with `credentials`, the strict address guard unless `any`.
pub fn target(
    url: &str,
    credentials: gammity_core::ResolvedCredentials,
    any: bool,
) -> gammity_core::ResolveOutcome {
    gammity_core::ResolveOutcome::Resolved(Arc::new(gammity_core::ResolvedTarget {
        url: url.to_owned(),
        mirrors: Vec::new(),
        headers: Vec::new(),
        credentials,
        valid_until: None,
        origin: gammity_core::TargetOrigin::Fresh,
        use_configured_credentials: false,
        credential_hosts: Vec::new(),
        guard: if any {
            gammity_core::AddressGuard::any()
        } else {
            gammity_core::AddressGuard::strict()
        },
    }))
}

/// The factory of `input` (which has `resolve`) of stream `news`, asking `resolver`.
pub fn bound(
    input: &gammity_config::model::Input,
    resolver: Arc<Scripted>,
) -> Arc<dyn SourceFactory> {
    gammity_input::factory_for_stream(
        "news",
        input,
        &gammity_core::AccessGate::default(),
        &gammity_core::ResolveGate::new(resolver),
    )
    .expect("factory")
}

/// Subscribes to a factory that is already shared.
pub fn subscribe_arc(
    registry: &SourceRegistry,
    factory: &Arc<dyn SourceFactory>,
) -> SourceSubscription {
    registry
        .subscribe(factory, Demand::all())
        .expect("subscribe")
}

/// The reason of the first `Failed` status within 10 s.
pub async fn failed_reason(sub: &SourceSubscription) -> String {
    let mut status = sub.status();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let SourceStatus::Failed { reason } = &*status.borrow_and_update() {
                return reason.clone();
            }
            status.changed().await.expect("status channel open");
        }
    })
    .await
    .expect("source did not fail")
}
