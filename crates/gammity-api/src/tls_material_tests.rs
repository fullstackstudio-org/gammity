use super::*;

use rcgen::{
    BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair, KeyUsagePurpose,
    date_time_ymd,
};

/// A generated certificate with its key.
struct Generated {
    pem: String,
    der: Vec<u8>,
    key_pem: String,
    key_der: Vec<u8>,
}

fn params(cn: &str, names: &[&str]) -> CertificateParams {
    let mut p =
        CertificateParams::new(names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>()).unwrap();
    p.distinguished_name = rcgen::DistinguishedName::new();
    p.distinguished_name.push(DnType::CommonName, cn);
    p
}

fn ca_params(cn: &str) -> CertificateParams {
    let mut p = params(cn, &[]);
    p.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    p.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    p
}

/// root -> intermediate -> leaf (`tv.example.com`), valid now.
struct Pki {
    root: Generated,
    intermediate: Generated,
    leaf: Generated,
}

fn generated(cert: &rcgen::Certificate, key: &KeyPair) -> Generated {
    Generated {
        pem: cert.pem(),
        der: cert.der().to_vec(),
        key_pem: key.serialize_pem(),
        key_der: key.serialize_der(),
    }
}

fn pki_with(leaf_params: &CertificateParams) -> Pki {
    let root_key = KeyPair::generate().unwrap();
    let root_params = ca_params("Test Root");
    let root_cert = root_params.self_signed(&root_key).unwrap();
    let root = generated(&root_cert, &root_key);
    let root_issuer = Issuer::new(root_params, root_key);

    let int_key = KeyPair::generate().unwrap();
    let int_params = ca_params("Test Intermediate");
    let int_cert = int_params.signed_by(&int_key, &root_issuer).unwrap();
    let intermediate = generated(&int_cert, &int_key);
    let int_issuer = Issuer::new(int_params, int_key);

    let leaf_key = KeyPair::generate().unwrap();
    let leaf_cert = leaf_params.signed_by(&leaf_key, &int_issuer).unwrap();
    let leaf = generated(&leaf_cert, &leaf_key);
    Pki {
        root,
        intermediate,
        leaf,
    }
}

fn pki() -> Pki {
    pki_with(&params(
        "tv.example.com",
        &["tv.example.com", "*.cdn.example.com"],
    ))
}

fn file(name: &str, data: impl AsRef<[u8]>) -> InputFile {
    InputFile {
        name: name.to_owned(),
        data: data.as_ref().to_vec(),
    }
}

fn kinds(a: &Analysis) -> Vec<FindingKind> {
    a.errors.iter().map(|f| f.kind).collect()
}

fn warning_kinds(a: &Analysis) -> Vec<FindingKind> {
    a.warnings.iter().map(|f| f.kind).collect()
}

#[test]
fn separate_files_in_any_order_are_assembled_leaf_first() {
    let p = pki();
    let files = [
        file("intermediate.pem", &p.intermediate.pem),
        file("privkey.pem", &p.leaf.key_pem),
        file("cert.pem", &p.leaf.pem),
    ];
    let a = analyze(&files, None, &Expectation::default());
    assert!(a.is_usable(), "{:?}", a.errors);
    assert_eq!(a.chain.len(), 2);
    assert_eq!(a.chain[0].common_name.as_deref(), Some("tv.example.com"));
    assert_eq!(a.chain[1].common_name.as_deref(), Some("Test Intermediate"));
    assert_eq!(a.key_type.as_deref(), Some("ECDSA"));
    assert!(a.warnings.is_empty(), "{:?}", a.warnings);
    let m = a.material().unwrap();
    assert_eq!(m.chain[0].as_ref(), p.leaf.der.as_slice());
    assert_eq!(m.chain[1].as_ref(), p.intermediate.der.as_slice());
    let kinds: Vec<ItemKind> = a.items.iter().map(|i| i.kind).collect();
    assert!(kinds.contains(&ItemKind::Leaf));
    assert!(kinds.contains(&ItemKind::Intermediate));
    assert!(kinds.contains(&ItemKind::PrivateKey));
}

#[test]
fn one_bundle_in_reverse_order_with_root_and_key_is_sorted_and_the_root_dropped() {
    let p = pki();
    let bundle = format!(
        "{}{}{}{}",
        p.root.pem, p.leaf.key_pem, p.intermediate.pem, p.leaf.pem
    );
    let a = analyze(&[file("all.pem", bundle)], None, &Expectation::default());
    assert!(a.is_usable(), "{:?}", a.errors);
    let m = a.material().unwrap();
    assert_eq!(m.chain.len(), 2, "the self-signed root is not served");
    assert_eq!(m.chain[0].as_ref(), p.leaf.der.as_slice());
    assert!(a.items.iter().any(|i| i.kind == ItemKind::Root));
    // The written PEM loads back as the same pair.
    let fullchain = m.fullchain_pem();
    let again = analyze(
        &[file("f.pem", &fullchain), file("k.pem", m.key_pem())],
        None,
        &Expectation::default(),
    );
    assert!(again.is_usable());
    assert_eq!(again.chain, a.chain);
}

#[test]
fn der_certificate_and_der_pkcs8_key_are_recognised() {
    let p = pki();
    let a = analyze(
        &[
            file("leaf.der", &p.leaf.der),
            file("int.cer", &p.intermediate.der),
            file("key.der", &p.leaf.key_der),
        ],
        None,
        &Expectation::default(),
    );
    assert!(a.is_usable(), "{:?}", a.errors);
    assert_eq!(a.chain.len(), 2);
}

/// PKCS#1 and SEC1 keys (the "BEGIN RSA/EC PRIVATE KEY" forms).
#[test]
fn pkcs1_and_sec1_keys_are_recognised() {
    // PKCS#1: a fixed RSA test key (ring cannot generate RSA keys), in both encodings.
    let rsa8 = include_str!("testdata/test-rsa-pkcs8.pem");
    let rsa1 = include_str!("testdata/test-rsa-pkcs1.pem");
    let rsa_key = KeyPair::from_pem(rsa8).unwrap();
    let rsa_cert = params("rsa.example.com", &["rsa.example.com"])
        .self_signed(&rsa_key)
        .unwrap();
    let a = analyze(
        &[file("c.pem", rsa_cert.pem()), file("k.pem", rsa1)],
        None,
        &Expectation::default(),
    );
    assert!(a.is_usable(), "{:?}", a.errors);
    assert_eq!(a.key_type.as_deref(), Some("RSA"));
    assert!(a.items.iter().any(|i| i.detail == "RSA key (PKCS#1)"));
    assert!(
        a.material()
            .unwrap()
            .key_pem()
            .contains("BEGIN RSA PRIVATE KEY")
    );

    // SEC1: rcgen's ECDSA key converted by hand is awkward; use rustls' own converter view of
    // the PKCS#8 key instead: a PKCS#8 ECDSA key wraps a SEC1 key in its privateKey octets.
    let p = pki();
    let pkcs8 = p.leaf.key_der.clone();
    let sec1 = sec1_of_pkcs8(&pkcs8);
    let sec1_pem = pem_block("EC PRIVATE KEY", &sec1);
    let a = analyze(
        &[
            file("c.pem", format!("{}{}", p.leaf.pem, p.intermediate.pem)),
            file("k.pem", sec1_pem),
        ],
        None,
        &Expectation::default(),
    );
    assert!(a.is_usable(), "{:?}", a.errors);
    assert!(a.items.iter().any(|i| i.detail.contains("SEC1")));
    assert!(
        a.material()
            .unwrap()
            .key_pem()
            .contains("BEGIN EC PRIVATE KEY")
    );
}

/// The SEC1 `ECPrivateKey` inside a PKCS#8 `PrivateKeyInfo` (the octets of its third element).
fn sec1_of_pkcs8(pkcs8: &[u8]) -> Vec<u8> {
    use x509_parser::der_parser::der::parse_der;
    let (_, info) = parse_der(pkcs8).unwrap();
    let seq = info.as_sequence().unwrap();
    seq[2].as_slice().unwrap().to_vec()
}

#[test]
fn a_key_of_another_certificate_is_refused() {
    let p = pki();
    let other = pki();
    let a = analyze(
        &[
            file("cert.pem", format!("{}{}", p.leaf.pem, p.intermediate.pem)),
            file("key.pem", &other.leaf.key_pem),
        ],
        None,
        &Expectation::default(),
    );
    assert!(!a.is_usable());
    assert!(
        kinds(&a).contains(&FindingKind::KeyMismatch),
        "{:?}",
        a.errors
    );
    assert!(a.material().is_none());
    assert!(
        a.error_text()
            .contains("does not belong to the certificate tv.example.com")
    );
}

#[test]
fn missing_key_or_certificate_is_refused() {
    let p = pki();
    let a = analyze(
        &[file("cert.pem", &p.leaf.pem)],
        None,
        &Expectation::default(),
    );
    assert_eq!(kinds(&a), vec![FindingKind::NoKey]);
    let a = analyze(
        &[file("key.pem", &p.leaf.key_pem)],
        None,
        &Expectation::default(),
    );
    assert_eq!(kinds(&a), vec![FindingKind::NoCertificate]);
}

#[test]
fn an_expired_certificate_is_refused_and_one_expiring_soon_warned_about() {
    let mut old = params("old.example.com", &["old.example.com"]);
    old.not_before = date_time_ymd(2020, 1, 1);
    old.not_after = date_time_ymd(2021, 1, 1);
    let p = pki_with(&old);
    let a = analyze(
        &[
            file("c.pem", format!("{}{}", p.leaf.pem, p.intermediate.pem)),
            file("k.pem", &p.leaf.key_pem),
        ],
        None,
        &Expectation::default(),
    );
    assert!(kinds(&a).contains(&FindingKind::Expired), "{:?}", a.errors);
    assert!(a.error_text().contains("expired on 2021-01-01"));

    let p = pki();
    // Pretend it is 10 days before the leaf's end.
    let leaf_end = a_leaf_end(&p);
    let now = UNIX_EPOCH + Duration::from_secs(u64::try_from(leaf_end).unwrap() - 10 * DAY);
    let a = analyze(
        &[
            file("c.pem", format!("{}{}", p.leaf.pem, p.intermediate.pem)),
            file("k.pem", &p.leaf.key_pem),
        ],
        None,
        &Expectation {
            now,
            ..Expectation::default()
        },
    );
    assert!(a.is_usable());
    assert_eq!(warning_kinds(&a), vec![FindingKind::Expiring]);
    assert_eq!(a.chain[0].days_left, 10);
}

fn a_leaf_end(p: &Pki) -> i64 {
    summarize_der(&p.leaf.der, SystemTime::now())
        .unwrap()
        .not_after_unix
}

#[test]
fn a_certificate_not_yet_valid_is_refused() {
    let mut future = params("new.example.com", &["new.example.com"]);
    future.not_before = date_time_ymd(2090, 1, 1);
    future.not_after = date_time_ymd(2091, 1, 1);
    let p = pki_with(&future);
    let a = analyze(
        &[
            file("c.pem", format!("{}{}", p.leaf.pem, p.intermediate.pem)),
            file("k.pem", &p.leaf.key_pem),
        ],
        None,
        &Expectation::default(),
    );
    assert!(
        kinds(&a).contains(&FindingKind::NotYetValid),
        "{:?}",
        a.errors
    );
}

#[test]
fn incomplete_chain_name_mismatch_and_unrelated_certificates_are_warnings() {
    let p = pki();
    let stranger = pki();
    let a = analyze(
        &[
            file("c.pem", &p.leaf.pem),
            file("k.pem", &p.leaf.key_pem),
            file("other.pem", &stranger.intermediate.pem),
        ],
        None,
        &Expectation {
            hosts: vec![
                "tv.example.com".to_owned(),
                "a.cdn.example.com".to_owned(),
                "radio.example.org".to_owned(),
            ],
            ..Expectation::default()
        },
    );
    assert!(a.is_usable(), "{:?}", a.errors);
    let w = warning_kinds(&a);
    assert!(w.contains(&FindingKind::IncompleteChain), "{w:?}");
    assert!(w.contains(&FindingKind::NameMismatch), "{w:?}");
    assert!(w.contains(&FindingKind::Ignored), "{w:?}");
    let mismatch = a
        .warnings
        .iter()
        .find(|f| f.kind == FindingKind::NameMismatch)
        .unwrap();
    assert!(mismatch.message.contains("radio.example.org"));
    assert!(!mismatch.message.contains("clients use tv.example.com"));
}

#[test]
fn names_match_exactly_by_wildcard_and_by_address() {
    assert!(name_matches("tv.example.com", "TV.example.com"));
    assert!(name_matches("*.example.com", "tv.example.com"));
    assert!(!name_matches("*.example.com", "a.b.example.com"));
    assert!(!name_matches("*.example.com", "example.com"));
    assert!(name_matches("192.0.2.1", "192.0.2.1"));
    assert!(name_matches("2001:db8::1", "[2001:db8::1]"));
    assert!(!name_matches("tv.example.com", "192.0.2.1"));
}

fn pfx(p: &Pki, password: &str) -> Vec<u8> {
    use p12_keystore::{Certificate, KeyStore, KeyStoreEntry, PrivateKey, PrivateKeyChain};
    let chain = [
        Certificate::from_der(&p.leaf.der).unwrap(),
        Certificate::from_der(&p.intermediate.der).unwrap(),
    ];
    let key = PrivateKey::from_der(&p.leaf.key_der).unwrap();
    let mut store = KeyStore::new();
    store.add_entry(
        "tv",
        KeyStoreEntry::PrivateKeyChain(PrivateKeyChain::new(
            p12_keystore::LocalKeyId(b"id1".to_vec()),
            key,
            chain,
        )),
    );
    store.writer(password).write().unwrap()
}

#[test]
fn a_pkcs12_archive_opens_with_its_password_only() {
    let p = pki();
    let data = pfx(&p, "s3cret");
    let ok = analyze(
        &[file("site.pfx", &data)],
        Some("s3cret"),
        &Expectation::default(),
    );
    assert!(ok.is_usable(), "{:?}", ok.errors);
    assert_eq!(ok.chain.len(), 2);
    assert!(ok.items.iter().any(|i| i.kind == ItemKind::Pkcs12));
    assert_eq!(
        ok.material().unwrap().chain[0].as_ref(),
        p.leaf.der.as_slice()
    );

    let none = analyze(&[file("site.pfx", &data)], None, &Expectation::default());
    assert_eq!(kinds(&none)[0], FindingKind::Password);
    assert!(none.error_text().contains("needs its password"));
    let wrong = analyze(
        &[file("site.pfx", &data)],
        Some("nope"),
        &Expectation::default(),
    );
    assert!(wrong.error_text().contains("wrong password"));
}

#[test]
fn garbage_csr_and_encrypted_keys_get_clear_messages() {
    let a = analyze(
        &[file("x.bin", b"\x00\x01hello")],
        None,
        &Expectation::default(),
    );
    assert!(
        a.error_text().contains("x.bin: not recognised"),
        "{}",
        a.error_text()
    );
    let a = analyze(
        &[file(
            "k.pem",
            "-----BEGIN ENCRYPTED PRIVATE KEY-----\nAAAA\n-----END ENCRYPTED PRIVATE KEY-----\n",
        )],
        None,
        &Expectation::default(),
    );
    assert!(a.error_text().contains("encrypted private key"));
    let a = analyze(
        &[file(
            "r.csr",
            "-----BEGIN CERTIFICATE REQUEST-----\nAAAA\n-----END CERTIFICATE REQUEST-----\n",
        )],
        None,
        &Expectation::default(),
    );
    assert!(a.error_text().contains("certificate request"));
}

#[test]
fn listener_files_must_start_with_the_server_certificate() {
    let p = pki();
    let dir = std::env::temp_dir().join(format!("gammity-tlsm-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let cert = dir.join("c.pem");
    let key = dir.join("k.pem");
    std::fs::write(&key, &p.leaf.key_pem).unwrap();
    std::fs::write(&cert, format!("{}{}", p.leaf.pem, p.intermediate.pem)).unwrap();
    assert!(inspect_files(&cert, &key, &Expectation::default()).is_usable());
    std::fs::write(&cert, format!("{}{}", p.intermediate.pem, p.leaf.pem)).unwrap();
    let a = inspect_files(&cert, &key, &Expectation::default());
    assert!(kinds(&a).contains(&FindingKind::Order), "{:?}", a.errors);
    let a = inspect_files(&dir.join("missing.pem"), &key, &Expectation::default());
    assert_eq!(kinds(&a), vec![FindingKind::Unreadable]);
    assert!(a.error_text().contains("cannot read the certificate"));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn stored_files_are_private_and_load_back() {
    let p = pki();
    let a = analyze(
        &[
            file("c.pem", format!("{}{}", p.leaf.pem, p.intermediate.pem)),
            file("k.pem", &p.leaf.key_pem),
        ],
        None,
        &Expectation::default(),
    );
    let dir = std::env::temp_dir()
        .join(format!("gammity-tlss-{}", std::process::id()))
        .join("tls")
        .join(dir_name(a.leaf(), "listener"));
    let (cert, key) = store(&dir, a.material().unwrap()).unwrap();
    assert!(dir.ends_with("tv.example.com"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for path in [&cert, &key] {
            let mode = std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "{}", path.display());
        }
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
    }
    assert!(inspect_files(&cert, &key, &Expectation::default()).is_usable());
    // rustls loads them as the listener would.
    assert!(crate::tls::TlsServer::load(&cert, &key).is_ok());
    std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap()).unwrap();
}

#[test]
fn directory_names_are_safe() {
    let p = pki();
    let leaf = summarize_der(&p.leaf.der, SystemTime::now()).unwrap();
    assert_eq!(dir_name(Some(&leaf), "x"), "tv.example.com");
    let mut wild = leaf.clone();
    wild.names = vec!["*.example.com".to_owned()];
    assert_eq!(dir_name(Some(&wild), "x"), "wildcard.example.com");
    let mut evil = leaf;
    evil.names = vec!["../../etc".to_owned()];
    assert!(!dir_name(Some(&evil), "x").contains('/'));
    assert_eq!(dir_name(None, "0.0.0.0:443"), "0.0.0.0_443");
}
