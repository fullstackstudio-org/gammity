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
/// short slice (10 bytes) that stays clear.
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

#[test]
fn avc_subsamples_keep_headers_clear() {
    let s = avc_sample(1000);
    // cenc: 24 (SEI) + 4 + 32 + remainder clear; protected a multiple of 16.
    let subs = video_subsamples(&s, SampleCodec::Avc, Scheme::Cenc);
    let protected = (1000 - 32) / 16 * 16;
    assert_eq!(
        subs,
        vec![
            Subsample {
                clear: (24 + 4 + 1000 - protected) as u16,
                protected: protected as u32
            },
            Subsample {
                clear: 14,
                protected: 0
            },
        ]
    );
    // cbcs: the protected part need not be whole blocks.
    let subs = video_subsamples(&s, SampleCodec::Avc, Scheme::Cbcs);
    assert_eq!(subs[0].clear, 24 + 4 + 32);
    assert_eq!(subs[0].protected, 1000 - 32);
    let total: usize = subs
        .iter()
        .map(|s| usize::from(s.clear) + s.protected as usize)
        .sum();
    assert_eq!(total, s.len());
}

#[test]
fn hevc_subsamples_use_the_vcl_types() {
    // A prefix SEI (39) stays clear, an IDR slice (19) is protected.
    let mut s = Vec::new();
    for (header, len) in [([0x4e, 0x01], 30usize), ([0x26, 0x01], 500)] {
        s.extend_from_slice(&(len as u32).to_be_bytes());
        s.extend_from_slice(&header);
        s.resize(s.len() + len - 2, 0xAA);
    }
    let subs = video_subsamples(&s, SampleCodec::Hevc, Scheme::Cbcs);
    assert_eq!(
        subs,
        vec![Subsample {
            clear: 34 + 4 + 32,
            protected: 500 - 32
        }]
    );
}

#[test]
fn long_clear_runs_and_many_slices_fit_the_aux_entry() {
    // A 70 000-byte SEI is clear: two entries.
    let mut s = Vec::new();
    s.extend_from_slice(&70_000u32.to_be_bytes());
    s.push(0x06);
    s.resize(4 + 70_000, 1);
    let subs = video_subsamples(&s, SampleCodec::Avc, Scheme::Cenc);
    assert_eq!(subs.len(), 2);
    assert_eq!(subs[0].clear, 0xFFFF);
    assert_eq!(usize::from(subs[1].clear), 70_004 - 0xFFFF);
    // 68 slices: at most MAX_SUBSAMPLES entries, all bytes accounted for.
    let mut many = Vec::new();
    for _ in 0..68 {
        many.extend_from_slice(&3000u32.to_be_bytes());
        many.push(0x41);
        many.resize(many.len() + 2999, 2);
    }
    let subs = video_subsamples(&many, SampleCodec::Avc, Scheme::Cenc);
    assert!(subs.len() <= MAX_SUBSAMPLES, "{}", subs.len());
    let total: usize = subs
        .iter()
        .map(|s| usize::from(s.clear) + s.protected as usize)
        .sum();
    assert_eq!(total, many.len());
    assert!(8 + 2 + 6 * subs.len() <= 255);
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
        let aux = enc.encrypt_sample(0, SampleCodec::Avc, &mut data, &mut counter);
        assert_ne!(data, plain, "{scheme:?}");
        // Headers stay clear.
        assert_eq!(&data[..24 + 4 + 32], &plain[..24 + 4 + 32]);
        assert_eq!(&data[data.len() - 14..], &plain[plain.len() - 14..]);
        let back = decrypt_sample(scheme, &[0x40; 16], &[0x11; 16], &aux, &data, true);
        assert_eq!(back, plain, "{scheme:?}");
        let audio: Vec<u8> = (0..371).map(|i| i as u8).collect();
        let mut a = audio.clone();
        let aux = enc.encrypt_sample(0, SampleCodec::Audio, &mut a, &mut counter);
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
    let p = enc.protect(0, SampleCodec::Audio, &mut samples, &mut counter);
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
    assert_eq!(enc.kid(2), [3; 16]);
    assert_eq!(enc.kid(4), [2; 16]);
    let mut samples = vec![avc_sample(300)];
    let p = enc.protect(4, SampleCodec::Avc, &mut samples, &mut 0);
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
            },
            [0; 16]
        )
        .is_err()
    );
}
