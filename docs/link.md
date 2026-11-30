# The gammity link

The gammity link is a signed, read-only server-to-server protocol under `/link/v1/`. One gammity (the
*publisher*) offers streams; another gammity (the *subscriber*) pulls them. It works without a cluster: origin and
edge, a backup site, or handing channels to another operator.

This version ships the **publisher side**: peers, grants, `hello`, the transport stream over HTTP, the stream
descriptor, the catalogue and the watch. The subscriber (the `gammity` input), the EPG, preview and catch-up routes
and SRT as a transport follow in later versions. Until then any client that speaks the signing scheme below can
pull and follow.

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

The link id is, in this order: `link.id`; else `cluster.id` when the server is a cluster node; else a random instance id
that gammity creates on first use and keeps in `<data_dir>/link/instance.json`. `GET /api/v1/link` shows it as `id`.
Set `link.id` explicitly (letters a-z, digits, `_`, `-`) so the subscribers' config does not depend on a generated
value.

The subscriber knows the link id from its own config before its first request: the upstream entry names the
publisher (`link.upstreams[].publisher`, by default the upstream's own `id`; that part ships with the subscriber).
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
| `streams` | `"linked"` | `"linked"`: the streams with an enabled `link` output. `"all"`: every stream. Or a selector `{ "ids": [...], "categories": [...], "tags": [...], "packages": [...] }`: the streams that match any list (an empty selector matches nothing). |
| `share` | `["ts", "meta", "epg", "preview", "dvr"]` | What the peer may read of a granted stream. `dvr_mirror` (raw archive copy) and `packages` (package names in the metadata) are never part of the default and must be named. |
| `allow` | any | CIDR list of the addresses the peer may connect from, after `http.trusted_proxies`. |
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
removing the output restarts nothing. `transports` and `srt_latency_ms` describe what the output offers; only `http`
is served in this version.

What a peer may read of a stream is its own `share` ∩ the output's `share` (when set) ∩ what the stream has
(`epg` needs an `epg` section, `preview` an enabled preview output, `dvr` and `dvr_mirror` an enabled `dvr`, `packages`
a non-empty `packages`). It never exceeds the peer's own `share`.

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
| `GET /link/v1/hello` | `{ protocol: 1, version, id, instance, time_ms, features: ["ts_http", "descriptor", "catalogue", "watch"], share }`: the protocol, the gammity version, the link id, the instance id, the publisher's clock (for the subscriber's clock-skew warning), what this publisher speaks (unknown names are ignored) and the peer's own `share`. |
| `GET /link/v1/streams/{id}` | The descriptor of the stream for this peer, see below. `ETag` and `If-None-Match` work; `304` is signed like any answer. |
| `GET /link/v1/catalogue?cursor=&limit=` | The streams the peer may see, ordered by id, see below. |
| `GET /link/v1/watch?cursor=&wait=` | A long-poll for changes, see below. |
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

## Rotating a peer's key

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
  `http(s)` URL) and is only sent as such. `packages` (names) are only sent with the `packages` and `meta` shares.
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
- `transports` offers `http_ts`; SRT is not offered until the SRT listener exists.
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
paths, other peers, listener addresses, and the ids, names or package names of streams outside the grant. The tests
plant a marker in each of these places of a config and scan every answer, for every peer and share, for it.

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

`name`, `category` and `tags` come with the `meta` share, `packages` with `meta` and `packages`; `epg`, `preview` and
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
