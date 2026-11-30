# Clustering

Several gammity servers can form a cluster: they know each other from their config, authenticate every request
between them, and keep a live view of each other's state, load and capacity. This page describes that foundation:
membership, the node-to-node transport, the heartbeat and what the API shows. Controller election, shared
configuration, placement of streams, internal stream transport, DVR replication, the balancer and the hot-standby
pair build on it and are documented as they arrive.

Without a `cluster` section gammity is a single server and none of this runs.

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
| `secret` | required | The shared cluster secret, at least 16 bytes (use 32 or more random characters). Use `${env:NAME}`; the length is checked again after the variable is resolved, and gammity refuses to start with a shorter value. Needs a restart to change. |
| `previous_secret` | none | The secret before a rotation: requests signed with it are still accepted (step 2 of a rotation, see below). Needs a restart. |
| `next_secret` | none | The secret of a coming rotation: requests signed with it are already accepted while this node still signs with `secret` (step 1). Needs a restart. |
| `tls` | none | `{ "ca", "cert", "key" }`: mutual TLS for the cluster links (see below). Needs a restart. |
| `allow_plaintext` | `false` | Allow `http://` node URLs without `tls`. Only for a private network. |
| `dead_after_ms` | `4000` | A node that has not answered for this long is `down`. |
| `lease_ms` | `3000` | Length of a controller lease (used by the controller election). |
| `nodes[]` | required | Every node, this one included, at most 64. |
| `groups[]` | none | Named sets of nodes that share work for some roles. |

A node (`nodes[]`):

| Key | Meaning |
| --- | --- |
| `id` | Unique node id (`a-z`, `0-9`, `_`, `-`). |
| `url` | Base URL of the node's cluster listener, `http(s)://host:port`, no path. |
| `play_url` | Base URL viewers use to reach the node (for redirects of the balancer and of catch-up). |
| `roles` | What the node may do: `controller`, `ingest`, `transcode`, `dvr`, `origin`, `deliver`, `balancer`. |
| `zone` | A location label (site, data centre). |
| `capacity` | Declared limits: `cpu` (cores), `mbps_in`, `mbps_out`, `sessions`, `dvr_gb`. What is not declared is probed (CPU cores, tuners) or unlimited. |

A group (`groups[]`) has an `id`, its member `nodes` and the `roles` it shares; every member must hold each of
those roles. A node may be in several groups.

Validation also requires 1, 3 or 5 nodes with the `controller` role (2 or 4 cannot keep a majority after a
partition; none is a warning, since placement and shared configuration need a controller), at least one listener
with the `cluster` role, and either `https://` node URLs, `tls`, or an explicit `allow_plaintext: true`.

Changes of `nodes`, `groups`, `allow_plaintext`, `dead_after_ms` and `lease_ms` apply live; nothing restarts. The
node's `id`, the secrets (`secret`, `previous_secret`, `next_secret`), `tls`, and adding or removing the section take
effect after a restart (gammity logs a warning until then).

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

**Domain separation.** The same transport serves the gammity link (`/link/v1/`, AD-72) with the label
`gammity/link/v1` in place of `gammity/cluster/v1`: in the key derivation and as the first line of every canonical
string. A link signature is therefore never valid on `/cluster/v1/` and a cluster signature never on `/link/v1/`,
even when both are made from the same secret bytes, and each protocol has its own nonce cache. On the link the sender
is a peer id of `link.peers` and the receiving id (the audience) is the publisher's link id; see [link.md](link.md).

**Limits.** A cluster listener checks the signing headers, the time window and the sender before it reads a byte of
the body; cluster routes are reads and accept no body at all (a non-GET peer route accepts at most 64 KiB, read before
the signature can be checked). One gammity handles at most 64 peer requests at once (more get `503 busy`, unsigned),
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

### Rotating the secret

A rotation has three steps. Do each step on every node (one restart at a time) before starting the next; at every
moment of it, every pair of nodes keeps talking, in both directions.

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

Use a CA of its own for the cluster. The gammity link (AD-72) will verify its peers' certificates against a separate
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

The catalogue (per stream: stage, name, category, packages, state, on air, bitrate, has DVR, the generation of its link descriptor) and the DVR range table
are fetched separately, and only when their generation changed; at most four of each per half second, so the work
of a heartbeat is bounded whatever the size of the catalogues. The catalogue generation moves when streams appear or
disappear, get another name, category or packages, or go on or off air; bitrate changes do not move it.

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

## API, metrics and the command line

- `GET /api/v1/cluster`: whether this node is in a cluster, its id, the protocol, the number of nodes per state, the
  groups and the nodes.
- `GET /api/v1/cluster/nodes` and `GET /api/v1/cluster/nodes/{id}`: every node with its configured roles, groups and
  zone, its state and since when, the time since its last answer, round trip, clock skew, the last error, the number
  of streams in its catalogue and its last status document.
- Metrics (label `node`): `gammity_cluster_node_up` (1 when up or draining), `gammity_cluster_rtt_seconds` and
  `gammity_cluster_clock_skew_seconds`.
- `gammity cluster status [-c CONFIG | --url URL] [--token TOKEN] [--json]` prints the nodes as the running gammity
  sees them, from its API (the first api listener of the config, or `--url`, default `http://127.0.0.1:8000`; an API
  token from `--token` or `GAMMITY_TOKEN` when users are configured). Exit code 0 when every node is up, 2 when not,
  1 when the API could not be asked.

## Testing

The multi-node tests (`crates/gammity/tests/cluster.rs`) start several `gammity run` processes on loopback with
generated configs, data directories and ports, and cut the network between them with a test-only fault hook: when
the environment variable `GAMMITY_CLUSTER_FAULTS` names a file, the cluster client drops its requests to the node ids
listed in that file. The hook exists only in builds with the cargo feature `test-faults` of `gammity-api`, which only
the integration tests enable; a release build ignores the variable.
