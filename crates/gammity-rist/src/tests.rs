#![allow(clippy::unwrap_used, clippy::float_cmp)]

use super::*;

fn caller(host: &str, port: u16) -> Peer {
    Peer {
        listen: false,
        host: Some(host.into()),
        port,
        interface: None,
        weight: 0,
    }
}

fn listener(port: u16) -> Peer {
    Peer {
        listen: true,
        host: None,
        port,
        interface: None,
        weight: 0,
    }
}

fn opts(peers: Vec<Peer>) -> RistOptions {
    RistOptions {
        peers,
        label: "t".into(),
        ..RistOptions::default()
    }
}

#[test]
fn peer_urls_carry_the_options() {
    let mut o = opts(vec![caller("example.net", 5000), listener(6000)]);
    o.secret = Some("s3cret-pass".into());
    o.aes_bits = 256;
    o.bandwidth_kbps = Some(20_000);
    o.cname = Some("gammity".into());
    o.peers[0].weight = 5;
    o.peers[1].interface = Some("eth1".into());
    o.validate().unwrap();
    assert_eq!(
        o.peer_url(&o.peers[0], true),
        "rist://example.net:5000?buffer=1000&secret=s3cret-pass&aes-type=256&bandwidth=20000&cname=gammity&weight=5"
    );
    assert_eq!(
        o.peer_url(&o.peers[1], false),
        "rist://@0.0.0.0:6000?buffer=1000&secret=s3cret-pass&aes-type=256&bandwidth=20000&cname=gammity&miface=eth1"
    );
    let v6 = Peer {
        host: Some("[2001:db8::1]".into()),
        ..caller("", 7000)
    };
    assert_eq!(v6.address(), "rist://[2001:db8::1]:7000");
}

#[test]
fn srp_compat_goes_into_the_url_only_with_srp() {
    let mut o = opts(vec![caller("example.net", 5000)]);
    o.srp_compat = true;
    assert!(!o.peer_url(&o.peers[0], true).contains("srp-compat"));
    o.srp_user = Some(SrpUser {
        username: "ann".into(),
        password: "pw".into(),
    });
    let url = o.peer_url(&o.peers[0], true);
    assert!(url.contains("&srp-compat=1"), "{url}");
    // The credentials never go into the URL: they are handed to librist apart from it.
    assert!(!url.contains("ann") && !url.contains("pw"), "{url}");
}

#[test]
fn debug_output_hides_the_secret() {
    let mut o = opts(vec![listener(5000)]);
    o.secret = Some("topsecretvalue".into());
    assert!(!format!("{o:?}").contains("topsecretvalue"));
}

#[test]
fn validation_rejects_what_librist_cannot_do() {
    let bad = |o: RistOptions| o.validate().is_err();
    assert!(bad(opts(vec![])));
    assert!(bad(opts(vec![listener(5000); MAX_PEERS + 1])));
    assert!(bad(opts(vec![caller("", 5000)])));
    assert!(bad(opts(vec![listener(0)])));
    let mut simple_odd = opts(vec![listener(5001)]);
    simple_odd.profile = Profile::Simple;
    assert!(bad(simple_odd));
    let mut simple_secret = opts(vec![listener(5000)]);
    simple_secret.profile = Profile::Simple;
    simple_secret.secret = Some("abc".into());
    assert!(bad(simple_secret));
    let mut amp = opts(vec![listener(5000)]);
    amp.secret = Some("a&b".into());
    assert!(bad(amp));
    let mut long = opts(vec![listener(5000)]);
    long.secret = Some("x".repeat(MAX_SECRET_LEN + 1));
    assert!(bad(long));
    let mut aes = opts(vec![listener(5000)]);
    aes.secret = Some("abc".into());
    aes.aes_bits = 192;
    assert!(bad(aes));
    let mut buffer = opts(vec![listener(5000)]);
    buffer.buffer_ms = 10;
    assert!(bad(buffer));
    let mut bw = opts(vec![listener(5000)]);
    bw.bandwidth_kbps = Some(0);
    assert!(bad(bw));
    let mut host = opts(vec![caller("a b", 5000)]);
    host.peers[0].host = Some("a?b".into());
    assert!(bad(host));

    let mut simple = opts(vec![listener(5000), caller("10.0.0.1", 5002)]);
    simple.profile = Profile::Simple;
    simple.validate().unwrap();
}

#[test]
fn receiver_reports_accumulate_per_interval() {
    let shared = Shared::new("t");
    shared.peer_connected(1, true);
    let report = |received: u64, missing: u64, recovered: u64, lost: u64| {
        format!(
            r#"{{"receiver-stats":{{"flowinstant":{{"flow_id":2,"dead":0,"peers":[{{"id":1,"dead":0,"stats":{{"rtt":2.5,"bitrate":4000000}}}},{{"id":2,"dead":1,"stats":{{"rtt":90}}}}],"stats":{{"quality":99.5,"received":{received},"missing":{missing},"recovered_total":{recovered},"lost":{lost},"retries":3,"duplicates":1,"avg_buffer_time":420,"bitrate":4100000}}}}}}}}"#
        )
    };
    shared.apply_report(&report(100, 4, 3, 1));
    shared.apply_report(&report(50, 2, 2, 0));
    let s = shared.snapshot();
    assert_eq!(s.peers, 1);
    assert_eq!(s.packets, 150);
    assert_eq!(s.missing, 6);
    assert_eq!(s.recovered, 5);
    assert_eq!(s.lost, 1);
    assert_eq!(s.retransmitted, 6);
    assert_eq!(s.duplicates, 2);
    assert_eq!(s.buffer_ms, 420);
    assert_eq!(s.bitrate_bps, 4_100_000);
    assert_eq!(s.rtt_us, 2500, "the dead peer does not count");
    assert_eq!(s.quality, 99.5);

    shared.peer_connected(1, false);
    let s = shared.snapshot();
    assert_eq!((s.peers, s.rtt_us, s.bitrate_bps), (0, 0, 0));
    assert_eq!(s.packets, 150, "totals survive a disconnect");
}

#[test]
fn sender_reports_sum_the_peers() {
    let shared = Shared::new("t");
    shared.peer_connected(7, true);
    shared.peer_connected(8, true);
    let peer = |id: u32, sent: u64, retrans: u64, rtt: f64| {
        format!(
            r#"{{"sender-stats":{{"peers":[{{"id":{id},"stats":{{"quality":100,"sent":{sent},"retransmitted":{retrans},"bandwidth":250000,"rtt":{rtt}}}}}]}}}}"#
        )
    };
    shared.apply_report(&peer(1, 100, 2, 2.0));
    shared.apply_report(&peer(2, 100, 0, 4.0));
    shared.apply_report(&peer(1, 10, 1, 2.0));
    let s = shared.snapshot();
    assert_eq!(s.peers, 2);
    assert_eq!(s.packets, 210);
    assert_eq!(s.retransmitted, 3);
    assert_eq!(s.rtt_us, 3000);
    assert_eq!(s.bitrate_bps, 4_000_000, "bytes per second of both peers");
    // Garbage is ignored.
    shared.apply_report("not json");
    assert_eq!(shared.snapshot().packets, 210);
}

#[test]
fn the_vendored_library_is_linked() {
    assert_eq!(library_version(), "v0.2.20");
}
