//! DRM of the HLS (fMP4) and DASH outputs (AD-67): the key providers of the configuration,
//! turned into an [`Encryptor`] per output, and the ClearKey test endpoint.
//!
//! The process sets the providers and the ClearKey policy from the configuration with
//! [`DrmRegistry::set`] before outputs are built; an output that names a provider gets an
//! [`Encryptor`] with that provider's keys when its factory is built (a changed key takes
//! effect when the output restarts).
//!
//! The ClearKey endpoint (`settings.clearkey_licence`) answers, after the output's own access
//! check and only to clients in its allow list (loopback by default):
//!
//! - `POST {path}/clearkey`: a W3C ClearKey licence request (`{"kids": [...]}`, key ids in
//!   base64url) with a JSON Web Key set of the requested keys this output uses,
//! - `GET {path}/drm/{kid}.key` (HLS): the 16 key bytes, the `identity` key format of an
//!   `EXT-X-KEY`.
//!
//! Key bytes never reach a log, a metric or the status.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, PoisonError, RwLock};

use gammity_config::model::{Cidr, DrmScheme, DrmSystem as CfgSystem, OutputDrm};
use gammity_segment::cmaf::encrypt::{
    CencConfig, ContentKey, DrmSystem, Encryptor, PsshData, Scheme, base64_decode, base64url,
    parse_hex16,
};

/// Path element of the ClearKey licence endpoint below an output's base path.
pub const CLEARKEY_LICENCE: &str = "clearkey";
/// Path element of the HLS `identity` keys below an output's base path.
pub const CLEARKEY_DIR: &str = "drm";
/// Largest licence request body accepted.
pub const MAX_LICENCE_REQUEST: usize = 8 * 1024;

/// The keys of one provider, resolved from the configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderKeys {
    /// The content keys, in order.
    pub keys: Vec<ContentKey>,
    /// `pssh` data of the systems that need it.
    pub pssh: Vec<PsshData>,
}

impl ProviderKeys {
    /// The keys of a `static` provider: key ids and keys from hex (keys may be `${env:...}`
    /// references), `pssh` data from base64.
    ///
    /// # Errors
    ///
    /// A key id or key that is not 32 hex digits, an unset environment variable, or `pssh`
    /// data that is not base64. The message never contains key material.
    pub fn from_static(p: &gammity_config::model::StaticDrmProvider) -> Result<Self, String> {
        let mut keys = Vec::with_capacity(p.keys.len());
        for (i, k) in p.keys.iter().enumerate() {
            let kid = parse_hex16(&k.key_id)
                .ok_or_else(|| format!("keys[{i}].key_id is not 32 hex digits"))?;
            let raw = k.key.resolve().map_err(|e| format!("keys[{i}].key: {e}"))?;
            let key =
                parse_hex16(&raw).ok_or_else(|| format!("keys[{i}].key is not 32 hex digits"))?;
            keys.push(ContentKey::new(kid, key));
        }
        let mut pssh = Vec::new();
        for (system, data) in [
            (DrmSystem::Widevine, &p.pssh.widevine),
            (DrmSystem::PlayReady, &p.pssh.playready),
        ] {
            if let Some(text) = data {
                let data = base64_decode(text)
                    .ok_or_else(|| format!("pssh.{} is not base64", system.as_str()))?;
                pssh.push(PsshData { system, data });
            }
        }
        Ok(Self { keys, pssh })
    }
}

#[derive(Debug, Default)]
struct State {
    providers: HashMap<String, Result<ProviderKeys, String>>,
    /// Per provider id: counts the changes of its resolved keys ([`DrmRegistry::generation`]).
    generations: HashMap<String, u64>,
    /// `Some` while the ClearKey endpoint is on: the networks that get keys (empty:
    /// loopback only).
    clearkey: Option<Vec<Cidr>>,
}

/// The key providers and the ClearKey policy of the process. Cheap to clone; clones share
/// state.
#[derive(Debug, Clone, Default)]
pub struct DrmRegistry {
    state: Arc<RwLock<State>>,
}

impl DrmRegistry {
    /// Replaces the providers (a provider whose keys could not be resolved keeps the
    /// reason, for the outputs that name it) and the ClearKey policy (`None`: off).
    pub fn set(
        &self,
        providers: Vec<(String, Result<ProviderKeys, String>)>,
        clearkey: Option<Vec<Cidr>>,
    ) {
        let mut s = self.state.write().unwrap_or_else(PoisonError::into_inner);
        let providers: HashMap<String, Result<ProviderKeys, String>> =
            providers.into_iter().collect();
        for (id, keys) in &providers {
            if s.providers.get(id) != Some(keys) {
                *s.generations.entry(id.clone()).or_insert(0) += 1;
            }
        }
        s.providers = providers;
        s.clearkey = clearkey;
    }

    /// How often the resolved keys of `provider` changed (0 when it never existed): part of
    /// the fingerprint of an output that names it, so a new key (also one that comes from a
    /// changed environment variable) restarts the output.
    #[must_use]
    pub fn generation(&self, provider: &str) -> u64 {
        let s = self.state.read().unwrap_or_else(PoisonError::into_inner);
        s.generations.get(provider).copied().unwrap_or(0)
    }

    /// Sets the providers and the ClearKey policy from `config`.
    pub fn configure(&self, config: &gammity_config::model::Config) {
        let providers = config
            .drm
            .providers
            .iter()
            .map(|p| {
                let keys = match p {
                    gammity_config::model::DrmProvider::Static(s) => ProviderKeys::from_static(s),
                };
                (p.id().to_owned(), keys)
            })
            .collect();
        self.set(
            providers,
            config
                .settings
                .clearkey_licence
                .as_ref()
                .map(|c| c.allow.clone()),
        );
    }

    /// The encryptor of an output with `drm`.
    ///
    /// # Errors
    ///
    /// The provider is unknown or unusable, a system needs `pssh` data the provider does not
    /// have, or FairPlay is asked for.
    pub fn encryptor(&self, cfg: &OutputDrm) -> Result<Arc<Encryptor>, String> {
        let s = self.state.read().unwrap_or_else(PoisonError::into_inner);
        let keys = match s.providers.get(&cfg.provider) {
            None => return Err(format!("unknown DRM key provider {:?}", cfg.provider)),
            Some(Err(e)) => return Err(format!("DRM key provider {:?}: {e}", cfg.provider)),
            Some(Ok(k)) => k,
        };
        let mut systems = Vec::with_capacity(cfg.systems.len());
        for system in &cfg.systems {
            let system = match system {
                CfgSystem::Clearkey => DrmSystem::ClearKey,
                CfgSystem::Widevine => DrmSystem::Widevine,
                CfgSystem::Playready => DrmSystem::PlayReady,
                CfgSystem::Fairplay => {
                    return Err("fairplay needs a key provider that returns key URIs".into());
                }
            };
            if system != DrmSystem::ClearKey && !keys.pssh.iter().any(|d| d.system == system) {
                return Err(format!(
                    "the DRM key provider {:?} has no {} pssh data",
                    cfg.provider,
                    system.as_str()
                ));
            }
            if !systems.contains(&system) {
                systems.push(system);
            }
        }
        let scheme = match cfg.scheme {
            DrmScheme::Cenc => Scheme::Cenc,
            DrmScheme::Cbcs => Scheme::Cbcs,
        };
        Encryptor::new(CencConfig {
            scheme,
            keys: keys.keys.clone(),
            rotate_s: cfg.rotate_s,
            systems,
            pssh_data: keys.pssh.clone(),
        })
        .map(Arc::new)
        .map_err(|e| format!("DRM key provider {:?}: {e}", cfg.provider))
    }

    /// Whether a client at `ip` gets keys from the ClearKey endpoint: it is on and the
    /// address is in its allow list (loopback when the list is empty).
    #[must_use]
    pub fn clearkey_allows(&self, ip: Option<IpAddr>) -> bool {
        let s = self.state.read().unwrap_or_else(PoisonError::into_inner);
        let (Some(allow), Some(ip)) = (&s.clearkey, ip) else {
            return false;
        };
        let ip = match ip {
            IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
            v4 => v4,
        };
        if allow.is_empty() {
            ip.is_loopback()
        } else {
            allow.iter().any(|n| n.contains(ip))
        }
    }
}

/// What the ClearKey endpoint answers. `Debug` never shows a key.
#[derive(Clone, PartialEq, Eq)]
pub enum ClearKeyReply {
    /// A licence: the JSON Web Key set (never logged).
    Licence(String),
    /// The 16 bytes of one key (HLS `identity`; never logged).
    Key([u8; 16]),
    /// The endpoint is off, or the client is not allowed.
    Refused,
    /// The output does not encrypt, or none of the requested keys is one of its keys.
    NotFound,
    /// The request is not a ClearKey licence request; the reason.
    BadRequest(&'static str),
}

impl std::fmt::Debug for ClearKeyReply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Licence(_) => f.write_str("Licence(..)"),
            Self::Key(_) => f.write_str("Key(..)"),
            Self::Refused => f.write_str("Refused"),
            Self::NotFound => f.write_str("NotFound"),
            Self::BadRequest(r) => write!(f, "BadRequest({r:?})"),
        }
    }
}

/// Answers a ClearKey licence request (`body`, JSON) of a client at `ip` for the keys of
/// `enc`.
#[must_use]
pub fn licence(
    registry: &DrmRegistry,
    enc: Option<&Encryptor>,
    ip: Option<IpAddr>,
    body: &[u8],
) -> ClearKeyReply {
    // Only an output that signals ClearKey hands out keys: the keys of a Widevine or PlayReady
    // output belong to that DRM service, never to this endpoint.
    let Some(enc) = enc.filter(|e| e.systems().contains(&DrmSystem::ClearKey)) else {
        return ClearKeyReply::NotFound;
    };
    if !registry.clearkey_allows(ip) {
        return ClearKeyReply::Refused;
    }
    if body.len() > MAX_LICENCE_REQUEST {
        return ClearKeyReply::BadRequest("licence request too large");
    }
    let Ok(request) = serde_json::from_slice::<serde_json::Value>(body) else {
        return ClearKeyReply::BadRequest("the licence request is not JSON");
    };
    let Some(kids) = request.get("kids").and_then(|k| k.as_array()) else {
        return ClearKeyReply::BadRequest("the licence request has no kids");
    };
    let licence_type = request
        .get("type")
        .and_then(|t| t.as_str())
        .filter(|t| matches!(*t, "temporary" | "persistent-license"))
        .unwrap_or("temporary");
    let mut keys = Vec::new();
    for kid in kids {
        let Some(bytes) = kid
            .as_str()
            .and_then(base64_decode)
            .and_then(|b| <[u8; 16]>::try_from(b.as_slice()).ok())
        else {
            return ClearKeyReply::BadRequest("a key id is not 16 bytes of base64url");
        };
        if let Some(key) = enc.key_by_kid(&bytes) {
            keys.push(serde_json::json!({
                "kty": "oct",
                "kid": base64url(key.kid()),
                "k": base64url(key.key()),
            }));
        }
    }
    if keys.is_empty() {
        return ClearKeyReply::NotFound;
    }
    ClearKeyReply::Licence(serde_json::json!({ "keys": keys, "type": licence_type }).to_string())
}

/// Answers a request for the key `kid` (HLS `identity`) of a client at `ip`.
#[must_use]
pub fn raw_key(
    registry: &DrmRegistry,
    enc: Option<&Encryptor>,
    ip: Option<IpAddr>,
    kid: &[u8; 16],
) -> ClearKeyReply {
    // Only an output that signals ClearKey hands out keys: the keys of a Widevine or PlayReady
    // output belong to that DRM service, never to this endpoint.
    let Some(enc) = enc.filter(|e| e.systems().contains(&DrmSystem::ClearKey)) else {
        return ClearKeyReply::NotFound;
    };
    if !registry.clearkey_allows(ip) {
        return ClearKeyReply::Refused;
    }
    enc.key_by_kid(kid)
        .map_or(ClearKeyReply::NotFound, |k| ClearKeyReply::Key(*k.key()))
}

/// Parses `drm/{kid}.key` (32 lowercase or uppercase hex digits).
#[must_use]
pub fn parse_key_name(name: &str) -> Option<[u8; 16]> {
    let hex = name.strip_suffix(".key")?;
    (hex.len() == 32).then(|| parse_hex16(hex)).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gammity_config::model::{StaticDrmProvider, StaticKey};
    use gammity_config::secret::Secret;

    fn registry(clearkey: Option<Vec<Cidr>>) -> DrmRegistry {
        let p = StaticDrmProvider {
            id: "t".into(),
            keys: vec![StaticKey {
                key_id: "0123456789abcdef0123456789abcdef".into(),
                key: Secret::new("00112233445566778899aabbccddeeff"),
            }],
            pssh: gammity_config::model::PsshData {
                widevine: Some("CAES".into()),
                playready: None,
            },
        };
        let r = DrmRegistry::default();
        r.set(vec![("t".into(), ProviderKeys::from_static(&p))], clearkey);
        r
    }

    fn drm(systems: Vec<CfgSystem>) -> OutputDrm {
        OutputDrm {
            provider: "t".into(),
            scheme: DrmScheme::Cenc,
            systems,
            rotate_s: 0,
        }
    }

    const KID: [u8; 16] = [
        0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd,
        0xef,
    ];

    #[test]
    fn the_licence_answers_known_keys_to_allowed_clients_only() {
        let r = registry(Some(Vec::new()));
        let enc = r.encryptor(&drm(vec![CfgSystem::Clearkey])).unwrap();
        let local = Some(IpAddr::from([127, 0, 0, 1]));
        let body = format!(r#"{{"kids":["{}"],"type":"temporary"}}"#, base64url(&KID));
        let ClearKeyReply::Licence(text) = licence(&r, Some(&enc), local, body.as_bytes()) else {
            panic!("no licence");
        };
        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["type"], "temporary");
        assert_eq!(v["keys"][0]["kty"], "oct");
        assert_eq!(v["keys"][0]["kid"], "ASNFZ4mrze8BI0VniavN7w");
        assert_eq!(v["keys"][0]["k"], "ABEiM0RVZneImaq7zN3u_w");
        // Not loopback: refused. Off: refused.
        let remote = Some(IpAddr::from([192, 0, 2, 1]));
        assert_eq!(
            licence(&r, Some(&enc), remote, body.as_bytes()),
            ClearKeyReply::Refused
        );
        assert_eq!(
            licence(&registry(None), Some(&enc), local, body.as_bytes()),
            ClearKeyReply::Refused
        );
        // An allow list.
        let net: Cidr = serde_json::from_value(serde_json::json!("192.0.2.0/24")).unwrap();
        let open = registry(Some(vec![net]));
        assert!(matches!(
            licence(&open, Some(&enc), remote, body.as_bytes()),
            ClearKeyReply::Licence(_)
        ));
        // Unknown keys, broken requests, no encryption.
        let other = format!(r#"{{"kids":["{}"]}}"#, base64url(&[9; 16]));
        assert_eq!(
            licence(&r, Some(&enc), local, other.as_bytes()),
            ClearKeyReply::NotFound
        );
        assert!(matches!(
            licence(&r, Some(&enc), local, b"{}"),
            ClearKeyReply::BadRequest(_)
        ));
        assert!(matches!(
            licence(&r, Some(&enc), local, br#"{"kids":["AAAA"]}"#),
            ClearKeyReply::BadRequest(_)
        ));
        assert_eq!(
            licence(&r, None, local, body.as_bytes()),
            ClearKeyReply::NotFound
        );
        // The identity key of HLS.
        assert_eq!(
            raw_key(&r, Some(&enc), local, &KID),
            ClearKeyReply::Key([
                0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd,
                0xee, 0xff
            ])
        );
        assert_eq!(
            raw_key(&r, Some(&enc), remote, &KID),
            ClearKeyReply::Refused
        );
        assert_eq!(
            parse_key_name("0123456789abcdef0123456789abcdef.key"),
            Some(KID)
        );
        assert_eq!(parse_key_name("0123.key"), None);
    }

    /// The keys of an output that does not signal ClearKey are never handed out, whatever
    /// the endpoint's policy: that would bypass the DRM service.
    #[test]
    fn a_widevine_only_output_gets_no_clearkey_answer() {
        let r = registry(Some(Vec::new()));
        let enc = r.encryptor(&drm(vec![CfgSystem::Widevine])).unwrap();
        let local = Some(IpAddr::from([127, 0, 0, 1]));
        let body = format!(r#"{{"kids":["{}"]}}"#, base64url(&KID));
        assert_eq!(
            licence(&r, Some(&enc), local, body.as_bytes()),
            ClearKeyReply::NotFound
        );
        assert_eq!(
            raw_key(&r, Some(&enc), local, &KID),
            ClearKeyReply::NotFound
        );
        // With ClearKey next to Widevine the endpoint answers.
        let both = r
            .encryptor(&drm(vec![CfgSystem::Widevine, CfgSystem::Clearkey]))
            .unwrap();
        assert!(matches!(
            licence(&r, Some(&both), local, body.as_bytes()),
            ClearKeyReply::Licence(_)
        ));
    }

    #[test]
    fn encryptors_need_a_usable_provider() {
        let r = registry(None);
        assert!(
            r.encryptor(&drm(vec![CfgSystem::Playready])).is_err(),
            "no PlayReady data"
        );
        assert!(r.encryptor(&drm(vec![CfgSystem::Fairplay])).is_err());
        let mut unknown = drm(vec![CfgSystem::Clearkey]);
        unknown.provider = "nope".into();
        assert!(r.encryptor(&unknown).is_err());
        let bad = StaticDrmProvider {
            id: "b".into(),
            keys: vec![StaticKey {
                key_id: "0123456789abcdef0123456789abcdef".into(),
                key: Secret::new("${env:GAMMITY_TEST_UNSET_DRM_KEY}"),
            }],
            pssh: Default::default(),
        };
        let err = ProviderKeys::from_static(&bad).unwrap_err();
        assert!(err.contains("GAMMITY_TEST_UNSET_DRM_KEY"), "{err}");
        let key = StaticDrmProvider {
            keys: vec![StaticKey {
                key_id: "0123456789abcdef0123456789abcdef".into(),
                key: Secret::new("zz112233445566778899aabbccddeeff"),
            }],
            ..bad
        };
        let err = ProviderKeys::from_static(&key).unwrap_err();
        assert!(!err.contains("112233"), "no key material in errors: {err}");
    }
}
