use super::util::{parse_hex, to_hex};
use super::*;
use crate::model::*;
use gammity_ts::crc32_mpeg2;

fn table(json: &str) -> TableDef {
    serde_json::from_str(json).expect("valid table JSON")
}

fn entry(json: &str) -> CustomTable {
    serde_json::from_str(json).expect("valid entry JSON")
}

fn round_trip(def: &TableDef) {
    let sections = encode_table(def).expect("encodes");
    for s in &sections {
        let long = s[1] & 0x80 != 0;
        if long || s[0] == table_ids::TOT {
            let end = s.len() - 4;
            assert_eq!(
                crc32_mpeg2(&s[..end]).to_be_bytes(),
                s[end..],
                "CRC of {}",
                to_hex(s)
            );
        }
    }
    let back = decode_table(&sections).expect("decodes");
    assert_eq!(&back, def, "decode(encode(x)) == x");
    assert_eq!(encode_table(&back).expect("re-encodes"), sections);
}

fn all_tables() -> Vec<TableDef> {
    vec![
        table(
            r#"{"type":"pat","transport_stream_id":1,"network_pid":16,
            "programs":[{"program_number":1,"program_map_pid":256},{"program_number":2,"program_map_pid":512}]}"#,
        ),
        table(
            r#"{"type":"pmt","program_number":1,"pcr_pid":257,
            "descriptors":[{"type":"ca","ca_system_id":256,"ca_pid":7000,"private_data":"0102"}],
            "streams":[{"stream_type":27,"elementary_pid":257},
                       {"stream_type":3,"elementary_pid":258,"descriptors":[
                          {"type":"iso_639_language","languages":[{"code":"eng","audio_type":0}]},
                          {"type":"stream_identifier","component_tag":2}]},
                       {"stream_type":6,"elementary_pid":259,"descriptors":[
                          {"type":"registration","format_identifier":1094921523,"additional_identification_info":"aa"},
                          {"type":"generic","tag":106,"data":"00"}]}]}"#,
        ),
        table(r#"{"type":"cat","descriptors":[{"type":"ca","ca_system_id":2816,"ca_pid":7001}]}"#),
        table(
            r#"{"type":"nit","network_id":8720,
            "descriptors":[{"type":"network_name","network_name":"Example Net"}],
            "transport_streams":[{"transport_stream_id":1001,"original_network_id":8720,"descriptors":[
               {"type":"service_list","services":[{"service_id":101,"service_type":25}]},
               {"type":"cable_delivery_system","frequency":378000000,"fec_outer":2,"modulation":5,"symbol_rate":6900000,"fec_inner":15},
               {"type":"private_data_specifier","private_data_specifier":40},
               {"type":"logical_channel_number","services":[{"service_id":101,"logical_channel_number":1},
                                                             {"service_id":102,"logical_channel_number":2,"visible_service":false}]}]},
             {"transport_stream_id":1002,"original_network_id":8720,"descriptors":[
               {"type":"satellite_delivery_system","frequency":11727000000,"orbital_position":"19.2","east":true,
                "polarization":1,"roll_off":0,"modulation_system":1,"modulation_type":2,"symbol_rate":27500000,"fec_inner":3}]},
             {"transport_stream_id":1003,"original_network_id":8720,"descriptors":[
               {"type":"terrestrial_delivery_system","centre_frequency":474000000,"constellation":2,
                "code_rate_hp_stream":1,"guard_interval":2,"transmission_mode":1}]}]}"#,
        ),
        table(r#"{"type":"nit","actual":false,"network_id":5}"#),
        table(
            r#"{"type":"bat","bouquet_id":5,"descriptors":[{"type":"bouquet_name","bouquet_name":"B"}],
            "transport_streams":[{"transport_stream_id":2,"original_network_id":3}]}"#,
        ),
        table(
            r#"{"type":"sdt","transport_stream_id":2,"original_network_id":3,
            "services":[{"service_id":1,"running_status":4,"eit_present_following":true,"descriptors":[
              {"type":"service","service_type":1,"service_provider_name":"P","service_name":"N"}]},
              {"service_id":2,"free_ca_mode":true,"eit_schedule":true}]}"#,
        ),
        table(r#"{"type":"sdt","actual":false,"transport_stream_id":9,"original_network_id":3}"#),
        table(
            r#"{"type":"eit","service_id":1,"transport_stream_id":2,"original_network_id":3,
            "events":[{"event_id":10,"start_time":"2026-12-03 20:00:00","duration":"01:00:00","running_status":4,
              "descriptors":[{"type":"short_event","language_code":"eng","event_name":"News","text":"Today"},
                {"type":"extended_event","language_code":"eng","items":[{"description":"Director","name":"X"}],"text":"More"},
                {"type":"content","contents":[{"content_nibble_level_1":2,"content_nibble_level_2":0}]},
                {"type":"parental_rating","countries":[{"country_code":"NLD","rating":9}]},
                {"type":"component","stream_content":5,"component_type":11,"language_code":"nld","text":"HD"}]},
              {"event_id":11,"start_time":"2026-12-03 21:00:00","duration":"00:30:00"}]}"#,
        ),
        table(
            r#"{"type":"eit","schedule":1,"actual":false,"service_id":1,"transport_stream_id":2,"original_network_id":3,
            "last_table_id":98,"events":[{"event_id":10,"start_time":"2026-12-04 20:00:00","duration":"01:00:00"}]}"#,
        ),
        table(r#"{"type":"tdt","utc_time":"2026-12-03 20:00:00"}"#),
        table(
            r#"{"type":"tot","utc_time":"2026-12-03 20:00:00","descriptors":[{"type":"local_time_offset","regions":[
            {"country_code":"NLD","local_time_offset":60,"time_of_change":"2027-03-28 01:00:00","next_time_offset":120},
            {"country_code":"BRA","country_region_id":2,"local_time_offset":-180,"time_of_change":"2027-03-28 01:00:00","next_time_offset":-180}]}]}"#,
        ),
        table(
            r#"{"type":"ait","application_type":16,"descriptors":[
            {"type":"transport_protocol","protocol_id":3,"transport_protocol_label":1,"urls":[{"base":"http://example.com/app/","extensions":["x"]}]}],
            "applications":[{"organization_id":4660,"application_id":5,"application_control_code":1,"descriptors":[
              {"type":"application","profiles":[{"application_profile":0,"version":"1.1.1"}],"service_bound":true,"visibility":3,"application_priority":1,"transport_protocol_labels":[1]},
              {"type":"application_name","names":[{"language_code":"eng","application_name":"App"}]},
              {"type":"simple_application_location","initial_path":"index.html"},
              {"type":"transport_protocol","protocol_id":1,"transport_protocol_label":2,"selector_bytes":"0005"}]}]}"#,
        ),
        table(
            r#"{"type":"generic_long","table_id":128,"table_id_extension":7,"sections":["010203","04"]}"#,
        ),
        table(r#"{"type":"generic_short","table_id":114,"payload":"abcdef"}"#),
        table(
            r#"{"type":"pmt","program_number":3,"descriptors":[{"type":"data_broadcast_id","data_broadcast_id":262,"selector_bytes":"01"}]}"#,
        ),
    ]
}

#[test]
fn every_table_round_trips() {
    for def in all_tables() {
        round_trip(&def);
    }
}

/// Sections compiled by TSDuck 3.45 (`tstabcomp`) from the same tables in its XML format.
/// The import of that XML is tested against the same bytes in `gammity-import`.
pub(crate) const TSDUCK_GOLDEN: &[(&str, &str)] = &[
    (
        r#"{"type":"eit","service_id":1,"transport_stream_id":2,"original_network_id":3,
            "events":[{"event_id":10,"start_time":"2026-12-03 20:00:00","duration":"01:00:00","running_status":4,
              "descriptors":[{"type":"short_event","language_code":"eng","event_name":"News","text":"Today"}]}]}"#,
        "4ef02b0001c1000000020003004e000aefc120000001000080104d0e656e67044e65777305546f6461793e20123c",
    ),
    (
        r#"{"type":"eit","schedule":0,"service_id":1,"transport_stream_id":2,"original_network_id":3,
            "events":[{"event_id":10,"start_time":"2026-12-03 20:00:00","duration":"01:00:00"},
                      {"event_id":11,"start_time":"2026-12-03 21:00:00","duration":"01:00:00"},
                      {"event_id":12,"start_time":"2026-12-04 02:00:00","duration":"01:00:00"}]}"#,
        "50f0330001c10000000200030050000aefc12000000100000000000befc12100000100000000000cefc202000001000000004c8d7b58",
    ),
    (
        r#"{"type":"sdt","transport_stream_id":2,"original_network_id":3,
            "services":[{"service_id":1,"running_status":4,"descriptors":[
              {"type":"service","service_type":1,"service_provider_name":"P","service_name":"N"}]}]}"#,
        "42f0180002c100000003ff0001fc80074805010150014ec7d88066",
    ),
    (
        r#"{"type":"bat","bouquet_id":5,"descriptors":[{"type":"bouquet_name","bouquet_name":"B"}],
            "transport_streams":[{"transport_stream_id":2,"original_network_id":3}]}"#,
        "4af0160005c10000f003470142f00600020003f0002b513418",
    ),
    (r#"{"type":"cat"}"#, "01b009ffffc10000d66da242"),
    (
        r#"{"type":"tot","utc_time":"2026-12-03 20:00:00","descriptors":[{"type":"local_time_offset","regions":[
            {"country_code":"NLD","local_time_offset":60,"time_of_change":"2027-03-28 01:00:00","next_time_offset":120}]}]}"#,
        "73701aefc1200000f00f580d4e4c44020100f0340100000200a71a9256",
    ),
    (
        r#"{"type":"ait","application_type":16,"applications":[{"organization_id":4660,"application_id":5,
            "application_control_code":1,"descriptors":[{"type":"application_name","names":[{"language_code":"eng","application_name":"App"}]}]}]}"#,
        "74f01f0010c10000f000f01200001234000501f0090107656e67034170704f3f5455",
    ),
];

#[test]
fn tsduck_golden_sections() {
    for (json, hex) in TSDUCK_GOLDEN {
        let sections = encode_table(&table(json)).expect("encodes");
        assert_eq!(sections.len(), 1);
        assert_eq!(to_hex(&sections[0]), *hex, "{json}");
    }
}

#[test]
fn compile_fills_pid_interval_and_identity() {
    let c = compile(&entry(
        r#"{"table":{"type":"sdt","transport_stream_id":2,"original_network_id":3}}"#,
    ))
    .expect("compiles");
    assert_eq!(
        (c.pid, c.interval_ms, c.table_id, c.extension),
        (0x11, 500, 0x42, 2)
    );
    assert_eq!(c.identity(), (0x42, 0));
    assert!(!c.live_time);
    let c = compile(&entry(r#"{"table":{"type":"tdt"}}"#)).expect("compiles");
    assert!(c.live_time);
    assert_eq!((c.pid, c.interval_ms), (0x14, 5000));
    let e = compile(&entry(r#"{"table":{"type":"pmt","program_number":1}}"#)).expect_err("pid");
    assert_eq!(e.path, "pid");
}

#[test]
fn raw_sections_get_their_crc() {
    // A PAT with a wrong CRC, given in hex and in base64.
    let pat = parse_hex("00b00d0001c100000001e100deadbeef").expect("hex");
    let c = compile(&entry(&format!(r#"{{"hex":["{}"]}}"#, to_hex(&pat)))).expect("compiles");
    let s = &c.sections[0];
    assert_eq!(
        crc32_mpeg2(&s[..s.len() - 4]).to_be_bytes(),
        s[s.len() - 4..]
    );
    assert_eq!((c.pid, c.table_id, c.extension), (0, 0, 1));
    let b64 = util::to_base64(&pat);
    let c2 = compile(&entry(&format!(r#"{{"base64":["{b64}"]}}"#))).expect("compiles");
    assert_eq!(c2.sections, c.sections);
}

#[test]
fn clear_problems() {
    let e = compile(&entry(r#"{"hex":["0000b0ff0001"]}"#)).expect_err("length");
    assert!(e.message.contains("section_length"), "{e}");
    let e = compile(&entry(r#"{}"#)).expect_err("nothing");
    assert!(e.message.contains("table"), "{e}");
    let e = compile(&entry(r#"{"hex":["00"],"base64":["AA=="]}"#)).expect_err("both");
    assert!(e.message.contains("only one"), "{e}");
    let e = encode_table(&table(
        r#"{"type":"sdt","transport_stream_id":1,"original_network_id":1,"services":[{"service_id":1,
            "descriptors":[{"type":"service","service_type":1,"service_name":"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"}]}]}"#,
    ))
    .expect_err("long name");
    assert_eq!(e.path, "table.services[0].descriptors[0].service_name");
    let e = encode_table(&table(
        r#"{"type":"eit","service_id":1,"transport_stream_id":1,"original_network_id":1,"events":[
            {"event_id":1,"start_time":"2026-13-01 00:00:00","duration":"01:00:00"}]}"#,
    ))
    .expect_err("bad date");
    assert_eq!(e.path, "table.events[0].start_time");
    let e = encode_table(&table(
        r#"{"type":"generic_long","table_id":1,"sections":[]}"#,
    ))
    .expect_err("no sections");
    assert!(e.message.contains("at least one"), "{e}");
}

#[test]
fn a_large_table_is_split_over_sections() {
    let programs: Vec<String> = (1..=600)
        .map(|i| format!(r#"{{"program_number":{i},"program_map_pid":{}}}"#, 32 + i))
        .collect();
    let def = table(&format!(
        r#"{{"type":"pat","transport_stream_id":1,"programs":[{}]}}"#,
        programs.join(",")
    ));
    let sections = encode_table(&def).expect("encodes");
    assert_eq!(sections.len(), 3);
    for (i, s) in sections.iter().enumerate() {
        assert!(s.len() <= 1024);
        assert_eq!((s[6], s[7]), (i as u8, 2));
    }
    round_trip(&def);
    let services: Vec<String> = (1..=200)
        .map(|i| {
            format!(r#"{{"service_id":{i},"descriptors":[{{"type":"service","service_type":1,"service_name":"Service number {i}"}}]}}"#)
        })
        .collect();
    let def = table(&format!(
        r#"{{"type":"sdt","transport_stream_id":1,"original_network_id":1,"services":[{}]}}"#,
        services.join(",")
    ));
    assert!(encode_table(&def).expect("encodes").len() > 1);
    round_trip(&def);
}

#[test]
fn unknown_descriptors_decode_as_generic() {
    // Tag 0x83 without a private data specifier, and a service descriptor whose text uses
    // another character table: both stay generic so the bytes survive.
    let def = table(
        r#"{"type":"sdt","transport_stream_id":1,"original_network_id":1,"services":[{"service_id":1,"descriptors":[
            {"type":"generic","tag":131,"data":"0001fc01"},
            {"type":"generic","tag":72,"data":"0100041000014e"}]}]}"#,
    );
    round_trip(&def);
}

#[test]
fn present_and_following_go_into_sections_0_and_1() {
    let sections = encode_table(&table(
        r#"{"type":"eit","service_id":1,"transport_stream_id":2,"original_network_id":3,"events":[
            {"event_id":1,"start_time":"2026-12-03 20:00:00","duration":"01:00:00"},
            {"event_id":2,"start_time":"2026-12-03 21:00:00","duration":"01:00:00"}]}"#,
    ))
    .expect("encodes");
    assert_eq!(sections.len(), 2);
    for (i, s) in sections.iter().enumerate() {
        // section_number, last_section_number, segment_last_section_number.
        assert_eq!((s[6], s[7], s[12]), (i as u8, 1, 1));
        assert_eq!(u16::from_be_bytes([s[14], s[15]]), i as u16 + 1);
    }
    assert!(
        encode_table(&table(
            r#"{"type":"eit","service_id":1,"transport_stream_id":2,"original_network_id":3,"events":[
            {"event_id":1,"start_time":"2026-12-03 20:00:00","duration":"01:00:00"},
            {"event_id":2,"start_time":"2026-12-03 21:00:00","duration":"01:00:00"},
            {"event_id":3,"start_time":"2026-12-03 22:00:00","duration":"01:00:00"}]}"#,
        ))
        .is_err(),
        "three events do not fit present/following"
    );
}
