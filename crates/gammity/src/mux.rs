//! Mapping of `multiplexes[]` onto the multiplexer runtime of `gammity-core` (task 6.2f).
//!
//! Pure functions, no tasks: [`build_mux`] turns one enabled [`Multiplex`] of the config into
//! the [`MuxRunSpec`] the [`MuxManager`](gammity_core::mux::MuxManager) runs: the core
//! [`MuxSpec`] (ids, bitrate, delay, PID blocks, services, SI), the outputs (UDP paced
//! pre-shaped at the multiplex bitrate, HTTP-TS on `/play/{id}`, SRT) and the EIT generator
//! feeds of the streams whose services take a generated EIT. The core stays config-free;
//! everything that knows the config lives here.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use gammity_cas::MuxScramble;
use gammity_cas::StreamScramble;
use gammity_cas::scramble::{ScrambleStats, SimulcryptService};

use gammity_config::Config;
use gammity_config::model::{
    CodeRate, Constellation, Delivery, EpgCharset, FecInner, LcnMode as ConfigLcn, Multiplex,
    MuxCableModulation, MuxGuardInterval, MuxPolarization, MuxSatModulation, MuxService,
    MuxTransmissionMode, NitMode as ConfigNitMode, NitScope as ConfigNitScope, Output, PidMode,
    RollOff, ServiceEit, WestEast,
};
use gammity_core::mux::{
    CaHandle, LcnMode, MuxCaFactory, MuxNitSpec, MuxPidMode, MuxPidSpec, MuxRunSpec, MuxServiceEit,
    MuxServiceSpec, MuxSiSpec, MuxSpec, MuxTimeSpec, MuxTot, NitMode, NitScope, ServiceCaFactory,
    SiIntervals,
};
use gammity_core::stream::stages::LiveEit;
use gammity_core::{OutputId, OutputProblem, OutputSpec, StreamId};
use gammity_output::PlayRegistry;
use gammity_ts::delivery::{
    CableDelivery, SatelliteDelivery, TerrestrialDelivery, cable_modulation, fec,
};
use gammity_ts::text::Charset;
use gammity_ts::{Descriptor, KnownDescriptor};

use crate::wiring::output_fingerprint;

/// The core spec of a multiplex. Problems that do not stop it (a delivery descriptor that
/// cannot be encoded, an invalid raw descriptor) are added to `warnings`.
#[must_use]
pub fn mux_spec(m: &Multiplex, warnings: &mut Vec<String>) -> MuxSpec {
    let base = format!("multiplexes[id={}]", m.id);
    let delivery = m.nit.delivery.as_ref().and_then(|d| match delivery(d) {
        Some(d) => Some(d),
        None => {
            warnings.push(format!(
                "{base}.nit.delivery: cannot be encoded; the NIT goes without it"
            ));
            None
        }
    });
    let descriptors = m
        .nit
        .descriptors
        .iter()
        .enumerate()
        .filter_map(|(i, text)| match raw_descriptor(text) {
            Some(d) => Some(d),
            None => {
                warnings.push(format!("{base}.nit.descriptors[{i}]: invalid; left out"));
                None
            }
        })
        .collect();
    let ms = |v: u32| Duration::from_millis(u64::from(v));
    MuxSpec {
        id: m.id.clone(),
        tsid: m.tsid,
        onid: m.onid,
        bitrate_bps: u64::from(m.bitrate_kbps) * 1000,
        delay: ms(m.delay_ms),
        pids: MuxPidSpec {
            mode: match m.pids.mode {
                PidMode::Auto => MuxPidMode::Auto,
                PidMode::Preserve => MuxPidMode::Preserve,
            },
            start: m.pids.start,
            block: m.pids.block,
        },
        services: m.services.iter().map(service_spec).collect(),
        si: MuxSiSpec {
            provider: m.provider.clone(),
            charset: charset(m.charset),
            network_id: m.network_id.unwrap_or(m.onid),
            network_name: m.network_name.clone().unwrap_or_default(),
            nit: MuxNitSpec {
                mode: match m.nit.mode {
                    ConfigNitMode::Generate => NitMode::Generate,
                    ConfigNitMode::Off => NitMode::Off,
                },
                scope: match m.nit.scope {
                    ConfigNitScope::Network => NitScope::Network,
                    ConfigNitScope::Own => NitScope::SelfOnly,
                },
                lcn: match m.nit.lcn {
                    ConfigLcn::Eacem => LcnMode::Eacem,
                    ConfigLcn::NordigV1 => LcnMode::NordigV1,
                    ConfigLcn::NordigV2 => LcnMode::NordigV2,
                    ConfigLcn::None => LcnMode::None,
                },
                delivery,
                descriptors,
            },
            time: MuxTimeSpec {
                tdt: m.time.tdt,
                tot: m.time.tot.as_ref().and_then(|t| {
                    let country: [u8; 3] = t.country.as_bytes().try_into().ok()?;
                    Some(MuxTot {
                        country,
                        timezone: t.timezone.clone(),
                        region_id: t.region_id,
                    })
                }),
            },
            intervals: SiIntervals {
                pat: ms(m.si.pat_interval_ms),
                pmt: ms(m.si.pmt_interval_ms),
                sdt: ms(m.si.sdt_interval_ms),
                nit: ms(m.si.nit_interval_ms),
            },
            eit_max_bps: u64::from(m.eit.max_kbps) * 1000,
            custom_tables: crate::wiring::custom_table_specs(
                &m.custom_tables,
                &format!("{base}.custom_tables"),
                warnings,
            ),
        },
        // Filled by `apply_scrambling` (it needs the Simulcrypt service).
        ca: None,
    }
}

fn service_spec(s: &MuxService) -> MuxServiceSpec {
    MuxServiceSpec {
        service_id: s.service_id,
        stream: s.stream.clone(),
        pnr: s.pnr,
        pid_base: s.pid_base,
        lcn: s.lcn,
        visible: s.visible,
        name: s.name.clone(),
        provider: s.provider.clone(),
        service_type: s.service_type,
        eit: match s.eit {
            ServiceEit::Auto => MuxServiceEit::Auto,
            ServiceEit::Pass => MuxServiceEit::Pass,
            ServiceEit::Off => MuxServiceEit::Off,
        },
        scramble: None,
    }
}

fn charset(c: EpgCharset) -> Charset {
    match c {
        EpgCharset::Utf8 => Charset::Utf8,
        EpgCharset::Iso8859_1 => Charset::Iso8859(1),
        EpgCharset::Iso6937 => Charset::Iso6937,
    }
}

fn fec_inner(f: FecInner) -> u8 {
    match f {
        FecInner::Auto => fec::AUTO,
        FecInner::R1_2 => fec::R1_2,
        FecInner::R2_3 => fec::R2_3,
        FecInner::R3_4 => fec::R3_4,
        FecInner::R5_6 => fec::R5_6,
        FecInner::R7_8 => fec::R7_8,
        FecInner::R8_9 => fec::R8_9,
        FecInner::R3_5 => fec::R3_5,
        FecInner::R4_5 => fec::R4_5,
        FecInner::R9_10 => fec::R9_10,
        FecInner::None => fec::NONE,
    }
}

/// The delivery system descriptor of `d`; `None` when a value does not fit its field.
fn delivery(d: &Delivery) -> Option<Descriptor> {
    let known = match d {
        Delivery::DvbC(c) => KnownDescriptor::CableDelivery(CableDelivery::new(
            c.frequency_khz,
            c.symbol_rate_kbd,
            match c.modulation {
                MuxCableModulation::Qam16 => cable_modulation::QAM16,
                MuxCableModulation::Qam32 => cable_modulation::QAM32,
                MuxCableModulation::Qam64 => cable_modulation::QAM64,
                MuxCableModulation::Qam128 => cable_modulation::QAM128,
                MuxCableModulation::Qam256 => cable_modulation::QAM256,
            },
            fec_inner(c.fec_inner),
        )?),
        Delivery::DvbS(s) | Delivery::DvbS2(s) => {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let orbital = (s.orbital_position * 10.0).round().clamp(0.0, 1800.0) as u16;
            KnownDescriptor::SatelliteDelivery(SatelliteDelivery {
                frequency_10khz: s.frequency_khz / 10,
                orbital_position_tenths: orbital,
                east: s.west_east == WestEast::East,
                polarization: match s.polarization {
                    MuxPolarization::Horizontal => 0,
                    MuxPolarization::Vertical => 1,
                    MuxPolarization::Left => 2,
                    MuxPolarization::Right => 3,
                },
                roll_off: match s.roll_off {
                    RollOff::R0_35 => 0,
                    RollOff::R0_25 => 1,
                    RollOff::R0_20 => 2,
                },
                s2: matches!(d, Delivery::DvbS2(_)),
                modulation_type: match s.modulation {
                    MuxSatModulation::Auto => 0,
                    MuxSatModulation::Qpsk => 1,
                    MuxSatModulation::Psk8 => 2,
                    MuxSatModulation::Qam16 => 3,
                },
                symbol_rate_100sps: s.symbol_rate_kbd.checked_mul(10)?,
                fec_inner: fec_inner(s.fec_inner),
            })
        }
        Delivery::DvbT(t) => KnownDescriptor::TerrestrialDelivery(TerrestrialDelivery {
            centre_frequency_10hz: t.frequency_khz.checked_mul(100)?,
            bandwidth: match t.bandwidth_mhz {
                8 => 0,
                7 => 1,
                6 => 2,
                _ => 3,
            },
            high_priority: true,
            no_time_slicing: true,
            no_mpe_fec: true,
            constellation: match t.constellation {
                Constellation::Qpsk => 0,
                Constellation::Qam16 => 1,
                Constellation::Qam64 => 2,
            },
            hierarchy: 0,
            code_rate_hp: match t.code_rate {
                CodeRate::R1_2 => 0,
                CodeRate::R2_3 => 1,
                CodeRate::R3_4 => 2,
                CodeRate::R5_6 => 3,
                CodeRate::R7_8 => 4,
            },
            code_rate_lp: 0,
            guard_interval: match t.guard_interval {
                MuxGuardInterval::G1_32 => 0,
                MuxGuardInterval::G1_16 => 1,
                MuxGuardInterval::G1_8 => 2,
                MuxGuardInterval::G1_4 => 3,
            },
            transmission_mode: match t.transmission_mode {
                MuxTransmissionMode::M2k => 0,
                MuxTransmissionMode::M8k => 1,
                MuxTransmissionMode::M4k => 2,
            },
            other_frequency: false,
        }),
    };
    known.to_descriptor().ok()
}

/// A raw descriptor from hex text (tag, length, data; validated by the config).
fn raw_descriptor(text: &str) -> Option<Descriptor> {
    let hex: Vec<u8> = text.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if hex.len() < 4 || !hex.len().is_multiple_of(2) {
        return None;
    }
    let bytes: Vec<u8> = hex
        .chunks(2)
        .map(|p| {
            let s = std::str::from_utf8(p).ok()?;
            u8::from_str_radix(s, 16).ok()
        })
        .collect::<Option<_>>()?;
    let (&tag, rest) = bytes.split_first()?;
    let (&len, data) = rest.split_first()?;
    (usize::from(len) == data.len())
        .then(|| Descriptor::new(tag, data.to_vec()).ok())
        .flatten()
}

/// Whether `stream` has an EIT generator (its `epg` section is in effect).
fn generates_eit(config: &Config, stream: &str) -> bool {
    config.stream(stream).is_some_and(crate::epg::generates_eit)
}

/// Builds the run spec of one enabled multiplex. `live_eit` looks up the EIT handle of a
/// running stream (the generator writes into it). `standby`: the active gate of a hot-standby
/// pair; `cluster`: the cluster's send gates, for a multiplex placed by the scheduler (its
/// push outputs send only while this node runs its job and holds the fence).
#[must_use]
pub fn build_mux(
    m: &Multiplex,
    config: &Config,
    play: &PlayRegistry,
    standby: Option<&gammity_core::gate::Gates>,
    cluster: Option<&gammity_core::gate::Gates>,
    live_eit: impl Fn(&StreamId) -> Option<LiveEit>,
) -> MuxRunSpec {
    let mut warnings = Vec::new();
    let spec = mux_spec(m, &mut warnings);
    let base = format!("multiplexes[id={}]", m.id);
    for s in &m.services {
        match config.stream(&s.stream) {
            None => warnings.push(format!(
                "{base}: service {} uses stream {:?}, which does not exist",
                s.service_id, s.stream
            )),
            Some(st) if !st.enabled => warnings.push(format!(
                "{base}: service {} uses stream {:?}, which is disabled; the service waits",
                s.service_id, s.stream
            )),
            Some(_) => {}
        }
    }
    let mut feeds = BTreeMap::new();
    for s in &m.services {
        if s.eit == ServiceEit::Auto
            && generates_eit(config, &s.stream)
            && let Some(live) = live_eit(&StreamId::new(&s.stream))
        {
            feeds.insert(s.stream.clone(), live);
        }
    }
    let mut outputs = Vec::new();
    let mut output_problems = Vec::new();
    for output in m.outputs.iter().filter(|o| o.enabled()) {
        match gammity_output::factory_for_mux(
            &m.id,
            m.name.as_deref(),
            spec.bitrate_bps,
            output,
            play,
        )
        .map_err(|e| e.to_string())
        .and_then(|f| crate::wiring::with_scramble(output, f))
        .map(|f| gammity_output::filter::with_filter(output, f))
        {
            Ok(factory) => {
                // On a node of a hot-standby pair the outputs that send only on the active
                // node send through the pair's active gate (task 15.12); the push outputs of
                // a placed multiplex through the cluster's gate of its job.
                let key = gammity_core::gate::Gates::key(&format!("mux:{}", m.id), output.id());
                let gate = if let Some(gates) = standby.filter(|_| output.active_only()) {
                    gates.gate(&key)
                } else if let Some(gates) = cluster.filter(|_| output.is_push()) {
                    gates.gate(&key)
                } else {
                    gammity_core::gate::SendGate::open()
                };
                // A UDP output is paced at the mux bitrate: a new bitrate restarts it.
                let mut fingerprint = match output {
                    Output::Udp(_) => output_fingerprint(output) ^ spec.bitrate_bps.rotate_left(17),
                    _ => output_fingerprint(output),
                };
                if gate.is_gated() {
                    fingerprint ^= crate::wiring::GATED_SALT;
                }
                outputs.push(OutputSpec {
                    id: OutputId::new(output.id()),
                    fingerprint,
                    factory,
                    gate,
                });
            }
            Err(reason) => output_problems.push(OutputProblem {
                id: OutputId::new(output.id()),
                reason,
            }),
        }
    }
    MuxRunSpec {
        name: m.name.clone().unwrap_or_else(|| m.id.clone()),
        spec,
        outputs,
        feeds,
        output_problems,
        warnings,
    }
}

/// Counters of the Simulcrypt scrambling of one multiplex, kept over config applies (a
/// service that keeps its settings keeps its numbers).
#[derive(Debug, Default)]
pub struct MuxCaStats {
    services: BTreeMap<u16, Arc<ScrambleStats>>,
    emm: Arc<ScrambleStats>,
}

/// Puts the Simulcrypt scrambling of the services of `m` (`services[].scramble`) into `run`:
/// one scrambler per scrambled service, and the CAT and EMMs of the multiplex. Without a
/// Simulcrypt service (no `cas[]`) the services are still scrambled, with a control word
/// nobody knows (fail-closed). Returns what the API shows; `None` when no service is
/// scrambled.
pub fn apply_scrambling(
    run: &mut MuxRunSpec,
    m: &Multiplex,
    simulcrypt: Option<&SimulcryptService>,
    stats: &mut MuxCaStats,
) -> Option<MuxScramble> {
    let scrambled: Vec<(u16, &gammity_config::model::Scramble)> = m
        .services
        .iter()
        .filter_map(|s| Some((s.service_id, s.scramble.as_ref()?)))
        .collect();
    stats
        .services
        .retain(|id, _| scrambled.iter().any(|(s, _)| s == id));
    if scrambled.is_empty() {
        run.spec.ca = None;
        return None;
    }
    let inputs: Vec<_> = scrambled
        .iter()
        .map(|(id, sc)| {
            let st = Arc::clone(stats.services.entry(*id).or_default());
            (*id, *sc, st)
        })
        .collect();
    let fallback = SimulcryptService::new();
    let service = simulcrypt.unwrap_or(&fallback);
    let built = service.mux_scrambling(&inputs, &[], Arc::clone(&stats.emm));
    let base = format!("multiplexes[id={}]", m.id);
    for w in built.warnings {
        run.warnings.push(format!("{base}.scramble: {w}"));
    }
    let mut shown = MuxScramble::default();
    for s in built.services {
        if let Some(spec) = run
            .spec
            .services
            .iter_mut()
            .find(|x| x.service_id == s.service_id)
        {
            spec.scramble = Some(CaHandle::new(
                s.fingerprint,
                Arc::clone(&s.factory) as Arc<dyn ServiceCaFactory>,
            ));
        }
        shown.services.push((
            s.service_id,
            StreamScramble {
                stats: Arc::clone(s.factory.stats()),
                cas: s.pids,
            },
        ));
    }
    run.spec.ca = built
        .ca
        .map(|(factory, fingerprint)| CaHandle::new(fingerprint, factory as Arc<dyn MuxCaFactory>));
    if !built.emm_pids.is_empty() {
        shown.emm = Some(gammity_cas::MuxEmm {
            stats: Arc::clone(&stats.emm),
            pids: built.emm_pids,
        });
    }
    Some(shown)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(json: &str) -> Config {
        gammity_config::load_str(json).expect("valid").config
    }

    const CONFIG: &str = r#"{ "version": 1,
        "epg": { "sources": [{ "id": "x", "path": "/nonexistent.xml" }] },
        "streams": [
          { "id": "a", "inputs": [{ "type": "file", "id": "f", "path": "/a.ts" }],
            "epg": { "source": "x", "channel": "one" } },
          { "id": "b", "inputs": [{ "type": "file", "id": "f", "path": "/b.ts" }] }
        ],
        "multiplexes": [{
          "id": "mux-1", "name": "Mux", "tsid": 1001, "onid": 8720,
          "network_id": 8720, "network_name": "Example Net", "bitrate_kbps": 20000,
          "nit": { "delivery": { "type": "dvb_c", "frequency_khz": 378000, "symbol_rate_kbd": 6900 },
                   "descriptors": ["5f0400000028"] },
          "eit": { "max_kbps": 300 },
          "time": { "tot": { "country": "NLD", "timezone": "Europe/Amsterdam" } },
          "services": [
            { "stream": "a", "service_id": 101, "lcn": 1 },
            { "stream": "b", "service_id": 102, "lcn": 2, "eit": "pass", "pid_base": 512 }
          ],
          "outputs": [
            { "id": "udp", "type": "udp", "address": "127.0.0.1", "port": 5000 },
            { "id": "http", "type": "http_ts" }
          ]
        }]
    }"#;

    #[test]
    fn maps_the_config_onto_the_core_spec() {
        let c = config(CONFIG);
        let m = &c.multiplexes[0];
        let mut warnings = Vec::new();
        let spec = mux_spec(m, &mut warnings);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(
            (spec.tsid, spec.onid, spec.bitrate_bps),
            (1001, 8720, 20_000_000)
        );
        assert_eq!(spec.delay, Duration::from_millis(250));
        assert_eq!(spec.services.len(), 2);
        assert_eq!(spec.services[1].pid_base, Some(512));
        assert_eq!(spec.services[1].eit, MuxServiceEit::Pass);
        assert_eq!(spec.si.network_name, "Example Net");
        assert_eq!(spec.si.eit_max_bps, 300_000);
        assert_eq!(spec.si.nit.delivery.as_ref().map(|d| d.tag), Some(0x44));
        assert_eq!(spec.si.nit.descriptors.len(), 1);
        assert_eq!(spec.si.time.tot.as_ref().map(|t| t.country), Some(*b"NLD"));
    }

    #[test]
    fn takes_the_generator_feed_of_auto_services_only() {
        let c = config(CONFIG);
        let play = PlayRegistry::new(gammity_core::SessionRegistry::new());
        let handle = LiveEit::new();
        let run = build_mux(&c.multiplexes[0], &c, &play, None, None, |id| {
            (id.as_str() == "a" || id.as_str() == "b").then(|| handle.clone())
        });
        assert_eq!(run.feeds.keys().collect::<Vec<_>>(), vec!["a"]);
        assert_eq!(run.outputs.len(), 2);
        assert!(run.output_problems.is_empty());
        assert_eq!(run.name, "Mux");
    }

    /// Task 15.12: on a node of a hot-standby pair the push outputs of a multiplex send
    /// through the pair's active gate; the HTTP-TS output does not.
    #[test]
    fn push_outputs_of_a_multiplex_follow_the_active_gate() {
        fn now() -> u64 {
            0
        }
        let c = config(CONFIG);
        let play = PlayRegistry::new(gammity_core::SessionRegistry::new());
        let gates = gammity_core::gate::Gates::new(now);
        let run = build_mux(&c.multiplexes[0], &c, &play, Some(&gates), None, |_| None);
        let gate = |id: &str| {
            run.outputs
                .iter()
                .find(|o| o.id.as_str() == id)
                .unwrap()
                .gate
                .clone()
        };
        assert!(gate("udp").is_gated());
        assert!(!gate("udp").is_open(), "passive: closed");
        assert!(!gate("http").is_gated());
        gates.set_all(gammity_core::gate::OPEN);
        assert!(gate("udp").is_open());
        let ungated = build_mux(&c.multiplexes[0], &c, &play, None, None, |_| None);
        assert_ne!(
            ungated.outputs[0].fingerprint, run.outputs[0].fingerprint,
            "a gated output restarts once with its gate"
        );
    }

    /// A placed multiplex: its push outputs send through the cluster's gate of its job
    /// (`mux:<id>/<output>`), the HTTP-TS output does not.
    #[test]
    fn push_outputs_of_a_placed_multiplex_follow_the_cluster_gate() {
        fn now() -> u64 {
            0
        }
        let c = config(CONFIG);
        let play = PlayRegistry::new(gammity_core::SessionRegistry::new());
        let gates = gammity_core::gate::Gates::new(now);
        let run = build_mux(&c.multiplexes[0], &c, &play, None, Some(&gates), |_| None);
        let gate = |id: &str| {
            run.outputs
                .iter()
                .find(|o| o.id.as_str() == id)
                .unwrap()
                .gate
                .clone()
        };
        assert!(gate("udp").is_gated());
        assert!(!gate("udp").is_open(), "no job: closed");
        assert!(!gate("http").is_gated());
        let id = &c.multiplexes[0].id;
        assert!(
            gates
                .snapshot()
                .iter()
                .any(|(k, _)| *k == format!("mux:{id}/udp")),
            "{:?}",
            gates.snapshot()
        );
        gates.set_all(gammity_core::gate::OPEN);
        assert!(gate("udp").is_open());
    }
}
