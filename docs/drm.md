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
digits and `pssh` data that is not base64 are errors. Warnings: `rotate_s` with a single key, `clearkey`
while the ClearKey endpoint is off, a ClearKey allow list beyond loopback, and **every output of a protected
stream that has no `drm`** (an HTTP-TS, UDP or SRT output, or an HLS output without `drm`, gives the same
pictures in the clear and is a way around the protection).

Keys are read when the output is built: a changed key or provider reaches an output when it restarts (change the
output, or restart the stream).

## What the packager does

- **Video** (H.264, HEVC) is encrypted per NAL unit (subsample encryption). The 4-byte length, the NAL unit header
  and the first 32 bytes of a slice (which hold the slice header of nearly every slice) stay clear; the rest of
  every slice NAL unit is protected. SEI and other non-VCL NAL units stay clear. With `cenc` the protected part is
  a whole number of 16-byte blocks; with `cbcs` one block in ten is encrypted (1:9) and the chain restarts with the
  constant IV at every subsample. A picture with more than 40 slices keeps the slices beyond what its `saiz`
  entry (one byte) can describe in the clear. AV1 is not packaged to CMAF by gammity, so it is not encrypted
  either.
- **Audio** is encrypted as whole samples (`cbcs`: whole 16-byte blocks, a partial last block stays clear).
- **IVs**: `cenc` uses 8-byte per-sample IVs from a counter that starts at a random value per track; `cbcs` uses a
  random constant IV per output.
- **Boxes**: the init segment has an `encv`/`enca` sample entry with `sinf` (`frma`, `schm`, `schi`/`tenc` with
  the key id) and the `pssh` boxes of the signalled systems (ClearKey: the W3C common format with the key id). Every
  fragment and every LL-HLS chunk has `senc`, `saiz` and `saio`.
- **Key rotation**: the key period of a segment is its start on the media timeline divided by `rotate_s`; period
  `p` uses key `p` modulo the number of keys. With rotation every fragment names its key in a `seig` sample group
  (`sbgp` + `sgpd`) and carries the `pssh` boxes of that key, the playlists get a new `EXT-X-KEY`, and the init
  segment's `tenc` names the key of the period the init segment was made in. The members of an ABR ladder share
  one timeline, so they change keys at the same segment (they must use the same provider).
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

`METHOD` is `SAMPLE-AES-CTR` for `cenc` and `SAMPLE-AES` for `cbcs`.

## The ClearKey test endpoint

ClearKey hands the key to the player in the clear: it is for tests and for players under your control.
`settings.clearkey_licence` switches it on:

```json
{ "settings": { "clearkey_licence": { "allow": ["10.0.0.0/8"] } } }
```

Without `allow` only loopback clients get keys. Every request first passes the output's own access check (as a
segment does); a client outside the allow list, or any client while the endpoint is off, gets `403`.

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

## Tests

- Known answers: AES-CTR and AES-CBC against NIST SP 800-38A (F.5.1, F.2.1), the 1:9 pattern block by block, and
  the `pssh` box against the example of the W3C common PSSH format.
- Round trip: the fixtures (H.264/AAC, HEVC/AC-3/E-AC-3) are packaged twice, clear and encrypted (`cenc`, `cbcs`,
  with and without rotation, whole segments and LL-HLS chunks); every encrypted sample decrypts to the clear one,
  and the boxes pass `mp4check` (`tenc`, `senc`/`saiz`/`saio`, `seig`).
- An independent decryptor: ffmpeg (`-decryption_key`, when installed) decodes every encrypted track to the same
  frames as the clear one, and not with a wrong key.
- Golden tests of the MPD `ContentProtection` elements and the HLS key tags; an HTTP test of the DASH and HLS
  routes with the ClearKey endpoint.

Not covered by the automated tests yet: playback in a browser with Shaka Player (ClearKey), and a comparison with
files from an independent packager (Shaka Packager, Bento4).
