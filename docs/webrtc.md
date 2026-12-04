# WebRTC playback (WHEP)

A `webrtc` output plays a stream in a browser with sub-second latency. Browsers (and players such as OBS,
GStreamer's `whepsrc` or ffmpeg's WHEP demuxer) use the standard WHEP signalling (draft-ietf-wish-whep): they `POST`
an SDP offer and get the answer back; the media then flow over WebRTC (ICE, DTLS-SRTP, RTP) on one UDP port of
gammity. Nothing is installed in the browser and no plugin is needed; the [embeddable player](operations.md#embeddable-player-and-track-selection)
plays it with `?mode=realtime`.

```json
{
  "webrtc": { "listen": "0.0.0.0:8189", "public_ips": ["203.0.113.10"] },
  "streams": [
    {
      "id": "news",
      "inputs": [{ "type": "udp", "id": "in", "address": "239.255.1.1", "port": 5000 }],
      "outputs": [
        { "type": "hls", "id": "hls" },
        { "type": "webrtc", "id": "rt" }
      ]
    }
  ]
}
```

Viewers open `http://host:8000/embed/news?mode=realtime`; a WHEP client uses `http://host:8000/webrtc/news/whep`
(or the short form `http://host:8000/whep/news`).

## The output

| Field | Default | Meaning |
|---|---|---|
| `path` | `/webrtc/{id}` | Base path of the output; the WHEP endpoint is `{path}/whep`. `{id}` is the stream id. |
| `max_clients` | unlimited | Most viewers of this output at the same time (`webrtc.max_sessions` applies as well). |
| `play` | the stream's | Access policy for the viewers of this output, see [Access](#access). |
| `rendition` | primary | On a stream with inline transcoding: the rendition the output sends, see [Codecs](#codecs). |
| `enabled`, `filter`, `stage`, `standby` | | As for every output ([outputs.md](outputs.md)). |

In the dashboard: stream, **Outputs**, **Add output**, **WebRTC (WHEP)**. The stream's **Overview** then lists the
WHEP address and the realtime player address.

## The server

One UDP port serves every viewer of every `webrtc` output. The server runs while at least one stream has an
enabled `webrtc` output; settings live under **Settings, Network, WebRTC server**.

| Field | Default | Meaning |
|---|---|---|
| `webrtc.listen` | `0.0.0.0:8189` | UDP address the media leave from and the viewers' ICE checks arrive at. `[::]:8189` takes IPv6 and IPv4 viewers. |
| `webrtc.public_ips` | none | Addresses announced to viewers as ICE host candidates, with the port of `listen`. |
| `webrtc.stun_server` | none | `host:port` of a STUN server gammity asks for the public address of its port (a server-reflexive candidate). |
| `webrtc.tcp_listen` | none | TCP address for ICE over TCP (RFC 6544), for viewers on networks that block UDP. See [ICE over TCP](#ice-over-tcp). |
| `webrtc.ice_servers` | none | STUN and TURN servers handed to the viewers. See [TURN](#turn). |
| `webrtc.max_sessions` | 512 | Most viewers at the same time over all outputs. |
| `webrtc.max_sessions_per_ip` | 16 | Most viewers at the same time from one client address. |

A change of the `webrtc` section restarts only the WebRTC server: its viewers are disconnected and reconnect, the
streams keep running (plan action `restart_webrtc_server`).

### Firewall

Open the UDP port of `listen` for incoming traffic (`8189/udp` by default), next to the HTTP port of the play
listener:

```sh
ufw allow 8189/udp
# or
firewall-cmd --permanent --add-port=8189/udp && firewall-cmd --reload
```

gammity uses one port for everything (no port range): viewers are told apart by their ICE credentials and their
address. Viewers do not need any open port: the browser starts every flow.

### Addresses and NAT

gammity is an ICE-lite server: it answers the browser's connectivity checks and never starts its own, so it must
announce an address the viewer can reach:

- **A machine with a public address**, or viewers on the same network: nothing to set. Without `public_ips`, the
  answer carries the address the viewer's own request reached (the address the routing table of the machine uses
  towards the viewer), with the port of `listen`.
- **Behind 1:1 NAT or a cloud instance with an elastic address** (AWS, GCP, Hetzner floating IP): set
  `public_ips` to the public address and forward the UDP port unchanged. gammity accepts the packets that arrive on
  its private address.
- **Behind a home or office router**: forward the UDP port to gammity with the same port number and set
  `public_ips`, or set `stun_server` when the public address changes (it must keep the port: most routers with a
  forwarded port do).
- **Several addresses**: bind `listen` to the address viewers use, so answers leave from that address.
- **Behind a reverse proxy**: only the HTTP signalling goes through the proxy; the media go to the UDP port
  directly. Set `http.trusted_proxies` so the viewer's real address is used for the access check.

Viewers behind firewalls that block UDP can still connect over [ICE over TCP](#ice-over-tcp) or a
[TURN](#turn) relay. Viewers that reach neither can play the HLS output.

### ICE over TCP

With `webrtc.tcp_listen` set (for example `"0.0.0.0:8189"` or `"0.0.0.0:443"` on a dedicated address), every
answer also carries passive TCP host candidates (RFC 6544) on that port, next to the UDP ones. Browsers try UDP
first and use TCP when UDP does not get through; the media are then framed per RFC 4571 on one TCP connection per
viewer. Open the TCP port in the firewall as well (`ufw allow 8189/tcp`).

- TCP adds latency when packets are lost (retransmission stalls the connection), so UDP stays the first choice.
- A connection must send a valid ICE check with the ufrag of an admitted viewer within 10 s or it is closed;
  frames are at most 4 KiB. Open connections are capped at `max_sessions * 2 + 16`.
- `public_ips` apply to the TCP candidates too, with the port of `tcp_listen`. The TCP port must not be one of the
  HTTP, RTMP or RTSP listeners.

### TURN

A TURN relay helps viewers whose network allows neither UDP nor a direct TCP connection to gammity (some
corporate networks only let TLS on port 443 out). gammity does not include a relay; it hands the viewers the
servers of `webrtc.ice_servers` and the player relays through them:

```json
"webrtc": {
  "listen": "0.0.0.0:8189",
  "ice_servers": [
    { "urls": ["stun:turn.example.net:3478"] },
    {
      "urls": ["turn:turn.example.net:3478?transport=udp", "turns:turn.example.net:443?transport=tcp"],
      "secret": "${env:TURN_SECRET}"
    }
  ]
}
```

| Field | Meaning |
|---|---|
| `urls` | `stun:`, `stuns:`, `turn:` or `turns:` URLs (RFC 7064/7065), optionally with `?transport=udp` or `tcp`. |
| `username`, `password` | Fixed TURN credentials, the same for every viewer. |
| `secret` | Shared secret of the TURN REST API (coturn `use-auth-secret` with `static-auth-secret`, eturnal `secret`): each viewer gets its own credentials, user name `<expiry>:<user>` and password `base64(HMAC-SHA1(secret, user name))`. The TURN server checks them without talking to gammity. Preferred over fixed credentials. |
| `credential_ttl_s` | How long credentials from `secret` stay valid. Default 86400 (one day), 60 to 604800. |

`password` and `secret` accept an `${env:NAME}` reference like every secret. A TURN server needs either
fixed credentials or a secret; STUN servers need neither.

The servers reach the player as `Link` headers (RFC 9725 section 4.6, which WHEP follows) on the `201` answer, and on
an `OPTIONS` request to the WHEP endpoint, so a player can configure its peer connection before it makes the
offer (the embeddable player does that):

```text
Link: <turn:turn.example.net:3478?transport=udp>; rel="ice-server"; username="1767225600:alice"; credential="..."; credential-type="password"
```

The `OPTIONS` answer goes through the access gate like an offer: a viewer the policy refuses gets a plain CORS
answer without servers, so TURN credentials are only handed to viewers that may play.

#### Testing with coturn

The Playwright spec `ui/e2e/webrtc-turn.spec.ts` proves playback through a real TURN server. It is opt-in and skipped
unless the environment names a server. It starts a gammity of its own whose `webrtc.ice_servers` is that server, loads
the embeddable player in Chromium with `iceTransportPolicy: "relay"` forced (no host, STUN or TCP path can carry the
media) and checks that video frames are decoded and that the selected ICE candidate pair is a `relay` candidate.

```sh
# On a Linux machine with a public or LAN address (coturn refuses loopback peers, so gammity must be reached on a
# real address). Ports and credentials are your own; nothing here belongs in a repository.
sudo apt install coturn && sudo systemctl disable --now coturn
cat > turn.conf <<EOF
listening-port=34780
listening-ip=<this machine's address>
relay-ip=<this machine's address>
min-port=49300
max-port=49399
fingerprint
lt-cred-mech
user=<user>:<password>
realm=gammity.test
no-tls
no-dtls
no-cli
EOF
turnserver -c turn.conf &

cd ui && npm ci && npx playwright install chromium
GAMMITY_E2E_TURN_URL='turn:<this machine's address>:34780?transport=udp' \
GAMMITY_E2E_TURN_USER=<user> GAMMITY_E2E_TURN_PASS=<password> \
  npx playwright test e2e/webrtc-turn.spec.ts
```

Use `GAMMITY_E2E_TURN_SECRET` instead of user and password to test the TURN REST API credentials (`secret`; start
coturn with `use-auth-secret` and `static-auth-secret=<secret>` instead of `lt-cred-mech` and `user=`).
`GAMMITY_E2E_TURN_HOST` overrides the address of the machine as the TURN server sees it (default: its first
non-loopback IPv4 address). The relay ports (`min-port` to `max-port`) must be open between the TURN server and gammity
when they are on different machines.

Why no embedded relay: a TURN server is a service of its own (allocations, permissions, relayed port ranges,
bandwidth accounting) and an open relay is easily abused. coturn and eturnal do it well, and a relay belongs
where the viewers' traffic may leave the network, often not on the headend. gammity itself already has a
reachable address (or `public_ips`), and ICE over TCP covers most networks that block UDP.

## Codecs

gammity does not transcode for WebRTC: the stream's own video is packetised as it is, H.264 per RFC 6184 (single
NAL units, STAP-A for the parameter sets, FU-A for large slices), H.265 per RFC 7798 and AV1 per the AV1 RTP
payload format, and its Opus audio is sent as it is (RFC 7587). Each viewer gets the stream's codec only when its
browser offers it.

| The stream has | Viewers get |
|---|---|
| H.264 video | the video. Every keyframe carries its SPS and PPS. |
| H.265 (HEVC) video | the video, when the browser offers H.265 (Safari 18 and later, Chrome and Edge with hardware decoding on some platforms). Every IRAP picture carries its VPS, SPS and PPS; Main and Main 10 are offered. A browser that does not offer H.265 is refused with `422`. |
| AV1 video | the video, when the browser offers AV1 (Chrome, Edge, Firefox; Safari on devices with AV1 hardware). Key frames carry the sequence header. The stream must carry AV1 as the AOM specification for MPEG-TS describes (stream type 0x06 with the `AV01` registration descriptor). A browser without AV1 is refused with `422`. |
| Opus audio | the audio (the first Opus track of the program). |
| AAC, MP2, AC-3 audio (no Opus) | the video without sound; the output notes `audio_unavailable` and logs it. Add an Opus audio track with [inline transcoding](transcoding.md) (codec `opus`) and point the output at that rendition with `rendition`. |
| MPEG-2 or other video | nothing: the output status is `unsupported_codec`. Add an H.264 rendition with inline transcoding and bind the output to it. |
| audio only (Opus) | the audio. |

**H.264 profiles.** gammity offers the browser the stream's own profile. Chrome, Edge and Safari decode Baseline,
Main and High; Firefox with its OpenH264 decoder decodes Constrained Baseline only. When the browser accepts no
profile as capable as the stream's, gammity sends it anyway and logs a warning: use a rendition with the
Constrained Baseline or Main profile for the widest reach.

**Which codec reaches whom.** H.264 plays in every browser; H.265 and AV1 save bandwidth but reach fewer viewers.
For the widest reach with an H.265 or AV1 source, add an H.264 rendition and give it a second `webrtc` output; the
embeddable player falls back to HLS after a `422` when the stream has an HLS output. When the stream's video codec
changes while viewers watch, they are disconnected and reconnect with the new codec.

**B-frames.** Browsers decode them, but their WebRTC jitter buffers are tuned for streams without, and some stutter.
The output logs `b_frames` once when it sees them; a rendition encoded without B-frames (`-bf 0`, the
`zerolatency` tune) plays smoothest.

**Interlaced video** is shown as it is (browsers do not deinterlace WebRTC video); deinterlace in a rendition.

## Latency and keyframes

- A viewer starts at a keyframe. gammity keeps the frames since the last IDR picture of each output; when the
  connection is up and that picture is at most 500 ms old, the viewer gets it at once (a picture right away), else
  the video starts at the stream's next IDR picture. A short GOP (1 to 2 s) gives a fast start; audio starts with
  the video.
- Frames leave the moment they leave the stream; the latency is the network's plus the browser's jitter buffer,
  typically 150 to 400 ms on a LAN.
- **PLI and FIR.** When the browser loses a picture it cannot repair with NACK retransmission (gammity keeps the
  last packets for that), it asks for a keyframe. gammity cannot make one (it does not encode), so the video of that
  viewer pauses until the stream's next IDR picture; audio goes on. A source with a short GOP recovers faster.
- Lost packets are retransmitted on NACK; RTCP sender reports carry the timing for lip sync.

## Access

The `POST` of the offer goes through the access gate like every play request: protocol `webrtc`, the stream and
output, the viewer's address, `User-Agent`, `?token=` of the WHEP address and the dashboard login of the browser.
Policies, tokens and backends work as for HLS ([auth-backend.md](auth-backend.md)): the embeddable player passes
its own `?token=` on to the WHEP address. A refused viewer gets the status and reason of the policy (`401`, `403`,
`429`) before any media flows. `max_duration` and the backend's re-checks end the session like any other.

Each viewer is a session with protocol `webrtc` in **Sessions** (address, `User-Agent`, user, bytes sent including
retransmissions, frames, start time); closing it there disconnects the viewer. When a viewer leaves, the log line
has its round-trip time, packet loss and keyframe requests.

## WHEP endpoints

| Request | Answer |
|---|---|
| `POST {path}/whep` or `/whep/{stream}`, `Content-Type: application/sdp`, body: the offer | `201 Created`, `Content-Type: application/sdp`, the answer, `Location: {path}/whep/{token}`, `ETag` |
| `DELETE {path}/whep/{token}` | `200`: the session ends (`404` when it is gone) |
| `OPTIONS` with `Access-Control-Request-Method` | `204`, CORS preflight (`Access-Control-Allow-Methods: POST, DELETE, OPTIONS`) |
| `OPTIONS` without it | `204` with the `Link` headers of `webrtc.ice_servers` for an admitted viewer (see [TURN](#turn)), `Cache-Control: no-store` |
| `PATCH` (trickle ICE, ICE restart) | `405`: gammity is ICE-lite; its answer carries all its candidates, so the client need not send its own |

Errors: `400` for an offer that is not SDP, is larger than 32 KiB, or accepts neither H.264 (packetization-mode 1)
nor Opus; `415` without `Content-Type: application/sdp`; `422` when the offer has video but not the stream's video codec (an
H.265 or AV1 stream to a browser without it); `429` over `max_sessions_per_ip`; `503` with
`Retry-After` over `max_clients` or `max_sessions`, while the stream's codecs cannot be sent, or when the WebRTC
server is not running. Every WHEP response carries `Access-Control-Allow-Origin: *` like the HLS responses, so a
player on another site can use the endpoint (access is still decided by the policy and its tokens).

A WHEP client must offer to receive (`recvonly`) video and/or audio. Clients that wait for ICE gathering before they `POST` (as the embeddable player does) and clients
that trickle (whose `PATCH` is refused) both work, since gammity learns the viewer's address from its checks.

```sh
# A quick test from the command line with GStreamer (gst-plugins-rs):
gst-launch-1.0 whepsrc whep-endpoint=http://host:8000/webrtc/news/whep ! decodebin ! autovideosink
```

## Cluster

On a node with the `balancer` role, `/lb/webrtc/{stream}/whep` (and `/lb/whep/{stream}`) redirect the offer with
`307` (method and body kept) to a delivery node, which answers it; the session URL and the media then belong to
that node. Each delivery node needs its own reachable UDP port and `public_ips`. See [cluster.md](cluster.md).

## Security

- The UDP port only creates state for viewers whose offer was admitted: a STUN request with an unknown ICE ufrag,
  and any other datagram from an unknown address, is dropped without a trace. ICE credentials are random per
  session (64-bit ufrag, 128-bit password), and every check is verified with them.
- DTLS 1.2/1.3 with a self-signed ECDSA P-256 certificate made per process; its fingerprint is in every answer.
  SRTP with AES-GCM or AES-CM. All of it is pure Rust (str0m with the dimpl DTLS stack and RustCrypto): no
  OpenSSL.
- The session URL holds a random 128-bit token; knowing it is what allows the `DELETE`.
- Offers are bounded: 32 KiB, 2000 lines, 16 media sections.
- TCP connections must authenticate with a valid ICE check within 10 s; unknown ufrags close the connection.
- TURN secrets never leave gammity: viewers get credentials derived from them that expire after
  `credential_ttl_s`, only after the access gate admitted them. The `Link` headers are sent with `no-store`.
