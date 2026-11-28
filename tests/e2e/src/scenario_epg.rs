//! EPG scenario: an XMLTV file (written by the test, with programmes around "now") as EPG
//! source, a file input stream with an `epg` section, read back over HTTP-TS. The generated
//! EIT is checked with our own parser and, when installed, with TSDuck.

use std::time::Duration;

use gammity_ts::packet::{TS_PACKET_SIZE, TsPacket};
use gammity_ts::{Eit, SectionAssembler};
use serde_json::json;

use crate::capture::{Capture, play};
use crate::config::{file_input, http_output};
use crate::process::{Gammity, StartOptions, TempDir, fixture};
use crate::scenario_processing::sdts;
use crate::tools;

/// Civil date and time (UTC) of Unix seconds: (year, month, day, hour, minute, second).
pub fn civil(unix: i64) -> (i64, u32, u32, u32, u32, u32) {
    let days = unix.div_euclid(86_400);
    let secs = unix.rem_euclid(86_400);
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (
        year,
        month,
        day,
        (secs / 3600) as u32,
        (secs % 3600 / 60) as u32,
        (secs % 60) as u32,
    )
}

/// XMLTV time notation, UTC (`20261128103000 +0000`).
pub fn xmltv_time(unix: i64) -> String {
    let (y, mo, d, h, mi, s) = civil(unix);
    format!("{y:04}{mo:02}{d:02}{h:02}{mi:02}{s:02} +0000")
}

/// The time as TSDuck prints it (`2026/11/28 10:30:00`).
pub fn tsduck_time(unix: i64) -> String {
    let (y, mo, d, h, mi, s) = civil(unix);
    format!("{y:04}/{mo:02}/{d:02} {h:02}:{mi:02}:{s:02}")
}

/// Title of the programme on air in the fixture XMLTV (non-ASCII on purpose).
pub const NOW_TITLE: &str = "Nieuws: Één ☕ café";
/// Title of the next programme.
pub const NEXT_TITLE: &str = "Wéérbericht";

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// An XMLTV document for channel `ch1`: a programme that started ten minutes before `now`
/// (minute-aligned) and lasts 30 minutes, the next one, and hourly programmes after that.
/// Returns the document and the start of the programme on air.
pub fn xmltv(now: i64) -> (String, i64) {
    let start = now - now.rem_euclid(60) - 600;
    let mut programmes = vec![
        (
            start,
            start + 1800,
            NOW_TITLE.to_owned(),
            "Ünïcode ‘beschrijving’",
        ),
        (
            start + 1800,
            start + 3600,
            NEXT_TITLE.to_owned(),
            "Het weer",
        ),
    ];
    for i in 0..10 {
        let s = start + 3600 + i * 3600;
        programmes.push((s, s + 3600, format!("Programma {i}"), "Later"));
    }
    let mut doc = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<tv>\n  <channel id=\"ch1\"><display-name>Kanaal 1</display-name></channel>\n",
    );
    for (s, e, title, desc) in programmes {
        doc.push_str(&format!(
            "  <programme channel=\"ch1\" start=\"{}\" stop=\"{}\">\n    <title lang=\"nl\">{}</title>\n    <desc lang=\"nl\">{}</desc>\n    <category lang=\"en\">News</category>\n    <rating system=\"kijkwijzer\"><value>12</value></rating>\n  </programme>\n",
            xmltv_time(s),
            xmltv_time(e),
            escape(&title),
            escape(desc)
        ));
    }
    doc.push_str("</tv>\n");
    (doc, start)
}

/// Every EIT section of a capture (CRC checked).
pub fn eits(data: &[u8]) -> Vec<Eit> {
    let mut asm = SectionAssembler::new();
    let mut out = Vec::new();
    for raw in data.as_chunks::<TS_PACKET_SIZE>().0 {
        let p = TsPacket::new(raw);
        if p.pid() == 0x12 {
            asm.push(&p, |s| out.push(Eit::parse(s).expect("EIT CRC")));
        }
    }
    out
}

fn title(eit: &Eit) -> Option<String> {
    eit.events
        .first()
        .and_then(|e| e.short_event())
        .map(|s| s.event_name.decode())
}

/// XMLTV file -> EPG source -> stream with `epg` (file input, HTTP-TS output) -> EIT p/f and
/// schedule with the right titles and times.
pub async fn xmltv_to_eit(fx: &str) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_secs() as i64;
    let (doc, start) = xmltv(now);
    let dir = TempDir::new("epg");
    let path = dir.path().join("guide.xml");
    std::fs::write(&path, doc).expect("write XMLTV");

    let mut input = file_input(fx);
    input["id"] = json!("in");
    let mut g = Gammity::start_with(
        json!([{
            "id": "s1",
            "inputs": [input],
            "outputs": [http_output()],
            "processing": { "set_pnr": 7, "set_tsid": 70, "service": { "name": "EPG test" } },
            "epg": { "source": "guide", "channel": "ch1", "language": "nld", "schedule_days": 1 }
        }]),
        StartOptions {
            extra: Some(json!({ "epg": { "sources": [{ "id": "guide", "path": path }] } })),
            ..StartOptions::default()
        },
    );

    // At least two present/following repetitions (every 2 s) and one of the schedule (10 s
    // for today's segments): the fixtures last 2 s, so seven passes are about 14 s.
    let want = fixture(fx).len() * 7;
    let mut cap: Option<Capture> = None;
    for _ in 0..5 {
        let c = play(&mut g, "s1", want).await;
        // The source loads on its own; the first seconds may carry empty p/f.
        if eits(&c.data)
            .iter()
            .any(|e| e.table_id == 0x50 && !e.events.is_empty())
        {
            cap = Some(c);
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    let cap = cap.unwrap_or_else(|| panic!("no generated EIT schedule:\n{}", g.log()));
    let all = eits(&cap.data);
    for e in &all {
        assert!(
            e.table_id == 0x4E || e.table_id == 0x50,
            "table {:#x}",
            e.table_id
        );
        assert_eq!((e.service_id, e.transport_stream_id), (7, 70), "EIT ids");
    }

    let present: Vec<&Eit> = all
        .iter()
        .filter(|e| e.table_id == 0x4E && e.section_number == 0 && !e.events.is_empty())
        .collect();
    assert!(!present.is_empty(), "present event sent");
    let p = present.last().expect("present");
    assert_eq!(title(p).as_deref(), Some(NOW_TITLE));
    let ev = &p.events[0];
    assert_eq!(ev.start_unix(), Some(start));
    assert_eq!(ev.end_unix(), Some(start + 1800));
    assert_eq!(ev.running_status, 4);
    assert_eq!(
        ev.short_event().expect("short event").text.decode(),
        "Ünïcode ‘beschrijving’"
    );
    let following = all
        .iter()
        .rfind(|e| e.table_id == 0x4E && e.section_number == 1)
        .expect("following");
    assert_eq!(title(following).as_deref(), Some(NEXT_TITLE));
    assert_eq!(following.events[0].start_unix(), Some(start + 1800));

    let schedule_titles: Vec<String> = all
        .iter()
        .filter(|e| e.table_id == 0x50)
        .flat_map(|e| e.events.iter())
        .filter_map(|e| e.short_event().map(|s| s.event_name.decode()))
        .collect();
    assert!(
        schedule_titles.iter().any(|t| t == "Programma 0"),
        "schedule: {schedule_titles:?}"
    );

    let sdt = &sdts(&cap.data).last().expect("SDT").clone();
    assert!(sdt.services[0].eit_present_following);
    assert!(sdt.services[0].eit_schedule);

    if tools::have("tsp") {
        let file = cap.path();
        let report = tools::tsp_tables(&file, 0x12);
        assert!(
            report.contains(NOW_TITLE),
            "TSDuck does not show the present title:\n{report}"
        );
        assert!(report.contains(NEXT_TITLE), "TSDuck: next title:\n{report}");
        assert!(
            report.contains(&tsduck_time(start)),
            "TSDuck does not show the start time {}:\n{report}",
            tsduck_time(start)
        );
        assert!(
            report.contains("Programma 0"),
            "TSDuck: schedule:\n{report}"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_dates() {
        assert_eq!(civil(0), (1970, 1, 1, 0, 0, 0));
        assert_eq!(civil(1_764_288_000 + 3661), (2025, 11, 28, 1, 1, 1));
        assert_eq!(civil(951_782_400), (2000, 2, 29, 0, 0, 0));
        assert_eq!(xmltv_time(1_764_288_000), "20251128000000 +0000");
    }
}
