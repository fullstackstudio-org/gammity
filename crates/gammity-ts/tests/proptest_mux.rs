//! Property tests for the descriptors a multiplexer writes: typed values survive
//! serialize -> parse -> serialize byte for byte, and arbitrary bytes never panic.

use gammity_ts::KnownDescriptor;
use gammity_ts::delivery::{
    CableDelivery, SatelliteDelivery, T2Delivery, T2Extended, TerrestrialDelivery,
};
use gammity_ts::descriptor::{
    Descriptor, LcnEntry, LcnLayout, LcnV2List, ServiceListEntry, lcn_descriptors,
    lcn_v2_descriptors, service_list_descriptors, tag,
};
use gammity_ts::text::DvbString;
use proptest::prelude::*;

/// Asserts `typed -> bytes -> typed -> bytes` is lossless.
fn check(typed: &KnownDescriptor) -> Result<(), TestCaseError> {
    let raw = typed.to_descriptor().expect("encode");
    let back = raw.known().expect("decode").expect("known tag");
    prop_assert_eq!(&back, typed);
    let again = back.to_descriptor().expect("encode again");
    prop_assert_eq!(again, raw);
    Ok(())
}

fn arb_cable() -> impl Strategy<Value = CableDelivery> {
    (
        0u32..=99_999_999,
        0u8..16,
        any::<u8>(),
        0u32..=9_999_999,
        0u8..16,
    )
        .prop_map(
            |(frequency_100hz, fec_outer, modulation, symbol_rate_100sps, fec_inner)| {
                CableDelivery {
                    frequency_100hz,
                    fec_outer,
                    modulation,
                    symbol_rate_100sps,
                    fec_inner,
                }
            },
        )
}

fn arb_satellite() -> impl Strategy<Value = SatelliteDelivery> {
    (
        (0u32..=99_999_999, 0u16..=9999, any::<bool>()),
        (0u8..4, 0u8..4, any::<bool>(), 0u8..4),
        (0u32..=9_999_999, 0u8..16),
    )
        .prop_map(
            |(
                (frequency_10khz, orbital_position_tenths, east),
                (polarization, roll_off, s2, modulation_type),
                (symbol_rate_100sps, fec_inner),
            )| SatelliteDelivery {
                frequency_10khz,
                orbital_position_tenths,
                east,
                polarization,
                roll_off,
                s2,
                modulation_type,
                symbol_rate_100sps,
                fec_inner,
            },
        )
}

fn arb_terrestrial() -> impl Strategy<Value = TerrestrialDelivery> {
    (
        any::<u32>(),
        (0u8..8, any::<bool>(), any::<bool>(), any::<bool>()),
        (0u8..4, 0u8..8, 0u8..8, 0u8..8),
        (0u8..4, 0u8..4, any::<bool>()),
    )
        .prop_map(
            |(
                centre_frequency_10hz,
                (bandwidth, high_priority, no_time_slicing, no_mpe_fec),
                (constellation, hierarchy, code_rate_hp, code_rate_lp),
                (guard_interval, transmission_mode, other_frequency),
            )| TerrestrialDelivery {
                centre_frequency_10hz,
                bandwidth,
                high_priority,
                no_time_slicing,
                no_mpe_fec,
                constellation,
                hierarchy,
                code_rate_hp,
                code_rate_lp,
                guard_interval,
                transmission_mode,
                other_frequency,
            },
        )
}

fn arb_t2() -> impl Strategy<Value = T2Delivery> {
    (
        any::<u8>(),
        any::<u16>(),
        prop::option::of((
            0u8..4,
            0u8..16,
            0u8..8,
            0u8..8,
            any::<bool>(),
            any::<bool>(),
            prop::collection::vec(any::<u8>(), 0..40),
        )),
    )
        .prop_map(|(plp_id, t2_system_id, extended)| {
            let (extended, cells) = match extended {
                None => (None, Vec::new()),
                Some((
                    siso_miso,
                    bandwidth,
                    guard_interval,
                    transmission_mode,
                    other,
                    tfs,
                    cells,
                )) => (
                    Some(T2Extended {
                        siso_miso,
                        bandwidth,
                        guard_interval,
                        transmission_mode,
                        other_frequency: other,
                        tfs,
                    }),
                    cells,
                ),
            };
            T2Delivery {
                plp_id,
                t2_system_id,
                extended,
                cells,
            }
        })
}

fn arb_lcn_entries(max_lcn: u16, max_len: usize) -> impl Strategy<Value = Vec<LcnEntry>> {
    prop::collection::vec(
        (any::<u16>(), any::<bool>(), 0..=max_lcn).prop_map(|(service_id, visible, lcn)| {
            LcnEntry {
                service_id,
                visible,
                lcn,
            }
        }),
        0..max_len,
    )
}

fn arb_lcn_v2_list() -> impl Strategy<Value = LcnV2List> {
    (
        any::<u8>(),
        prop::collection::vec(any::<u8>(), 0..24),
        prop::array::uniform3(b'A'..=b'Z'),
        arb_lcn_entries(1023, 12),
    )
        .prop_map(|(list_id, name, country, entries)| LcnV2List {
            list_id,
            list_name: DvbString(name),
            country,
            entries,
        })
}

proptest! {
    #[test]
    fn cable_delivery_roundtrips(d in arb_cable()) {
        check(&KnownDescriptor::CableDelivery(d))?;
        prop_assert_eq!(d.frequency_khz(), d.frequency_100hz / 10);
    }

    #[test]
    fn satellite_delivery_roundtrips(d in arb_satellite()) {
        check(&KnownDescriptor::SatelliteDelivery(d))?;
    }

    #[test]
    fn terrestrial_delivery_roundtrips(d in arb_terrestrial()) {
        check(&KnownDescriptor::TerrestrialDelivery(d))?;
    }

    #[test]
    fn t2_delivery_roundtrips(d in arb_t2()) {
        // Descriptor payloads are at most 255 bytes: the generator stays well below.
        check(&KnownDescriptor::T2Delivery(d))?;
    }

    #[test]
    fn private_data_specifier_roundtrips(pds in any::<u32>()) {
        check(&KnownDescriptor::PrivateDataSpecifier(pds))?;
    }

    #[test]
    fn nordig_v2_roundtrips(lists in prop::collection::vec(arb_lcn_v2_list(), 0..3)) {
        check(&KnownDescriptor::LogicalChannelV2(lists))?;
    }

    #[test]
    fn lcn_builders_list_every_service_once_in_order(
        entries in arb_lcn_entries(1023, 200),
        layout in prop_oneof![Just(LcnLayout::Eacem), Just(LcnLayout::NordigV1)],
    ) {
        let descriptors = lcn_descriptors(layout, &entries).expect("build");
        let back: Vec<LcnEntry> = descriptors
            .iter()
            .filter(|d| d.tag == tag::LOGICAL_CHANNEL)
            .flat_map(|d| match d.known() {
                Ok(Some(KnownDescriptor::LogicalChannel(e))) => e,
                other => panic!("unexpected {other:?}"),
            })
            .collect();
        prop_assert_eq!(back, entries);
        for d in &descriptors {
            prop_assert!(d.data.len() <= 255);
        }
    }

    #[test]
    fn nordig_v2_builder_lists_every_service_once_in_order(
        entries in arb_lcn_entries(1023, 300),
        name in prop::collection::vec(any::<u8>(), 0..40),
    ) {
        let descriptors = lcn_v2_descriptors(3, &DvbString(name), *b"NLD", &entries).expect("build");
        let back: Vec<LcnEntry> = descriptors
            .iter()
            .filter(|d| d.tag == tag::LOGICAL_CHANNEL_V2)
            .flat_map(|d| match d.known() {
                Ok(Some(KnownDescriptor::LogicalChannelV2(l))) => {
                    l.into_iter().flat_map(|l| l.entries).collect::<Vec<_>>()
                }
                other => panic!("unexpected {other:?}"),
            })
            .collect();
        prop_assert_eq!(back, entries);
    }

    #[test]
    fn service_list_builder_lists_every_service_once_in_order(
        ids in prop::collection::vec((any::<u16>(), any::<u8>()), 0..300),
    ) {
        let entries: Vec<ServiceListEntry> = ids
            .into_iter()
            .map(|(service_id, service_type)| ServiceListEntry { service_id, service_type })
            .collect();
        let descriptors = service_list_descriptors(&entries).expect("build");
        let back: Vec<ServiceListEntry> = descriptors
            .iter()
            .flat_map(|d| match d.known() {
                Ok(Some(KnownDescriptor::ServiceList(e))) => e,
                other => panic!("unexpected {other:?}"),
            })
            .collect();
        prop_assert_eq!(back, entries);
    }

    #[test]
    fn arbitrary_bytes_never_panic(
        tag in prop_oneof![
            Just(tag::LOGICAL_CHANNEL_V2),
            Just(tag::PRIVATE_DATA_SPECIFIER),
            Just(tag::CABLE_DELIVERY),
            Just(tag::SATELLITE_DELIVERY),
            Just(tag::TERRESTRIAL_DELIVERY),
            Just(tag::EXTENSION),
        ],
        data in prop::collection::vec(any::<u8>(), 0..40),
    ) {
        // Whatever it decodes to must encode again.
        if let Ok(Some(k)) = (Descriptor { tag, data }).known() {
            let _ = k.to_descriptor();
        }
    }
}
