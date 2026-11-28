# RTSP input (IP cameras)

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
