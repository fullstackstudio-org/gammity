//! PlayReady keys from a key seed (the PlayReady key seed algorithm of the PlayReady
//! specification) and the PlayReady object (`pssh` data, `mspr:pro`) that names the key and
//! the licence server.
//!
//! The content key of a key id is
//!
//! ```text
//! seed = key_seed[0..30], kid = the key id as a GUID in little-endian byte order
//! A = SHA-256(seed || kid), B = SHA-256(seed || kid || seed), C = SHA-256(seed || kid || seed || kid)
//! key[i] = A[i] ^ A[i+16] ^ B[i] ^ B[i+16] ^ C[i] ^ C[i+16]   (i = 0..16)
//! ```
//!
//! so the licence server, which has the same seed, derives the same key from the key id in
//! the header. No network is involved.

use aes::Aes128;
use aes::cipher::{Array, BlockCipherEncrypt, KeyInit};
use gammity_segment::cmaf::boxes::pssh_box;
use gammity_segment::cmaf::encrypt::{
    ContentKey, DrmSystem, PLAYREADY_SYSTEM_ID, PeriodKey, Scheme, base64,
};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use super::http::FetchError;
use super::source::{KeyFetcher, KeyRequest};

/// A key id (big-endian UUID bytes, as in `tenc`) in the byte order of a .NET GUID
/// (`Guid.ToByteArray`): the first three fields little-endian.
#[must_use]
pub fn guid_bytes(kid: &[u8; 16]) -> [u8; 16] {
    let mut g = *kid;
    g[0..4].reverse();
    g[4..6].reverse();
    g[6..8].reverse();
    g
}

/// The content key of `kid` from a key seed (at least 30 bytes; the first 30 count).
#[must_use]
pub fn derive_key(seed: &[u8], kid: &[u8; 16]) -> [u8; 16] {
    let seed = &seed[..30.min(seed.len())];
    let g = guid_bytes(kid);
    let sha = |parts: &[&[u8]]| {
        let mut h = Sha256::new();
        for p in parts {
            h.update(p);
        }
        h.finalize()
    };
    let a = sha(&[seed, &g]);
    let b = sha(&[seed, &g, seed]);
    let c = sha(&[seed, &g, seed, &g]);
    let mut key = [0u8; 16];
    for i in 0..16 {
        key[i] = a[i] ^ a[i + 16] ^ b[i] ^ b[i + 16] ^ c[i] ^ c[i + 16];
    }
    key
}

fn xml_escape(text: &str) -> String {
    quick_xml::escape::escape(text).into_owned()
}

/// The PlayReady header (`WRMHEADER`): version 4.0.0.0 (`AESCTR`, with the key checksum) for
/// `cenc`, version 4.3.0.0 (`AESCBC`) for `cbcs`.
#[must_use]
pub fn wrm_header(kid: &[u8; 16], key: &[u8; 16], scheme: Scheme, la_url: &str) -> String {
    let g = guid_bytes(kid);
    let la = xml_escape(la_url);
    match scheme {
        Scheme::Cenc => {
            // The checksum: the first 8 bytes of the GUID-ordered key id encrypted with the key.
            let cipher = Aes128::new(&Array::from(*key));
            let mut block = Array::from(g);
            cipher.encrypt_block(&mut block);
            format!(
                "<WRMHEADER xmlns=\"http://schemas.microsoft.com/DRM/2007/03/PlayReadyHeader\" \
                 version=\"4.0.0.0\"><DATA><PROTECTINFO><KEYLEN>16</KEYLEN><ALGID>AESCTR</ALGID>\
                 </PROTECTINFO><KID>{}</KID><CHECKSUM>{}</CHECKSUM><LA_URL>{la}</LA_URL></DATA>\
                 </WRMHEADER>",
                base64(&g),
                base64(&block[..8])
            )
        }
        Scheme::Cbcs => format!(
            "<WRMHEADER xmlns=\"http://schemas.microsoft.com/DRM/2007/03/PlayReadyHeader\" \
             version=\"4.3.0.0\"><DATA><PROTECTINFO><KIDS><KID ALGID=\"AESCBC\" VALUE=\"{}\">\
             </KID></KIDS></PROTECTINFO><LA_URL>{la}</LA_URL></DATA></WRMHEADER>",
            base64(&g)
        ),
    }
}

/// The PlayReady object around a header: total length (u32 LE), one record (u16 LE count),
/// record type 1 (rights management header), its length and the header in UTF-16LE.
#[must_use]
pub fn playready_object(header: &str) -> Vec<u8> {
    let utf16: Vec<u8> = header.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let total = 4 + 2 + 2 + 2 + utf16.len();
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&u32::try_from(total).unwrap_or(u32::MAX).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&u16::try_from(utf16.len()).unwrap_or(u16::MAX).to_le_bytes());
    out.extend_from_slice(&utf16);
    out
}

/// PlayReady keys from a key seed.
pub struct PlayreadyFetcher {
    seed: Zeroizing<Vec<u8>>,
    la_url: String,
}

impl std::fmt::Debug for PlayreadyFetcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlayreadyFetcher")
            .field("la_url", &self.la_url)
            .finish_non_exhaustive()
    }
}

impl PlayreadyFetcher {
    /// A fetcher with a key seed (at least 30 bytes).
    ///
    /// # Errors
    ///
    /// The seed is shorter than 30 bytes.
    pub fn new(seed: Vec<u8>, la_url: &str) -> Result<Self, String> {
        let seed = Zeroizing::new(seed);
        if seed.len() < 30 {
            return Err("key_seed must be at least 30 bytes".into());
        }
        Ok(Self {
            seed,
            la_url: la_url.to_owned(),
        })
    }

    /// The period key of `kid`.
    #[must_use]
    pub fn key(&self, kid: &[u8; 16], scheme: Scheme) -> PeriodKey {
        let key = derive_key(&self.seed, kid);
        let pro = playready_object(&wrm_header(kid, &key, scheme, &self.la_url));
        let pssh = vec![(
            DrmSystem::PlayReady,
            pssh_box(&PLAYREADY_SYSTEM_ID, &[*kid], &pro),
        )];
        PeriodKey::new(ContentKey::new(*kid, key), pssh, Vec::new(), None)
    }
}

#[async_trait::async_trait]
impl KeyFetcher for PlayreadyFetcher {
    async fn fetch(&self, req: &KeyRequest) -> Result<Vec<(u64, PeriodKey)>, FetchError> {
        Ok(req
            .periods
            .iter()
            .map(|(p, kid)| (*p, self.key(kid, req.scheme)))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gammity_segment::cmaf::boxes::parse_pssh;
    use gammity_segment::cmaf::encrypt::{base64_decode, parse_hex16};

    /// The key seed algorithm against values computed independently (Python `hashlib`
    /// following the specification's C# reference) for the test key seed that PlayReady
    /// tools ship.
    #[test]
    fn key_seed_derivation_matches_the_reference() {
        let seed = base64_decode("XVBovsmzhP9gRIZxWfFta3VVRPzVEWmJsazEJ46I").unwrap();
        let kid = parse_hex16("09e36702-8f33-436c-a5dd-60ffe6671e70").unwrap();
        assert_eq!(
            guid_bytes(&kid),
            parse_hex16("0267e309338f6c43a5dd60ffe6671e70").unwrap()
        );
        let key = derive_key(&seed, &kid);
        assert_eq!(gammity_segment::cmaf::encrypt::hex(&key), REFERENCE_KEY);
    }

    /// Independently computed (see the test above).
    const REFERENCE_KEY: &str = "b42ca3172ee4e69bf51848a59db9cd13";

    #[test]
    fn the_playready_object_wraps_a_utf16_header() {
        let f =
            PlayreadyFetcher::new(vec![7; 30], "https://pr.example/rightsmanager.asmx").unwrap();
        let k = f.key(&[1; 16], Scheme::Cenc);
        let b = k.pssh_box(DrmSystem::PlayReady).unwrap();
        let p = parse_pssh(b).unwrap();
        assert_eq!(p.system_id, PLAYREADY_SYSTEM_ID);
        assert_eq!(p.kids, vec![[1; 16]]);
        let pro = &p.data;
        assert_eq!(
            u32::from_le_bytes(pro[0..4].try_into().unwrap()) as usize,
            pro.len()
        );
        assert_eq!(&pro[4..8], &[1, 0, 1, 0]);
        let text: Vec<u16> = pro[10..]
            .chunks(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let header = String::from_utf16(&text).unwrap();
        assert!(header.contains("<ALGID>AESCTR</ALGID>"), "{header}");
        assert!(header.contains("<LA_URL>https://pr.example/rightsmanager.asmx</LA_URL>"));
        assert!(header.contains(&format!("<KID>{}</KID>", base64(&guid_bytes(&[1; 16])))));
        let cbcs = wrm_header(&[1; 16], &[2; 16], Scheme::Cbcs, "https://x/");
        assert!(cbcs.contains("version=\"4.3.0.0\"") && cbcs.contains("AESCBC"));
        assert!(PlayreadyFetcher::new(vec![1; 29], "https://x/").is_err());
    }
}
