# RIST inputs and outputs

RIST (Reliable Internet Stream Transport, VSF TR-06) carries a transport stream over UDP and repairs packet loss with
retransmissions, like SRT. It is common between broadcast encoders, decoders and contribution services. gammity speaks
RIST through **librist** (VideoLAN), built into the binary; there is nothing to install.

A `rist` **input** receives a stream, a `rist` **output** sends one. Both work as **caller** (connect to the other side)
or **listener** (wait for the other side), with the simple, main or advanced profile, optional PSK encryption, SRP
authentication with a user name and password, a publish access policy for inputs, and several paths for bonding or
redundancy.

## Quick start

Receive a stream that an encoder sends to port 6000 of this server, encrypted with a passphrase:

```json
{ "id": "feed1",
  "inputs": [{ "type": "rist", "id": "main", "mode": "listener", "port": 6000,
               "secret": "${env:FEED1_RIST_SECRET}" }],
  "outputs": [{ "type": "http_ts", "id": "web" }] }
```

Send a stream to a receiver at `203.0.113.20:7000`:

```json
{ "type": "rist", "id": "contrib", "mode": "caller", "host": "203.0.113.20", "port": 7000,
  "secret": "${env:CONTRIB_RIST_SECRET}" }
```

The same with librist's own tools on the other side (useful for a first test):

```sh
# what the input above receives
ristsender -p 1 -i 'udp://@127.0.0.1:5000' -o 'rist://gammity.example.net:6000?secret=<passphrase>&aes-type=128'
# what the output above sends
ristreceiver -p 1 -i 'rist://@0.0.0.0:7000?secret=<passphrase>&aes-type=128' -o 'udp://127.0.0.1:5001'
```

Require a user name and password (SRP) from the sender, and let only one network publish:

```json
{ "type": "rist", "id": "main", "mode": "listener", "port": 6000,
  "users": [{ "username": "studio1", "password": "${env:STUDIO1_RIST_PASSWORD}" }],
  "publish": { "allow": ["203.0.113.0/24"] } }
```

and the sender (a gammity output, or `ristsender ... 'rist://gammity.example.net:6000?username=studio1&password=...'`):

```json
{ "type": "rist", "id": "contrib", "mode": "caller", "host": "gammity.example.net", "port": 6000,
  "username": "studio1", "password": "${env:STUDIO1_RIST_PASSWORD}" }
```

In the dashboard: *Add input*, card **RIST**; for outputs *Add output*, **RIST**. Mode, host, port, profile, passphrase,
SRP user name and password, SRP users, recovery buffer and (inputs) the publish policy are on the form; key length,
interface, bandwidth, CNAME and further paths are under *More options*. Passwords and passphrases show as `***`.

## Settings

| Key | Default | Meaning |
|---|---|---|
| `mode` | (required) | `caller` connects to `host:port`; `listener` binds `port` and waits. RIST data flows from the sender to the receiver either way: a listening output waits for receivers to connect. |
| `host` | all IPv4 addresses (listener) | Caller: the remote host. Listener: the local address to bind, or a multicast group to join. |
| `port` | (required) | Caller: remote port. Listener: local port. **Even** for the simple profile (RTCP uses the next port). |
| `interface` | | A name (`eth1`) or address. Caller: the socket is bound to it. Listener without `host`: binds the interface's IPv4 address. Listener with a multicast `host`: the group is joined on it. |
| `profile` | `main` | `simple` (TR-06-1), `main` (TR-06-2) or `advanced` (TR-06-3). Both sides must use the same. |
| `buffer_ms` | 1000 | The recovery buffer: how long a lost packet may take to arrive again, and how long the sender keeps packets for that. Use about 4 to 8 times the round-trip time, and the same value on both sides. 50 to 30000. It adds this much delay. |
| `secret` | | Pre-shared passphrase for AES encryption (main and advanced profile), 1 to 127 bytes without `&`. Use `${env:NAME}` to keep it out of the file. Redacted in the API like every secret. |
| `aes` | `"128"` | Key length with `secret`: `"128"` or `"256"`. Must match the other side. |
| `username`, `password` | | SRP credentials (main and advanced profile), see [Authentication](#authentication-srp). A caller presents them; a listener without `users` accepts exactly this user. Both or neither; 1 to 255 bytes. `password` is redacted like `secret`. |
| `users` | | `[{ "username", "password" }]`: the accounts a listener accepts with SRP (at most 64; usernames unique). Not together with `username`. |
| `srp_compat` | `false` | Talk SRP to librist older than 0.2.16 (for example the 0.2.11 `ristsender`/`ristreceiver` and TSDuck of Debian and Ubuntu), which use an unpadded wire format. Set it on the gammity side when the other end is such a version (those tools have no option for it: they always use this format); leave it off against librist 0.2.16 or newer, and between gammity instances. Needs SRP credentials. |
| `publish` | `auth.publish` | Input only: the access policy for senders, see [Publish access](#publish-access). |
| `bandwidth_kbps` | 100000 | Output: the ceiling of payload plus retransmissions per path. Input: the ceiling of the return traffic. Set it well above the stream's bitrate, or lost packets cannot be resent. |
| `cname` | | The name this side gives in its RTCP reports. |
| `weight` | 0 | Output with `peers`: the weight of the main path (see below). |
| `peers` | | Further paths: `[{ "mode", "host", "port", "interface", "weight" }]`; `mode` defaults to that of the input or output. At most 7. |

An input also has the usual `enabled`, `pnr`, `priority`, `timeout_s` and `descramble`; an output `filter`, `stage`,
`rendition` and `standby`. A `rist` output may also be an output of a [multiplex](multiplex.md).

### Profiles

- **simple**: RTP over UDP, NACKs over RTCP on the next port. No encryption, one stream per port pair. Works with
  every RIST device; use it when the other side has nothing else.
- **main**: a GRE tunnel over a single UDP port (easier through firewalls and NAT), keep-alives, PSK encryption and
  several paths. The default.
- **advanced**: main with the advanced framing (32-bit sequence numbers for very high bitrates or long buffers). Only
  when the other side asks for it.

### Bonding and redundancy

With `peers` a context has more than one path, for example over two internet lines:

```json
{ "type": "rist", "id": "contrib", "mode": "caller", "host": "203.0.113.20", "port": 7000,
  "peers": [{ "host": "198.51.100.20", "port": 7000, "interface": "eth1" }] }
```

- An **output** sends every packet over each path with weight 0 (redundancy: either line may fail without a gap). Paths
  with a weight above 0 share the packets in that ratio (bonding: the bitrate is spread over the lines).
- An **input** merges what arrives on all its paths: duplicates are dropped and a packet missing on one path is taken
  from another.

## Authentication (SRP)

With the main or advanced profile a sender can prove a user name and password with **SRP** (SRP-6a, RIST's EAP
authentication). The password never crosses the network, and an eavesdropper cannot replay what it sees. A listener
only accepts a sender after it authenticated; a wrong password, an unknown user or no credentials at all deliver
nothing (librist logs `Authentication failed` in the target `gammity::rist`).

- A **caller** (input or output) sets `username` and `password`.
- A **listener** sets `users` (several accounts) or `username` and `password` (one account).
- SRP proves who the sender is. To encrypt the payload as well, set `secret` (and `aes`) on both sides: the two
  combine.
- The passwords are only used when the input or output starts: gammity derives a salted verifier from each and keeps
  that, not the password. Change them by editing the config; the input restarts. `${env:NAME}` references work.
- The simple profile has no authentication; the config is refused with it.
- **Older librist** (before 0.2.16, which includes the 0.2.11 tools shipped by Debian and Ubuntu) uses an SRP format
  that is not RFC 5054 / TR-06-2 compliant, and a plain connection to it fails with `Authentication failed`. Set
  `srp_compat: true` on the gammity side; the old tool needs nothing (it has no such option). The two gammity ends,
  or gammity and librist 0.2.16 or newer, must not use it unless both do. Prefer upgrading the old side: the
  compatibility format is only for the transition. In the tests a librist 0.2.11 sender or receiver that *calls* a gammity
  listener worked; gammity as the *caller* towards a 0.2.11 listener authenticates but does not deliver reliably (the old
  side cannot follow the periodic re-authentication of current librist). Use gammity as the listener in that setup.

## Publish access

A listening RIST input checks its senders with the same access policy as SRT and RTMP publishers: the input's
`publish` (else `auth.publish`) with `allow` / `deny` networks and a `backend`. The request has protocol
`rist_publish`, `output` is the input id, `ip` the sender's address and, when SRP is used, `user` the user name it
authenticated with (see [auth-backend.md](auth-backend.md)). An HTTP backend can, for example, accept only the user
names it knows, or only from some networks.

The check runs when the sender has connected (and authenticated), because that is the first moment librist names it.
Until the answer arrives, and for good when it is a refusal, the sender's data is dropped; a refused sender stays
connected at the protocol level (librist cannot refuse after its handshake) and appears in the log
(`RIST sender 192.0.2.7:51000 refused by the access policy: address not allowed`), in the input status while no data
flows, and in `rejected` of the input. A policy that re-checks (`recheck_s`) or limits the duration drops the sender
when it later refuses. Use `secret` and SRP to keep strangers from being heard at all; the policy decides who among
the authenticated senders may publish.

## Status and statistics

The input and output status shows the link next to the usual figures: connected **peers**, **RTT**, the **bitrate** on
the wire, for an input the packets **recovered** by retransmission and **lost** for good, and for an output the packets
sent and **resent**; plus the link quality of the last second. In the API they are under `transport` of the input or
output (`GET /api/v1/streams/{id}/status`):

```json
"transport": { "protocol": "rist", "peers": 1, "rtt_us": 12400, "bitrate_bps": 8100000, "packets": 1204411,
               "missing": 61, "recovered": 61, "lost": 0, "retransmitted": 63, "buffer_ms": 480,
               "quality_hundredths": 10000 }
```

A listening input or output also lists its bound addresses under `listening`.

Prometheus (`/metrics`), labels `stream` and `input` or `output`:

| Family | Type | Meaning |
|---|---|---|
| `gammity_input_link_peers` | gauge | peers connected right now |
| `gammity_input_link_rtt_seconds` | gauge | round-trip time to the sender |
| `gammity_input_link_bitrate_bps` | gauge | bitrate on the wire, retransmissions included |
| `gammity_input_link_packets_total` | counter | data packets received |
| `gammity_input_link_missing_total` | counter | packets detected missing |
| `gammity_input_link_recovered_total` | counter | missing packets recovered by a retransmission |
| `gammity_input_link_lost_total` | counter | packets lost for good |
| `gammity_input_link_retransmit_requests_total` | counter | retransmissions requested |
| `gammity_output_link_peers` | gauge | peers connected right now |
| `gammity_output_link_rtt_seconds` | gauge | round-trip time to the receivers (average) |
| `gammity_output_link_bitrate_bps` | gauge | bitrate sent, retransmissions included |
| `gammity_output_link_packets_total` | counter | data packets sent |
| `gammity_output_link_retransmitted_total` | counter | packets resent |

`gammity_input_link_lost_total` rising means the buffer is too short for the line (raise `buffer_ms`) or the
bandwidth ceiling leaves no room for retransmissions (raise `bandwidth_kbps` on the sender).

## Behaviour worth knowing

- librist keeps listening and reconnecting by itself. An input that gets no data for `timeout_s` (default 5 s) counts
  as failed, so the stream can switch to a backup, and turns running again as soon as data arrives. A port that cannot
  be bound or a host that cannot be resolved is retried with backoff.
- A wrong passphrase shows as packets that cannot be decrypted (in the log, target `gammity::rist`), not as a
  refused connection, and the input stays without data. A wrong SRP password or an unknown user is refused during
  librist's handshake and logged the same way.
- TUN tunnelling (IP over RIST) is not part of gammity.
- Each bus chunk (up to 7 TS packets, 1316 bytes) is one RIST payload.
- librist's log lines go to the log target `gammity::rist`, one level lower than librist rates them (it reports
  every second of loss as an error). Set `RUST_LOG=gammity::rist=debug` to see them all.

## Interoperability

Tested with 2% packet loss and 10 ms delay each way against `ristsender`/`ristreceiver` 0.2.11 (Ubuntu's
`rist-tools`) and TSDuck 3.45 (`tsp -I rist` / `-O rist`), in both directions, as caller and as listener, with the
main profile (with and without PSK encryption) and the simple profile: every run delivered the stream without
continuity errors. SRP was tested against the same tools with `srp_compat` (see the decision record). The advanced profile was only
tested gammity to gammity. See
[docs/decisions/rist.md](decisions/rist.md) for the build, the versions and the measurements.
