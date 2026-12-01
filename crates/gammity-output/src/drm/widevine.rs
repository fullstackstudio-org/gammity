//! The Widevine Common Encryption key API: a JSON request, signed with the provider's AES
//! signing key (`signature = AES-CBC(SHA-1(request), key, iv)` with PKCS#7 padding, as the
//! API and Shaka Packager define it), answered with the content keys, their key ids and the
//! Widevine `pssh` data. Widevine makes the key ids itself; with rotation the request names
//! the crypto periods (`first_crypto_period_index`, `crypto_period_count`).
//!
//! The packager encrypts every track of an output with one key, so one track type is asked
//! for (`track_type`, default `SD`).

use aes::{Aes128, Aes256};
use cbc::cipher::block_padding::Pkcs7;
use cbc::cipher::{BlockModeEncrypt, KeyIvInit};
use gammity_segment::cmaf::boxes::pssh_box;
use gammity_segment::cmaf::encrypt::{
    ContentKey, DrmSystem, PeriodKey, Scheme, WIDEVINE_SYSTEM_ID, base64, base64_decode,
};
use reqwest::Url;
use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderValue};
use serde_json::{Value, json};
use zeroize::Zeroizing;

use super::http::{FetchError, KeyClient};
use super::source::{KeyFetcher, KeyRequest};

/// The signing key of requests: AES-128 or AES-256, with its IV. Zeroised when dropped.
pub struct Signer {
    name: String,
    key: Zeroizing<Vec<u8>>,
    iv: Zeroizing<[u8; 16]>,
}

impl std::fmt::Debug for Signer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Signer")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

fn hex_bytes(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok())
        .collect()
}

impl Signer {
    /// A signer from hex key (32 or 64 digits) and IV (32 digits).
    ///
    /// # Errors
    ///
    /// The key or IV has the wrong length or is not hex (the message holds no key).
    pub fn new(name: &str, key_hex: &str, iv_hex: &str) -> Result<Self, String> {
        let key = Zeroizing::new(
            hex_bytes(key_hex.trim())
                .filter(|k| k.len() == 16 || k.len() == 32)
                .ok_or("signing_key must be 32 or 64 hex digits")?,
        );
        let iv = hex_bytes(iv_hex.trim())
            .and_then(|v| <[u8; 16]>::try_from(v.as_slice()).ok())
            .ok_or("signing_iv must be 32 hex digits")?;
        Ok(Self {
            name: name.to_owned(),
            key,
            iv: Zeroizing::new(iv),
        })
    }

    /// The signature of `message`: AES-CBC with PKCS#7 padding of its SHA-1 digest.
    #[must_use]
    pub fn sign(&self, message: &[u8]) -> Vec<u8> {
        let digest = ring::digest::digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY, message);
        let d = digest.as_ref();
        let mut buf = vec![0u8; 32];
        buf[..d.len()].copy_from_slice(d);
        let out = if self.key.len() == 32 {
            cbc::Encryptor::<Aes256>::new_from_slices(&self.key, &*self.iv)
                .ok()
                .and_then(|c| {
                    c.encrypt_padded::<Pkcs7>(&mut buf, d.len())
                        .ok()
                        .map(<[u8]>::to_vec)
                })
        } else {
            cbc::Encryptor::<Aes128>::new_from_slices(&self.key, &*self.iv)
                .ok()
                .and_then(|c| {
                    c.encrypt_padded::<Pkcs7>(&mut buf, d.len())
                        .ok()
                        .map(<[u8]>::to_vec)
                })
        };
        out.unwrap_or_default()
    }
}

/// The inner request JSON for `req` (also used by the tests to check the signature).
#[must_use]
pub fn request_json(req: &KeyRequest, track_type: &str, policy: &str) -> String {
    let mut r = json!({
        "content_id": base64(req.content_id.as_bytes()),
        "tracks": [{ "type": track_type }],
        "drm_types": ["WIDEVINE"],
        "policy": policy,
        "protection_scheme": match req.scheme { Scheme::Cenc => "CENC", Scheme::Cbcs => "CBCS" },
    });
    if req.rotating
        && let (Some(first), Some(last)) = (req.periods.first(), req.periods.last())
    {
        r["first_crypto_period_index"] = json!(first.0);
        r["crypto_period_count"] = json!(last.0 - first.0 + 1);
    }
    r.to_string()
}

/// The signed request body.
#[must_use]
pub fn request_body(signer: &Signer, inner: &str) -> String {
    json!({
        "request": base64(inner.as_bytes()),
        "signature": base64(&signer.sign(inner.as_bytes())),
        "signer": signer.name,
    })
    .to_string()
}

fn b64_field(v: &Value, name: &str) -> Result<Vec<u8>, String> {
    v.get(name)
        .and_then(Value::as_str)
        .and_then(base64_decode)
        .ok_or_else(|| format!("the answer has no valid {name}"))
}

/// The period keys of `req` from the outer answer JSON.
///
/// # Errors
///
/// The answer is not the key API's, its status is not `OK`, or a key is missing.
pub fn parse_answer(
    req: &KeyRequest,
    track_type: &str,
    body: &[u8],
) -> Result<Vec<(u64, PeriodKey)>, String> {
    let outer: Value =
        serde_json::from_slice(body).map_err(|_| "the answer is not JSON".to_owned())?;
    let inner = Zeroizing::new(b64_field(&outer, "response")?);
    let inner: Value =
        serde_json::from_slice(&inner).map_err(|_| "the response field is not JSON".to_owned())?;
    let status = inner.get("status").and_then(Value::as_str).unwrap_or("");
    if status != "OK" {
        return Err(format!("the key API answered status {status:?}"));
    }
    let tracks = inner
        .get("tracks")
        .and_then(Value::as_array)
        .ok_or("the answer has no tracks")?;
    let mut out = Vec::new();
    for (period, _) in &req.periods {
        let t = tracks
            .iter()
            .find(|t| {
                t.get("type").and_then(Value::as_str) == Some(track_type)
                    && (!req.rotating
                        || t.get("crypto_period_index").and_then(Value::as_u64) == Some(*period))
            })
            .ok_or_else(|| format!("the answer has no {track_type} key for key period {period}"))?;
        let kid = <[u8; 16]>::try_from(b64_field(t, "key_id")?.as_slice())
            .map_err(|_| "a key_id is not 16 bytes".to_owned())?;
        let key = Zeroizing::new(b64_field(t, "key")?);
        let key =
            <[u8; 16]>::try_from(key.as_slice()).map_err(|_| "a key is not 16 bytes".to_owned())?;
        let data = t
            .get("pssh")
            .and_then(Value::as_array)
            .and_then(|list| {
                list.iter().find(|p| {
                    p.get("drm_type")
                        .and_then(Value::as_str)
                        .is_none_or(|d| d == "WIDEVINE")
                })
            })
            .map(|p| b64_field(p, "data"))
            .transpose()?
            .ok_or("the answer has no Widevine pssh data")?;
        let pssh = vec![(
            DrmSystem::Widevine,
            pssh_box(&WIDEVINE_SYSTEM_ID, &[], &data),
        )];
        out.push((
            *period,
            PeriodKey::new(ContentKey::new(kid, key), pssh, Vec::new(), None),
        ));
    }
    Ok(out)
}

/// The Widevine key API.
pub struct WidevineFetcher {
    url: Url,
    signer: Signer,
    track_type: String,
    policy: String,
    client: KeyClient,
}

impl WidevineFetcher {
    /// A fetcher.
    ///
    /// # Errors
    ///
    /// The URL is not `https://`.
    pub fn new(
        url: &str,
        signer: Signer,
        track_type: &str,
        policy: &str,
        client: KeyClient,
    ) -> Result<Self, String> {
        let url = Url::parse(url).map_err(|_| "url: not a valid address".to_owned())?;
        if url.scheme() != "https" {
            return Err("url: must be https://".into());
        }
        Ok(Self {
            url,
            signer,
            track_type: track_type.to_owned(),
            policy: policy.to_owned(),
            client,
        })
    }
}

impl std::fmt::Debug for WidevineFetcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WidevineFetcher")
            .field("url", &super::http::shown(&self.url))
            .field("signer", &self.signer)
            .field("track_type", &self.track_type)
            .finish_non_exhaustive()
    }
}

#[async_trait::async_trait]
impl KeyFetcher for WidevineFetcher {
    async fn fetch(&self, req: &KeyRequest) -> Result<Vec<(u64, PeriodKey)>, FetchError> {
        // Widevine numbers crypto periods contiguously: ask for the whole range.
        let mut full = req.clone();
        if let (Some(first), Some(last)) = (req.periods.first(), req.periods.last()) {
            full.periods = (first.0..=last.0).map(|p| (p, [0; 16])).collect();
        }
        let inner = request_json(&full, &self.track_type, &self.policy);
        let body = request_body(&self.signer, &inner).into_bytes();
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        let answer = self.client.post(&self.url, &headers, body).await?;
        let keys =
            parse_answer(&full, &self.track_type, &answer.body).map_err(FetchError::fatal)?;
        Ok(keys
            .into_iter()
            .filter(|(p, _)| req.periods.iter().any(|(q, _)| q == p))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(rotating: bool, periods: &[u64]) -> KeyRequest {
        KeyRequest {
            content_id: "tv1".into(),
            periods: periods.iter().map(|p| (*p, [0; 16])).collect(),
            rotating,
            scheme: Scheme::Cenc,
            systems: vec![DrmSystem::Widevine],
        }
    }

    /// The signature is AES-CBC (PKCS#7) of the SHA-1 digest: decrypting it with the same
    /// key and IV gives the digest back (checked with an independent CBC decryptor).
    #[test]
    fn the_signature_is_the_encrypted_sha1_digest() {
        use cbc::cipher::BlockModeDecrypt;
        let s = Signer::new(
            "widevine_test",
            "1ae8ccd0e7985cc0b6203a55855a1034afc252980e970ca90e5202689f947ab9",
            "d58ce954203b7c9a9a9d467f59839249",
        )
        .unwrap();
        let msg = request_json(&req(false, &[0]), "SD", "");
        let sig = s.sign(msg.as_bytes());
        assert_eq!(sig.len(), 32, "20-byte digest padded to two blocks");
        let key =
            hex_bytes("1ae8ccd0e7985cc0b6203a55855a1034afc252980e970ca90e5202689f947ab9").unwrap();
        let iv = hex_bytes("d58ce954203b7c9a9a9d467f59839249").unwrap();
        let mut buf = sig;
        let plain = cbc::Decryptor::<Aes256>::new_from_slices(&key, &iv)
            .unwrap()
            .decrypt_padded::<Pkcs7>(&mut buf)
            .unwrap()
            .to_vec();
        let digest = ring::digest::digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY, msg.as_bytes());
        assert_eq!(plain, digest.as_ref());
        assert!(!format!("{s:?}").contains("1ae8"));
        assert!(Signer::new("x", "00", "00").is_err());
    }

    #[test]
    fn requests_name_crypto_periods_when_rotating() {
        let v: Value =
            serde_json::from_str(&request_json(&req(true, &[7, 8, 9]), "HD", "p")).unwrap();
        assert_eq!(v["first_crypto_period_index"], 7);
        assert_eq!(v["crypto_period_count"], 3);
        assert_eq!(v["tracks"][0]["type"], "HD");
        assert_eq!(v["content_id"], base64(b"tv1"));
        let v: Value = serde_json::from_str(&request_json(&req(false, &[0]), "SD", "")).unwrap();
        assert!(v.get("crypto_period_count").is_none());
    }

    #[test]
    fn answers_give_keys_and_pssh() {
        let inner = json!({ "status": "OK", "tracks": [
            { "type": "SD", "key_id": base64(&[1; 16]), "key": base64(&[2; 16]),
              "crypto_period_index": 7, "pssh": [{ "drm_type": "WIDEVINE", "data": base64(b"\x08\x01") }] },
            { "type": "SD", "key_id": base64(&[3; 16]), "key": base64(&[4; 16]),
              "crypto_period_index": 8, "pssh": [{ "drm_type": "WIDEVINE", "data": base64(b"\x08\x02") }] }
        ]});
        let outer = json!({ "response": base64(inner.to_string().as_bytes()) }).to_string();
        let keys = parse_answer(&req(true, &[7, 8]), "SD", outer.as_bytes()).unwrap();
        assert_eq!(keys.len(), 2);
        assert_eq!(keys[1].0, 8);
        assert_eq!(keys[1].1.kid(), &[3; 16]);
        assert_eq!(
            keys[1].1.pssh_box(DrmSystem::Widevine).unwrap(),
            pssh_box(&WIDEVINE_SYSTEM_ID, &[], b"\x08\x02").as_slice()
        );
        assert!(parse_answer(&req(true, &[9]), "SD", outer.as_bytes()).is_err());
        let bad = json!({ "response": base64(br#"{"status":"SIGNATURE_FAILED"}"#) }).to_string();
        let e = parse_answer(&req(false, &[0]), "SD", bad.as_bytes()).unwrap_err();
        assert!(e.contains("SIGNATURE_FAILED"), "{e}");
    }
}
