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
| `secret` | required | The shared cluster secret, at least 16 characters (use 32 or more random ones). Use `${env:NAME}`. Needs a restart to change. |
| `previous_secret` | none | The secret before a rotation; requests signed with it are still accepted. Needs a restart. |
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
node's `id`, the secrets, `tls`, and adding or removing the section take effect after a restart (gammity logs a
warning until then).

## Node-to-node traffic

Nodes talk HTTP on listeners with the role `cluster`, under `/cluster/v1/`. Give that role its own listener and bind
it to an internal interface: the cluster routes bypass play policies by design (a peer can read raw streams, archives
and the shared configuration). The `cluster` role is never part of the default roles of a listener, and a listener
with only the cluster role serves no API, dashboard or play paths.

Every request carries:

- `X-Gammity-Node`: the sending node,
- `X-Gammity-Timestamp`: its clock in Unix milliseconds,
- `X-Gammity-Nonce`: 16 random bytes,
- `X-Gammity-Signature`: `HMAC-SHA256` over the method, path and query, the SHA-256 of the body, the timestamp, the
  nonce and the node id.

The signing key is derived from `cluster.secret` with HKDF-SHA256; a second derived key seals payloads that hold
secrets with ChaCha20-Poly1305, so they stay confidential on a plaintext link. The secret itself never goes over the
wire. A receiver refuses a request whose node is not in `nodes`, whose timestamp is more than 30 s off its own
clock, whose signature does not verify (compared in constant time), or whose nonce it has seen before. Answers are
signed the same way and bound to the request's nonce, so a process without the secret cannot pose as a node and a
recorded answer cannot be replayed.

Cluster routes accept nothing but these signatures: no session cookie, no API token, no anonymous localhost
administrator. API routes never look at cluster signatures.

**Whoever holds the secret has full access to the cluster.** Treat it like a root credential: keep it in the
environment or a secrets store (`${env:NAME}`), never in a repository. It never appears in logs, in the API (`GET
/config` shows `***`) or in the audit log.

### Rotating the secret

1. On every node, set `previous_secret` to the current secret and `secret` to the new one, and restart the nodes
   one by one. Nodes on the new secret accept requests from nodes still on the old one (and the other way round,
   once those have `previous_secret` set as well).
2. When every node runs with the new secret, remove `previous_secret` and restart them again, one by one.

### Mutual TLS

With `cluster.tls { "ca", "cert", "key" }` the cluster listeners present `cert` and require a client certificate that
chains to `ca`, and the cluster client presents the same certificate and accepts only peers whose certificate chains
to `ca`. Node URLs must then be `https://`, and the cluster listener must have only the `cluster` role and no `tls`
of its own. The node certificates need both server and client use, and a subject alternative name that matches the
host in the node's `url` (an IP address when the URL uses one). The certificate and key are reloaded when their files
change, like the certificates of other listeners.

Without `tls`, `https://` node URLs use the listener's own `tls` and the client checks the peer certificate against
the system's trust store. Plain `http://` needs `allow_plaintext: true`: requests stay signed, but anyone on the
network can read them. Use it only on a private network.

## Membership and the heartbeat

Every node polls `GET /cluster/v1/status` of every other node once a second (900 ms timeout). The status document is
small: node id, version and protocol, uptime, roles and groups, zone, the controller term and who the node believes
is controller, load (CPU, bitrate in and out, sessions, streams), capacity and usage per resource (CPU cores, Mbit/s
in and out, sessions, archive space, tuners from `adapters[]`, GPUs where the GPU manager runs), the jobs it runs,
its config revision, and the generations of its stream catalogue and DVR range table.

The catalogue (per stream: stage, name, category, packages, state, on air, bitrate, has DVR) and the DVR range table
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
listed in that file. gammity logs a warning when the variable is set; never set it in production.
