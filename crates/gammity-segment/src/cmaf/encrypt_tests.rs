use super::*;

fn unhex(s: &str) -> Vec<u8> {
    let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn arr16(s: &str) -> [u8; 16] {
    unhex(s).try_into().unwrap()
}

/// NIST SP 800-38A key and plaintext (appendix F).
const NIST_KEY: &str = "2b7e151628aed2a6abf7158809cf4f3c";
const NIST_PLAIN: &str = "6bc1bee22e409f96e93d7e117393172a ae2d8a571e03ac9c9eb76fac45af8e51
                          30c81c46a35ce411e5fbc1191a0a52ef f69f2445df4f9b17ad2b417be66c3710";

#[test]
fn ctr_matches_nist_sp800_38a_f51() {
    let cipher = Aes128::new(&Array::from(arr16(NIST_KEY)));
    let mut data = unhex(NIST_PLAIN);
    let mut ctr = Ctr::with_counter(&cipher, arr16("f0f1f2f3f4f5f6f7f8f9fafbfcfdfeff"));
    // In two calls that split a block: the keystream continues.
    let (a, b) = data.split_at_mut(21);
    ctr.apply(a);
    ctr.apply(b);
    assert_eq!(
        data,
        unhex(
            "874d6191b620e3261bef6864990db6ce 9806f66b7970fdff8617187bb9fffdff
             5ae4df3edbd5d35e5b4f09020db03eab 1e031dda2fbe03d1792170a0f3009cee"
        )
    );
}

#[test]
fn cbc_matches_nist_sp800_38a_f21() {
    let cipher = Aes128::new(&Array::from(arr16(NIST_KEY)));
    let iv = arr16("000102030405060708090a0b0c0d0e0f");
    let mut data = unhex(NIST_PLAIN);
    cbc_pattern(&cipher, &iv, &mut data, 0, 0);
    assert_eq!(
        data,
        unhex(
            "7649abac8119b246cee98e9b12e9197d 5086cb9b507219ee95db113a917678b2
             73bed6b8e3c1743b7116e69e22229516 3ff1caa1681fac09120eca307586e1a7"
        )
    );
    // A partial block at the end stays clear.
    let mut short = unhex(NIST_PLAIN)[..40].to_vec();
    cbc_pattern(&cipher, &iv, &mut short, 0, 0);
    assert_eq!(&short[..32], &data[..32]);
    assert_eq!(&short[32..], &unhex(NIST_PLAIN)[32..40]);
}

#[test]
fn cbcs_pattern_encrypts_one_block_in_ten_and_chains_over_the_gap() {
    let cipher = Aes128::new(&Array::from(arr16(NIST_KEY)));
    let iv = arr16("000102030405060708090a0b0c0d0e0f");
    let plain: Vec<u8> = (0..(21 * 16 + 5)).map(|i| (i * 7) as u8).collect();
    let mut data = plain.clone();
    cbc_pattern(&cipher, &iv, &mut data, 1, 9);
    // Blocks 0, 10 and 20 are encrypted, chained one to the next (the pattern skips the
    // clear blocks in the chain); the partial tail is clear.
    let mut expect = plain;
    let mut chain = iv;
    for b in [0usize, 10, 20] {
        let block = &mut expect[b * 16..b * 16 + 16];
        for (x, c) in block.iter_mut().zip(&chain) {
            *x ^= c;
        }
        let mut a = Array::try_from(&*block).unwrap();
        cipher.encrypt_block(&mut a);
        block.copy_from_slice(&a);
        chain.copy_from_slice(&a);
    }
    assert_eq!(data, expect);
}

#[test]
fn pssh_matches_the_w3c_common_format_example() {
    // The example of "Common SystemID and PSSH Box Format" (W3C EME initialization data).
    let kid = arr16("0123456789abcdef0123456789abcdef");
    let b = pssh_box(&COMMON_SYSTEM_ID, &[kid], &[]);
    assert_eq!(
        b,
        unhex(
            "00000034 70737368 01000000 1077efec c0b24d02 ace33c1e 52e2fb4b
             00000001 01234567 89abcdef 01234567 89abcdef 00000000"
        )
    );
    // Version 0 with data (Widevine, PlayReady).
    let v0 = pssh_box(&WIDEVINE_SYSTEM_ID, &[], &[1, 2, 3]);
    assert_eq!(&v0[..12], &unhex("00000023 70737368 00000000")[..]);
    assert_eq!(&v0[28..], &[0, 0, 0, 3, 1, 2, 3]);
}

#[test]
fn base64_and_ids_round_trip() {
    // RFC 4648 test vectors.
    for (plain, enc) in [
        ("", ""),
        ("f", "Zg=="),
        ("fo", "Zm8="),
        ("foo", "Zm9v"),
        ("foob", "Zm9vYg=="),
        ("fooba", "Zm9vYmE="),
        ("foobar", "Zm9vYmFy"),
    ] {
        assert_eq!(base64(plain.as_bytes()), enc);
        assert_eq!(base64_decode(enc).unwrap(), plain.as_bytes());
    }
    assert_eq!(base64url(&[0xfb, 0xff]), "-_8");
    assert_eq!(base64_decode("-_8").unwrap(), vec![0xfb, 0xff]);
    assert!(base64_decode("a").is_none());
    assert!(base64_decode("a*bc").is_none());
    let kid = arr16("0123456789abcdef0123456789abcdef");
    assert_eq!(uuid(&kid), "01234567-89ab-cdef-0123-456789abcdef");
    assert_eq!(parse_hex16(&uuid(&kid)), Some(kid));
    assert_eq!(parse_hex16("0123"), None);
    assert_eq!(
        DrmSystem::Widevine.dash_scheme(),
        "urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed"
    );
    assert_eq!(
        DrmSystem::PlayReady.dash_scheme(),
        "urn:uuid:9a04f079-9840-4286-ab92-e65be0885f95"
    );
}

/// A length-prefixed access unit: SEI (6, 20 bytes), an IDR slice of `slice` bytes and a
/// short slice (10 bytes). The slices are not real: without parameter sets their headers
/// cannot be measured and keep [`FALLBACK_CLEAR`] bytes clear.
fn avc_sample(slice: usize) -> Vec<u8> {
    let mut v = Vec::new();
    let mut nal = |t: u8, len: usize| {
        v.extend_from_slice(&(len as u32).to_be_bytes());
        v.push(t);
        v.extend((1..len).map(|i| (i * 13) as u8));
    };
    nal(0x06, 20);
    nal(0x65, slice);
    nal(0x41, 10);
    v
}

/// The sum of the clear and protected bytes of `subs`.
fn covered(subs: &[Subsample]) -> usize {
    subs.iter()
        .map(|s| usize::from(s.clear) + s.protected as usize)
        .sum()
}

#[test]
fn an_unmeasurable_slice_keeps_the_fallback_margin_clear_and_is_counted() {
    let s = avc_sample(5000);
    let (subs, counts) = video_subsamples(&s, SampleCodec::Avc, Scheme::Cenc, None);
    let protected = (5000 - FALLBACK_CLEAR) / 16 * 16;
    assert_eq!(
        subs,
        vec![
            Subsample {
                clear: (24 + 4 + 5000 - protected) as u16,
                protected: protected as u32
            },
            Subsample {
                clear: 14,
                protected: 0
            },
        ]
    );
    // Both slices count (the short one is wholly clear anyway).
    assert_eq!(counts.fallbacks, 2);
    assert_eq!(counts.clear_slices, 0);
    let (subs, _) = video_subsamples(&s, SampleCodec::Avc, Scheme::Cbcs, None);
    assert_eq!(usize::from(subs[0].clear), 24 + 4 + FALLBACK_CLEAR);
    assert_eq!(subs[0].protected as usize, 5000 - FALLBACK_CLEAR);
    assert_eq!(covered(&subs), s.len());
}

/// The slices of real streams (x264, x265): the clear part of every slice is its 4-byte
/// length plus exactly its measured header (plus the `cenc` block remainder); no fallback.
#[test]
fn real_slices_keep_exactly_their_header_clear() {
    use crate::cmaf::nal::split_annex_b;
    use crate::cmaf::slice_header::SliceParams;
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/slice_headers");
    for (name, hevc) in [("avc_weighted.h264", false), ("hevc_wpp.hevc", true)] {
        let data = std::fs::read(dir.join(name)).unwrap();
        let nals = split_annex_b(&data);
        let kind = |n: &[u8]| {
            if hevc {
                (n[0] >> 1) & 0x3F
            } else {
                n[0] & 0x1F
            }
        };
        let (sps_t, pps_t) = if hevc { (33, 34) } else { (7, 8) };
        let pick = |t: u8| -> Vec<Vec<u8>> {
            nals.iter()
                .filter(|n| kind(n) == t)
                .map(|n| n.to_vec())
                .collect()
        };
        let params = if hevc {
            SliceParams::hevc(&pick(sps_t), &pick(pps_t))
        } else {
            SliceParams::avc(&pick(sps_t), &pick(pps_t))
        };
        let codec = if hevc {
            SampleCodec::Hevc
        } else {
            SampleCodec::Avc
        };
        let mut slices = 0;
        for nal in nals.iter().filter(|n| {
            if hevc {
                kind(n) < 32
            } else {
                (1..=5).contains(&kind(n))
            }
        }) {
            let header = if hevc {
                params.hevc_header_len(nal)
            } else {
                params.avc_header_len(nal)
            }
            .unwrap();
            let mut sample = (nal.len() as u32).to_be_bytes().to_vec();
            sample.extend_from_slice(nal);
            for scheme in [Scheme::Cenc, Scheme::Cbcs] {
                let (subs, counts) = video_subsamples(&sample, codec, scheme, Some(&params));
                assert_eq!(counts, SliceCounts::default(), "{name}");
                let mut protected = nal.len() - header;
                if scheme == Scheme::Cenc {
                    protected -= protected % 16;
                }
                assert_eq!(subs[0].protected as usize, protected, "{name} {scheme:?}");
                assert_eq!(usize::from(subs[0].clear), 4 + nal.len() - protected);
                assert_eq!(covered(&subs), sample.len());
            }
            slices += 1;
        }
        assert!(slices >= 20, "{name}: {slices}");
    }
}

#[test]
fn hevc_subsamples_use_the_vcl_types() {
    // A prefix SEI (39) stays clear, an IDR slice (19) is protected after the margin.
    let mut s = Vec::new();
    for (header, len) in [([0x4e, 0x01], 30usize), ([0x26, 0x01], 3000)] {
        s.extend_from_slice(&(len as u32).to_be_bytes());
        s.extend_from_slice(&header);
        s.resize(s.len() + len - 2, 0xAA);
    }
    let (subs, counts) = video_subsamples(&s, SampleCodec::Hevc, Scheme::Cbcs, None);
    assert_eq!(
        subs,
        vec![Subsample {
            clear: (34 + 4 + FALLBACK_CLEAR) as u16,
            protected: (3000 - FALLBACK_CLEAR) as u32
        }]
    );
    assert_eq!(counts.fallbacks, 1);
}

#[test]
fn long_clear_runs_and_many_slices_fit_the_aux_entry() {
    // A 70 000-byte SEI is clear: two entries.
    let mut s = Vec::new();
    s.extend_from_slice(&70_000u32.to_be_bytes());
    s.push(0x06);
    s.resize(4 + 70_000, 1);
    let (subs, _) = video_subsamples(&s, SampleCodec::Avc, Scheme::Cenc, None);
    assert_eq!(subs.len(), 2);
    assert_eq!(subs[0].clear, 0xFFFF);
    assert_eq!(usize::from(subs[1].clear), 70_004 - 0xFFFF);
    // 68 slices: at most 40 entries with cenc (8-byte IVs) and 42 with cbcs, all bytes
    // accounted for, and the slices that did not fit are counted.
    let mut many = Vec::new();
    for _ in 0..68 {
        many.extend_from_slice(&3000u32.to_be_bytes());
        many.push(0x41);
        many.resize(many.len() + 2999, 2);
    }
    for (scheme, iv, max) in [(Scheme::Cenc, 8, 40), (Scheme::Cbcs, 0, 42)] {
        assert_eq!(max_subsamples(iv), max);
        let (subs, counts) = video_subsamples(&many, SampleCodec::Avc, scheme, None);
        assert!(subs.len() <= max, "{scheme:?}: {}", subs.len());
        assert!(iv + 2 + 6 * subs.len() <= 255);
        assert_eq!(covered(&subs), many.len());
        let protected = subs.iter().filter(|s| s.protected > 0).count();
        assert_eq!(counts.clear_slices as usize, 68 - protected, "{scheme:?}");
        assert!(protected >= max - 1, "{scheme:?}: {protected}");
    }
}

fn encryptor(scheme: Scheme, keys: usize, rotate_s: u32) -> Encryptor {
    let keys = (0..keys)
        .map(|i| ContentKey::new([i as u8 + 1; 16], [0x40 + i as u8; 16]))
        .collect();
    Encryptor::with_constant_iv(
        CencConfig {
            scheme,
            keys,
            rotate_s,
            systems: vec![DrmSystem::ClearKey],
            pssh_data: Vec::new(),
            source: None,
        },
        [0x11; 16],
    )
    .unwrap()
}

#[test]
fn encrypt_then_decrypt_gives_the_sample_back() {
    for scheme in [Scheme::Cenc, Scheme::Cbcs] {
        let enc = encryptor(scheme, 1, 0);
        let plain = avc_sample(5000);
        let mut data = plain.clone();
        let mut counter = 7;
        let aux = enc
            .encrypt_sample(0, SampleCodec::Avc, &mut data, &mut counter, None)
            .unwrap();
        assert_ne!(data, plain, "{scheme:?}");
        // Headers stay clear (the fallback margin: there are no parameter sets).
        assert_eq!(
            &data[..24 + 4 + FALLBACK_CLEAR],
            &plain[..24 + 4 + FALLBACK_CLEAR]
        );
        assert_eq!(enc.stats().header_fallbacks, 2);
        assert_eq!(&data[data.len() - 14..], &plain[plain.len() - 14..]);
        let back = decrypt_sample(scheme, &[0x40; 16], &[0x11; 16], &aux, &data, true);
        assert_eq!(back, plain, "{scheme:?}");
        let audio: Vec<u8> = (0..371).map(|i| i as u8).collect();
        let mut a = audio.clone();
        let aux = enc
            .encrypt_sample(0, SampleCodec::Audio, &mut a, &mut counter, None)
            .unwrap();
        assert!(aux.subsamples.is_empty());
        assert_ne!(a, audio);
        if scheme == Scheme::Cbcs {
            assert_eq!(&a[368..], &audio[368..], "partial block clear");
        }
        assert_eq!(
            decrypt_sample(scheme, &[0x40; 16], &[0x11; 16], &aux, &a, false),
            audio
        );
    }
}

#[test]
fn cenc_ivs_count_up_per_sample() {
    let enc = encryptor(Scheme::Cenc, 1, 0);
    let mut counter = u64::MAX;
    let mut samples = vec![vec![1u8; 40], vec![2u8; 40]];
    let p = enc
        .protect(0, SampleCodec::Audio, &mut samples, &mut counter, None)
        .unwrap();
    assert_eq!(p.aux[0].iv, u64::MAX.to_be_bytes());
    assert_eq!(p.aux[1].iv, 0u64.to_be_bytes());
    assert_eq!(counter, 1);
    assert!(p.seig.is_none() && p.pssh.is_empty());
}

#[test]
fn rotation_picks_keys_by_media_time() {
    let enc = encryptor(Scheme::Cbcs, 3, 10);
    assert!(enc.rotates());
    let ninety = crate::cutter::PTS_HZ;
    assert_eq!(enc.key_period(9 * ninety), 0);
    assert_eq!(enc.key_period(25 * ninety), 2);
    assert_eq!(enc.kid(2), Some([3; 16]));
    assert_eq!(enc.kid(4), Some([2; 16]));
    let mut samples = vec![avc_sample(300)];
    let p = enc
        .protect(4, SampleCodec::Avc, &mut samples, &mut 0, None)
        .unwrap();
    let seig = p.seig.unwrap();
    assert_eq!(seig.kid, [2; 16]);
    assert_eq!(seig.pattern, (1, 9));
    assert_eq!(seig.constant_iv, Some([0x11; 16]));
    assert_eq!(p.pssh, pssh_box(&COMMON_SYSTEM_ID, &[[2; 16]], &[]));
    // One key or no period length: no rotation.
    assert!(!encryptor(Scheme::Cenc, 1, 10).rotates());
    assert!(!encryptor(Scheme::Cenc, 2, 0).rotates());
    assert_eq!(encryptor(Scheme::Cenc, 2, 0).key_period(1 << 40), 0);
}

#[test]
fn keys_never_show_in_debug() {
    let enc = encryptor(Scheme::Cenc, 2, 0);
    let text = format!("{enc:?}");
    assert!(
        !text.contains("64, 64") && !text.contains("40404040"),
        "{text}"
    );
    assert!(text.contains("01010101-0101"), "{text}");
    assert!(
        Encryptor::with_constant_iv(
            CencConfig {
                scheme: Scheme::Cenc,
                keys: vec![
                    ContentKey::new([1; 16], [2; 16]),
                    ContentKey::new([1; 16], [3; 16])
                ],
                rotate_s: 0,
                systems: vec![],
                pssh_data: vec![],
                source: None,
            },
            [0; 16]
        )
        .is_err()
    );
}

fn period_key(n: u8, iv: Option<[u8; 16]>) -> PeriodKey {
    PeriodKey::new(
        ContentKey::new([n; 16], [n.wrapping_mul(0x11); 16]),
        vec![(
            DrmSystem::Widevine,
            pssh_box(&WIDEVINE_SYSTEM_ID, &[[n; 16]], &[0x08, n]),
        )],
        vec![(DrmSystem::FairPlay, format!("skd://keys.example/{n}"))],
        iv,
    )
}

/// Keys from a key provider: nothing is known (or encrypted) for a period before it was
/// prepared; a period without a key cannot be prepared (fail closed); the first answer of a
/// period is pinned.
#[test]
fn source_keys_are_prepared_pinned_and_fail_closed() {
    let src = MapSource::new(vec![
        (4, period_key(4, None)),
        (5, period_key(5, Some([9; 16]))),
    ]);
    let enc = source_encryptor(
        Scheme::Cbcs,
        10,
        vec![DrmSystem::Widevine, DrmSystem::FairPlay],
        src.clone(),
        [0x11; 16],
    );
    assert!(enc.rotates() && enc.has_source());
    assert_eq!(enc.kid(4), None, "not prepared yet");
    let mut s = vec![vec![1u8; 64]];
    assert!(
        enc.protect(4, SampleCodec::Audio, &mut s, &mut 0, None)
            .is_none()
    );
    assert_eq!(s, vec![vec![1u8; 64]], "nothing encrypted without a key");
    assert!(enc.init_protection(SampleCodec::Audio, 4).is_none());
    let e = enc.prepare(6).unwrap_err();
    assert!(e.reason.contains('6') && !e.pending, "{e}");
    enc.prepare(4).unwrap();
    enc.prepare(5).unwrap();
    // The source changes its mind: the pinned key stays.
    src.keys
        .lock()
        .unwrap()
        .insert(4, Arc::new(period_key(7, None)));
    enc.prepare(4).unwrap();
    assert_eq!(enc.kid(4), Some([4; 16]));
    assert_eq!(src.asked.lock().unwrap().as_slice(), &[6, 4, 5]);
    // Per-key data: pssh box as given (version 1 with the key id), URIs, explicit IV.
    assert_eq!(
        enc.pssh(DrmSystem::Widevine, 5).unwrap(),
        pssh_box(&WIDEVINE_SYSTEM_ID, &[[5; 16]], &[0x08, 5])
    );
    assert_eq!(enc.system_data(DrmSystem::Widevine, 5), Some(vec![0x08, 5]));
    assert_eq!(
        enc.pssh(DrmSystem::FairPlay, 5),
        None,
        "FairPlay has no pssh"
    );
    assert_eq!(
        enc.key_uri(DrmSystem::FairPlay, 5).as_deref(),
        Some("skd://keys.example/5")
    );
    // cbcs takes the provider's IV as the constant IV of that key, else its own.
    assert_eq!(
        enc.init_protection(SampleCodec::Avc, 5)
            .unwrap()
            .constant_iv,
        Some([9; 16])
    );
    assert_eq!(
        enc.init_protection(SampleCodec::Avc, 4)
            .unwrap()
            .constant_iv,
        Some([0x11; 16])
    );
    let plain: Vec<u8> = (0..96).map(|i| i as u8).collect();
    let mut s = vec![plain.clone()];
    let p = enc
        .protect(5, SampleCodec::Audio, &mut s, &mut 0, None)
        .unwrap();
    assert_eq!(p.seig.unwrap().constant_iv, Some([9; 16]));
    assert_eq!(
        decrypt_sample(Scheme::Cbcs, &[0x55; 16], &[9; 16], &p.aux[0], &s[0], false),
        plain
    );
    assert!(enc.key_by_kid(&[5; 16]).is_some());
    assert!(enc.key_by_kid(&[6; 16]).is_none());
}

#[test]
fn pssh_boxes_parse_back() {
    use super::super::boxes::parse_pssh;
    let v0 = pssh_box(&WIDEVINE_SYSTEM_ID, &[], b"data");
    let p = parse_pssh(&v0).unwrap();
    assert_eq!(p.system_id, WIDEVINE_SYSTEM_ID);
    assert!(p.kids.is_empty());
    assert_eq!(p.data, b"data");
    let v1 = pssh_box(&PLAYREADY_SYSTEM_ID, &[[1; 16], [2; 16]], b"");
    let p = parse_pssh(&v1).unwrap();
    assert_eq!(p.kids, vec![[1; 16], [2; 16]]);
    assert!(p.data.is_empty());
    // The W3C common format example (one key id, no data).
    let w3c = unhex(
        "00000034 70737368 01000000 1077efec c0b24d02 ace33c1e 52e2fb4b 00000001
         01234567 89abcdef 01234567 89abcdef 00000000",
    );
    let p = parse_pssh(&w3c).unwrap();
    assert_eq!(p.system_id, COMMON_SYSTEM_ID);
    assert_eq!(p.kids, vec![arr16("0123456789abcdef0123456789abcdef")]);
    // Broken boxes.
    assert!(parse_pssh(&v0[..v0.len() - 1]).is_none());
    let mut long = v0.clone();
    long.push(0);
    assert!(parse_pssh(&long).is_none());
    let mut wrong = v0;
    wrong[4..8].copy_from_slice(b"moov");
    assert!(parse_pssh(&wrong).is_none());
    let mut huge = v1;
    huge[28..32].copy_from_slice(&u32::MAX.to_be_bytes());
    assert!(parse_pssh(&huge).is_none());
    assert!(parse_pssh(&[]).is_none());
}
