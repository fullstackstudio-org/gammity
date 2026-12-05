# Clustering

Several gammity servers can form a cluster: they know each other from their config, authenticate every request
between them, and keep a live view of each other's state, load and capacity. This page describes that foundation:
membership, the node-to-node transport, the heartbeat, the election of the controller and what the API shows.
Shared configuration, placement of streams, internal stream transport, DVR replication and the balancer build on it
and are documented as they arrive. Two servers can instead form a [hot-standby pair](#the-hot-standby-pair) without a
controller.

Without a `cluster` section gammity is a single server and none of this runs.

> [!NOTE]
> In the dashboard a cluster is managed under **Nodes**: its members are *neighbor* nodes, and what they take of the
> shared configuration, what they record and how they transcode is set per node. This page explains how the cluster
> works; for adding servers and per-node choices start at [nodes.md](nodes.md). The members can be written as `nodes[]`
> entries with `relation: "neighbor"` or, as in the examples on this page, as `cluster.nodes`; both mean the same.
> The **Streams** page shows every stream on every node and acts on any node, see
> [cluster-streams.md](cluster-streams.md).

## A minimal cluster

Every node has the same `nodes` and `groups`, its own `id`, and the same secret. Three nodes on a private network:

```json
{
  "version": 1,
  "http": {
    "listeners": [
      { "bind": "127.0.0.1:8000", "roles": ["api", "ui"] },
      { "bind": "0.0.0.0:8100", "roles": ["play"] },
      { "bind": "10.0.0.11:8443", "roles": ["cluster"] }
    ]
  },
  "cluster": {
    "id": "ingest-1",
    "secret": "${env:GAMMITY_CLUSTER_SECRET}",
    "allow_plaintext": true,
    "nodes": [
      { "id": "ingest-1", "url": "http://10.0.0.11:8443", "roles": ["controller", "ingest"], "zone": "ams" },
      { "id": "gpu-1", "url": "http://10.0.0.21:8443", "roles": ["controller", "transcode"] },
      { "id": "edge-1", "url": "http://10.0.0.31:8443", "play_url": "https://edge1.example.net",
        "roles": ["controller", "deliver", "dvr"], "capacity": { "mbps_out": 8000, "sessions": 20000 } }
    ],
    "groups": [
      { "id": "ingest", "nodes": ["ingest-1"], "roles": ["ingest"] },
      { "id": "edge", "nodes": ["edge-1"], "roles": ["deliver", "dvr"] }
    ]
  }
}
```

The other two nodes use the same file with their own `id` (and their own listener address).

## The `cluster` section

| Key | Default | Meaning |
| --- | --- | --- |
| `id` | required | This node's id; it must appear in `nodes`. Needs a restart to change. |
| `secret` | required | The secret the cluster starts with, at least 16 bytes. Nobody needs to make or type it: a new cluster section written without it gets a generated one (256 random bits), and nodes added with a [join code](#adding-a-node-with-a-join-code) receive the key in use over a pinned TLS connection. gammity then [rotates the key by itself](#rotating-the-cluster-key) and keeps the rotated keys in its own state, not here: this value stays as written. Changing it is an override (see there). With `${env:NAME}` the length is checked again after the variable is resolved, gammity refuses to start with a shorter value, and the key is not rotated automatically. A change applies at once (the keys are derived again). |
| `previous_secret` | none | **Deprecated** (not shown in the dashboard): a secret still accepted, for a [rotation by hand](#rotating-by-hand). Applies at once. |
| `next_secret` | none | **Deprecated** (not shown in the dashboard): a secret already accepted, for a rotation by hand. Applies at once. |
| `tls` | none | `{ "ca", "cert", "key" }`: mutual TLS for the cluster links (see below). Needs a restart. |
| `allow_plaintext` | `false` | Allow `http://` node URLs without `tls`. Only for a private network. |
| `dead_after_ms` | `4000` | A node that has not answered for this long is `down`. |
| `lease_ms` | `3000` | Length of a controller lease, 1000 to 60000 (see [Controller election](#controller-election)). |
| `nodes[]` | required | Every node, this one included, at most 64. |
| `groups[]` | none | Named sets of nodes that share work for some roles. |
| `scheduler` | `{ "rebalance": "manual" }` | `rebalance`: `manual` (only on request) or `auto` (guarded, see [Placement and the scheduler](#placement-and-the-scheduler)). |
| `transport` | `http` | How a node pulls a stream from another node: `http` (HTTP-TS) or `srt`. The default of every hop; see [Transport per hop](#transport-per-hop-srt-between-sites). |
| `srt_latency_ms` | what the providing node offers | SRT latency (20 to 10000) for hops over SRT that have none of their own. |
| `transport_rules[]` | none | Transport per pair of nodes, groups or zones: `{ "a", "b", "transport", "latency_ms" }`, at most 64. |
| `dvr_fallback` | `proxy` (`redirect` before 0.8.2) | What a node does with a catch-up request for a range its own archive lacks and another node holds: `proxy`, `redirect` or `off`; a node's own `dvr.fallback` wins. Left out, an encrypted archive is redirected. See [Catch-up from the node that has the range](#catch-up-from-the-node-that-has-the-range). |
| `balancer` | `{ "max_load": 0.85, "zones": [] }` | How nodes with the `balancer` role answer `/lb/`; see [The balancer](#the-balancer). |

A node (`nodes[]`):

| Key | Meaning |
| --- | --- |
| `id` | Unique node id (`a-z`, `0-9`, `_`, `-`). |
| `url` | Base URL of the node's cluster listener, `http(s)://host:port`, no path. |
| `play_url` | Base URL viewers use to reach the node (for redirects of the balancer and of catch-up). |
| `roles` | What the node may do: `controller`, `ingest`, `transcode`, `dvr`, `origin`, `deliver`, `balancer`. |
| `zone` | A location label (site, data centre). |
| `capacity` | Declared limits: `cpu` (cores), `mbps_in`, `mbps_out`, `sessions`, `dvr_gb`. What is not declared is probed (CPU cores, tuners, the link speed of the network interface for `mbps_in` and `mbps_out`, see [Bandwidth per node](#bandwidth-per-node)) or unlimited. |
| `sync` | What the node takes of the shared configuration, see [What one node takes of it](#what-one-node-takes-of-it). Controller-managed. |
| `dvr` | The node's DVR policy: `record`, `retention_h`, `storage_sync`, `fallback`; see [DVR policy per node](#dvr-policy-per-node). Controller-managed. |
| `transcoding` | Lighter settings of shared transcode profiles on this node, see [Transcoding per node](#transcoding-per-node). Controller-managed. |
| `manage` | `{ url, token, name }`: also open this node's dashboard from here, see [nodes.md](nodes.md#dashboard-access). |

A group (`groups[]`) has an `id`, its member `nodes` and the `roles` it shares; every member must hold each of
those roles. A node may be in several groups.

Validation also requires 1, 3 or 5 nodes with the `controller` role (2 or 4 cannot keep a majority after a
partition; none is a warning, since placement and shared configuration need a controller), at least one listener
with the `cluster` role, and either `https://` node URLs, `tls`, or an explicit `allow_plaintext: true`.

Changes of `nodes`, `groups`, `scheduler`, `transport`, `srt_latency_ms`, `transport_rules`, `dvr_fallback`, `balancer`, `allow_plaintext`, `dead_after_ms` and `lease_ms` apply live; nothing restarts (a pull whose transport changed is restarted, see [Transport per hop](#transport-per-hop-srt-between-sites)). The
node's `id`, `tls`, and adding or removing the section take effect after a restart (gammity logs a warning until
then); the secrets apply at once (the keys are derived again).

## Zones

A zone is a location label on a node: a site or a data centre, for example `ams` or `fra`. A node has at most one
(`cluster.nodes[].zone`); nodes that share the label are in the same place. Three things use it:

- **Placement.** `placement.zone` of a stream, a transcoder or a multiplex lets only nodes of that zone run it.
- **Transport.** A `transport_rules` selector `zone:<name>` covers every node of the zone, so you can pull over SRT
  with extra latency between `zone:ams` and `zone:fra` and stay on plain HTTP inside a site
  (see [Transport per hop](#transport-per-hop-srt-between-sites)).
- **The balancer.** `balancer.zones` maps viewer networks (CIDR) to a zone, so a viewer is sent to a node in its own
  zone while one of them has room (see [The balancer](#the-balancer)).

The dashboard offers the zones that exist on nodes wherever a zone is asked for. A zone that no node has matches
nothing.

## Node-to-node traffic

Nodes talk HTTP on listeners with the role `cluster`, under `/cluster/v1/`. Give that role its own listener and bind
it to an internal interface: the cluster routes bypass play policies by design (a peer can read raw streams, archives
and the shared configuration). The `cluster` role is never part of the default roles of a listener, and a listener
with only the cluster role serves no API, dashboard or play paths.

Every request carries:

- `X-Gammity-Node`: the sending node,
- `X-Gammity-Timestamp`: its clock in Unix milliseconds (plain decimal digits),
- `X-Gammity-Nonce`: 16 random bytes as 32 lowercase hex characters,
- `X-Gammity-Signature`: hex `HMAC-SHA256` over the canonical request.

The canonical request is these lines joined by a newline:

```text
gammity/cluster/v1/request
<method>
<path and query, as sent>
<hex SHA-256 of the body>
<the timestamp header, as sent>
<nonce>
<sending node id>
<receiving node id>
<Range header, or empty>
<If-None-Match header, or empty>
```

An answer carries `X-Gammity-Node` (the answering node) and `X-Gammity-Signature` over:

```text
gammity/cluster/v1/response
<the request's nonce>
<status code>
<hex SHA-256 of the body, or the literal "streaming" for a streamed answer>
<answering node id>
<requesting node id>
<ETag header, or empty>
<Content-Range header, or empty>
```

The signing key is derived from `cluster.secret` with HKDF-SHA256 (salt `gammity-peer-keys`, info
`gammity/cluster/v1/sign`); a second derived key (info `gammity/cluster/v1/seal`) seals payloads that hold secrets
with ChaCha20-Poly1305, so they stay confidential on a plaintext link. The secret itself never goes over the wire.
A receiver refuses a request whose timestamp is more than 30 s off its own clock, whose node is not in `nodes` or
whose signature does not verify (both get the same answer, so node ids cannot be probed; the comparison is constant
time), that was signed for another node (the receiving node id is part of the signature, so a request from A to B
is useless at C), or whose nonce it has seen before. Answers are signed with the key that verified the request and
are bound to its nonce, so a process without the secret cannot pose as a node and a recorded answer cannot be
replayed.

**Domain separation.** The same transport serves the gammity link (`/link/v1/`; between nodes too, see
[Streams between nodes](#streams-between-nodes-the-cluster-on-the-link)) with the label
`gammity/link/v1` in place of `gammity/cluster/v1`: in the key derivation and as the first line of every canonical
string. A link signature is therefore never valid on `/cluster/v1/` and a cluster signature never on `/link/v1/`,
even when both are made from the same secret bytes, and each protocol has its own nonce cache. On the link the sender
is a peer id of `link.peers` and the receiving id (the audience) is the publisher's link id; see [link.md](link.md).

**Limits.** A cluster listener checks the signing headers, the time window and the sender before it reads a byte of
the body; GET routes accept no body at all and the election routes (`POST`) at most 64 KiB, read before the signature
can be checked. One gammity handles at most 64 peer requests at once (more get `503 busy`, unsigned),
and a listener with only the `cluster` role accepts at most 256 open connections (more are closed at once). Each
sender may have at most 16,384 nonces within the window; beyond that it gets a `503 busy` that is signed (it is only
given after its signature verified); the polling node shows it as the node's last error and makes the node at worst
`suspect`, never `down` or `unauthorized`.
Refusals are logged at most once a minute per address, for at most 1024 addresses at a time.

The fixed test vector of this wire format is in `crates/gammity-api/src/peer/auth.rs`
(`cluster_wire_format_test_vector`); a change of the format is a new protocol version.

Cluster routes accept nothing but these signatures: no session cookie, no API token, no anonymous localhost
administrator. API routes never look at cluster signatures.

**Whoever holds the secret has full access to the cluster.** Treat it like a root credential: keep it in the
environment or a secrets store (`${env:NAME}`), never in a repository. It never appears in logs, in the API (`GET
/config` shows `***`) or in the audit log.

### Adding a node with a join code

Nobody copies the cluster secret. On a member (A), **Add node, Neighbor** on the Nodes page (or
`POST /api/v1/cluster/join-codes { "node_id"?, "roles"?, "zone"?, "expires_in_s"?, "allow_insecure"?, "url"? }`) makes a
one-time **join code** for the new node's id: a random token (160 bits), A's cluster address (this node's `url` in
`cluster.nodes`, or the optional `url` of the request when the new node reaches A elsewhere, for example over a separate
network; Add node offers the choice), the SHA-256 fingerprint
of the certificate A's cluster listener presents, and an expiry (15 minutes by default, at most 24 hours). The code
(`gmj1-...`) is shown once. A keeps only the SHA-256 of the token in `<data_dir>/pairing/codes.json`; a code works
once, can be revoked (`DELETE /api/v1/pairing/codes/{id}`, listed by `GET /api/v1/pairing/codes`), and making, using,
refusing and revoking it are in the audit log. Codes are never logged.

On the new node (B), which needs a listener with the `cluster` role and no `cluster` section yet, **Add node, Neighbor, Join its cluster with a code**
(or `POST /api/v1/cluster/join { "code", "url", "play_url"?, "api_url"?, "allow_insecure"? }`, where `url` is B's own
cluster address) connects to A over TLS and accepts **only** the certificate of the fingerprint in the code: another
certificate stops the join before anything is sent (`fingerprint_mismatch`). B sends the token and its address; A
checks the code (right token, not expired, not used, not revoked, a cluster code), adds B to its `cluster.nodes`,
tells the other nodes over the signed transport (`POST /cluster/v1/members/add`; a node that is down is tried again
for ten minutes, then the audit log says which node needs B added by hand), and answers with B's cluster section:
the cluster key in use (after an automatic rotation the current key, not the bootstrap secret), nodes, groups and
settings. B writes it through its normal config write path and becomes a member after
a restart of gammity (the cluster identity is fixed at start-up). Both sides keep a config version and an audit record.
These routes write the members in `cluster.nodes`; the same join through `POST /api/v1/nodes/codes` and
`POST /api/v1/nodes/join` writes every member as a `neighbor` entry of `nodes`, on the new node, on A and on every member A
tells, and `POST /api/v1/nodes/cluster` starts a cluster with this server as its first node
([api.md](api.md#nodes-endpoints)).
A node on 0.8.0 can still join: it gets the cluster section without the fields it does not know (the members'
`sync` policy and `own` of the cluster and its groups).

- The pairing route `POST /pair/v1/cluster` is served on listeners with the `cluster` role without a signature; the
  code is its only credential. Wrong codes count towards a lockout: 5 per address (the real client, after
  `http.trusted_proxies`) in 10 minutes lock that address out for 15 minutes, and 3 wrong tokens for one code revoke the
  code. Requests that name no pending code share a global rate limit (30 at once, one more every 2 s; `429
  rate_limited`); a request that names a pending code is never limited globally, so junk from elsewhere cannot keep a
  valid code out. Every refusal is
  the same `403 invalid_code`; the precise reason is in the audit log (`pairing.refused`).
- **Plain HTTP** has no certificate to pin: the code and the secret would cross the network readable. A plain HTTP
  cluster listener therefore refuses to make a code unless `allow_insecure` is set there, **and** the joining node
  refuses such a code unless `allow_insecure` is set there too. Use it only on a private network you trust.
- A cluster with mutual TLS (`cluster.tls`) is not joined this way: a new node first needs its own certificate of the
  cluster CA.
- **Self-signed certificates work.** The join records each side's certificate fingerprint in `cluster.nodes[].fingerprint`
  (B learns A's from the code, A records B's from the join request, which arrives over the pinned connection, and the
  other nodes get it with the new member). Without `cluster.tls`, the cluster client accepts a node certificate whose
  fingerprint a node entry names, or one the system trusts; a certificate renewed by a trusted CA therefore needs no
  change, a renewed self-signed one needs its new fingerprint in every node's entry (or a new join).
- Every write of pairing, key rotation and server-made tokens goes through the same shared-config gate as any API
  change: a change of a shared part on a node that is not the controller answers `409 not_controller` naming it, and on
  the controller it is committed as a shared revision (for example `POST /api/v1/tokens` when `api_tokens` is shared).
  Link peers and upstreams are never shared (only `link.mirrors` is), so link pairing and rotation work on any node.

### Rotating the cluster key

Nobody rotates the cluster key by hand: gammity does it by itself, and the dashboard shows only one line (Cluster,
Nodes, Settings and Settings, Link & cluster): **Cluster key: rotated automatically · last rotation *date* · next *date***,
with **Rotate now** for when you think the key leaked.

**Who and when.** The *rotator* is the controller (in a cluster without controller candidates, such as a hot-standby
pair, the live node with the lowest id). It rotates:

- **every 30 days** after the last rotation. A copy of the key taken off a node (a backup, a disk image, a former
  colleague) stops working within a month, and 30 days is far longer than the grace period below, so a rotation
  never cuts the previous grace period short;
- **one day** after a cluster first runs on its configured `cluster.secret`. That secret was typed, generated or
  copied into the config, so it also sits in config history and backups: moving off it early shrinks that exposure,
  and the day leaves time to finish setting the cluster up;
- when an administrator presses **Rotate now** (`POST /api/v1/cluster/secret/rotate` on any node; a node that is not
  the rotator forwards it).

**How.** A rotation never needs a restart, and every pair of nodes keeps talking at every moment:

1. **Offer.** The rotator generates a new key (256 random bits) and offers it to every live node over the signed
   cluster transport (`POST /cluster/v1/secret`, `op: offer`), sealed with a key derived from the *current* key
   (ChaCha20-Poly1305, so it stays confidential on a plaintext link). A node keeps it as its *next* key: it accepts
   it, it still signs with the current one.
2. **Switch.** Once every live node acknowledged, the rotator signs with the new key and orders every node to do the
   same (`op: switch`). The old key stays accepted for the **grace period of 7 days** (one deadline for the whole
   cluster), so a node that is off for a long weekend, a holiday or a hardware repair comes back on its own; a node
   away longer joins again with a code, which takes a minute.
3. **Grace.** Every node drops the old key at the deadline by itself; no order is needed.

Every order carries the rotator's controller term and is refused when a newer term is known (like every controller
order), every step is idempotent and keyed by the rotation's *epoch* (the Unix ms at which the key was made), and a
node that is down does not hold a rotation up (it catches up, see below). An offer or a rotation request is only
taken when signed with the key in use, a switch only when signed with the key it switches to: a holder of the
previous key alone can fetch the current key during the grace period, but never plant a key of its own. A live node that refuses holds the switch
back until it accepts; the block shows which node and why. The rotator keeps its progress in
`<data_dir>/cluster/key-rotation.json` (no key, only its SHA-256). A controller that takes over in the middle finishes
the rotation: it was live, so it was offered the key before anyone switched, and its own key ring holds it.

**Where the keys live.** In each node's own state, `<data_dir>/cluster/keyring.json` (mode 0600, written atomically),
never in the config file: the config stays as written, and no key lands in the config history. The keys never appear
in logs, in the API or in the audit log; the status documents carry only the epoch.

**Precedence.** `cluster.secret` in the config is the bootstrap value. The key ring remembers the SHA-256 of the
bootstrap it grew from:

- no key ring yet: the config's secrets are used as written;
- a key ring that grew from the config's `cluster.secret`: the key ring wins;
- a changed `cluster.secret` (by hand, by a restore, by a re-join): an **override**. The key ring is dropped and the
  new secret starts a fresh epoch at once. Do it on every node with the same value (as after a leak, below); until a
  node has it, it is `unauthorized` to the others.

**A node that was away** signs with the old key, which the others still accept during the grace period. It sees a
newer key epoch in the status of the nodes it polls and fetches the current key from one of them (`op: sync`); the
answer is sealed with the key that verified its request, so only a holder of the old key can read it. After the grace
period every node refuses it: its Cluster key block says **The other nodes no longer accept this node's cluster key**,
the other nodes list it under *needs to join again*, and the rotator logs it. **Make re-join code** next to it (on
any member; `POST /api/v1/cluster/join-codes { "node_id", "rejoin": true }`) makes a one-time code for that node id;
pasted in the node's own block (`POST /api/v1/cluster/join { "code", "url", "rejoin": true }`) it receives the key in
use, keeps its id, roles, zone, TLS files and standby pair, and talks again at once (no restart).

**`${env:NAME}` secrets are not rotated.** A secret from an environment variable is managed outside gammity (a
secrets store, an orchestrator). Rotating it in gammity's state would silently diverge from the variable: a node set
up by hand with the variable would be locked out after the first grace period. So when any node takes the secret
from a variable, the cluster is not rotated (the block says *managed in an environment variable*, and the view's
`paused` names the node), an offer is refused by such a node, and Rotate now is refused. Rotate it in the variable
instead, by hand ([below](#rotating-by-hand)).

**After a leak.** A normal rotation keeps the old key accepted for the grace period, and a holder of the old key can
fetch the new one during it. Press **Rotate now** and tick **The key may have leaked**
(`{ "revoke_previous": true }`): the old key is dropped at the switch, with no grace period, so only nodes that were
live get the new key (the others join again with a re-join code). Over a plaintext link the offer can still be read
by someone on the path who holds the old key; with TLS between the nodes it cannot. When a node is lost or no longer
trusted, also:

1. Remove the node from `cluster.nodes` on **every** remaining node (and stop it).
2. On one node set a new secret by hand: edit `cluster.secret` to a new value made with
   `POST /api/v1/secrets/generate` (or **Generate**), with no `previous_secret` or `next_secret`, and save.
3. Do the same on every other remaining node with the same new value (copy it once, over a channel you trust); until a
   node has it, it is `unauthorized` to the others.
4. Add nodes again with new join codes.

The same holds for the gammity link ([link.md](link.md#rotating-a-peers-key)): after a leak remove the peer on the
publisher **and** the upstream on the subscriber, and pair again with a new code.

#### Rotating by hand

A cluster whose secret comes from `${env:NAME}` is rotated by hand, in the variable; the deprecated `next_secret` and
`previous_secret` keep that seamless. Do each step on every node before starting the next; at every moment of it,
every pair of nodes keeps talking, in both directions.

1. **Accept the new secret.** Set `next_secret` to the new secret. A node now accepts both secrets and still signs
   with the old one.
2. **Sign with the new secret.** Set `secret` to the new secret and `previous_secret` to the old one, and remove
   `next_secret`. A node now signs with the new secret, which every other node accepts since step 1, and still
   accepts the old one from nodes that have not got here yet.
3. **Drop the old secret.** Remove `previous_secret`.

Every answer is signed with the key that verified its request, so a node always gets its answer in the secret it
signed with. Skipping step 1 is safe but not seamless: a node that already signs with the new secret is
`unauthorized` at a node that does not accept it yet, until that one is switched as well.

### Mutual TLS

With `cluster.tls { "ca", "cert", "key" }` the cluster listeners present `cert` and require a client certificate that
chains to `ca`, and the cluster client presents the same certificate and accepts only peers whose certificate chains
to `ca`. Node URLs must then be `https://`, and the cluster listener must have only the `cluster` role and no `tls`
of its own. The node certificates need both server and client use, a subject alternative name that matches the host
in the node's `url` (an IP address when the URL uses one), and a DNS subject alternative name that is the node's id: a
listener refuses a request whose client certificate does not name the node id in `X-Gammity-Node`, so one node's
certificate cannot be used to speak for another. The certificate and key are reloaded when their files change, on the
listener and in the client alike; a renewed client certificate that does not chain to `ca` is refused and the
previous one stays in use.

Use a CA of its own for the cluster. The gammity link will verify its peers' certificates against a separate
CA, so a link peer (often another operator) can never present a certificate that a cluster listener accepts.

Without `tls`, `https://` node URLs use the listener's own `tls` and the client checks the peer certificate against
the system's trust store. Plain `http://` needs `allow_plaintext: true`: requests stay signed, but anyone on the
network can read them. Use it only on a private network.

## Membership and the heartbeat

Every node polls `GET /cluster/v1/status` of every other node once a second (900 ms timeout). The status document is
small: node id, version and protocol, uptime, roles and groups, zone, the controller term and who the node believes
is controller, load (CPU, bitrate in and out, sessions, streams), capacity and usage per resource (CPU cores, Mbit/s
in and out, sessions, archive space, tuners from `adapters[]`, GPUs where the GPU manager runs), the jobs it runs,
its config revision, and the generations of its stream catalogue and DVR range table.

The catalogue (per stream: stage, name, category, state, on air, bitrate, has DVR, the generation of its link descriptor) and the DVR range table
are fetched separately, and only when their generation changed; at most four of each per half second, so the work
of a heartbeat is bounded whatever the size of the catalogues. The catalogue generation moves when streams appear or
disappear, get another name or category, or go on or off air; bitrate changes do not move it.

Each node keeps the state of every other node:

| State | Meaning |
| --- | --- |
| `up` | Answers its polls with a valid signature. |
| `suspect` | Missed two polls in a row. |
| `down` | Has not answered for `dead_after_ms`, or was never reached. |
| `draining` | Answers, but is moving its work away. |
| `incompatible` | Answers with another major protocol version. |
| `unauthorized` | Refuses this node's signature, or answers without a valid one: the secrets differ, or another process answers at that address. |

The view also has the round trip of the last poll and the estimated clock skew (the peer's clock against the middle
of the poll). A skew above 5 s is a warning (`clock_warning`); above 30 s requests are refused. Keep the clocks of
all nodes synchronised (NTP).

All cluster decisions read this in-memory view; none does network I/O on a request path.

## Controller election

The nodes with the `controller` role are the **candidates**: one, three or five of them. They elect one
**controller** among themselves by leases with terms, the election half of Raft and nothing more; no external
service, no replicated log. Shared configuration, placement and the balancer of later releases act only through the
controller; streams never depend on it (a node keeps running what it runs while there is no controller).

How it works:

- A candidate that sees no controller **stands** for a new term `t` (one above every term it knows): it grants
  itself `t`, writes that to its term file, and asks every other candidate (`POST /cluster/v1/election/request`).
- A candidate **grants** term `t` to one candidate only, and only when `t` is above every term it granted before and
  it holds no unexpired lease of another candidate. Before the answer leaves, it writes the grant to
  `<data_dir>/cluster/term.json` and syncs the file and its directory; a restarted node therefore never grants a
  term twice. With the grant it holds a lease for the candidate: `lease_ms`, counted from the moment it answers.
  When the write fails (a full or broken disk), it refuses (`storage`) and forgets the grant entirely, lease
  included: nothing is ever granted from memory alone, renewals and longer leases of the same term included.
- A candidate with grants from a **majority** (2 of 3, 3 of 5) is controller. It renews its term every second
  (`POST /cluster/v1/election/renew`, at most a third of `lease_ms` apart) and counts itself controller for 90 % of
  a lease from the moment it *sent* the round that reached a majority. When it cannot renew in time it steps down,
  before any voter's lease for it has run out.
- A candidate that does not win its round (a voter refuses it for another candidate, or a majority cannot be
  reached) gives the round up at once and gives its grants back (`POST /cluster/v1/election/release`); it stands
  again after a random back-off. A candidate stands only while a majority of candidates answered its last heartbeat
  poll and no answering node names a controller (itself, or the one it follows) whose lease, as that node reported
  it, still runs. So a node cut off from the others, or only from the controller, does not keep raising its term,
  and a dead controller stops blocking the election when its own validity ends, not when the others mark it down.
- One candidate is the static case: it is controller as soon as it starts and asks no one.

**No two controllers.** Any two majorities share a candidate, and that candidate grants nothing to anyone else while
the lease it gave runs. Its lease starts when it answers, after the controller sent its round, and lasts a full
`lease_ms`, while the controller counts only 90 % of a lease from the send time. Only durations measured on one
machine are compared, never the clocks of two machines, so the election does not depend on synchronised clocks
(their rates may differ by a few percent; 1 % is covered with a wide margin). A node that restarts remembers the
term it granted (its term file) but not the lease, so it assumes the lease of its last grant to another candidate
still runs for 110 % of its length.

**The clock must run through a suspend.** Leases are counted on the election clock, which is `CLOCK_BOOTTIME` on
Linux: it keeps counting while the machine is suspended, so a controller that wakes up from a suspend sees at once
that its validity has run out. (`CLOCK_MONOTONIC`, the clock behind most timers, stops during a suspend; a controller
counting with it would wake up believing it still is one, next to the controller elected meanwhile.) Development
builds on macOS use `CLOCK_MONOTONIC`, which there also keeps running during sleep. What no clock in the guest can
see is a virtual machine that the hypervisor freezes and resumes without telling the guest (some live migrations and
snapshots do this): keep such pauses far below `lease_ms`, or do not give such a VM the `controller` role. Two
processes must never share a data directory: the election holds an exclusive lock on
`<data_dir>/cluster/term.lock`, and a second process (for instance one started by mistake with the same node id)
takes no part in the election (role `disabled`) instead of sharing the term file.

**Terms fence stale controllers.** Every order of a controller carries its term, and a node refuses orders with a
term lower than the highest controller term it has seen. A controller that was cut off and comes back has stepped
down long before; it learns the newer term from the others and follows. The fence alone does not stop a stale
controller whose orders reach a node that has not yet heard of the newer term. So the controller features (shared
configuration, placement, the balancer) must also accept an order only from the node the receiver currently believes
is controller, or, better, let the receivers pull the controller's state with the heartbeat instead of the
controller pushing it: a node then acts only on what the controller it follows publishes.

**How fast.** After a restart, the first controller is there about a second after a majority of candidates answer
each other. The very first start of a cluster takes a little longer: a node without a term file waits 1.1 x
`lease_ms` first (see below). When the controller dies, the others wait for the leases they gave to run out (at most
`lease_ms`), so a new controller is elected within about one and a half leases and at most three (about 5 s with
the default, at most 9 s). The side of a partition that holds a majority elects a new controller the same way; the minority side has
none.

**The term file** (`<data_dir>/cluster/term.json`) holds the highest term the node granted, to whom, and the lease
length of that grant. It is the only state of the election. Do not copy it from one node to another and do not
edit it. A node whose term file cannot be read takes no part in the election (role `disabled`, the reason is shown
and logged).

A node whose term file is missing (a first start, or a lost data directory) or names no candidate (repaired by hand)
does not know which leases it gave before. It is in **quarantine**: it neither grants nor stands until 1.1 x the
longest `lease_ms` of the other candidates has passed since it started. It learns their `lease_ms` from their status
documents; a candidate it has not heard from counts with the maximum, 60000 ms, so a candidate without a term file
whose peers are down waits up to 66 s. `GET /api/v1/cluster/controller` shows the time left as
`quarantine_remaining_ms`, and a refused ask says `quarantine`. The quarantine protects the leases; the terms need the
repair below.

To repair an unreadable file, stop the node and write `{ "term": T }` to the file, where `T` is the highest
`voted_term` the other candidates show in `GET /api/v1/cluster/controller`: every term the node ever granted was stood
for by one of them, so it is at most `T`, and the node will grant only higher terms. Start it again no sooner than
1.1 x the longest `lease_ms` of any candidate after it stopped (the quarantine waits that long again after the start,
as a second guard). Deleting the file instead could let the node grant a term a second time: the quarantine keeps it
from granting while a lease it forgot still runs, but a term it granted before could be granted once more, and two
controllers of the same term at different times blur the term fence.

**Changing the candidates.** A candidate grants only to candidates whose list of candidates equals its own, so
grants never cross two lists. While the list changes, make sure a majority of the old list never keeps the old list
while a majority of the new list already has the new one: first change the nodes that stop being candidates, then the
candidates that stay, one at a time, and last the new candidates. Changing the list ends the current term; the
cluster has a new controller shortly after. (The simulation of the election checks this order, and finds two
controllers when the order is turned around.) `lease_ms` may differ between nodes during a change: a voter always
holds a lease of the longer of its own and the asking candidate's length, and refuses asks with a lease over 60000 ms
(`invalid_lease`). Changing a node's `lease_ms` ends its term or candidacy, since a round asked for leases of the old
length.

The election routes accept nothing but cluster signatures, like every route under `/cluster/v1/`; the candidate of
an ask or a release is the signing node, never a field of the body.

## Shared configuration

Every node keeps its own config file. What the operator chooses to share is kept by the controller and written into
the file of every node it applies to; everything else stays local to the node. Without `sync` nothing is shared
and the cluster behaves as before.

Values written down in the file stay written (see [api.md](api.md)), with one rule for shared parts: their
written form lives on the controller. The documents the controller distributes carry the parsed values, so a
default written down in a shared part on the controller (a pin) stays in the controller's file but reaches the
other nodes as the plain value. When a node applies a shared change, the shared parts of its file take the form
of the documents (nothing written down locally stays inside them), and a node that is not the controller refuses
a change of a shared part with `409 not_controller` even when it only writes a default down. Local parts keep
whatever the node wrote.

```json
"cluster": {
  "id": "n1",
  "sync": { "share": ["auth", "users", "streams:tag=news", "epg.sources"] },
  "groups": [
    { "id": "ams", "nodes": ["n2", "n3"], "sync": { "share": ["softcam", "streams:tag=ams", "adapters:none"] } },
    { "id": "edge", "nodes": ["n4", "n5"], "sync": { "share": ["streams"], "exclude": ["streams:tag=local"] } }
  ],
  "nodes": [ ... ]
}
```

What can be shared (`share`, and `exclude` for parts of what is shared):

| Selector | Shares |
|---|---|
| `auth`, `epg`, `monitoring`, `logging`, `ui`, `rtmp`, `descramble`, `hooks`, `provisioning` | the whole section |
| `users`, `api_tokens`, `streams`, `multiplexes`, `adapters`, `softcam`, `cas`, `transcoders`, `transcode_profiles` | every entry of the list |
| `<section>.<key>`, for example `epg.sources`, `settings.failover`, `settings.quality`, `link.mirrors` | one key of a section (`settings` and `link` only this way; of `link` only `mirrors`, `srt` and `srt_passphrase`) |
| `<list>:tag=<tag>` (streams, multiplexes), `<list>:id=<pattern>` (`*` matches any run of characters) | the entries of a list with that tag, or whose id matches |
| `<section>:none` | nothing: the section stays local, also when `cluster.sync` shares it |
| `defaults` | `auth`, `users`, `api_tokens`, `epg`, `monitoring`, `streams`, `multiplexes`, `transcoders`, `transcode_profiles`, `softcam`, `cas`, `link.mirrors`, `link.srt` and `link.srt_passphrase` (never `link.peers`, `link.upstreams` or `link.srt_port`: those are a node's own trust relations) |

Never shared: `version`, `http`, `cluster` (except its `sync` and `groups`, see below), `settings.data_dir`,
`link.peers`, `link.upstreams` and `link.srt_port` (a node's trust relations with servers outside the cluster are its
own), `settings.config_writable` and `settings.hook_scripts` (the switch for [local hook scripts](hooks-scripts.md): never
shared, because it decides whether a node runs code of its own; a script endpoint in a shared `hooks` section does nothing on
a node that has not turned scripts on in its own file). A list entry that a node holds locally and that a shared selector chooses (a
local stream tagged `news` above) is replaced by the shared one with the same id in its place, or removed when the
document has none; shared entries the node does not have yet are appended. A local entry that no selector chooses
stays.

**`cluster.nodes` stays local.** The shared config could list the `nodes` part of `cluster` as shared, but it does not. Each node
keeps its own `cluster.nodes` (URLs, roles and capacity of every node), because the node list decides who the
candidates are and how a node reaches the others; distributing it through the very store that depends on it would
let one bad edit cut the cluster off. Keep `cluster.nodes` the same on every node (it is validated against the shared
`cluster.groups`: a group naming an unknown node makes that node refuse the document).

**Who shares what.** `cluster.sync` applies to every node. A group's `sync` wins for its members, section by
section: in the example, n2 and n3 take `auth`, `users` and `epg.sources` from the cluster, but `streams` only with
the tag `ams` (the cluster's `streams:tag=news` does not apply to them, since their group names `streams`), and their
adapters stay local. A node in several groups gets the parts of all of them; two of its groups that share the same
part (both `epg`, or both `streams:tag=x`) are a validation error, and so is a stream that two pieces of one node
choose at once (tags `ams` and `news` on one stream for a node whose two groups share each). `cluster.sync` and
`cluster.groups` themselves are written into every node's file by the controller, so every node agrees on who
shares what.

**Hooks and provisioning.** `hooks` and `provisioning` can be shared like any section; the `${env:NAME}` references in
them are resolved on every node. A `config_validate` [hook](hooks-config-validate.md) is asked about a change on the node
that receives it (on the controller before the change is stored on the candidates); the shared config a member receives
from its controller is never sent to a validator.

- A `session_events` endpoint has a queue and a spool on every node: each node sends the sessions it serves, with its own
  `host`, and the `seq` numbers are per node. A receiver keeps its position per `host`
  ([hooks-sessions.md](hooks-sessions.md)).
- An `output_resolve` hook is asked by the node that runs the output, and only while its send gate is open: the passive
  node of a [hot-standby pair](#the-hot-standby-pair) does not ask.
- The schedule of a [provisioning source](hooks-source-discover.md) runs on the controller only (the `schedules` field of
  `GET /provisioning` says which node does). *Run now* and applying are ordinary API calls and work on any node; applying
  changes `streams`, so for shared streams the usual rule holds that only the controller accepts the change.
- **Mixed versions.** A node that does not know the `provisioning` section, the endpoint types `output_resolve`,
  `session_events` and `source_discover`, or the `resolve` of an output refuses a shared config that holds them
  (`config_out_of_sync`) and keeps its last good one. Do not share `provisioning` or use the new endpoint types in shared
  `hooks` until every node runs the new version; upgrade all nodes first.

**Changing shared config.** Only the controller accepts a change of shared parts. Any other node answers
`409 not_controller` with the controller's `id`, `api_url` (the new optional `cluster.nodes[].api_url`, the base URL
of its dashboard) and `url`; the dashboard shows the operator where to go. Changes of local parts work on every
node. On the controller a change (any config route: `PUT /config`, stream routes, restores, ...) is validated for
the controller itself, stored on a majority of the controller candidates and only then written to the controller's
file and acknowledged:

1. the new revision `(term, seq)` is sent to every candidate, which stores it (`<data_dir>/cluster/shared-<term>-<seq>.json`,
   `0600`, synced) without making it current (*put*);
2. once a majority stored it, it is committed on those candidates (`<data_dir>/cluster/shared.json`, synced);
3. once a majority committed it, the controller writes its own file and answers.

When the first step fails the answer is `503 shared_write_failed` and nothing changes anywhere. When the second step
does not reach a majority the answer is `503 shared_write_unknown`: some candidates committed the change and the
next controller decides whether it stays (reload and check). A controller that just took over answers
`503 shared_not_ready` for a moment. Every check of the controller's own write (validation, secret placeholders, the
canonical form loading back) runs before the first step, so a change refused for one of them is never stored. When
the revision is committed but the controller's own file then cannot be written (a full disk, a read-only directory),
the answer is `503 shared_committed_local_failed` with the `shared_revision`: the change takes effect on every node,
the controller writes it to its own file as soon as it can, and its audit log records it with the real actor
(`detail.local_write_failed`).

**A controller that is behind or refuses the state.** A change on the controller is made on top of the newest
acknowledged state, also when the controller has not applied it yet or refuses it (it does not validate with the
controller's local config, for example a shared stream names an EPG source this node lacks). Shared parts the change
leaves as they were in the controller's file take the state (so a `PUT /config` from a view without the newest shared
state never reverts it). A change that does not fix the problem is answered `422 shared_base_refused`, naming the
problems; a change that fixes it (adds the EPG source) goes through and brings the controller in step.

**Who may write.** A candidate stores, commits and adopts only for a sender that is a controller candidate of its own
config, with the same list of candidates (a fingerprint of the sorted list travels with every put and adopt;
`candidates_differ` otherwise), in a term the candidate knows from the election (`unknown_term` for a higher one).
The first node that adopts or writes in a term owns it: puts, commits and adopts of that term from another node are
refused (`other_owner`). Changing the set of candidates is not safe while changes of shared config are made: change
the candidates (see [Changing the candidates](#controller-election)) while nobody edits shared config, and check
that every node is in sync (`shared.applied` equals the controller's `shared.committed`) before and after.

**Taking over.** A new controller first asks every candidate for its committed revision; each answer is also a
promise to refuse puts and commits of older terms. From a majority of answers it takes the newest committed
revision (any two majorities share a candidate and commits only move forward, so this is never older than the last
acknowledged change), fetches it from a candidate that holds it and writes it again in its own term. Only then does it
accept changes. An acknowledged change is therefore never lost by a controller change, and a change answered with
`shared_write_failed` never takes effect later. The very first controller of a cluster finds nothing and seeds the
first revision from its own config (only when its config shares something).

**Applying.** The controller names its committed revision in its status document (`shared.committed`). Every node
fetches the state when that differs from what it applied (`GET /cluster/v1/shared`, sealed with the cluster secret,
so secrets never travel readable and are never logged), writes the shared parts over its own config and validates
the result. A valid result is written to the node's config file through the normal change path: hot applied, a
config version with `source: cluster`, the actor `cluster:<controller>` and the shared revision, and an audit record
(actor `cluster`, name `cluster:<controller>`, the original actor on the controller in `detail`). The controller's
own version and audit record carry the real actor and are the authoritative record of who changed what. A node
joining with different shared parts gets them replaced; its previous file stays in the config history. A change of
the local file (editor, `SIGHUP`) that touches shared parts is replaced the same way.

**Refused documents.** A result that does not validate on a node (a shared stream names an EPG source or adapter
the node does not have) is refused as a whole: the node keeps running its last good config, reports
`config_out_of_sync` (status `shared.out_of_sync` with the problems, the alert event `cluster_config_out_of_sync`,
the metric `gammity_cluster_config_out_of_sync`) and tries again with the next revision or the next local change.
Fix the node's local config, or the shared config on the controller.

**Moving a part from shared to local** (removing it from `sync`) leaves every node with the value it received last;
from then on each node changes it on its own. A part that becomes shared keeps each node's value until the controller
distributes one.

**History and restore.** `POST /config/history/{rev}/restore` on the controller restores shared parts for the whole
cluster (a new shared revision); on any other node it restores only the local parts and keeps the shared parts as
the controller distributed them. The plan of a change (`POST .../plan` and the answer of every write) says which in
`plan.cluster`: `shared` (it touches shared config), `scope` (`cluster` or `local`), `not_controller`.

**Where a stream runs.** `streams[].cluster.nodes` limits a stream to the named nodes: on any other node it stays in
the config (references to it stay valid) but does not run. Use it for shared streams that only some nodes should run.
Such a stream is still validated on every node that holds it: the EPG source, adapter or softcam it names must exist
there too (define them on every node, or share them).

**Limits.** The controller reads the documents out of its own config, for the parts it applies itself. The parts of
a group the controller is not a member of get no document from it (the members keep their own values, and after a
controller change they keep the document the previous controller wrote). The parts of a group without any controller
candidate among its members are frozen until a candidate joins the group (validation warns about it). Make the
controller candidates members of every group whose shared parts you change (a candidate in a group runs that group's
shared streams unless `streams[].cluster.nodes` says otherwise). A shared state larger than
about 8 MiB of JSON does not fit the peer transport (16 MiB, hex-encoded sealed payload). The subscriber store and the per-node connection limits are not replicated. A [hot-standby
pair](#the-hot-standby-pair) shares no configuration (it has no controller; a statically named config leader for a
pair is not part of this release); a single candidate already works as a majority of one.

`GET /api/v1/cluster/shared` (admins) shows the sync state of this node, the revision it applied with the manifest
and the documents (secrets redacted), and per node the shared parts and the scope they come from (`*` for the whole
cluster, else the group).

### What one node takes of it

A node can take less than its cluster and groups share: `sync` on the node (the `sync` of a neighbor in `nodes[]`)
narrows the shared channels, multiplexes and transcoders to `"none"` or a selection by id, category or tag, keeps
parts local (`local`) and keeps fields of the shared channels for itself (`own`: `inputs`, `outputs`, `dvr`,
`transcode`, `epg`; also valid in `cluster.sync` and `groups[].sync`, as the default of every node). A node can never
take more than is shared. Like a node's `dvr` and `transcoding` it is written by the controller into every node's file
and needs cluster protocol 1.2 on every node. The choices, how a narrowed-away channel leaves a node and what the
dashboard shows are on [nodes.md](nodes.md#sharing-and-inheritance).

## Placement and the scheduler

A stream can say where its stages run instead of running on every node that has it. The controller turns
the placed streams and transcoders into **jobs** and assigns each to one node with a deterministic scheduler.
The assignment table is kept in memory only: a new controller rebuilds it from what the nodes report.

```json
{ "cluster": { "groups": [ { "id": "in", "nodes": ["n1", "n2", "n3"], "roles": ["ingest", "dvr"] },
                           { "id": "edge", "nodes": ["n4", "n5"], "roles": ["deliver"] } ],
               "scheduler": { "rebalance": "manual" } },
  "streams": [ { "id": "news", "inputs": [ ... ],
                 "placement": { "ingest": "in", "deliver": ["edge"], "dvr": { "group": "in", "replicas": 2 },
                                "priority": 10, "bitrate_mbps": 6, "zone": "ams" } } ],
  "transcoders": [ { "id": "ladder", "source": "news", "placement": { "group": "gpu", "cpu": 4 } } ] }
```

- `streams[].placement.ingest` names the group whose members may ingest the stream (inputs, descrambling, processing,
  push outputs); exactly one member runs it. The group must share the role `ingest` (`cluster.groups[].roles`).
- `deliver` names groups (role `deliver`) whose members serve the stream to viewers. Not a job: every member serves
  it, pulling it on demand.
- `dvr` records the stream on `replicas` (1 to 8) members of a group with the role `dvr`, each on another node.
- `priority` (0 to 1000, default 0): higher is placed first when capacity is short. `bitrate_mbps` (default 8) is
  what the scheduler counts until the job reports a measured bitrate. `zone`: only nodes of that zone.
- `transcoders[].placement.group` (role `transcode`) runs the whole ladder on one member, chosen by what its GPUs
  and ffmpeg can really do ([Transcode ladders](#transcode-ladders)); `cpu` overrides the cores the scheduler counts
  for it (without it: 0.5 for the worker, plus per CPU-encoded rendition 1 core up to 480p, 1.5 up to 720p, 3 up to
  1080p, 6 above, and 0.25 for a rendition that is copied or encoded on a GPU).
- Changing `placement` never restarts a stream; it only changes where the controller places it.

**Placed streams run only where the table says** ([Stage derivation](#stage-derivation)): a node runs a
placed stream (or transcoder) only for a job its table gives it, or to deliver it. Before a node has a table nothing
placed runs on it.

**Jobs.** `ingest:<stream>`, `transcode:<transcoder>`, `dvr:<stream>#<n>` and `mux:<multiplex>` (see
[Placed multiplexes](#placed-multiplexes)). Each has a demand per resource (CPU
cores, Mbit/s in and out, archive GB) and hard constraints: its group, the adapters of its `dvb` inputs (a job that
reads `sat1` only goes to a node that has `sat1`), its zone, and for DVR replicas that no two share a node. An ingest
job is **exclusive** when two copies would be harmful: it reads a tuner, has a push output (`udp`, `modulator`, an
`srt` caller, `rtmp`, `http_push`) or scrambles (Simulcrypt). A transcode job is exclusive when one of its rendition
streams (a stream with a `transcode` input of it and no placement of its own) pushes or scrambles.

**The scheduler** is one pure function of the jobs, the facts about every node (state, draining, capacity, tuners,
zone, the jobs it reports), the previous table and the time; the same inputs always give the same table. Every job is
either assigned or pending with a reason. Per round (once a second on the controller):

1. **Adoption.** At the start of a term the controller waits until a majority of the nodes reported (at most 5 s)
   and adopts every job the nodes report, with its node and generation: a controller change moves nothing.
2. **Sticky.** A job stays on its node while that node is `up` or `suspect`, still in the group and still meets the
   job's constraints. A healthy job never moves unless asked (drain, rebalance, move).
3. **Failover.** A job of a `down` (or `unauthorized`/`incompatible`) node is placed again at once; an exclusive job
   only after the fence (below).
4. **Placement.** Unassigned jobs, higher `priority` first, go to the member that is `up`, not draining, meets the
   constraints and has room, with the most free capacity in its scarcest resource (then fewer jobs, then the lower
   node id). Capacity is what the node reports (`cluster.nodes[].capacity`, else probed); a resource without a known
   capacity is unlimited. The load counted against it is the sum of the demands of the jobs assigned to it.
5. **Pending** jobs say why: `no_group`, `no_candidates` (down, draining, missing adapter, zone, replica already
   there), `no_capacity`, `stopping` or `fencing` (an exclusive job waiting for its old node, below). The first three
   raise `cluster_job_unplaced` once per job.

**Exclusive jobs and fencing.** A node runs an exclusive job only while it hears from a controller that sees it, and
only on the controller's current table:

- The controller's status (which every node polls once a second) carries `controller_table { term, generation,
  seen_ms_ago }`: the table it holds when it answers, and how long ago it last heard from each node (stamped when
  each poll's answer arrives).
- A node whose table is older fetches the controller's table first. Only once it holds at least the advertised table
  does it extend its fence to *poll sent − seen_ms_ago + lease_ms* (the poll's send time, on its own clock). A failed
  fetch extends nothing.
- The controller re-places an exclusive job of a silent node only `fence_ms` after it last heard from it. The budget
  is explicit: `lease_ms` (the node's fence ends at most that long after the controller last heard from it) + 500 ms
  measurement error + 500 ms for the node to actually stop sending + 10% of `lease_ms` for clock drift. With the
  default lease that is 4.3 s.
- A node it has not heard from in its term counts as possibly running anything until `fence_ms` after the term
  began, and in that first `fence_ms` only a report made from a table of the new term counts. A node removed from
  `cluster.nodes` is invisible to a new controller, so in the first `fence_ms` of a term every exclusive job that
  was not adopted from a report waits as `fencing`.
- The controller fences in its own exclusive jobs only once it holds a committed table of its term (after
  adoption), never on the previous term's table.
- A node that answers but keeps reporting an exclusive job as `fenced` for `fence_ms` (a one-way partition, a node of
  another protocol version) loses it: since that report may be a second or two old, the job first waits as `fencing`
  on that node for another `fence_ms`, then goes to another node. A node removed from `cluster.nodes` keeps its
  exclusive job fenced for `fence_ms` before it is placed elsewhere. A job that becomes exclusive while it moves
  make-before-break stops on the new side first and goes back to the old one.
- A node that stopped reporting a job but has not applied the table that took it away (its fetches fail) holds a
  `stopping` job for at most `fence_ms`: without the newer table it cannot extend its fence.
- Fence, "last heard" and the controller's handover and rebalance times run on `CLOCK_BOOTTIME` on Linux, so a
  suspend or a VM pause that the guest sees counts. On macOS (development) the clock is `CLOCK_MONOTONIC`, which keeps
  running in sleep there; elsewhere `CLOCK_MONOTONIC`, which such builds do not support for clusters. A hypervisor
  that hides a pause from the guest cannot be detected; keep such pauses well below a lease.

Without a controller a node keeps its non-exclusive jobs running (fail static) and reports its exclusive ones as
`fenced`. So a partition, in either direction, never yields two senders of one multicast.

**Every controller change briefly takes exclusive jobs off air.** For headend operators: when the controller is lost,
every node stops its exclusive jobs (tuners, multicast and other push outputs, Simulcrypt) once its fence runs out
(`lease_ms`), the election takes about one to two leases, and the new controller waits up to `fence_ms` before it
lets an exclusive job run again. With the defaults that is roughly **8 to 10 seconds without those outputs** on every
controller change; non-exclusive jobs (HLS, HTTP-TS, DVR) keep running. The jobs go back to the nodes they were on.
Plan controller maintenance accordingly (move the controller role off a node in a quiet moment), and give the
candidates stable networking.

A simulation (`crates/gammity-api/src/cluster/placement_sim.rs`) checks this over seeded schedules with per-message
latency, clocks running 1% fast or slow, one-way and two-way link failures, lost table fetches (also for seconds in a
row on one node), stale reports, stop delays, crashes, controller changes with the adoption wait, drains, moves and
rebalances. Its nodes run the real reporting path of stage derivation: a real `Placement` per node with the real
gates and report, streams that take up to 3 s to stop, and an exclusive job counted as sent only while its stream runs
and the real gate of its push output is open. Two variants keep the reasons visible: nodes that report from their
table only (abstract model, outputs taking up to 3 s to stop) and the real path with every gate open both find
overlaps.

**How a node obeys the fence** ([Stage derivation](#stage-derivation)): it reports the jobs its data plane actually
runs (a stopping job until it stopped); every push output of a placed stream sends through a gate that is a deadline
on the cluster clock (the end of the fence while the table gives the node the job, else closed), checked at every
flush, so a lapsed fence stops the output at its next flush without a timer, a packet or a running task; and a timer
on the fence's end derives again, which stops a tuner or Simulcrypt job.

**Drain (Maintenance).** `POST /api/v1/cluster/nodes/{id}/drain` (on any node; it reaches the node over
`/cluster/v1/drain`) makes the node `draining`, called **Maintenance** in the dashboard and in
[maintenance.md](maintenance.md); the controller moves its jobs one at a time, and the other nodes switch their
streams whose input pulls from it to their next input (see [Maintenance](#maintenance)). A non-exclusive job moves make-before-break: the
new node starts it, and the old one keeps it until the new one reports it on air (`moving` in the API; at most 30 s
when the new node never does). An exclusive job moves break-before-make: it waits as `stopping` until the old node
applied the table and stopped it, then starts on the new node. `undrain` ends it; no job moves back by itself. The
flag lives on the node and is kept in `<data_dir>/cluster/drain.json`, so a restarted node is still draining; when the
file cannot be written the API answers `500 not_persisted` (the flag holds until a restart).

**Rebalance and moves.** `POST /api/v1/cluster/rebalance?preview=1` lists what a rebalance would move (from the most
to the least loaded members, by the share of their scarcest resource, at most 32 jobs, non-exclusive only,
make-before-break); without `preview` it does it. With `cluster.scheduler.rebalance: "auto"` the controller also
moves by itself, at most one job per 30 s and only while a node of a group is above 85% and another member below 50%.
`POST /api/v1/cluster/jobs/{id}/move` with `{ "to": "<node>" }` (optional: the best other member) moves one job
(write `#` in a DVR job id as `%23`). These three run on the controller; another node answers `409 not_controller`
with the controller's URLs. A move the scheduler cannot do is `409 move_refused` with the reason.

**The table on the nodes.** Every entry has the node and the table generation in which the job got it, so a job's
generation changes exactly when it moves (`table::moved` lists those jobs between two tables, for consumers that read
a job's output from its node); whenever jobs moved, a node bumps the cluster's assignment generation (a local counter
that never goes back), which the provider resolver of the link follows at once. A node whose table is older than the
controller's `controller_table` fetches `GET /cluster/v1/assignments` from the controller and refuses tables of a
lower term than it has seen. Each node reports the jobs of its table in its status (`jobs[]`: `id`, `generation`,
`state` `running`, `starting` or `fenced`, `handover` for the old side of a move, and the measured `mbps` of an ingest
job on air) together with `assignments`, the version of the table they were read from (one snapshot).

**Limits.** A round looks at each job once against each member of its group; 5,000 jobs over 64 nodes take a few
milliseconds in a release build (the test bounds it at 50 ms). A transcode job is reported `running` once its worker
runs and delivers (so a make-before-break move of a ladder ends when the new worker is up, not on the 30 s handover
timeout), and `starting` before that and while its transcoder has no demand.

### Transcode ladders

A transcoder with `placement` is one job, `transcode:<id>`, for the whole ladder. The scheduler
places it by what the nodes of its group really have, not by CPU alone.

**What a node reports** (in its status, `capacity` and `usage`; a node only reports it once its capability probe has
run, which a node with the role `transcode` starts at once):

- `capacity.gpus[]`: per GPU `id` (`nvidia:<index>` or a render node), `vendor`, `enabled` and `degraded`,
  `max_sessions` and `sessions` (reserved by the running workers), `memory_max_mb` and `memory_used_mb`, and the
  `encoders`, `decoders` and `filters` that passed their test on it. These are the numbers of the node's own GPU
  manager ([transcoding.md](transcoding.md#gpu-manager)), so what the scheduler counts is what the node
  enforces.
- `capacity.transcode`: the video `encoders` that work on the CPU (`libx264`, ...) and the `filters` (of `scale`,
  `overlay`, `drawtext`, `yadif`, `bwdif` and the device filters) that ffmpeg lists; `usage.transcode.cores`: the CPU
  cores the transcoder workers take (software renditions by resolution, 0.5 per worker).
- Per transcode job in `jobs[]`: `gpu[]` (the sessions and memory its worker holds on each GPU), `cpu_cores`,
  `gpu_degraded` and `software` (a ladder that asks for a GPU encodes video on the CPU).

**What a ladder asks for.** From the resolved transcoder (its profile and defaults count): the hardware pipeline
(`hw`) and the GPU it is pinned to (`device`), whether the source is decoded on the GPU (one decode session), one
encode session per rendition that is encoded (video memory by frame size, as the GPU manager estimates it), the
filters it needs (`scale` for any encoded video, `overlay` for a logo, `drawtext` for a burn-in, `yadif` for forced
deinterlacing), `on_full`, and the cores of the renditions the CPU encodes.

**Constraints** (checked every round, also for a job that is placed already): the node has the filters; for `hw: "none"`
the software encoder of every codec; for `hw: "nvenc"` (or another family) a GPU that has the family's encoder for every
codec, so a ladder with `hevc_nvenc` never lands on a node whose GPUs lack it, and a pinned `device` must exist;
for `hw: "auto"` either. A node that has not reported its capabilities is not checked. A job that waits says why per
node (`no_candidates`: `n2: no GPU with hevc_nvenc (hw: nvenc)`; `no_capacity`: `n1: no GPU has room for the whole
ladder (on_full: fail)`).

**Placement** mirrors the node's own GPU manager, per GPU, on top of what the node carries that the controller does
not place (the node's sessions minus what its jobs report holding):

1. A GPU that fits the whole ladder (decode and every encode session, with their memory) takes it: the one with the
   most free sessions, then the most free memory, so ladders spread over the GPUs of a node.
2. Else `on_full`: `fail` does not fit; `cpu` puts as many renditions as fit on the best GPU and the rest on the CPU;
   `split` tries a second NVIDIA GPU for the rest before the CPU.
3. Without a usable GPU (none, or all degraded) a ladder with `hw: "auto"` (or `on_full` other than `fail`) is encoded
   in software.

Nodes are ranked by how well the ladder fits (whole ladder on GPUs, then some renditions on the CPU, then all of it on
the CPU), and only then by free capacity. The **CPU is a last resort**: it is chosen only when no node of the group has
a GPU with room, even when a CPU node has more headroom. A kept ladder is not moved for a slightly better fit, with
one exception: a ladder that runs on the CPU (a cold start where the GPU node joined after the controller placed the
ladder, or every GPU was full) moves once, make-before-break, to a node where the whole ladder fits on GPUs once such a
node has had the room for `cluster.scheduler.gpu_upgrade_after_s` (`cause: gpu_upgrade`, at most once per ladder in
10 minutes, never for a ladder moved by hand). See [gpu-upgrade.md](gpu-upgrade.md).

**Measured replaces estimated.** Once a node reports a ladder running, the scheduler counts what its worker holds
(`jobs[].gpu`, `cpu_cores`) instead of the estimate, on the CPU as on every GPU.

**Failover and `gpu_degraded`.** A ladder of a dead node is placed again at once (ladders are not exclusive unless
their rendition streams push or scramble) and lands on a GPU node when one has room, else on the CPU of a node. When
the node reports `gpu_degraded` for a ladder (a GPU is degraded, so a rendition that wants a GPU runs on the CPU, or
the ladder waits for a GPU), the controller moves it, make-before-break, to a node where the whole ladder fits on GPUs
(`cause: gpu_degraded`), at most one ladder per node per round. **No oscillation:** a job that got a node (by a move,
a failover or a placement) is not moved for a degraded GPU within 10 minutes of it, so two nodes whose GPUs fail in
turn do not pass a ladder back and forth, and ladders that want a GPU are never moved by rebalancing.

**Derivation.** The node of the job runs the transcoder and its rendition streams; the source is pulled there from the
ingest node when the node does not ingest it; the deliver nodes of the source pull the renditions from the transcode
group, and follow the job to its new node at once ([Stage derivation](#stage-derivation)). An ABR master on a deliver
node (an HLS output with `variants`) keeps serving while the ladder restarts elsewhere.

### Transcoding per node

`cluster.nodes[].transcoding` (the `transcoding` of a neighbor in `nodes[]`) gives one node lighter settings of
shared transcode profiles: `profiles[] { id, hw?, on_full?, rendition_overrides[] }`, with the same rendition ids.
The merge order is profile, then node, then user; the details are in
[transcoding-profiles.md](transcoding-profiles.md#per-node-in-a-cluster).

```json
{ "id": "n3", "url": "https://192.0.2.33:8443", "roles": ["transcode"],
  "transcoding": { "profiles": [ { "id": "hd", "hw": "none",
    "rendition_overrides": [ { "id": "1080p", "video": { "height": 720, "bitrate_kbps": 3000 } } ] } ] } }
```

- **The scheduler counts it.** The demand of a ladder (`transcode:<id>`) is computed per candidate node: the node's
  `hw`, `on_full` and rendition sizes decide which encoders it needs, how many sessions and how much video memory.
  A ladder that does not fit a weak node at the profile's settings (no NVENC there, too little video memory) fits
  with the node's override; every other node is asked for the profile's settings.
- **Applied per node.** Every node applies its own policy to its effective config (only profiles change); its
  transcoders run with the node's settings, and a change restarts only the transcoders whose settings change, never
  a stream or its input. `GET /api/v1/transcoders/{id}/effective` and `GET /api/v1/streams/{id}/transcode/effective`
  show the settings in force on the node that answers.
- **Controller-managed** like a node's `sync` and `dvr`: the controller writes it into every node's file, and it
  needs cluster protocol 1.2 on every node (the controller refuses to introduce or change one while a node may run
  an older build).
- **On the node page** (Nodes, a neighbor, Transcoding) you see its GPUs with their sessions, the ladders it runs
  and where, and the profiles it runs lighter, with hardware, a full GPU and bit rate, width and height per
  rendition.

### Streams that are transcoded inline

The stream-side settings and what they mean are in [transcoding.md](transcoding.md#two-ways-to-transcode).

A stream with a `transcode` section ([transcoding.md](transcoding.md)) is not tied to one node. Every node lowers the
shared config itself into the same parts it runs on a single server (the source part `<id>~source`, the transcoder
`<id>~transcode` and the rendition streams), and the cluster places those parts like a standalone ladder:

```json
{ "id": "tv",
  "inputs": [ { "id": "sat", "type": "dvb", "adapter": "sat1", "pnr": 101 } ],
  "transcode": { "renditions": [ { "id": "hd", "video": { "codec": "h264", "height": 1080 } },
                                 { "id": "sd", "video": { "codec": "h264", "height": 576 } } ],
                 "placement": { "group": "gpu" } },
  "outputs": [ { "type": "hls", "id": "hls" } ],
  "placement": { "ingest": "headend", "deliver": ["edge"], "dvr": { "group": "archive" } } }
```

| Job | What it is |
| --- | --- |
| `ingest:tv~source` | The inputs, failover, descrambling and the input side of processing (`streams[].placement.ingest`). |
| `transcode:tv~transcode` | The worker and every rendition stream (`transcode.placement`). |
| `dvr:tv~source#<n>` | The archive of the stream (`placement.dvr`), recorded from the primary rendition (or from the source with `transcode.record: "source"`). |

- `streams[].placement` places the stream; `transcode.placement { group, priority, cpu, zone }` places the worker.
  Without `transcode.placement` the worker runs in the group of `placement.ingest`, with the stream's `priority` and
  no zone; validation refuses that when the group has no member with the role `transcode` and names
  `transcode.placement.group` as the field to set.
- Among candidates that are equally good (the same GPU tier, about as much room: within 5% of the scarcest resource)
  the worker goes to the node that ingests the stream, so the stream does not cross the link between ingest and
  transcoding. It never takes a worse GPU tier or a clearly fuller node for that, and a kept worker is not moved for
  it.
- Deliver nodes pull the rendition streams from the transcode group. They pull the untranscoded source only for an
  output bound to it (`rendition: "source"`) that runs at the deliver stage.
- The archive (`record: "output"`, the default) is the primary rendition's. With `placement.dvr` the DVR nodes pull
  the primary rendition from the transcode group and record it under the stream's id; without it the stream records
  where it is transcoded. A node that only delivers never records it.
- One node that holds every role runs the whole chain locally, without a link hop. A stream without `placement` runs
  the whole chain on every node that runs it (`cluster.nodes`).
- Exclusivity follows the rendition streams: a push output or scrambling of the stream makes the transcode job
  exclusive (its gates follow `transcode:tv~transcode`); the ingest job is exclusive only for a tuner or a push output
  bound to the source.
- `GET /cluster/jobs` names the stream as the `subject` of each job and the stage as its `kind`;
  `GET /cluster/streams/tv` shows the ingest, transcode, DVR and deliver nodes and the hops ingest → transcode →
  deliver, with `"inline": true`. Events of these jobs name the stream. The internal ids stay in the job ids and in
  metric labels.
- In a hot-standby pair both nodes run every part and the worker; a held (Simulcrypt-scrambled) stream holds every
  part of it.

**Mixed versions.** Nodes that lower differently would disagree on the jobs, and a `1.0` node refuses a shared
document with a field it does not know as a whole. A node speaks cluster protocol `1.1` from this release on; while
any node of the cluster reports an older protocol (`1.0`), or its protocol is not known (it has not answered yet, is
down or refuses the cluster key), the controller refuses a change of shared config that brings in a key of inline
transcoding: `streams[].transcode` (also a disabled one), `outputs[].rendition` and
`settings.transcoding.separate_streams` ("not every node of the cluster can run ... yet"). Update every node first and
wait until each answers. A node that is down blocks these changes until it is back: bring it up again (with this
release), or remove it from the cluster (`cluster.nodes`) if it stays away. Changes that leave those keys as they are pass, so an older node does not block other
changes.

## Stage derivation

Every node turns the shared config and its assignment table into the streams it runs itself:
`effective streams = derive(shared config, table, own id, fenced in)`, a pure function applied through the normal
diff and apply path, so a change restarts only what it changes. Streams without `placement` are untouched, and a
server without a `cluster` section derives nothing.

For a placed stream:

- **ingest**: the node the table gives `ingest:<id>` (and the old node of a make-before-break move until the new one is
  on air) runs the stream as configured, with its `ingest` outputs: push outputs (`udp`, `modulator`, an `srt` caller,
  `rtmp` in `push` mode, `http_push`, and `hls`/`dash` outputs with `push`, which upload to an origin, CDN or object
  store) and previews by default. Give viewers on the deliver nodes an HLS output of their own next to the uploading
  one. When the node is also in a deliver group it runs the `deliver` outputs
  too: **one node holding every role runs one local stream, without a link hop**.
- **deliver**: every member of `placement.deliver` serves the stream's `deliver` outputs (HLS, DASH, HTTP-TS, SRT
  listener, radio, `link` by default). A deliver node that does not ingest pulls the stream with one `gammity` input
  `{ "id": "cluster", "from": ["<ingest group>"], "stage": "ingest" }` (no processing, scrambling, backup, guide or
  quality monitor of its own: the ingest node did that; the guide, preview and catch-up arrive through the link
  derivation). The cluster resolver finds the node that runs the stage and follows the assignment generation, so a
  move of the ingest job changes nothing in the consumer's config: it switches provider without a restart, with at
  most one discontinuity.
- **dvr**: the nodes of `dvr:<id>#<n>` record the stream (its `dvr` section), pulling it like a deliver node when they
  do not ingest it. With two or more replicas and no `dvr.sync` of its own, each replica gets
  `sync: { "from": ["<dvr group>"], "mode": "repair" }` and fills its holes from the others
  ([DVR replication](#dvr-replication-between-nodes)). Without `placement.dvr` the stream records where it is
  ingested. A pulling node that may record or transcode the stream (it is in the DVR group or a transcoder's group)
  pulls it all the time, also for an on-demand stream, so a replica or transcoder that moves to or from it does not
  restart the stream.
- **transcode**: a transcoder with `placement` runs on the node of `transcode:<id>` together with its rendition streams
  (streams without placement with a `transcode` input of it); the source is pulled there when that node does not
  ingest it. Other members of the source's deliver groups pull the rendition streams from the transcode group.
- Anything else does not run on the node: the stream is kept but disabled, so references to it stay valid.

`outputs[].stage` (`ingest` or `deliver`) moves an output to the other stage: a multicast with `"stage": "deliver"`
is sent by every deliver node (and no longer makes the ingest job exclusive); an HLS output with `"stage": "ingest"`
is served by the ingest node only. On a stream without `placement` the key is a warning.

The catalogue of a node says the stage it runs each stream as (`ingest`, `transcode`, `dvr`, `deliver`; `local` for
an unplaced stream), so a `gammity` input that asks for `stage: "ingest"` never pulls from another deliver node.
Placed streams are read-only in the API like other derived config.

**Exclusive jobs on the wire.** Every push output of a placed stream sends through a gate. The gate is a deadline on
the cluster clock: the end of the node's fence while the node's table gives it the job, else closed; the placement sets
it under its lock whenever the table, the fence or the rules change, so a table that takes a job away closes its gates
before the fence can be extended on it. The gate is asked where the bytes leave and drops what would be sent while it is
closed:

- UDP: for every batch of the direct path and every datagram of the CBR pacer (which keeps clocking padding);
  announcements of SAP are not sent (and a deletion only for a session that was announced);
- a modulator: right before every write to the card, in its writer thread; and the card is open only while the gate is
  open: once the gate has been closed for 250 ms the output mutes the card (when the driver supports muting) and closes
  the device, and opens it again when the gate opens ([modulators.md](modulators.md#in-a-cluster));
- HTTP push (`http_push`): for every frame of the request body; a closed gate fails the body, which abandons the
  upload;
- HLS and DASH with `push`: before every upload, and an upload in progress is abandoned when the gate closes;
- an SRT caller and an RTMP push: for every chunk (RTMP also for every write to the socket).

A lapsed fence therefore stops the output at its next flush, without a timer, a packet or a working cluster task; while
the gate is closed the stream itself keeps running, so its viewer outputs and its pulls go on. **Connection-based push
outputs** (an SRT caller, an RTMP push, HTTP push) connect only while their gate is open, and end their session once
the gate has been closed for 250 ms, so a node whose fence ended (or one that waits for a job) never holds a second
session at the destination (a single-caller SRT listener, an RTMP server that refuses a second publisher, a long PUT).
The output then shows `idle` until the gate opens again. The output list of a stream shows `gate_open` for every gated
output (the dashboard says "Cluster: held, sends nothing").

A stream whose job waits to come back to the node (`fencing` after a controller change, `stopping` during a drain or a
move towards it) keeps or starts running with its gates closed, so it is not restarted when the job is given back and
viewers do not notice a controller change. The residual: what an output handed to the kernel or to libsrt before the
deadline still leaves (a UDP batch in flight, the SRT send buffer within its latency until the session ends, datagrams
scheduled ahead with kernel pacing).

**Tuner and Simulcrypt jobs stop more slowly.** A job that is exclusive for more than its push outputs (it reads a
tuner or scrambles with Simulcrypt, also through a rendition stream) is not derived while the node is not fenced in: the
stage loop looks at the fence on the cluster clock every 250 ms and derives again when it lapsed, the run loop applies
it (behind a config change that is being applied, if any), and every stream that stops is cancelled at the same time,
with its outputs, and gets one deadline in all (1.5 s, then the rest is aborted: many tuner jobs stop as fast as one) and
the stream's Simulcrypt session ends with it. What is released then: the stream's read of the tuner (its source
subscription, which lingers up to 5 s in the source registry before the source stops), its descrambling and its ECMG
session. The DVB adapter itself is node configuration: it stays tuned as configured. The node keeps reporting such a
job until its source can no longer linger, and the controller gives it to another node only `fence_ms` +
`SLOW_STOP_MS` (10 s) after it last heard from a silent node, instead of `fence_ms`: failover of a tuner or
Simulcrypt job takes about 15 s with the default lease.

**What a node reports.** The jobs its data plane runs (from the effective config the runtime applied last, so a
stopping job is reported until the runtime stopped it) and the jobs of its table that have not started yet: `running`
on air, else `starting`; an exclusive job is `fenced` only when it produces nothing exclusive (not running, or running
with every gate closed when its push outputs are its only exclusivity); `failed` (with `reason`) when an adapter its
`dvb` input reads has no device or is unusable on this node: the scheduler then places it elsewhere and not back
there while the node reports it (it reports such a job with generation 0 when the table gives it elsewhere).

**Fail static.** Without a controller a node keeps its last table: everything keeps running, only the gates of
exclusive jobs close when the fence ends (and tuner and Simulcrypt jobs stop).

### Placed multiplexes

A multiplex is placed like a stream: `multiplexes[].placement` names a group, the controller's scheduler runs the
whole multiplex (the multiplexer and every output) on exactly one member, and moves it when that member fails.

```json
{ "multiplexes": [ { "id": "dvbc-1", "bitrate_kbps": 50000, "services": [ ... ],
                     "outputs": [ { "type": "udp", "id": "mc", "address": "239.10.0.1", "port": 1234 } ],
                     "placement": { "group": "mux", "priority": 10, "adapters": ["mod1"], "zone": "ams" } } ] }
```

- `group` must share the role `ingest`. `priority` (0 to 1000) and `zone` work as for streams. `adapters` lists
  adapter ids (`adapters[]` of a node's own config, for example the card of a modulator this multiplex feeds) that a
  node must have to run it: a node without one of them is never chosen, also not at failover (the job then waits
  with `no_candidates`, `n1: no adapter mod1`).
- **The job** is `mux:<id>`. Its demand is exact: `bitrate_kbps` in and out, and a little CPU per service. It is
  **exclusive** when the multiplex has a push output (`udp`, an `srt` caller) or a service scrambled with Simulcrypt
  (also without any push output): it is then fenced like an exclusive ingest job. There is one job per multiplex (a multiplex never runs on two nodes),
  and exclusive jobs never move for balance.
- **Fencing.** Every push output of a placed multiplex sends through a gate keyed `mux:<id>/<output>`: open until the
  end of the node's fence while its table gives it `mux:<id>`, else closed, checked at every flush of the UDP pacer
  and every SRT chunk, exactly as for a placed stream. A node cut off from the controller stops sending when its
  fence lapses; the controller gives the job to another node only `fence_ms` after it last heard from the old one, so
  two nodes never send the same multiplex. A multiplex with a Simulcrypt-scrambled service is not derived while its
  node is not fenced in (it stops, ending its ECMG sessions), and is moved after `fence_ms` + 10 s. A node reports the
  job `fenced` only once its gates are closed (or the multiplex stopped).
- **Moves.** A drain or a manual move (`POST /api/v1/cluster/jobs/mux:<id>/move`) is break-before-make for an
  exclusive multiplex: the target starts it with its gates closed (no restart when the job arrives), the old node
  closes its gates, reports it stopped, and only then does the target get the job. A multiplex without a push output
  moves make-before-break.
- **Derivation.** The node of the job runs the multiplex as configured; every other node keeps it disabled (its
  HTTP-TS output is served only where it runs). The streams of its services are pulled there when they do not run
  there anyway: a placed stream from its ingest group (`stage: "ingest"`), a rendition stream from its transcode
  group (`stage: "transcode"`), a stream without placement that `cluster.nodes` keeps on other nodes from those nodes
  (`stage: "any"`). Such a source has none of its own outputs (unless the node also delivers it) and no archive (it
  is recorded where it runs), and is pulled all the time, also an on-demand stream. A deliver node that is in the
  multiplex's group pulls a placed source all the time, decided from the group and not from the table, so a multiplex
  that moves to or from it does not restart the stream. A stream without placement and without `cluster.nodes` runs on every node, so
  it is read locally. When the job moves, the sources follow it.
- **Status.** Multiplex jobs are listed in `GET /api/v1/cluster/jobs` (kind `mux`, subject the multiplex id), with
  drain, move and rebalance like any other job. `GET /api/v1/multiplexes/{id}/status` has a `cluster` block with the
  job (node, state, hand-over, why it waits) on every node, also on the nodes that keep it disabled (its numbers there
  are those of the disabled copy), and the multiplex page of the dashboard says where it runs. A node whose
  `placement.adapters` card has no device or an error reports the job `failed`, and the scheduler moves it.
- **Hot-standby pair.** `placement` is refused in a pair (`cluster.standby`): a pair runs every multiplex on both
  nodes and sends its push outputs only on the active one (see [What is gated](#what-is-gated)).

**One node with `cluster.nodes`.** A multiplex without `placement` may instead name exactly one node in
`multiplexes[].cluster.nodes`: it runs on that node and is kept disabled on every other node. It is not a job of the
scheduler and its outputs are not fenced (one node can never be a second sender), with or without a controller, so it
keeps running while its node is cut off and after a restart without a controller; it does not move when the node
fails (give it a `placement` for that). This supersedes the earlier note that such a multiplex's push outputs would
be gated on its node's fence. **Changing `cluster.nodes`** from one node to another while the old node is
partitioned can send it twice (the old node does not get the new shared config until the partition heals): move it
while the old node is reachable, or use `placement`. `placement` and `cluster.nodes` together are refused. In a
cluster, a multiplex with a push output or a Simulcrypt-scrambled service needs one of the two (validation refuses it
otherwise), or every node would send or scramble it.

`GET /api/v1/cluster/streams/{id}` shows a placed stream as this node sees it: the ingest job (node, handover, pending
reason), the DVR replicas and transcoders, the deliver nodes, every involved node with its stage, state and bitrate
from its catalogue, and the hops from the ingest node with the bitrate each consumer receives.

## Component filters

Intra-cluster replication (the cluster data plane, which runs over the link transport) will copy a
stream to other nodes through a component filter, so a replica can be lighter than the origin. The setting exists
now; it takes effect when replication is built:

```json
{ "id": "ch1", "cluster": { "filter": { "drop": ["eit_schedule", "teletext"] } } }
```

- `streams[].cluster.filter` uses the vocabulary of an output's filter ([outputs.md](outputs.md#component-filters)).
- Without it, replication uses the `filter` of the stream's enabled `link` output; without that, nothing is removed.
  The code reads it with `Stream::replication_filter()`.
- **A replica cannot serve what the filter removes.** A node that serves a stream from a filtered replica has no
  SCTE-35, teletext or EIT schedule to give its viewers, whatever its own outputs ask for. Filter replication only
  for components no node needs.
- On a server without a `cluster` section the setting is accepted with a warning.

## Streams between nodes: the cluster on the link

Inside a cluster every node can pull any stream from the node that runs it, with **no `link` section at all**. The
cluster uses the gammity link ([link.md](link.md)) for everything that moves streams; `/cluster/v1/` stays control
traffic only (there is no `/cluster/v1/streams` route and no `cluster` input type).

```json
{ "id": "ch1",
  "inputs": [{ "type": "gammity", "id": "main", "from": ["origin1", "origin2"], "timeout_s": 3 }] }
```

- **Implicit peers.** Every other node is a link peer of this node that may read every stream with every share
  (`ts`, `meta`, `epg`, `preview`, `dvr`, `dvr_mirror`), whatever the `link` output of the stream says (that output
  and its filter are for peers outside the cluster). The key is derived from the cluster secret: HKDF over
  `cluster.secret` with the purpose `link`, and the link signing key from that, so a server outside the cluster cannot
  sign for a node (it lacks the secret), and a node's link signature is not a cluster signature. The key in use is
  the rotated cluster key; during a rotation and its grace period the next and previous keys are accepted too, exactly
  like the cluster's own keys.
- **Which listener.** Nodes are answered on `/link/v1/` of listeners with the `cluster` role only, signed to the
  node's id. A `link.peers` id is refused there, and a node id is refused on a listener with only the `link` role (a
  node gets nothing extra on a public link listener). Nodes have no request rate limit and no limit on concurrent
  pulls; all nodes share one grant (one entry per stream, whatever the number of nodes). A listener with both roles answers both, each on its own
  terms. Validation refuses a `link.peers` entry with the id of a node.
- **Implicit upstreams.** Every other node is an upstream of this node: its id, the `url` of its `cluster.nodes`
  entry and the cluster's TLS (mutual TLS under `cluster.tls`, plain HTTP with `allow_plaintext`). No watch loop runs
  between nodes: the heartbeat follows each node's catalogue, the catalogue carries the descriptor generation of every
  stream (`link_generation`), and a descriptor is fetched again when that moved (also after a reconnect: only what
  moved is fetched again). `GET /api/v1/link` lists these
  upstreams with `cluster_node: true`; the pulls show as peer sessions labelled with the node id on the node that
  serves them.
- **`from` names nodes and groups.** A `gammity` input may name nodes and groups (a group stands for its members,
  without this node); a name that is both a link upstream and a node or group is an error, and so is this node's own
  id. Link upstreams may be mixed in: they come after the nodes.
- **Ranking.** Candidates are the nodes of `from` that are `up` (or in maintenance, as a last resort), have the stream
  in their catalogue, run the stage the input asks for (`stage`: `ingest`, `transcode`, `local` for a stream of the
  node's own config; `any` or unset takes every stage), and whose descriptor says the stream is on air or starts on
  demand without looping back. Nodes in maintenance come after all others (an input that has nothing else keeps
  pulling from one). Nodes below 0.85 of their scarcest resource (CPU, outgoing bandwidth, sessions, as far as the
  node reports a capacity) come before overloaded ones; then the node pulled from last (stickiness); then the node
  with the most free outgoing bandwidth (its capacity, declared or [detected](#bandwidth-per-node), minus what it
  sends; when both nodes know it); then the least loaded; then the order of `from`. The input keeps a provider that works and moves on after `timeout_s` without data, on disconnect, or when
  the node no longer has the stream (an on-demand stream starts with the first pull). When the scheduler moves its
  assignments (the assignment generation of the cluster), every input ranks again at once, the sticky choices made
  before stop counting, and an input whose working node is no longer the best choice moves once. Without a controller nothing changes: `from` is
  static.
- **Facilities.** The guide, the preview picture and catch-up of the stream arrive through the same derivation as for
  any link upstream (the EPG source `_link_<node>`, a preview output with `source: "link"`, `dvr.sync` in `proxy`
  mode), without configuration.
- **Hops.** Each `gammity` input in `GET /api/v1/link` shows its provider, bitrate (`bitrate_bps`), reconnects, bytes
  and `cluster_hop: true` when the provider is a node, plus its `transport` (`http` or `srt`), what decided it
  (`transport_rule`) and, over SRT, the round-trip time, loss and retransmissions (`srt`): the data of the topology
  view. The descriptor of a node's stream says the stage it runs as (`state.stage`).
- **Picking a source.** `GET /api/v1/sources?kind=gammity&q=` merges the catalogues of the other nodes and the link
  upstreams into one searchable list (name, provider, its health, codecs, stage); the new-stream wizard uses it.

### Renaming a stream that other nodes pull

A node that renames a stream keeps the old id as an alias for the nodes that pull it, and those nodes change their
`gammity` inputs (and mirror rules) to the new id by themselves, exactly as between link servers; see
[link.md](link.md#renaming-a-stream). A reference in shared config follows on the controller and reaches the
nodes with the next shared revision.

### Transport per hop: SRT between sites

A hop is one node pulling a stream from another. By default every hop is HTTP-TS on the cluster link: the cluster is
usually one LAN or data centre, and HTTP reuses the listener, TLS and signing. Between sites a lossy path makes TCP
stall, so a hop can run over SRT instead (the link's SRT transport, [link.md](link.md#srt-as-a-transport): signed
stream id, AES-256 passphrase derived from the cluster secret; nothing about it is new here). `cluster.transport` is
the default of every hop and `cluster.transport_rules` override it per pair:

```json
"cluster": {
  "transport": "http",
  "srt_latency_ms": 200,
  "groups": [ { "id": "site-a", "nodes": ["a1", "a2"] }, { "id": "site-b", "nodes": ["b1", "b2"] } ],
  "transport_rules": [
    { "a": ["site-a"], "b": ["site-b"], "transport": "srt", "latency_ms": 300 },
    { "a": ["a1"], "b": ["b1"], "transport": "http" }
  ]
}
```

- **Selectors.** Each side of a rule lists node ids, group ids and `zone:<name>` (the nodes whose `zone` is `<name>`).
  A rule covers a hop when one end is on side `a` and the other on side `b`, in either direction (the path is the
  same both ways), so one rule per pair of sites is enough.
- **Precedence.** When several rules cover a hop the most specific wins: per side a node id counts 3, a group 2 and a
  zone 1 (the best selector that matches), and the rule with the highest sum wins; equal sums go to the first rule.
  A hop no rule covers takes `cluster.transport`. In the example the pair `a1` and `b1` stays on HTTP while every
  other hop between the sites runs over SRT.
- **Who decides.** The consuming node: its `ClusterResolver` hands the transport and latency of the hop between this
  node and the chosen provider to the `gammity` input together with the provider, so the choice follows the provider
  when the input fails over. A `gammity` input with its own `transport` other than `auto` wins over the rules (it
  shows `transport_rule: "input"`). Derived streams (mirror rules) follow the rules like any other input. HTTP-only
  traffic (guide, preview picture, catch-up, `dvr.sync`) is not affected.
- **Latency.** The rule's `latency_ms`, else `cluster.srt_latency_ms`, else what the providing node offers; the pull
  uses the larger of this and the input's own `latency_ms` and what the provider offers. 20 to 10000 ms.
- **Both ends need SRT.** Every node offers SRT by itself with `link.srt: auto` (the default: the listener of the
  link on an automatic port, announced in its descriptors, unless `link.srt_port` names one). With `link.srt: outputs`
  a hop over SRT goes to the stream's own `srt` output on the providing node, and a stream without one is pulled over
  HTTP-TS. Validation refuses a rule over SRT on a node whose SRT is off (`link.srt: off`, or `link.srt_port: 0`;
  error at the rule, or at `cluster.transport`). It can only check its own config: the other nodes of the rule must not
  turn theirs off either, and need the same rules (or none: a pull is decided by the consuming node alone). A hop the
  rules send over SRT to a node that offers none fails, shows the reason in `GET /api/v1/link` and in the log, and is
  never silently HTTP; the next provider or a backup input takes over.
- **One passphrase for the cluster.** `link.srt_passphrase` (optional, 10 to 79 characters) is shared by `"defaults"`,
  so it is set once and every node uses it on its listener and when it pulls from another node. See
  [the link SRT passphrase](link.md#the-link-srt-passphrase).
- **Changing rules.** The rules are read when a pull starts and again every second. A change restarts only the pulls
  whose transport (or SRT latency) it changed, over the new transport; every other pull keeps running untouched.
  The rules are not part of the shared configuration (`cluster.sync` never carries `cluster`); put the same rules on
  every node that pulls over those hops.
- **Status per hop.** Each input of `GET /api/v1/link` has `transport`, `transport_rule` (the config path that
  decided: `cluster.transport_rules[1]`, `cluster.transport`, `input`) and, over SRT, `srt`: `rtt_us`, `lost`,
  `retransmitted`, `dropped` and the running `latency_ms`. The serving node lists the same pull as a session with its
  transport.

### Mirror rules in a cluster

The delivery nodes of a cluster get their streams from other nodes with the mirror rules of the link
(`link.mirrors[]`, [link.md](link.md)); one rule, shared through the controller, serves every edge. The reference
case is the plain origin/edge install without groups or a scheduler:

```json
"cluster": {
  "id": "edge1",
  "sync": { "share": ["defaults"] },
  "nodes": [ { "id": "origin1", ... }, { "id": "origin2", ... }, { "id": "edge1", "roles": ["deliver"], ... } ]
},
"link": { "mirrors": [{
  "id": "origins", "from": ["origin1", "origin2"],
  "outputs": [{ "type": "hls", "id": "hls" }], "on_demand": { "idle_timeout_s": 30 } }] }
```

- **`from` names nodes and groups** next to the ids of `link.upstreams`: a group stands for its members (without this
  node), the order of `from` is the order of preference. The catalogue of a node is the one its heartbeat follows
  (its `link_generation` per stream), read in full once and again whenever it changes.
- **One stream, several providers.** A stream that several of the named nodes offer becomes one derived stream whose
  `gammity` input lists all of them; the cluster ranking of the previous section picks the provider and fails over
  to the next one (a derived stream is on demand by default: the pull starts with the first play request, and a play
  request for a stream that is not derived yet reads the catalogues again, at most once a second, before it answers
  404). A node that stops offering a stream, or leaves the cluster, drops out of that input; when no node offers the
  stream any more it goes after the usual grace period of 10 s.
- **Scope: `nodes`.** `nodes` names the nodes and groups that apply the rule; a node outside it ignores the rule and
  never reads the catalogues the rule names. Without `nodes` a rule is applied by the nodes with the role `deliver`
  (validation warns when no node has it). `nodes` is only valid with a `cluster` section.
- **Shared.** `link.mirrors` is part of `"defaults"`: enter the rule on the controller and every node gets
  it; `link.peers`, `link.upstreams` and `link.srt_port` stay local. A configured stream with the id of a derived one
  wins, as without a cluster.
- **Cost.** A recomputation is one linear pass over the catalogues of the rules' providers (5,000 streams on 64 nodes
  is 320,000 entries, tens of milliseconds in a release build), runs at most once a second, and nothing per entry is
  copied except for the streams that are derived.


### DVR replication between nodes

The archive of a stream can be kept on several nodes with the two replication modes of the link
(`streams[].dvr.sync`, [dvr.md](dvr.md#catch-up-from-another-gammity), [link.md](link.md)); the cluster adds the
providers, the range tables and the view:

```json
"streams": [{ "id": "cam", "inputs": [ ... ],
  "dvr": { "retention_h": 168, "sync": { "from": ["dvr"], "mode": "repair" } } }]
```

- **`sync.from` names nodes and groups** next to the ids of `link.upstreams`: a group stands for its members (without
  this node). A node holds the stream under the stream's own id, and the nodes of a cluster share every raw archive
  with each other (the share `dvr_mirror` needs no configuration between nodes). `mode: "mirror"` keeps a
  byte-identical copy of one node's archive on this node (which records nothing itself); `mode: "repair"` is for
  nodes that record the same stream (the DVR replicas of placement, both nodes of a standby pair): each fills its
  holes from the others. The replicas of a placed stream use `repair` with `from` set to the DVR group: stage
  derivation sets it for them ([Stage derivation](#stage-derivation)).
- **The provider is the node with the most complete range.** Every node publishes a DVR range table: per stream
  its archive's recorded ranges (the ones its link descriptor carries, at most 256 per stream, merged across the
  smallest gaps) and how it keeps them. The replication of a node orders the nodes of `from` that answer by how much of
  its retention window their archive holds (differences below one minute are equal, then the less loaded node, then
  the order of `from`), asks the first one and goes to the next when it cannot help. Nodes that are `down`,
  `unauthorized` or `incompatible` are not asked; a node whose table has not been read yet is still a candidate.
- **The tables are generation-gated.** The status document carries `dvr_gen`; a node fetches
  `GET /cluster/v1/dvr/ranges` of a peer only when it moved, at most four fetches per round (every 500 ms), never
  on a request path. The generation moves when a range starts or ends differently or the open end of the newest range
  grew by 30 s or more (so the published end can lag the truth by about 40 s, which only under-claims), or when
  the mode, the state, the provider, the holes, the lag (rounded: live under 5 s, then 5 s steps up to a minute and
  30 s steps after) or the bytes behind (rounded up to a power of two) changed. A stream that only relays catch-up
  (`mode: "proxy"`) is not in the table, and the table is empty (generation 0) on a node without an archive.
- **`GET /api/v1/cluster/dvr`** lists every stream with an archive on any node and, per node (this one first), its
  `mode` (`record`, `mirror`, `repair`), `sync_state`, `provider`, `lag_s` (mirror), `holes` (repair), `bytes_behind`
  (mirror), `seconds` and `ranges`, with the node's `state`: a node that is not `up` shows the last table it
  published. It is answered from the tables this node already holds; the node status of each node carries
  `dvr_lag_ms`, its largest mirror lag, for the topology view. The catalogue entry of a node says `has_dvr` for the
  streams it records.
- **Failure behaviour.** With the node that records gone, a mirror or repair node serves catch-up from its own
  archive; a restarted recorder fills its outage from the others within a few passes (the first pass runs five
  seconds after the start, then every minute). Retention is local on every node.

### Catch-up from the node that has the range

A viewer asks one node for catch-up (`/dvr/{stream}/index-{from}-{duration}.m3u8`, a timeshift, an export, a
thumbnail, `programme-{unix}.m3u8`); the archive that holds the range may be on another node. When the node's own
archive does not hold the requested time and the DVR range table of another node does, `cluster.dvr_fallback` decides
what happens (applied per request, so a change takes effect on a reload). The node's own `dvr.fallback`
([DVR policy per node](#dvr-policy-per-node)) wins over the cluster's setting:

| `dvr_fallback` | The viewer gets |
| --- | --- |
| `proxy` (default) | The playlist, segments, clips and thumbnails of that node, through this node: the access policy of *this* node decides first, the request goes to the node over the cluster link, and the answer is rewritten like any catch-up the link relays ([link.md](link.md)). Works for nodes viewers cannot reach and needs no `play_url`. |
| `redirect` | `302` to the `play_url` of a node that has the range: the canonical path `/dvr/{stream}/{file}` (the file name rendered again from what was parsed, so the Flussonic layout lands on it), the same query, with `_r=1` added. The target serves it. |
| `off` | Only what this node recorded itself; anything else is the `404` it always was. |

**Changed default (0.8.2).** Before 0.8.2 the default was `redirect`. A cluster that leaves `dvr_fallback` out now
proxies; set `"dvr_fallback": "redirect"` to keep the old behaviour. `GET /api/v1/config/changed-defaults` (System,
Defaults in the dashboard) lists the setting while it is left out. While it is left out (at the cluster and on the
node), a stream with `dvr.encryption` is still redirected, because the relay is clear; validation warns when no node
has a `play_url` for that. Nodes of different versions may briefly apply different defaults during an update; the
choice is made per request on the node the viewer asked, so this is harmless.

- **The lookup** reads the range tables of the [replication](#dvr-replication-between-nodes) and the node states from
  the cluster view: O(nodes), no I/O on the request path. A node qualifies when it is `up` or `draining` and one range
  of its table holds the whole requested time; nodes are tried `up` before `draining`, then the less loaded first.
  Because a published range end lags the truth by up to about 45 s, a range whose published end is that recent
  counts as still recording, so catch-up right up to the live edge (a timeshift of a few seconds, the newest
  segment) is found too; a range that ended earlier is never credited with the time since. Nodes whose published
  ranges hold the window as they are come before those that qualify only through that allowance. A request spanning two
  nodes' ranges, or reaching into a hole of every node, has no holder and is answered from this node alone.
- **A redirect is never repeated.** The target of a redirect comes only from `cluster.nodes[].play_url`, never
  from the request, and a request that already carries `_r=1` is not redirected again (the node it reached answers it
  itself, `404` when it lacks the range). Nodes with a holder but without a `play_url` are skipped for `redirect`
  (validation warns when no node has one). The token or query of the viewer travels with the redirect, so the nodes
  must agree on the access policy (shared configuration, [Shared configuration](#shared-configuration)).
- **`proxy` keeps the security properties of the link relay**: the local policy decides before anything
  is asked of another node; only the re-rendered file name, `Range` and `If-None-Match` go upstream, with the hop
  counter one up (a request that has taken four hops is refused); the `Content-Type` and `Cache-Control` of the
  answer are set locally with `nosniff`; playlists are rewritten and any line that is not a plain segment name ends
  the body; the limits per peer and per viewer stay. A growing playlist (`index-{from}-now`, `timeshift_rel`) keeps its
  node for as long as the client keeps asking, so segment names never jump between two archives. When the node asked
  first fails or answers `404` (its archive moved on since its table was read), the next holder is asked; with none left the viewer gets `502`/`404`. A stream with `dvr.encryption`
  is not relayed (the other node's segments are clear): with a written `proxy` validation warns; with the setting
  left out such a stream is redirected.
- **A node can be a pure delivery node.** A stream whose `dvr` section has `enabled: false` (and no `sync`) keeps no
  archive; with a cluster its catch-up is redirected or relayed to the recording nodes, its M3U playlist offers the
  catch-up attributes, and the programme lookups (`programme-{unix}.m3u8`, `GET /streams/{id}/dvr/programmes`) and
  `recording_status.json` count the ranges the fallback can actually serve as recorded: none with `off`, only
  nodes with a `play_url` with `redirect`, nothing for an encrypted stream with `proxy`.
- **Limits at the holder.** A viewer runs at most 8 archive requests at a time on a node. Another node of the
  cluster relays the catch-up of all its viewers, so it gets a separate ceiling of 64 concurrent requests at the
  holder (a configured link peer keeps 8). Clip exports and paced timeshift streams keep their own limits.
- **`play_url`** is a base URL: `http(s)://host[:port]` with an optional path prefix, and no query, fragment or
  user info (validated).
- **Link peers are never sent on.** The fallback applies to viewers only: a request that arrives over the link
  or cluster link from another node is answered from this node's archive (or by its own link relay) and never
  forwarded to a third node.
- **Outside a cluster** nothing changes: only the link relay of `dvr.sync.mode: "proxy"` exists.

### DVR policy per node

`cluster.nodes[].dvr` (the `dvr` of a neighbor in `nodes[]`) is a policy for one server, applied on top of the
streams' own `dvr` sections: stream configs are not rewritten per node. Like a node's `sync` it is
controller-managed: the controller writes it into every node's file, and it needs cluster protocol 1.2 on every
node (the controller refuses to introduce or change one while a node may run an older build).

```json
{ "id": "dvr-2", "url": "https://192.0.2.32:8443", "play_url": "https://dvr2.example.net",
  "roles": ["dvr", "deliver"],
  "dvr": { "record": { "tags": ["important"] }, "retention_h": 120,
           "storage_sync": false, "fallback": "proxy" } }
```

| Key | Default | Meaning |
| --- | --- | --- |
| `record` | all | Which channels this node records: `"all"`, `"none"` or `{ "ids", "categories", "tags" }` (a channel that matches any list). A channel it does not record keeps its catch-up on this node through the fallback, from the nodes that record it. |
| `retention_h` | none | A ceiling: the node keeps every archive at most this many hours (the lower of this and the stream's `dvr.retention_h`). |
| `storage_sync` | `true` | `false`: the node exchanges no archive data with other nodes, in either direction. It removes its own `repair` and `mirror` syncs (a `proxy` sync copies nothing and stays), gets no repair sync from the stage derivation, and the other nodes never choose it as a source. |
| `fallback` | `cluster.dvr_fallback` | `proxy`, `redirect` or `off` for a catch-up request this node cannot answer from its own archive. |

- **Applied per node.** Every node applies its own policy to its effective config: a channel it does not record
  runs with `dvr.enabled: false` here (only the recorder stops; the stream and its other outputs keep running), and
  the retention cap is applied to the ones it records. Without a policy the effective config is unchanged.
- **The scheduler honours it.** A DVR replica (`placement.dvr`) is never placed on a member whose policy does not
  record the stream; with no other member left the replica is pending, and the reason names the node
  (`dvr-2: its DVR policy does not record this stream`).
- **Validation warns** about a policy under which no node that could record a stream with `dvr` does, about
  `placement.dvr.replicas` larger than the members that record the stream, about a written `redirect` without any
  `play_url`, about a written `proxy` with an encrypted archive, and about an empty `record` selection.

## The balancer

A node with the `balancer` role answers every play path under `/lb/` (a node without the role leaves `/lb/` to its own
outputs; validation warns about an output path below `/lb/` on a balancer node) with a redirect to the delivery node chosen for
the viewer: `https://tv.example/lb/hls/ch1/index.m3u8?token=abc` is a `302` to
`<play_url of the node>/hls/ch1/index.m3u8?token=abc`. Only the entry request goes through the balancer (playlists
use relative URIs, so segments are fetched from the chosen node directly). The balancer does not authenticate: the
delivery node does, with the same token, so the nodes must agree on the access policy (see
[Shared configuration](#shared-configuration)). A `POST` (a WHEP offer) gets a `307`, which keeps the method and the
body, and only for WHEP (any other `POST` is a `405`; a `POST` is never served by the balancer node itself); every answer carries `Cache-Control: no-store`, `HEAD` is answered like `GET`, and any other method is a `405`.

```json
"cluster": {
  "balancer": {
    "max_load": 0.85,
    "zones": [ { "cidr": "10.1.0.0/16", "zone": "ams" }, { "cidr": "10.2.0.0/16", "zone": "fra" } ]
  }
}
```

| Setting | Default | Meaning |
| --- | --- | --- |
| `balancer.max_load` | `0.85` | A node whose scarcest resource (CPU, outgoing bandwidth or viewer sessions, as far as it has a capacity) is used above this share is only chosen when no other node has room. |
| `balancer.zones[]` | none | `{ "cidr", "zone" }`, at most 64: a client in `cidr` is sent to a node whose `zone` matches while one has room. The first matching entry wins. |

Both are read per request, so a change applies live. Validation warns when a delivery node has no `play_url` (a
redirect needs one), when no node has the `deliver` role, and when a zone names no node.

- **Which stream.** The path is read for every play path family with the default layouts: `/hls/{id}/...`,
  `/dash/{id}/...`, `/play/{id}`, `/radio/{id}`, `/dvr/{stream}/<file>` (and, with `settings.dvr.flussonic_urls`,
  `/{stream}/<file>`), the Xtream forms `/live/{user}/{pass}/{id}.ts|.m3u8`, `/live/{user}/{pass}/{id}/{file}`,
  `/{user}/{pass}/{id}` and `/timeshift/...`, `{base}/{id}/whep`, `/embed/{id}` and `/{id}/embed.html`. A path that is
  none of these (or whose id is not a stream id) is a `404`, never a redirect, so a request cannot make the balancer
  point anywhere but at a configured `play_url`. An Xtream request carries a number the balancer cannot map to a stream:
  it is balanced over every delivery node. Outputs with a custom `path` (`outputs[].path`) are recognised from the
  effective config of the balancer node, which is tried before the default layouts (an HLS output of `ch1` with path
  `/hls/sport` resolves to `ch1`). A path with a segment that is `.` or `..` after percent-decoding, a backslash or
  a hidden `/` (`%2e%2e`, `%5c`, `%2f`) is a `404`.
- **Candidates.** The nodes with the `deliver` role that are `up`, whose catalogue lists the stream (so a node that
  runs it, or derives it on demand, in a state other than `error`), that have a `play_url` (this node itself needs
  none: it serves the request, `/lb` removed) and are below `max_load`. If none is, the nodes that are `up` but
  over `max_load` serve (reason `overloaded`), and after them nodes that are `draining`. A node that is `down`,
  `suspect`, `unauthorized` or `incompatible` is never chosen. With no candidate at all this node serves the path
  itself when it can, and answers `503` with `Retry-After: 5` when it cannot.
  A node that is `up` but has sent no status yet is only used when no node with a status can serve.
- **Choice.** Among the candidates, an archive request (`/dvr/...` with a time in it) keeps the nodes whose DVR range
  table covers the time (the lookup of [Catch-up from the node that has the range](#catch-up-from-the-node-that-has-the-range)),
  then the nodes whose stream is `behind` or `ahead` of its alignment plan are left out of the choice while another
  node holds it ([alignment.md](alignment.md#the-balancer); they stay candidates), then the nodes of the client's zone
  are kept, and a weighted rendezvous hash picks one: each node scores
  `-ln(h) / weight` for a hash `h` of the client address, the stream and the node id, and the lowest score wins. The
  weight is the node's size times its headroom below `max_load`; the size is the declared or detected outgoing
  bandwidth of the node when every candidate has one, else the viewer session capacity when every one has it, else
  all nodes count the same. When bandwidth is a node's scarcest resource this is its free bandwidth below the mark:
  a 10 Gbit/s node sending 3.2 Gbit/s weighs `0.85 x 10000 - 3200 = 5300`, a 1 Gbit/s node sending 100 Mbit/s
  `0.85 x 1000 - 100 = 750`. The shares of the nodes follow their weights, and a viewer that asks again for the same
  stream lands on the same node while the weights stay about the same; a node that drops out only moves its own
  viewers. The client address is the TCP peer, or the forwarded address when the peer is in `http.trusted_proxies`.
- **Cost.** Everything reads the in-memory cluster view: O(nodes) per request, no I/O.
- **Observing.** `GET /api/v1/cluster/balancer` shows every node with its weight, share and status (`available`,
  `overloaded`, `draining`, or why it is left out: `not_deliver`, `unavailable`, `no_stream`, `no_play_url`), the counters
  per target node and reason, how many aligned streams of each node are `behind` or `ahead` (`unaligned_streams`) and the
  last 32 decisions (no client addresses and no paths). The counter
  `gammity_cluster_balancer_redirects_total{node,reason}` counts decisions (reasons `weighted`, `zone`, `dvr_range`,
  `unaligned`, `overloaded`, `draining`, `no_candidate`, `hook`; node `none` when nothing could serve).
- **A hook of your own.** With `cluster.balancer.redirect` the balancer asks a [`play.redirect`](hooks-play-redirect.md)
  hook before it answers, once per request (and per cached answer, see `cache_s` and `cache_key` of the endpoint). The hook
  names one of the candidates the balancer offers, or a base URL on a host its `allowed_hosts` lists, and the balancer
  redirects there, with the viewer's own query. The hook can only choose, never refuse a viewer: no opinion, a failure, a
  slow answer or an answer that breaks a rule gives the choice above, as if there were no hook. The decisions it steered
  have the reason `hook`, and `gammity_cluster_balancer_hook_decisions_total{outcome}` counts the outcomes `hook`,
  `cached` and `default`. The `redirect` block of `GET /api/v1/cluster/balancer` shows them; see
  [hooks-play-redirect.md](hooks-play-redirect.md#status).

## Maintenance

Putting a node in maintenance (the dashboard's **Maintenance** action, the drain flag in the API) moves everything
away from it calmly: its jobs as described under [Drain](#placement-and-the-scheduler), and on every other node the
streams whose input pulls from it. The feature page [maintenance.md](maintenance.md) describes it for operators; in
short:

- Every node checks its own streams once a second. An input whose link pulls from a node in maintenance (or, while it
  does not run, whose `from` names only nodes in maintenance or down) is *avoided* on the stream's failover
  controller.
- An avoided active input is left make-before-break: the next input in priority order that is not avoided starts, the
  switch waits until it has been healthy for 2 s and is cut at its keyframe (the same splice as a failover), then the
  old input stops. A candidate that fails is passed over for the next one.
- At most 2 streams per node move at a time; a move that finds no healthy input in 30 s frees its slot and is
  reported as `no_healthy_input` (it still moves as soon as an input turns healthy).
- Avoided inputs are no failover or return target while another input can serve; when nothing else can serve they
  are used anyway. A stream without another input, or with an input selected by hand, stays (`no_other_input`,
  `manual`). The [resolver](#streams-between-nodes-the-cluster-on-the-link) puts nodes in maintenance last, so a
  `gammity` input with several nodes pulls from another one when it starts again.
- After maintenance the marks are lifted for 2 streams per second; the usual `return_after` rules apply from then on.
- Status: each node reports `pulls_from` per node it pulls from (`on_node`, `movable`, `moving`, `moved`, `blocked`);
  `GET /api/v1/cluster/nodes` merges them into `maintenance` of every node (`active`, `streams`, `moved`, `moving`,
  `movable`, `blocked[] { node, stream, reason }`). A switch is a `stream.event` `input_switch` with cause
  `maintenance`; the stream's failover state lists the `avoided` inputs and the `maintenance_target`.

The logic is in `crates/gammity-api/src/cluster/maintenance.rs` (the coordinator, pure, with unit tests) and
`crates/gammity-core/src/stream/backup.rs` (the make-before-break switch); the stream task test
`maintenance_moves_to_the_next_input_without_a_gap_and_back_after_it` measures the gap of a real switch.

## Bandwidth per node

Every node has a maximum bandwidth in and out. By default it is **detected**: on Linux gammity reads the link speed
of the network interface the node serves on and reports it in its status (`detected { interfaces, mbps }`), where it is
the node's `capacity.mbps_in` and `capacity.mbps_out` unless `cluster.nodes[].capacity` declares them. Set
`capacity.mbps_out` (or `mbps_in`) only to override the detected value, for example when the uplink beyond the server
is slower than its network card; the field in the cluster settings shows the detected value as its placeholder
("Detected: 10 Gbit/s").

- **Which interface.** The host of the node's `play_url`, else of its `url`: an IPv4 address through the interface of
  the longest matching route (`/proc/net/route`), an IPv6 address through the interface that holds it
  (`/proc/net/if_inet6`), a host name or `0.0.0.0` through the interface of the default route.
- **Which speed.** `/sys/class/net/<if>/speed` of a physical interface or a bond (the sum of its active members). A
  VLAN or macvlan counts as the interface it runs on, a bridge as its fastest member. Loopback, tunnels, veth and an
  unknown speed (`-1`) give nothing, and nothing detected is no limit. It is read again every minute.

What counts against it:

- **The scheduler** counts the demand of the jobs (`bitrate_mbps` of a stream, else its measured bitrate) against
  `mbps_in` and `mbps_out` when it places a job; a node without room for a job is not chosen (`no_capacity`).
- **The balancer** weighs the delivery nodes by their free bandwidth below `balancer.max_load` (0.85 by default, so
  balancing aims below the maximum) when bandwidth is their scarcest resource, and skips a node above the mark while
  another has room ([The balancer](#the-balancer)).
- **Pulls between nodes**: a `gammity` input whose `from` names several nodes prefers the one with the most free
  outgoing bandwidth, after the overload mark and stickiness
  ([Ranking](#streams-between-nodes-the-cluster-on-the-link)).

The Nodes tab shows per node `Out 3.2 / 10 Gbit/s` with a bar (a detected capacity says so in its tooltip).

## Alignment

Servers of a cluster that carry the same channel receive it at different moments, so a viewer or a balancer that changes
server sees a jump or a repeat. `streams[].align` makes the servers you choose send the same picture at the same moment:
each holds the channel back by what it needs, between a minimum and a maximum you set, and the controller works out the
common target and hands every server its plan once a second. It needs nothing more than the cluster itself (one new
signed route between the nodes, no change to the heartbeat, the election or the shared configuration) and is described
on [its own page](alignment.md): the min/max model, what viewers see at a change, the states, memory and clocks.

## The hot-standby pair

Two servers can run as a hot-standby pair instead of a cluster with a controller: both run every stream warm (inputs,
descrambling, processing, DVR, HLS and the other outputs viewers pull), and the outputs that must not exist twice
send only on the **active** node. The other node is **passive**: those outputs are built, keep their sockets and
their state, and send nothing. There is no scheduler and no placement; a pair needs no third server.

```json
"cluster": {
  "id": "a",
  "secret": "${env:GAMMITY_CLUSTER_SECRET}",
  "nodes": [
    { "id": "a", "url": "https://10.0.0.11:8100", "roles": ["ingest", "deliver"] },
    { "id": "b", "url": "https://10.0.0.12:8100", "roles": ["ingest", "deliver"] }
  ],
  "standby": { "peer": "b", "priority": 200, "witness": ["tcp://10.0.0.1:53", "tcp://10.0.0.2:53", "http://10.0.0.3/"] }
}
```

The other node has the same section with `"id": "b"` and `"peer": "a"` (and usually a lower `priority`). Both need a
listener with the `cluster` role, like every cluster.

| Key | Default | Meaning |
|-----|---------|---------|
| `standby.peer` | | the other node (an id of `cluster.nodes`) |
| `standby.priority` | 100 | rank when both decide at once: higher wins, equal: the lower node id (0 to 1000) |
| `standby.preempt` | false | a node that comes back takes the role from a peer that ranks lower (handed over, never two actives) |
| `standby.preempt_delay_ms` | 30000 | with `preempt`: how long a returning node runs, with its gated streams on air, before it asks for the role (0 to 3600000) |
| `standby.dead_after_ms` | 1500 | the peer is down when its heartbeat has not been answered for this long (1000 to 60000) |
| `standby.witness` | none | targets a node must reach before it takes over from a peer it cannot hear: `tcp://host:port` (TCP connect) or an `http://`/`https://` URL (GET answered below 500); at most 8, a majority must answer |

Validation: exactly two nodes, `peer` is the other one, no node has the `controller` role, no stream or transcoder has
a `placement`, and nothing is shared through `cluster.sync` (a pair has no controller to share through: keep the two
configs in step yourself, for example by deploying the same file to both nodes). Without witnesses there is a warning.
Changing `cluster.standby` needs a restart.

### How a node decides

The two nodes exchange a heartbeat every 300 ms (`POST /cluster/v1/standby/heartbeat`, signed like every request
between nodes; each exchange informs both sides). The rules are a pure state machine
(`crates/gammity-api/src/cluster/standby_machine.rs`):

- **At start** a node is `init` and waits up to `dead_after_ms` for its peer. Peer active: passive. Peer passive:
  active. Both deciding: the higher `priority` becomes active, then the lower id. No answer in time: active, but only
  while a majority of the witnesses answers; without that majority the node stays passive (an isolated node never
  becomes active on a timeout alone). While the witnesses have not answered at all yet (the first probe is still
  running), the node is passive with the reason "waiting for the first answer of the witnesses", not "isolated";
  "isolated" means the witnesses were probed and did not answer.
- **Peer lost** (no heartbeat for `dead_after_ms`): a passive node becomes active while the witnesses answer. An
  active node that loses both its peer and the witnesses becomes passive: it is the isolated one. Without witnesses a
  node that cannot hear its peer is always active.
- **Two actives** (a partition healed): the one that ranks lower becomes passive at the first heartbeat.
- **A node that comes back** stays passive (`preempt: false`). With `preempt` and a higher rank it asks for the role
  once it has run for `preempt_delay_ms` and every enabled stream with an output that sends only on the active node
  is on air (a node that just booted does not take over with cold inputs); the active node hands over (becomes
  passive) and only then the returning node becomes active.
- **Settling**: a node that stops being active reports itself unsettled for 400 ms (the 250 ms after which its
  connection-based outputs end their sessions, plus a margin), and the other node takes the role only after that, in a
  preempt hand-over as in a manual switch. A destination that accepts one publisher (an RTMP stream key, an SRT
  listener) never sees two; the price is up to about 0.7 s without an active node during a hand-over.
- The witness check runs every 500 ms (400 ms timeout per target). A majority in the last round counts as up; no
  majority in the last two rounds counts as down; anything else (one failed round, not probed yet) is unknown and
  neither promotes nor demotes.

Choose witnesses on the path to the viewers and the sources: the gateway, the multicast router, a DNS server of the
segment. They decide which node is "on the network" when the two cannot hear each other. When both nodes can reach
the witnesses but not each other (a broken direct link with a working network around it), both become active until
the link heals; give the pair a direct path that fails only together with the network (the same switch), or
several paths. With `dead_after_ms` 1500 a failure is noticed within about 1.6 s.

### What is gated

An output sends only on the active node when its `standby` key says `active_only`, which is the default for the push
outputs: `udp` (and RTP), `modulator`, `srt` as caller, `rtmp` push, `http_push`, and `hls`/`dash` with `push`. Every
other output (`http_ts`, HLS and DASH served to viewers, `icecast`, `preview`, `srt` as listener) defaults to
`always` and runs on both, so viewers can use either node. `outputs[].standby` overrides the default per output:
`"always"` for a push that should go out from both nodes (two different destinations, a monitoring copy),
`"active_only"` for a pull output that should be fed on the active node only (on the passive node it gets no new
data). Multiplexes follow the same rule. Without `cluster.standby` the key has
no effect (validation warns).

The gate is the same send gate as the fence of placed streams: the output asks it at every flush, and in a
pair it costs one atomic load. A gated output keeps its socket and its state while passive; it starts sending within
one flush interval of the switch. Connection-based outputs (an SRT caller, an RTMP publish, an HTTP push, a
modulator card) end their session after 250 ms of a closed gate and connect again when it opens; the hand-over waits
for that (see Settling above), so the destination never has two publishers.

### Simulcrypt in a pair

The Simulcrypt channels of `cas[]` connect to the ECMG only on the active node (the ECMG link shows `standby` on the
passive one), so one ECMG channel never has two SCS sessions. The streams keep their ECM streams registered and get
them back as soon as the node is active. Scrambling is a stage of the stream, so on the passive node a scrambled
stream is scrambled with control words no ECM carries. Therefore, in a pair:

- **Never clear.** `cas[].fail: "open"` is not honoured (a node of a pair starts its streams while it is still
  deciding, before it could be active): a Simulcrypt stream is always fail-closed until ECMs arrive. The passive node
  never sends a clear copy of a scrambled stream on any output.
- **Pulls go to the active node.** HTTP-TS requests and gammity link pulls (`/link/v1/streams/{id}/ts`) for a
  Simulcrypt-scrambled stream or multiplex answer `503` with `standby_passive` and `Retry-After: 2` on the passive
  node, so players, balancers and downstream servers retry on the active node (behind the virtual address, or with
  a second URL). The same applies to the HLS, DASH and Icecast routes, which cannot carry a Simulcrypt stream anyway.
  Streams without `scramble` are served by both nodes.
- **The DVR** of the passive node keeps recording what it has: the scrambled stream without ECMs. Its catch-up is
  undecodable for the time the node was passive; after a switch the archive is valid from the first recorded ECM on.
  Serve catch-up of scrambled streams from the node that was active (or record clear on a third server).

See also [cas.md](cas.md#simulcrypt-in-a-hot-standby-pair).

### Switching by hand

`POST /api/v1/cluster/standby/switch` (admins; body optional: `{ "force": false }`) moves the active role to the
other node, on whichever node it is asked: the active node is demoted first and answers only once its gates are
closed and its session outputs have settled (400 ms), and only then the other node is promoted, so there are never
two senders. Asked on the passive node, the switch always asks the peer to step down first, whatever this node
believes the peer's role is (its copy may be a heartbeat old). A demoted node does not take the role back by rank,
also not with `preempt`. While the peer does not answer the switch is refused with `409 peer_down`; with
`"force": true` a passive node promotes itself anyway (for example one kept passive by its witnesses) and stays active
against down witnesses until the peer is heard again (`forced` in the status), while an active node with a lost peer
refuses to step down (`409 no_active`). The answer is the `GET /api/v1/cluster/standby` view of the node that was
asked.

### A virtual address with keepalived

gammity has no VRRP of its own: a virtual address is keepalived's job, and it follows gammity's decision.
`gammity cluster status --exit-code --url http://127.0.0.1:<port>` reads the loopback API (with `--url` it never
reads the config file) and exits 0 on the active node, 3 on the passive node, 4 while it decides (or without
`cluster.standby`) and 1 when gammity does not answer. `--token-file` reads the API token from a file, so the
keepalived config does not carry it: create a read-only token for it (`gammity token create --name keepalived --role
observer`) and keep it in `/etc/keepalived/gammity.token`, mode 0600, owned by keepalived's script user. `packaging/keepalived.conf.example` is a complete
configuration: both nodes have the same VRRP priority, a `vrrp_script` with this command adds a weight on the active
node only, and preemption moves the address within a second of a gammity switch. Its script line is run by the
integration tests against a real pair.

Use the virtual address for what is addressed from outside: the API and the dashboard, HTTP pull outputs behind one
name, and the **source address of multicast**. Receivers that join a source-specific multicast group (SSM, `(S,G)`)
accept packets only from the source address they joined, and a node sends from the primary address of its
interface unless told otherwise. Give the `udp` outputs of both nodes the virtual address as `source_address` (the
socket is bound to it) and set `net.ipv4.ip_nonlocal_bind = 1` (`net.ipv6.ip_nonlocal_bind = 1` for IPv6) on both
nodes, so the passive node can open its socket while keepalived has not moved the address to it yet (without it
the output fails with a hint to that setting). Leave `interface` out or name the interface that carries the virtual
address. A switch then does not change the source and receivers need not join again. With any-source multicast (`(*,G)`) the source address
does not matter.

### What viewers see at a switch

- **Multicast, SRT caller, RTMP and HTTP push, modulators**: the stream stops on the old node and continues from the
  new one after detection (up to `dead_after_ms` plus 100 ms on a failure, about one heartbeat on a manual switch).
  The two nodes run their streams independently, so the continuity counters, the PCR and the PTS jump once at the
  switch, as after a restart of the output; decoders resynchronise on the next keyframe (typically within one GOP).
  A connection-based destination sees the old session end and a new one start.
- **Aligned streams** ([alignment](alignment.md#the-hot-standby-pair), `align` on the stream on both nodes): the new
  node continues at the content position of the old one, so viewers neither see a stretch again nor miss one, even when
  the two nodes receive the channel seconds apart. Only the packets pause for the hand-over. Measured by the
  integration test `a_standby_pair_hands_over_the_decider_and_the_output_continues_in_step` (two processes on one
  macOS machine, the nodes receiving the same content 3 s apart, a manual switch and one back, `tolerance_ms` 100):
  the content position of the new node's output was 0.6 ms and 1.6 ms off the old node's (median over the
  keyframes; the first keyframe after the switch 1.1 ms and 2.5 ms), with 412 ms and 403 ms without datagrams at the
  receiver (the settle time of a manual switch). Without alignment the new node would have been 3 s off. The
  continuity counters, PCR and PTS still jump once as described above; separate machines and a failure (instead of a
  switch by hand) were not measured.
- **Simulcrypt**: the new active node connects to the ECMG and asks for ECMs; until the first ECM of the new crypto
  period arrives the stream is scrambled with control words the receivers cannot know yet (a short black picture on
  CAS receivers, usually below one crypto period). Keep the crypto period short (`cas[].ecmg.cp_s`) where switches
  must be quick.
- **HLS, DASH, HTTP-TS and the other pull outputs** run on both nodes and are not interrupted; behind the virtual
  address an HTTP client reconnects to the new node, and a player continues from the playlist of that node (segment
  numbers of the two nodes are independent, so a player may skip or repeat a segment).
- **The DVR** records on both nodes; each keeps its own archive (for Simulcrypt streams see above).

### Status, events and metrics

- `GET /api/v1/cluster/standby` (and `standby` in `GET /api/v1/cluster`): this node's `role` (`init`, `active`,
  `passive`), `since_ms`, the `reason`, `priority`, `preempt`, `dead_after_ms`, `yielded` (demoted by hand), `forced`,
  the `peer` (`id`, `up`, its last `role` and `priority`, `heard_ms_ago`, and `error` when its heartbeat fails, for
  example "the peer answers but is not in standby mode"), the `witnesses` with whether each answered,
  the judged `witness` state (`up`, `down`, `unknown`, `unconfigured`) and the number of role changes.
- Alert events `standby_active` and `standby_passive` (`input`: this node, `from`: the role before, `reason`).
- Metrics: `gammity_cluster_standby_active` (1 while active), `gammity_cluster_standby_state` (label `state`:
  `init`, `active`, `passive`), `gammity_cluster_standby_peer_up` and `gammity_cluster_standby_transitions_total`.
- Every change is logged at `warn` with its reason.

## The dashboard

The cluster views are tabs of the **Nodes** page (`#/nodes`, with the tabs below when the config has a `cluster`; the
older addresses `#/cluster/<tab>` open the same tab). The page shows the whole cluster from the node the browser
talks to. It reads
one WebSocket topic, `cluster` (`cluster.snapshot` after subscribing, then `cluster.update` once per second while
something changed; latest wins, a dropped message is replaced by the next), whose message holds the answers of
`GET /cluster`, `/cluster/jobs`, `/cluster/dvr` and `/cluster/balancer`. No browser-to-peer call is made and no node
asks another for the page: what a node shows is the view it has (so a node that is cut off shows the others as down,
and an observer sees exactly the same, read only). The tabs, with a cluster configured:

- **Nodes**: the list of every other server, with the cluster's neighbors in it ([nodes.md](nodes.md)): state (with the words, not only a lamp), roles, groups, zone, gammity version, load bars for CPU,
  outgoing bandwidth (`Out 3.2 / 10 Gbit/s`) and viewer sessions (against the declared or detected capacity; without
  a capacity only the number), GPUs with
  their sessions and memory and a mark when one is degraded, clock skew (red above 5 s), the shared-config state
  (`In sync`, `Catching up`, `Out of sync`) and a badge for the controller with its term. Warnings (clock skew,
  a node that refused the newest shared config, a node that does not answer) are listed above the table. Operators
  can put a node in **Maintenance** (the confirmation says how many streams of other nodes will switch input and how
  many cannot) and end it; a node in maintenance has a badge, its progress ("Moved 8 of 12 streams") and the streams
  that cannot move with why ([maintenance.md](maintenance.md)). Another node's dashboard opens from its `api_url`. When
  `cluster.standby` is set the **standby pair** panel sits above the table: the role of both nodes and why, the peer's
  state and last heartbeat, the witnesses, the `forced` flag, and the switch. The switch asks first; it hands the
  active role over (the active node steps down first). **Force** is only offered on a passive node whose peer does
  not answer, with the warning that two active nodes would both send, and asks again.
- **Topology**: the groups as columns in stage order (ingest, transcode, record, origin, deliver, then the rest) with
  their nodes, and every placed stream as flows: ingest to transcode, record and deliver, each line with the measured
  bitrate of its source job and a state (a colour and a dash pattern, so colour is not the only signal: on air,
  moving or suspect, failed or node down, waiting). Flows between the same two nodes are bundled into one line with a
  count; with more than 200 flows, or zoomed out below 60 %, the lines are summed per group pair (choose "Every flow"
  to override). Filter by stream, group or node; select a line (or read the flow table below the picture) and open
  the stream on the node that runs it. The layout (`ui/src/lib/topology.ts`) is deterministic and has no graph
  library; the unit tests run it with 64 nodes and 500 flows.
- **Jobs**: every placed job (ingest, transcode, record) with its group, node, state and, when it waits, why (no
  group, no candidates, no capacity, stopping, fencing); the share of each node; **Move** (to a chosen node or the
  best one), **Maintenance** (the drain) and **Rebalance** each show a preview first (`?preview=1` for a move and a rebalance; a drain
  is previewed as the jobs the node holds) and change nothing until you apply it. Only the controller moves jobs;
  on another node the page says which node is the controller. "Recent moves" are the moves the page saw while it was
  open, plus the ones made from it: the server keeps no history.
- **Archives**: per stream and node the role (records, copies, repairs), the provider, the lag and bytes behind of a
  copy, the holes of a repair, and the time held.
- **Balancer**: per node the status, load, weight and share of the viewers, the redirect counters per reason and the
  last decisions (see [The balancer](#the-balancer)).
- **Alignment**: every channel that is aligned across servers, with the number of servers that are aligned, the target,
  the spread and the clock bound of every server; see [Cluster alignment](alignment.md#in-the-dashboard).
- **Shared configuration**: what the cluster shares, as the defaults per component, and what each node takes of it
  (the per-node choices are on the page of the node, see [nodes.md](nodes.md#sharing-and-inheritance));
  **Settings**: the `cluster` section (groups, scheduler, balancer, standby, the catch-up fallback, the rest
  under Advanced) as the usual schema-driven form with a review before saving. The same keys are also in Settings,
  Link & cluster. The link (peers, upstreams, mirror rules) is no tab of its own: its servers are nodes on the list
  ([the link](link.md)).

Placement is edited where the thing lives. On a stream (Overview, when a cluster is configured) and in a transcoder's
settings the **Placement** form has group pickers (only groups that share the role the stage needs) with a capacity
hint (nodes up, free cores and outgoing bandwidth, GPUs), and priority, zone, the expected bitrate (a stream) or CPU
cores (a transcoder). Settings left at their default are not written, so the review shows a small diff.

## API, metrics and the command line

- `GET /api/v1/ws`, topic `cluster`: `cluster.snapshot` and `cluster.update` (`overview`, `jobs`, `dvr` and
  `balancer`, each as its REST endpoint answers; `enabled: false` everywhere without a `cluster` section).

- `GET /api/v1/cluster`: whether this node is in a cluster, its id, the protocol, the number of nodes per state, the
  groups, the nodes and the controller.
- `GET /api/v1/cluster/controller`: the election as this node sees it: the controller (`id`, `self`), the highest
  controller `term` seen, this node's `role` (`controller`, `candidate`, `follower`, `observer` for a node without
  the `controller` role, `disabled`), how long the controller's lease still runs (`lease_remaining_ms`, and
  `lease_expires_ms` on this node's clock), since when this node is controller, the candidates and the majority, and
  the content of its term file (`voted_term`, `voted_for`). A node without the `controller` role learns the
  controller from the status documents of the others. Every status document carries the node's view as well
  (`controller.id`, `controller.term`, `controller.lease_remaining_ms`).
- `GET /api/v1/cluster/nodes` and `GET /api/v1/cluster/nodes/{id}`: every node with its configured roles, groups and
  zone, its state and since when, the time since its last answer, round trip, clock skew, the last error, the number
  of streams in its catalogue, its last status document (with `detected`, the detected link speed, and `pulls_from`)
  and `maintenance` (see [Maintenance](#maintenance)).
- Metrics (label `node`): `gammity_cluster_node_up` (1 when up or draining), `gammity_cluster_rtt_seconds` and
  `gammity_cluster_clock_skew_seconds`; `gammity_cluster_controller` (per candidate: 1 for the controller this node
  knows, 0 for the others) and `gammity_cluster_term` (the highest controller term seen).
- The alert event `cluster_controller_changed` (`input`: the new controller, absent when there is none; `from`: the
  previous one) when another node becomes controller, or when there has been no controller for a whole lease.
- Shared config: `GET /api/v1/cluster/shared` (see [Shared configuration](#shared-configuration)); every status
  document carries `shared` (`enabled`, `committed` on the controller, `applied`, `out_of_sync`, `problems`,
  `refused`); metrics `gammity_cluster_config_out_of_sync`, `gammity_cluster_shared_term` and
  `gammity_cluster_shared_seq` (the revision applied last); the alert event `cluster_config_out_of_sync` (`input`:
  the refused revision, `from`: the controller, `reason`: the problems).
- Placement (see [Placement and the scheduler](#placement-and-the-scheduler)): `GET /api/v1/cluster/jobs` (every
  job with its kind, group, priority, why it is exclusive, `state` `assigned`, `moving` or `pending`, its node,
  generation, the old node of a handover, what the node reports, and why it waits; per node its jobs, draining and the
  share of its scarcest resource; `cause` says why a job got its node and `encoding` where a GPU ladder encodes; the
  move causes `gpu_degraded` and `gpu_upgrade` show in the events), `POST /api/v1/cluster/nodes/{id}/drain` and `/undrain`,
  `POST /api/v1/cluster/rebalance?preview=1`, `POST /api/v1/cluster/jobs/{id}/move`; every status document carries
  `draining`, `jobs` and `assignments`, the controller's also `controller_table`; metrics (on the controller only)
  `gammity_cluster_jobs` (label `state`: `assigned`, `moving`, `no_group`, `no_candidates`, `no_capacity`,
  `stopping`, `fencing`) and `gammity_cluster_job_moves_total` (moves this node decided as controller); the alert events `cluster_job_unplaced`, `cluster_job_moved` and `cluster_node_down`.
- Stage derivation: `GET /api/v1/cluster/streams/{id}` (see [Stage derivation](#stage-derivation)); job reports carry
  `failed` with a `reason`.
- DVR replication (see [DVR replication between nodes](#dvr-replication-between-nodes)): `GET /api/v1/cluster/dvr`
  (per stream and node: `mode`, `sync_state`, `provider`, `lag_s`, `holes`, `bytes_behind`, `seconds`, `ranges`);
  `dvr_gen` and `dvr_lag_ms` in every status document.
- Balancer (see [The balancer](#the-balancer)): `GET /api/v1/cluster/balancer` and the counter
  `gammity_cluster_balancer_redirects_total` (labels `node`, `reason`).
- Alignment (see [Cluster alignment](alignment.md)): `GET /api/v1/cluster/align`, `GET /api/v1/streams/{id}/align`,
  the `align` block of the stream status, `POST .../align/retarget`, the WebSocket topic `align`, the `gammity_stream_align_*`
  metrics and the alert events `align_lost`, `align_restored` and `align_retarget`.
- `gammity cluster status [-c CONFIG | --url URL] [--token TOKEN] [--json]` prints the nodes as the running gammity
  sees them, from its API (the first api listener of the config, or `--url`, default `http://127.0.0.1:8000`; an API
  token from `--token` or `GAMMITY_TOKEN` when users are configured). Exit code 0 when every node is up, 2 when not,
  1 when the API could not be asked.
- The hot-standby pair (see [The hot-standby pair](#the-hot-standby-pair)): `GET /api/v1/cluster/standby` (also
  `standby` in `GET /api/v1/cluster`), `POST /api/v1/cluster/standby/switch`; metrics
  `gammity_cluster_standby_active`, `gammity_cluster_standby_state`, `gammity_cluster_standby_peer_up` and
  `gammity_cluster_standby_transitions_total`; the alert events `standby_active` and `standby_passive`.
- `gammity cluster status [-c CONFIG | --url URL] [--token TOKEN | --token-file PATH] [--json] [--exit-code]` prints
  the nodes as the running gammity sees them, from its API (the first api listener of the config, or `--url`, default
  `http://127.0.0.1:8000`; an API token from `--token`, `--token-file` (first line) or `GAMMITY_TOKEN` when users are
  configured). Exit code 0 when every node is up, 2 when not, 1 when the API could not be asked. With `--exit-code` the
  exit code is the hot-standby role instead: 0 active, 3 passive, 4 undecided (or no `cluster.standby`), 1 when the
  API could not be asked (for keepalived, see [A virtual address with keepalived](#a-virtual-address-with-keepalived)).

## Testing

The multi-node tests (`crates/gammity/tests/cluster.rs`) start several `gammity run` processes on loopback with
generated configs, data directories and ports, and cut the network between them with a test-only fault hook: when
the environment variable `GAMMITY_CLUSTER_FAULTS` names a file, the cluster client drops its requests to the node ids
listed in that file, and `GAMMITY_TEST_CLOCK_OFFSET_MS` shifts the node's wall clock (for the clock skew tests). The
hooks exist only in builds with the cargo feature `test-faults` of `gammity-api`, which only the integration tests
enable; a release build ignores both variables. The environment variable `GAMMITY_TRANSCODE_BACKEND=fake:<json>`
(like `GAMMITY_DVB_BACKEND`, not part of the config or the API) gives a node fake transcoding: capabilities without
ffmpeg (`{"gpus": 2, "memory_mb": 11264}` adds NVIDIA GPUs whose NVENC tests pass) and workers that echo their source to
every rendition.

The election has two more layers of tests. The state machine is pure (messages and timer ticks in, messages and
"persist this" out), and a deterministic simulation (`crates/gammity-api/src/cluster/election_sim.rs`) runs thousands
of seeded schedules with message loss, delay, duplication, crashes and restarts, partitions, misleading hints and
clocks whose rates differ by up to 1 %, checking that two nodes are never controller at the same real time and that a
connected majority elects within three leases. `crates/gammity/tests/cluster_election.rs` does the same with real
processes: election, killing the controller, a minority partition and its heal, flapping partitions, skewed clocks,
stale terms and the single candidate.

The scheduler is tested as a pure function: unit tests per rule, property tests over random clusters (capacity,
constraints, anti-affinity, stickiness, totality, determinism whatever the input order, adoption equal to the
previous table, rebalancing never makes the hottest node hotter) and a performance test (5,000 jobs over 64 nodes).
`placement_sim.rs` runs seeded schedules of a whole cluster with the real scheduler and the nodes' fence rule
(`GAMMITY_PLACEMENT_SIM_SCHEDULES`; 300 in the quick tier, 3,000 in the slow set) and asserts that no exclusive job is ever produced by two nodes and
that every job runs again after the network heals. Stage derivation is tested as a pure function for every stage
combination (with a property test over random tables), the gates and the running-set report as units, the UDP output
with a gate that closes and lapses on the wire, and with four real processes in
`crates/gammity/tests/cluster_stage.rs` (two ingest and two deliver nodes): a placed stream plays on both deliver
nodes, a drain moves its ingest with at most one discontinuity and no reconnect, a killed ingest node's shared job
plays again within `dead_after_ms` + 5 s, the controller going down stops no viewer, and a UDP receiver never hears the
exclusive push from two nodes at once (their datagrams never interleave). `crates/gammity/tests/cluster_placement.rs` places jobs with real
processes: every node gets the same table, a job of a killed node moves (the exclusive one after the fence), a drain
asked on another node empties the drained node, moves are refused off the controller, and a new controller adopts the
table without moving a job.

Transcode ladders are tested in the scheduler with fake node reports (`scheduler_ladder_tests.rs`, and
`ladder.rs` for the fit of one ladder on one node): GPU sessions are never exceeded across nodes, a missing encoder or
filter is a constraint, the CPU is chosen only when no node has a GPU with room, what a running ladder holds replaces
the estimate, a degraded GPU moves a ladder once and not again within the hold, a ladder on the CPU moves to a GPU node
only after the room lasted, once per hold, never when moved by hand, opted out or exclusive. `crates/gammity/tests/cluster_transcode.rs`
runs four real processes with the fake transcoding backend: the ladder goes to the node with the GPU, the report shows
the GPU and its sessions, the ABR master of a deliver node plays; when the GPU node is killed the ladder starts on the
other node (in software) and the master keeps advancing. When the GPU node comes back the ladder moves back to its GPU after
`gpu_upgrade_after_s` (`cause: gpu_upgrade`) and the master keeps both variants.

`crates/gammity/tests/cluster_dvr.rs` covers DVR replication with three processes (slow set): a mirror node keeps
byte-identical sealed extents of the recording node's archive, a third node shows both archives with the mirror's
provider and lag, and with the recording node killed the mirror serves catch-up alone; two recorders that name the DVR
group in `sync.from` repair each other, serve the outage of one from the other, and converge without a hole after the
restart (the outage lasts 45 s; `GAMMITY_TEST_REPAIR_DOWN_S` sets it, default 45, `120` for the two minutes of the
original acceptance run). The provider choice is tested as a pure function (`cluster/dvr_ranges.rs`).

`crates/gammity/tests/cluster_dvr_catchup.rs` covers the catch-up fallback with three processes (slow set): two
recording nodes and a delivery node without an archive. The delivery node redirects to a node that has the range
(same path and query, marked) and answers `404` for a marked request, `off` is a `404`, and `proxy` plays the
playlist, segments and a clip through the cluster link, the programme of its guide, the programme redirect and the
catch-up attributes of its M3U playlist; with one holder killed the other one serves it, and with both gone it is a
`404`. The lookup and the loop guard are unit tests (`cluster/dvr_ranges.rs`, `cluster/mod.rs`, `play_dvr.rs`).

The hot-standby pair is tested at three levels. Its state machine is pure: unit tests cover every transition (each
role against each peer role, witness state and rank) and the rules for preempt, manual switches and two actives, and
`crates/gammity-api/src/cluster/standby_sim.rs` runs 400 seeded schedules of random partitions of the two nodes and a
witness with crashes and restarts, checking that two actives that reach each other never last longer than one
heartbeat round and that a stable network converges (one active when the two are connected, an isolated node
passive, a node that reaches the witness without its peer active). The UDP output is tested on the active gate (no
datagram while passive, the first one within 100 ms of the switch, continuity counters without a break after it),
the ECMG client on it (no connection while passive, its streams open again when active), and
`crates/gammity/tests/cluster_standby.rs` runs a real pair with a UDP receiver and a witness: both started together
elect by priority and only the active sends, killing the active node moves the packets within `dead_after_ms` plus
500 ms, a manual switch never has two senders and is refused while the peer is down, and the `vrrp_script` command of
`packaging/keepalived.conf.example` answers 0 and 3. Running keepalived itself in a pair of network namespaces is a
manual check on Linux.
