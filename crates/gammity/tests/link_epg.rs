//! The mirrored guide over the gammity link (AD-72 point 7, task 15L.6), with two real
//! processes on loopback: the origin has an XMLTV file source and a stream with an `epg`
//! section, the edge only a `gammity` input. Without any guide config the edge shows the now
//! and next of the stream, exports the channel (XMLTV and M3U agree on its id), follows a
//! change of the origin's file and sends exactly one EIT present/following sequence for the
//! service, whether the origin generates EIT or not.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gammity_ts::TsPacket;
use gammity_ts::section::SectionAssembler;
use serde_json::{Value, json};
use support::link::{KEY_A, LinkNode, LinkRig, Ports, file_input, peer, upstream, wait_until};

const SECS_20: Duration = Duration::from_secs(20);

fn now() -> i64 {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs(),
    )
    .unwrap()
}

/// `YYYYMMDDHHMMSS +0000` without a date library: civil-from-days (Howard Hinnant).
fn xmltv_time(unix: i64) -> String {
    let days = unix.div_euclid(86_400);
    let secs = unix.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}{m:02}{d:02}{:02}{:02}{:02} +0000",
        secs / 3600,
        secs % 3600 / 60,
        secs % 60
    )
}

/// The guide of the origin: the channel `c1` (now: `title`, next: Film) and a channel that no
/// stream uses.
fn guide(title: &str) -> String {
    let n = now();
    format!(
        r#"<tv>
  <channel id="c1"><display-name>Guide channel one</display-name></channel>
  <channel id="unused"><display-name>Unused</display-name></channel>
  <programme start="{}" stop="{}" channel="c1"><title>{title}</title><desc>Headlines</desc></programme>
  <programme start="{}" stop="{}" channel="c1"><title>Film</title></programme>
  <programme start="{}" stop="{}" channel="unused"><title>Not for anybody</title></programme>
</tv>"#,
        xmltv_time(n - 1800),
        xmltv_time(n + 1800),
        xmltv_time(n + 1800),
        xmltv_time(n + 7200),
        xmltv_time(n - 1800),
        xmltv_time(n + 1800),
    )
}

/// A plain HTTP request; the status and the body.
fn request(addr: SocketAddr, method: &str, path: &str) -> (u16, String) {
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let auth = if path.starts_with("/api/") {
        format!("Authorization: {}\r\n", support::test_auth::BEARER)
    } else {
        String::new()
    };
    let head = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n{auth}Content-Length: 0\r\n\r\n"
    );
    stream.write_all(head.as_bytes()).unwrap();
    let mut response = Vec::new();
    let _ = stream.read_to_end(&mut response);
    let text = String::from_utf8_lossy(&response).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split(' ').nth(1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    (status, body.to_owned())
}

/// What is on the air now at the edge, from the guide API: `(now, next)` titles.
fn now_next(node: &LinkNode) -> (Option<String>, Option<String>) {
    let (status, body) = request(
        node.api(),
        "GET",
        "/api/v1/epg/channels/ch1/now?source=_link_a",
    );
    if status != 200 {
        return (None, None);
    }
    let v: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    let title = |k: &str| {
        v["data"][k]["titles"][0]["text"]
            .as_str()
            .map(str::to_owned)
    };
    (title("now"), title("next"))
}

/// About `wait` of the HTTP-TS output of `path`, as bytes starting at a packet.
fn capture(addr: SocketAddr, path: &str, wait: Duration) -> Vec<u8> {
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_millis(250)))
        .unwrap();
    stream
        .write_all(format!("GET {path} HTTP/1.0\r\nHost: 127.0.0.1\r\n\r\n").as_bytes())
        .unwrap();
    let mut data = Vec::new();
    let mut buf = vec![0u8; 64 * 1024];
    let deadline = Instant::now() + wait;
    while Instant::now() < deadline {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => data.extend_from_slice(&buf[..n]),
            Err(_) => {}
        }
    }
    let body = data
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map_or(0, |p| p + 4);
    let body = &data[body..];
    // The first position where three packets in a row start with the sync byte.
    let start = (0..188.min(body.len()))
        .find(|&i| (0..3).all(|k| body.get(i + k * 188) == Some(&0x47)) || body.len() < i + 3 * 188)
        .unwrap_or(0);
    body[start..].to_vec()
}

/// The sections of the EIT PID and the programs of the PAT of a capture.
#[derive(Debug, Default)]
struct Eit {
    /// The programs of the PAT.
    programs: BTreeSet<u16>,
    /// `(table_id, service_id, section_number)` to the distinct sections seen.
    sections: BTreeMap<(u8, u16, u8), BTreeSet<Vec<u8>>>,
    /// Continuity errors of the EIT PID.
    breaks: u64,
}

fn analyze(ts: &[u8]) -> Eit {
    let mut eit = Eit::default();
    let mut pat = SectionAssembler::new();
    let mut table = SectionAssembler::new();
    for chunk in ts.as_chunks::<188>().0 {
        let Some(p) = TsPacket::from_slice(chunk) else {
            continue;
        };
        match p.pid() {
            0 => pat.push(&p, |s| {
                if s.len() >= 12 && s[0] == 0x00 {
                    for entry in s[8..s.len() - 4].as_chunks::<4>().0 {
                        let program = u16::from_be_bytes([entry[0], entry[1]]);
                        if program != 0 {
                            eit.programs.insert(program);
                        }
                    }
                }
            }),
            0x12 => table.push(&p, |s| {
                if s.len() > 14 {
                    let service = u16::from_be_bytes([s[3], s[4]]);
                    eit.sections
                        .entry((s[0], service, s[6]))
                        .or_default()
                        .insert(s.to_vec());
                }
            }),
            _ => {}
        }
    }
    eit.breaks = table.discontinuities();
    eit
}

/// Files below `dir` whose text contains `needle`.
fn files_containing(dir: &Path, needle: &str) -> Vec<String> {
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return found;
    };
    for e in entries.flatten() {
        let path = e.path();
        if path.is_dir() {
            found.extend(files_containing(&path, needle));
        } else if let Ok(bytes) = std::fs::read(&path)
            && String::from_utf8_lossy(&bytes).contains(needle)
        {
            found.push(path.display().to_string());
        }
    }
    found
}

/// One run: `a_generates_eit` says whether the `epg` section of A generates EIT; with
/// `fast` the timing of the mirrored guide is shortened (the defaults are a minute for the
/// document of A and 30 s per refresh at B). `peer_filter` is the component filter A applies
/// to B (task 15L.13): when it removes the EIT, B must generate its own.
fn run(tag: &str, a_generates_eit: bool, fast: bool, peer_filter: Option<Value>) {
    let eit_reaches_b = a_generates_eit && peer_filter.is_none();
    let rig = LinkRig::new(tag);
    let guide_file = rig.root().join("guide.xml");
    std::fs::write(&guide_file, guide("News")).unwrap();
    let (pa, pb) = (Ports::new(), Ports::new());

    // The origin: the guide file, one stream with an `epg` section, offered to the edge. When
    // it generates EIT it generates present/following only, so any schedule table at the edge
    // can only be the edge's own.
    let epg_section = if a_generates_eit {
        json!({ "source": "guide", "channel": "c1", "schedule": false })
    } else {
        json!({ "source": "guide", "channel": "c1", "present_following": false, "schedule": false })
    };
    let mut b_peer = peer("b", KEY_A);
    if let Some(f) = peer_filter {
        b_peer["filter"] = f;
    }
    let a = LinkNode::start_full(
        rig.root(),
        "a",
        pa,
        json!({ "peers": [b_peer] }),
        json!([{
            "id": "ch1", "name": "Channel One",
            "inputs": [file_input("main")],
            "outputs": [{ "type": "link", "id": "link" }],
            "epg": epg_section
        }]),
        &json!(["api"]),
        &json!({ "epg": { "sources": [{ "id": "guide", "path": guide_file.display().to_string() }] } }),
        // The guide document is built at most once a minute: shorten that here.
        if fast {
            &[("GAMMITY_LINK_EPG_REBUILD_S", "2")]
        } else {
            &[]
        },
    );

    // The edge: nothing about a guide, only a `gammity` input; an export of everything and
    // the playlist, which are what the guide ends up in.
    let started = Instant::now();
    let b = LinkNode::start_full(
        rig.root(),
        "b",
        pb,
        json!({ "upstreams": [upstream("a", pa, "b", KEY_A)] }),
        json!([{
            "id": "ch1",
            "inputs": [{ "type": "gammity", "id": "main", "from": ["a"] }],
            "outputs": [{ "type": "http_ts", "id": "http" }]
        }]),
        &json!(["api", "play"]),
        &json!({
            "epg": { "exports": [{ "id": "all", "http": true, "write_interval_s": 1 }] },
            "http": { "playlist": { "enabled": true } }
        }),
        if fast {
            &[
                ("GAMMITY_LINK_EPG_REFRESH_S", "2"),
                ("GAMMITY_LINK_EPG_FOLLOW_UP_S", "6"),
            ]
        } else {
            &[]
        },
    );

    // The guide of the stream reaches the edge on its own.
    let deadline = Instant::now() + Duration::from_secs(10);
    while now_next(&b) != (Some("News".into()), Some("Film".into())) {
        assert!(
            Instant::now() < deadline,
            "B does not show now and next\n--- B ---\n{}\n--- A ---\n{}\nsources: {}\nlink: {}",
            b.log(),
            a.log(),
            b.data("/api/v1/epg/sources"),
            b.link()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    let took = started.elapsed();
    eprintln!(
        "[{tag}] now/next at the edge after {took:?} ({:?} since it started)",
        started.elapsed()
    );
    wait_until("the epg section is marked as derived", SECS_20, || {
        b.row("ch1")["derived"]
            .as_array()
            .is_some_and(|d| d.iter().any(|p| p["kind"] == "epg"))
    });
    // The source says where it comes from and is not part of the file.
    let sources = b.data("/api/v1/epg/sources");
    let source = sources
        .as_array()
        .and_then(|s| s.iter().find(|s| s["id"] == "_link_a"))
        .cloned()
        .unwrap_or(Value::Null);
    assert_eq!(source["state"], "ok", "{sources}");
    assert!(
        source["location"]
            .as_str()
            .is_some_and(|l| l.ends_with("/link/v1/epg.xml.gz")),
        "{source}"
    );
    assert!(
        !std::fs::read_to_string(b.config_path())
            .unwrap()
            .contains("_link_a")
    );

    // The XMLTV export and the playlist carry the channel under the same id.
    wait_until("the export holds the channel", SECS_20, || {
        request(b.api(), "GET", "/epg/all.xml")
            .1
            .contains("<channel id=\"ch1\">")
    });
    let (status, xml) = request(b.api(), "GET", "/epg/all.xml");
    assert_eq!(status, 200, "{xml}");
    assert!(xml.contains("<channel id=\"ch1\">"), "{xml}");
    assert!(xml.contains(">News<") && xml.contains(">Film<"), "{xml}");
    assert!(
        !xml.contains("Not for anybody"),
        "only the channels of streams: {xml}"
    );
    let (status, playlist) = request(b.api(), "GET", "/playlist.m3u8");
    assert_eq!(status, 200, "{playlist}");
    assert!(playlist.contains("tvg-id=\"ch1\""), "{playlist}");

    // Exactly one EIT present/following sequence for the service at the edge.
    wait_until("B is on air", SECS_20, || b.on_air("ch1"));
    let mut seen = None;
    for _ in 0..4 {
        std::thread::sleep(Duration::from_secs(2));
        let eit = analyze(&capture(b.api(), "/play/ch1", Duration::from_secs(5)));
        if eit.sections.keys().any(|(t, _, _)| *t == 0x4E) {
            seen = Some(eit);
            break;
        }
    }
    let eit = seen.expect("B sends EIT present/following");
    assert_eq!(eit.programs.len(), 1, "{eit:?}");
    let service = *eit.programs.iter().next().unwrap();
    let pf: Vec<_> = eit
        .sections
        .iter()
        .filter(|((t, _, _), _)| *t == 0x4E)
        .collect();
    assert!(
        pf.iter().all(|((_, s, _), _)| *s == service),
        "p/f only for the service of the PAT: {pf:?}"
    );
    let numbers: BTreeSet<u8> = pf.iter().map(|((_, _, n), _)| *n).collect();
    assert_eq!(numbers, BTreeSet::from([0, 1]), "present and following");
    for (key, versions) in &pf {
        assert_eq!(
            versions.len(),
            1,
            "one sequence, not two ({key:?} has {} different sections)",
            versions.len()
        );
    }
    let present = pf
        .iter()
        .find(|((_, _, n), _)| *n == 0)
        .and_then(|(_, v)| v.iter().next())
        .unwrap();
    assert!(
        present.windows(4).any(|w| w == b"News"),
        "the present event is the one of the guide"
    );
    assert_eq!(eit.breaks, 0, "no continuity breaks in the EIT PID");
    // Schedule segments repeat every 10 s (SCHEDULE_TODAY_INTERVAL), so a 5 s capture can miss
    // them: shortly after midnight only the current segment's parts exist. Look once more over
    // a window longer than the interval before deciding.
    let has_schedule = |e: &Eit| e.sections.keys().any(|(t, _, _)| (0x50..=0x5F).contains(t));
    let schedule = has_schedule(&eit)
        || has_schedule(&analyze(&capture(
            b.api(),
            "/play/ch1",
            Duration::from_secs(12),
        )));
    if eit_reaches_b {
        assert!(
            !schedule,
            "the origin sends no schedule and the edge generates none"
        );
    } else {
        assert!(schedule, "the edge generates its own EIT from the guide");
    }

    // A change of the origin's file reaches the edge.
    std::fs::write(&guide_file, guide("Weather")).unwrap();
    let (status, _) = request(a.api(), "POST", "/api/v1/epg/sources/guide/refresh");
    assert_eq!(status, 200);
    let changed = Instant::now();
    wait_until("B follows the guide", Duration::from_secs(90), || {
        now_next(&b).0.as_deref() == Some("Weather")
    });
    eprintln!(
        "[{tag}] the change reached the edge after {:?}",
        changed.elapsed()
    );
    wait_until("the export follows the guide", SECS_20, || {
        request(b.api(), "GET", "/epg/all.xml")
            .1
            .contains(">Weather<")
    });

    // Nothing derived reached the file, a saved version or the audit log of the edge.
    for marker in ["_link_a", "Weather"] {
        for dir in ["config-history", "audit"] {
            let found = files_containing(&b.data_dir().join(dir), marker);
            assert!(found.is_empty(), "{marker} in {found:?}");
        }
    }
    let config = request(b.api(), "GET", "/api/v1/config").1;
    assert!(!config.contains("_link_a"), "{config}");
}

#[test]
fn the_edge_mirrors_the_guide_and_passes_on_the_eit_of_the_origin() {
    run("epg-eit", true, true, None);
}

/// The origin generates EIT p/f, but its filter for this edge removes it: the descriptor says
/// so and the edge generates the whole EIT from the mirrored guide itself.
#[test]
fn the_edge_generates_the_eit_that_the_origin_filters_away() {
    run(
        "epg-filtered",
        true,
        true,
        Some(json!({ "drop": ["eit_pf"] })),
    );
}

#[test]
fn the_edge_mirrors_the_guide_and_generates_the_eit_the_origin_does_not() {
    run("epg-noeit", false, true, None);
}

/// The same with the timing of the protocol: a change of the file of A reaches B within 90
/// seconds.
#[test]
#[ignore = "takes about two minutes: the guide document of A is rebuilt once a minute"]
fn the_default_timing_follows_a_change_within_90_seconds() {
    run("epg-default", false, false, None);
}

/// What B sends of the EIT of the service: whether it has a schedule (only B generates one
/// here) and whether its p/f is one clean sequence.
fn edge_eit(b: &LinkNode) -> (bool, bool) {
    let eit = analyze(&capture(b.api(), "/play/ch1", Duration::from_secs(5)));
    let pf: Vec<_> = eit
        .sections
        .iter()
        .filter(|((t, _, _), _)| *t == 0x4E)
        .collect();
    let one_sequence = !pf.is_empty() && pf.iter().all(|(_, v)| v.len() == 1);
    // Schedule segments repeat every 10 s (SCHEDULE_TODAY_INTERVAL), so a 5 s capture can miss
    // them: shortly after midnight only the current segment's parts exist. Look once more over
    // a window longer than the interval before deciding.
    let has_schedule = |e: &Eit| e.sections.keys().any(|(t, _, _)| (0x50..=0x5F).contains(t));
    let schedule = has_schedule(&eit)
        || has_schedule(&analyze(&capture(
            b.api(),
            "/play/ch1",
            Duration::from_secs(12),
        )));
    (schedule, one_sequence)
}

/// The publisher adds a filter that removes the EIT for B while both run: B's descriptor
/// follows (a new generation for B), `eit_in_ts` turns false and B generates the EIT itself;
/// removing the filter makes B stop again. Each way B sends exactly one EIT p/f sequence.
#[test]
fn a_filter_added_and_removed_at_the_origin_switches_the_edges_own_eit() {
    let rig = LinkRig::new("epg-refilter");
    let guide_file = rig.root().join("guide.xml");
    std::fs::write(&guide_file, guide("News")).unwrap();
    let (pa, pb) = (Ports::new(), Ports::new());
    let a = LinkNode::start_full(
        rig.root(),
        "a",
        pa,
        json!({ "peers": [peer("b", KEY_A)] }),
        json!([{
            "id": "ch1", "name": "Channel One",
            "inputs": [file_input("main")],
            "outputs": [{ "type": "link", "id": "link" }],
            "epg": { "source": "guide", "channel": "c1", "schedule": false }
        }]),
        &json!(["api"]),
        &json!({ "epg": { "sources": [{ "id": "guide", "path": guide_file.display().to_string() }] } }),
        &[("GAMMITY_LINK_EPG_REBUILD_S", "2")],
    );
    let b = LinkNode::start_full(
        rig.root(),
        "b",
        pb,
        json!({ "upstreams": [upstream("a", pa, "b", KEY_A)] }),
        json!([{
            "id": "ch1",
            "inputs": [{ "type": "gammity", "id": "main", "from": ["a"] }],
            "outputs": [{ "type": "http_ts", "id": "http" }]
        }]),
        &json!(["api", "play"]),
        &json!({}),
        &[
            ("GAMMITY_LINK_EPG_REFRESH_S", "2"),
            ("GAMMITY_LINK_EPG_FOLLOW_UP_S", "6"),
        ],
    );
    wait_until("B is on air", SECS_20, || b.on_air("ch1"));
    // A's p/f passes through B, which generates nothing.
    wait_until("B passes A's EIT", SECS_20, || {
        b.row("ch1")["derived"]
            .as_array()
            .is_some_and(|d| d.iter().any(|p| p["kind"] == "epg"))
            && edge_eit(&b) == (false, true)
    });

    a.edit(|c| c["link"]["peers"][0]["filter"] = json!({ "drop": ["eit"] }));
    wait_until("B generates its own EIT", Duration::from_secs(40), || {
        edge_eit(&b) == (true, true)
    });

    a.edit(|c| {
        c["link"]["peers"][0]
            .as_object_mut()
            .unwrap()
            .remove("filter");
    });
    wait_until("B passes A's EIT again", Duration::from_secs(40), || {
        edge_eit(&b) == (false, true)
    });
}
