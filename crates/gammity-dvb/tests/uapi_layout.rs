//! Compares the hand-written kernel ABI of `src/uapi.rs` with the real UAPI headers: compiles
//! `tests/uapi_layout.c` with the system C compiler and checks every fact it prints.
//!
//! Runs on Linux when `linux/dvb/frontend.h` is installed (package `linux-libc-dev`) and `cc`
//! works; elsewhere it says it was skipped. No C code is part of the crate's build.

#![allow(clippy::unwrap_used)]

use std::{collections::BTreeMap, mem::offset_of, path::Path, process::Command};

use gammity_config::model::{
    Fec, GuardInterval, Hierarchy, Pilot, Rolloff, ToneBurst, TransmissionMode,
};
use gammity_dvb::{
    DeliverySystem, Voltage,
    params::{Inversion, Modulation},
    uapi::{
        self, DmxPesFilterParams, DtvProperties, DtvProperty, DvbDiseqcMasterCmd, DvbFrontendInfo,
    },
};

fn rust_facts() -> BTreeMap<&'static str, u64> {
    let u = |v: u32| u64::from(v);
    let s = |v: usize| v as u64;
    let mut f = BTreeMap::new();
    let mut put = |k: &'static str, v: u64| {
        f.insert(k, v);
    };
    put("sizeof_dvb_frontend_info", s(size_of::<DvbFrontendInfo>()));
    put(
        "offsetof_dvb_frontend_info_type",
        s(offset_of!(DvbFrontendInfo, fe_type)),
    );
    put(
        "offsetof_dvb_frontend_info_frequency_min",
        s(offset_of!(DvbFrontendInfo, frequency_min)),
    );
    put(
        "offsetof_dvb_frontend_info_caps",
        s(offset_of!(DvbFrontendInfo, caps)),
    );
    put(
        "sizeof_dvb_diseqc_master_cmd",
        s(size_of::<DvbDiseqcMasterCmd>()),
    );
    put(
        "offsetof_dvb_diseqc_master_cmd_msg_len",
        s(offset_of!(DvbDiseqcMasterCmd, msg_len)),
    );
    put(
        "sizeof_dmx_pes_filter_params",
        s(size_of::<DmxPesFilterParams>()),
    );
    put(
        "offsetof_dmx_pes_filter_params_input",
        s(offset_of!(DmxPesFilterParams, input)),
    );
    put(
        "offsetof_dmx_pes_filter_params_flags",
        s(offset_of!(DmxPesFilterParams, flags)),
    );
    put("sizeof_dtv_property", s(size_of::<DtvProperty>()));
    put("offsetof_dtv_property_u", s(offset_of!(DtvProperty, u)));
    put(
        "offsetof_dtv_property_result",
        s(offset_of!(DtvProperty, result)),
    );
    put("sizeof_dtv_property_u", s(uapi::DTV_UNION_SIZE));
    put("offsetof_dtv_property_u_buffer_len", 32);
    put("sizeof_dtv_stats", s(uapi::DTV_STATS_SIZE));
    put(
        "sizeof_dtv_fe_stats",
        s(1 + uapi::MAX_DTV_STATS * uapi::DTV_STATS_SIZE),
    );
    put("sizeof_dtv_properties", s(size_of::<DtvProperties>()));
    put(
        "offsetof_dtv_properties_props",
        s(offset_of!(DtvProperties, props)),
    );

    put("FE_GET_INFO", u(uapi::FE_GET_INFO));
    put(
        "FE_DISEQC_SEND_MASTER_CMD",
        u(uapi::FE_DISEQC_SEND_MASTER_CMD),
    );
    put("FE_DISEQC_SEND_BURST", u(uapi::FE_DISEQC_SEND_BURST));
    put("FE_SET_TONE", u(uapi::FE_SET_TONE));
    put("FE_SET_VOLTAGE", u(uapi::FE_SET_VOLTAGE));
    put(
        "FE_ENABLE_HIGH_LNB_VOLTAGE",
        u(uapi::FE_ENABLE_HIGH_LNB_VOLTAGE),
    );
    put("FE_READ_STATUS", u(uapi::FE_READ_STATUS));
    put("FE_READ_BER", u(uapi::FE_READ_BER));
    put("FE_READ_SIGNAL_STRENGTH", u(uapi::FE_READ_SIGNAL_STRENGTH));
    put("FE_READ_SNR", u(uapi::FE_READ_SNR));
    put(
        "FE_READ_UNCORRECTED_BLOCKS",
        u(uapi::FE_READ_UNCORRECTED_BLOCKS),
    );
    put("FE_SET_PROPERTY", u(uapi::FE_SET_PROPERTY));
    put("FE_GET_PROPERTY", u(uapi::FE_GET_PROPERTY));
    put("DMX_START", u(uapi::DMX_START));
    put("DMX_STOP", u(uapi::DMX_STOP));
    put("DMX_SET_PES_FILTER", u(uapi::DMX_SET_PES_FILTER));
    put("DMX_SET_BUFFER_SIZE", u(uapi::DMX_SET_BUFFER_SIZE));
    put("CA_RESET", u(uapi::CA_RESET));
    put("CA_GET_SLOT_INFO", u(uapi::CA_GET_SLOT_INFO));
    put("CA_CI_LINK", uapi::CA_CI_LINK as u64);
    put("CA_CI_MODULE_PRESENT", u(uapi::CA_CI_MODULE_PRESENT));
    put("CA_CI_MODULE_READY", u(uapi::CA_CI_MODULE_READY));
    put("sizeof_ca_slot_info", s(size_of::<uapi::CaSlotInfo>()));
    put(
        "offsetof_ca_slot_info_flags",
        s(offset_of!(uapi::CaSlotInfo, flags)),
    );

    for (k, v) in [
        ("DTV_TUNE", uapi::DTV_TUNE),
        ("DTV_CLEAR", uapi::DTV_CLEAR),
        ("DTV_FREQUENCY", uapi::DTV_FREQUENCY),
        ("DTV_MODULATION", uapi::DTV_MODULATION),
        ("DTV_BANDWIDTH_HZ", uapi::DTV_BANDWIDTH_HZ),
        ("DTV_INVERSION", uapi::DTV_INVERSION),
        ("DTV_SYMBOL_RATE", uapi::DTV_SYMBOL_RATE),
        ("DTV_INNER_FEC", uapi::DTV_INNER_FEC),
        ("DTV_PILOT", uapi::DTV_PILOT),
        ("DTV_ROLLOFF", uapi::DTV_ROLLOFF),
        ("DTV_DELIVERY_SYSTEM", uapi::DTV_DELIVERY_SYSTEM),
        ("DTV_API_VERSION", uapi::DTV_API_VERSION),
        ("DTV_CODE_RATE_HP", uapi::DTV_CODE_RATE_HP),
        ("DTV_CODE_RATE_LP", uapi::DTV_CODE_RATE_LP),
        ("DTV_GUARD_INTERVAL", uapi::DTV_GUARD_INTERVAL),
        ("DTV_TRANSMISSION_MODE", uapi::DTV_TRANSMISSION_MODE),
        ("DTV_HIERARCHY", uapi::DTV_HIERARCHY),
        ("DTV_STREAM_ID", uapi::DTV_STREAM_ID),
        ("DTV_ENUM_DELSYS", uapi::DTV_ENUM_DELSYS),
        ("DTV_STAT_SIGNAL_STRENGTH", uapi::DTV_STAT_SIGNAL_STRENGTH),
        ("DTV_STAT_CNR", uapi::DTV_STAT_CNR),
        (
            "DTV_STAT_PRE_ERROR_BIT_COUNT",
            uapi::DTV_STAT_PRE_ERROR_BIT_COUNT,
        ),
        (
            "DTV_STAT_PRE_TOTAL_BIT_COUNT",
            uapi::DTV_STAT_PRE_TOTAL_BIT_COUNT,
        ),
        (
            "DTV_STAT_POST_ERROR_BIT_COUNT",
            uapi::DTV_STAT_POST_ERROR_BIT_COUNT,
        ),
        (
            "DTV_STAT_POST_TOTAL_BIT_COUNT",
            uapi::DTV_STAT_POST_TOTAL_BIT_COUNT,
        ),
        (
            "DTV_STAT_ERROR_BLOCK_COUNT",
            uapi::DTV_STAT_ERROR_BLOCK_COUNT,
        ),
        (
            "DTV_SCRAMBLING_SEQUENCE_INDEX",
            uapi::DTV_SCRAMBLING_SEQUENCE_INDEX,
        ),
    ] {
        put(k, u(v));
    }
    put("DTV_IOCTL_MAX_MSGS", s(uapi::DTV_IOCTL_MAX_MSGS));
    put("MAX_DTV_STATS", s(uapi::MAX_DTV_STATS));

    for (k, sys) in [
        ("SYS_DVBC_ANNEX_A", DeliverySystem::DvbCAnnexA),
        ("SYS_DVBC_ANNEX_B", DeliverySystem::DvbCAnnexB),
        ("SYS_DVBC_ANNEX_C", DeliverySystem::DvbCAnnexC),
        ("SYS_DVBT", DeliverySystem::DvbT),
        ("SYS_DVBT2", DeliverySystem::DvbT2),
        ("SYS_DVBS", DeliverySystem::DvbS),
        ("SYS_DVBS2", DeliverySystem::DvbS2),
    ] {
        put(k, u(uapi::delivery_system(sys)));
    }
    for (k, m) in [
        ("QPSK", Modulation::Qpsk),
        ("QAM_16", Modulation::Qam16),
        ("QAM_32", Modulation::Qam32),
        ("QAM_64", Modulation::Qam64),
        ("QAM_128", Modulation::Qam128),
        ("QAM_256", Modulation::Qam256),
        ("QAM_AUTO", Modulation::Auto),
        ("PSK_8", Modulation::Psk8),
        ("APSK_16", Modulation::Apsk16),
        ("APSK_32", Modulation::Apsk32),
    ] {
        put(k, u(uapi::modulation(m)));
    }
    for (k, fec) in [
        ("FEC_NONE", Fec::None),
        ("FEC_1_2", Fec::R1_2),
        ("FEC_2_3", Fec::R2_3),
        ("FEC_3_4", Fec::R3_4),
        ("FEC_4_5", Fec::R4_5),
        ("FEC_5_6", Fec::R5_6),
        ("FEC_7_8", Fec::R7_8),
        ("FEC_8_9", Fec::R8_9),
        ("FEC_AUTO", Fec::Auto),
        ("FEC_3_5", Fec::R3_5),
        ("FEC_9_10", Fec::R9_10),
        ("FEC_2_5", Fec::R2_5),
        ("FEC_1_3", Fec::R1_3),
        ("FEC_1_4", Fec::R1_4),
    ] {
        put(k, u(uapi::code_rate(fec)));
    }
    for (k, r) in [
        ("ROLLOFF_35", Rolloff::R35),
        ("ROLLOFF_20", Rolloff::R20),
        ("ROLLOFF_25", Rolloff::R25),
        ("ROLLOFF_AUTO", Rolloff::Auto),
    ] {
        put(k, u(uapi::rolloff(r)));
    }
    put("PILOT_ON", u(uapi::pilot(Pilot::On)));
    put("PILOT_OFF", u(uapi::pilot(Pilot::Off)));
    put("PILOT_AUTO", u(uapi::pilot(Pilot::Auto)));
    put("INVERSION_AUTO", u(uapi::inversion(Inversion::Auto)));
    for (k, m) in [
        ("TRANSMISSION_MODE_2K", TransmissionMode::K2),
        ("TRANSMISSION_MODE_8K", TransmissionMode::K8),
        ("TRANSMISSION_MODE_AUTO", TransmissionMode::Auto),
        ("TRANSMISSION_MODE_4K", TransmissionMode::K4),
        ("TRANSMISSION_MODE_1K", TransmissionMode::K1),
        ("TRANSMISSION_MODE_16K", TransmissionMode::K16),
        ("TRANSMISSION_MODE_32K", TransmissionMode::K32),
    ] {
        put(k, u(uapi::transmission_mode(m)));
    }
    for (k, g) in [
        ("GUARD_INTERVAL_1_32", GuardInterval::G1_32),
        ("GUARD_INTERVAL_1_16", GuardInterval::G1_16),
        ("GUARD_INTERVAL_1_8", GuardInterval::G1_8),
        ("GUARD_INTERVAL_1_4", GuardInterval::G1_4),
        ("GUARD_INTERVAL_AUTO", GuardInterval::Auto),
        ("GUARD_INTERVAL_1_128", GuardInterval::G1_128),
        ("GUARD_INTERVAL_19_128", GuardInterval::G19_128),
        ("GUARD_INTERVAL_19_256", GuardInterval::G19_256),
    ] {
        put(k, u(uapi::guard_interval(g)));
    }
    for (k, h) in [
        ("HIERARCHY_NONE", Hierarchy::None),
        ("HIERARCHY_1", Hierarchy::A1),
        ("HIERARCHY_2", Hierarchy::A2),
        ("HIERARCHY_4", Hierarchy::A4),
        ("HIERARCHY_AUTO", Hierarchy::Auto),
    ] {
        put(k, u(uapi::hierarchy(h)));
    }
    put("SEC_VOLTAGE_13", u(uapi::voltage(Voltage::V13)));
    put("SEC_VOLTAGE_18", u(uapi::voltage(Voltage::V18)));
    put("SEC_VOLTAGE_OFF", u(uapi::voltage(Voltage::Off)));
    put("SEC_TONE_ON", u(uapi::SEC_TONE_ON));
    put("SEC_TONE_OFF", u(uapi::SEC_TONE_OFF));
    put("SEC_MINI_A", u(uapi::burst(ToneBurst::A)));
    put("SEC_MINI_B", u(uapi::burst(ToneBurst::B)));
    put("FE_HAS_SIGNAL", u(uapi::FE_HAS_SIGNAL));
    put("FE_HAS_CARRIER", u(uapi::FE_HAS_CARRIER));
    put("FE_HAS_VITERBI", u(uapi::FE_HAS_VITERBI));
    put("FE_HAS_SYNC", u(uapi::FE_HAS_SYNC));
    put("FE_HAS_LOCK", u(uapi::FE_HAS_LOCK));
    put("FE_TIMEDOUT", u(uapi::FE_TIMEDOUT));
    put(
        "FE_SCALE_NOT_AVAILABLE",
        u64::from(uapi::FE_SCALE_NOT_AVAILABLE),
    );
    put("FE_SCALE_DECIBEL", u64::from(uapi::FE_SCALE_DECIBEL));
    put("FE_SCALE_RELATIVE", u64::from(uapi::FE_SCALE_RELATIVE));
    put("FE_SCALE_COUNTER", u64::from(uapi::FE_SCALE_COUNTER));
    put("FE_QPSK", u(uapi::FE_QPSK));
    put("DMX_IN_FRONTEND", u(uapi::DMX_IN_FRONTEND));
    put("DMX_OUT_TS_TAP", u(uapi::DMX_OUT_TS_TAP));
    put("DMX_PES_OTHER", u(uapi::DMX_PES_OTHER));
    put("DMX_IMMEDIATE_START", u(uapi::DMX_IMMEDIATE_START));
    f
}

#[test]
fn the_rust_abi_matches_the_kernel_headers() {
    let header = Path::new("/usr/include/linux/dvb/frontend.h");
    if !cfg!(target_os = "linux") || !header.exists() {
        eprintln!("skipped: no Linux DVB UAPI headers (install linux-libc-dev)");
        return;
    }
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/uapi_layout.c");
    let out = std::env::temp_dir().join(format!("gammity-dvb-uapi-{}", std::process::id()));
    let compiled = Command::new("cc").arg(&source).arg("-o").arg(&out).status();
    match compiled {
        Ok(status) => assert!(status.success(), "the layout check does not compile"),
        Err(err) => {
            eprintln!("skipped: no C compiler ({err})");
            return;
        }
    }
    let output = Command::new(&out).output().unwrap();
    let _ = std::fs::remove_file(&out);
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    let c: BTreeMap<String, u64> = text
        .lines()
        .map(|l| {
            let (k, v) = l.split_once(' ').unwrap();
            (k.to_owned(), v.parse().unwrap())
        })
        .collect();
    let rust = rust_facts();
    let mut mismatches = Vec::new();
    for (k, v) in &c {
        match rust.get(k.as_str()) {
            Some(r) if r == v => {}
            Some(r) => mismatches.push(format!("{k}: C {v:#x}, Rust {r:#x}")),
            None => mismatches.push(format!("{k}: missing in Rust")),
        }
    }
    for k in rust.keys() {
        if !c.contains_key(*k) {
            mismatches.push(format!("{k}: missing in C"));
        }
    }
    assert!(mismatches.is_empty(), "{mismatches:#?}");
    eprintln!("{} facts match the kernel headers", c.len());
}
