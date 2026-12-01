#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU16, AtomicU64, Ordering};
use std::time::Duration;

use gammity_segment::cmaf::boxes::pssh_box;
use gammity_segment::cmaf::encrypt::{
    DrmSystem, FAIRPLAY_SYSTEM_ID, KeySource, PLAYREADY_SYSTEM_ID, Scheme, WIDEVINE_SYSTEM_ID,
    base64, parse_hex16, uuid,
};

use super::*;
use crate::drm::fake_kms::{FakeKms, Response};
use crate::drm::http::{KeyClient, TlsMaterial};
use crate::drm::source::{ProviderSource, SourceConfig};
use crate::drm::status::{ProviderState, ProviderStatus};

const KID1: &str = "6c5f5206-7d98-4808-84d8-94f132c1e9be";
const KID2: &str = "1fa7d41b-3fbd-4f3a-9b1b-cc0f2fdcd7b5";

fn kid(s: &str) -> [u8; 16] {
    parse_hex16(s).unwrap()
}

fn req(periods: &[(u64, &str)], rotating: bool, systems: Vec<DrmSystem>) -> KeyRequest {
    KeyRequest {
        content_id: "tv1 & co".into(),
        periods: periods.iter().map(|(p, k)| (*p, kid(k))).collect(),
        rotating,
        scheme: Scheme::Cbcs,
        systems,
    }
}

/// The request document, byte for byte (SPEKE v2 / CPIX 2.3 request shape).
#[test]
fn request_golden_single_key() {
    let doc = build_request(
        &req(
            &[(0, KID1)],
            false,
            vec![DrmSystem::Widevine, DrmSystem::ClearKey],
        ),
        false,
    );
    let expected = r#"<?xml version="1.0" encoding="UTF-8"?>
<cpix:CPIX xmlns:cpix="urn:dashif:org:cpix" xmlns:pskc="urn:ietf:params:xml:ns:keyprov:pskc" contentId="tv1 &amp; co" version="2.3">
  <cpix:ContentKeyList>
    <cpix:ContentKey kid="6c5f5206-7d98-4808-84d8-94f132c1e9be" commonEncryptionScheme="cbcs"/>
  </cpix:ContentKeyList>
  <cpix:DRMSystemList>
    <cpix:DRMSystem kid="6c5f5206-7d98-4808-84d8-94f132c1e9be" systemId="edef8ba9-79d6-4ace-a3c8-27dcd51d21ed">
      <cpix:PSSH/>
      <cpix:ContentProtectionData/>
    </cpix:DRMSystem>
  </cpix:DRMSystemList>
  <cpix:ContentKeyUsageRuleList>
    <cpix:ContentKeyUsageRule kid="6c5f5206-7d98-4808-84d8-94f132c1e9be" intendedTrackType="ALL"/>
  </cpix:ContentKeyUsageRuleList>
</cpix:CPIX>
"#;
    assert_eq!(doc, expected);
}

#[test]
fn request_golden_rotation_with_fairplay() {
    // BuyDRM: the content id also as the document id.
    let doc = build_request(
        &req(&[(7, KID1), (8, KID2)], true, vec![DrmSystem::FairPlay]),
        true,
    );
    let expected = r#"<?xml version="1.0" encoding="UTF-8"?>
<cpix:CPIX xmlns:cpix="urn:dashif:org:cpix" xmlns:pskc="urn:ietf:params:xml:ns:keyprov:pskc" id="tv1 &amp; co" contentId="tv1 &amp; co" version="2.3">
  <cpix:ContentKeyList>
    <cpix:ContentKey kid="6c5f5206-7d98-4808-84d8-94f132c1e9be" commonEncryptionScheme="cbcs"/>
    <cpix:ContentKey kid="1fa7d41b-3fbd-4f3a-9b1b-cc0f2fdcd7b5" commonEncryptionScheme="cbcs"/>
  </cpix:ContentKeyList>
  <cpix:DRMSystemList>
    <cpix:DRMSystem kid="6c5f5206-7d98-4808-84d8-94f132c1e9be" systemId="94ce86fb-07ff-4f43-adb8-93d2fa968ca2">
      <cpix:URIExtXKey/>
      <cpix:HLSSignalingData playlist="media"/>
      <cpix:HLSSignalingData playlist="master"/>
    </cpix:DRMSystem>
    <cpix:DRMSystem kid="1fa7d41b-3fbd-4f3a-9b1b-cc0f2fdcd7b5" systemId="94ce86fb-07ff-4f43-adb8-93d2fa968ca2">
      <cpix:URIExtXKey/>
      <cpix:HLSSignalingData playlist="media"/>
      <cpix:HLSSignalingData playlist="master"/>
    </cpix:DRMSystem>
  </cpix:DRMSystemList>
  <cpix:ContentKeyPeriodList>
    <cpix:ContentKeyPeriod id="keyPeriod_7" index="7"/>
    <cpix:ContentKeyPeriod id="keyPeriod_8" index="8"/>
  </cpix:ContentKeyPeriodList>
  <cpix:ContentKeyUsageRuleList>
    <cpix:ContentKeyUsageRule kid="6c5f5206-7d98-4808-84d8-94f132c1e9be" intendedTrackType="ALL">
      <cpix:KeyPeriodFilter periodId="keyPeriod_7"/>
    </cpix:ContentKeyUsageRule>
    <cpix:ContentKeyUsageRule kid="1fa7d41b-3fbd-4f3a-9b1b-cc0f2fdcd7b5" intendedTrackType="ALL">
      <cpix:KeyPeriodFilter periodId="keyPeriod_8"/>
    </cpix:ContentKeyUsageRule>
  </cpix:ContentKeyUsageRuleList>
</cpix:CPIX>
"#;
    assert_eq!(doc, expected);
    // gammity parses its own request back (round trip of the shared elements).
    let back = parse_document(doc.as_bytes()).unwrap();
    assert_eq!(back.keys.len(), 2);
    assert_eq!(
        back.periods,
        vec![("keyPeriod_7".into(), 7), ("keyPeriod_8".into(), 8)]
    );
    assert_eq!(back.systems[1].system_id, FAIRPLAY_SYSTEM_ID);
}

/// A response in the shape of the DASH-IF CPIX 2.3 examples: a default namespace for CPIX,
/// `pskc:` keys, whitespace inside base64, a PlayReady PSSH (version 1, with the key id),
/// `ContentProtectionData`, and FairPlay HLS signalling data only (no `URIExtXKey`).
fn example_response(pr_pssh: &[u8], wv_pssh: &[u8]) -> String {
    let key = base64(&[0x11; 16]);
    let iv = base64(&[0x22; 16]);
    let fp_line = base64(
        format!(
            "#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://fps.example/{KID1}\",KEYFORMAT=\"com.apple.streamingkeydelivery\",KEYFORMATVERSIONS=\"1\"\n"
        )
        .as_bytes(),
    );
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<CPIX xmlns="urn:dashif:org:cpix" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" xmlns:pskc="urn:ietf:params:xml:ns:keyprov:pskc" contentId="tv1" version="2.3">
  <ContentKeyList>
    <ContentKey kid="{KID1}" explicitIV="{iv}" commonEncryptionScheme="cbcs">
      <Data>
        <pskc:Secret>
          <pskc:PlainValue>
            {key}
          </pskc:PlainValue>
        </pskc:Secret>
      </Data>
    </ContentKey>
  </ContentKeyList>
  <DRMSystemList>
    <!-- PlayReady -->
    <DRMSystem kid="{KID1}" systemId="9a04f079-9840-4286-ab92-e65be0885f95">
      <PSSH>{pr}</PSSH>
      <ContentProtectionData>{cpd}</ContentProtectionData>
    </DRMSystem>
    <DRMSystem kid="{KID1}" systemId="EDEF8BA9-79D6-4ACE-A3C8-27DCD51D21ED">
      <PSSH>{wv}</PSSH>
    </DRMSystem>
    <DRMSystem kid="{KID1}" systemId="94ce86fb-07ff-4f43-adb8-93d2fa968ca2">
      <HLSSignalingData playlist="media">{fp_line}</HLSSignalingData>
      <HLSSignalingData playlist="master">{fp_line}</HLSSignalingData>
    </DRMSystem>
  </DRMSystemList>
</CPIX>
"#,
        pr = base64(pr_pssh),
        wv = base64(wv_pssh),
        cpd = base64(b"<mspr:pro>AAAA</mspr:pro>"),
    )
}

#[test]
fn a_dash_if_shaped_response_parses_into_period_keys() {
    let pr = pssh_box(&PLAYREADY_SYSTEM_ID, &[kid(KID1)], b"\x01\x02");
    let wv = pssh_box(&WIDEVINE_SYSTEM_ID, &[], b"\x08\x01\x12\x10");
    let xml = example_response(&pr, &wv);
    let doc = parse_document(xml.as_bytes()).unwrap();
    assert_eq!(doc.keys.len(), 1);
    assert_eq!(doc.keys[0].key, Some([0x11; 16]));
    assert_eq!(doc.keys[0].explicit_iv, Some([0x22; 16]));
    assert_eq!(doc.systems.len(), 3);
    assert_eq!(
        doc.systems[0].content_protection.as_deref(),
        Some(&b"<mspr:pro>AAAA</mspr:pro>"[..])
    );
    // Key bytes never show in Debug.
    assert!(!format!("{doc:?}").contains("17, 17"), "{doc:?}");

    let r = req(
        &[(0, KID1)],
        false,
        vec![
            DrmSystem::Widevine,
            DrmSystem::PlayReady,
            DrmSystem::FairPlay,
        ],
    );
    let keys = period_keys(&r, &doc).unwrap();
    let (p, k) = &keys[0];
    assert_eq!(*p, 0);
    assert_eq!(k.kid(), &kid(KID1));
    assert_eq!(k.key(), &[0x11; 16]);
    assert_eq!(
        k.explicit_iv(),
        Some(&[0x22; 16]),
        "cbcs takes the explicit IV"
    );
    assert_eq!(k.pssh_box(DrmSystem::PlayReady), Some(pr.as_slice()));
    assert_eq!(k.pssh_box(DrmSystem::Widevine), Some(wv.as_slice()));
    assert_eq!(
        k.uri(DrmSystem::FairPlay),
        Some(format!("skd://fps.example/{KID1}").as_str())
    );
    // cenc ignores the explicit IV (per-sample IVs).
    let mut cenc = r;
    cenc.scheme = Scheme::Cenc;
    cenc.systems = vec![DrmSystem::Widevine];
    assert_eq!(period_keys(&cenc, &doc).unwrap()[0].1.explicit_iv(), None);
}

#[test]
fn unusable_answers_are_errors() {
    let pr = pssh_box(&PLAYREADY_SYSTEM_ID, &[], b"\x01");
    let wv = pssh_box(&WIDEVINE_SYSTEM_ID, &[], b"\x08");
    let xml = example_response(&pr, &wv);
    let doc = parse_document(xml.as_bytes()).unwrap();
    // A key id that was not answered.
    assert!(period_keys(&req(&[(0, KID2)], false, vec![]), &doc).is_err());
    // A PSSH box of the wrong system.
    let swapped = example_response(&wv, &wv);
    let doc2 = parse_document(swapped.as_bytes()).unwrap();
    let e = period_keys(&req(&[(0, KID1)], false, vec![DrmSystem::PlayReady]), &doc2).unwrap_err();
    assert!(e.contains("another DRM system"), "{e}");
    // Encrypted key delivery.
    let enc = xml
        .replace(
            "<pskc:PlainValue>",
            "<pskc:EncryptedValue><pskc:CipherData/></pskc:EncryptedValue><pskc:Unused>",
        )
        .replace("</pskc:PlainValue>", "</pskc:Unused>");
    let doc3 = parse_document(enc.as_bytes()).unwrap();
    let e = period_keys(&req(&[(0, KID1)], false, vec![]), &doc3).unwrap_err();
    assert!(e.contains("encrypted"), "{e}");
    // Not CPIX, not XML, cut short.
    assert!(parse_document(b"<html/>").is_err());
    assert!(parse_document(b"\x00\x01").is_err());
    assert!(parse_document(&xml.as_bytes()[..200]).is_err());
    // A key that is not 16 bytes.
    let short = xml.replace(&base64(&[0x11; 16]), &base64(&[0x11; 8]));
    assert!(parse_document(short.as_bytes()).is_err());
    assert_eq!(
        uri_of_key_line("#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://a/b\",KEYFORMAT=\"x\""),
        Some("skd://a/b".into())
    );
}

/// The fake key server's CPIX answer: one key per requested `ContentKey` (the key is the
/// first 16 bytes of SHA-256 of the key id plus `generation`), PSSH boxes per requested
/// system, FairPlay URIs. Parsed with plain string search, independent of gammity's parser.
fn fake_cpix_answer(body: &[u8], generation: u64) -> Vec<u8> {
    use sha2::{Digest, Sha256};
    let text = String::from_utf8_lossy(body);
    let attr = |line: &str, name: &str| {
        let at = line.find(&format!("{name}=\""))? + name.len() + 2;
        let end = line[at..].find('"')?;
        Some(line[at..at + end].to_owned())
    };
    let mut keys = String::new();
    let mut systems = String::new();
    for line in text.lines() {
        if line.contains("<cpix:ContentKey ") {
            let k = attr(line, "kid").unwrap();
            let mut h = Sha256::new();
            h.update(k.as_bytes());
            h.update(generation.to_be_bytes());
            let key = base64(&h.finalize()[..16]);
            keys.push_str(&format!(
                "<cpix:ContentKey kid=\"{k}\"><cpix:Data><pskc:Secret><pskc:PlainValue>{key}</pskc:PlainValue></pskc:Secret></cpix:Data></cpix:ContentKey>\n"
            ));
        }
        if line.contains("<cpix:DRMSystem ") {
            let k = attr(line, "kid").unwrap();
            let sys = attr(line, "systemId").unwrap();
            let id = parse_hex16(&sys).unwrap();
            let inner = if id == FAIRPLAY_SYSTEM_ID {
                format!(
                    "<cpix:URIExtXKey>{}</cpix:URIExtXKey>",
                    base64(format!("skd://fake/{k}").as_bytes())
                )
            } else {
                format!(
                    "<cpix:PSSH>{}</cpix:PSSH>",
                    base64(&pssh_box(&id, &[parse_hex16(&k).unwrap()], b"fake"))
                )
            };
            systems.push_str(&format!(
                "<cpix:DRMSystem kid=\"{k}\" systemId=\"{sys}\">{inner}</cpix:DRMSystem>\n"
            ));
        }
    }
    format!(
        "<?xml version=\"1.0\"?><cpix:CPIX xmlns:cpix=\"urn:dashif:org:cpix\" xmlns:pskc=\"urn:ietf:params:xml:ns:keyprov:pskc\"><cpix:ContentKeyList>{keys}</cpix:ContentKeyList><cpix:DRMSystemList>{systems}</cpix:DRMSystemList></cpix:CPIX>"
    )
    .into_bytes()
}

fn client(kms: &FakeKms, timeout: Duration, retries: u32, mtls: bool) -> KeyClient {
    let tls = gammity_config::model::ProviderTls {
        ca: Some(kms.ca.to_string_lossy().into_owned()),
        cert: mtls.then(|| kms.client.0.to_string_lossy().into_owned()),
        key: mtls.then(|| kms.client.1.to_string_lossy().into_owned()),
    };
    KeyClient::new(timeout, retries, TlsMaterial::load(&tls).unwrap())
        .unwrap()
        .with_backoff(Duration::from_millis(10))
}

#[tokio::test]
async fn speke_requests_carry_the_version_header_and_bearer_token() {
    let kms = FakeKms::start(false, |r| Response::ok(fake_cpix_answer(&r.body, 0))).await;
    let f = CpixFetcher::new(
        &format!("{}/speke/v2", kms.base),
        Dialect::Speke,
        Some("t0ken".into()),
        None,
        &[("X-Api-Key".into(), "k3y".into())],
        client(&kms, Duration::from_secs(5), 0, false),
    )
    .unwrap();
    let r = req(
        &[(0, KID1)],
        false,
        vec![DrmSystem::Widevine, DrmSystem::PlayReady],
    );
    let keys = f.fetch(&r).await.unwrap();
    assert_eq!(keys[0].1.kid(), &kid(KID1));
    assert!(keys[0].1.pssh_box(DrmSystem::PlayReady).is_some());
    let seen = kms.seen();
    assert_eq!(seen[0].method, "POST");
    assert_eq!(seen[0].target, "/speke/v2");
    assert_eq!(seen[0].headers["x-speke-version"], "2.0");
    assert_eq!(seen[0].headers["authorization"], "Bearer t0ken");
    assert_eq!(seen[0].headers["x-api-key"], "k3y");
    assert!(seen[0].headers["content-type"].starts_with("application/xml"));
}

/// BuyDRM KeyOS: the token is the `auth-token` query parameter, no SPEKE header; FairPlay
/// URIs and mutual TLS work too.
#[tokio::test]
async fn buydrm_sends_the_token_as_auth_token_over_mutual_tls() {
    let kms = FakeKms::start(true, |r| Response::ok(fake_cpix_answer(&r.body, 0))).await;
    let f = CpixFetcher::new(
        &format!("{}/api/v4/getKeysNoEncryption", kms.base),
        Dialect::Buydrm,
        Some("eyJ.jwt.sig".into()),
        None,
        &[],
        client(&kms, Duration::from_secs(5), 0, true),
    )
    .unwrap();
    let r = req(
        &[(0, KID1)],
        false,
        vec![DrmSystem::FairPlay, DrmSystem::Widevine],
    );
    let keys = f.fetch(&r).await.unwrap();
    assert_eq!(
        keys[0].1.uri(DrmSystem::FairPlay),
        Some(format!("skd://fake/{KID1}").as_str())
    );
    let seen = kms.seen();
    assert_eq!(
        seen[0].target,
        "/api/v4/getKeysNoEncryption?auth-token=eyJ.jwt.sig"
    );
    assert!(!seen[0].headers.contains_key("x-speke-version"));
    assert!(!seen[0].headers.contains_key("authorization"));

    // Without the client certificate the server refuses the TLS handshake.
    let bare = CpixFetcher::new(
        &format!("{}/api/v4/getKeysNoEncryption", kms.base),
        Dialect::Buydrm,
        Some("eyJ.jwt.sig".into()),
        None,
        &[],
        client(&kms, Duration::from_secs(5), 0, false),
    )
    .unwrap();
    let e = bare.fetch(&r).await.unwrap_err();
    // The token never shows in an error.
    assert!(!e.message.contains("eyJ"), "{}", e.message);
}

#[tokio::test]
async fn auth_failures_are_not_retried_and_server_errors_are() {
    let status = Arc::new(AtomicU16::new(401));
    let s2 = Arc::clone(&status);
    let kms = FakeKms::start(false, move |_| Response::status(s2.load(Ordering::Relaxed))).await;
    let f = CpixFetcher::new(
        &kms.base,
        Dialect::Cpix,
        Some("secret-token".into()),
        None,
        &[],
        client(&kms, Duration::from_secs(5), 3, false),
    )
    .unwrap();
    let r = req(&[(0, KID1)], false, vec![]);
    let e = f.fetch(&r).await.unwrap_err();
    assert!(e.auth && !e.retryable, "{e:?}");
    assert!(e.message.contains("refused"), "{}", e.message);
    assert_eq!(kms.seen().len(), 1, "a refused credential is not retried");
    status.store(503, Ordering::Relaxed);
    let e = f.fetch(&r).await.unwrap_err();
    assert!(e.retryable && e.message.contains("503"), "{e:?}");
    assert_eq!(
        kms.seen().len(),
        1 + 4,
        "three retries after the first attempt"
    );
    assert!(!e.message.contains("secret-token"));
}

#[tokio::test]
async fn timeouts_and_redirects_are_errors() {
    let kms = FakeKms::start(false, |r| {
        if r.target.starts_with("/slow") {
            let mut resp = Response::ok(Vec::new());
            resp.delay = Duration::from_secs(3);
            resp
        } else {
            Response::status(302)
        }
    })
    .await;
    let c = client(&kms, Duration::from_millis(300), 0, false);
    let slow = CpixFetcher::new(
        &format!("{}/slow", kms.base),
        Dialect::Cpix,
        None,
        None,
        &[],
        c.clone(),
    )
    .unwrap();
    let e = slow
        .fetch(&req(&[(0, KID1)], false, vec![]))
        .await
        .unwrap_err();
    assert!(e.retryable && e.message.contains("no answer"), "{e:?}");
    let redirect = CpixFetcher::new(&kms.base, Dialect::Cpix, None, None, &[], c).unwrap();
    let e = redirect
        .fetch(&req(&[(0, KID1)], false, vec![]))
        .await
        .unwrap_err();
    assert!(e.message.contains("redirect"), "{e:?}");
    assert!(
        CpixFetcher::new(
            "http://localhost/x",
            Dialect::Cpix,
            None,
            None,
            &[],
            client(&kms, Duration::from_secs(1), 0, false)
        )
        .is_err(),
        "https only"
    );
}

fn source(
    kms: &FakeKms,
    rotate_s: u32,
    max_stale: Duration,
    systems: Vec<DrmSystem>,
) -> (Arc<ProviderSource>, Arc<ProviderStatus>) {
    let f = CpixFetcher::new(
        &kms.base,
        Dialect::Speke,
        None,
        None,
        &[],
        client(kms, Duration::from_secs(2), 0, false),
    )
    .unwrap();
    let status = Arc::new(ProviderStatus::default());
    let src = ProviderSource::new(
        SourceConfig {
            provider: "kms".into(),
            content_id: "tv1".into(),
            rotate_s,
            scheme: Scheme::Cbcs,
            systems,
            max_stale,
            ahead: 2,
            max_backoff: Duration::from_millis(100),
        },
        Arc::new(f),
        Arc::clone(&status),
    );
    src.start().unwrap();
    (src, status)
}

async fn wait_key(src: &ProviderSource, period: u64) -> Arc<PeriodKey> {
    for _ in 0..200 {
        if let Ok(k) = src.key(period) {
            return k;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("no key for period {period}");
}

/// The first key period is fetched before the packager asks, the next ones ahead of
/// rotation, and every period has its own key id and key.
#[tokio::test]
async fn rotation_prefetches_the_next_periods() {
    let kms = FakeKms::start(false, |r| Response::ok(fake_cpix_answer(&r.body, 0))).await;
    let (src, status) = source(&kms, 4, Duration::from_secs(60), vec![DrmSystem::Widevine]);
    let first = crate::drm::source::wall_period(4);
    let k0 = wait_key(&src, first).await;
    // Ahead: first + 1 and first + 2 are there without being asked.
    for _ in 0..200 {
        if status.snapshot().keys >= 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(kms.seen().iter().any(|r| String::from_utf8_lossy(&r.body).contains(&format!("index=\"{}\"", first + 2))));
    let requests = kms.seen().len();
    let k1 = src.key(first + 1).unwrap();
    assert_ne!(k0.kid(), k1.kid());
    assert_ne!(k0.key(), k1.key());
    assert_eq!(
        k0.kid(),
        &crate::drm::source::derive_kid("kms", "tv1", Scheme::Cbcs, 4, first)
    );
    assert_eq!(kms.seen().len(), requests, "answered from memory");
    // A jump to a later period: the newest key stands in for it at once (the provider
    // answered recently), and the periods after it are fetched.
    let k5 = src.key(first + 5).unwrap();
    assert_eq!(
        k5.kid(),
        &crate::drm::source::derive_kid("kms", "tv1", Scheme::Cbcs, 4, first + 2)
    );
    assert_eq!(src.key(first + 5).unwrap().kid(), k5.kid(), "pinned");
    for _ in 0..200 {
        if status.snapshot().keys >= 5 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let k6 = src.key(first + 6).unwrap();
    assert_eq!(
        k6.kid(),
        &crate::drm::source::derive_kid("kms", "tv1", Scheme::Cbcs, 4, first + 6)
    );
    assert_eq!(status.snapshot().state, ProviderState::Ok);
    assert!(status.snapshot().keys >= 4);
}

/// A failing provider: the previous key goes on for a new period while the last answer is
/// younger than max_stale_s, then there is no key (the packager publishes nothing), and the
/// first answer after that brings keys back.
#[tokio::test]
async fn a_failing_provider_goes_stale_then_fails_closed_then_recovers() {
    let fail = Arc::new(AtomicU16::new(0));
    let f2 = Arc::clone(&fail);
    let kms = FakeKms::start(false, move |r| match f2.load(Ordering::Relaxed) {
        0 => Response::ok(fake_cpix_answer(&r.body, 0)),
        s => Response::status(s),
    })
    .await;
    // Long key periods: the current one and the next two are fetched ahead.
    let (src, status) = source(
        &kms,
        1000,
        Duration::from_millis(600),
        vec![DrmSystem::Widevine],
    );
    let base = crate::drm::source::wall_period(1000);
    for _ in 0..200 {
        if status.snapshot().keys >= 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let k = src.key(base).unwrap();
    assert_eq!(
        k.kid(),
        &crate::drm::source::derive_kid("kms", "tv1", Scheme::Cbcs, 1000, base)
    );
    fail.store(500, Ordering::Relaxed);
    // Known periods keep their keys whatever happens.
    assert_eq!(src.key(base).unwrap().kid(), k.kid());
    // A new period within the stale limit: the newest key goes on.
    let newest = src.key(base + 2).unwrap();
    assert_eq!(src.key(base + 5).unwrap().kid(), newest.kid());
    assert_eq!(status.snapshot().stale_uses, 1);
    // Past the stale limit: fail closed.
    tokio::time::sleep(Duration::from_millis(900)).await;
    let e = src.key(base + 9).unwrap_err();
    assert!(
        e.reason.contains("kms") && e.reason.contains("500") && !e.pending,
        "{e}"
    );
    assert_eq!(status.snapshot().state, ProviderState::Error);
    assert!(status.snapshot().last_error.unwrap().contains("500"));
    // Recovery.
    fail.store(0, Ordering::Relaxed);
    for _ in 0..200 {
        if status.snapshot().state == ProviderState::Ok {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(status.snapshot().state, ProviderState::Ok);
}

/// A provider that never answered: no key at all (never clear media).
#[tokio::test]
async fn a_provider_that_never_answered_gives_no_key() {
    let kms = FakeKms::start(false, |_| Response::status(403)).await;
    let (src, status) = source(&kms, 0, Duration::from_secs(600), vec![DrmSystem::Widevine]);
    for _ in 0..100 {
        if status.snapshot().failures > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let e = src.key(0).unwrap_err();
    assert!(e.reason.contains("refused") && !e.pending, "{e}");
}

/// The source stops its task when the last user is gone.
#[tokio::test]
async fn the_fetch_task_ends_with_the_source() {
    let n = Arc::new(AtomicU64::new(0));
    let n2 = Arc::clone(&n);
    let kms = FakeKms::start(false, move |r| {
        n2.fetch_add(1, Ordering::Relaxed);
        Response::ok(fake_cpix_answer(&r.body, 0))
    })
    .await;
    let (src, _) = source(&kms, 1, Duration::from_secs(60), vec![]);
    let _ = wait_key(&src, 10).await;
    drop(src);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let before = n.load(Ordering::Relaxed);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(n.load(Ordering::Relaxed), before);
    let _ = uuid(&[0; 16]);
}

/// The whole path from the configuration: a `cpix` provider with the BuyDRM preset (its URL
/// replaced by the fake key server), secrets from the config, the CA of the fake server;
/// an encryptor per output with a shared source; the provider status; the test action.
#[tokio::test]
async fn a_configured_buydrm_provider_feeds_encryptors_and_reports_status() {
    let kms = FakeKms::start(true, |r| Response::ok(fake_cpix_answer(&r.body, 0))).await;
    let config: gammity_config::model::Config = serde_json::from_value(serde_json::json!({
        "version": 1,
        "drm": { "providers": [{
            "id": "buydrm", "type": "cpix", "preset": "buydrm",
            "url": format!("{}/api/v4/getKeysNoEncryption", kms.base),
            "token": "jwt-from-keyos",
            "tls": { "ca": kms.ca, "cert": kms.client.0, "key": kms.client.1 },
            "timeout_s": 2
        }, {
            "id": "broken", "type": "cpix", "url": "https://localhost:1/",
            "token": "${env:GAMMITY_TEST_UNSET_TOKEN}"
        }] }
    }))
    .unwrap();
    let reg = crate::drm::DrmRegistry::default();
    reg.configure(&config);
    let drm = gammity_config::model::OutputDrm {
        provider: "buydrm".into(),
        scheme: gammity_config::model::DrmScheme::Cbcs,
        systems: vec![
            gammity_config::model::DrmSystem::Fairplay,
            gammity_config::model::DrmSystem::Widevine,
        ],
        rotate_s: 0,
    };
    let a = reg.encryptor(&drm, "tv1", "hls").unwrap();
    let b = reg.encryptor(&drm, "tv1", "dash").unwrap();
    // Wait for the key, then both outputs get the same key for period 0.
    let mut ready = false;
    for _ in 0..200 {
        if a.prepare(0).is_ok() {
            ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(ready, "no key from the fake BuyDRM server");
    b.prepare(0).unwrap();
    assert_eq!(a.kid(0), b.kid(0));
    // A cenc output of the same stream gets other key ids (and so other keys).
    let mut cenc = drm.clone();
    cenc.scheme = gammity_config::model::DrmScheme::Cenc;
    cenc.systems = vec![gammity_config::model::DrmSystem::Widevine];
    let c = reg.encryptor(&cenc, "tv1", "dash-cenc").unwrap();
    let mut ready = false;
    for _ in 0..200 {
        if c.prepare(0).is_ok() {
            ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(ready);
    assert_ne!(c.kid(0), a.kid(0));
    assert_eq!(
        c.kid(0),
        Some(crate::drm::source::derive_kid(
            "buydrm",
            "tv1",
            Scheme::Cenc,
            0,
            0
        ))
    );
    assert_eq!(
        a.kid(0),
        Some(crate::drm::source::derive_kid(
            "buydrm",
            "tv1",
            Scheme::Cbcs,
            0,
            0
        ))
    );
    assert!(
        a.key_uri(DrmSystem::FairPlay, 0)
            .unwrap()
            .starts_with("skd://fake/")
    );
    let content_requests = kms
        .seen()
        .iter()
        .filter(|r| String::from_utf8_lossy(&r.body).contains("contentId=\"tv1\""))
        .count();
    assert_eq!(content_requests, 2, "one request per source (cbcs, cenc)");
    assert!(kms.seen()[0].target.ends_with("?auth-token=jwt-from-keyos"));

    let list = reg.providers();
    assert_eq!(list[0].id, "buydrm");
    assert_eq!(list[0].status.state, ProviderState::Ok);
    assert_eq!(list[0].sources, 2);
    assert!(
        list[1]
            .config_error
            .as_deref()
            .unwrap()
            .contains("GAMMITY_TEST_UNSET_TOKEN")
    );
    // Outputs of a provider that cannot be set up are not built.
    let mut broken = drm.clone();
    broken.provider = "broken".into();
    assert!(reg.encryptor(&broken, "tv1", "hls").is_err());

    let t = reg.test("buydrm", &[]).await.unwrap();
    assert!(t.ok, "{t:?}");
    assert_eq!(
        t.systems,
        vec!["widevine".to_owned(), "playready".to_owned()]
    );
    let t = reg
        .test("buydrm", &[gammity_config::model::DrmSystem::Fairplay])
        .await
        .unwrap();
    assert!(t.ok && t.systems == vec!["fairplay".to_owned()], "{t:?}");
    assert!(reg.test("nope", &[]).await.is_err());
    // Nothing in the status or the test result carries the token or a key.
    let shown = format!("{:?} {:?}", reg.providers(), t);
    assert!(!shown.contains("jwt-from-keyos"), "{shown}");
    // The whole Debug chain (registry, provider spec, remote provider, fetcher, encryptor,
    // source) shows neither the token nor a key.
    let whole = format!("{reg:?} {a:?} {c:?}");
    assert!(whole.contains("CpixFetcher"), "{whole}");
    assert!(
        !whole.contains("jwt-from-keyos") && !whole.contains("auth-token"),
        "{whole}"
    );

    // A renewed CA (or client certificate) is a new provider: its outputs restart.
    let generation = reg.generation("buydrm");
    reg.configure(&config);
    assert_eq!(reg.generation("buydrm"), generation, "unchanged files");
    let mut pem = std::fs::read(&kms.ca).unwrap();
    pem.extend_from_slice(b"\n");
    std::fs::write(&kms.ca, pem).unwrap();
    reg.configure(&config);
    assert_eq!(reg.generation("buydrm"), generation + 1, "renewed CA file");
}

/// Key URIs from a key server end up inside a quoted `EXT-X-KEY` attribute: a URI with a
/// line break (or a quote, or too long) could inject playlist lines, so the whole answer is
/// refused; a FairPlay URI must be `skd://`.
#[test]
fn key_uris_that_could_break_a_playlist_are_refused() {
    let doc_with = |system: &str, uri: &str| {
        let xml = format!(
            r#"<CPIX xmlns="urn:dashif:org:cpix" xmlns:pskc="urn:ietf:params:xml:ns:keyprov:pskc">
<ContentKeyList><ContentKey kid="{KID1}"><Data><pskc:Secret><pskc:PlainValue>{}</pskc:PlainValue></pskc:Secret></Data></ContentKey></ContentKeyList>
<DRMSystemList><DRMSystem kid="{KID1}" systemId="{system}"><PSSH>{}</PSSH><URIExtXKey>{}</URIExtXKey></DRMSystem></DRMSystemList></CPIX>"#,
            base64(&[1; 16]),
            base64(&pssh_box(&parse_hex16(system).unwrap(), &[], b"x")),
            base64(uri.as_bytes())
        );
        parse_document(xml.as_bytes()).unwrap()
    };
    let fp = "94ce86fb-07ff-4f43-adb8-93d2fa968ca2";
    let wv = "edef8ba9-79d6-4ace-a3c8-27dcd51d21ed";
    let fairplay = req(&[(0, KID1)], false, vec![DrmSystem::FairPlay]);
    let widevine = req(&[(0, KID1)], false, vec![DrmSystem::Widevine]);
    assert!(period_keys(&fairplay, &doc_with(fp, "skd://fps.example/k1")).is_ok());
    for bad in [
        "skd://fps.example/k1\r\n#EXT-X-ENDLIST",
        "skd://fps.example/k1\n#EXTINF:1,\nevil.m4s",
        "skd://a\",URI=\"https://evil",
        "https://fps.example/k1",
        &format!("skd://{}", "a".repeat(1100)),
    ] {
        let e = period_keys(&fairplay, &doc_with(fp, bad)).unwrap_err();
        assert!(e.contains("FairPlay key URI"), "{bad:?}: {e}");
    }
    assert!(period_keys(&widevine, &doc_with(wv, "https://wv.example/licence")).is_ok());
    let e = period_keys(
        &widevine,
        &doc_with(wv, "https://wv.example/\r\n#EXT-X-ENDLIST"),
    )
    .unwrap_err();
    assert!(e.contains("widevine key URI"), "{e}");
}

/// The Widevine key API, faked on loopback over HTTPS: it checks the request signature
/// (SHA-1, AES-CBC with the signing key) and answers one SD key per crypto period of the
/// requested range; `mode` switches to `SIGNATURE_FAILED` or HTTP 503.
mod widevine_fake {
    use super::*;
    use crate::drm::widevine::{Signer, WidevineFetcher};
    use cbc::cipher::block_padding::Pkcs7;
    use cbc::cipher::{BlockModeDecrypt, KeyIvInit};
    use serde_json::{Value, json};

    const KEY: &str = "1ae8ccd0e7985cc0b6203a55855a1034afc252980e970ca90e5202689f947ab9";
    const IV: &str = "d58ce954203b7c9a9a9d467f59839249";

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    fn answer(body: &[u8], mode: u16) -> Response {
        use gammity_segment::cmaf::encrypt::base64_decode;
        if mode == 503 {
            return Response::status(503);
        }
        let outer: Value = serde_json::from_slice(body).unwrap();
        let inner = base64_decode(outer["request"].as_str().unwrap()).unwrap();
        let sig = base64_decode(outer["signature"].as_str().unwrap()).unwrap();
        let mut buf = sig;
        let plain = cbc::Decryptor::<aes::Aes256>::new_from_slices(&unhex(KEY), &unhex(IV))
            .unwrap()
            .decrypt_padded::<Pkcs7>(&mut buf)
            .unwrap()
            .to_vec();
        let digest = ring::digest::digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY, &inner);
        let status = if mode == 1 || plain != digest.as_ref() || outer["signer"] != "studio" {
            "SIGNATURE_FAILED"
        } else {
            "OK"
        };
        let req: Value = serde_json::from_slice(&inner).unwrap();
        let first = req["first_crypto_period_index"].as_u64();
        let count = req["crypto_period_count"].as_u64().unwrap_or(1);
        let tracks: Vec<Value> = (0..count)
            .map(|i| {
                let index = first.map(|f| f + i);
                let n = index.unwrap_or(0) as u8;
                let mut t = json!({
                    "type": "SD",
                    "key_id": base64(&[n; 16]),
                    "key": base64(&[n.wrapping_add(0x40); 16]),
                    "pssh": [{ "drm_type": "WIDEVINE", "data": base64(&[0x08, n]) }]
                });
                if let Some(index) = index {
                    t["crypto_period_index"] = json!(index);
                }
                t
            })
            .collect();
        let inner_answer = json!({ "status": status, "tracks": tracks }).to_string();
        Response::ok(json!({ "response": base64(inner_answer.as_bytes()) }).to_string())
    }

    async fn setup(mode: Arc<AtomicU16>) -> (FakeKms, WidevineFetcher) {
        let kms = FakeKms::start(false, move |r| {
            answer(&r.body, mode.load(Ordering::Relaxed))
        })
        .await;
        let f = WidevineFetcher::new(
            &format!("{}/cenc/getcontentkey/studio", kms.base),
            Signer::new("studio", KEY, IV).unwrap(),
            "SD",
            "",
            client(&kms, Duration::from_secs(2), 1, false),
        )
        .unwrap();
        (kms, f)
    }

    fn wreq(periods: &[u64], rotating: bool) -> KeyRequest {
        KeyRequest {
            content_id: "tv1".into(),
            periods: periods.iter().map(|p| (*p, [0; 16])).collect(),
            rotating,
            scheme: Scheme::Cenc,
            systems: vec![DrmSystem::Widevine],
        }
    }

    /// Periods with a gap: the whole range is asked for (Widevine numbers crypto periods
    /// contiguously) and only the requested ones are kept.
    #[tokio::test]
    async fn a_rotation_range_is_requested_and_filtered() {
        let (kms, f) = setup(Arc::new(AtomicU16::new(0))).await;
        let keys = f.fetch(&wreq(&[7, 9], true)).await.unwrap();
        let periods: Vec<u64> = keys.iter().map(|(p, _)| *p).collect();
        assert_eq!(periods, vec![7, 9]);
        assert_eq!(keys[1].1.kid(), &[9; 16]);
        assert_eq!(keys[1].1.key(), &[0x49; 16]);
        let seen = kms.seen();
        let outer: Value = serde_json::from_slice(&seen[0].body).unwrap();
        let inner: Value = serde_json::from_slice(
            &gammity_segment::cmaf::encrypt::base64_decode(outer["request"].as_str().unwrap())
                .unwrap(),
        )
        .unwrap();
        assert_eq!(inner["first_crypto_period_index"], 7);
        assert_eq!(inner["crypto_period_count"], 3);
        assert_eq!(seen[0].target, "/cenc/getcontentkey/studio");
        assert!(seen[0].headers["content-type"].starts_with("application/json"));
        // Without rotation: one key, period 0.
        let keys = f.fetch(&wreq(&[0], false)).await.unwrap();
        assert_eq!(keys[0].0, 0);
    }

    #[tokio::test]
    async fn signature_failures_and_server_errors_are_errors() {
        let mode = Arc::new(AtomicU16::new(1));
        let (kms, f) = setup(Arc::clone(&mode)).await;
        let e = f.fetch(&wreq(&[0], false)).await.unwrap_err();
        assert!(
            e.message.contains("SIGNATURE_FAILED") && !e.retryable,
            "{e:?}"
        );
        mode.store(503, Ordering::Relaxed);
        let before = kms.seen().len();
        let e = f.fetch(&wreq(&[0], false)).await.unwrap_err();
        assert!(e.retryable && e.message.contains("503"), "{e:?}");
        assert_eq!(kms.seen().len(), before + 2, "one retry");
    }

    /// Through a source: keys ahead, the stale limit, fail closed.
    #[tokio::test]
    async fn a_failing_widevine_api_goes_stale_then_fails_closed() {
        let mode = Arc::new(AtomicU16::new(0));
        let (_kms, f) = setup(Arc::clone(&mode)).await;
        let status = Arc::new(ProviderStatus::default());
        let src = ProviderSource::new(
            SourceConfig {
                provider: "wv".into(),
                content_id: "tv1".into(),
                rotate_s: 1000,
                scheme: Scheme::Cenc,
                systems: vec![DrmSystem::Widevine],
                max_stale: Duration::from_millis(500),
                ahead: 2,
                max_backoff: Duration::from_millis(100),
            },
            Arc::new(f),
            Arc::clone(&status),
        );
        src.start().unwrap();
        let base = crate::drm::source::wall_period(1000);
        for _ in 0..200 {
            if status.snapshot().keys >= 3 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let k = src.key(base).unwrap();
        assert_eq!(
            k.kid(),
            &[base as u8; 16],
            "Widevine's key id for the period"
        );
        mode.store(503, Ordering::Relaxed);
        let newest = src.key(base + 2).unwrap();
        assert_eq!(
            src.key(base + 4).unwrap().kid(),
            newest.kid(),
            "stale stand-in"
        );
        tokio::time::sleep(Duration::from_millis(800)).await;
        let e = src.key(base + 8).unwrap_err();
        assert!(!e.pending && e.reason.contains("503"), "{e}");
    }
}

/// Before the provider's first answer, with no failure yet, a missing key is "pending" (the
/// output is starting), not a failure.
#[tokio::test]
async fn before_the_first_answer_a_missing_key_is_pending() {
    let kms = FakeKms::start(false, |r| {
        let mut resp = Response::ok(fake_cpix_answer(&r.body, 0));
        resp.delay = Duration::from_millis(1500);
        resp
    })
    .await;
    let (src, _) = source(&kms, 0, Duration::from_secs(60), vec![DrmSystem::Widevine]);
    let e = src.key(0).unwrap_err();
    assert!(e.pending, "{e}");
    assert!(e.reason.contains("waiting"), "{e}");
}
