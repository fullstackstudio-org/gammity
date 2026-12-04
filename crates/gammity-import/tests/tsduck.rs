//! TSDuck XML import: goldens against sections compiled by TSDuck itself, and the error and
//! warning paths.

#![allow(clippy::unwrap_used)]

use gammity_config::custom_table::{sections_of, util::to_hex};
use gammity_config::model::{DescriptorDef, TableDef};
use gammity_import::tsduck::import_tsduck_xml;

const XML: &str = include_str!("fixtures/tsduck/tables.xml");
const BIN: &[u8] = include_bytes!("fixtures/tsduck/tables.bin");

/// The sections of a `tstabcomp` binary file, back to back.
fn split(mut bin: &[u8]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    while bin.len() >= 3 {
        let len = 3 + (usize::from(bin[1] & 0x0F) << 8 | usize::from(bin[2]));
        out.push(bin[..len].to_vec());
        bin = &bin[len..];
    }
    out
}

#[test]
fn imported_tables_encode_exactly_like_tsduck() {
    let import = import_tsduck_xml(XML).unwrap();
    assert!(import.warnings.is_empty(), "{:?}", import.warnings);
    let ours: Vec<Vec<u8>> = import
        .tables
        .iter()
        .flat_map(|t| sections_of(t).unwrap_or_else(|e| panic!("{:?}: {e}", t.name)))
        .collect();
    let theirs = split(BIN);
    for (i, (a, b)) in ours.iter().zip(&theirs).enumerate() {
        assert_eq!(to_hex(a), to_hex(b), "section {i} (table_id {:#04x})", b[0]);
    }
    assert_eq!(ours.len(), theirs.len());
}

#[test]
fn metadata_sets_the_pid_and_names_are_given() {
    let import = import_tsduck_xml(XML).unwrap();
    let bat = import
        .tables
        .iter()
        .find(|t| matches!(t.table, Some(TableDef::Bat(_))))
        .unwrap();
    assert_eq!(bat.pid, Some(17));
    assert_eq!(bat.name.as_deref(), Some("BAT 5"));
    let ait = import
        .tables
        .iter()
        .find(|t| matches!(t.table, Some(TableDef::Ait(_))))
        .unwrap();
    assert_eq!(ait.pid, Some(0x1F00));
}

#[test]
fn unknown_descriptors_and_tables_are_left_out_with_a_warning() {
    let xml = r#"<?xml version="1.0"?>
<tsduck>
  <SDT transport_stream_id="1" original_network_id="1">
    <service service_id="1">
      <service_descriptor service_type="1" service_provider_name="P" service_name="N"/>
      <CI_ancillary_data_descriptor><ancillary_data>00</ancillary_data></CI_ancillary_data_descriptor>
    </service>
  </SDT>
  <RST/>
</tsduck>"#;
    let import = import_tsduck_xml(xml).unwrap();
    assert_eq!(import.tables.len(), 1);
    assert_eq!(import.warnings.len(), 2, "{:?}", import.warnings);
    assert!(import.warnings[0].contains("CI_ancillary_data_descriptor"));
    assert!(import.warnings[1].contains("RST"));
    let Some(TableDef::Sdt(sdt)) = &import.tables[0].table else {
        panic!("an SDT");
    };
    assert!(matches!(
        sdt.services[0].descriptors.as_slice(),
        [DescriptorDef::Service { .. }]
    ));
}

#[test]
fn clear_errors() {
    let err = import_tsduck_xml("<tv/>").unwrap_err();
    assert!(err.contains("<tsduck>"), "{err}");
    let err = import_tsduck_xml("<tsduck><PAT/></tsduck>").unwrap_err();
    assert!(err.contains("transport_stream_id"), "{err}");
    let err = import_tsduck_xml("<tsduck><PAT transport_stream_id=\"x\"/></tsduck>").unwrap_err();
    assert!(err.contains("not a valid number"), "{err}");
    assert!(import_tsduck_xml("<tsduck><PAT").is_err());
}
