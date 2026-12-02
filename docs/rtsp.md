# RTSP: input (IP cameras) and playback

This page covers both directions: the `rtsp` input pulls from a camera or server, the `rtsp` output (with the
RTSP server of gammity) serves a stream to players, set-top boxes and recorders, see
[Playback](#playback-the-rtsp-output).

## The `rtsp` input

An `rtsp` input pulls a live stream from an RTSP server: an IP camera, an encoder or a media server. What
the server sends becomes an ordinary transport stream, so everything after the input works as for any
other source: processing, failover, HTTP-TS, HLS/DASH, UDP and SRT outputs, previews.

```json
{ "id": "cam1", "type": "rtsp", "url": "rtsp://192.0.2.10/Streaming/Channels/101",
  "username": "viewer", "password": "${env:CAM1_PASSWORD}" }
```

| Field | Default | Meaning |
|---|---|---|
| `url` | (required) | `rtsp://host[:554]/path` or `rtsps://host[:322]/path`. User info (`rtsp://user:pass@host/...`) works too and is hidden in the API and logs. |
| `username`, `password` | from the URL | Credentials for Basic or Digest authentication; they win over the user info of the URL. `password` is a secret (`${env:NAME}` allowed, redacted in `GET /config`). |
| `transport` | `tcp` | `tcp`: RTP interleaved in the RTSP connection (works through NAT and firewalls). `udp`: RTP/RTCP on a pair of local UDP ports; only packets from the server's address are accepted. |
| `tracks` | `all` | `all`, `video` or `audio`. |
| `user_agent` | `gammity/<version>` | `User-Agent` header (some cameras check it). |
| `timeout_s` | 10 | Seconds to wait for an RTSP response, and seconds without media before the session counts as lost. |
| `connect_timeout_s` | 5 | TCP (and TLS) connect timeout. |
| `reconnect_delay_s` | 2 | First wait before setting the session up again; doubles on repeated failures, up to 30 s. |
| `tls_verify` | `true` | Verify the certificate of an `rtsps://` server against the system roots. |

Astra-style options in the URL (`#ua=...&udp`) are described in [config-urls.md](config-urls.md#rtsp). The
default `initial_delay_s` of a stream with an RTSP input is 10 s, as in Astra.

## What happens on the wire

`OPTIONS`, `DESCRIBE` (up to 5 redirects are followed; credentials are not sent to a redirect target on another
host or port), one `SETUP` per track, `PLAY`, then keepalives at half
the session timeout (`GET_PARAMETER` when the server lists it, otherwise `OPTIONS`) and `TEARDOWN` when the input
stops. Authentication is Digest (RFC 7616: MD5 and SHA-256, with or without `qop=auth`) or Basic, whichever
the server offers (Digest preferred); credentials never appear in request lines or logs. A lost session (closed
connection, no media for `timeout_s`, `454 Session Not Found`, RTCP BYE) is set up again with backoff. With UDP,
gammity sends RTCP receiver reports every 5 s.

## Codecs

| RTP payload | Result |
|---|---|
| MPEG-TS (payload type 33, RFC 2250) | passed through unchanged; all other tracks of the session are ignored |
| H.264 (RFC 6184: single NAL, STAP-A, FU-A) | muxed into TS as stream type 0x1B |
| H.265 (RFC 7798: single NAL, AP, FU, with DONL when `sprop-max-don-diff` > 0) | muxed as stream type 0x24 |
| AAC (`mpeg4-generic`, RFC 3640 AAC-hbr/lbr) | muxed as ADTS, stream type 0x0F |
| G.711 (PCMA/PCMU), MJPEG, Opus, ONVIF metadata, ... | not received; logged once per session and counted |

For elementary streams gammity builds a single-program stream itself (program 1, PMT on PID 0x1000, video on
0x100, audio on 0x101):

- the first video and the first audio track are used; nothing is sent before the first keyframe;
- every keyframe gets an access unit delimiter, the parameter sets (from `sprop-parameter-sets` /
  `sprop-vps/sps/pps` or the last ones seen in band) and `random_access_indicator`; PAT and PMT are repeated
  before every keyframe and at least every 100 ms;
- PTS come from the RTP timestamps (unwrapped, on one 90 kHz timeline for all tracks; the RTCP sender reports
  align audio with video); DTS for streams with B-frames are derived with a three-frame reordering window;
- the PCR runs on the video PID, 800 ms behind the newest timestamp, at least every 30 ms, never backwards.

## Limits and safety

Input from the server is treated as hostile: message heads are limited to 16 KiB and 64 header lines, bodies (the
SDP) to 64 KiB, a video access unit to 16 MiB; malformed RTP, RTCP and SDP are dropped and counted, never a
panic. `rtsps://` cannot be combined with `transport: udp` (the media would bypass TLS).

## Testing

`cargo test -p gammity-input --test rtsp` runs the client against a scripted RTSP server: a redirect, Digest
authentication, MPEG-TS passthrough, H.264 + AAC (cut from the fixture) over TCP and UDP with exact lip sync,
a wrong password and hostile servers. `cargo test -p gammity-e2e --test rtsp` uses MediaMTX with ffmpeg as
publisher; see [testing.md](testing.md).

## Playback: the `rtsp` output

With the RTSP server switched on (`rtsp.listeners`), an output of type `rtsp` makes a stream playable at
`rtsp://host:port/<name>` (or `rtsps://` on a listener with TLS). The name is the output's `name`, else the stream
id.

```json
{
  "rtsp": { "listeners": [{ "bind": "0.0.0.0:8554" }] },
  "streams": [
    { "id": "news", "inputs": [ ... ],
      "outputs": [ { "type": "rtsp", "id": "rtsp", "max_clients": 50, "play": { "backend": "boxes" } } ] }
  ]
}
```

```sh
ffplay -rtsp_transport tcp 'rtsp://gammity.example:8554/news?token=TOKEN'
ffmpeg -rtsp_transport udp -i 'rtsp://gammity.example:8554/news' -c copy news.ts
```

### The server (`rtsp`)

| Field | Default | Meaning |
|---|---|---|
| `listeners[]` | none (server off) | `bind` (address and port, for example `0.0.0.0:8554`; 554 is the standard port and needs privileges) and optional `tls` (`cert`, `key`: the listener speaks RTSPS; certificates are reloaded when the files change). |
| `max_connections` | 256 | Connections at the same time over all listeners. |
| `max_connections_per_ip` | 16 | Connections at the same time from one IPv4 address or IPv6 /64. |
| `udp_port_min`, `udp_port_max` | 30000, 30999 | The UDP ports RTP over UDP is sent from: one even/odd pair per track of a player that asks for UDP. One IPv4 address or IPv6 /64 holds at most an eighth of the pairs (at least 4). Open them in the firewall for UDP players. |
| `session_timeout_s` | 60 | A session without a request or an RTCP report from the player for this long ends (a playing player with interleaved media also stays alive while its connection takes the media). |

A change of the `rtsp` section restarts only the RTSP server: its players reconnect, streams keep running.

### The output (`type: "rtsp"`)

| Field | Default | Meaning |
|---|---|---|
| `name` | the stream id | Path name; letters, digits, `.`, `_`, `-`; unique over all `rtsp` outputs. |
| `rendition` | the first rendition | Only for a stream that is [transcoded itself](transcoding.md): the rendition (or `source`) the output carries. The default path is still the stream id, so a second `rtsp` output on another rendition needs a `name` of its own (`news-sd`). |
| `max_clients` | unlimited | Players at the same time; one more gets `453 Not Enough Bandwidth`. |
| `play` | stream `play`, else `auth.play` | Access policy for the players (see below). |

### What a player gets

- `OPTIONS`, `DESCRIBE`, `SETUP`, `PLAY`, `PAUSE` (stops sending; `PLAY` resumes at the next keyframe),
  `GET_PARAMETER`/`SET_PARAMETER`/`OPTIONS` as keepalive, and `TEARDOWN`. `ANNOUNCE` and `RECORD` are refused (this
  server only plays). One session per connection; the session ends with the connection.
- The SDP of `DESCRIBE` comes from the stream itself: one track per media, controls `trackID=0` (video) and
  `trackID=N` (the N-th audio track). A stream that just started is waited for up to 5 s.
  - H.264 (RFC 6184, packetization mode 1, `profile-level-id`, `sprop-parameter-sets`) and H.265 (RFC 7798,
    `sprop-vps`/`sprop-sps`/`sprop-pps`); NAL units larger than a packet go as FU-A / FU fragments.
  - AAC as `mpeg4-generic` (RFC 3640, AAC-hbr, the AudioSpecificConfig in `config`), Opus (RFC 7587,
    `opus/48000/2`).
  - MPEG-2 video, MP2, AC-3 and E-AC-3 are not sent: a stream whose video is not H.264/H.265, or that has neither
    video nor AAC/Opus, gives the output status `unsupported_codec` and `503` to players. Audio tracks in other
    codecs are left out of the SDP. G.711 has a packetiser and an SDP form (`PCMU`/`PCMA`), but no transport stream
    type carries it, so it is never offered from a stream.
- `?tracks=` and `?alang=` pick tracks with the same syntax as the HTTP routes ([operations.md](operations.md)):
  `v1` the video, `aN` the N-th audio stream of the programme (counted over every audio stream of the PMT the
  output sends, as for HTTP-TS, so `a2` may name an MP2 stream that RTSP cannot carry), `alang=nld,eng` the audio in
  those languages; for example `?tracks=v1a2` or `?tracks=v1&alang=nld`. Only the named tracks RTSP can carry are
  described; a selection that names none (`t1`, `v2`, an AC-3 stream) gets `404`, a malformed one `400`, never every
  track. Without a selection a player gets the video and the first audio track RTSP can carry.
- Transport: RTP interleaved in the RTSP connection (`RTP/AVP/TCP`; the `interleaved=a-b` the player asks for when it
  is a pair `a`, `a+1` no other track uses, RTCP channels included, else the first free pair), or RTP over UDP
  (`RTP/AVP`, the player's `client_port`) from a port pair of the pool. UDP goes only to the address of the RTSP connection (a `destination`
  in the request is ignored); multicast is refused (`461`). A TLS connection takes only interleaved transport.
- Every player starts at the next video keyframe (at the first audio frame for a stream without video); a keyframe
  that does not carry its parameter sets gets them in front. RTP time stamps follow the presentation times of the
  stream, so audio and video stay in sync; RTCP sender reports (with NTP time and an SDES `CNAME`) go out every 5 s.
- When a set-up track changes under a playing player (the video codec, or an audio track's codec, sampling rate,
  channels, AudioSpecificConfig or place in the PMT; for example a failover to a backup with other AAC parameters, or
  a renumbered PMT), the session ends with the reason `stream_stopped` so the player describes the stream again.
  New parameter sets of the same video codec travel in band and change nothing.

### Access

Players are admitted at the first `DESCRIBE` (or `SETUP`) of a connection through the access policy with protocol
`rtsp`: the output's `play`, else the stream's `play`, else `auth.play` ([auth-backend.md](auth-backend.md)). The
backend sees:

- `?token=` of the URL as the token;
- `?user=&password=` of the URL, or RTSP **Basic** authentication (`rtsp://user:password@host/...` in most players),
  as the `user` and `password` query parameters, so a `static` backend's `users` and an `http` backend work as for
  HTTP.

A refusal for missing credentials answers `401` with `WWW-Authenticate: Basic realm="gammity"`, so a player asks for a
name and password. Digest authentication is not offered: the server would need the plain password, which a backend
does not hand out. `require: "user"` cannot be met (there is no dashboard login over RTSP). Unknown paths and refused
credentials count against the client network; after 5 within a minute it gets `404` for the rest of that minute.

For an output bound to a rendition of a stream that is transcoded itself, the policy is that of the output, else of
the stream the operator configured, and a backend, the session list, the session records and the log name that
stream (with the rendition in `rendition`), never the internal id of the rendition.

Every player is a session (protocol `rtsp`, peer info `rtsp/tcp`, `rtsp/udp` or `rtsps`) with its bytes, the user the
policy named and the query (secrets redacted); `max_duration` and re-checks of the backend apply, and the session can
be closed from the dashboard. A player that does not keep up is dropped with the reason `slow_consumer`: its frame
queue in gammity is full, its TCP connection took nothing for 5 s, or more than 4 MiB wait for it.

### Playback limits and safety

Requests are read with the same limits as the RTSP input (16 KiB heads, 64 header lines, 64 KiB bodies); a request
that breaks them gets `400`, nothing after it is read and the connection ends (as after `TEARDOWN`). URIs longer than
2 KiB, more than 32 query parameters or 8 transport specs are not looked at. Requests are only read while less than
64 KiB of answers wait for the client (2 MiB of answers and media for a playing player with interleaved media), so a
client that pipelines requests and reads nothing holds a bounded buffer and is closed once its connection takes
nothing for 5 s.

A connection must pass the admission (a successful `DESCRIBE` or `SETUP`) within 30 s of its accept (or
`session_timeout_s` when that is shorter) and within 32 requests, and must set a session up within
`session_timeout_s` of its accept; keepalives (`OPTIONS`, `GET_PARAMETER`) do not extend these deadlines, so idle
connections cannot hold the connection slots. Waits for the access backend and for the output end when the server
stops.

### Testing playback

`cargo test -p gammity-output --test rtsp` plays the fixtures through the server with a test client built on
`gammity-rtsp`: TCP and UDP, Basic and token credentials, Opus and H.265 descriptions, `tracks`/`alang`, an output on
a rendition, an unsupported stream and a slow consumer; the limits (pipelining without reading, garbage after a
parse error, `TEARDOWN`, admission deadline and request cap, connection limits, failure backoff), session timeouts
with and without RTCP, `PAUSE`/`PLAY`, the UDP port pool, `459` for a second path, redacted query secrets and a
changed audio track. On Linux, `ffprobe -rtsp_transport tcp rtsp://127.0.0.1:8554/<name>` (and `udp`) shows H.264 and AAC,
and `ffmpeg -rtsp_transport tcp -i rtsp://127.0.0.1:8554/<name> -t 30 -c copy out.ts` records without errors. `scripts/rtsp-e2e.sh`
(Linux, ffmpeg with libx264) runs all of that against a real `gammity run` with a generated source: TCP and UDP,
`tracks`/`alang`, token and Basic access, an output on a rendition of a stream transcoded inline (session list and
log name the stream), a 30 s recording and a slow consumer.

VLC (manual check): *Media > Open Network Stream*, `rtsp://host:8554/<name>`; for UDP leave the default, for TCP set
*Tools > Preferences > Input / Codecs > Live555 stream transport* to *RTP over RTSP (TCP)*. With Basic credentials
VLC asks for a name and password after the `401`.
