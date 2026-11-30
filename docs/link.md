# The gammity link

The gammity link is a signed, read-only server-to-server protocol under `/link/v1/`. One gammity (the
*publisher*) offers streams; another gammity (the *subscriber*) pulls them. It works without a cluster: origin and
edge, a backup site, or handing channels to another operator.

This version ships the **publisher side**: peers, grants, `hello` and the transport stream over HTTP. The subscriber
(the `gammity` input), the stream descriptor with metadata, EPG, preview and catch-up, and SRT as a transport follow
in later versions. Until then any client that speaks the signing scheme below can pull.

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
| `GET /link/v1/hello` | `{ protocol: 1, version, id, instance, time_ms, features: ["ts_http"], share }`: the protocol, the gammity version, the link id, the instance id, the publisher's clock (for the subscriber's clock-skew warning), what this publisher speaks (unknown names are ignored) and the peer's own `share`. |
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
