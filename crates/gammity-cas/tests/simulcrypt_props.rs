//! Properties of the Simulcrypt codecs: arbitrary bytes never make the TLV decoder, the typed
//! readers or the sessions panic, and generic messages roundtrip.

use gammity_cas::simulcrypt::emmg::EmmgSession;
use gammity_cas::simulcrypt::tlv::{MAX_MESSAGE, Message, Param};
use gammity_cas::simulcrypt::{EcmgMsg, EcmgSession, EmmgMsg};
use proptest::prelude::*;
use tokio::time::Instant;

fn message() -> impl Strategy<Value = Message> {
    (
        any::<u8>(),
        any::<u16>(),
        proptest::collection::vec(
            (any::<u16>(), proptest::collection::vec(any::<u8>(), 0..40)),
            0..12,
        ),
    )
        .prop_map(|(version, kind, params)| Message {
            version,
            kind,
            params: params
                .into_iter()
                .map(|(kind, value)| Param { kind, value })
                .collect(),
        })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2000))]

    #[test]
    fn arbitrary_bytes_never_panic(data in proptest::collection::vec(any::<u8>(), 0..600)) {
        let mut rest = &data[..];
        let mut session = EcmgSession::new(3, 1, 1, std::time::Duration::from_secs(5), Instant::now());
        let mut emmg = EmmgSession::new(100);
        while let Ok(Some((m, used))) = Message::decode(rest) {
            prop_assert!(used <= rest.len() && (5..=MAX_MESSAGE + 5).contains(&used));
            let _ = EcmgMsg::from_message(&m);
            let _ = EmmgMsg::from_message(&m);
            let _ = session.on_message(&m, Instant::now());
            let _ = emmg.on_message(&m, |_| false);
            rest = &rest[used..];
        }
    }

    #[test]
    fn generic_messages_roundtrip(m in message()) {
        let bytes = m.to_bytes().expect("small message");
        let (back, used) = Message::decode(&bytes).expect("decodes").expect("whole");
        prop_assert_eq!(used, bytes.len());
        prop_assert_eq!(&back, &m);
        // A typed reading, when there is one, writes back to an equivalent message.
        if let Ok(t) = EcmgMsg::from_message(&m) {
            let again = EcmgMsg::from_message(&t.to_message(m.version)).expect("typed again");
            prop_assert_eq!(again, t);
        }
        if let Ok(t) = EmmgMsg::from_message(&m) {
            let again = EmmgMsg::from_message(&t.to_message(m.version)).expect("typed again");
            prop_assert_eq!(again, t);
        }
    }

    #[test]
    fn typed_messages_survive_random_parameters(
        kind in prop_oneof![0x0001u16..=0x0005, 0x0101u16..=0x0106, 0x0201u16..=0x0202,
                            0x0011u16..=0x0015, 0x0111u16..=0x0118, Just(0x0211u16)],
        params in proptest::collection::vec(
            (prop_oneof![0x0001u16..=0x0019, Just(0x7000u16), Just(0x7001u16)],
             proptest::collection::vec(any::<u8>(), 0..12)), 0..16)
    ) {
        let m = Message {
            version: 3,
            kind,
            params: params.into_iter().map(|(kind, value)| Param { kind, value }).collect(),
        };
        if let Ok(t) = EcmgMsg::from_message(&m) {
            let _ = t.to_message(3).to_bytes();
        }
        if let Ok(t) = EmmgMsg::from_message(&m) {
            let _ = t.to_message(3).to_bytes();
        }
    }
}
