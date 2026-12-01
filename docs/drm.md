# DRM: common encryption of HLS and DASH

gammity can encrypt the CMAF segments of its HLS (fMP4) and DASH outputs with common encryption
(ISO/IEC 23001-7) and signal the protection in the manifest and the playlists. gammity encrypts; it never issues
licences. The keys come from a **key provider**; this version has the `static` provider (keys in the
configuration). Key servers of DRM services (CPIX/SPEKE, Widevine, PlayReady, FairPlay) follow in a later version.

For a simple protection without a DRM service, the built-in AES-128 encryption of HLS (`encryption`, see
[hls.md](hls.md#aes-128-encryption)) is still there. The two do not combine on one output.

## Configuration

```json
{
  "drm": {
    "providers": [
      {
        "id": "studio",
        "type": "static",
        "keys": [
          { "key_id": "0123456789abcdef0123456789abcdef", "key": "${env:STUDIO_KEY_1}" },
          { "key_id": "fedcba98-7654-3210-fedc-ba9876543210", "key": "${env:STUDIO_KEY_2}" }
        ],
        "pssh": { "widevine": "CAESEAEjRWeJq83vASNFZ4mrze8=", "playready": "..." }
      }
    ]
  },
  "streams": [
    {
      "id": "tv1",
      "outputs": [
        { "type": "dash", "id": "dash", "drm": { "provider": "studio", "systems": ["widevine", "playready"] } },
        { "type": "hls", "id": "hls", "container": "fmp4",
          "drm": { "provider": "studio", "scheme": "cbcs", "rotate_s": 3600 } }
      ]
    }
  ]
}
```

`drm.providers[]` of type `static`:

| Field | Meaning |
| --- | --- |
| `id` | Provider id, unique. |
| `keys[]` | At least one content key: `key_id` (32 hex digits or a UUID) and `key` (32 hex digits, or an `${env:NAME}` reference). The API and the dashboard show a key as `***`; a form that sends `***` back keeps the stored key. |
| `pssh.widevine`, `pssh.playready` | The system-specific `pssh` data that the DRM service made for these keys (base64 of the data inside the `pssh` box: the `WidevinePsshData`, the PlayReady object). Needed by an output that signals that system. |

`drm` of an HLS (`container: "fmp4"`) or DASH output:

| Field | Meaning | Default |
| --- | --- | --- |
| `provider` | The key provider. | (required) |
| `scheme` | `cenc` (AES-128-CTR) or `cbcs` (AES-128-CBC, pattern 1:9). | `cenc` |
| `systems` | `clearkey`, `widevine`, `playready` (`fairplay` needs a provider that returns `skd://` key URIs, which the static provider cannot). | `["clearkey"]` |
| `rotate_s` | A new key every `rotate_s` seconds of media; needs a provider with more than one key. 0 keeps one key. | 0 |


Validation: an unknown provider, a system without the provider's `pssh` data, `fairplay`, a system listed
twice, HLS with TS segments and `drm` together with `encryption` are errors. A key id or key that is not 32 hex
digits and `pssh` data that is not base64 are errors. **The members of an ABR ladder (`variants`) must have the
same `drm`** (provider, scheme, systems, `rotate_s`): a member without it would be a clear rendition of a protected
ladder, so a mismatch is an error. Warnings: `rotate_s` with a single key, `clearkey` while the ClearKey endpoint is
off, the ClearKey endpoint without `http.trusted_proxies` or with an allow list beyond loopback (below), and
**every output of a protected stream that has no `drm`** (an HTTP-TS, UDP or SRT output, or an HLS output without
`drm`, gives the same pictures in the clear and is a way around the protection).

Keys are read when an output is built. A changed or removed provider (also a key that comes from a changed
`${env:...}` variable) restarts the HLS and DASH outputs that use it; the review of a config change lists their
streams. `settings.clearkey_licence` changes apply at once.

## What the packager does

- **Video** (H.264, HEVC) is encrypted per NAL unit (subsample encryption). The 4-byte length, the NAL unit header
  and the **slice header** stay clear; the rest of every slice NAL unit is protected. The slice header is measured
  bit-exact with the SPS and PPS of the track (H.264 7.3.3, H.265 7.3.6), on the payload without emulation
  prevention bytes, and rounded up to the byte: weighted prediction, reference list modification, memory management
  control operations, long-term references and field coding (H.264); reference picture sets in the SPS or the slice,
  long-term pictures, weight tables, tiles and wavefront entry points, the range extension and the slice segment
  header extension (HEVC). A slice whose header cannot be measured (H.264 slice groups or data partitioning, HEVC
  multi-layer, 3D or screen content extensions, broken data) keeps its first 1024 bytes clear. SEI and other
  non-VCL NAL units stay clear. With `cenc` the protected part is a whole number of 16-byte blocks; with `cbcs` one
  block in ten is encrypted (1:9) and the chain restarts with the constant IV at every subsample.
- **Many slices**: the `saiz` entry of a sample is one byte, so a sample has at most 40 subsamples with `cenc` (8-byte
  IVs) and 42 with `cbcs`. A picture with more slices keeps the slices beyond that in the clear. Both cases (an
  unmeasured header, a clear slice) are counted per output and logged once with a warning.
- AV1 is not packaged to CMAF by gammity, so it is not encrypted either.
- **Audio** is encrypted as whole samples (`cbcs`: whole 16-byte blocks, a partial last block stays clear; its
  pattern is written as 1:0, which means every block).
- **IVs**: `cenc` uses 8-byte per-sample IVs from one counter per packager (all its tracks share the key), starting at
  a random value of the output; an output whose random source fails is not built (no predictable IVs). `cbcs` uses a
  random constant IV per output.
- **Boxes**: the init segment has an `encv`/`enca` sample entry with `sinf` (`frma`, `schm`, `schi`/`tenc` with
  the key id) and the `pssh` boxes of the signalled systems (ClearKey: the W3C common format with the key id). Every
  fragment and every LL-HLS chunk has `senc`, `saiz` and `saio`, except `cbcs` audio without rotation, which has no
  auxiliary information (whole samples, constant IV).
- **Key rotation**: the key period of a segment is its start on the media timeline divided by `rotate_s`; period
  `p` uses key `p` modulo the number of keys. With rotation every fragment names its key in a `seig` sample group
  (`sbgp` + `sgpd`) and carries the `pssh` boxes of that key. The members of an ABR ladder share one timeline, so
  they change keys at the same segment.
- Low-latency HLS: every CMAF chunk is encrypted as it is made; the key tags of a segment come before its parts.

## Signalling

**DASH**: every adaptation set of an encrypted period gets

```xml
<ContentProtection schemeIdUri="urn:mpeg:dash:mp4protection:2011" value="cenc" cenc:default_KID="01234567-89ab-cdef-0123-456789abcdef"/>
<ContentProtection schemeIdUri="urn:uuid:e2719d58-a985-b3c9-781a-b030af78d30e" value="ClearKey1.0">
  <cenc:pssh>...</cenc:pssh>
  <dashif:laurl>clearkey?token=...</dashif:laurl>
</ContentProtection>
<ContentProtection schemeIdUri="urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed" value="Widevine"><cenc:pssh>...</cenc:pssh></ContentProtection>
<ContentProtection schemeIdUri="urn:uuid:9a04f079-9840-4286-ab92-e65be0885f95" value="MSPR 2.0"><cenc:pssh>...</cenc:pssh><mspr:pro>...</mspr:pro></ContentProtection>
```

With rotating keys the manifest names no key: no `cenc:default_KID` and no `cenc:pssh` (they would name only the
first key, and players such as Shaka then ignore the `pssh` boxes in the fragments). Players take each key from the
`pssh` of the fragments (Shaka: `drm.parseInbandPsshEnabled`).

The ClearKey licence URL is relative to the manifest and carries the client's query string (its token). Some
players resolve licence URLs against the page rather than the manifest: give them the licence URL in their own
configuration.

**HLS**: the media playlists get one `EXT-X-KEY` per system before the first segment and at every new key period,
the multivariant playlist the same lines as `EXT-X-SESSION-KEY`:

```
#EXT-X-KEY:METHOD=SAMPLE-AES-CTR,URI="drm/0123456789abcdef0123456789abcdef.key",KEYID=0x0123456789abcdef0123456789abcdef,KEYFORMAT="identity",KEYFORMATVERSIONS="1"
#EXT-X-KEY:METHOD=SAMPLE-AES-CTR,URI="data:text/plain;base64,...",KEYID=0x...,KEYFORMAT="urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed",KEYFORMATVERSIONS="1"
#EXT-X-KEY:METHOD=SAMPLE-AES-CTR,URI="data:text/plain;charset=UTF-16;base64,...",KEYID=0x...,KEYFORMAT="com.microsoft.playready",KEYFORMATVERSIONS="1"
```

`METHOD` is `SAMPLE-AES-CTR` for `cenc` and `SAMPLE-AES` for `cbcs`. With rotating keys every key period also gets
its own init segment, `{track}/init-{p}.mp4`, whose `tenc` and `pssh` name the key of that period, behind a new
`EXT-X-MAP` (no discontinuity: only the key id differs). Players that take the key id of an `identity` key from the
init segment (Shaka) follow the change that way.

## The ClearKey test endpoint

ClearKey hands the key to the player in the clear: it is for tests and for players under your control.
`settings.clearkey_licence` switches it on:

```json
{ "settings": { "clearkey_licence": { "allow": ["10.0.0.0/8"] } } }
```

Only outputs that signal `clearkey` answer: the keys of an output with only Widevine or PlayReady are never handed
out (`404`). Without `allow` only loopback clients get keys. Every request first passes the output's own access
check, as a segment does (a play token goes in the query string, as the manifest and the playlists write it); a
client outside the allow list, or any client while the endpoint is off, gets `403`.

> **Behind a reverse proxy**: the allow list sees the address after `http.trusted_proxies`. A proxy on the same host
> without an entry there makes every client look like loopback, so every client gets keys. List the proxy in
> `http.trusted_proxies` (validation warns while the list is empty).

- `POST {path}/clearkey`: a W3C ClearKey licence request (`{"kids": ["<base64url key id>"], "type": "temporary"}`)
  is answered with a JSON Web Key set of the requested keys that the output uses (`no-store`). Browsers send a CORS
  preflight first; it is answered.
- `GET {path}/drm/{key id}.key` (HLS): the 16 key bytes, the `identity` key format of the `EXT-X-KEY`.

### Checking an output by hand

```sh
# The protection boxes of a DASH init segment and a fragment
curl -s http://127.0.0.1:8000/dash/tv1/manifest.mpd | grep -A3 ContentProtection
# Decode a track with ffmpeg and the key
curl -s http://127.0.0.1:8000/dash/tv1/video_100/init.mp4 > v.mp4
curl -s http://127.0.0.1:8000/dash/tv1/video_100/101.m4s >> v.mp4
ffmpeg -decryption_key 00112233445566778899aabbccddeeff -i v.mp4 -f null -
# A licence from the ClearKey endpoint (loopback)
curl -s -d '{"kids":["ASNFZ4mrze8BI0VniavN7w"]}' http://127.0.0.1:8000/dash/tv1/clearkey
```

## Playing it in a browser (opt-in test)

`tests/drm-player` plays the outputs with Shaka Player (from npm, served by the test; no CDN) in Playwright's
Chromium (new headless mode), with the licences from the ClearKey endpoint: DASH with `cenc` and HLS-fMP4 with
`cbcs`, each with one key and with `rotate_s: 4` over two keys (ten seconds of media, so at least two key periods).
A case passes when Chromium decoded more than 200 pictures without an error, with ClearKey, after asking for every
key id it needed. A last case answers the licence with a wrong key and expects the decoder to fail, so the test
cannot pass on clear media. Chromium does not let a page read the pixels of a video with MediaKeys, so pictures are
not compared.

```sh
cd tests/drm-player
npm ci
npx playwright install chromium   # once; the same browser as the dashboard e2e
npx playwright test               # builds gammity, makes a 60 s source with ffmpeg, starts gammity
DRM_DEBUG=1 npx playwright test   # with Shaka's debug log of the DRM and licence steps
```

It needs ffmpeg (libx264, AAC) and takes about two minutes. It is not part of `cargo nextest`.

## Tests

- Known answers: AES-CTR and AES-CBC against NIST SP 800-38A (F.5.1, F.2.1), the 1:9 pattern block by block, and
  the `pssh` box against the example of the W3C common PSSH format.
- Slice headers: x264 (weighted prediction, B-pyramid with MMCO, list modification, several slices; interlaced
  CAVLC) and x265 (wavefront entry points, weighted prediction, several slices) fixtures in
  `tests/fixtures/slice_headers` are measured exactly as ffmpeg's `trace_headers` reads them (made by
  `scripts/gen-slice-header-fixtures.sh`); synthetic bitstreams cover long-term references and every MMCO,
  inter-predicted reference picture sets, long-term pictures, tiles and the header extension.
- Round trip: the fixtures (H.264/AAC, HEVC/AC-3/E-AC-3) are packaged twice, clear and encrypted (`cenc`, `cbcs`,
  with and without rotation, whole segments and LL-HLS chunks); every encrypted sample decrypts to the clear one,
  the boxes pass `mp4check` (`tenc`, `senc`/`saiz`/`saio`, `seig`), and no slice header falls back to the margin.
- An independent decryptor: ffmpeg (`-decryption_key`, when installed) decodes every encrypted track to the same
  frames as the clear one, and not with a wrong key.
- Golden tests of the MPD `ContentProtection` elements and the HLS key tags; an HTTP test of the DASH and HLS routes
  with the ClearKey endpoint behind a token policy.
- The browser test above.

Not covered: a byte comparison with files from an independent packager. Shaka Packager and Bento4 are not built
here and their binaries are not downloaded, so the hash comparison of the plan is skipped. The CENC specification's
sample-layout examples are not available in a form that can be derived locally; the NIST vectors, the W3C `pssh`
example, ffmpeg and Chromium's ClearKey CDM stand in for them.
