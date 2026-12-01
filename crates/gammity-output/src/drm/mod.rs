//! DRM of the HLS (fMP4) and DASH outputs (AD-67): the key providers of the configuration,
//! turned into an [`Encryptor`] per output, and the ClearKey test endpoint.
//!
//! The process sets the providers and the ClearKey policy from the configuration with
//! [`DrmRegistry::configure`] before outputs are built; an output that names a provider gets
//! an [`Encryptor`] when its factory is built (a changed provider takes effect when the
//! output restarts):
//!
//! - `static`: the keys of the configuration,
//! - `cpix` ([`cpix`]: SPEKE v2, BuyDRM KeyOS, plain CPIX), `widevine` ([`widevine`]) and
//!   `playready` ([`playready`], key seed): a [`source::ProviderSource`] per provider and
//!   content id that fetches keys ahead of time, caches them in memory, and fails closed
//!   after `max_stale_s` without an answer. Outputs with the same provider, content id and
//!   settings share one source.
//!
//! The ClearKey endpoint (`settings.clearkey_licence`) answers, after the output's own access
//! check and only to clients in its allow list (loopback by default), for outputs that
//! signal `clearkey` (static keys only):
//!
//! - `POST {path}/clearkey`: a W3C ClearKey licence request (`{"kids": [...]}`, key ids in
//!   base64url) with a JSON Web Key set of the requested keys this output uses,
//! - `GET {path}/drm/{kid}.key` (HLS): the 16 key bytes, the `identity` key format of an
//!   `EXT-X-KEY`.
//!
//! Key bytes and credentials never reach a log, a metric or the status.

pub mod archive;
pub mod cpix;
#[cfg(test)]
pub(crate) mod fake_kms;
pub mod http;
pub mod keyserver;
pub mod playready;
pub mod source;
pub mod status;
pub mod widevine;

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::net::IpAddr;
use std::sync::{Arc, PoisonError, RwLock, Weak};
use std::time::{Duration, Instant};

use gammity_config::model::{
    Cidr, CpixPreset, DrmProvider, DrmScheme, DrmSystem as CfgSystem, OutputDrm,
};
use gammity_segment::cmaf::encrypt::{
    CencConfig, ContentKey, DrmSystem, Encryptor, PsshData, Scheme, base64_decode, base64url,
    parse_hex16, uuid,
};

use self::source::{KeyFetcher, KeyRequest, ProviderSource, SourceConfig};
use self::status::{ProviderSnapshot, ProviderStatus};

/// Path element of the ClearKey licence endpoint below an output's base path.
pub const CLEARKEY_LICENCE: &str = "clearkey";
/// Path element of the HLS `identity` keys below an output's base path.
pub const CLEARKEY_DIR: &str = "drm";
/// Largest licence request body accepted.
pub const MAX_LICENCE_REQUEST: usize = 8 * 1024;
/// Key periods a rotating source fetches ahead of the current one.
const FETCH_AHEAD: u64 = 2;
/// Longest pause between attempts while a provider fails.
const MAX_BACKOFF: Duration = Duration::from_secs(30);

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

/// A provider that is asked for keys (over the network, or derived from a key seed).
#[derive(Clone)]
pub struct RemoteProvider {
    /// `cpix`, `widevine` or `playready`.
    pub type_name: &'static str,
    /// The provider.
    pub fetcher: Arc<dyn KeyFetcher>,
    /// The content id template.
    pub content_id: String,
    /// The stale limit.
    pub max_stale: Duration,
    /// The systems an output may signal with it.
    pub systems: Vec<CfgSystem>,
    /// Changes when anything about the provider changes (its config and resolved secrets).
    pub fingerprint: u64,
}

impl std::fmt::Debug for RemoteProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // No fingerprint: it is a hash over the credentials.
        f.debug_struct("RemoteProvider")
            .field("type_name", &self.type_name)
            .field("fetcher", &self.fetcher)
            .field("content_id", &self.content_id)
            .field("max_stale", &self.max_stale)
            .field("systems", &self.systems)
            .finish_non_exhaustive()
    }
}

/// A provider as the registry keeps it.
#[derive(Debug, Clone)]
pub enum ProviderSpec {
    /// Keys in the configuration (or why they could not be read).
    Static(Result<ProviderKeys, String>),
    /// A key provider (or why it could not be set up).
    Remote(Result<RemoteProvider, String>),
}

impl ProviderSpec {
    fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Static(a), Self::Static(b)) => a == b,
            (Self::Remote(Ok(a)), Self::Remote(Ok(b))) => a.fingerprint == b.fingerprint,
            (Self::Remote(Err(a)), Self::Remote(Err(b))) => a == b,
            _ => false,
        }
    }

    fn type_name(&self) -> &'static str {
        match self {
            Self::Static(_) => "static",
            Self::Remote(Ok(r)) => r.type_name,
            Self::Remote(Err(_)) => "remote",
        }
    }
}

/// Which source an output uses: outputs with equal keys share one.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct SourceKey {
    provider: String,
    generation: u64,
    content_id: String,
    scheme: DrmScheme,
    systems: Vec<CfgSystem>,
    rotate_s: u32,
}

#[derive(Debug, Default)]
struct State {
    providers: HashMap<String, ProviderSpec>,
    /// Per provider id: counts the changes of its resolved keys ([`DrmRegistry::generation`]).
    generations: HashMap<String, u64>,
    /// Per provider id: its live status (kept while the provider does not change).
    status: HashMap<String, Arc<ProviderStatus>>,
    /// Live sources by what they fetch.
    sources: HashMap<SourceKey, Weak<ProviderSource>>,
    /// The exact-key sources of the archive (AD-68), by what they fetch.
    archive_sources: HashMap<SourceKey, Weak<archive::ArchiveSource>>,
    /// `Some` while the ClearKey endpoint is on: the networks that get keys (empty:
    /// loopback only).
    clearkey: Option<Vec<Cidr>>,
    /// The order of the providers in the configuration.
    order: Vec<String>,
}

/// The status of a provider for the API.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderInfo {
    /// The provider id.
    pub id: String,
    /// `static`, `cpix`, `widevine` or `playready`.
    pub type_name: &'static str,
    /// Why the provider cannot be used (its configuration), if so.
    pub config_error: Option<String>,
    /// The live status.
    pub status: ProviderSnapshot,
    /// Content ids being fetched now (one per live source).
    pub sources: usize,
}

/// What `POST /drm/providers/{id}/test` found. Never a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderTest {
    /// The provider answered usable keys.
    pub ok: bool,
    /// How long the request took, milliseconds.
    pub elapsed_ms: u64,
    /// For people.
    pub message: String,
    /// The key id of the answer.
    pub key_id: Option<String>,
    /// The systems with signalling data in the answer.
    pub systems: Vec<String>,
}

/// The key providers and the ClearKey policy of the process. Cheap to clone; clones share
/// state.
#[derive(Debug, Clone, Default)]
pub struct DrmRegistry {
    state: Arc<RwLock<State>>,
}

/// The content id of `template` for an output.
///
/// `{stream}` of an output of a part of a stream transcoded inline (a ladder copy on
/// `npo1~sd`, AD-75) is the stream itself (`npo1`): every rendition of the ladder asks the key
/// provider for the content of the stream, as a hand-made ladder with one content id does, and
/// no internal id reaches a key provider.
#[must_use]
pub fn content_id(template: &str, stream: &str, output: &str) -> String {
    template
        .replace("{stream}", gammity_config::inline::owner_id(stream))
        .replace("{output}", output)
}

fn map_system(s: CfgSystem) -> DrmSystem {
    match s {
        CfgSystem::Clearkey => DrmSystem::ClearKey,
        CfgSystem::Widevine => DrmSystem::Widevine,
        CfgSystem::Playready => DrmSystem::PlayReady,
        CfgSystem::Fairplay => DrmSystem::FairPlay,
    }
}

/// Resolves a secret for a provider; the error names the field, never the value.
fn resolve(s: &gammity_config::secret::Secret, what: &str) -> Result<String, String> {
    s.resolve()
        .map(std::borrow::Cow::into_owned)
        .map_err(|e| format!("{what}: {e}"))
}

/// Builds the provider of a `cpix`, `widevine` or `playready` entry.
///
/// # Errors
///
/// A secret cannot be resolved, a TLS file cannot be read, or the client cannot be built.
pub fn remote_provider(p: &DrmProvider) -> Result<RemoteProvider, String> {
    let mut h = DefaultHasher::new();
    serde_json::to_string(p).unwrap_or_default().hash(&mut h);
    let mut secret = |v: &str| v.hash(&mut h);
    let (fetcher, content_id, max_stale): (Arc<dyn KeyFetcher>, String, u32) = match p {
        DrmProvider::Static(_) => return Err("static keys are not a remote provider".into()),
        DrmProvider::Cpix(c) => {
            let url = c
                .url
                .clone()
                .or_else(|| c.preset.default_url().map(str::to_owned))
                .ok_or("url is missing")?;
            let token = c.token.as_ref().map(|t| resolve(t, "token")).transpose()?;
            let basic = match (&c.username, &c.password) {
                (Some(u), Some(pw)) => Some((u.clone(), resolve(pw, "password")?)),
                _ => None,
            };
            let mut headers = Vec::new();
            for (name, value) in &c.headers {
                headers.push((name.clone(), resolve(value, &format!("headers.{name}"))?));
            }
            for v in token.iter().chain(basic.as_ref().map(|b| &b.1)) {
                secret(v);
            }
            for (_, v) in &headers {
                secret(v);
            }
            // The contents of the TLS files count: a renewed certificate, key or CA makes a
            // new provider (the outputs that use it restart with it).
            for path in [&c.tls.ca, &c.tls.cert, &c.tls.key].into_iter().flatten() {
                if let Ok(bytes) = std::fs::read(path) {
                    secret(&String::from_utf8_lossy(&bytes));
                }
            }
            let tls = http::TlsMaterial::load(&c.tls)?;
            let client = http::KeyClient::new(
                Duration::from_secs(u64::from(c.fetch.timeout_s.max(1))),
                c.fetch.retries,
                tls,
            )?;
            let dialect = match c.preset {
                CpixPreset::Speke => cpix::Dialect::Speke,
                CpixPreset::Buydrm => cpix::Dialect::Buydrm,
                CpixPreset::Cpix => cpix::Dialect::Cpix,
            };
            let f = cpix::CpixFetcher::new(&url, dialect, token, basic, &headers, client)?;
            (Arc::new(f), c.content_id.clone(), c.fetch.max_stale_s)
        }
        DrmProvider::Widevine(w) => {
            let key = resolve(&w.signing_key, "signing_key")?;
            let iv = resolve(&w.signing_iv, "signing_iv")?;
            secret(&key);
            secret(&iv);
            let signer = widevine::Signer::new(&w.signer, &key, &iv)?;
            let client = http::KeyClient::new(
                Duration::from_secs(u64::from(w.fetch.timeout_s.max(1))),
                w.fetch.retries,
                http::TlsMaterial::default(),
            )?;
            let f =
                widevine::WidevineFetcher::new(&w.url, signer, &w.track_type, &w.policy, client)?;
            (Arc::new(f), w.content_id.clone(), w.fetch.max_stale_s)
        }
        DrmProvider::Playready(pr) => {
            let seed = resolve(&pr.key_seed, "key_seed")?;
            secret(&seed);
            let bytes = base64_decode(seed.trim()).ok_or("key_seed is not base64")?;
            let f = playready::PlayreadyFetcher::new(bytes, &pr.la_url)?;
            // Derived locally: never stale.
            (Arc::new(f), pr.content_id.clone(), u32::MAX)
        }
    };
    Ok(RemoteProvider {
        type_name: p.type_name(),
        fetcher,
        content_id,
        max_stale: Duration::from_secs(u64::from(max_stale)),
        systems: p.systems().to_vec(),
        fingerprint: h.finish(),
    })
}

impl DrmRegistry {
    /// Replaces the providers with static ones (tests and simple setups) and the ClearKey
    /// policy (`None`: off).
    pub fn set(
        &self,
        providers: Vec<(String, Result<ProviderKeys, String>)>,
        clearkey: Option<Vec<Cidr>>,
    ) {
        self.set_specs(
            providers
                .into_iter()
                .map(|(id, k)| (id, ProviderSpec::Static(k)))
                .collect(),
            clearkey,
        );
    }

    /// Replaces the providers (a provider that could not be set up keeps the reason, for
    /// the outputs that name it) and the ClearKey policy (`None`: off).
    pub fn set_specs(&self, providers: Vec<(String, ProviderSpec)>, clearkey: Option<Vec<Cidr>>) {
        let mut s = self.state.write().unwrap_or_else(PoisonError::into_inner);
        let order: Vec<String> = providers.iter().map(|(id, _)| id.clone()).collect();
        let providers: HashMap<String, ProviderSpec> = providers.into_iter().collect();
        for (id, spec) in &providers {
            if !s.providers.get(id).is_some_and(|old| old.same(spec)) {
                *s.generations.entry(id.clone()).or_insert(0) += 1;
                s.status
                    .insert(id.clone(), Arc::new(ProviderStatus::default()));
            }
        }
        s.status.retain(|id, _| providers.contains_key(id));
        s.sources.retain(|_, w| w.strong_count() > 0);
        s.providers = providers;
        s.order = order;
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
                let spec = match p {
                    DrmProvider::Static(s) => ProviderSpec::Static(ProviderKeys::from_static(s)),
                    other => ProviderSpec::Remote(remote_provider(other)),
                };
                (p.id().to_owned(), spec)
            })
            .collect();
        self.set_specs(
            providers,
            config
                .settings
                .clearkey_licence
                .as_ref()
                .map(|c| c.allow.clone()),
        );
    }

    /// The encryptor of an output with `drm` of output `output` of stream `stream`.
    ///
    /// # Errors
    ///
    /// The provider is unknown or unusable, a system needs data the provider cannot give,
    /// or (a remote provider) there is no async runtime.
    pub fn encryptor(
        &self,
        cfg: &OutputDrm,
        stream: &str,
        output: &str,
    ) -> Result<Arc<Encryptor>, String> {
        self.build_encryptor(cfg, stream, output, None)
    }

    /// The encryptor of the fMP4 forms of the archive of stream `stream` (AD-68), with the
    /// keys of its output `output` (same provider, content id and key periods as the live
    /// output) and a constant IV derived from the stream, the output and the provider instead
    /// of a random one: every node and every restart then makes the same `cbcs` init segments
    /// and fragments of a recorded segment (a constant IV is public, it is written in `tenc`).
    /// The `cenc` IVs of archive fragments come from the remux itself.
    ///
    /// # Errors
    ///
    /// As [`Self::encryptor`].
    pub fn archive_encryptor(
        &self,
        cfg: &OutputDrm,
        stream: &str,
        output: &str,
    ) -> Result<Arc<Encryptor>, String> {
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        h.update(b"gammity archive cbcs iv\0");
        for part in [stream, output, cfg.provider.as_str()] {
            h.update(part.as_bytes());
            h.update([0]);
        }
        let digest = h.finalize();
        let mut iv = [0u8; 16];
        iv.copy_from_slice(&digest[..16]);
        self.build_encryptor(cfg, stream, output, Some(iv))
    }

    fn build_encryptor(
        &self,
        cfg: &OutputDrm,
        stream: &str,
        output: &str,
        constant_iv: Option<[u8; 16]>,
    ) -> Result<Arc<Encryptor>, String> {
        // The archive's encryptor (a given constant IV): 16-byte `cenc` IVs derived per sample.
        let make = |c: CencConfig| match constant_iv {
            Some(iv) => Encryptor::with_constant_iv(c, iv).map(Encryptor::with_derived_ivs),
            None => Encryptor::new(c),
        };
        let mut s = self.state.write().unwrap_or_else(PoisonError::into_inner);
        let scheme = match cfg.scheme {
            DrmScheme::Cenc => Scheme::Cenc,
            DrmScheme::Cbcs => Scheme::Cbcs,
        };
        let mut systems = Vec::with_capacity(cfg.systems.len());
        for system in &cfg.systems {
            let mapped = map_system(*system);
            if !systems.contains(&mapped) {
                systems.push(mapped);
            }
        }
        let generation = s.generations.get(&cfg.provider).copied().unwrap_or(0);
        let status = s.status.get(&cfg.provider).cloned().unwrap_or_default();
        let remote = match s.providers.get(&cfg.provider) {
            None => return Err(format!("unknown DRM key provider {:?}", cfg.provider)),
            Some(ProviderSpec::Static(Err(e)) | ProviderSpec::Remote(Err(e))) => {
                return Err(format!("DRM key provider {:?}: {e}", cfg.provider));
            }
            Some(ProviderSpec::Static(Ok(keys))) => {
                for system in &systems {
                    match system {
                        DrmSystem::ClearKey => {}
                        DrmSystem::FairPlay => {
                            return Err(
                                "fairplay needs a key provider that returns key URIs".into()
                            );
                        }
                        other => {
                            if !keys.pssh.iter().any(|d| d.system == *other) {
                                return Err(format!(
                                    "the DRM key provider {:?} has no {} pssh data",
                                    cfg.provider,
                                    other.as_str()
                                ));
                            }
                        }
                    }
                }
                return make(CencConfig {
                    scheme,
                    keys: keys.keys.clone(),
                    rotate_s: cfg.rotate_s,
                    systems,
                    pssh_data: keys.pssh.clone(),
                    source: None,
                })
                .map(Arc::new)
                .map_err(|e| format!("DRM key provider {:?}: {e}", cfg.provider));
            }
            Some(ProviderSpec::Remote(Ok(r))) => r.clone(),
        };
        for system in &cfg.systems {
            if !remote.systems.contains(system) {
                return Err(format!(
                    "the {} DRM key provider {:?} cannot signal {}",
                    remote.type_name,
                    cfg.provider,
                    system.as_str()
                ));
            }
        }
        if systems.contains(&DrmSystem::FairPlay) && scheme != Scheme::Cbcs {
            return Err("fairplay needs scheme cbcs".into());
        }
        let key = SourceKey {
            provider: cfg.provider.clone(),
            generation,
            content_id: content_id(&remote.content_id, stream, output),
            scheme: cfg.scheme,
            systems: cfg.systems.clone(),
            rotate_s: cfg.rotate_s,
        };
        if constant_iv.is_some() {
            // The archive: exact keys of past periods from a source of its own, never the
            // live source (no stand-in key, no move of its prefetch).
            let src: Arc<archive::ArchiveSource> =
                match s.archive_sources.get(&key).and_then(Weak::upgrade) {
                    Some(src) => src,
                    None => {
                        let src = archive::ArchiveSource::new(
                            archive::ArchiveSourceConfig {
                                provider: cfg.provider.clone(),
                                content_id: key.content_id.clone(),
                                rotate_s: cfg.rotate_s,
                                scheme,
                                systems: systems.clone(),
                            },
                            Arc::clone(&remote.fetcher),
                        );
                        s.archive_sources.retain(|_, w| w.strong_count() > 0);
                        s.archive_sources.insert(key, Arc::downgrade(&src));
                        src
                    }
                };
            return make(CencConfig {
                scheme,
                keys: Vec::new(),
                rotate_s: cfg.rotate_s,
                systems,
                pssh_data: Vec::new(),
                source: Some(src),
            })
            .map(Arc::new)
            .map_err(|e| format!("DRM key provider {:?}: {e}", cfg.provider));
        }
        let source = match s.sources.get(&key).and_then(Weak::upgrade) {
            Some(src) => src,
            None => {
                let src = ProviderSource::new(
                    SourceConfig {
                        provider: cfg.provider.clone(),
                        content_id: key.content_id.clone(),
                        rotate_s: cfg.rotate_s,
                        scheme,
                        systems: systems.clone(),
                        max_stale: remote.max_stale,
                        ahead: FETCH_AHEAD,
                        max_backoff: MAX_BACKOFF,
                    },
                    Arc::clone(&remote.fetcher),
                    status,
                );
                src.start()?;
                s.sources.insert(key, Arc::downgrade(&src));
                src
            }
        };
        make(CencConfig {
            scheme,
            keys: Vec::new(),
            rotate_s: cfg.rotate_s,
            systems,
            pssh_data: Vec::new(),
            source: Some(source),
        })
        .map(Arc::new)
        .map_err(|e| format!("DRM key provider {:?}: {e}", cfg.provider))
    }

    /// The keys of an AES-128 HLS output with `encryption.keyserver` (task 16.4).
    ///
    /// # Errors
    ///
    /// The key server settings cannot be used (secrets, TLS files, URL) or there is no
    /// async runtime.
    pub fn aes_key_source(
        &self,
        ks: &gammity_config::model::HlsKeyServer,
        stream: &str,
        output: &str,
        rotate_s: u32,
    ) -> Result<Arc<dyn gammity_segment::crypto::AesKeySource>, String> {
        keyserver::key_server_source(ks, stream, output, rotate_s)
            .map(|s| s as Arc<dyn gammity_segment::crypto::AesKeySource>)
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

    /// The providers and their status, in configuration order.
    #[must_use]
    pub fn providers(&self) -> Vec<ProviderInfo> {
        let s = self.state.read().unwrap_or_else(PoisonError::into_inner);
        s.order
            .iter()
            .filter_map(|id| {
                let spec = s.providers.get(id)?;
                let config_error = match spec {
                    ProviderSpec::Static(Err(e)) | ProviderSpec::Remote(Err(e)) => Some(e.clone()),
                    _ => None,
                };
                let sources = s
                    .sources
                    .iter()
                    .filter(|(k, w)| &k.provider == id && w.strong_count() > 0)
                    .count();
                Some(ProviderInfo {
                    id: id.clone(),
                    type_name: spec.type_name(),
                    config_error,
                    status: s.status.get(id).map(|st| st.snapshot()).unwrap_or_default(),
                    sources,
                })
            })
            .collect()
    }

    /// Asks provider `id` once for a key (content id `gammity-test`, key period 0) with the
    /// signalling data of `systems` (default: what the provider can give, FairPlay only when
    /// asked), and reports what came back. The answer's key never leaves this function.
    ///
    /// # Errors
    ///
    /// The provider does not exist.
    pub async fn test(&self, id: &str, systems: &[CfgSystem]) -> Result<ProviderTest, String> {
        let spec = {
            let s = self.state.read().unwrap_or_else(PoisonError::into_inner);
            s.providers
                .get(id)
                .cloned()
                .ok_or_else(|| format!("unknown DRM key provider {id:?}"))?
        };
        let started = Instant::now();
        let elapsed = |t: Instant| u64::try_from(t.elapsed().as_millis()).unwrap_or(u64::MAX);
        let remote = match spec {
            ProviderSpec::Static(Ok(k)) => {
                return Ok(ProviderTest {
                    ok: true,
                    elapsed_ms: 0,
                    message: format!("{} key(s) in the configuration", k.keys.len()),
                    key_id: k.keys.first().map(|k| uuid(k.kid())),
                    systems: k
                        .pssh
                        .iter()
                        .map(|d| d.system.as_str().to_owned())
                        .collect(),
                });
            }
            ProviderSpec::Static(Err(e)) | ProviderSpec::Remote(Err(e)) => {
                return Ok(ProviderTest {
                    ok: false,
                    elapsed_ms: 0,
                    message: e,
                    key_id: None,
                    systems: Vec::new(),
                });
            }
            ProviderSpec::Remote(Ok(r)) => r,
        };
        let wanted: Vec<CfgSystem> = if systems.is_empty() {
            remote
                .systems
                .iter()
                .copied()
                .filter(|s| *s != CfgSystem::Fairplay)
                .collect()
        } else {
            systems.to_vec()
        };
        if let Some(bad) = wanted.iter().find(|s| !remote.systems.contains(s)) {
            return Ok(ProviderTest {
                ok: false,
                elapsed_ms: 0,
                message: format!("this provider cannot signal {}", bad.as_str()),
                key_id: None,
                systems: Vec::new(),
            });
        }
        let content = "gammity-test".to_owned();
        let scheme = if wanted.contains(&CfgSystem::Fairplay) {
            Scheme::Cbcs
        } else {
            Scheme::Cenc
        };
        let kid = source::derive_kid(id, &content, scheme, 0, 0);
        let req = KeyRequest {
            content_id: content,
            periods: vec![(0, kid)],
            rotating: false,
            scheme,
            systems: wanted.iter().map(|s| map_system(*s)).collect(),
        };
        match remote.fetcher.fetch(&req).await {
            Ok(keys) => {
                let Some((_, key)) = keys.into_iter().next() else {
                    return Ok(ProviderTest {
                        ok: false,
                        elapsed_ms: elapsed(started),
                        message: "the provider answered without a key".into(),
                        key_id: None,
                        systems: Vec::new(),
                    });
                };
                let got: Vec<String> = req
                    .systems
                    .iter()
                    .filter(|s| key.pssh_box(**s).is_some() || key.uri(**s).is_some())
                    .map(|s| s.as_str().to_owned())
                    .collect();
                Ok(ProviderTest {
                    ok: true,
                    elapsed_ms: elapsed(started),
                    message: "the provider answered a usable key".into(),
                    key_id: Some(uuid(key.kid())),
                    systems: got,
                })
            }
            Err(e) => Ok(ProviderTest {
                ok: false,
                elapsed_ms: elapsed(started),
                message: e.message,
                key_id: None,
                systems: Vec::new(),
            }),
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
    fn every_rendition_of_an_inline_stream_has_the_content_of_the_stream() {
        assert_eq!(content_id("{stream}", "npo1", "hls"), "npo1");
        assert_eq!(content_id("{stream}", "npo1~sd", "hls"), "npo1");
        assert_eq!(
            content_id("{stream}/{output}", "npo1~ld", "dash"),
            "npo1/dash"
        );
        assert_eq!(content_id("fixed", "npo1~ld", "dash"), "fixed");
        // So the key ids of a ladder copy are those of the stream's output.
        let kid = |stream: &str| {
            source::derive_kid(
                "p",
                &content_id("{stream}", stream, "hls"),
                Scheme::Cbcs,
                0,
                0,
            )
        };
        assert_eq!(kid("npo1~sd"), kid("npo1"));
        assert_eq!(
            keyserver::fill("/keys/{stream}/{output}/{period}", "npo1~sd", "hls", 7),
            "/keys/npo1/hls/7"
        );
    }

    #[test]
    fn the_licence_answers_known_keys_to_allowed_clients_only() {
        let r = registry(Some(Vec::new()));
        let enc = r
            .encryptor(&drm(vec![CfgSystem::Clearkey]), "s", "o")
            .unwrap();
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
        let enc = r
            .encryptor(&drm(vec![CfgSystem::Widevine]), "s", "o")
            .unwrap();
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
            .encryptor(
                &drm(vec![CfgSystem::Widevine, CfgSystem::Clearkey]),
                "s",
                "o",
            )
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
            r.encryptor(&drm(vec![CfgSystem::Playready]), "s", "o")
                .is_err(),
            "no PlayReady data"
        );
        assert!(
            r.encryptor(&drm(vec![CfgSystem::Fairplay]), "s", "o")
                .is_err()
        );
        let mut unknown = drm(vec![CfgSystem::Clearkey]);
        unknown.provider = "nope".into();
        assert!(r.encryptor(&unknown, "s", "o").is_err());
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
