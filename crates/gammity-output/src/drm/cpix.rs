//! CPIX 2.3 (DASH-IF Content Protection Information Exchange) documents and the key
//! exchange with a CPIX key server: plain CPIX, SPEKE v2 (`X-Speke-Version: 2.0`) and
//! BuyDRM KeyOS (the JSON web token as the `auth-token` query parameter).
//!
//! gammity makes the key ids (see [`super::source::derive_kid`]) and asks for the content key
//! of each, with the signalling data of every DRM system the output signals:
//!
//! - Widevine and PlayReady: `PSSH` (a whole `pssh` box, base64) and
//!   `ContentProtectionData`, plus a `URIExtXKey` when the server gives one,
//! - FairPlay: `URIExtXKey` (the `skd://` URI, base64) or `HLSSignalingData` (an
//!   `EXT-X-KEY` line, base64) and the key's `explicitIV`.
//!
//! With key rotation the request names a `ContentKeyPeriod` (index = gammity's key period)
//! per key and a usage rule with a `KeyPeriodFilter`. Answers whose keys are encrypted
//! (`EncryptedValue`, document keys) are refused: keys are taken in plain over TLS only.

use std::fmt::Write as _;

use gammity_segment::cmaf::boxes::parse_pssh;
use gammity_segment::cmaf::encrypt::{
    ContentKey, DrmSystem, MAX_KEY_URI, PeriodKey, Scheme, base64_decode, is_safe_key_uri, uuid,
};
use quick_xml::XmlVersion;
use quick_xml::events::{BytesStart, Event};
use reqwest::Url;
use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};

use super::http::{FetchError, KeyClient};
use super::source::{KeyFetcher, KeyRequest};

/// The CPIX namespace.
pub const CPIX_NS: &str = "urn:dashif:org:cpix";
/// The PSKC namespace (keys).
pub const PSKC_NS: &str = "urn:ietf:params:xml:ns:keyprov:pskc";

/// The dialect of a key server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialect {
    /// SPEKE v2.
    Speke,
    /// BuyDRM KeyOS.
    Buydrm,
    /// Plain CPIX.
    Cpix,
}

fn escape_attr(text: &str) -> String {
    quick_xml::escape::escape(text).into_owned()
}

/// The CPIX request document for `req`. The content id goes into `contentId`; `with_id`
/// also puts it into the document `id` (BuyDRM's packager example identifies the content
/// that way).
#[must_use]
pub fn build_request(req: &KeyRequest, with_id: bool) -> String {
    let scheme = match req.scheme {
        Scheme::Cenc => "cenc",
        Scheme::Cbcs => "cbcs",
    };
    let id = escape_attr(&req.content_id);
    let doc_id = if with_id {
        format!(" id=\"{id}\"")
    } else {
        String::new()
    };
    let mut x = String::with_capacity(1024);
    x.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    let _ = writeln!(
        x,
        "<cpix:CPIX xmlns:cpix=\"{CPIX_NS}\" xmlns:pskc=\"{PSKC_NS}\"{doc_id} \
         contentId=\"{id}\" version=\"2.3\">"
    );
    x.push_str("  <cpix:ContentKeyList>\n");
    for (_, kid) in &req.periods {
        let _ = writeln!(
            x,
            "    <cpix:ContentKey kid=\"{}\" commonEncryptionScheme=\"{scheme}\"/>",
            uuid(kid)
        );
    }
    x.push_str("  </cpix:ContentKeyList>\n");
    let systems: Vec<DrmSystem> = req
        .systems
        .iter()
        .copied()
        .filter(|s| *s != DrmSystem::ClearKey)
        .collect();
    if !systems.is_empty() {
        x.push_str("  <cpix:DRMSystemList>\n");
        for (_, kid) in &req.periods {
            for system in &systems {
                let _ = writeln!(
                    x,
                    "    <cpix:DRMSystem kid=\"{}\" systemId=\"{}\">",
                    uuid(kid),
                    uuid(&system.system_id())
                );
                match system {
                    DrmSystem::FairPlay => {
                        x.push_str("      <cpix:URIExtXKey/>\n");
                        x.push_str("      <cpix:HLSSignalingData playlist=\"media\"/>\n");
                        x.push_str("      <cpix:HLSSignalingData playlist=\"master\"/>\n");
                    }
                    _ => {
                        x.push_str("      <cpix:PSSH/>\n");
                        x.push_str("      <cpix:ContentProtectionData/>\n");
                    }
                }
                x.push_str("    </cpix:DRMSystem>\n");
            }
        }
        x.push_str("  </cpix:DRMSystemList>\n");
    }
    if req.rotating {
        x.push_str("  <cpix:ContentKeyPeriodList>\n");
        for (p, _) in &req.periods {
            let _ = writeln!(
                x,
                "    <cpix:ContentKeyPeriod id=\"keyPeriod_{p}\" index=\"{p}\"/>"
            );
        }
        x.push_str("  </cpix:ContentKeyPeriodList>\n");
    }
    x.push_str("  <cpix:ContentKeyUsageRuleList>\n");
    for (p, kid) in &req.periods {
        if req.rotating {
            let _ = writeln!(
                x,
                "    <cpix:ContentKeyUsageRule kid=\"{}\" intendedTrackType=\"ALL\">\n      \
                 <cpix:KeyPeriodFilter periodId=\"keyPeriod_{p}\"/>\n    </cpix:ContentKeyUsageRule>",
                uuid(kid)
            );
        } else {
            let _ = writeln!(
                x,
                "    <cpix:ContentKeyUsageRule kid=\"{}\" intendedTrackType=\"ALL\"/>",
                uuid(kid)
            );
        }
    }
    x.push_str("  </cpix:ContentKeyUsageRuleList>\n");
    x.push_str("</cpix:CPIX>\n");
    x
}

/// A content key of a CPIX document.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct CpixKey {
    /// The key id.
    pub kid: [u8; 16],
    /// The key (from `pskc:PlainValue`).
    pub key: Option<[u8; 16]>,
    /// The key is delivered encrypted (`pskc:EncryptedValue`).
    pub encrypted: bool,
    /// `explicitIV`.
    pub explicit_iv: Option<[u8; 16]>,
}

impl Drop for CpixKey {
    fn drop(&mut self) {
        use zeroize::Zeroize as _;
        if let Some(k) = self.key.as_mut() {
            k.zeroize();
        }
    }
}

impl std::fmt::Debug for CpixKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CpixKey")
            .field("kid", &uuid(&self.kid))
            .field("key", &self.key.map(|_| ".."))
            .field("encrypted", &self.encrypted)
            .finish_non_exhaustive()
    }
}

/// The signalling data of one DRM system for one key.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CpixDrmSystem {
    /// The key id.
    pub kid: [u8; 16],
    /// The system id.
    pub system_id: [u8; 16],
    /// `PSSH`: a whole `pssh` box.
    pub pssh: Option<Vec<u8>>,
    /// `ContentProtectionData` (DASH `ContentProtection` children, XML).
    pub content_protection: Option<Vec<u8>>,
    /// `URIExtXKey`: the HLS key URI.
    pub uri: Option<String>,
    /// `HLSSignalingData playlist="media"`: `EXT-X-KEY` lines.
    pub hls_media: Option<String>,
    /// `HLSSignalingData playlist="master"`: `EXT-X-SESSION-KEY` lines.
    pub hls_master: Option<String>,
}

/// The parts of a CPIX document that the packager uses.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CpixDocument {
    /// `ContentKey` elements.
    pub keys: Vec<CpixKey>,
    /// `DRMSystem` elements.
    pub systems: Vec<CpixDrmSystem>,
    /// `ContentKeyPeriod` elements: id and index.
    pub periods: Vec<(String, u64)>,
}

/// Parses a UUID (`8-4-4-4-12`, or 32 hex digits).
#[must_use]
pub fn parse_uuid(text: &str) -> Option<[u8; 16]> {
    gammity_segment::cmaf::encrypt::parse_hex16(text.trim())
}

fn local(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

fn attr(e: &BytesStart<'_>, name: &str) -> Option<String> {
    e.attributes()
        .flatten()
        .find(|a| local(a.key.as_ref()) == name)
        .map(|a| match a.normalized_value(XmlVersion::Implicit1_0) {
            Ok(v) => v.into_owned(),
            Err(_) => a.value.to_string(),
        })
}

fn b64(text: &str, what: &str) -> Result<Vec<u8>, String> {
    let clean: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    base64_decode(&clean).ok_or_else(|| format!("{what} is not base64"))
}

fn b64_16(text: &str, what: &str) -> Result<[u8; 16], String> {
    let v = b64(text, what)?;
    <[u8; 16]>::try_from(v.as_slice()).map_err(|_| format!("{what} is not 16 bytes"))
}

/// Which element's text is being collected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Text {
    PlainValue,
    Pssh,
    ContentProtection,
    Uri,
    HlsMedia,
    HlsMaster,
}

/// Parses a CPIX document (the parts in [`CpixDocument`]). Element prefixes are ignored
/// (servers use `cpix:`, a default namespace or others).
///
/// # Errors
///
/// Not XML, not a CPIX document, or a value that does not decode. The message never
/// contains key material.
pub fn parse_document(xml: &[u8]) -> Result<CpixDocument, String> {
    let mut reader = quick_xml::Reader::from_reader(xml);
    let mut buf = Vec::new();
    let mut doc = CpixDocument::default();
    let mut root = false;
    let mut collecting: Option<Text> = None;
    let mut text = String::new();
    let mut in_key: Option<CpixKey> = None;
    let mut in_drm: Option<CpixDrmSystem> = None;
    let mut depth = 0usize;
    loop {
        buf.clear();
        let ev = reader
            .read_event_into(&mut buf)
            .map_err(|e| format!("the CPIX answer is not XML: {e}"))?;
        let (start, empty) = match &ev {
            Event::Start(e) => (Some(e.clone()), false),
            Event::Empty(e) => (Some(e.clone()), true),
            _ => (None, false),
        };
        if let Some(e) = start {
            let name = e.name();
            let name = local(name.as_ref());
            if !root {
                if name != "CPIX" {
                    return Err("the answer is not a CPIX document".into());
                }
                root = true;
            }
            match name {
                "ContentKey" => {
                    let kid = attr(&e, "kid")
                        .and_then(|k| parse_uuid(&k))
                        .ok_or("a ContentKey has no valid kid")?;
                    let explicit_iv = attr(&e, "explicitIV")
                        .map(|v| b64_16(&v, "explicitIV"))
                        .transpose()?;
                    let k = CpixKey {
                        kid,
                        explicit_iv,
                        ..CpixKey::default()
                    };
                    if empty {
                        doc.keys.push(k);
                    } else {
                        in_key = Some(k);
                    }
                }
                "EncryptedValue" => {
                    if let Some(k) = in_key.as_mut() {
                        k.encrypted = true;
                    }
                }
                "PlainValue" if in_key.is_some() && !empty => {
                    collecting = Some(Text::PlainValue);
                }
                "DRMSystem" => {
                    let kid = attr(&e, "kid")
                        .and_then(|k| parse_uuid(&k))
                        .ok_or("a DRMSystem has no valid kid")?;
                    let system_id = attr(&e, "systemId")
                        .and_then(|k| parse_uuid(&k))
                        .ok_or("a DRMSystem has no valid systemId")?;
                    let d = CpixDrmSystem {
                        kid,
                        system_id,
                        ..CpixDrmSystem::default()
                    };
                    if empty {
                        doc.systems.push(d);
                    } else {
                        in_drm = Some(d);
                    }
                }
                "PSSH" if in_drm.is_some() && !empty => collecting = Some(Text::Pssh),
                "ContentProtectionData" if in_drm.is_some() && !empty => {
                    collecting = Some(Text::ContentProtection);
                }
                "URIExtXKey" if in_drm.is_some() && !empty => collecting = Some(Text::Uri),
                "HLSSignalingData" if in_drm.is_some() && !empty => {
                    collecting = Some(if attr(&e, "playlist").as_deref() == Some("master") {
                        Text::HlsMaster
                    } else {
                        Text::HlsMedia
                    });
                }
                "ContentKeyPeriod" => {
                    let id = attr(&e, "id").unwrap_or_default();
                    if let Some(index) = attr(&e, "index").and_then(|i| i.trim().parse().ok()) {
                        doc.periods.push((id, index));
                    }
                }
                _ => {}
            }
            if !empty {
                depth += 1;
                text.clear();
            }
            continue;
        }
        match ev {
            Event::Text(t) => {
                if collecting.is_some() {
                    text.push_str(&t.xml_content(XmlVersion::Implicit1_0));
                }
            }
            Event::CData(c) => {
                if collecting.is_some() {
                    text.push_str(&c.xml_content(XmlVersion::Implicit1_0));
                }
            }
            Event::End(e) => {
                depth = depth.saturating_sub(1);
                let name = e.name();
                let name = local(name.as_ref());
                if let Some(what) = collecting.take() {
                    let t = std::mem::take(&mut text);
                    let t = t.trim();
                    match what {
                        Text::PlainValue => {
                            if let Some(k) = in_key.as_mut() {
                                k.key = Some(b64_16(t, "a content key")?);
                            }
                        }
                        Text::Pssh => {
                            if let Some(d) = in_drm.as_mut()
                                && !t.is_empty()
                            {
                                d.pssh = Some(b64(t, "PSSH")?);
                            }
                        }
                        Text::ContentProtection => {
                            if let Some(d) = in_drm.as_mut()
                                && !t.is_empty()
                            {
                                d.content_protection = Some(b64(t, "ContentProtectionData")?);
                            }
                        }
                        Text::Uri => {
                            if let Some(d) = in_drm.as_mut()
                                && !t.is_empty()
                            {
                                let raw = b64(t, "URIExtXKey")?;
                                d.uri = Some(
                                    String::from_utf8(raw)
                                        .map_err(|_| "URIExtXKey is not text")?
                                        .trim()
                                        .to_owned(),
                                );
                            }
                        }
                        Text::HlsMedia | Text::HlsMaster => {
                            if let Some(d) = in_drm.as_mut()
                                && !t.is_empty()
                            {
                                let raw = b64(t, "HLSSignalingData")?;
                                let s = String::from_utf8(raw)
                                    .map_err(|_| "HLSSignalingData is not text")?;
                                if what == Text::HlsMedia {
                                    d.hls_media = Some(s);
                                } else {
                                    d.hls_master = Some(s);
                                }
                            }
                        }
                    }
                }
                match name {
                    "ContentKey" => doc.keys.extend(in_key.take()),
                    "DRMSystem" => doc.systems.extend(in_drm.take()),
                    _ => {}
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    if !root {
        return Err("the answer is empty".into());
    }
    if depth != 0 {
        return Err("the CPIX answer is cut short".into());
    }
    Ok(doc)
}

/// The `URI` attribute of the first `EXT-X-KEY` (or `EXT-X-SESSION-KEY`) line of HLS
/// signalling data.
#[must_use]
pub fn uri_of_key_line(lines: &str) -> Option<String> {
    let line = lines.lines().find(|l| l.contains("-KEY:"))?;
    let at = line.find("URI=\"")? + 5;
    let end = line[at..].find('"')?;
    Some(line[at..at + end].to_owned())
}

/// The period keys of `req` from a parsed answer.
///
/// # Errors
///
/// A requested key or signalling item is missing or unusable, or keys are encrypted.
pub fn period_keys(req: &KeyRequest, doc: &CpixDocument) -> Result<Vec<(u64, PeriodKey)>, String> {
    let mut out = Vec::with_capacity(req.periods.len());
    for (period, kid) in &req.periods {
        let k = doc
            .keys
            .iter()
            .find(|k| k.kid == *kid)
            .ok_or_else(|| format!("the answer has no content key for key id {}", uuid(kid)))?;
        if k.encrypted {
            return Err(
                "the key server sent encrypted content keys (a document key): only plain keys \
                 over TLS are supported; switch key encryption off for this client"
                    .into(),
            );
        }
        let key = k
            .key
            .ok_or_else(|| format!("the content key of {} has no value", uuid(kid)))?;
        let mut pssh = Vec::new();
        let mut uris = Vec::new();
        for system in &req.systems {
            if *system == DrmSystem::ClearKey {
                continue;
            }
            let d = doc
                .systems
                .iter()
                .find(|d| d.kid == *kid && d.system_id == system.system_id());
            match system {
                DrmSystem::FairPlay => {
                    let uri = d
                        .and_then(|d| {
                            d.uri
                                .clone()
                                .or_else(|| d.hls_media.as_deref().and_then(uri_of_key_line))
                        })
                        .ok_or_else(|| {
                            format!("the answer has no FairPlay key URI for {}", uuid(kid))
                        })?;
                    if !is_safe_key_uri(&uri, *system) {
                        return Err(format!(
                            "the FairPlay key URI of the answer is not an skd:// URI of at most \
                             {MAX_KEY_URI} printable characters"
                        ));
                    }
                    uris.push((*system, uri));
                }
                _ => {
                    let b = d.and_then(|d| d.pssh.clone()).ok_or_else(|| {
                        format!(
                            "the answer has no {} PSSH for {}",
                            system.as_str(),
                            uuid(kid)
                        )
                    })?;
                    let parsed = parse_pssh(&b).ok_or_else(|| {
                        format!(
                            "the {} PSSH of the answer is not a pssh box",
                            system.as_str()
                        )
                    })?;
                    if parsed.system_id != system.system_id() {
                        return Err(format!(
                            "the {} PSSH of the answer names another DRM system",
                            system.as_str()
                        ));
                    }
                    pssh.push((*system, b));
                    if let Some(uri) = d.and_then(|d| d.uri.clone()) {
                        if !is_safe_key_uri(&uri, *system) {
                            return Err(format!(
                                "the {} key URI of the answer is not at most {MAX_KEY_URI} \
                                 printable characters without quotes",
                                system.as_str()
                            ));
                        }
                        uris.push((*system, uri));
                    }
                }
            }
        }
        let iv = if req.scheme == Scheme::Cbcs {
            k.explicit_iv
        } else {
            None
        };
        out.push((
            *period,
            PeriodKey::new(ContentKey::new(*kid, key), pssh, uris, iv),
        ));
    }
    Ok(out)
}

/// A CPIX key server.
pub struct CpixFetcher {
    url: Url,
    headers: HeaderMap,
    client: KeyClient,
    with_id: bool,
}

impl CpixFetcher {
    /// A fetcher for `url` (BuyDRM: the token goes into the `auth-token` query parameter;
    /// SPEKE and CPIX: a token is sent as `Authorization: Bearer`).
    ///
    /// # Errors
    ///
    /// The URL is not `https://`, or a header is invalid.
    pub fn new(
        url: &str,
        dialect: Dialect,
        token: Option<String>,
        basic: Option<(String, String)>,
        extra: &[(String, String)],
        client: KeyClient,
    ) -> Result<Self, String> {
        let mut url = Url::parse(url).map_err(|_| "url: not a valid address".to_owned())?;
        if url.scheme() != "https" {
            return Err("url: must be https://".into());
        }
        let mut headers = super::http::header_map(extra)?;
        headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("application/xml; charset=utf-8"),
        );
        match dialect {
            Dialect::Speke => {
                headers.insert(
                    HeaderName::from_static("x-speke-version"),
                    HeaderValue::from_static("2.0"),
                );
            }
            Dialect::Buydrm | Dialect::Cpix => {}
        }
        if let Some(token) = token {
            if dialect == Dialect::Buydrm {
                url.query_pairs_mut().append_pair("auth-token", &token);
            } else {
                let mut v = HeaderValue::from_str(&format!("Bearer {token}"))
                    .map_err(|_| "token: not a valid header value".to_owned())?;
                v.set_sensitive(true);
                headers.insert(reqwest::header::AUTHORIZATION, v);
            }
        }
        if let Some((user, password)) = basic {
            let raw = format!("{user}:{password}");
            let mut v = HeaderValue::from_str(&format!(
                "Basic {}",
                gammity_segment::cmaf::encrypt::base64(raw.as_bytes())
            ))
            .map_err(|_| "username/password: not usable in a header".to_owned())?;
            v.set_sensitive(true);
            headers.insert(reqwest::header::AUTHORIZATION, v);
        }
        Ok(Self {
            url,
            headers,
            client,
            with_id: dialect == Dialect::Buydrm,
        })
    }
}

impl std::fmt::Debug for CpixFetcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The query may hold the BuyDRM token, header values may hold credentials.
        f.debug_struct("CpixFetcher")
            .field("url", &super::http::shown(&self.url))
            .field("headers", &self.headers.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

#[async_trait::async_trait]
impl KeyFetcher for CpixFetcher {
    async fn fetch(&self, req: &KeyRequest) -> Result<Vec<(u64, PeriodKey)>, FetchError> {
        let body = build_request(req, self.with_id).into_bytes();
        let answer = self.client.post(&self.url, &self.headers, body).await?;
        // The answer holds content keys: parsed, then wiped (`Answer` zeroises its body).
        let doc = parse_document(&answer.body).map_err(FetchError::fatal)?;
        period_keys(req, &doc).map_err(FetchError::fatal)
    }
}

#[cfg(test)]
#[path = "cpix_tests.rs"]
mod tests;
