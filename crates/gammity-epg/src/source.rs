//! Loading one XMLTV source: a local file or an `http(s)` URL, plain or gzip.
//!
//! Nothing here holds the document in memory. A URL is read chunk by chunk on the async side
//! and handed over a small bounded channel to a blocking task that parses it as it arrives; a
//! file is read by the blocking task directly. Compressed size and decompressed size are both
//! limited (Security Considerations), redirects stop after five hops, and conditional requests
//! (`ETag`, `Last-Modified`) keep a refresh cheap when nothing changed.

use std::io::{self, BufRead, BufReader, Read};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Once;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, SystemTime};

use flate2::bufread::MultiGzDecoder;
use jiff::tz::TimeZone;
use reqwest::header::{ETAG, IF_MODIFIED_SINCE, IF_NONE_MATCH, LAST_MODIFIED};
use reqwest::{Client, StatusCode, Url};
use tokio::sync::mpsc;

use crate::demand::Demand;
use crate::idmap::SourceIdMap;
use crate::remote::{RemoteAnswer, RemoteBody, RemoteFetch};
use crate::store::SourceData;
use crate::xmltv::{self, Limits, ParseOptions, XmltvError};

/// Redirects followed per request (Security Considerations: at most 5).
const MAX_REDIRECTS: usize = 5;
/// Longest a whole download may take, however slowly the server answers.
const MAX_DOWNLOAD_TIME: Duration = Duration::from_secs(15 * 60);
/// Chunks buffered between the download and the parser.
const PIPE_CHUNKS: usize = 4;
/// Read buffer of the parser.
const PARSE_BUFFER: usize = 64 * 1024;
/// The gzip magic bytes.
const GZIP_MAGIC: [u8; 2] = [0x1f, 0x8b];

/// A document that the application fetches itself (see [`crate::remote`]).
#[derive(Debug, Clone)]
pub struct Remote {
    /// What is shown of the location (no credentials, no query string).
    pub display: String,
    /// The hook that fetches it.
    pub fetch: Arc<dyn RemoteFetch>,
}

impl PartialEq for Remote {
    fn eq(&self, other: &Self) -> bool {
        self.display == other.display && Arc::ptr_eq(&self.fetch, &other.fetch)
    }
}

impl Eq for Remote {}

/// Where an XMLTV document comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Location {
    /// An `http(s)` URL.
    Url(Url),
    /// A local file.
    Path(PathBuf),
    /// A document the application fetches through a hook.
    Remote(Remote),
}

impl Location {
    /// The location for display: no credentials, no query string (tokens often live there).
    #[must_use]
    pub fn display(&self) -> String {
        match self {
            Self::Path(p) => p.display().to_string(),
            Self::Remote(r) => r.display.clone(),
            Self::Url(u) => {
                let mut u = u.clone();
                let _ = u.set_username("");
                let _ = u.set_password(None);
                u.set_query(None);
                u.set_fragment(None);
                u.to_string()
            }
        }
    }
}

/// What it takes to load one source.
#[derive(Debug, Clone)]
pub struct LoadSpec {
    /// Where the document is.
    pub location: Location,
    /// IANA zone for times without an offset (UTC when `None`).
    pub timezone: Option<String>,
    /// Connect and per-read timeout of a download.
    pub timeout: Duration,
    /// The id maps that apply.
    pub id_map: SourceIdMap,
    /// Size limits.
    pub limits: Limits,
}

/// What identifies a version of the document; sent back to skip an unchanged download.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Validators {
    /// `ETag` of the last download.
    pub etag: Option<String>,
    /// `Last-Modified` of the last download.
    pub last_modified: Option<String>,
    /// Modification time and size of the last file read.
    pub file: Option<(SystemTime, u64)>,
}

/// The result of one load.
#[derive(Debug)]
pub enum Loaded {
    /// The document has not changed since the load the validators come from.
    NotModified,
    /// A fresh document.
    Data {
        /// The channels and programmes.
        data: SourceData,
        /// Things worth telling the operator.
        warnings: Vec<String>,
        /// Validators for the next load.
        validators: Validators,
        /// Size of the document as it was read (compressed when it was compressed).
        bytes: u64,
    },
}

/// Why a load failed. The message is for people.
#[derive(Debug, thiserror::Error)]
pub enum LoadError {
    /// The time zone name is unknown.
    #[error("unknown time zone {0:?}")]
    TimeZone(String),
    /// The download failed.
    #[error("download failed: {0}")]
    Http(String),
    /// The file could not be read.
    #[error("cannot read the file: {0}")]
    Io(String),
    /// The compressed document is larger than the limit.
    #[error("the document is larger than {0} bytes")]
    TooLarge(u64),
    /// The document is not valid XMLTV.
    #[error("{0}")]
    Parse(#[from] XmltvError),
    /// The parser task failed.
    #[error("the parser task failed: {0}")]
    Task(String),
}

/// reqwest needs a process-wide rustls crypto provider (feature `rustls-no-provider`); this
/// build uses `ring` so there is no C dependency beyond it.
fn install_crypto_provider() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // Err means another component installed a provider first, which is fine.
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

/// Builds the HTTP client of a source.
///
/// # Errors
///
/// Fails when the TLS stack cannot be set up.
pub fn build_client(timeout: Duration) -> Result<Client, LoadError> {
    install_crypto_provider();
    Client::builder()
        .connect_timeout(timeout)
        .read_timeout(timeout)
        .timeout(MAX_DOWNLOAD_TIME)
        .redirect(reqwest::redirect::Policy::limited(MAX_REDIRECTS))
        .user_agent(concat!("gammity/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| LoadError::Http(format!("cannot build the HTTP client: {e}")))
}

/// Loads one source. Parsing runs on the blocking pool.
///
/// `validators` (from the previous successful load) make an unchanged document answer
/// [`Loaded::NotModified`]; pass `None` to force a full load. Setting `cancel` aborts a parse
/// in progress.
///
/// # Errors
///
/// Any [`LoadError`]; the caller keeps its previous data.
pub async fn load(
    client: &Client,
    spec: &LoadSpec,
    validators: Option<&Validators>,
    now: i64,
    demand: Arc<Demand>,
    cancel: Arc<AtomicBool>,
) -> Result<Loaded, LoadError> {
    let tz = match &spec.timezone {
        Some(name) => Some(TimeZone::get(name).map_err(|_| LoadError::TimeZone(name.clone()))?),
        None => None,
    };
    let job = ParseJob {
        read: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        now,
        tz,
        id_map: spec.id_map.clone(),
        demand,
        limits: spec.limits,
        cancel,
    };
    match &spec.location {
        Location::Path(path) => load_file(path.clone(), validators.cloned(), job).await,
        Location::Url(url) => load_url(client, url, validators, job).await,
        Location::Remote(remote) => load_remote(remote, validators, job).await,
    }
}

/// Everything the blocking parse needs, owned so it can move to the blocking pool.
struct ParseJob {
    /// Bytes of the document read so far (compressed size), for the caller to report.
    read: Arc<std::sync::atomic::AtomicU64>,
    now: i64,
    tz: Option<TimeZone>,
    id_map: SourceIdMap,
    demand: Arc<Demand>,
    limits: Limits,
    cancel: Arc<AtomicBool>,
}

impl ParseJob {
    /// Reads `input` (plain or gzip), parses it and builds the source data.
    fn run<R: Read>(&self, input: R) -> Result<(SourceData, Vec<String>), LoadError> {
        let limited = LimitedRead::new(
            CountRead {
                inner: input,
                count: Arc::clone(&self.read),
            },
            self.limits.max_download_bytes,
            || LoadError::TooLarge(self.limits.max_download_bytes),
        );
        let mut raw = BufReader::with_capacity(32 * 1024, limited);
        let gzip = raw
            .fill_buf()
            .map_err(|e| LoadError::Io(e.to_string()))?
            .starts_with(&GZIP_MAGIC);
        let opts = ParseOptions {
            now: self.now,
            tz: self.tz.as_ref(),
            id_map: &self.id_map,
            demand: &self.demand,
            limits: &self.limits,
            cancel: &self.cancel,
        };
        let parsed = if gzip {
            let decoder = MultiGzDecoder::new(raw);
            let limited = LimitedRead::new(decoder, self.limits.max_uncompressed_bytes, || {
                LoadError::Parse(XmltvError::Xml(format!(
                    "the document is larger than {} bytes after decompression",
                    self.limits.max_uncompressed_bytes
                )))
            });
            xmltv::parse(BufReader::with_capacity(PARSE_BUFFER, limited), &opts)
        } else {
            xmltv::parse(raw, &opts)
        };
        let mut parsed = parsed?;
        let warnings = std::mem::take(&mut parsed.warnings);
        Ok((SourceData::from_parsed(parsed), warnings))
    }
}

async fn load_file(
    path: PathBuf,
    validators: Option<Validators>,
    job: ParseJob,
) -> Result<Loaded, LoadError> {
    tokio::task::spawn_blocking(move || {
        let file = std::fs::File::open(&path).map_err(|e| LoadError::Io(e.to_string()))?;
        let meta = file.metadata().map_err(|e| LoadError::Io(e.to_string()))?;
        let stamp = meta.modified().ok().map(|m| (m, meta.len()));
        if let (Some(previous), Some(stamp)) = (validators.as_ref().and_then(|v| v.file), stamp)
            && previous == stamp
        {
            return Ok(Loaded::NotModified);
        }
        let (data, warnings) = job.run(file)?;
        Ok(Loaded::Data {
            data,
            warnings,
            validators: Validators {
                file: stamp,
                ..Validators::default()
            },
            bytes: job.read.load(std::sync::atomic::Ordering::Relaxed),
        })
    })
    .await
    .map_err(|e| LoadError::Task(e.to_string()))?
}

async fn load_url(
    client: &Client,
    url: &Url,
    validators: Option<&Validators>,
    job: ParseJob,
) -> Result<Loaded, LoadError> {
    let mut request = client.get(url.clone());
    if let Some(v) = validators {
        if let Some(etag) = &v.etag {
            request = request.header(IF_NONE_MATCH, etag);
        }
        if let Some(modified) = &v.last_modified {
            request = request.header(IF_MODIFIED_SINCE, modified);
        }
    }
    let response = request
        .send()
        .await
        .map_err(|e| LoadError::Http(describe(e)))?;
    if response.status() == StatusCode::NOT_MODIFIED {
        return Ok(Loaded::NotModified);
    }
    if !response.status().is_success() {
        return Err(LoadError::Http(format!("HTTP {}", response.status())));
    }
    let max = job.limits.max_download_bytes;
    if response.content_length().is_some_and(|len| len > max) {
        return Err(LoadError::TooLarge(max));
    }
    let header = |name| {
        response
            .headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
    };
    let new_validators = Validators {
        etag: header(ETAG),
        last_modified: header(LAST_MODIFIED),
        file: None,
    };

    let read = Arc::clone(&job.read);
    let (data, warnings) = parse_stream(HttpChunks(response), max, job).await?;
    Ok(Loaded::Data {
        data,
        warnings,
        validators: new_validators,
        bytes: read.load(std::sync::atomic::Ordering::Relaxed),
    })
}

/// Where the chunks of a download come from.
#[async_trait::async_trait]
trait Chunks: Send {
    /// The next chunk; `Ok(None)` at the end. The error is a message for people.
    async fn next(&mut self) -> Result<Option<Vec<u8>>, String>;
}

struct HttpChunks(reqwest::Response);

#[async_trait::async_trait]
impl Chunks for HttpChunks {
    async fn next(&mut self) -> Result<Option<Vec<u8>>, String> {
        match self.0.chunk().await {
            Ok(chunk) => Ok(chunk.map(|c| c.to_vec())),
            Err(e) => Err(describe(e)),
        }
    }
}

struct RemoteChunks(Box<dyn RemoteBody>);

#[async_trait::async_trait]
impl Chunks for RemoteChunks {
    async fn next(&mut self) -> Result<Option<Vec<u8>>, String> {
        Ok(self.0.next_chunk().await?.map(|c| c.to_vec()))
    }
}

/// Reads `chunks` (at most `max` bytes) into the parser of `job` through a small pipe.
async fn parse_stream(
    mut chunks: impl Chunks,
    max: u64,
    job: ParseJob,
) -> Result<(SourceData, Vec<String>), LoadError> {
    let (tx, rx) = mpsc::channel::<io::Result<Vec<u8>>>(PIPE_CHUNKS);
    let parse = tokio::task::spawn_blocking(move || job.run(PipeReader::new(rx)));
    let pump = async move {
        let mut total: u64 = 0;
        loop {
            match chunks.next().await {
                Ok(Some(chunk)) => {
                    total += chunk.len() as u64;
                    if total > max {
                        let _ = tx.send(Err(io::Error::other("download too large"))).await;
                        return Err(LoadError::TooLarge(max));
                    }
                    if tx.send(Ok(chunk)).await.is_err() {
                        // The parser stopped (error or cancel); its result says why.
                        return Ok(());
                    }
                }
                Ok(None) => return Ok(()),
                Err(message) => {
                    let _ = tx.send(Err(io::Error::other(message.clone()))).await;
                    return Err(LoadError::Http(message));
                }
            }
        }
    };
    let (pumped, parsed) = tokio::join!(pump, parse);
    // A failed download is the more useful message than the parser's "unexpected end".
    pumped?;
    parsed.map_err(|e| LoadError::Task(e.to_string()))?
}

async fn load_remote(
    remote: &Remote,
    validators: Option<&Validators>,
    job: ParseJob,
) -> Result<Loaded, LoadError> {
    let etag = validators.and_then(|v| v.etag.as_deref());
    let document = match remote.fetch.fetch(etag).await.map_err(LoadError::Http)? {
        RemoteAnswer::NotModified => return Ok(Loaded::NotModified),
        RemoteAnswer::Document(document) => document,
    };
    let max = job.limits.max_download_bytes;
    if document.length.is_some_and(|len| len > max) {
        return Err(LoadError::TooLarge(max));
    }
    let new_validators = Validators {
        etag: document.etag,
        ..Validators::default()
    };
    let read = Arc::clone(&job.read);
    let (data, warnings) = parse_stream(RemoteChunks(document.body), max, job).await?;
    Ok(Loaded::Data {
        data,
        warnings,
        validators: new_validators,
        bytes: read.load(std::sync::atomic::Ordering::Relaxed),
    })
}

/// A short, credential-free description of a request error.
fn describe(e: reqwest::Error) -> String {
    let e = e.without_url();
    if e.is_timeout() {
        "timed out".to_owned()
    } else if e.is_connect() {
        format!("cannot connect: {e}")
    } else if e.is_redirect() {
        format!("too many redirects (at most {MAX_REDIRECTS}): {e}")
    } else {
        e.to_string()
    }
}

/// Presents the chunks of a download as a blocking reader.
struct PipeReader {
    rx: mpsc::Receiver<io::Result<Vec<u8>>>,
    current: Vec<u8>,
    pos: usize,
}

impl PipeReader {
    fn new(rx: mpsc::Receiver<io::Result<Vec<u8>>>) -> Self {
        Self {
            rx,
            current: Vec::new(),
            pos: 0,
        }
    }
}

impl Read for PipeReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        while self.pos >= self.current.len() {
            match self.rx.blocking_recv() {
                Some(Ok(chunk)) => {
                    self.current = chunk;
                    self.pos = 0;
                }
                Some(Err(e)) => return Err(e),
                None => return Ok(0),
            }
        }
        let n = out.len().min(self.current.len() - self.pos);
        out[..n].copy_from_slice(&self.current[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

/// Fails with an error (instead of cutting off silently) once more than `limit` bytes were read.
/// Counts the bytes that pass through a reader.
struct CountRead<R> {
    inner: R,
    count: Arc<std::sync::atomic::AtomicU64>,
}

impl<R: Read> Read for CountRead<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(out)?;
        self.count
            .fetch_add(n as u64, std::sync::atomic::Ordering::Relaxed);
        Ok(n)
    }
}

struct LimitedRead<R, F> {
    inner: R,
    left: u64,
    error: F,
}

impl<R, F> LimitedRead<R, F> {
    fn new(inner: R, limit: u64, error: F) -> Self {
        Self {
            inner,
            left: limit,
            error,
        }
    }
}

impl<R: Read, F: Fn() -> LoadError> Read for LimitedRead<R, F> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        // Ask for one byte more than is left so that exceeding the limit is noticed.
        let want = u64::try_from(out.len())
            .unwrap_or(u64::MAX)
            .min(self.left.saturating_add(1));
        let want = usize::try_from(want).unwrap_or(out.len());
        let n = self.inner.read(&mut out[..want])?;
        let got = n as u64;
        if got > self.left {
            return Err(io::Error::other((self.error)().to_string()));
        }
        self.left -= got;
        Ok(n)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn location_display_hides_credentials_and_query() {
        let url = Url::parse("https://user:secret@epg.example.net/nl.xml.gz?token=abc#x").unwrap();
        let shown = Location::Url(url).display();
        assert_eq!(shown, "https://epg.example.net/nl.xml.gz");
        assert_eq!(
            Location::Path(PathBuf::from("/data/epg.xml")).display(),
            "/data/epg.xml"
        );
    }

    #[test]
    fn limited_read_fails_after_the_limit() {
        let data = [7u8; 100];
        let mut ok = LimitedRead::new(&data[..], 100, || LoadError::TooLarge(100));
        let mut sink = Vec::new();
        assert_eq!(ok.read_to_end(&mut sink).unwrap(), 100);
        let mut over = LimitedRead::new(&data[..], 99, || LoadError::TooLarge(99));
        let err = over.read_to_end(&mut Vec::new()).unwrap_err();
        assert!(err.to_string().contains("larger than 99"), "{err}");
    }
}
