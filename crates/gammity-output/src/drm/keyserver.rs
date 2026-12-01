//! The external key server of AES-128 HLS outputs (`encryption.keyserver`, task 16.4):
//! gammity `GET`s the 16 key bytes of every key period from `url` (the key period is the
//! segment's start in UTC seconds divided by `rotate_s`) and the playlists name `publish` as
//! the key URI. The keys are fetched ahead, cached in memory and fail closed as the DRM key
//! providers' ([`super::source`]).

use std::sync::Arc;
use std::time::Duration;

use gammity_config::model::HlsKeyServer;
use gammity_segment::cmaf::encrypt::{ContentKey, KeyMissing, KeySource, PeriodKey, Scheme};
use gammity_segment::crypto::AesKeySource;
use reqwest::Url;
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue};

use super::http::{FetchError, KeyClient, TlsMaterial};
use super::source::{KeyFetcher, KeyRequest, ProviderSource, SourceConfig};
use super::status::ProviderStatus;

/// `template` with `{stream}`, `{output}` and `{period}` replaced. `{stream}` of a part of a
/// stream transcoded inline is the stream itself (AD-75): the key server never sees an
/// internal id, and every rendition of the ladder asks for the keys of the stream.
#[must_use]
pub fn fill(template: &str, stream: &str, output: &str, period: u64) -> String {
    template
        .replace("{stream}", gammity_config::inline::owner_id(stream))
        .replace("{output}", output)
        .replace("{period}", &period.to_string())
}

/// Fetches keys from the key server's `url`.
struct KeyServerFetcher {
    url: String,
    stream: String,
    output: String,
    headers: HeaderMap,
    client: KeyClient,
}

impl std::fmt::Debug for KeyServerFetcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The template's query may hold a credential: only scheme, host and path.
        let shown =
            Url::parse(&self.url).map_or_else(|_| "?".to_owned(), |u| super::http::shown(&u));
        f.debug_struct("KeyServerFetcher")
            .field("url", &shown)
            .field("headers", &self.headers.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

#[async_trait::async_trait]
impl KeyFetcher for KeyServerFetcher {
    async fn fetch(&self, req: &KeyRequest) -> Result<Vec<(u64, PeriodKey)>, FetchError> {
        let mut out = Vec::with_capacity(req.periods.len());
        for (period, _) in &req.periods {
            let url = Url::parse(&fill(&self.url, &self.stream, &self.output, *period))
                .map_err(|_| FetchError::fatal("keyserver.url: not a valid address"))?;
            let answer = self.client.get(&url, &self.headers).await?;
            let key = <[u8; 16]>::try_from(answer.body.as_slice()).map_err(|_| {
                FetchError::fatal(format!(
                    "the key server answered {} bytes for key period {period}, not the 16 bytes \
                     of a key",
                    answer.body.len()
                ))
            })?;
            out.push((
                *period,
                PeriodKey::new(ContentKey::new([0; 16], key), Vec::new(), Vec::new(), None),
            ));
        }
        Ok(out)
    }
}

/// The keys of one output from its key server, for its [`SegmentCipher`]
/// (`gammity_segment::crypto::SegmentCipher::external`).
#[derive(Debug)]
pub struct KeyServerSource {
    source: Arc<ProviderSource>,
    publish: String,
    stream: String,
    output: String,
}

impl AesKeySource for KeyServerSource {
    fn key(&self, period: u64) -> Result<[u8; 16], KeyMissing> {
        self.source.key(period).map(|k| *k.key())
    }

    fn uri(&self, period: u64) -> String {
        fill(&self.publish, &self.stream, &self.output, period)
    }
}

/// The key source of an output with `encryption.keyserver`; its fetch task starts at once.
///
/// # Errors
///
/// A secret cannot be resolved, a TLS file cannot be read, the URL is not `https://`, or
/// there is no async runtime.
pub fn key_server_source(
    ks: &HlsKeyServer,
    stream: &str,
    output: &str,
    rotate_s: u32,
) -> Result<Arc<KeyServerSource>, String> {
    if !ks.url.starts_with("https://") {
        return Err("keyserver.url must be https://".into());
    }
    let mut pairs = Vec::new();
    for (name, value) in &ks.headers {
        let v = value
            .resolve()
            .map_err(|e| format!("keyserver.headers.{name}: {e}"))?;
        pairs.push((name.clone(), v.into_owned()));
    }
    let mut headers = super::http::header_map(&pairs)?;
    if let Some(token) = &ks.token {
        let t = token
            .resolve()
            .map_err(|e| format!("keyserver.token: {e}"))?;
        let mut v = HeaderValue::from_str(&format!("Bearer {t}"))
            .map_err(|_| "keyserver.token: not usable in a header".to_owned())?;
        v.set_sensitive(true);
        headers.insert(AUTHORIZATION, v);
    }
    let client = KeyClient::new(
        Duration::from_secs(u64::from(ks.fetch.timeout_s.max(1))),
        ks.fetch.retries,
        TlsMaterial::load(&ks.tls)?,
    )?;
    let fetcher = KeyServerFetcher {
        url: ks.url.clone(),
        stream: stream.to_owned(),
        output: output.to_owned(),
        headers,
        client,
    };
    let source = ProviderSource::new(
        SourceConfig {
            provider: format!("{stream}/{output} keyserver"),
            content_id: format!("{stream}/{output}"),
            rotate_s,
            scheme: Scheme::Cbcs,
            systems: Vec::new(),
            max_stale: Duration::from_secs(u64::from(ks.fetch.max_stale_s)),
            ahead: 2,
            max_backoff: Duration::from_secs(30),
        },
        Arc::new(fetcher),
        Arc::new(ProviderStatus::default()),
    );
    source.start()?;
    Ok(Arc::new(KeyServerSource {
        source,
        publish: ks.publish.clone(),
        stream: stream.to_owned(),
        output: output.to_owned(),
    }))
}
