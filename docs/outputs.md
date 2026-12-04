# Outputs

Every stream sends its processed transport stream to its `outputs`. The output types and their fields are in the
schema (`schema/gammity.schema.json`) and in the dashboard; this page covers what applies to all of them. RIST outputs
(and inputs) have their own page: [rist.md](rist.md).

## Component filters

Per output you decide which components of the stream travel on, **by type**: the EPG, ad markers, teletext, an audio
language, the clock tables. A filter follows the PMT, so when the provider moves a component to another PID the filter
still applies. (`processing.drop_pids` and `processing.keep_pids` act on the stream itself, for every output alike, and
also take PID numbers.)

```json
{ "type": "udp", "id": "headend", "address": "239.255.10.1", "port": 1234,
  "filter": { "drop": ["eit_schedule", "scte35", "audio:eng"] } }
```

```json
{ "type": "http_ts", "id": "lean", "filter": { "keep": ["video", "audio:nld", "sdt", "eit_pf"] } }
```

- `drop` removes the listed components; `keep` removes everything that is not listed. Use one of the two. The PAT, the
  PMT and the PCR always pass. With `keep` this includes the tables: list `sdt`, `eit_pf`, `tdt`, ... to keep them.
- A filter only removes, it never adds. It is applied after the stream's processing, so it cannot bring back what the
  processing removed, and before what the output adds itself: subtitles inserted with `subtitles.insert` and BISS
  scrambling (`scramble`) come after the filter, so a filter that drops `subtitle` does not remove an inserted
  subtitle stream, and `ca` does not touch what the scrambler adds.
- `filter` exists on every output that carries a transport stream: `udp` (and RTP), `srt`, `http_ts`, `hls`,
  `dash`, `rtmp`, `rtsp`, `webrtc`, `icecast` (before the audio is taken out), `http_push`, `modulator` and `link`. On a `preview` it is
  an error.

### The components

| Component | What it is |
|---|---|
| `video`, `audio`, `subtitle`, `teletext` | Every stream of that kind. |
| `audio:<lang>`, `subtitle:<lang>` | Streams of that kind in a language (ISO 639-2, lowercase: `audio:nld`). |
| `audio#<n>` | The n-th audio stream of the PMT the output sees, counted from 0. |
| `scte35` | SCTE-35 ad markers (stream type `0x86`). |
| `data` | Every other private data stream. |
| `codec:<name>` | Streams of one codec (`codec:ac3`, `codec:hevc`, ...). |
| `<a> \| <b>` | [Fallbacks](pid-selectors.md#fallbacks) of stream selectors: the first alternative that matches a stream is used (`audio:nld \| audio#0`). |
| `eit` | Both EIT kinds: `eit_pf` (present/following, tables 0x4E/0x4F) and `eit_schedule` (0x50..0x6F). |
| `sdt` | The SDT (actual and other). A BAT on the same PID stays. |
| `nit` | The NIT, and the network entry of the PAT. |
| `tdt`, `tot` | The time and date table and the time offset table. |
| `ca` | Conditional access: the CAT, the ECM and EMM PIDs and every CA descriptor in the PMT (`cat` is another name). |

PID numbers, `pmt` and `pcr` are refused: a filter selects by type.

### What the filter keeps consistent

- The PMT loses the removed streams. When the last SCTE-35 stream goes, the program's `CUEI` registration descriptor
  goes with it. With `ca` removed the PMT carries no CA descriptor.
- When a removed stream carries the PCR (for example the video), the PCR keeps flowing on its PID as adaptation-only
  packets, so the program keeps its clock. Removing the video is allowed but warned about.
- The SDT keeps its services but clears `EIT_present_following_flag` or `EIT_schedule_flag` when that EIT kind is
  removed, so a receiver does not wait for it.
- EIT p/f and schedule, TDT and TOT are removed section by section; the other tables on their PIDs stay.
- A rewritten table gets a new version (its input version plus a fixed step that depends on the filter) and a new CRC;
  its repetitions are identical. A table the filter does not change passes byte for byte, and a chunk that holds
  nothing the filter touches is passed on without a copy.
- A filter that removes streams waits for the PMT before it lets an elementary stream through (at most 2 s), so a
  removed stream does not leak at the start of a connection. The EMM PIDs are only known once the CAT has been seen:
  with `ca` removed, EMM packets that arrive before the first CAT can pass (the stream normally sends the CAT right
  after the PAT and PMT).
- With `keep`, a kept `ca` keeps the CAT, the ECM PIDs (from the CA descriptors of the PMT) and the EMM PIDs (from the
  CAT), although no program lists them as streams.
- A program whose PMT the filter changed once is rewritten from then on, also when a later PMT version needs no
  change, so a rewritten version never collides with an input version. Several programs on one PMT PID (an MPTS)
  are kept apart.
- A filtered PID that is rewritten section by section (EIT, SDT, TDT/TOT on a partial filter, the PMT, the PAT
  without NIT) starts every section in a new packet. Where the input packed several small sections into one packet,
  the output uses a few more packets: on a CBR multiplex output this is a little more of the budget for SI (at most
  one packet per section and repetition).

Changing an output's filter restarts that output only. On the link the filter of the `link` output and of every peer
apply too, see [link.md](link.md#component-filters); for the cluster see [cluster.md](cluster.md#component-filters).

### Validation

- `keep` and `drop` together: error.
- An unknown component (or a PID number): the config does not load, with the list of valid names.
- A filter on a `preview` output: error.
- A filter that removes the video of a transport stream (or keeps no video): warning.
- A component listed twice: warning.

### The dashboard

On a stream's **Outputs** tab the panel **Forward downstream** has one row per component kind (EPG present/following,
EPG schedule, ad markers, teletext, subtitles, audio and subtitle languages, CA, time, NIT) and one column per
output, the cluster and every link peer. A checkbox per output and for the cluster edits that filter (only `drop`
filters are edited there; a `keep` filter shows as such and is edited in the output's form). The link columns show
what each peer gets: the stream's processing, the `link` output's filter and the peer's own filter together. As
always, nothing is written before the review dialog.

## Track selection per viewer

Next to the output's `filter`, which applies to everyone, a viewer can ask for some streams only: `?tracks=v1a2` and
`?alang=nld` on an HTTP-TS, HLS (TS segments) or DVR request, or in the stream id of a caller of an `srt` listener
output (`#!::r=news,tracks=v1a2` or `tracks=v1a2&alang=nld`). The numbers count over what the output sends, after its
`filter`. An `srt` output in caller mode has no viewer to ask: its `filter` decides. See
[track-selection.md](track-selection.md).

## Outputs of a stream that is transcoded itself

A stream with a `transcode` section ([transcoding.md](transcoding.md#two-ways-to-transcode)) sends its first
rendition to its outputs, and every output can pick another picture with `rendition`:

```json
{ "type": "hls", "id": "hls" }
{ "type": "udp", "id": "headend", "address": "239.255.20.1", "port": 5000 }
{ "type": "srt", "id": "contribution", "mode": "listener", "port": 9101, "rendition": "sd" }
{ "type": "http_ts", "id": "original", "rendition": "source", "path": "/play/news-original" }
```

- Without `rendition`, an `hls` or `dash` output is the **adaptive ladder** of all renditions, and every other type
  sends the **first rendition**. A TS output never carries several renditions as one multiplex.
- `rendition: "<id>"` sends that rendition only; `rendition: "source"` sends the stream before the transcoder,
  untranscoded.
- An output on the first rendition keeps the address it had before transcoding. An output bound to another rendition
  or to the source gets the address with the part in it (`/play/news~sd`) unless it has a `path` of its own.
- `variants` is an error on such a stream: the ladder is automatic.
- A `link` output shares the first rendition (or the source); a peer that needs the whole ladder transcodes itself.

The Outputs tab of the stream has a **Rendition** choice per output and shows the address each gets
([dashboard.md](dashboard.md#the-stream-page)).

## Stream info JSON

`/{stream}/media_info.json` and `/{stream}/recording_status.json` describe the tracks and the archive of a stream in
Flussonic's shape; see [stream-info-json.md](stream-info-json.md).

## Many SRT outputs on one port

An `srt` output in listener mode can serve its callers on the **shared SRT port** of the server instead of a port of
its own, as Flussonic does: one UDP port (default **8891**, next to the link's 8890) for every such output, and the
caller picks the stream with its SRT stream id.

```json
{ "srt": { "port": 8891 },
  "streams": [
    { "id": "npo1", "outputs": [{ "type": "srt", "id": "srt", "mode": "listener", "shared": true }] },
    { "id": "npo2", "outputs": [{ "type": "srt", "id": "srt", "mode": "listener", "shared": true,
                                  "passphrase": "${env:NPO2_SRT_PASS}" }] } ] }
```

A caller opens `srt://server:8891?streamid=#!::r=npo1` (or just `streamid=npo1`); `u`, `a`, `tracks` and `alang` in the
stream id work as on an own port. Each output keeps its own passphrase, latency, `max_clients`, `play` policy and
filter; a caller of an unknown stream is refused with SRT reject code 1404. New SRT outputs made in the dashboard use
the shared port; outputs with a `port` work exactly as before. Adding, changing or removing an output never restarts
the shared listener or touches the callers of other outputs. See [srt-shared-port.md](srt-shared-port.md).

## SRT bonding

An `srt` output can push over (caller) or serve on (listener) two or more network paths at once: `broadcast` sends
every packet over every path, `backup` keeps standby paths for when the main path fails. Not on the shared SRT port.
See [srt-bonding.md](srt-bonding.md).

## SRT listener addresses

An `srt` output in `listener` mode with `"interface": "eth0"` (a name, no `host`) listens on **all IPv4 addresses
of the interface**, on the same port; a caller can connect on any of them. This is how Astra's
`srt://eth0@:9101` behaves. `max_clients` counts over all addresses together. The addresses are resolved when the
output (re)starts; the output's status shows them ("Listening on", `listening` in `GET /api/v1/streams/{id}`) and the
"SRT output listening on" log line lists them. IPv6 addresses are bound only on request (see below). To listen on a single address, set
`host` to that address or put the IP address in `interface`. Callers (mode `caller`) bind one source address:
the first IPv4 address of the interface.

### IPv6

By default an interface name binds its IPv4 addresses only, so a listener that works today does not change. Two
settings (under More options) add IPv6:

| Setting | Default | Meaning |
|---|---|---|
| `ip_version` | `v4` | `v4`: the IPv4 addresses of the interface. `v6`: its global IPv6 addresses (a `2001:db8::` address, or a ULA). `both`: all of them, on the same port. With `both`, an interface without IPv6 just binds its IPv4 addresses; with `v6` it is an error. |
| `link_local` | `false` | Also bind the link-local address (`fe80::`) of the interface, with the interface as its scope. Needs `ip_version` `v6` or `both`. A caller must then connect to the scoped address (`fe80::1%eth0`). |

The status and the "listening" log line show the bound addresses, IPv6 ones in brackets (`[2001:db8::10]:9101`,
`[fe80::1%2]:9101`; after the `%` is the interface index). Both settings only apply to an interface **name**: a `host`
or an IP address in `interface` pins that one address, IPv4 or IPv6 (`"host": "::1"`). They are ignored in `caller`
mode. On a bonded listener every path with an interface name follows the `ip_version` and `link_local` of the input
or output.

## Address and credentials from your own service

A push output can ask your own service for its destination and credentials every time it connects, so that stream
keys, SRT passphrases and temporary upload credentials stay in a vault and rotate without a config change. Add a
`resolve` binding to an `output_resolve` endpoint:

| Output | Where | What the hook can set |
|---|---|---|
| `rtmp`, `mode: "push"` | `resolve` | `url`, `key` |
| `srt`, `mode: "caller"`, not bonded | `resolve` | `url` (`srt://host:port`), `streamid`, `passphrase` |
| `http_push` | `resolve` | `url`, `headers`, `auth` |
| `hls`, `dash` with `push` | `push.resolve` | `url`, `headers`, `auth` |

Listeners, bonded SRT outputs and the other output types take no `resolve`. The configured address and credentials
remain required: they are the fallback and the host that answers are checked against. By default a hook cannot move an
output to another host. See [hooks-output-resolve.md](hooks-output-resolve.md) for the request, the answer, the checks
and examples, and [push.md](push.md#address-and-credentials-from-your-own-service) for HLS, DASH and `http_push`.