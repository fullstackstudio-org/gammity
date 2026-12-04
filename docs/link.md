# The gammity link

> [!NOTE]
> In the dashboard the link is managed under **Nodes**: an *upstream* is a server this one pulls from, a *downstream*
> is a server that pulls from this one (what this page calls a peer). This page explains how the link works; for adding
> servers, choosing what they may take and seeing what flows, start at [nodes.md](nodes.md). In the config both
> `nodes[]` and the older `link.peers` and `link.upstreams` are accepted, and they mean the same.

The gammity link is a signed, read-only server-to-server protocol under `/link/v1/`. One gammity (the
*publisher*) offers streams; another gammity (the *subscriber*) pulls them. It works without a cluster: origin and
edge, a backup site, or handing channels to another operator.

This version ships the **publisher side** (peers, grants, `hello`, the transport stream over HTTP, the stream
descriptor, the catalogue, the watch, the guide, the preview picture and catch-up) and the **subscriber side** as a plain
transport stream source: the
`link.upstreams` and the `gammity` input, with failover between upstreams and loop detection (see
[Pulling a stream](#pulling-a-stream-the-gammity-input)). The guide follows the stream by itself (see
[The guide](#the-guide-the-epg-of-a-linked-stream)), and so does the preview picture (see
[The preview](#the-preview-the-picture-of-a-linked-stream)), and so does catch-up (see
[Catch-up](#catch-up-the-archive-of-a-linked-stream)). The transport stream itself travels over HTTP-TS by default and
over SRT where the link crosses a lossy network (see [SRT as a transport](#srt-as-a-transport)). Any client
that speaks
the signing scheme below can pull and follow as well.

The subscriber always opens the connection, so it may sit behind NAT; the publisher never needs an address or a
credential of the subscriber. Nothing under `/link/v1/` changes state on the publisher, except that a pull starts an
on-demand stream and counts as a peer session.

## A minimal publisher

```json
{
  "version": 1,
  "http": {
    "listeners": [
      { "bind": "127.0.0.1:8000", "roles": ["api", "ui"] },
      { "bind": "0.0.0.0:8443", "roles": ["link"],
        "tls": { "cert": "/etc/gammity/link.crt", "key": "/etc/gammity/link.key" } }
    ]
  },
  "link": {
    "id": "origin-ams",
    "peers": [
      { "id": "edge-1", "key": "${env:GAMMITY_LINK_KEY_EDGE_1}", "allow": ["198.51.100.0/24"] }
    ]
  },
  "streams": [
    { "id": "ch1", "inputs": [{ "type": "udp", "id": "main", "address": "239.255.0.1", "port": 5000 }],
      "outputs": [{ "type": "link", "id": "link" }] }
  ]
}
```

A complete example is `examples/link-origin.json`.

- `/link/v1/` is only served on listeners with the role `link`. The role is never part of the default roles: a
  listener without `roles` does not serve the link. Give the link a listener of its own; a listener with only the
  `link` (and `cluster`) role accepts at most 256 open connections.
- **Default closed.** Without `link.peers` every path under `/link/v1/` answers `404`, before any signature work.
- The link usually faces the internet: use `https` (the listener's `tls`). Requests and answers are signed either
  way, but over plain HTTP anyone on the path can read the streams.

## The link id: what a peer signs to

Every request names its receiver: the **audience** of the signature is the publisher's *link id*. A request signed
for another publisher is refused, so a request recorded at one publisher is useless at another, even when an operator
gave a peer the same key at both.

The link id is, in this order: `link.id`; else `cluster.id` when the server is a cluster node (every node presents
the one publisher); else the id gammity keeps in `<data_dir>/link/instance.json`. On a new install that is the host
name of the first start: its first label, lower-case, every character other than a-z, 0-9, `_` and `-` written as `-`
(`Edge-01.example.net` becomes `edge-01`); a host name that gives nothing usable (`localhost`) falls back to a random
id. The file keeps it, so renaming the host later does not change the id the peers sign to. An install from before
this default keeps the random instance id it already had as its link id: its peers sign to that id, so it never changes
by itself. `GET /api/v1/link` shows the id an empty `link.id` stands for as `default_id` (the dashboard shows it as the
placeholder of the field). Set `link.id` (letters a-z, digits, `_`, `-`) to choose another name.

The instance id (`instance` in `hello` and the `via` list of a descriptor) stays a random id per install, also when
the link id is the host name: two servers with the same host name never take each other for a loop.

The subscriber knows the link id from its own config before its first request: the upstream entry names the
publisher (`link.upstreams[].publisher`, by default the upstream's own `id`).
So there is no bootstrap call: `hello` is signed and checked exactly like every other request, and nothing is ever
answered to a request without a valid signature for this publisher. A wrong link id on the subscriber looks like a
wrong key (`401 unauthorized`); `hello` then helps nothing, check the key, the peer id, the link id and the clocks.

Changing `link.id` takes effect at once; subscribers must follow (their requests for the old id are refused).

## Peers

`link.peers[]` lists who may read what:

| Field | Default | Meaning |
|---|---|---|
| `id` | required | Peer id, unique (a-z, 0-9, `_`, `-`). The peer sends it in `X-Gammity-Node`. |
| `key` | required | The peer's own key, at least 32 characters (`${env:NAME}` recommended; an environment value that is shorter makes the peer unusable, see the log). One key per peer, never shared between peers. |
| `previous_key` | none | The key before a rotation: still accepted. |
| `streams` | `"linked"` | `"linked"`: the streams with an enabled `link` output. `"all"`: every stream. Or a selector `{ "ids": [...], "categories": [...], "tags": [...] }`: the streams that match any list (an empty selector matches nothing). |
| `share` | `["ts", "meta", "epg", "preview", "dvr"]` | What the peer may read of a granted stream. `dvr_mirror` (raw archive copy) is never part of the default and must be named. |
| `allow` | any | List of the addresses the peer may connect from, after `http.trusted_proxies`: addresses, CIDR networks and ranges (`10.0.0.5-10.0.0.20`), see [auth-backend.md](auth-backend.md#the-ip-allow-list). |
| `max_streams` | 1000 | Concurrent TS pulls of the peer; one more is answered `429` with `Retry-After: 5`. |
| `enabled` | true | A disabled peer is refused like an unknown one. |

Peers are applied live: a new peer can pull at once, and a removed or disabled peer (or one whose stream left its
grant) loses its running pulls within a second.

A stream outside a peer's grant does not exist for that peer: every route answers the same `404` as for an id that
does not exist at all, so a peer cannot find out which streams the server has.

### The `link` output

```json
{ "type": "link", "id": "link", "share": ["ts", "meta"], "peers": ["edge-1"] }
```

The output is the per-stream switch. It offers the stream to the peers whose `streams` is `"linked"`, and it narrows
for every peer: `peers` (when not empty) names the only peers that see the stream, `share` is intersected with each
peer's share. A disabled `link` output hides the stream from every peer, whatever its grant. A stream has at most one
`link` output. It starts no task: the publisher reads the stream only while a peer pulls it, and adding, changing or
removing the output restarts nothing. `transports` and `srt_latency_ms` describe what the output offers: `srt` is only
offered while the link has an SRT listener, which is the default (see [SRT as a transport](#srt-as-a-transport)).

What a peer may read of a stream is its own `share` ∩ the output's `share` (when set) ∩ what the stream has
(`epg` needs an `epg` section, `preview` an enabled preview output that makes pictures, `dvr` and `dvr_mirror` an
enabled `dvr`). It never exceeds the peer's own `share`.

## Component filters

What travels over the link can be narrowed by component type, with the same vocabulary as an output's `filter`
([outputs.md](outputs.md#component-filters)): `eit_pf`, `eit_schedule`, `scte35`, `teletext`, `audio:<lang>`,
`subtitle`, `ca`, `tdt`, `tot`, `nit`, ...

| Where | Applies to |
|---|---|
| `filter` of the `link` output | what this server offers of that stream, to every peer |
| `link.peers[].filter` | every stream that peer pulls |
| `filter` of a `gammity` input | what the subscriber accepts of the pulled stream (removed before its analyzer and processing) |
| `link.mirrors[].filter` | the same, for every stream the mirror rule derives |

```json
{ "link": { "peers": [ { "id": "edge-1", "key": "${env:GAMMITY_LINK_KEY_EDGE_1}",
                         "filter": { "drop": ["scte35"] } } ] },
  "streams": [ { "id": "ch1", "outputs": [ { "type": "link", "id": "link",
                                             "filter": { "drop": ["eit_schedule"] } } ] } ] }
```

On the publisher the effective filter of a pull is the `link` output's filter and the peer's filter together: a
component reaches the peer only when both let it through (a drop always wins, a `keep` of one and a `drop` of the
other both apply). The PMT, SDT and PAT the peer gets are rewritten consistently (see
[outputs.md](outputs.md#what-the-filter-keeps-consistent)). A change of either filter ends the running pulls it
affects (`filter_changed`); the subscriber pulls again at once and gets the new result.

The descriptor tells the subscriber what it gets: with the `ts` share it carries

```json
"filter": { "rules": [ { "drop": ["eit_schedule"] }, { "drop": ["scte35"] } ],
            "removed_tables": ["eit_schedule"] }
```

`removed_tables` lists the table kinds that never arrive, so a subscriber that needs EIT knows it has to generate it.
`scope` is always `ts`: the filter applies to the live transport stream (`/ts`). **The archive is not filtered**: a
peer with the `dvr` or `dvr_mirror` share reads the recorded segments as they were recorded, with every component.
The validation warns about a filter on a peer (or a `link` output) whose share includes `dvr` or `dvr_mirror` while a
stream records; take those shares away when the filtered components must not reach the peer at all.
`service.tracks` leaves out the tracks a filter removes. `epg.eit_in_ts` is false when the filter removes either EIT
kind and `epg.tot_in_ts` when it removes both time tables (a filter only ever clears these flags). A subscriber that
mirrors the guide ([the guide](#the-guide-the-epg-of-a-linked-stream)) then generates the whole EIT
itself from the guide, so EIT that the publisher filters away comes back at the edge, generated there. The same
happens when the subscriber's own filter (on its `gammity` input or mirror rule) refuses either EIT kind: what
arrives is incomplete, so the edge generates the whole EIT from the mirrored guide. Without a mirrored guide (no
`epg` share, or `mirror.epg: false`) filtered EIT is simply gone at the edge.

A change of a filter is a change of the descriptor for the peers it concerns: their generation moves, the watch tells
them, and their running pulls end (`filter_changed`). A filter change gives the descriptor a new `ETag`.

**The TS filter is not the metadata share.** `share` (`ts`, `meta`, `epg`, `preview`, `dvr`, ...) decides which
*facilities* a peer may read next to the stream: the `epg` share is the XMLTV guide that the subscriber can mirror,
`meta` the name and tags. The component filter acts inside the transport stream: `eit_pf`/`eit_schedule` remove the
EIT tables from the TS, which says nothing about the XMLTV guide. A peer can get the XMLTV guide without EIT in the
TS, or EIT in the TS without the `epg` share.

## Requests and answers

The link uses the signed transport of the cluster ([cluster.md](cluster.md#node-to-node-traffic)) in its own
domain: the label `gammity/link/v1` replaces `gammity/cluster/v1` as the first line of every canonical string and in
the key derivation (HKDF-SHA256, salt `gammity-peer-keys`, info `gammity/link/v1/sign`), so a link signature is never
valid on `/cluster/v1/` and the other way round, even with the same secret bytes. A request carries the four headers
`X-Gammity-Node` (the peer id), `X-Gammity-Timestamp`, `X-Gammity-Nonce` and `X-Gammity-Signature`, over:

```text
gammity/link/v1/request
<method>
<path and query, as sent>
<hex SHA-256 of the body>
<the timestamp header, as sent>
<nonce>
<peer id>
<link id of the publisher>
<Range header, or empty>
<If-None-Match header, or empty>
```

The publisher signs every answer with the key that verified the request, bound to the request's nonce. The TS is
signed over the literal `streaming` instead of a body hash (its integrity is the job of TLS); the subscriber knows
per route which of the two to expect. Timestamps more than 30 s off the publisher's clock and nonces seen before are
refused.

| Route | Answer |
|---|---|
| `GET /link/v1/hello` | `{ protocol: 1, version, id, instance, time_ms, features: ["ts_http", "descriptor", "catalogue", "watch", "epg"], share }`: the protocol, the gammity version, the link id, the instance id, the publisher's clock (for the subscriber's clock-skew warning), what this publisher speaks (unknown names are ignored) and the peer's own `share`. |
| `GET /link/v1/streams/{id}` | The descriptor of the stream for this peer, see below. `ETag` and `If-None-Match` work; `304` is signed like any answer. |
| `GET /link/v1/catalogue?cursor=&limit=` | The streams the peer may see, ordered by id, see below. |
| `GET /link/v1/watch?cursor=&wait=` | A long-poll for changes, see below. |
| `GET /link/v1/epg.xml.gz` | The guide of the streams the peer may see, as one gzip-compressed XMLTV document, see [The guide](#the-guide-the-epg-of-a-linked-stream). `ETag` and `If-None-Match` work; signed like the TS (over the literal `streaming`). |
| `GET /link/v1/streams/{id}/ts` | The outgoing TS of the stream (`video/mp2t`), starting with the current PAT/PMT, straight from the stream's bus. The publisher never waits for the peer: a peer that falls behind 3 times within 10 s or stays stalled for 5 s is dropped (`slow_consumer`), like an HTTP-TS viewer. An on-demand stream is started by the first pull (the answer waits until it is on air, at most 10 s) and stays up while any pull runs. `403 not_shared` when the peer's share lacks `ts`, `429 max_streams`, `503 unavailable` (with `Retry-After`) when the stream does not run. |

Refusals:

- `401 unauthorized` for an unknown peer, a disabled peer, a bad signature, a request signed for another publisher
  and an address outside `allow`: one answer, byte for byte, unsigned, after the same work. Stale timestamps and
  replays also answer `401` (with a message that says so). The precise reason only goes to the local log, the
  metric and the event below.
- `404 not_found` for an unknown path and for every stream outside the grant.
- `413` for a request body (link routes take none), `429 rate_limited` (signed) when a peer sends more than a burst
  of 40 requests at 20 per second on the small routes, `503 busy` when the server handles 64 peer requests at once.

Nothing but these signatures is accepted under `/link/v1/`: no session cookie, no API token, no play token, no
cluster signature. A link key is accepted nowhere else: not on `/api/v1`, not as a play token, not on
`/cluster/v1/`.

## Pairing with a join code

Nobody types or copies a link key. On the publisher (A), **Add node, Downstream** on the Nodes page (or
`POST /api/v1/link/join-codes { "url"?, "peer_id"?, "streams"?, "share"?, "expires_in_s"?, "allow_insecure"? }`, where
`url` is A's link listener as the other server reaches it; left out, `link.advertise` is used, else the address
derived from the listeners) makes a one-time join code for the new peer id with the grant it will get.
`link.advertise` (for example `"https://origin.example:8443"`) is the address the dashboard remembers for these codes:
Add node saves the address you chose there, so it is the same next time and on every browser. Empty, it stands for an
address gammity derives: the `url` of this node in `cluster.nodes` when there is a cluster, else the first listener
with the `link` role whose address is not loopback (a listener on `0.0.0.0` or `[::]` takes the first address of an
interface that is up, physical interfaces before Docker and VPN bridges), with `https` when that listener has TLS and
the listener's port, for example `http://10.20.0.5:8000`. `GET /api/v1/link` shows it as `default_advertise` (and the
address in use as `advertise`); without a derivable address (only loopback listeners) a code needs a `url`. The code carries a random token, the address, the SHA-256 fingerprint of the certificate of A's
link listener on that port, and an expiry (15 minutes by default). It is shown once; A keeps only the token's hash,
single use and revocable (`GET /api/v1/pairing/codes`, `DELETE /api/v1/pairing/codes/{id}`), audit-logged, never
logged.

On the subscriber (B), **Add node, Upstream** with the code (or `POST /api/v1/link/join { "code", "upstream_id"?, "allow_insecure"? }`)
connects to A, accepts only the certificate of the code's fingerprint (`fingerprint_mismatch` otherwise, nothing is
sent), and redeems the code at `POST /pair/v1/link` on A's link listener. A generates the key (256 random bits), adds
the peer with the grant of the code, and answers with the key and its link id over that pinned connection; B adds A as
an upstream (its id defaults to A's link id). When A's certificate is not trusted by the system (self-signed), the
upstream keeps the fingerprint (`fingerprint`, below) and accepts only that certificate from then on; after a renewal
pair again or remove the pin once the certificate is signed by a trusted CA. Plain HTTP pairing needs
`allow_insecure` on both sides (the key would cross the network readable); wrong codes count towards the same
lockout as cluster joins ([cluster.md](cluster.md#adding-a-node-with-a-join-code)). These routes write the peer and
the upstream in `link.peers` and `link.upstreams`; the same pairing through `POST /api/v1/nodes/codes` and
`POST /api/v1/nodes/join` writes them as `downstream` and `upstream` entries of `nodes` ([api.md](api.md#nodes-endpoints)).

A new peer written without `key` (in the config editor or `PUT /api/v1/config`) gets a generated key as well; the
answer lists it once under `generated`.

## Rotating a peer's key

**Rotate key** on a peer (publisher, `POST /api/v1/link/peers/{id}/rotate`) or on an upstream (subscriber,
`POST /api/v1/link/upstreams/{id}/rotate`) rotates the key without anyone typing it, over the authenticated link
(`POST /link/v1/rotate`, signed like every link request; the new key is sealed with a key derived from the key that
signed the request, so it is not readable on the wire even over plain HTTP):

- The publisher moves the key to `previous_key` and writes a new one; both are accepted. The subscriber asks every
  15 s (and at once when `hello` answers `rotate: true`): a request still signed with the old key gets the new one.
  The subscriber writes it (the old one becomes its `previous_key`), confirms with a request signed with the new key,
  and drops the old one; the confirmation (or any `hello` signed with the new key) makes the publisher drop its
  `previous_key`.
- The subscriber proposes a new key sealed with the current one; the publisher writes it as above, the subscriber
  writes it and confirms.

The state of a rotation is the config itself (`previous_key` on either side, shown as `rotating` in
`GET /api/v1/link`), so a restart of either side in the middle simply goes on. When the subscriber switches to the new
key its connection to the upstream starts again, so running pulls from that upstream pause for a moment (a reconnect,
typically under a second) once per rotation.

**A rotation is hygiene, not leak recovery:** whoever holds the old key can fetch the new one (it is sealed with the old
key). After a leak, remove the peer on the publisher **and** the upstream on the subscriber, then pair again with a new
join code.

Keys from `${env:NAME}` are rotated by hand:

1. Set the new key as `key` and the old one as `previous_key` on the publisher. Both are accepted; an answer is
   signed with the key that verified its request.
2. Switch the subscriber to the new key.
3. Remove `previous_key`.

## Watching the link

- `GET /api/v1/link` (every dashboard role): `publishing`, `id`, `instance`, the peers (without keys; `usable` is
  false when a key could not be resolved), their running pulls (`peer`, `stream`, `transport`, `address`, `bytes`,
  `since_ms`) and the refusals per reason. Pulls are *peer sessions*: they are not viewer sessions, never appear in
  `GET /sessions` or the session statistics, and no play policy applies to them.
- `DELETE /api/v1/link/sessions/{id}` (operator) ends a pull; the peer may pull again.
- Metrics: `gammity_link_peer_sessions{peer}`, `gammity_link_bytes_total{peer,direction="out"}` and
  `gammity_link_refusals_total{reason}` with the reasons `unknown_peer`, `bad_signature`, `address`, `stale`,
  `replay`, `malformed`, `busy`, `rate_limited` and `max_streams`.
- The alert event `link_peer_refused` (opt-in, at most one per peer and minute; an unknown id is reported as
  `unknown`, never as the text the request claimed), see [alerts.md](alerts.md).
- Keys never appear in answers, logs, errors or the audit log (`GET /config` shows `***`).

## The link in the dashboard

The link is shown on the **Nodes** page ([nodes.md](nodes.md)): a server that pulls from this one is a *downstream* node,
a server this one pulls from an *upstream* node, and the page of each node has what this section used to list. The
older addresses (`#/cluster/link`) open the Nodes page. Observers see everything and have no controls; every change is
reviewed (the diff of the config and what saving does to the streams) and written with the revision the review was
opened at, so a change made by someone else in the meantime asks for a new review instead of being overwritten.

<!-- screenshot: nodes-downstream-page -->

- **A downstream** (a peer): its state (off, key unusable, not pulling, pulling n streams), which channels it may see,
  what it may read, its pulls (stream, transport, bit rate, since; **Disconnect** ends one, the peer may pull again)
  and the bytes sent. Add, edit, test, rotate the key, turn off and remove are on its page.
- **An upstream**: its state in words (`Connected`, `Connecting`, `Key refused`, `Incompatible version`,
  `Unreachable`) with the reason of the last failure under it and the hint about clocks that differ, the address, the
  version and clock of the other server, what it lets this server read, the channels pulled from it, and the
  **Channels taken automatically** rule (the mirror rule of that upstream, see below).
- **Mirror rules** with the number of streams each derives now, and the warnings of the derivation, are on the page of
  the upstream they take from. A rule that names several upstreams or applies to other nodes of a cluster is under
  **More rules** there.
- **Streams pulled over the link**: every `gammity` input with its provider (and the servers the stream passed
  through), the other providers and what each is worth, the reason a pull is not running, its bit rate, and what the
  upstream does not share (for example "Preview not shared by the upstream").
- **Archives over the link**: the streams whose catch-up comes from an upstream, relayed ("Relay") or kept as a copy
  ("Copy"), and for a copy its state (`Starting`, `Catching up`, `Up to date`, `Not shared by the upstream`, `Upstream
  unavailable`, `Error`), how far it is behind (to the second) and how many bytes are still to copy.

The link id, the address other servers reach this one at and the SRT settings are in **Settings, Link & cluster**,
which links to Nodes for the rest.

State arrives over the WebSocket topic `link` (the whole state on every message, latest wins) and, for the Nodes list,
`nodes`; the lists are the entries of the config.

On a stream page, an input of type `gammity` shows its pull next to its settings (state and reason, provider, the
service and tracks the upstream describes, "upstream: keyframes every 2 s, segments 6 s, on demand", what is not
shared), the `stream` field searches the catalogue of the upstreams named in `from`, and everything the stream takes
over from the link (the whole stream of a mirror rule, or a guide, preview, archive, name and outputs) is marked
**from link** and cannot be edited there. The archive panel shows the catch-up block with the mirror state and lag.

### Keys in the dashboard

The usual way is a join code (**Add node**), above. A key entered by hand in a drawer is made by
the server (**Generate key**: `POST /api/v1/secrets/generate`, 256 random bits), shown
once in the drawer and once more in the **hand-over** after saving, and written to the config like any other value.
It is never shown again: the review dialog shows a new key as "(new key)", and everything read back from the server
is the placeholder `***`. The hand-over is only a window with the details for the other server (its peer id, the key,
this server's address and link id, and the entry to paste into its config); the dashboard sends none of it anywhere.
To rotate, generate a new key on one side, paste the old one as the previous key (Advanced) and give the new one to
the other side; see [Rotating a peer's key](#rotating-a-peers-key).

### Origin and edge in five steps

*Origin* is the server that has the streams, *edge* the one that pulls them. The origin needs a listener with the
`link` role (see [A minimal publisher](#a-minimal-publisher)).

1. **On the origin**: Settings, Link & cluster, set the **link id** (for example `origin`). Then Nodes, **Add node,
   Downstream**: pick the channels the edge may see (those with a link output, a selection, all) and what it may read.
2. **Give the code to the edge**: the last step of the wizard shows the join code once, with the address of the
   origin's link listener (filled in from `link.advertise` or the listeners; change it when the edge reaches the origin
   elsewhere). Copy it.
3. **On the edge**: Nodes, **Add node, Upstream**, paste the code. The wizard pins the certificate, redeems the code
   and saves the upstream; the node page shows the result of a test: whether the origin answers, which version it runs,
   how far its clock is off and how many streams it shows this server. (No network path for a code? Enter the address,
   the peer id and the key by hand under More options.)
4. **Pick the stream**: make a stream (Streams, New stream, **Other gammity servers**), or open an existing stream's
   inputs and add an input of type Gammity link: pick the upstream and search the stream in its catalogue. Or give the
   upstream **Channels taken automatically** (All, or a selection) to take over every stream the origin offers.
5. **See it arrive**: the stream comes on air with the guide, the preview picture and the archive of the origin
   (marked **from link**, read-only), the Nodes page shows the pull on both servers (the edge's upstream with its
   channels, the origin's downstream with its pull and bit rate), and an archive kept as a copy shows how far behind it
   is.

## What a peer learns: the descriptor

`GET /link/v1/streams/{id}` answers one JSON document of at most 64 KiB. It is a **whitelist**: the publisher copies
named fields of the stream's config and runtime state into it, it never serialises the config. A block is present
only when the stream has the facility *and* the peer's effective share covers it; "absent" means "not available to
you".

```json
{ "v": 1, "generation": 418, "instance": "9f0c...", "via": ["9f0c..."],
  "stream": { "id": "ch1", "name": "Channel 1", "category": "tv", "tags": ["hd"], "tvg_id": "ch1.example",
              "logo_url": "https://cdn.example.net/ch1.png" },
  "state": { "on_air": true, "on_demand": false, "since": 1764490000, "bitrate_kbps": 8120 },
  "service": { "pnr": 1, "name": "Channel 1", "provider": "example", "tsid": 1, "onid": 1, "scrambled": false,
               "tracks": [ { "kind": "video", "codec": "h264" }, { "kind": "audio", "codec": "aac", "language": "nld" } ] },
  "hints": { "max_bitrate_kbps": 9000, "keyframe_interval_ms": 4000, "start_s": 0, "timeout_s": 10,
             "srt_latency_ms": 200, "segment_s": 6 },
  "transports": [ { "type": "http_ts", "path": "/link/v1/streams/ch1/ts" } ],
  "epg": { "revision": "a1b2c3", "channel": "ch1", "language": "nld", "charset": "utf-8", "days": 7,
           "eit_in_ts": true, "tot_in_ts": true },
  "preview": { "interval_s": 10, "width": 320, "path": "/link/v1/streams/ch1/preview.jpg" },
  "dvr": { "state": "recording", "ranges_generation": 77, "ranges": [[1764300000, 1764490012]],
           "retention_h": 168, "segment_s": 6, "thumbnails": false, "mirror": false,
           "base": "/link/v1/streams/ch1/dvr/" } }
```

- `stream` holds only the `id` without the `meta` share. `logo_url` is the stream's `logo` (which must be an
  `http(s)` URL) and is only sent as such.
- `state` is always there (a subscriber needs `on_air` to fail over). `since` and `bitrate_kbps` are the value of
  the moment and do not move the generation.
- `service`, `hints` and `transports` come with the `ts` share. The service is the first program of the stream's
  PAT/PMT with the name and provider of its SDT entry; track codecs are lower-case ids (`h264`, `hevc`, `aac`,
  `ac3`...). Picture size and frame rate are not measured and are left out.
- `hints` are timing facts a consumer may use where its own config leaves the value unset: `max_bitrate_kbps` is the
  highest bitrate seen since the stream came on air, rounded up to 250 kbit/s (it only moves when a new step is
  reached); `keyframe_interval_ms` is the segment target of the stream's first HLS output (its cutter cuts at the
  first keyframe after it) and is absent without an HLS output; `start_s` is 10 for an on-demand stream (the longest
  a first pull waits for it), else 0; `timeout_s` is a suggested no-data timeout; `segment_s` is the archive's
  segment length, else the HLS segment target.
- `transports` offers `http_ts` and, while the link has an SRT listener and the `link` output allows it, `srt` with
  the UDP `port` the listener runs on (`link.srt_port`, or the automatic port) and the `latency_ms` the output
  suggests (`srt_latency_ms`, default 200). The host is the one of the
  subscriber's upstream URL.
- `epg`: `eit_in_ts` is true when the stream is configured to carry EIT or the analyzer saw present/following EIT
  for the service, `tot_in_ts` when it saw a TOT or TDT; `revision` changes when the programmes of the stream's
  channel change.
- `dvr.ranges` are Unix seconds, oldest first, at most 256 (older ones are merged across the smallest gaps).
  `mirror` says whether the peer may copy the raw archive (share `dvr_mirror`).
- `via` lists the instance ids the stream passed through, the publisher's own last. A subscriber refuses a stream
  whose `via` contains its own id.

**Generations.** Every stream has a generation that moves when anything in its descriptor moves, except
`state.bitrate_kbps` and `state.since`. Changes of the recorded ranges move it at most once per 10 s. One generation
serves every peer: for a peer with a narrower share a bump can be one it does not see in the document, which only
costs a refetch. The generation is computed once a second off the request path from the state the publisher
already has; a request collects nothing. The `ETag` of a descriptor is its generation and the peer's share of the
stream, so a changed share is a new tag.

**Never in any link answer:** input URLs and addresses, headers, credentials, play and API tokens or their secrets,
play policies and backends, CAS and softcam data, the HLS key secret and any content key, DRM settings, file system
paths, other peers, listener addresses, and the ids and names of streams outside the grant. The tests
plant a marker in each of these places of a config and scan every answer, for every peer and share, for it.

A stream that is [transcoded itself](transcoding.md#two-ways-to-transcode) is one stream to a peer: a `link` output
shares its first rendition under the stream's id (or the untranscoded source with `rendition: "source"`). The
parts of such a stream, such as `news~sd`, are never in the catalogue, also not for `streams: "all"`.

## The catalogue

`GET /link/v1/catalogue?cursor=&limit=` lists the streams the peer may see, ordered by id, at most 500 per page
(`limit`, default 500). Pass the `next` of a page as `cursor` to get the next one. The answer is gzip-compressed when
the request has `Accept-Encoding: gzip` (the signature then covers the compressed bytes, as sent).

```json
{ "catalogue_generation": 12, "cursor": 1764490000123456, "epg_revision": "6a1f.3",
  "streams": [ { "id": "ch1", "generation": 418, "on_air": true, "name": "Channel 1", "category": "tv",
                 "tags": ["hd"], "epg": true, "preview": false, "dvr": true } ],
  "next": "ch1" }
```

`name`, `category` and `tags` come with the `meta` share; `epg`, `preview` and
`dvr` say what the peer may read. `catalogue_generation` is per peer: it moves when anything in that peer's
catalogue moved (a stream appeared, left the grant, changed). `cursor` is where `watch` continues: take the one of
the first page, everything that changes while the pages are read is told again by the watch.

## Following changes: the watch

`GET /link/v1/watch?cursor=<n>&wait=25` answers at once when something the peer may see changed after cursor `n`,
else after `wait` seconds (default 25, at most 30):

```json
{ "cursor": 1764490000123470, "streams": [ { "id": "ch1", "generation": 419 }, { "id": "old", "removed": true } ],
  "catalogue_generation": 13, "epg_revision": "6a1f.3" }
```

- One entry per changed stream, with the newest state. A stream that left the peer's grant (or was disabled or
  deleted) is `removed`; a peer is never told about streams outside its grant, not even that they changed.
- At most 500 entries; `"more": true` means ask again at once with the new `cursor`.
- `"reset": true` means the cursor is older than the 4,096 changes the publisher remembers, or from another run (the
  cursors start at `unix seconds << 20` at each start of the server, and an absent cursor counts as 0): read the
  catalogue again and continue from its cursor.
- An optional `epg=<revision>` parameter ends the wait too when the guide revision differs.
- At most 4 waits run per peer (`429 busy` with `Retry-After: 1` beyond that), and a wait holds none of the 64
  request slots of the endpoint while it waits.

Why a long-poll and not a WebSocket: every request is signed and replay-checked individually, the answer is bound to
the request, it passes every proxy, and a lost answer costs nothing because the cursor is sent again. A subscriber
runs one watch per upstream, not one per stream.

## Pulling a stream: the `gammity` input

A server that wants a stream of another gammity names the other one as an **upstream** and puts a `gammity` input on
the stream. A complete example is `examples/link-edge.json`.

```json
{
  "link": {
    "upstreams": [
      { "id": "origin-ams", "url": "https://origin-ams.example.net:8443", "peer": "edge-1",
        "key": "${env:GAMMITY_LINK_KEY_ORIGIN_AMS}" },
      { "id": "origin-fra", "url": "https://origin-fra.example.net:8443", "peer": "edge-1",
        "key": "${env:GAMMITY_LINK_KEY_ORIGIN_FRA}" }
    ]
  },
  "streams": [
    { "id": "ch1",
      "inputs": [
        { "type": "gammity", "id": "main", "from": ["origin-ams", "origin-fra"] },
        { "type": "udp", "id": "backup", "address": "239.255.1.1", "port": 1234 }
      ] }
  ]
}
```

The input is an ordinary source: its transport stream goes through the stream's analyzer, processing and outputs, and
the stream's `backup` rules and the other inputs (of any type) work on top of it unchanged. The viewers of this
server get this server's own outputs, policies and sessions; the publisher only sees one pull.

### Upstreams (`link.upstreams[]`)

| Field | Default | Meaning |
|---|---|---|
| `id` | required | Unique (a-z, 0-9, `_`, `-`); `gammity` inputs name it in `from`. |
| `url` | required | `https://host[:port]` of the other server's link listener: no user info, path or query. `http://` needs `allow_plaintext`. |
| `peer` | required | The id this server has at the other one: the `id` of its entry in the other server's `link.peers`. Sent as `X-Gammity-Node`. |
| `key` | required | The key of that peer entry, at least 32 characters (`${env:NAME}` recommended). |
| `previous_key` | none | The key before a rotation. When the current key is refused, `hello` is tried once with this one, so either side can be switched first. |
| `fingerprint` | none | SHA-256 of the other server's certificate (64 hex digits, `:` allowed): only that certificate is accepted, whoever issued it. Set by pairing when the certificate is not trusted by the system. Wins over `ca`. |
| `publisher` | the upstream's `id` | The link id of the other server (its `link.id`): the audience of every signature. |
| `transport` | `auto` | `auto` (HTTP-TS), `http` or `srt` (see [SRT as a transport](#srt-as-a-transport)). The `transport` of a `gammity` input wins over this one. |
| `srt_latency_ms` | none | SRT latency for pulls from this upstream; the pull uses the largest of this, the input's `latency_ms` and what the publisher offers. |
| `allow_plaintext` | false | Allow `http://`. Requests and answers stay signed, but the streams are readable on the path. |
| `ca` | system roots | A PEM file with the CA certificates that sign the other server's certificate: only these are trusted for this upstream. |
| `enabled` | true | A disabled upstream is not contacted. |

Every enabled upstream is contacted, whether an input uses it or not, so its state shows in `GET /api/v1/link`. A
changed entry restarts the task of that upstream and the streams that pull from it; a removed or disabled one stops.

### The input (`type: "gammity"`)

| Field | Default | Meaning |
|---|---|---|
| `from` | | The upstream ids that provide the stream, best first. Exactly one of `from` and the inline `url`. |
| `url`, `peer`, `key`, `previous_key`, `publisher`, `allow_plaintext`, `ca` | | The **inline form**: the one upstream written in the input (an anonymous upstream `@<stream>/<input>`), for a link that only one stream uses. Same meaning as in the table above; `publisher` defaults to `inline`. |
| `stream` | the stream's own id | The id of the stream at the upstream. |
| `stage` | `any` | Inside a cluster, when `from` names nodes or groups: pull only from a node that runs this stage of the stream (`ingest`, `transcode`, `local`). Ignored (with a warning) otherwise. |
| `timeout_s` | what the upstream suggests, else 10 | Seconds without data before the provider counts as failed. A hint from an upstream (`hints.timeout_s`) is never applied below `hints.start_s` + 5, which gives an on-demand stream time to start. |
| `transport` | `auto` | `http`, `srt`, or `auto`, which is the upstream entry's `transport` (HTTP-TS unless that says `srt`). `auto` never picks SRT by itself. |
| `latency_ms` | none | SRT latency (only for SRT): the pull uses the largest of this, the upstream entry's `srt_latency_ms` and the publisher's offer (200 ms when none says), within 20 to 10000. |
| `mirror` | all on, `dvr: "proxy"` | Which facilities of the stream to take over (meta, guide, preview, catch-up). `dvr: "proxy"` relays catch-up (see [Catch-up](#catch-up-the-archive-of-a-linked-stream)), `"off"` takes none; `"mirror"` is accepted and acts with a later version. Changing it never restarts the stream. |
| `pnr`, `priority`, `enabled` | | As for every input. |

The inline `key` is a secret like every other key: `GET /config`, the history and the audit log show `***`.

### Providers, failover and loops

`from` lists the **providers** of the stream. The input pulls from one, `GET /link/v1/streams/{id}/ts`, and:

- stays with it while data flows;
- moves to the next provider after `timeout_s` without data, when the connection ends or fails, when the provider
  withdraws the stream (the watch says `removed`: the stream left the grant, was disabled or deleted), and when its
  descriptor says *off air* while another provider is on air;
- never goes back to a higher-ranked provider while the current one works. A provider is only left when it fails, so a
  flapping primary cannot make the stream flap. After a failure the provider is not tried again for 1 s, then 2 s, 4 s
  ... up to 30 s (reset by a connection that delivered data);
- skips providers that are down, unauthorized, incompatible, that do not have the stream, or whose stream is off air
  (unless the stream is on demand: the first pull starts it);
- starts nothing by itself when no provider qualifies: the input shows why (`GET /api/v1/link`) and waits for a
  change.

The order is the order in `from`; a provider that is ready always comes before one that is not.

**Loops.** The descriptor of every stream lists the instance ids it passed through (`via`), the publisher's own last.
A provider whose stream already passed through this server (its own instance id is in `via`), or through more than 8
servers, is never pulled from. When nothing else can be pulled, the input fails with `link_loop` and says so in its
status. A loop costs no requests: it is looked at again whenever a descriptor changes. When this server republishes a
stream whose input on air is a `gammity` input, the `via` it received is the start of the `via` it offers, so a chain
`A -> B -> C` is told from the end back to the start.

### What an upstream is doing

Per upstream, the state is `connecting`, `up`, `unauthorized`, `incompatible` or `down`, with the last error:

- `unauthorized`: the key, the peer id, the link id (`publisher`) or the clocks are wrong; the publisher refuses all
  of those in the same way, and an answer that the publisher did not sign is treated the same.
- `incompatible`: the publisher speaks another link protocol version.
- A clock more than 10 s off shows a hint (`GET /api/v1/link`: `clock_skew_ms` and `hint`); signatures are refused
  beyond 30 s. Run NTP on both.

An upstream is contacted with `hello`, then one **watch** long-poll for all its streams (never one per stream), and a
descriptor is fetched (conditionally, at most 8 at a time) only for the streams that inputs pull from it. After any
failure the task starts again with `hello` behind a pause of 1 s doubling to 30 s with some jitter, so a dead upstream
costs one request per step; a connection that stayed up for 30 s starts the pause again at 1 s.

`GET /api/v1/link` gains `upstreams[]` (state, error, clock skew, the publisher's version and instance, what it lets
this server read, the streams pulled from it with generation, on-air flag, name and `via`) and `inputs[]` (per
`gammity` input: state, reason, the provider in use, transport, the descriptor generation when the pull started,
`via`, reconnects, bytes, and every provider in `from` with its state: `ready`, `standby`, `pending`, `down`,
`unauthorized`, `incompatible`, `missing` or `loop`). Nothing in it holds a key.

The streams of `upstreams[].streams[]` carry a `summary` taken from the cached descriptor: the `service` (name, tracks),
the timing `hints`, whether the stream runs `on_demand`, and whether the upstream shares the guide (`epg`), the
preview (`preview`), catch-up (`dvr`) and the archive copy (`dvr_mirror`); the dashboard shows what is not shared.

`GET /api/v1/link/upstreams/{id}/catalogue` (observer) lists the streams the upstream offers this server, at most 5000,
cached for 5 s: the data behind a stream picker.

Metrics: `gammity_link_upstream_up{upstream}`, `gammity_link_upstream_clock_skew_seconds{upstream}` and
`gammity_link_upstream_descriptor_fetches_total{upstream}`.

### Inside a cluster

In a cluster every other node is an implicit peer and upstream, with keys from the cluster secret, answered on the
`cluster` listeners only; `from` may name nodes and groups, and the cluster view ranks them. No `link` section is
needed. See [Streams between nodes](cluster.md#streams-between-nodes-the-cluster-on-the-link).

A request the publisher answers with a signed `429` (rate limited) or a signed `503 busy` is asked again behind a
growing pause (1 s, 2 s, ... six times) instead of ending the connection, so a busy publisher slows the subscriber
down without making it read everything again.

### Picking a stream

`GET /api/v1/sources?kind=gammity&q=` (every dashboard role) is one searchable list of the streams of the other
cluster nodes and of every enabled link upstream: per stream `stream`, `name`, `category`, `provider` (what `from`
names), `provider_kind` (`node` or `upstream`), `provider_state`, `on_air`, `state` and `stage` (nodes), `codecs`
and `transports` (`cluster` inside the cluster, `http` from an upstream), plus every provider with its health and,
when its streams are missing, why. The catalogue entries of the link carry `codecs` (with the `ts` share) for it.
No URL, address or key is part of the answer.

### Limits of this version

Of the `mirror` setting `dvr: "mirror"` (a byte-identical copy of the archive) is accepted and acts with a later
version.

## Renaming a stream

When a stream that other servers pull is renamed (`POST /api/v1/streams/{id}/rename`, or the id on the stream's
Settings tab), those servers follow by themselves. Nothing breaks in between, and no operator has to visit them.

**On the server that renames (the publisher).** The old id stays an *alias* of the renamed stream on the link: a
descriptor, TS (HTTP or SRT) or preview request for the old id is answered with the renamed stream. The descriptor
names the new id in `stream.id`; that is the notice to the subscriber. The publisher knows who depends on the old id:
the peers and cluster nodes that read it in the last seven days or pull it now, and every one that uses the alias
later. A dependent has *followed* once it asks for the descriptor of the new id. The alias ends

- once every known dependent followed, but not within 10 minutes of the rename (for a server that was offline);
- after 24 hours at the latest;
- when a stream takes the old id again, or the renamed stream is deleted.

A stream renamed again moves its aliases along (`a` to `b` to `c`: both `a` and `b` reach `c`); renaming it back
to its old id ends that alias. The aliases are kept in `<data_dir>/link/renames.json`, so a restart keeps them. The
link stays read-only: the publisher never writes anything on another server.

**On the servers that pull it (the subscribers).** When the watch (or, inside a cluster, the node's catalogue) says
a stream left, the subscriber asks for its descriptor once more. A `404` means it is gone; a descriptor of another id
means it was renamed. The subscriber then changes its own config, through its normal write path (a config version
and an audit record by `system`, named `link:<upstream>`, action `link.rename_followed`):

- the `stream` of every `gammity` input that pulls the old id from that upstream (an input without `stream` pulls the
  stream of its own id: it gets `stream` with the new id; its own stream id and play URLs stay as they are);
- the old id in the `include.ids` and `exclude.ids` of the mirror rules that read that upstream. Streams a mirror
  rule derives follow by themselves: the catalogue lists the new id.

An input with several providers in `from` follows only once every other provider renamed the stream the same way or
said it does not have it: a rename on one origin must not cut the input off from the other ones. Until then it
keeps pulling the old id through the alias.

Inside a cluster a change of shared config is made on the controller only: a node that is not the controller leaves
such a reference to the controller, which follows the same way (it is a subscriber of the other nodes too).

**Where to see it.** The plan of a rename lists the servers that follow (`link_followers`), the review dialog and the
message after the save name them, and the stream's header shows "Also reachable on the link as `<old>` until ..."
with who followed. `GET /api/v1/link/renames` has the details on both sides ([api.md](api.md)).

**Limits.** A subscriber that does not speak this (an older gammity, another client) keeps using the old id until
the alias ends, and then gets `404`: change it by hand within the 24 hours. A server outside the grant learns
nothing (the old id is `404` for it, like any stream it may not see). A shared stream renamed on the controller of
a cluster keeps its old id as an alias on the controller only (the other nodes receive the new config, not the
rename). An input that pulls it only from other nodes does not learn the rename; one whose `from` also names the
controller (or a group with it) follows, because the other nodes then answer that they no longer have the old id.

## SRT as a transport

HTTP-TS is the default way to pull a stream, and it is the right one on a good network. Over a lossy path (between
sites, over the internet) TCP stalls the whole stream on every lost packet, and SRT recovers the loss within a latency
you choose. The link therefore has a second transport, SRT, with the same keys, the same grants and the same failover.

**Publisher.** `link.srt` chooses how the link offers SRT (Settings, Link & cluster, Link: "Streams over SRT"):

| `link.srt` | What peers get |
|---|---|
| `auto` (default) | One SRT listener of the link for the whole server, on an automatic port; every caller is authorised with its link key. |
| `outputs` | No listener of the link. A stream goes over SRT only through its own `srt` output in listener mode; streams without one are pulled over HTTP-TS. See [SRT through the streams' own outputs](#srt-through-the-streams-own-outputs). |
| `off` | HTTP-TS only. `link.srt_port: 0` is the older spelling of `off` and keeps working. |

In `auto`, nothing else needs setting: one SRT listener per process serves every peer and every stream on all IPv4 addresses.
A caller names the stream it wants in its SRT stream id, so the port is one per server, not one per stream, and it has
nothing to do with the ports of `srt` outputs. Without `link.srt_port` the listener starts on UDP 8890, or on a port
the system picks when 8890 is taken (by another program, or by an `srt` input or output of the config in listener
mode), and the descriptors announce the port it runs on, so subscribers need no setting. Set `link.srt_port` to keep
the port fixed (a firewall rule, a port forward); it is only used in `auto`:

```json
{ "link": { "id": "origin-ams", "srt_port": 9100,
            "peers": [ { "id": "edge-1", "key": "${env:GAMMITY_LINK_KEY_EDGE_1}" } ] } }
```

The listener starts when there are peers (or a cluster), stops when they go or `link.srt` leaves `auto`, and moves
when the port changes; an automatic port moves when a configured `srt` listener wants it. No stream, no HTTP pull and no running SRT pull is touched by that
(a pull that is running is never cut by a change of the listener, only by the rules that cut any pull: a removed or
disabled peer, a stream that left the grant, a changed filter). A port that cannot be bound is retried every 10 s and
shown in `GET /api/v1/link` (`srt.error`; `srt.port` is the port in use, `srt.automatic` says it was picked). Open
the UDP port in the firewall for the peers (with an automatic port: 8890, or set `link.srt_port`). The HTTP link listener is
still needed for the pull: the subscriber uses it for `hello`, the descriptor and the watch. The descriptor of a stream
offers `srt` (port and latency) while the listener runs and the stream's `link` output lists `srt` in its
`transports` (the default).

**Subscriber.** Ask for it per input or per upstream:

```json
{ "type": "gammity", "id": "main", "from": ["origin-ams"], "transport": "srt", "latency_ms": 300 }
```

`transport` is `http`, `srt` or `auto`; `auto` takes the upstream entry's `transport` and is HTTP-TS unless that says
`srt`, so nothing changes for an existing config. The pull connects to the host of the upstream's URL and the UDP port
in the descriptor; `link.upstreams[].srt_port` names another port when the publisher is reached through a port
forward. The latency is the largest of the input's `latency_ms`, the upstream entry's `srt_latency_ms` and the
publisher's offer (200 ms by default). An explicit `srt` is **never silently HTTP**: when the upstream does not offer
SRT for the stream (`srt: off` there, or its `link` output offers HTTP only) or the handshake is refused, that
provider fails and the next provider, or a backup input, takes over. Providers, stickiness, failover, `timeout_s` and
the loop check are the same as for HTTP; the transport is per pull, so one upstream can serve one stream over SRT and
another over HTTP at the same time.

**What is shown.** The publisher lists the SRT pull as a peer session with transport `srt` and, from the sender's side,
the round-trip time, the packets lost on the way to the peer and the packets sent again (`sessions[].srt` in
`GET /api/v1/link`). The subscriber shows `transport: "srt"` on the input with its latency, round-trip time and, from
the receiver's side, packets lost, recovered by a retransmission, and given up on (`inputs[].srt`). A pull with
`dropped` above 0 lost data that could not be recovered within the latency: raise it.

### SRT through the streams' own outputs

With `"srt": "outputs"` the link runs no SRT listener of its own. The descriptor of a stream offers SRT (as
`srt_output`, with the output's port and the larger of the two latencies) when the stream has an enabled `srt` output in
listener mode that a subscriber can call with nothing typed in:

- no `streamid` and no `packetfilter` (the subscriber could not know them), not on the shared SRT port
  ([srt-shared-port.md](srt-shared-port.md), which needs a stream id), and not bound to a loopback `host`;
- its `passphrase` is the link SRT passphrase (below): both empty, or the same. An output with another passphrase, or
  with none while the link has one, is not offered, and validation says so at the output's `passphrase`. The link never
  carries an output's own passphrase.

A stream without such an output is pulled over HTTP-TS, also by an input or a cluster rule that asks for SRT: the
descriptor says so (`hints.srt_http_fallback`), so this is not the "never silently HTTP" case of a publisher that
offers no SRT at all. The pull is an ordinary caller of the output: it is not signed with the link key, it counts
against the output's `max_clients`, the output's (or the stream's) `play` policy applies to the subscriber's address,
the output's component filter and stage decide what it carries, and the publisher shows it with the output's sessions
rather than as a peer session. Which peers learn of the port is still decided by the grants (only a peer that may read
the stream gets its descriptor), but the output itself is open to anyone who can reach the port, as any SRT output is.
Use `auto` when the link keys should guard SRT.

### The link SRT passphrase

`link.srt_passphrase` (10 to 79 characters, `${env:NAME}` recommended) is an optional passphrase for SRT over the
link. Empty, nothing changes: in `auto` every pull is still encrypted (AES-256) with a key derived from the caller's
link key; in `outputs` only outputs without a passphrase are offered (and their pulls are not encrypted).

- In `auto` it is mixed into the key of every pull (an HMAC of the key-derived passphrase over the link passphrase): a
  caller needs both its link key and the passphrase.
- In `outputs` it is the passphrase the streams' SRT outputs must have to be offered, and subscribers use it to call
  them.

It is set once for a cluster: `"defaults"` of `cluster.sync` shares `link.srt` and `link.srt_passphrase` (they can also
be named alone, `"link.srt_passphrase"`), so every node publishes and subscribes with the same one. A server outside
the cluster that pulls from it sets the passphrase on its upstream entry, `link.upstreams[].srt_passphrase`; without
one, a subscriber uses its own `link.srt_passphrase`. The passphrase never travels over the link: a descriptor only says
that one is needed (`"passphrase": true` on the SRT offer), and a subscriber that has none fails that provider with a
reason that says so (an input that asked for SRT then moves on to the next provider or a backup input). It is redacted
like every secret in the API, the dashboard and the logs.

### How a caller is authorised

The listener never accepts a caller on trust. The decision is taken **during the SRT handshake**, before the sender
transmits a byte, and a caller that fails it gets an SRT reject code and nothing else.

1. The caller announces itself in the SRT stream id, in the structured form
   `#!::r=<stream>,u=<peer>,t=<unix ms>,n=<nonce>,s=<hmac>` (at most 512 bytes, exactly these five fields, plain
   names only): the stream it wants, its peer id (`link.peers[].id`), its clock, 16 random bytes as a nonce, and
   the hex HMAC-SHA256 of the string `gammity-link-v1-srt`, the publisher's link id (the audience, as for HTTP), the
   stream, the peer, the time and the nonce, one per line. The key is the one of the HTTP link (HKDF-SHA256 of the
   peer's key, the same key ring and the same rotation: the current key, `previous_key`, and the key of a coming
   rotation); the first line of the string keeps a signature of one use from being valid in another.
2. The publisher checks, with the same work for every refusal: the format; the 30 s window of the clock; the
   signature (an unknown or disabled peer is refused as a bad signature, after the same HMAC work, so peer ids cannot
   be probed); the peer's `allow` list against the UDP source address; that the nonce was never seen for this peer
   (a recorded stream id is useless: it is refused as a replay, also across a restart of the listener within
   the window); the grant (the stream is visible to the peer and its `ts` share is given); and `max_streams` (the
   handshakes that are still in flight count).
3. A refusal is the SRT reject code 1401 (unauthorised: format, window, signature, address, replay), 1403 (forbidden:
   the stream is outside the grant or its TS is not shared) or 1402 (overload: `max_streams`). Refusals are counted in
   `gammity_link_refusals_total{reason}` and reported like those of the HTTP link (one log line and one
   `link_peer_refused` event per peer and minute); a stream outside the grant is not an authentication failure and is
   only logged at debug level.
4. The connection is **encrypted with AES-256**, and nothing else is served: the passphrase is mandatory (a caller
   with a valid signed stream id but no passphrase is refused in the handshake with an encryption mismatch), and a
   caller that announces another key length (libsrt lets the caller choose) is closed before a byte is sent. The
   passphrase is its own: the 64 hex characters of
   `HKDF-SHA256(peer key, "gammity/link/v1/srt")` of the key that verified the signature, set on the connection from
   the verified peer id before libsrt reads the caller's key material. The passphrase is derived, not the key, and is
   never written to a log, an error, the status or the API. A caller that signs with a key it does not hold cannot
   complete the handshake, and neither can one that replays a recorded stream id: it does not have the key.

### Threat model

| Who | What they can do | Why it does not work |
|---|---|---|
| Anyone who can send UDP to the port | Probe, flood, send malformed stream ids | Every packet is bounded work (format, one HMAC); no state is kept for a caller that failed; the listener refuses with a reject code and sends no stream data; refusals are rate limited in the log and event stream and counted in a metric. UDP floods are a network problem: firewall the port to the peers' addresses, and set `allow` on the peers. |
| A caller without a key | Guess a peer id and stream | The signature needs the key; an unknown peer and a wrong signature cost the same and look the same. |
| An observer on the path | Record a stream id and replay it | The nonce is remembered for the time window (30 s each way) and a replay is refused. The observer also lacks the key for the passphrase, so a replay could not complete the handshake anyway. A recorded stream id can only make the one genuine handshake that has not completed yet fail once (it burns the nonce); the subscriber then retries with a new one. |
| An observer on the path | Read the stream | It is AES-256 encrypted with a passphrase derived from the link key. |
| A peer | Read a stream outside its grant, one whose `ts` share it was not given, or more pulls than `max_streams` | Checked in the handshake against the same grants as HTTP (`visible`, the `ts` share, the stream's `link` output and `peers`). A peer that is removed or disabled, or whose grant is narrowed, loses its running pulls within a second (the same session registry as HTTP). |
| A peer that reconnects in a loop | Burn CPU or nonces | Handshakes of a peer share the token bucket of its small routes (40 burst, 20 per second); refused callers are not queued anywhere, so a flood of them cannot hide a real caller's connection. Cluster nodes are not limited. |
| A peer with a skewed clock | Be refused | The window is 30 s; `hello` over HTTP shows the clock skew. |

What SRT does **not** protect: the stream id is sent in the clear (it holds no secret: peer id, stream id, time, nonce
and a signature that is valid once), and the metadata of the connection (addresses, sizes, timing) is visible, as for
any encrypted UDP. The key of a peer is both the HTTP signing key and the source of the passphrase, so a leaked key
exposes both; rotate it as described in [Rotating a peer's key](#rotating-a-peers-key) (during a rotation the publisher
accepts the previous key's signature and passphrase, and the subscriber signs with the key it was configured with).
The clocks must agree within 30 s on both sides, as for HTTP.

### SRT inside a cluster

The same listener serves the other nodes of a cluster; it runs on every node (on its automatic port unless
`link.srt_port` is set there; no `link.peers` is needed). Set `transport: "srt"` on a `gammity` input whose `from` names nodes or groups. A node
signs the stream id with the link keys of the cluster secret (the same ones as its HTTP pulls) to the id of the node it
pulls from, and gets every stream, unfiltered, as over HTTP. Node ids and `link.peers` ids stay strictly apart, as at
the HTTP guard: a node id is never taken for a peer and the other way round. The descriptor of a node offers `srt` when
its listener runs and the stream's `link` output (if it has one) allows it; the pull then goes to the host
of the node's cluster URL and the UDP port of the descriptor. Instead of naming `transport: "srt"` on every input,
`cluster.transport` and `cluster.transport_rules` choose the transport per hop between nodes, by pair of nodes, groups
or zones ([cluster.md](cluster.md#transport-per-hop-srt-between-sites)); the input's own `transport` still wins.

## The effective config: derived streams and parts

What the link brings is not copied into your config file. The server runs the **effective config**:

```text
effective config = config file + derived overlay
overlay          = derive(config file, link state)     pure, recomputed when either changes
```

The overlay is applied through the same diff and apply path as a change of the file, so a derived stream starts,
changes and stops exactly like a configured one, and a change of the overlay touches only what it changes: a stream
added upstream starts exactly that stream, an output derived for a running stream starts only that output (neither
the stream nor its input restarts), metadata changes nothing that runs.

Two kinds of derived things:

- **Whole streams**, from a mirror rule (below).
- **Parts of a configured stream**: the metadata of the upstream for a stream with a `gammity` input and
  `mirror.meta` (default on): `name`, `description`, `category`, `tags`, `tvg_id`, `logo` (only an absolute
  `http(s)` URL travels) fill the fields your stream leaves unset; and the guide (`mirror.epg`, below). An explicit
  local value always wins. The preview (`mirror.preview`, below) is derived the same way: an output; and so is
  catch-up (`mirror.dvr`, below): a `dvr` section.
- **EPG sources**: the guide of an upstream is a derived source `_link_<upstream>`. Ids that start with `_` cannot
  be configured (and neither can `link` on a source), so a derived source never clashes with one of yours.

Derived things are marked and read-only:

- `GET /api/v1/streams` lists configured and derived streams. A derived stream has `origin` (`origin: "link"`,
  `reason` such as `mirror rule "tv"`, `providers`, `rule`); a configured stream with derived parts has `derived`
  (`kind`, `id`, `origin`). The dashboard shows a *derived* badge and a note on the stream page.
- `PUT`, `PATCH`, `DELETE`, `rename`, `enable` and `disable` of a derived stream answer `409 derived_stream`.
  Override one by adding a stream with the same id to your config: a configured stream always wins (the clash is
  shown in `derived_warnings` of `GET /api/v1/link`).
- `GET /api/v1/streams/{id}` of a configured stream answers the stream as it is in your file, so an editor never
  saves a derived part back.
- Nothing derived ever reaches the config file, `GET`/`PUT /api/v1/config`, the config versions or the audit log.

Without mirror rules, `gammity` inputs or a `cluster` section nothing is derived and nothing extra runs: the
effective config is the config file itself.

## The guide: the EPG of a linked stream

A stream that is pulled over the link brings its programme guide with it, without configuring anything on the
subscriber: no EPG source, no channel mapping, no second XMLTV download.

**The publisher** offers `GET /link/v1/epg.xml.gz`: one gzip-compressed XMLTV document with the channels of the
streams the peer may see, whose effective `share` has `epg` and that have an `epg` section. The channel id is the
stream id and the display name the name of the stream (with the `meta` share; else the name of the guide channel), so
the subscriber needs no mapping; two streams that use one guide channel get a channel each. A stream outside the
peer's grant or share is never in it, and nothing of its guide.

- The document is built by the XMLTV export builder, off the request path, and kept per distinct set of channels:
  two peers that see the same streams share one document, at most 16 documents are kept (least recently used out).
  It is rebuilt when the guide store changed, at most once a minute (a document built before one of its sources had
  loaded is rebuilt as soon as the store moves).
- `ETag` (the digest of the document) and `If-None-Match` work; `304` costs nothing. The answer is signed over the
  literal `streaming`, like the transport stream; its integrity is the job of TLS.
- The route has the rate limit of the small routes and answers `404` when none of the peer's streams has a guide it
  may read.
- The watch and the catalogue carry `epg_revision` (it moves whenever any guide source of the publisher changed) and
  every descriptor `epg.revision` (it moves when the programmes of that stream's channel changed). The descriptor's
  `epg.eit_in_ts` is true when the stream generates EIT itself (an `epg` section with `present_following` or
  `schedule` on, and `psi.mode: "regenerate"`) or when the analyzer saw present/following EIT for its service in the
  stream; `epg.tot_in_ts` is true when the stream carries a TOT or TDT.

**The subscriber** derives, for every stream with an enabled `gammity` input whose `mirror.epg` is on (default), whose
upstream descriptor has an `epg` block and that has **no `epg` section of its own**:

- one EPG source `_link_<upstream>` per upstream that at least one stream needs (for the anonymous upstream of an
  inline input `_link_inline.<stream>.<input>`), of type `xmltv` with `link: "<upstream>"` and the upstream's URL
  below `/link/v1/epg.xml.gz`. It is an ordinary source in the effective config (`GET /api/v1/epg/sources` shows its
  state, channels and events; exports with no `sources` list include it), with one difference: its bytes come
  through the signed link. The request is signed with the upstream's key and the answer is verified before the first
  byte reaches the parser; the XMLTV parser limits (compressed and decompressed size, time) apply unchanged. Only the
  channels that a local stream references keep their programmes (the usual demand filter).
- an `epg` section for the stream: `source` `_link_<upstream>`, `channel` the upstream stream's guide channel,
  `language`, `charset` and `schedule_days` of the upstream, and `xmltv_id` set to what the stream's playlist `tvg-id`
  is (its own `tvg_id`, the upstream's with `mirror.meta`, else its id) when that differs from the channel id, so the
  XMLTV export and the M3U carry the channel under the same id.

**EIT is never generated twice.** When the transport stream already carries the EIT (`epg.eit_in_ts`), the derived
section sets `present_following` and `schedule` to `false`: a section like that generates nothing and the EIT of the
input passes through (with the ids rewritten, as always). Otherwise the subscriber generates present/following and
schedule from the mirrored guide, like for any stream with an `epg` section. This is a general rule: an `epg` section
with `present_following` and `schedule` both `false` only points the stream at a guide channel (API, exports,
playlists); it neither replaces nor drops the EIT of the input. A stream restarts once when the descriptor of its
upstream first shows a guide to generate from, and once when `eit_in_ts` changes.

An `epg` section of your own always wins: the stream keeps it, and no source is derived for it.

**Refreshing.** The source refreshes when the guide at the upstream moved (`epg_revision` of the watch, `epg.revision`
of the cached descriptors), at most once per 30 s per upstream, then once more 62 s after it last moved (the publisher
builds its document at most once a minute, so the first answer can still be the old one), and every hour (`refresh_s`)
as a safety net. A change of a guide file at the publisher reaches the subscriber within about 70 s at the defaults.
The timing can be changed with the environment variables `GAMMITY_LINK_EPG_REBUILD_S` (publisher, 60),
`GAMMITY_LINK_EPG_REFRESH_S` (subscriber, 30) and `GAMMITY_LINK_EPG_FOLLOW_UP_S` (subscriber, 62), in seconds; they exist
for tests and for operators with a guide that changes all the time.

A stream of a mirror rule gets its guide the same way. `mirror: { "epg": false }` on the input (or the rule) turns it
off.

## The preview: the picture of a linked stream

When the upstream makes a preview picture of a stream, the subscriber shows it **without ffmpeg** and without
configuring anything.

**The publisher** offers `GET /link/v1/streams/{id}/preview.jpg` to peers with the `preview` share: the picture of the
stream's first enabled preview output (an output with `mode: "disabled"` makes none, so it offers none). In mode
`enabled` it is the cached picture; in mode `on_demand` a request makes a picture exactly as a viewer's request does,
within the process's `settings.preview_concurrency`. An output that itself relays (`source: "link"`) passes on the
picture of its own upstream, so a stream can be handed on from server to server. The answer is a JPEG of at most 2 MiB
(a larger one is refused, not cut), signed over its body, with an `ETag` and `304` for `If-None-Match`, and
`Cache-Control: no-store`. The descriptor's `preview` block says how often it changes (`interval_s`: the interval of
mode `enabled`, the cache time of mode `on_demand`) and how wide it is.

**The subscriber** shows it through a preview output with `source: "link"`:

```json
{ "type": "preview", "id": "preview", "source": "link" }
```

You do not have to write that output. For every stream with an enabled `gammity` input (and every stream of a mirror
rule) whose `mirror.preview` is on (the default), whose upstream descriptor has a `preview` block and that has **no
preview output of its own** (enabled or not: a local one wins), the effective config gets exactly this output. When
the upstream switches its preview off the output goes away again; neither case restarts the stream or its input. The
picture stays behind the local play policy exactly like a decoded one (`/preview/{id}.jpg`, the API route and the
dashboard tiles work unchanged).

How the relay works:

- **Only on request.** It never fetches without a viewer or a dashboard asking, there is no polling. A request older
  than the cache time (the upstream's `interval_s`, at least 2 s) makes one conditional request (`If-None-Match`) to the
  upstream, and a `304` makes the cached picture current again.
- **Which upstream.** The one the stream is pulled from now; else the first `gammity` input whose descriptor has a
  `preview` block. The picture is cached per upstream and stream id at the upstream, so one stream's picture is never
  served for another.
- **One request for everybody.** However many viewers ask at once, the upstream is asked once (also while it fails: a
  failed request is not repeated within a second).
- **Stale on error.** While the upstream cannot be reached the last picture is served, marked stale
  (`X-Preview-Stale: 1`), for up to five intervals after it was last current; after that the answer is
  `preview_unavailable` with the reason. When the upstream says it has no preview any more the answer is
  `preview_disabled`.
- **Only JPEGs.** A body that is not a complete JPEG (or is larger than 2 MiB) is refused before it is cached, and
  the previous picture stays.
- **No ffmpeg.** Nothing is decoded or buffered here: `settings.ffmpeg_path` may point nowhere. `mode`, `width` and
  `quality` of such an output are ignored (a validation warning when set). A `source: "link"` output needs a
  `gammity` input in its stream (validation error otherwise).

`mirror: { "preview": false }` on the input (or the rule) turns the derived output off.

## Catch-up: the archive of a linked stream

When the upstream records a stream (`streams[].dvr`) and shares catch-up with you (`dvr` share), the stream has
catch-up on your server too, **without an archive of its own**: every catch-up request is authorised by your server
and relayed from the upstream.

**The publisher** answers `GET /link/v1/streams/{id}/dvr/<file>` for every file of the catch-up routes (see
[DVR](dvr.md#catch-up-over-hls): playlists, segments, timeshift, clip export, `recording_status.json`, thumbnails) with
its normal archive code in a *peer mode*: no play policy (the peer's grant is the policy), no viewer session, never
encrypted (no `EXT-X-KEY`, no key route; the subscriber encrypts or refuses on its own side), no Flussonic alias.
The limits stay, counted **per peer**: `max_clip_h` and `max_event_h` of the stream, at most
`settings.dvr.max_exports` clip exports, at most the peer's `max_streams` timeshift streams, and 8 requests at a time
for playlists, segments and thumbnails (a running timeshift stream or export does not hold one of these 8). A stream outside the peer's grant is a 404, a stream without catch-up `no_dvr`, a
peer without the `dvr` share `not_shared` (403). The descriptor's `dvr` block lists the recorded ranges (moved at
most every 10 s).

**The subscriber** relays through a `dvr` section with `sync`:

```json
"dvr": { "enabled": false, "sync": { "from": "input", "mode": "proxy" } }
```

| Field | Default | Meaning |
|---|---|---|
| `sync.from` | `"input"` | `"input"`: the upstreams of the stream's `gammity` inputs (the one each pulls from now first, then the others in order); or a list of upstream ids (`link.upstreams`). Only upstreams whose descriptor has a `dvr` block are asked; when one cannot be reached the next one is. |
| `sync.mode` | | `proxy`: relay catch-up from the upstream. `mirror`: keep a byte-identical copy of the upstream's archive here (below). `repair`: record here and fill the holes of the archive from the upstream's (below). |

For every stream with a `gammity` input whose `mirror.dvr` is `proxy` (the default), whose upstream descriptor has a
`dvr` block and that has **no `dvr` section of its own**, the effective config gets exactly the section above
(`enabled: false`: nothing is recorded here). When the upstream stops sharing catch-up the section goes away again;
neither restarts the stream. `mirror: { "dvr": "off" }` turns it off.

**Record here and fill from the upstream.** With `enabled: true` (and a retention) next to `sync.mode: "proxy"` the
stream records itself and only relays what its own archive lacks: a range it covers is answered from its own disk,
a range from before it started recording (or from a hole) comes from the upstream when the upstream has it.

What a relayed request goes through, in this order:

1. The local checks of a local archive: the strict file-name patterns, the method, the **local** play policy
   (`dvr.play`, else the normal precedence, with the viewer's token or login), the per-client request limit. A
   viewer your policy refuses never causes a request to the upstream.
2. The local limits (`max_clip_h`, `max_event_h`) and, for a clip export, a place among the local
   `settings.dvr.max_exports`.
3. The request to the upstream: the file name rendered again from the parsed values, and of the viewer's request only
   a single plain `Range` and `If-None-Match`. Never the viewer's query string, cookies, `Authorization`,
   `X-Forwarded-For` or anything else. The hop counter `X-Gammity-Link-Hops` counts servers in a chain (A → B → C);
   more than 4 are refused (`508`).
4. The answer: the upstream's status, `Content-Length`, `Content-Range` and `ETag`; `Content-Type` and
   `Cache-Control` are set here from the kind of file, exactly as for a local archive, with
   `X-Content-Type-Options: nosniff`, and a clip's `Content-Disposition` is rendered again with your stream id.
   Playlists and thumbnail tracks are checked line by line: a catch-up file name gets the viewer's query string (so
   a token travels along to the segments, as on a local archive), tags and cue timings pass, and anything else (an
   address, another host, a tag with a `URI=` such as `EXT-X-KEY` or `EXT-X-MAP`) cuts the body off; their
   `If-None-Match` and `ETag` are not relayed. A redirect to a thumbnail's keyframe is rendered again below the
   viewer's own path (anything but a plain file name is a `502`). The viewer never sees the link key, an upstream
   address or a link path.
5. The local session is opened or continued exactly as for a local file (HLS session for playlists, segments and
   thumbnails, an HTTP-TS session for the TS forms, all with output `dvr`).

An upstream that cannot be reached is a `502` (`upstream_unavailable`), a busy one (`429`, `503`) a `503` with
`Retry-After`; its `404` and `416` pass. A `HEAD` of a timeshift or clip export is answered here from the
upstream's ranges and never starts a stream or an export there. A growing playlist (`index-{from}-now`,
`timeshift_rel-{s}.m3u8`) keeps the source (here or upstream) it started with while the viewer keeps asking. The
body is moved
at the viewer's pace, at most 64 KiB at a time: a viewer that stops reading holds one piece, the upstream connection
backs up, and after 10 s the request ends as a slow consumer. The paced forms (`timeshift_*.ts`) arrive as the
publisher sends them.

`recording_status.json`, `GET /api/v1/streams/{id}/dvr` (with `sync` and `remote_ranges`) and the `dvr` block of
this server's own descriptor (a stream that relays is offered again to the next server) show the local ranges merged
with the upstreams'.

**Encryption needs the data here.** `dvr.encryption` together with `sync.mode: "proxy"` is a validation error (use
`mirror`); a relayed request never answers clear content for a stream whose config demands encryption.

### Mirror: a copy of the upstream's archive

With `sync.mode: "mirror"` your server keeps a **byte-identical copy** of the upstream's archive in its own DVR and
serves catch-up from it like from a recorded archive: encryption (`dvr.encryption`), thumbnails, the programme list
and every catch-up URL work locally, and keep working when the upstream is gone. Your server does not record the
stream itself (no recorder output); the mirror writes the archive.

```json
"dvr": { "retention_h": 168, "sync": { "from": "input", "mode": "mirror" } }
```

- `enabled` must stay `true` (a mirror keeps an archive) and, as for any archive, `retention_h` or `max_size_gb` is
  needed; retention is local (the copy is trimmed by your retention, not the upstream's).
- The upstream must share the **raw archive**: the peer entry there needs `dvr_mirror` in its `share` (never part of
  the default), and so must the stream's `link` output when it narrows the share. Without it the mirror copies
  nothing, its state is `not_shared`, and catch-up is **not** relayed instead.
- `mirror: { "dvr": "mirror" }` on a `gammity` input (or a mirror rule) derives the section for a stream that has no
  `dvr` of its own: `{ "enabled": true, "retention_h": <the upstream's>, "sync": { "from": "input", "mode": "mirror" } }`
  (a week when the upstream names no retention).

**What is copied.** The publisher offers `GET /link/v1/streams/{id}/dvr/extents?from=&to=` (Unix seconds, optional):
every extent with its start and end, first and last sequence, whether it is sealed, the committed length of its data
and its index, its record count and, for a sealed extent, the SHA-256 of its data. Then ranged reads of one file,
`GET /link/v1/streams/{id}/dvr/extents/{YYYY-MM-DD}/{HHMMSS}.idx` or `.ts` (`day` and `name` are parsed as digits
only, nothing else can name a file): only committed bytes (of the extent being written, up to its last complete
record and the data that record names), at most 8 MiB per request, `206` with `Content-Range` (the total is `*` while
the extent grows), `416` past the end; `?wait=1` on an index read waits up to 2 s for bytes beyond the range start.
Reads never go through the recorder, so a mirror cannot slow a recording; every answer is signed like a stream. A
stream that only relays catch-up has no raw archive (`no_dvr`). A peer gets at most 4 lists or reads and 4 index
long polls at a time; one more is answered `429 busy` with `Retry-After: 1` (the mirror waits a second and asks
again, without ending its session). The checksums of the list come from a cache filled once per sealed extent. A
list names at most 4096 extents, the newest; `"truncated": true` says older ones exist (ask again with `to` set to
the start of the first one).

**How it is copied.** One worker per mirrored stream, with at most two transfers against one upstream at a time:

- the **live tail** follows the upstream's open extent: it long-polls the index and copies the data of every new
  record, data first, then a sync of the data, then the record (the recorder's order, so a crash of your server
  leaves exactly the state a crash of a recorder leaves; recovery at the next start cuts and seals it as usual). When
  the upstream rolls to a new extent the tail takes it over.
- the **backfill** downloads the sealed extents that are missing, oldest first, within your retention (with a
  minute of margin, and under `max_size_gb` only what fits in 90 % of it). Downloads go to resumable part files in
  `<archive>/.mirror/`, are verified (header, every record's CRC and offset, the seal, the lengths, the SHA-256) and
  are then moved into place: data, checksum, index last. A crash before the index is in place leaves nothing that
  recovery keeps; a part file is continued at the next start.
- Names, times and sequence numbers are the upstream's. A sealed local extent is never rewritten or deleted by the
  mirror (retention deletes as usual). When your server restarts in the middle of an extent, its recovery seals what
  it has; the rest of that extent arrives as a *continuation*, a new local extent named after its first record. So
  every extent is byte-identical to the upstream's except the one that was open at a crash, which is split in two
  (together the same records). A copy never overlaps local data of another archive: such ranges are skipped.
- When the upstream itself crashed and sealed its extent shorter than what was already copied, the copy keeps its
  records (it is never shortened).

`settings.dvr.sync_mbps` caps the bandwidth of all mirrors together (Mbit/s, default: no cap; takes effect at once).
The cap and the two transfer slots per upstream count data reads (whole extents and the tail's segments); the
tail's index long polls carry a few bytes and are not counted.

**When things go wrong.**

- A session that ends while the tail is open (the upstream was busy, restarted, a read timed out, the share was
  withdrawn for a while) leaves the tail as it is: the next session resumes it in the same local extent when the
  upstream still has that extent, else seals it first. Only a write problem here seals it at once.
- A download that is refused (its checksum, its index or its place) or that vanished upstream is not repeated at
  once: that extent waits 1 minute, doubling with every further refusal up to 1 hour (the reason shows in
  `sync.error`). Data or a checksum file without an index under the extent's name (a placement that crashed before
  its index was in place) is removed before the next placement; any other file under the name is left alone.
- An archive that takes no writes (paused, disk pressure, also with `on_full: "pause"`, disabled) stops the mirror
  like a recorder: the tail is sealed, the state is `paused`, and the copy goes on when it takes writes again. A
  removed archive is never created again by the mirror, and a renamed one is followed (the extent of the tail is
  sealed in its new place and the tail continues in a new extent).
- `DELETE /api/v1/streams/{id}/dvr?before=` on a mirror stores the time as a floor (`<archive>/.mirror/floor`): the
  mirror never copies anything that ends before it again, also after a restart.
- After an identical tail extent is sealed, its checksum is compared with the upstream's; a difference is logged and
  counted in `sync.diverged` (the copy is kept; it should never happen).

**Providers.** `sync.from` names them as for `proxy` (`"input"`: the stream's `gammity` inputs, the one each pulls
from now first). Every one that offers the raw archive is asked for its list; the one copied from so far stays
first while it holds the copy's newest sequence, then the one with the newest data and the most complete range
within your retention, and on a failure the next one. Only an upstream with the same archive (a chain of mirrors of
one recording: the same names and sequences), or one whose newer data all have higher sequences, can continue a copy.
An upstream that records the same source independently starts its sequences elsewhere: when it is the only one left,
nothing is copied from it and the state is `provider_incompatible` (with its name in `sync.error`) until a usable
upstream is back; data of another archive over the same time are never mixed in.

**Status.** `GET /api/v1/streams/{id}/dvr` has `sync { mode: "mirror", provider, state, lag_s, bytes_behind, error }`;
`state` is `starting`, `syncing` (copying missing extents, or the tail is behind), `live` (complete within the
retention and level with the upstream's open extent), `not_shared`, `unavailable` (no upstream reachable),
`provider_incompatible`, `paused` or `error` (writing the copy failed; retried). `diverged` counts sealed copies
whose checksum differs from the upstream's. `lag_s` is how far the copy's newest data are behind the upstream's.
Metrics: `gammity_dvr_sync_lag_seconds{stream}` and `gammity_dvr_sync_bytes_total{stream}`. A copy more than 60 s
behind sends the event `dvr_sync_lag` (at most once a minute per stream).

### Repair: fill the holes of a recorded archive

With `sync.mode: "repair"` your server records the stream itself and uses the upstream only to fill the **holes** of
its own archive: the time it was down (a restart, a crash, an update). Two servers that record the same source and
name each other this way keep each other complete, without a `cluster` section:

```json
"link": { "id": "b",
  "peers": [{ "id": "a", "key": "...", "share": ["ts", "meta", "dvr", "dvr_mirror"] }],
  "upstreams": [{ "id": "a", "url": "https://a.example:8443", "peer": "b", "key": "..." }] },
"streams": [{ "id": "news", "inputs": [ ... ], "outputs": [{ "type": "link", "id": "link" }],
  "dvr": { "retention_h": 168, "sync": { "from": ["a"], "mode": "repair" } } }]
```

and the same on `a` with the names swapped. `enabled` must stay `true` (a repair needs a recording) and the upstream
must share the raw archive (`dvr_mirror`); without it nothing is imported and the state is `not_shared`.
`dvr.encryption` is allowed (the data are here).

**What a hole is.** A gap of more than 2 s between two extents of your archive (an outage of the recorder, and a pause
while the stream is off air, always end an extent and start a new one when it comes back), inside your retention
(with a minute of margin) and above the floor of a `DELETE ?before=`. The time before your oldest extent and after your newest one is not a hole: there is
nothing on one side to fit into (a server that starts recording later does not copy the past; relay it with
`proxy`, or the range fallback below). Gaps inside an extent (segments dropped on a full queue) are not filled either.

**What is copied.** Shortly after the start (5 s, so the recorder has written its first segment after the outage) and
then every minute, the repair lists the upstream's extents around the holes (the extents API of the mirror), reads
their indexes and takes, per hole, the upstream's whole segments that fit into it: each may overlap your data on
either side by at most 1 s, must start after your last segment before the hole and end no more than 1 s into your
first one after it, and the segment starts of your archive keep increasing. When several upstreams are named, the
one that fills most of the hole is used. A hole that holds no whole upstream segment stays (it is counted in
`holes`, not in `pending`) and is looked up again after 5 minutes, doubling up to an hour (an upstream may fill it
later, for example by its own repair).

**How it is stored.** The segments of one upstream extent become one new local extent with the *imported* flag in its
header: the data range is downloaded into a resumable part file in `<archive>/.mirror/` (paying the bandwidth cap and
using one of the two transfer slots per upstream, shared with mirrors; the part's name carries a hash of the
upstream's records, so a part of another version of the range is never continued, and the part of a hole that waits
for a retry is kept), every segment must start with a TS sync byte, the index is built here and both are verified
and moved into place exactly like a mirrored extent: data, checksum, index last. The copy floor is checked again at
the placement itself, so a `DELETE ?before=` during a download is never undone (this holds for mirrors too). A crash leaves either
nothing (recovery removes data without an index) or the whole extent; a half-filled hole is a smaller hole at the next
pass, finished but never imported twice. Sealed local extents are never touched, and an import that would overlap
local data is refused.

**Sequence numbers.** The recorder jumps its counter by the downtime in seconds at every start and after every pause
while the stream was off air, so a hole has about one free number per second. Imported segments are numbered by
time: every run of contiguous segments starts at the last number before the hole plus one plus its seconds after the
data before the hole, then counts up. So a gap that stays inside an import (the upstream lacked part of the range
too) keeps free numbers for a later import from another upstream. Numbers stay strictly increasing in time, one
always stays free before your data after the hole, so playlists show a discontinuity at both joins (the first
imported segment carries the discontinuity flag too). A hole without any free number (written before this
reservation existed) is *unfillable*: it is never looked up and counted in `unfillable`. Times, durations and data
are the upstream's.

**Catch-up while a hole is open.** A range the archive does not hold yet is relayed from the upstream as with
`proxy` (the range fallback above; it needs the upstream's `dvr` share, and never for a stream with
`dvr.encryption`). An import counts only once its extent is in place, so a range is relayed until then and served
from your disk afterwards. `GET /api/v1/streams/{id}/dvr` shows your own ranges only.

**When things go wrong.** An upstream that cannot be reached, or fails during a pass, is asked again soon (5 s,
doubling up to a minute); a busy one is asked again within the pass. An import that is refused (its checksum, its
place) or whose data vanished upstream waits 1 minute for that hole, doubling up to 1 hour. An archive that takes no
writes (paused by the operator, disk pressure, disabled) is not written to; a removed one is never created again. The
recorder's own pause while the stream is off air does not stop the repair.

**Live playlists.** An import fills the past, and a live sliding playlist (`timeshift_rel-{s}.m3u8`, an event
playlist) whose window contains the hole gets the imported segments inserted in the middle of the window at its next
reload (their sequence numbers lie between their neighbours'); a hole just before the window raises the playlist's
`EXT-X-DISCONTINUITY-SEQUENCE` by one, because the filled hole has two joins instead of one. Strict HLS clients may
log this; players keep playing. VOD playlists asked for after the import are not affected.

**Status.** `GET /api/v1/streams/{id}/dvr` has `sync { mode: "repair", provider, state, holes, pending, repaired,
segments, unfillable, error }`; `state` is `starting`, `repairing` (a pass is importing), `complete` (no hole an
upstream could fill), `pending` (holes an upstream covers remain: a refused import waits, numbers ran out, an upstream
failed), `not_shared`, `unavailable`, `paused` or `error` (writing an import failed; retried). `holes` are all holes
after the last pass, `pending` those an upstream covers, `unfillable` those without free numbers, `repaired` the holes
filled since the start, `segments` the segments imported. Metrics: `gammity_dvr_repair_holes{stream,state}` with the
disjoint states `pending`, `unfillable` and `open` (no upstream covers them now), and
`gammity_dvr_sync_bytes_total{stream}`.

## Mirror rules: whole servers without per-stream config

An edge that serves everything an origin offers it needs one rule instead of one stream per channel:

```json
{
  "link": {
    "upstreams": [
      { "id": "origin-ams", "url": "https://origin-ams.example.net:8443", "peer": "edge-1",
        "key": "${env:GAMMITY_LINK_KEY_ORIGIN_AMS}" },
      { "id": "origin-fra", "url": "https://origin-fra.example.net:8443", "peer": "edge-1",
        "key": "${env:GAMMITY_LINK_KEY_ORIGIN_FRA}" }
    ],
    "mirrors": [
      {
        "id": "tv",
        "from": ["origin-ams", "origin-fra"],
        "include": { "categories": ["tv", "news"] },
        "exclude": { "tags": ["internal"] },
        "outputs": [{ "type": "hls", "id": "hls" }, { "type": "http_ts", "id": "http" }],
        "on_demand": { "idle_timeout_s": 60 }
      }
    ]
  }
}
```

With nodes the usual case is one upstream with a `take` instead of a separate rule: `take` on the upstream node has
`streams` (`"all"` or a selection), `exclude`, `failover` (the further upstreams, best first), `outputs`, `play`, `dvr`,
`on_demand`, `mirror`, `filter` and `enabled`, and resolves into one rule with the id `_node_<id>` (ids that start with an
underscore are reserved for that). The node's `mirror` is a ceiling over what any stream takes over from that upstream.
See [nodes.md](nodes.md). A rule that is written by hand stays valid for what one `take` cannot say.

```json
{ "id": "origin-ams", "relation": "upstream", "url": "https://origin-ams.example.net:8443", "peer": "edge-1",
  "key": "${env:GAMMITY_LINK_KEY_ORIGIN_AMS}",
  "take": { "streams": { "categories": ["tv", "news"] }, "exclude": { "tags": ["internal"] },
            "failover": ["origin-fra"], "on_demand": { "idle_timeout_s": 60 } } }
```

For every stream in the catalogue of the upstreams in `from` that matches, the server derives a stream with the same
id: one `gammity` input (id `link`) with every upstream of `from` that offers it, in that order (failover as for any
`gammity` input), the rule's `outputs`, `play`, `dvr` and `mirror`, and the upstream's metadata.

| Key | Meaning |
|---|---|
| `id` | rule id (`a-z`, `0-9`, `_`, `-`), shown as the reason of every stream it derives |
| `from` | upstream ids (`link.upstreams[]`) whose catalogue is mirrored, best first. Inside a cluster also node and group ids ([cluster.md](cluster.md)) |
| `nodes` | inside a cluster only: the nodes and groups that apply the rule; absent: the nodes with the role `deliver` |
| `include` | `{ ids, categories, tags }`: only streams that any list names. Absent: every stream |
| `exclude` | the same shape: streams it names are left out |
| `on_demand` | `{ "idle_timeout_s": n }` (default, with the usual idle timeout): the pull starts at the first play request and stops after the idle timeout; `false`: the derived streams always run |
| `outputs` | outputs of every derived stream: only `http_ts`, `hls`, `dash`, `icecast` and `preview`, without `path` (each stream gets the default path of its id) or `push` (all derived streams would write to one destination). A `link` output is not allowed yet: derived streams are not offered again to other servers in this version |
| `play` | play policy of every derived stream (like `streams[].play`) |
| `dvr` | archive of every derived stream (like `streams[].dvr`): it records locally |
| `mirror` | what the derived streams take over of the upstream (like the `mirror` of a `gammity` input) |
| `enabled` | a disabled rule derives nothing |

Rules:

- The first rule that matches an id derives it; a configured stream (or multiplex) with the same id wins.
- A derived stream (or a derived output) never takes over a URL: when one of its play paths is already served by a
  configured stream, a multiplex or an earlier derived stream, it is left out and `derived_warnings` says why.
- The catalogue of every upstream a rule names is read once and then whenever its generation moves (the watch says
  so), so a stream added on the origin is playable on the edge within a few seconds.
- A play request for a path nobody serves makes the server read the mirrored catalogues once (at most once a
  second) before it answers `404`, so a brand-new stream does not wait for the next change.
- A stream that leaves the catalogue (removed, left the grant, its `link` output switched off) keeps running for a
  grace period of 10 s and is then stopped and removed.
- While an upstream cannot be reached its last catalogue stays in use (fail static).
- At most 5000 streams per upstream are mirrored; derivation is a pure function that handles that many in well under
  50 ms.

`GET /api/v1/link` lists the rules in `mirrors` with the number of streams each derives now.
