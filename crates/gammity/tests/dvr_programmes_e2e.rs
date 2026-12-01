//! Catch-up by programme end to end (task 10.5, AD-21): a real stream records into its DVR
//! archive while the EPG manager loads an XMLTV file whose programmes are a few seconds long,
//! so a short recording stands in for the 10 minute one of the plan. The programmes API marks
//! the right programmes and the URL it returns plays; `programme-{unix}.m3u8` redirects to the
//! same range. With `ffprobe` on the machine the redirect is also played through a real
//! client.
//!
//! This test records for about 40 seconds, so it is in the slow set of `.config/nextest.toml`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use common::{Server, fixture};
use serde_json::Value;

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

fn xmltv(programmes: &[(i64, i64, &str)]) -> String {
    let mut out = String::from(
        "<tv>\n  <channel id=\"ch1.nl\"><display-name>Channel 1</display-name></channel>\n",
    );
    for (start, stop, title) in programmes {
        out.push_str(&format!(
            "  <programme start=\"{}\" stop=\"{}\" channel=\"ch1.nl\"><title lang=\"nld\">{title}</title></programme>\n",
            xmltv_time(*start),
            xmltv_time(*stop),
        ));
    }
    out.push_str("</tv>\n");
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_recorded_programme_is_listed_and_plays_by_its_time() {
    // The guide is relative to the moment the test starts; the recording starts a few seconds
    // later and runs until the "Middle" programme is over. ("Past" ended before the
    // test: the guide keeps ended programmes for the retention of the archive.)
    let t = now();
    let dir = std::env::temp_dir().join(format!("gammity-dvr-prog-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let xml = dir.join("guide.xml");
    std::fs::write(
        &xml,
        xmltv(&[
            (t - 3600, t - 60, "Past"),
            (t - 30, t + 12, "Start"),
            (t + 15, t + 35, "Middle"),
            (t + 35, t + 7200, "Open"),
            (t + 7200, t + 10_800, "Later"),
        ]),
    )
    .unwrap();
    let text = format!(
        r#"{{ "version": 1,
          "settings": {{ "dvr": {{ "dir": "dvr", "min_free_gb": 1 }} }},
          "epg": {{ "sources": [{{ "id": "guide", "type": "xmltv", "path": "{}" }}] }},
          "streams": [{{
            "id": "ch1",
            "inputs": [{{ "type": "file", "id": "f", "path": "{}" }}],
            "outputs": [{{ "type": "http_ts", "id": "http" }}],
            "epg": {{ "source": "guide", "channel": "ch1.nl", "language": "nld" }},
            "dvr": {{ "retention_h": 24, "segment_s": 1 }}
          }}] }}"#,
        xml.display(),
        fixture("h264_aac_spts.ts"),
    );
    let s = Server::start_with_guide("dvr-programmes", &text).await;

    // The guide is loaded and the recording has run past the end of "Middle".
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        let info = s.get("/api/v1/streams/ch1/dvr").await.json();
        let to_ms = info["data"]["to_ms"].as_i64().unwrap_or(0);
        let guide = s.get("/api/v1/epg/sources").await.json();
        let loaded = guide["data"]
            .as_array()
            .is_some_and(|l| l.iter().any(|x| x["events"].as_u64().unwrap_or(0) >= 5));
        if to_ms >= (t + 37) * 1000 && loaded {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "no recording or guide yet: {info} {guide}"
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    }

    // What the archive holds of each programme.
    let r = s
        .get(&format!(
            "/api/v1/streams/ch1/dvr/programmes?from={}&to={}",
            t - 4000,
            t + 12_000
        ))
        .await;
    assert_eq!(r.status, 200, "{}", r.text);
    let data = r.json()["data"].clone();
    let rows = data["programmes"].as_array().unwrap();
    let by_title = |title: &str| -> Value {
        rows.iter()
            .find(|p| p["title"] == title)
            .cloned()
            .unwrap_or_else(|| panic!("no {title} in {data}"))
    };
    assert_eq!(by_title("Past")["recorded"], "none", "{data}");
    assert!(by_title("Past").get("url").is_none());
    assert_eq!(by_title("Start")["recorded"], "partial", "{data}");
    assert_eq!(by_title("Middle")["recorded"], "full", "{data}");
    assert_eq!(by_title("Open")["recorded"], "partial", "{data}");
    assert_eq!(by_title("Later")["recorded"], "none", "{data}");
    assert!(by_title("Later").get("url").is_none());

    // The URL of "Middle" plays: a VOD playlist of its 20 seconds (segments snap outward).
    let middle = by_title("Middle");
    let url = middle["url"].as_str().unwrap();
    assert_eq!(url, format!("/dvr/ch1/index-{}-20.m3u8", t + 15));
    let playlist = s.get(url).await;
    assert_eq!(playlist.status, 200, "{}", playlist.text);
    let segments: Vec<&str> = playlist
        .text
        .lines()
        .filter(|l| !l.starts_with('#') && !l.is_empty())
        .collect();
    assert!(
        (19..=23).contains(&segments.len()),
        "{} segments in {}",
        segments.len(),
        playlist.text
    );
    let first = s.get(&format!("/dvr/ch1/{}", segments[0])).await;
    assert_eq!(first.status, 200);

    // A time inside the programme redirects to the same range, with the query string.
    let r = s
        .get(&format!("/dvr/ch1/programme-{}.m3u8?x=1", t + 25))
        .await;
    assert_eq!(r.status, 302);
    assert_eq!(
        r.headers.get("location").and_then(|v| v.to_str().ok()),
        Some(format!("{url}?x=1").as_str())
    );
    // Nothing is recorded of "Later"; the guide has nothing a day from now.
    assert_eq!(
        s.get(&format!("/dvr/ch1/programme-{}.m3u8", t + 7300))
            .await
            .status,
        404
    );
    assert_eq!(
        s.get(&format!("/dvr/ch1/programme-{}.m3u8", t + 86_400))
            .await
            .status,
        404
    );

    // A real client follows the redirect and finds the programme's length.
    if let Ok(out) = std::process::Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "csv=p=0",
            &format!("http://{}/dvr/ch1/programme-{}.m3u8", s.addr, t + 25),
        ])
        .output()
    {
        let secs: f64 = String::from_utf8_lossy(&out.stdout)
            .trim()
            .parse()
            .unwrap_or_else(|_| panic!("ffprobe: {out:?}"));
        assert!(
            (19.0..=24.0).contains(&secs),
            "ffprobe saw {secs} s for a 20 s programme"
        );
    }
}
