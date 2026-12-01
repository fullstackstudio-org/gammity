#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Mutex as StdMutex;

use gammity_config::model::{DrmScheme, OutputDrm};
use gammity_segment::cmaf::encrypt::ContentKey;

use super::super::http::FetchError;
use super::super::{DrmRegistry, ProviderSpec, RemoteProvider};
use super::*;

/// A provider that answers every period below 1000 with a key of its own (key = kid) and
/// nothing for the others; it logs the periods of every request.
#[derive(Debug, Default)]
struct Fake {
    asked: StdMutex<Vec<Vec<u64>>>,
}

#[async_trait::async_trait]
impl KeyFetcher for Fake {
    async fn fetch(&self, req: &KeyRequest) -> Result<Vec<(u64, PeriodKey)>, FetchError> {
        self.asked
            .lock()
            .unwrap()
            .push(req.periods.iter().map(|(p, _)| *p).collect());
        Ok(req
            .periods
            .iter()
            .filter(|(p, _)| *p < 1000)
            .map(|&(p, kid)| (p, PeriodKey::with_pssh_data(ContentKey::new(kid, kid), &[])))
            .collect())
    }
}

fn source(fake: &Arc<Fake>) -> Arc<ArchiveSource> {
    ArchiveSource::new(
        ArchiveSourceConfig {
            provider: "kms".into(),
            content_id: "news".into(),
            rotate_s: 600,
            scheme: Scheme::Cenc,
            systems: vec![DrmSystem::Widevine],
        },
        Arc::clone(fake) as Arc<dyn KeyFetcher>,
    )
}

async fn settle() {
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
}

#[tokio::test]
async fn a_past_period_gets_exactly_its_key_after_a_pending_answer() {
    let fake = Arc::new(Fake::default());
    let src = source(&fake);
    let first = src.key(7).unwrap_err();
    assert!(first.pending, "{first:?}");
    // Asked again while the fetch runs: still one fetch.
    assert!(src.key(7).unwrap_err().pending);
    settle().await;
    let key = src.key(7).unwrap();
    assert_eq!(
        key.kid(),
        &derive_kid("kms", "news", Scheme::Cenc, 600, 7),
        "the key of period 7, no other"
    );
    assert_eq!(*fake.asked.lock().unwrap(), vec![vec![7]]);
    // Cached: no new request.
    src.key(7).unwrap();
    assert_eq!(fake.asked.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_period_without_a_key_is_refused_never_replaced() {
    let fake = Arc::new(Fake::default());
    let src = source(&fake);
    src.key(5).unwrap_err();
    settle().await;
    src.key(5).unwrap();
    // Period 5000 has no key at the provider: refused, not answered with the key of 5.
    assert!(src.key(5000).unwrap_err().pending);
    settle().await;
    let e = src.key(5000).unwrap_err();
    assert!(!e.pending, "{e:?}");
    // And it is not asked again right away.
    let asked = fake.asked.lock().unwrap().len();
    src.key(5000).unwrap_err();
    settle().await;
    assert_eq!(fake.asked.lock().unwrap().len(), asked);
}

#[tokio::test]
async fn catch_up_never_moves_the_live_source() {
    let fake = Arc::new(Fake::default());
    let registry = DrmRegistry::default();
    registry.set_specs(
        vec![(
            "kms".into(),
            ProviderSpec::Remote(Ok(RemoteProvider {
                type_name: "cpix",
                fetcher: Arc::clone(&fake) as Arc<dyn KeyFetcher>,
                content_id: "{stream}".into(),
                max_stale: Duration::from_secs(60),
                systems: vec![gammity_config::model::DrmSystem::Widevine],
                fingerprint: 1,
            })),
        )],
        None,
    );
    let cfg: OutputDrm = serde_json::from_value(serde_json::json!({
        "provider": "kms", "systems": ["widevine"], "rotate_s": 0
    }))
    .unwrap();
    assert_eq!(cfg.scheme, DrmScheme::Cenc);
    let live = registry.encryptor(&cfg, "news", "dash").unwrap();
    let archive = registry.archive_encryptor(&cfg, "news", "dash").unwrap();
    assert!(!Arc::ptr_eq(&live, &archive));
    assert!(archive.has_derived_ivs());
    // Without rotation every period is period 0 for both; the archive asks with a request
    // of its own, and the live source keeps its single prefetch request.
    assert!(archive.prepare(0).is_err());
    for _ in 0..200 {
        settle().await;
        if archive.prepare(0).is_ok() && live.prepare(0).is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(
        archive.kid(0),
        live.kid(0),
        "the same key of the same period"
    );
    let asked = fake.asked.lock().unwrap().clone();
    assert!(asked.iter().all(|r| r == &vec![0]), "{asked:?}");

    // With rotation: catch-up of an old period is one request for that period alone; the
    // live source never prefetches around it (no request names the periods after it).
    fake.asked.lock().unwrap().clear();
    let cfg: OutputDrm = serde_json::from_value(serde_json::json!({
        "provider": "kms", "systems": ["widevine"], "rotate_s": 600
    }))
    .unwrap();
    let live = registry.encryptor(&cfg, "news", "dash").unwrap();
    let archive = registry.archive_encryptor(&cfg, "news", "dash").unwrap();
    assert!(archive.prepare(7).is_err());
    for _ in 0..200 {
        settle().await;
        if archive.prepare(7).is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(
        archive.kid(7),
        Some(derive_kid("kms", "news", Scheme::Cenc, 600, 7))
    );
    let asked = fake.asked.lock().unwrap().clone();
    assert!(asked.contains(&vec![7]), "{asked:?}");
    assert!(
        asked
            .iter()
            .all(|r| r == &vec![7] || !r.contains(&7) && !r.contains(&8)),
        "{asked:?}"
    );
    drop(live);
}
