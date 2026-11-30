//! XMLTV documents fetched by a hook of the embedding application.
//!
//! This crate knows nothing about the gammity link. A source with `link` set is loaded
//! through a [`RemoteFetch`] that the application supplies (through [`RemoteFetchers`]): the
//! hook signs the request for the upstream, verifies the answer and hands the body over chunk
//! by chunk. The bytes then flow through the same pipe, limits and parser as the body of a
//! plain download, so the parser limits (compressed and decompressed size, time) apply to a
//! mirrored guide exactly as to any other.

use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;

/// The body of a fetched document, read chunk by chunk.
#[async_trait]
pub trait RemoteBody: Send {
    /// The next chunk; `Ok(None)` at the end. The error is a message for people.
    async fn next_chunk(&mut self) -> Result<Option<Bytes>, String>;
}

/// A document that was fetched.
pub struct RemoteDocument {
    /// The `ETag` of the document, sent back as `If-None-Match` by the next fetch.
    pub etag: Option<String>,
    /// The size of the (compressed) document when the answer says it.
    pub length: Option<u64>,
    /// The body.
    pub body: Box<dyn RemoteBody>,
}

impl fmt::Debug for RemoteDocument {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RemoteDocument")
            .field("etag", &self.etag)
            .field("length", &self.length)
            .finish_non_exhaustive()
    }
}

/// What a fetch found.
#[derive(Debug)]
pub enum RemoteAnswer {
    /// The document is the one the `etag` named.
    NotModified,
    /// A (new) document.
    Document(RemoteDocument),
}

/// Fetches the document of one source. Must verify whatever authenticates the answer before
/// it returns a body.
#[async_trait]
pub trait RemoteFetch: Send + Sync + fmt::Debug {
    /// Fetches the document, conditional on `etag`. The error is a message for people; it
    /// never holds a key.
    async fn fetch(&self, etag: Option<&str>) -> Result<RemoteAnswer, String>;
}

/// Finds the hook that serves a source with `link` set.
pub trait RemoteFetchers: Send + Sync + fmt::Debug {
    /// The hook for the upstream `upstream` (the `link` of the source), if there is one.
    fn fetcher(&self, upstream: &str) -> Option<Arc<dyn RemoteFetch>>;
}
