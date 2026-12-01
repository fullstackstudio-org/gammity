# DRM: common encryption of HLS and DASH

gammity can encrypt the CMAF segments of its HLS (fMP4) and DASH outputs with common encryption
(ISO/IEC 23001-7) and signal the protection in the manifest and the playlists. gammity encrypts; it never issues
licences. The keys come from a **key provider**: `static` (keys in the configuration), `cpix` (the key server of a
DRM service over CPIX 2.3 or SPEKE v2: BuyDRM KeyOS, Axinom, EZDRM, DRMtoday and others; Widevine, PlayReady and
FairPlay), `widevine` (the Widevine key API) or `playready` (a PlayReady key seed). See
[Key providers](#key-providers) and [BuyDRM setup](#buydrm-setup).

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
| `systems` | `clearkey` (static keys only), `widevine`, `playready`, `fairplay` (a `cpix` provider and `cbcs`). | `["clearkey"]` |
| `rotate_s` | A new key every `rotate_s` seconds of media (a static provider needs more than one key; a key server is asked for a new key per period). 0 keeps one key. | 0 |


Validation: an unknown provider, a system the provider cannot give (a static provider without its `pssh` data,
`fairplay` without a `cpix` provider or without `cbcs`, `clearkey` with anything but static keys), a system listed
twice, a key server address that is not `https://` (or carries credentials), a BuyDRM provider without `token`,
unknown placeholders in `content_id`, HLS with TS segments and `drm` together with `encryption` are errors. A key id or key that is not 32 hex
digits and `pssh` data that is not base64 are errors. **The members of an ABR ladder (`variants`) must have the
same `drm`** (provider, scheme, systems, `rotate_s`): a member without it would be a clear rendition of a protected
ladder, so a mismatch is an error. Warnings: `rotate_s` with a single key, `clearkey` while the ClearKey endpoint is
off, the ClearKey endpoint without `http.trusted_proxies` or with an allow list beyond loopback (below), and
**every output of a protected stream that has no `drm`** (an HTTP-TS, UDP or SRT output, or an HLS output without
`drm`, gives the same pictures in the clear and is a way around the protection).

Static keys are read when an output is built; key servers are asked as described under
[Key providers](#key-providers). A changed or removed provider (also a key or credential that comes from a changed
`${env:...}` variable) restarts the HLS and DASH outputs that use it; the review of a config change lists their
streams. `settings.clearkey_licence` changes apply at once.

## In the dashboard

Settings, **DRM** is the home of the key providers; nothing needs the raw config.

- **State**: a table of the providers with their type, state (`Answering`, `Failing`, `Not asked yet`,
  `Cannot be set up`), the last answer and the number of outputs that use them; Details shows the counters and
  every failure shows its last error under the row. The table asks `GET /api/v1/drm/providers` every few seconds
  and is for administrators.
- **Test**: the Test button of a row asks the provider once for a key (`POST /api/v1/drm/providers/{id}/test`) and
  shows whether a usable key came back, which systems' signalling data came with it, and how long it took (never
  the key). A key server has a FairPlay box next to it, because FairPlay needs `cbcs` and a FairPlay-enabled account.
  **Save & test** under the form saves the providers and tests each saved one.
- **Providers**: add one by type, the key server first. A new key server starts as `buydrm`: fill in the token (a
  secret; `***` stays as it is when you save without typing over it) and leave the url empty for BuyDRM's own, or
  name the url of another key server and pick the `speke` or `cpix` preset. The rest (TLS files for a private CA or
  mutual TLS, `timeout_s`, `retries`, `max_stale_s`, basic authentication, extra headers) is under **More options**.
  Static keys take the key ids, the keys and the `pssh` data of the systems you signal.
- **Outputs**: the drawer of an HLS or DASH output has **Encrypt with DRM**. Pick the provider, the scheme and the
  systems; only the systems that provider type can give are offered (static: ClearKey and the systems with `pssh`
  data; key server: Widevine, PlayReady and FairPlay; Widevine key API; PlayReady key seed). Rotation is the number of
  seconds per key (0 keeps one key). The block names a wrong combination as you type, with the same rules as the
  [validation](#configuration), and the messages of the server appear at the same fields when you save. An HLS
  output needs `container: "fmp4"` (the Container field sits next to the DRM block).
- **Fail closed**: an output that stopped because its provider gave no key shows **No DRM key (fail closed)** in the
  list of outputs and in its drawer, with the reason the server gives; it publishes nothing until the provider
  answers again (see [How keys are fetched](#how-keys-are-fetched)).

## Key providers

`static` keys are fine for tests and for a DRM service that was given the same keys by hand. With a DRM service
gammity asks the service's **key server** for the keys instead:

| Type | Talks to | Systems | Key ids made by |
| --- | --- | --- | --- |
| `cpix` | A CPIX 2.3 key server over HTTPS: `preset` `speke` (SPEKE v2), `buydrm` (BuyDRM KeyOS) or `cpix` (plain CPIX) | `widevine`, `playready`, `fairplay` | gammity |
| `widevine` | The Widevine Common Encryption key API (signed JSON requests) | `widevine` | Widevine |
| `playready` | Nothing: keys are derived from a PlayReady key seed | `playready` | gammity |

Vendors known to accept CPIX/SPEKE v2 requests (check the details with your vendor): BuyDRM KeyOS, Axinom DRM,
EZDRM, castLabs DRMtoday, PallyCon (DoveRunner), Irdeto, Verimatrix, Intertrust ExpressPlay and the AWS SPEKE
reference server. Most of them hand out Widevine, PlayReady and
FairPlay from one CPIX answer.

### How keys are fetched

- **Key periods follow the wall clock**: with a key provider, the key period of a segment is its program time in
  UTC seconds divided by `rotate_s` (without `rotate_s` there is one period, 0). A restart, a reload or another node
  never comes back to an earlier period, so a rotating key is never used again after its period.
- **Key ids** are made by gammity: the first 16 bytes of `SHA-256("gammity-drm-kid\0" provider "\0" content_id "\0"
  scheme "\0" rotate_s key_period)`. They are the same after a restart, for every output with the same content id,
  scheme and `rotate_s`, and on every node, so a key server that keeps its keys per key id answers the same key again
  (CPIX key servers do). A `cenc` and a `cbcs` output of one stream never share a key. Without `rotate_s` the key of a
  content id stays the same for good: rotate when the key must change.
- `content_id` (default `{stream}`) is what the key server sees as the content (its licence policies are usually set
  per content id); `{stream}` and `{output}` are replaced. Two outputs of **different streams** with the same content
  id at one provider would share keys (one licence would open both): the validation refuses that, and warns about a
  template without `{stream}`. For a stream that is transcoded itself (`streams[].transcode`) `{stream}` is the
  stream's id for every rendition, so the whole ladder is one content with the keys of the stream.
- **Ahead of time**: a background task asks for the key of the first key period before the output's first segment,
  and with `rotate_s` for the next two periods as soon as a period starts, so the packager never waits on the network.
  Outputs with the same provider, content id, scheme, systems and `rotate_s` share one cache and one request. Keys
  live in memory only (never on disk, never in the API, the logs or the metrics).
- **Failures**: every request has a timeout (`timeout_s`, default 10) and is retried after connection errors,
  timeouts, `408`, `429` and `5xx` (`retries`, default 2, with a growing pause). A refused credential (`401`, `403`) is
  not retried. Redirects are never followed and answers are limited to 1 MiB. After a failed round the task tries
  again with a growing pause (at most 30 s).
- **Stale keys**: when a new key period starts and its key is not there, the newest key the provider gave is used for
  it, but only while the provider's last answer is at most `max_stale_s` old (default 600). The period keeps that key
  for good (every output and every playlist agrees on it).
- **Fail closed**: past `max_stale_s`, or before the provider ever answered, there is no key and **the output publishes
  nothing**: the segment is dropped (never sent in the clear), the playlists and the manifest answer an error, and the
  output status is `failed` with the reason (the dashboard shows it), and the log has an error line. Before the
  provider's first answer, while it has not failed either, the output is `starting` instead. The first answer of the provider brings the output back.
- Only HTTPS (rustls): the system trust store, or `tls.ca` (a PEM file) for a private CA; `tls.cert` and `tls.key` add a
  client certificate (mutual TLS). Keys are taken in plain over TLS: a key server that encrypts the keys of its answer
  (CPIX document keys) is refused with a clear error.
- `GET /api/v1/drm/providers` shows every provider with its state (`idle`, `ok`, `error`, `invalid`), the last error,
  the last answer and counters; `POST /api/v1/drm/providers/{id}/test` asks the provider once for a key for the
  content id `gammity-test` and says whether a usable key and which signalling data came back (never the key). Both
  are for admins.

Common fields of `cpix` and `widevine`: `timeout_s`, `retries`, `max_stale_s`.

### `cpix`

```json
{ "id": "drm", "type": "cpix", "url": "https://kms.example.com/speke/v2",
  "content_id": "{stream}", "token": "${env:KMS_TOKEN}" }
```

| Field | Meaning | Default |
| --- | --- | --- |
| `preset` | `speke` (sends `X-Speke-Version: 2.0`), `buydrm`, or `cpix` (no SPEKE header). | `speke` |
| `url` | The key server endpoint, `https://` only. | the preset's (BuyDRM); required otherwise |
| `content_id` | Content id template (`{stream}`, `{output}`). | `{stream}` |
| `token` | BuyDRM: the `auth-token` query parameter; otherwise `Authorization: Bearer`. Secret (`***` in the API). | none |
| `username`, `password` | HTTP basic authentication. | none |
| `headers` | Extra headers (an API key, ...); values are secrets. | none |
| `tls` | `ca`, `cert`, `key`: PEM files (private CA, mutual TLS). | system trust store |

What gammity sends: a CPIX 2.3 document with one `ContentKey` (with `commonEncryptionScheme`) per key period, one
`DRMSystem` per key and signalled system (Widevine and PlayReady: `PSSH` and `ContentProtectionData`; FairPlay:
`URIExtXKey` and `HLSSignalingData`), with rotation a `ContentKeyPeriod` per key (`index` = the key period, UTC seconds divided by `rotate_s`) and
usage rules with a `KeyPeriodFilter`. What it takes from the answer: the key (`pskc:PlainValue`), `explicitIV` (with
`cbcs`: the constant IV of that key), the `pssh` boxes as they came (the MPD `cenc:pssh`, the init segment, the HLS
`data:` URIs; PlayReady's object also as `mspr:pro`), a `URIExtXKey` as the HLS key URI of its system, and for
FairPlay the `skd://` URI (`URIExtXKey`, or the URI of the `HLSSignalingData` line). A key URI goes into a quoted
playlist attribute, so it must be printable ASCII without `"`, at most 1 KiB, and `skd://` for FairPlay; an answer
with anything else (a line break, for example) is refused as a whole.

### `widevine`

```json
{ "id": "wv", "type": "widevine",
  "url": "https://license.uat.widevine.com/cenc/getcontentkey/widevine_test",
  "signer": "widevine_test", "signing_key": "${env:WV_KEY}", "signing_iv": "${env:WV_IV}" }
```

The request is signed as the key API defines it: AES-CBC (PKCS#7) of the SHA-1 of the request JSON with
`signing_key` (32 or 64 hex digits) and `signing_iv` (32 hex digits). Widevine makes the key ids; with `rotate_s` the
request names the crypto periods. The packager encrypts every track of an output with one key, so one track type is
asked for: `track_type` (`SD`, `HD`, `UHD1`, `UHD2`, `AUDIO`; default `SD`, which every device may decrypt). `policy`
names a licence policy. RSA request signing is not supported.

### `playready`

```json
{ "id": "pr", "type": "playready", "key_seed": "${env:PR_KEY_SEED}",
  "la_url": "https://playready.example.com/rightsmanager.asmx" }
```

The content key of a key id follows from the key seed (base64, at least 30 bytes) with the PlayReady key seed
algorithm, so the licence server derives the same key from the key id in the header. gammity writes the PlayReady
object itself: a `WRMHEADER` 4.0 (`AESCTR`, with the key checksum) for `cenc` or 4.3 (`AESCBC`) for `cbcs`, with the
key id and `la_url`. No network is involved, so `max_stale_s` does not apply. A PlayReady *key service* (keys from a
server) is a `cpix` provider.

### FairPlay

FairPlay works with a `cpix` provider and `scheme: "cbcs"` on HLS (fMP4): the media playlists get, per key period,

```
#EXT-X-KEY:METHOD=SAMPLE-AES,URI="skd://fps.example.com/key/1",KEYID=0x...,KEYFORMAT="com.apple.streamingkeydelivery",KEYFORMATVERSIONS="1"
```

with `IV=0x...` after the URI when the key server fixed an IV for the key, and the multivariant playlist the same as
`EXT-X-SESSION-KEY`. FairPlay has no `pssh` and no DASH signalling. The player needs the FairPlay certificate and the
licence URL of your DRM service (player configuration, not gammity's).

### Clear keys only from static providers

`clearkey` is only allowed with a `static` provider: the ClearKey endpoint would hand the keys of a DRM service to any
player in its allow list. The validation refuses it, and the endpoint never answers for an output that does not signal
ClearKey.

## BuyDRM setup

BuyDRM KeyOS hands out keys over its CPIX API (`https://cpix.keyos.com/api/v4/getKeysNoEncryption`) and authenticates
the request with a **JSON web token** (`auth-token`) that you make in the KeyOS account. The integration was built and
tested against a local fake key server that speaks the same CPIX dialect; the first run against a real KeyOS account
is a manual step. What you need from BuyDRM:

1. A KeyOS account with **CPIX key exchange** (packager integration) enabled, and the DRM systems you want
   (Widevine, PlayReady, FairPlay) switched on for it.
2. The **authentication token** for the CPIX API (a JSON web token, made as KeyOS describes with their public x509
   certificate). It goes into `token`, preferably as `${env:BUYDRM_TOKEN}`. It expires: make a new one in time.
3. The **endpoint**: leave `url` out for the default above, or set the address BuyDRM gave you.
4. Whether your account wants a **client certificate** (mutual TLS): if so, put the certificate and key (PEM) in
   files and name them in `tls.cert` and `tls.key`.
5. For FairPlay: the FairPlay certificate (`.cer`) and the licence server URL for the player. For Widevine and
   PlayReady: the KeyOS licence URLs and the `x-keyos-authorization` header the player sends with each licence
   request (your business logic makes it per viewer; gammity has nothing to do with licences).

```json
{
  "drm": {
    "providers": [
      { "id": "buydrm", "type": "cpix", "preset": "buydrm",
        "token": "${env:BUYDRM_TOKEN}", "content_id": "{stream}", "max_stale_s": 600 }
    ]
  },
  "streams": [
    { "id": "tv1", "outputs": [
      { "type": "dash", "id": "dash",
        "drm": { "provider": "buydrm", "systems": ["widevine", "playready"], "rotate_s": 3600 } },
      { "type": "hls", "id": "hls", "container": "fmp4",
        "drm": { "provider": "buydrm", "scheme": "cbcs", "systems": ["fairplay", "widevine", "playready"],
                 "rotate_s": 3600 } }
    ] }
  ]
}
```

Then check it:

```sh
export BUYDRM_TOKEN='eyJ...'        # in the environment of the gammity service
curl -s -u admin -X POST http://127.0.0.1:8000/api/v1/drm/providers/buydrm/test
# {"ok":true,"message":"the provider answered a usable key","duration_ms":180,
#  "key_id":"...","systems":["widevine","playready"]}
curl -s -u admin -X POST http://127.0.0.1:8000/api/v1/drm/providers/buydrm/test \
  -H 'content-type: application/json' -d '{"systems":["fairplay"]}'
curl -s -u admin http://127.0.0.1:8000/api/v1/drm/providers
curl -s http://127.0.0.1:8000/dash/tv1/manifest.mpd | grep -A3 ContentProtection
curl -s http://127.0.0.1:8000/hls/tv1/index.m3u8 | grep SESSION-KEY   # skd:// for FairPlay
```

A `401`/`403` in the test means the token is wrong or expired. Playback itself is the manual test: a player with the
KeyOS licence URLs (Shaka Player or the BuyDRM player for Widevine/PlayReady in Chrome and Edge, AVPlayer or Safari for
FairPlay) plays the outputs above. BuyDRM's own documentation is authoritative for the token and the licence
headers; the CPIX dialect gammity uses (an `id`/`contentId` attribute, one `DRMSystem` per key and system, plain keys)
follows the CPIX example BuyDRM publishes for packagers.

Not covered: encrypted key delivery (CPIX document keys), XML signatures on the CPIX request, Widevine RSA request
signing, and keys per track type (one key encrypts all tracks of an output).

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
- **Key rotation**: with static keys the key period of a segment is its start on the media timeline divided by
  `rotate_s`, and period `p` uses key `p` modulo the number of keys; with a key provider it is the segment's program
  time (UTC seconds) divided by `rotate_s`, one key per period. With rotation every fragment names its key in a `seig` sample group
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

## The archive

The DASH and HLS-fMP4 catch-up of a stream's archive is encrypted with the `drm` of its `dash` and its `hls` (fMP4)
output, with 16-byte per-sample `cenc` IVs and exact keys of past key periods; the clear forms of the archive (TS
catch-up, timeshift, exports) answer 403 `drm_protected` unless `streams[].dvr.allow_clear` is set. See
[DRM and the archive](dvr.md#drm-and-the-archive).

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
- Key providers (all against fake key servers on loopback, over HTTPS with a test CA, never the network):
  golden CPIX requests (one key; rotation with FairPlay), a response in the shape of the DASH-IF CPIX 2.3 examples
  (default namespace, whitespace in base64, a version 1 PlayReady `pssh`, FairPlay HLS signalling data), unusable
  answers (missing keys, a `pssh` of another system, encrypted keys, cut-short XML); SPEKE headers and bearer token,
  the BuyDRM `auth-token` over mutual TLS (and a refused handshake without the client certificate), no retry after
  `401`, retries after `503`, timeouts, refused redirects; rotation with keys fetched ahead, the stale limit, fail
  closed and recovery, a provider that never answered; the whole path from a configured BuyDRM provider to two
  outputs sharing one request, the provider status and the test action. The packager publishes no segment and no
  LL-HLS part of a key period without a key, and the ones it publishes decrypt. The Widevine signature is checked
  by decrypting it with an independent CBC decryptor; the PlayReady key seed algorithm against values computed with
  Python's `hashlib` from the specification's reference algorithm (no published test vector was found). Golden HLS
  playlists with FairPlay (`skd://`, `IV`), and an MPD golden with the provider's Widevine and PlayReady boxes.

Not covered: real Widevine, PlayReady and FairPlay playback (it needs a licence service: see
[BuyDRM setup](#buydrm-setup) for the manual test), and a byte comparison with files from an independent packager. Shaka Packager and Bento4 are not built
here and their binaries are not downloaded, so the hash comparison of the plan is skipped. The CENC specification's
sample-layout examples are not available in a form that can be derived locally; the NIST vectors, the W3C `pssh`
example, ffmpeg and Chromium's ClearKey CDM stand in for them.
