//! Tests of the `subscribers` backend: every refusal reason, precedence behind the policy's
//! address and country steps, the connection limit over the session lifecycle, re-checks.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gammity_config::ConfigStore;
use gammity_config::model::Cidr;
use gammity_core::access::{AccessGate, DenyKind};
use gammity_core::session::{NewSession, SessionGuard, SessionProtocol};
use gammity_core::{OutputId, StreamId};
use tokio_util::sync::CancellationToken;

use super::*;
use crate::auth::play_policy::PolicyDecider;
use crate::geoip::GeoIp;
use crate::geoip::testdb::{build, nets_a};
use crate::subscribers::tests::temp_dir;
use crate::subscribers::{NewSubscriber, SubscriberPatch};

const STREAM: &str = r#"{ "id": "s1", "packages": ["gold"],
    "inputs": [{ "type": "udp", "id": "i", "address": "239.0.0.1", "port": 1234 }] }"#;
const BARE: &str = r#"{ "id": "free", "inputs": [{ "type": "udp", "id": "i", "address": "239.0.0.2", "port": 1234 }] }"#;

/// A subscriber store with the subscribers `ann` (password `pw-ann`, package `gold`, limit
/// `limit`) and `bob` (`*`, unlimited), a session registry whose gate is the real policy
/// decider over `policy` (the `auth.play` policy, which names the backend `subs`), and the
/// backend state attached to both.
struct Fixture {
    access: SubscriberAccess,
    store: Arc<SubscriberStore>,
    sessions: SessionRegistry,
    config: ConfigStore,
    ann: u64,
    dirs: Vec<PathBuf>,
    root: CancellationToken,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for dir in &self.dirs {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

fn config_json(policy: &str, on_limit: &str, extra_settings: &str) -> String {
    format!(
        r#"{{ "version": 1 {extra_settings},
            "subscribers": {{ "enabled": true, "on_limit": "{on_limit}", "recheck_s": 1 }},
            "auth": {{ "login_rate_limit": 5,
                "backends": [{{ "type": "subscribers", "id": "subs" }}],
                "play": {policy} }},
            "streams": [{STREAM}, {BARE}] }}"#
    )
}

async fn fixture_with(limit: u32, on_limit: &str, policy: &str, geo: bool) -> Fixture {
    let config_dir = temp_dir("access-config");
    let settings = if geo {
        std::fs::write(config_dir.join("c.mmdb"), build(&nets_a(), 6, 1)).unwrap();
        r#", "settings": { "geoip": { "database": "c.mmdb" } }"#
    } else {
        ""
    };
    std::fs::write(
        config_dir.join("gammity.json"),
        config_json(policy, on_limit, settings),
    )
    .unwrap();
    let config = ConfigStore::open(config_dir.join("gammity.json")).unwrap();
    let store_dir = temp_dir("access-store");
    let store = SubscriberStore::open(&store_dir).unwrap();
    let mut ann = NewSubscriber::new("ann", "pw-ann");
    ann.packages = vec!["gold".into()];
    ann.max_connections = limit;
    let ann = store.create(ann).await.unwrap().id;
    let mut bob = NewSubscriber::new("bob", "pw-bob");
    bob.packages = vec!["*".into()];
    bob.max_connections = 0;
    store.create(bob).await.unwrap();
    let slot = SubscriberSlot::new();
    slot.set(Some(store));
    let store = slot.get().unwrap();
    let sessions = SessionRegistry::new();
    let access = SubscriberAccess::new();
    access.attach(slot, &sessions);
    let mut decider = PolicyDecider::new(config.clone()).with_subscribers(access.clone());
    if geo {
        let g = GeoIp::new(config.clone());
        g.refresh().await;
        decider = decider.with_geoip(g);
    }
    sessions.access().set(Arc::new(decider));
    Fixture {
        access,
        store,
        sessions,
        config,
        ann,
        dirs: vec![config_dir, store_dir],
        root: CancellationToken::new(),
    }
}

async fn fixture(limit: u32, on_limit: &str) -> Fixture {
    fixture_with(limit, on_limit, r#"{ "backend": "subs" }"#, false).await
}

fn http(user: &str, password: &str, ip: &str) -> AccessRequest {
    let mut r = AccessRequest::new(
        StreamId::new("s1"),
        OutputId::new("http"),
        AccessProtocol::HttpTs,
    );
    r.ip = Some(ip.parse().unwrap());
    r.user_agent = Some("Lavf/61".into());
    r.query = vec![
        ("username".into(), user.into()),
        ("password".into(), password.into()),
    ];
    r
}

fn hls(ua: &str) -> AccessRequest {
    let mut r = http("ann", "pw-ann", "192.0.2.10");
    r.protocol = AccessProtocol::Hls;
    r.output = OutputId::new("hls");
    r.user_agent = Some(ua.into());
    r
}

impl Fixture {
    fn gate(&self) -> &AccessGate {
        self.sessions.access()
    }

    async fn decide(&self, r: &AccessRequest) -> Decision {
        self.gate().decide(r).await
    }

    /// Opens the session an admitted `r` leads to, as the outputs do.
    fn open(&self, r: &AccessRequest, user: Option<&str>) -> SessionGuard {
        let protocol = match r.protocol {
            AccessProtocol::Hls => SessionProtocol::Hls,
            AccessProtocol::Dash => SessionProtocol::Dash,
            AccessProtocol::Srt => SessionProtocol::Srt,
            _ => SessionProtocol::HttpTs,
        };
        self.sessions
            .open(
                NewSession {
                    stream: r.stream.clone(),
                    output: r.output.clone(),
                    remote: r.ip.map(|ip| std::net::SocketAddr::new(ip, 40_000)),
                    user_agent: r.user_agent.clone(),
                    protocol,
                    peer_info: None,
                    user: user.map(str::to_owned),
                    query: Vec::new(),
                    parent_cancel: self.root.clone(),
                },
                None,
            )
            .unwrap()
    }

    /// Admits `r` (asserting it) and opens its session.
    async fn connect(&self, r: &AccessRequest) -> SessionGuard {
        let d = self.decide(r).await;
        assert!(d.allow, "refused: {:?}", d.reason);
        self.open(r, d.user.as_deref())
    }

    async fn patch(&self, patch: SubscriberPatch) {
        self.store.update(self.ann, patch).await.unwrap();
    }
}

fn reason(d: &Decision) -> &str {
    d.reason.as_deref().unwrap_or_default()
}

#[tokio::test]
async fn admits_a_valid_subscriber_with_its_username_and_the_recheck_interval() {
    let f = fixture(0, "deny").await;
    let d = f.decide(&http("ann", "pw-ann", "192.0.2.1")).await;
    assert!(d.allow);
    assert_eq!(d.user.as_deref(), Some("ann"));
    assert_eq!(d.recheck, Some(Duration::from_secs(1)));
    // `user` works as the name parameter too, and values are percent-decoded.
    let mut r = http("ann", "pw%2Dann", "192.0.2.2");
    r.query[0].0 = "user".into();
    assert!(f.decide(&r).await.allow);
    assert!(f.store.last_seen(f.ann).is_some());
}

#[tokio::test]
async fn unknown_users_and_wrong_passwords_get_the_same_answer() {
    let f = fixture(1, "deny").await;
    let unknown = f.decide(&http("nobody", "pw-ann", "192.0.2.1")).await;
    let wrong = f.decide(&http("ann", "pw-bob", "192.0.2.1")).await;
    let short = f.decide(&http("ann", "p", "192.0.2.1")).await;
    for d in [&unknown, &wrong, &short] {
        assert!(!d.allow);
        assert_eq!(d.deny, DenyKind::Unauthorized);
        assert_eq!(reason(d), REASON_INVALID_CREDENTIALS);
        assert_eq!(d.user, None);
    }
    let mut none = http("ann", "pw-ann", "192.0.2.1");
    none.query.clear();
    let d = f.decide(&none).await;
    assert_eq!(d.deny, DenyKind::Unauthorized);
    assert_eq!(reason(&d), REASON_CREDENTIALS_REQUIRED);
}

#[tokio::test]
async fn every_rule_refuses_with_its_own_reason() {
    let f = fixture(0, "deny").await;
    let ok = || http("ann", "pw-ann", "192.0.2.1");

    f.patch(SubscriberPatch {
        allowed_user_agents: Some(vec!["tivimate".into()]),
        ..SubscriberPatch::default()
    })
    .await;
    let d = f.decide(&ok()).await;
    assert_eq!(
        (d.deny, reason(&d)),
        (DenyKind::Forbidden, REASON_USER_AGENT_NOT_ALLOWED)
    );
    let mut tivimate = ok();
    tivimate.user_agent = Some("TiviMate/5.0".into());
    assert!(f.decide(&tivimate).await.allow);

    f.patch(SubscriberPatch {
        allowed_ips: Some(vec!["10.0.0.0/8".parse::<Cidr>().unwrap()]),
        ..SubscriberPatch::default()
    })
    .await;
    assert_eq!(reason(&f.decide(&tivimate).await), REASON_IP_NOT_ALLOWED);
    let mut inside = tivimate.clone();
    inside.ip = Some("10.1.2.3".parse().unwrap());
    assert!(f.decide(&inside).await.allow);

    f.patch(SubscriberPatch {
        expires_at: Some(Some(1)),
        ..SubscriberPatch::default()
    })
    .await;
    assert_eq!(reason(&f.decide(&inside).await), REASON_EXPIRED);

    f.patch(SubscriberPatch {
        enabled: Some(false),
        ..SubscriberPatch::default()
    })
    .await;
    // Disabled wins over expired.
    assert_eq!(reason(&f.decide(&inside).await), REASON_DISABLED);
}

#[tokio::test]
async fn entitlement_follows_the_packages_of_the_stream() {
    let f = fixture(0, "deny").await;
    // `free` is in no package: only `*` opens it.
    let mut free = http("ann", "pw-ann", "192.0.2.1");
    free.stream = StreamId::new("free");
    let d = f.decide(&free).await;
    assert_eq!(
        (d.deny, reason(&d)),
        (DenyKind::Forbidden, REASON_NOT_ENTITLED)
    );
    let mut bob = http("bob", "pw-bob", "192.0.2.1");
    bob.stream = StreamId::new("free");
    assert!(f.decide(&bob).await.allow);
    f.patch(SubscriberPatch {
        packages: Some(vec!["silver".into()]),
        ..SubscriberPatch::default()
    })
    .await;
    assert_eq!(
        reason(&f.decide(&http("ann", "pw-ann", "192.0.2.1")).await),
        REASON_NOT_ENTITLED
    );
    // Publishers are never subscribers.
    let mut publish = http("bob", "pw-bob", "192.0.2.1");
    publish.protocol = AccessProtocol::RtmpPublish;
    let d = f.access.decide(&publish, &[], &f.config.config());
    assert_eq!(reason(&d), REASON_NOT_ENTITLED);
}

#[tokio::test]
async fn the_address_and_country_steps_come_before_the_subscriber_check() {
    let f = fixture_with(
        0,
        "deny",
        r#"{ "backend": "subs", "deny": ["198.51.100.0/24"],
             "countries": { "allow": ["NL"], "unknown": "allow" } }"#,
        true,
    )
    .await;
    // 203.0.113.0/24 is NL in the test database, 198.51.100.0/24 is BE; 192.0.2.0/24 has
    // no country (allowed).
    assert!(f.decide(&http("ann", "pw-ann", "203.0.113.5")).await.allow);
    // The deny list refuses before the credentials are looked at (wrong password here).
    let d = f.decide(&http("ann", "wrong", "198.51.100.5")).await;
    assert_eq!(reason(&d), "address not allowed");
    // Past those steps the backend decides.
    let d = f.decide(&http("ann", "wrong", "203.0.113.5")).await;
    assert_eq!(reason(&d), REASON_INVALID_CREDENTIALS);
    assert!(f.decide(&http("ann", "pw-ann", "192.0.2.5")).await.allow);
}

#[tokio::test]
async fn country_rules_refuse_before_the_subscriber_check() {
    let f = fixture_with(
        0,
        "deny",
        r#"{ "backend": "subs", "countries": { "allow": ["NL"] } }"#,
        true,
    )
    .await;
    let d = f.decide(&http("ann", "wrong", "198.51.100.5")).await;
    assert_eq!(reason(&d), "country_not_allowed");
    let d = f.decide(&http("ann", "wrong", "203.0.113.5")).await;
    assert_eq!(reason(&d), REASON_INVALID_CREDENTIALS);
}

#[tokio::test]
async fn failed_credentials_block_the_address() {
    let f = fixture(0, "deny").await;
    for _ in 0..5 {
        let d = f.decide(&http("ann", "guess", "192.0.2.66")).await;
        assert_eq!(reason(&d), REASON_INVALID_CREDENTIALS);
    }
    // Blocked now, even with the right password; other addresses are not.
    let d = f.decide(&http("ann", "pw-ann", "192.0.2.66")).await;
    assert_eq!(reason(&d), REASON_RATE_LIMITED);
    assert!(f.decide(&http("ann", "pw-ann", "192.0.2.67")).await.allow);
    let denials: std::collections::HashMap<_, _> = f.access.denials().into_iter().collect();
    assert_eq!(denials[REASON_INVALID_CREDENTIALS], 5);
    assert_eq!(denials[REASON_RATE_LIMITED], 1);
}

#[tokio::test]
async fn without_a_store_every_subscriber_is_refused() {
    let access = SubscriberAccess::new();
    let config: Config = gammity_config::parse_str(&config_json("{}", "deny", "")).unwrap();
    let d = access.decide(&http("ann", "pw-ann", "192.0.2.1"), &[], &config);
    assert_eq!(reason(&d), REASON_UNAVAILABLE);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn fifty_simultaneous_admissions_with_limit_two_admit_exactly_two() {
    let f = Arc::new(fixture(2, "deny").await);
    let barrier = Arc::new(tokio::sync::Barrier::new(50));
    let tasks: Vec<_> = (0..50)
        .map(|i| {
            let f = Arc::clone(&f);
            let barrier = Arc::clone(&barrier);
            tokio::spawn(async move {
                barrier.wait().await;
                f.decide(&http("ann", "pw-ann", &format!("192.0.2.{}", i + 1)))
                    .await
            })
        })
        .collect();
    let mut admitted = 0;
    for t in tasks {
        let d = t.await.unwrap();
        if d.allow {
            admitted += 1;
        } else {
            assert_eq!(reason(&d), REASON_TOO_MANY_CONNECTIONS);
        }
    }
    assert_eq!(admitted, 2);
    assert_eq!(f.access.limiter().count(f.ann), 2);
}

#[tokio::test]
async fn a_session_confirms_its_slot_and_its_end_frees_it() {
    let f = fixture(1, "deny").await;
    let r = http("ann", "pw-ann", "192.0.2.1");
    let first = f.connect(&r).await;
    assert_eq!(f.access.connections(), 1);
    // Confirmed: it does not lapse.
    f.access.sweep(Instant::now() + Duration::from_secs(3600));
    assert_eq!(f.access.limiter().count(f.ann), 1);
    let d = f.decide(&http("ann", "pw-ann", "192.0.2.2")).await;
    assert_eq!(reason(&d), REASON_TOO_MANY_CONNECTIONS);
    drop(first);
    assert_eq!(f.access.connections(), 0);
    let _second = f.connect(&http("ann", "pw-ann", "192.0.2.2")).await;
    assert_eq!(f.access.connections(), 1);
}

#[tokio::test]
async fn probes_and_exports_take_no_slot() {
    let f = fixture(1, "deny").await;
    let mut probe = http("ann", "pw-ann", "192.0.2.1");
    probe.probe = true;
    for _ in 0..5 {
        assert!(f.decide(&probe).await.allow);
    }
    let mut epg = http("ann", "pw-ann", "192.0.2.1");
    epg.protocol = AccessProtocol::Epg;
    epg.stream = StreamId::new("epg");
    assert!(f.decide(&epg).await.allow, "an export needs no package");
    assert_eq!(f.access.connections(), 0);
    let _s = f.connect(&http("ann", "pw-ann", "192.0.2.1")).await;
}

#[tokio::test]
async fn kick_oldest_closes_the_oldest_session_and_admits_the_new_one() {
    let f = fixture(1, "kick_oldest").await;
    let old = f.connect(&http("ann", "pw-ann", "192.0.2.1")).await;
    let new = f.connect(&http("ann", "pw-ann", "192.0.2.2")).await;
    assert!(old.session().is_closed());
    assert_eq!(old.session().close_reason(), Some(REASON_ACCESS_REVOKED));
    assert!(!new.session().is_closed());
    assert_eq!(f.access.limiter().count(f.ann), 1);
    // The kicked session ending does not free the new one's slot.
    drop(old);
    assert_eq!(f.access.limiter().count(f.ann), 1);
    drop(new);
    assert_eq!(f.access.limiter().count(f.ann), 0);
}

#[tokio::test]
async fn a_kicked_hls_player_cannot_kick_back() {
    let f = fixture(1, "kick_oldest").await;
    let a = f.connect(&hls("PlayerA")).await;
    let b = f.connect(&hls("PlayerB")).await;
    assert!(a.session().is_closed());
    drop(a);
    // Player A polls again: refused for a while instead of closing B.
    let d = f.decide(&hls("PlayerA")).await;
    assert_eq!(reason(&d), REASON_TOO_MANY_CONNECTIONS);
    assert!(!b.session().is_closed());
}

#[tokio::test]
async fn an_hls_client_making_many_requests_holds_one_slot() {
    let f = fixture(1, "deny").await;
    let session = f.connect(&hls("Player")).await;
    for _ in 0..20 {
        assert!(f.decide(&hls("Player")).await.allow);
    }
    assert_eq!(f.access.limiter().count(f.ann), 1);
    // Another player (another user agent) is another client.
    assert_eq!(
        reason(&f.decide(&hls("Other")).await),
        REASON_TOO_MANY_CONNECTIONS
    );
    // When the session times out the slot is free for the next one.
    drop(session);
    assert!(f.decide(&hls("Other")).await.allow);
}

#[tokio::test]
async fn srt_stream_id_credentials_work() {
    let f = fixture(1, "deny").await;
    let srt = |sid: &str| {
        let mut r = AccessRequest::new(
            StreamId::new("s1"),
            OutputId::new("srt"),
            AccessProtocol::Srt,
        )
        .with_srt_streamid(Some(sid.into()));
        r.ip = Some("192.0.2.1".parse().unwrap());
        r
    };
    let good = srt("#!::r=s1,u=ann,s=pw-ann,m=request");
    let session = f.connect(&good).await;
    assert_eq!(session.session().user(), Some("ann"));
    assert_eq!(f.access.connections(), 1);
    let d = f.decide(&srt("#!::r=s1,u=ann,s=nope")).await;
    assert_eq!(reason(&d), REASON_INVALID_CREDENTIALS);
    let d = f.decide(&srt("plain-stream-id")).await;
    assert_eq!(reason(&d), REASON_CREDENTIALS_REQUIRED);
}

#[tokio::test]
async fn rechecks_refuse_after_disable_and_expiry_without_taking_slots() {
    let f = fixture(1, "deny").await;
    let r = http("ann", "pw-ann", "192.0.2.1");
    let session = f.connect(&r).await;
    let mut again = r.clone();
    again.recheck = true;
    again.session_id = Some(session.session().id().get());
    // A re-check at the limit is still admitted (it holds its slot already).
    assert!(f.decide(&again).await.allow);
    f.patch(SubscriberPatch {
        expires_at: Some(Some(1)),
        ..SubscriberPatch::default()
    })
    .await;
    assert_eq!(reason(&f.decide(&again).await), REASON_EXPIRED);
    f.patch(SubscriberPatch {
        expires_at: Some(None),
        enabled: Some(false),
        ..SubscriberPatch::default()
    })
    .await;
    assert_eq!(reason(&f.decide(&again).await), REASON_DISABLED);
    // Re-checks are not denials of admissions.
    let denials: std::collections::HashMap<_, _> = f.access.denials().into_iter().collect();
    assert_eq!(denials[REASON_DISABLED], 0);
}

#[tokio::test]
async fn the_periodic_recheck_closes_a_session_after_disable() {
    let f = fixture(1, "deny").await;
    let r = http("ann", "pw-ann", "192.0.2.1");
    let decision = f.decide(&r).await;
    let guard = f.open(&r, decision.user.as_deref());
    gammity_core::access::supervise(f.gate(), &r, &decision, guard.session());
    f.patch(SubscriberPatch {
        enabled: Some(false),
        ..SubscriberPatch::default()
    })
    .await;
    // `recheck_s` is 1 in the fixture.
    tokio::time::timeout(
        Duration::from_secs(5),
        guard.session().cancel_token().cancelled(),
    )
    .await
    .expect("closed by the re-check");
    assert_eq!(guard.session().close_reason(), Some(REASON_ACCESS_REVOKED));
}

#[tokio::test]
async fn a_store_change_rechecks_the_subscriber_at_once() {
    let f = fixture(0, "deny").await;
    let cancel = CancellationToken::new();
    let watcher = f.access.spawn_watcher(cancel.clone());
    // Let the watcher subscribe to the store.
    tokio::time::sleep(Duration::from_millis(50)).await;
    let a = f.connect(&http("ann", "pw-ann", "192.0.2.1")).await;
    let b = f.connect(&http("bob", "pw-bob", "192.0.2.2")).await;
    // A change that does not touch access keeps the session.
    f.patch(SubscriberPatch {
        notes: Some("renewed".into()),
        ..SubscriberPatch::default()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!a.session().is_closed());
    // A new password closes it without waiting for the periodic re-check.
    f.patch(SubscriberPatch {
        password: Some("pw-new".into()),
        ..SubscriberPatch::default()
    })
    .await;
    tokio::time::timeout(
        Duration::from_millis(900),
        a.session().cancel_token().cancelled(),
    )
    .await
    .expect("closed at once");
    assert_eq!(a.session().close_reason(), Some(REASON_ACCESS_REVOKED));
    assert!(!b.session().is_closed(), "other subscribers keep running");
    // A delete too.
    let c = f.connect(&http("ann", "pw-new", "192.0.2.3")).await;
    f.store.delete(f.ann).await.unwrap();
    tokio::time::timeout(
        Duration::from_millis(900),
        c.session().cancel_token().cancelled(),
    )
    .await
    .expect("closed at once");
    cancel.cancel();
    watcher.await.unwrap();
}

#[tokio::test]
async fn a_late_session_takes_a_new_slot_when_its_reservation_lapsed() {
    let f = fixture(1, "deny").await;
    let r = http("ann", "pw-ann", "192.0.2.1");
    assert!(f.decide(&r).await.allow);
    // The reservation lapses (the stream took long to start) ...
    f.access
        .limiter()
        .sweep(Instant::now() + RESERVATION_TTL + Duration::from_secs(1));
    assert_eq!(f.access.limiter().count(f.ann), 0);
    // ... another client takes the only slot, so the late session is closed.
    let other = f.connect(&http("ann", "pw-ann", "192.0.2.2")).await;
    let late = f.open(&r, Some("ann"));
    assert!(late.session().is_closed());
    assert!(!other.session().is_closed());
    assert_eq!(f.access.limiter().count(f.ann), 1);
}

#[test]
fn only_access_fields_trigger_rechecks() {
    let base = Arc::new(NewSubscriber::new("ann", "pw").into_subscriber(1, 10));
    let change = |f: &dyn Fn(&mut Subscriber)| {
        let mut after = (*base).clone();
        f(&mut after);
        SubscriberChange {
            id: 1,
            before: Some(Arc::clone(&base)),
            after: Some(Arc::new(after)),
        }
    };
    assert!(!affects_access(&change(&|s| s.notes = "x".into())));
    assert!(!affects_access(&change(&|s| s.max_connections = 5)));
    assert!(affects_access(&change(&|s| s.password = "new".into())));
    assert!(affects_access(&change(&|s| s.enabled = false)));
    assert!(affects_access(&change(&|s| s.expires_at = Some(5))));
    assert!(affects_access(&change(
        &|s| s.allowed_ips = vec!["10.0.0.0/8".parse().unwrap()]
    )));
    assert!(affects_access(&SubscriberChange {
        id: 1,
        before: Some(Arc::clone(&base)),
        after: None,
    }));
    assert!(!affects_access(&SubscriberChange {
        id: 1,
        before: None,
        after: Some(base),
    }));
}
