# Nodes

A node is another gammity server, and what it is to this one. **Nodes** in the dashboard is the one place to add a
server, to say what it is, to choose what is shared with it and to see what flows. In the config it is one list,
`nodes[]`, with a `relation` per entry. The [gammity link](link.md) and the [cluster](cluster.md) are the machinery
underneath: this page is the way in, those pages explain how the machinery works.

<!-- screenshot: nodes-list -->

## The four relations

| Relation | What the other server is to this one | Credential | Written as |
| --- | --- | --- | --- |
| `upstream` | **We take from it.** It offers channels, this server pulls them. It gets nothing from us. | The link key this server holds for it | The fields of a link upstream, plus `take` and `mirror` |
| `downstream` | **It takes from us.** It pulls channels from this server, within the grant you give it. Read only. | Its own link key at this server | The fields of a link peer |
| `neighbor` | **Same cluster.** It shares work and, as far as you choose, configuration. This server is a neighbor of itself too, so one list can be deployed to every member. | The cluster secret | The fields of a cluster node, plus `sync`, `dvr` and `transcoding` |
| `managed` | **Only opened from here.** Its dashboard is in the server switcher; nothing else is shared. | An API token of that server | `id`, `name`, `url`, `token` |

```json
{
  "version": 1,
  "nodes": [
    { "id": "origin-ams", "relation": "upstream",
      "url": "https://origin-ams.example.net:8443", "peer": "edge-1",
      "key": "${env:GAMMITY_LINK_KEY_ORIGIN_AMS}" },

    { "id": "partner-1", "relation": "downstream",
      "key": "${env:GAMMITY_LINK_KEY_PARTNER_1}",
      "streams": { "tags": ["partner"] }, "share": ["ts", "meta", "epg"] },

    { "id": "headend-b", "relation": "managed", "name": "Headend B",
      "url": "https://headend-b.example.net:8000", "token": "${env:GAMMITY_TOKEN_HEADEND_B}" }
  ]
}
```

Rules that follow from the table:

- **A relation grants what it says and nothing else.** A `downstream` only ever becomes a link peer: it can read what
  you grant and can never reach the cluster, another server's credential or the API. An `upstream` creates no peer, so
  the other server gets nothing from you unless a separate `downstream` entry exists. A `managed` server is given
  nothing. A `neighbor` is the only relation that makes a cluster member and needs a `cluster` section.
- **The relation is fixed.** To change what a server is to this one, remove the entry and add it again.
- **Ids are unique per direction**, as they always were: among upstreams, neighbors and groups (what a `gammity`
  input's `from` can name), and among downstreams and neighbors (who may sign to this server). An `upstream` and a
  `downstream` may share an id. That is the mutual link without a cluster (the `repair` pair of
  [link.md](link.md#repair-fill-the-holes-of-a-recorded-archive)), and the dashboard shows it as one row with both
  directions.
- **Everything else keeps working.** Nodes are resolved into the lists the link and the cluster have always read (link
  upstreams, peers and mirror rules, cluster nodes, dashboard servers) when the config loads, so guards, election,
  scheduler, balancer, [maintenance](maintenance.md), transport rules and join codes are untouched. Problems are
  reported at the path you wrote (`nodes[2].key`).

## The Nodes page

The rail item **Nodes** lists every server, whatever it is to this one: an icon and a badge per relation (two badges
for a mutual link), its state in words with the reason (`Connected`, `Key refused`, `Pulling 12 channels`, `In sync`,
`Maintenance: moved 8 of 12 streams`), its address and a muted line of live facts (bit rate, version, load, uptime).
This server is the first row of the neighbors. A row has **Open dashboard** (when the node can be opened, see
[Dashboard access](#dashboard-access)), **Maintenance** (neighbors, see [maintenance.md](maintenance.md)) and a menu:
**Rotate key**, **Turn off**, **Remove**. Chips filter by relation. Warnings (clock that differs, out of sync,
unreachable) are listed above the list.

With a cluster the page has more tabs next to **Nodes**: **Topology**, **Jobs**, **Archives**, **Balancer**, **Shared
configuration** and **Settings**; they are the cluster views of [cluster.md](cluster.md#the-dashboard). A server with no
nodes shows an empty state with one button, **Add node**.

The older addresses still work: `#/cluster`, `#/cluster/link`, `#/cluster/nodes` and `#/servers` open the list, and
`#/cluster/<tab>` opens the same tab under `#/nodes/<tab>`.

## Adding a node

**Add node** is a wizard of at most four steps. Nobody types or copies a link key or the cluster secret: a one-time
**join code** carries the address, the certificate fingerprint to pin, a token and the policy that was chosen for it
([Pairing with a join code](link.md#pairing-with-a-join-code), [Adding a node with a join
code](cluster.md#adding-a-node-with-a-join-code)).

<!-- screenshot: nodes-add-relation -->

1. **What is it to this server?** Four illustrated choices, one per relation: *Upstream* "This server takes channels
   from it", *Downstream* "It takes channels from this server", *Neighbor* "Same cluster: they share work and
   settings", *Managed* "Only opened from this dashboard".
2. **Connect.**
   - *Upstream*: paste the join code the other server made with **Add node, Downstream**. (More options: enter its
     address and a key by hand when no code is possible.)
   - *Downstream* and *Neighbor*: the address of **this** server as the other one reaches it, filled in from
     `link.advertise` or the address of the cluster listener. You choose how long the code is valid.
   - *Neighbor* on a server that has no cluster yet: **Start a cluster here** (the secret is generated, this server
     becomes the first neighbor; a restart is needed) or **Join its cluster with a code**.
   - *Managed*: the address of its dashboard and an API token.
3. **What is shared?** One line per component with the default already chosen, so most of the time you press Next.
   - *Upstream*: Channels (**None, pick per channel**, **A selection**, **All**), Guide, Preview, Names and logos,
     and Archive (**Relay**, **Copy**, **Off**; Relay is chosen).
   - *Downstream*: the channels it may see (**With a link output**, **A selection**, **All**), Guide, Preview, Catch-up
     and Archive copy (off).
   - *Neighbor*: what the node does (its roles) and, when this server controls the cluster, what it takes of the
     cluster (see [Sharing and inheritance](#sharing-and-inheritance)).
4. **Check.** A generated name you can change, a sentence that says what will happen, and then the join code to copy
   (downstream, neighbor), or the saved entry with the result of a test (upstream, managed). The code step shows
   **Waiting for the other server** and turns into the new row as soon as the other server has used the code.

<!-- screenshot: nodes-add-share -->

Like every change in the dashboard, the result is either shown in a review first or saved at once with an Undo message,
as Settings, System, **Saving changes** (`ui.review_changes`) says.

**Defaults for a new neighbor.** Guide sources and transcoding profiles are shared with it in full. Channels and
Recording start at **None, choose**: the node joins without running the shared channels and without recording, and
you pick what it does on its page. Access (users, API tokens) follows the cluster; a new cluster does not share it,
because sharing accounts replaces the administrators of the joining server and can lock you out of it. In
configuration this is written as `sync: { "streams": "none", "multiplexes": "none" }` and `dvr: { "record": "none" }`
on the new entry, and a cluster started from the dashboard gets `sync: { "share": ["epg.sources",
"transcode_profiles"] }`. A cluster that already exists and does not share those two is not changed by itself: the
wizard offers the sharing as a preselected suggestion and the review names the effect (the node's own sources or
profiles with the same id are replaced by the controller's).

## The node page

A row opens **Nodes, the node**. It has one section per thing the node is to this server:

| Section | For | What it holds |
| --- | --- | --- |
| Connection | all | Address, transport, SRT latency, certificate fingerprint, key rotation; the expert fields under More options. Rename, turn off and remove are in the header. |
| Dashboard access | upstream, downstream, neighbor | The switch **Open this server from here**, its dashboard address and token. |
| What it may take | downstream | The channels it may see and what it may read, with its pulls. |
| What it gives this server | upstream | The most the channels taken from it may add (name, guide, preview, archive). |
| Channels taken automatically | upstream | The `take` rule: which channels this server takes by itself, and the upstreams to fall back to. |
| What it does, Place and capacity | neighbor | Roles, zone, declared capacity (detected values are the placeholders). |
| Sharing | neighbor | One row per component, see below. |
| Recording on this server | neighbor | See [DVR per server](#dvr-per-server). |
| Transcoding | neighbor | See [Transcoding per node](#transcoding-per-node). |
| Now | all | What flows at this moment: pulls and sessions, load bars, what is not shared. |

<!-- screenshot: nodes-node-page -->

## Sharing and inheritance

A cluster shares configuration through its controller ([Shared configuration](cluster.md#shared-configuration)):
`cluster.sync` for the whole cluster, `groups[].sync` for a group. A node can narrow that, never widen it. Three
levels, the most specific wins per component, and a component you do not set inherits:

```text
cluster.sync   ->   groups[].sync   ->   the node's own sync
(default)           (a group)            (this node)
```

The node page shows every component as a row: the value in words, where it comes from (**From the cluster**, **From
group edge**) and, when the node sets it itself, **Set on this node** with **Reset**. Reset removes the node's setting
and the row goes back to what it inherits.

| Component | What it is | Choices on a node |
| --- | --- | --- |
| Channels | `streams`, `multiplexes` | Same as the cluster, **A selection** (ids, categories, tags; the page shows "matches 42 of 182 channels"), **None** |
| Inputs | the `inputs` (and `backup`) of shared channels | Same as the cluster, **Its own** |
| Outputs | the `outputs` of shared channels | Same as the cluster, **Its own** |
| Transcoding | `transcoders`, `transcode_profiles`, `transcode` of a channel | Same as the cluster, **Profiles only**, **None** |
| Guide | `epg` | Same as the cluster, **Sources only**, **None** |
| Recording | the `dvr` of shared channels | Same as the cluster, **Its own** |
| Access | `auth`, `users`, `api_tokens` | Same as the cluster, **Not shared** |
| CAS and descrambling | `softcam`, `cas`, `descramble`, `adapters` | Same as the cluster, **Not shared** |
| Settings | `settings.<key>`, `monitoring`, `logging`, `ui`, `rtmp` | Same as the cluster, **Not shared**, per key |
| Hooks | `hooks`, `provisioning` | Same as the cluster, **Not shared** |

A component the cluster does not share at all is listed as "Not shared by the cluster, so every node keeps its own".
The same rows, at cluster level, are the defaults on the **Shared configuration** tab: there **Its own** on Inputs,
Outputs, Recording, Transcoding or Guide means that every node keeps that field of every shared channel for itself.

<!-- screenshot: nodes-sharing -->

In the config this is the `sync` of a neighbor (and `own` in `cluster.sync` and `groups[].sync`):

```json
{ "id": "gpu-2", "relation": "neighbor", "url": "https://192.0.2.22:8443", "roles": ["transcode"],
  "sync": {
    "streams": { "tags": ["hd"] },
    "local": ["users", "api_tokens"],
    "own": ["inputs"]
  } }
```

| Key of `sync` | Meaning |
| --- | --- |
| `streams`, `multiplexes`, `transcoders` | `"none"` or `{ "ids", "categories", "tags" }`: which shared entries the node takes. Absent: all of them. |
| `local` | Shared parts the node keeps local: a section (`"users"`, `"transcode_profiles"`) or a part of one (`"epg.sources"`, `"settings.failover"`). |
| `own` | Fields of the shared channels the node keeps for itself: `inputs` (with `backup`), `outputs`, `dvr`, `transcode`, `epg`. Absent: those of the cluster or group; `[]`: none. |

**What narrowing does on the node.**

- A channel the node no longer takes is **removed from that node**, but only when the node's copy is the shared one:
  it equals the shared channel with the fields the node keeps for itself left out of the comparison. A channel with that
  id that the node made itself, and that differs, stays and stays local. A node with its own inputs on a shared channel
  therefore sheds the channel when you narrow it away, and **its own inputs go with the channel**. The removal is one
  config version on that node, like any other change from the cluster: the config history restores the channel and its
  own inputs, and so does **Undo** in the dashboard right after.
- With **Its own**, a channel arrives with the controller's value of that field when it is new; after that the node
  changes its own, on the stream page (the tab is editable on that node with a note "This server keeps its own
  inputs"; the rest of the shared channel stays read-only). A change to any other field of a shared channel is
  still `409 not_controller` on a node that is not the controller.
- A node that keeps a field of its own gets none of the controller's later changes to it.

**Who changes it.** Only the controller: the policy is part of the shared state, written by the controller into every
node's file so that every node agrees on who takes what. On any other node the section is read-only and links to the
controller. When the controller itself takes less than the cluster shares, it never shrinks the shared state: entries
it does not take keep the value the cluster has, and validation warns that this candidate does not take everything.
Keep every controller candidate on "Same as the cluster" for Channels.

**Update every member first.** Node policy (`sync` of a node, `own`, `dvr`, `transcoding`) needs cluster protocol
1.2. The controller refuses to introduce or change it while a member may run an older build. A 0.8.0 member that
joins after `own` is set does not know the field, takes the shared state without it and shows as **out of sync**; update
it, or remove the policy.

A shared state is applied on a node as a whole, and it is refused whole when it does not validate there. That applies
to node policy as well: a policy that names a transcoding profile a member does not have makes that member's config
invalid, so that member shows as out of sync until the profile is shared or added there.

## DVR per server

Which channels a server records, how long it keeps them, whether it exchanges archives with other servers and what it
does when a viewer asks for a time it does not have: this is set per server, on the node page under **Recording on this
server** (a neighbor), or as `dvr` of a neighbor in the config.

<!-- screenshot: nodes-recording -->

| In the dashboard | In the config (`dvr`) | Meaning |
| --- | --- | --- |
| Record: **All**, **A selection**, **None** | `record`: `"all"`, `"none"`, `{ "ids", "categories", "tags" }` | Which channels with a `dvr` section this server records. The page counts them ("records 12 of 40 channels"). |
| Keep for (days) | `retention_h` (hours) | A ceiling: the lower of this and the channel's own retention. Empty: each channel decides. |
| Exchange archive data with other servers | `storage_sync` | Off: this server copies nothing from other servers and is no source for them, in either direction: the cluster never picks it as a source, and a direct request for its raw archive is refused with `403 storage_sync_off`. A server that wanted to copy from it shows `not_shared` with the reason. |
| When a recording is not here | `fallback`: `proxy`, `redirect`, `off` | **Fetch it through this server** (`proxy`), **Send the viewer there** (`redirect`), **Nothing** (`off`). Empty: the cluster's setting. |

Below the section the effect is shown: the channels recorded, the oldest recording and the disk used of the declared
capacity. A review names what stops recording when you save.

- **Per server, not per channel.** The channels keep their own `dvr` sections. The policy is applied on top, on each
  server, without rewriting them: a channel the server does not record runs with its recorder off there (the stream and
  its other outputs keep running), and the retention ceiling is applied to the others.
- **The scheduler honours it.** A DVR replica is never placed on a server that does not record the channel; with no
  other server left the job is pending and says why.
- **Catch-up of a channel a server does not record** keeps working: the server answers through the fallback from a
  server that has the time. The default fallback is **proxy**: the server the viewer asked authorises the viewer and
  plays the answer of the other server through the cluster link, so it works for servers viewers cannot reach. See [Catch-up
  from the node that has the range](cluster.md#catch-up-from-the-node-that-has-the-range). The cluster-wide fallback is
  edited on the **Settings** tab of the Nodes page.
- **Validation warns** about a channel that no server records, replicas that outnumber the servers that record a
  channel, `redirect` without any `play_url`, and `proxy` with an encrypted archive.

The details of the policy are in [cluster.md](cluster.md#dvr-policy-per-node) and of the archive in [dvr.md](dvr.md).

## Transcoding per node

A server with the `transcode` role can run a shared transcoding profile with lighter settings: a smaller bit rate or
size, a faster preset, no GPU, or the CPU when the GPU is full. The renditions stay the same on every server, so the
streams of a ladder, their outputs and an ABR master do not change; only how that server encodes them does. The merge
order is profile, then node, then the channel's own fields.

The **Transcoding** section of the node page shows the GPUs of the server with their sessions and memory, the
ladders it runs, and per profile the overrides with the profile editor's own fields. **Reset** removes an override.

```json
{ "id": "gpu-2", "relation": "neighbor", "url": "https://192.0.2.22:8443", "roles": ["transcode"],
  "transcoding": { "profiles": [
    { "id": "hd", "on_full": "cpu",
      "rendition_overrides": [ { "id": "1080p", "video": { "bitrate_kbps": 3500, "preset": "veryfast" } } ] } ] } }
```

The scheduler counts the node's own demand, so a ladder that does not fit a weak server at the profile's settings is
placed there with its override. The rules, the validation and the effective-settings routes are in
[transcoding-profiles.md](transcoding-profiles.md#per-node-in-a-cluster) and
[cluster.md](cluster.md#transcoding-per-node).

## Dashboard access

Any upstream, downstream or neighbor can also be opened from this dashboard: switch **Open this server from here**
on its page and give the address of its dashboard and an API token of that server. A `managed` server is only that.
The server then appears in the **server switcher** in the page header (every page shows that server, talking to its
API with the token) and, as one row with its streams online and off air, on the Nodes list.

- The address is where **its API** listens, as you reach it from here. For a neighbor, an empty address is its `api_url`
  from the cluster.
- Create the token on the other server (`gammity token create --name dash --role observer`; `operator` if this
  dashboard should be able to restart streams there). Use the lowest role that is enough, and prefer `${env:NAME}`.
- The other server lists the origin of this dashboard in its `http.cors_origins`
  ([api.md](api.md#cross-origin-requests-httpcors_origins)).
- **Pairing never creates or hands over a token.** An API token is a different kind of trust than a link key or the
  cluster secret, so dashboard access is always an explicit switch. Only administrators receive the token from
  `GET /api/v1/servers`; operators and observers never do and can paste one of their own, which stays in that
  browser tab ([operations.md](operations.md#several-servers-in-one-dashboard)).
- Login, users and the list stay on this server. The dashboard's content security policy admits exactly the
  configured addresses.

In the config it is `manage` on the entry (the other relations) or the entry itself (`managed`):

```json
{ "id": "dvr-2", "relation": "neighbor", "url": "https://192.0.2.32:8443",
  "manage": { "url": "https://dvr2.example.net:8000", "token": "${env:GAMMITY_TOKEN_DVR2}" } }
```

## The older spelling

Before nodes, the same things were written in five places: `link.upstreams`, `link.peers`, `link.mirrors`,
`cluster.nodes` and `ui.servers`. **They still work, with the same keys and the same meaning.** Nothing is rewritten
when the config loads, so an existing file, a read-only config, a template, a downgrade and a mix of versions in one
cluster are all unaffected. The dashboard shows an entry written the older way as a node like any other and edits it
where it is written.

| Older spelling | As a node |
| --- | --- |
| `link.upstreams[]` | `nodes[]` with `relation: "upstream"`, the same keys |
| `link.peers[]` | `nodes[]` with `relation: "downstream"`, the same keys |
| `cluster.nodes[]` | `nodes[]` with `relation: "neighbor"`, the same keys |
| `ui.servers[]` | `manage` of the node it belongs to (when its address is a neighbor's `api_url`), else a `managed` node |
| `link.mirrors[]` | the `take` of its upstream, only for a rule that is this server's own and the only one for that upstream |

The older lists can be mixed with `nodes[]`; an id in both for the same direction is refused, naming both paths. A
mirror rule written by hand stays valid for what one `take` cannot say (several upstreams in one rule, rules applied
to other nodes of a cluster); its id may not start with an underscore, which is reserved for the rule a `take` makes
(`_node_<id>`).

<!-- screenshot: nodes-convert -->

**Converting** is one reviewed action. While entries are written the older way the Nodes page shows a quiet banner
("3 servers are written the older way") with **Convert**: a review shows the change as a diff, and saving makes one config
version. The same from the command line, as a diff first:

```text
$ gammity config convert-nodes -c /etc/gammity/gammity.json
$ gammity config convert-nodes -c /etc/gammity/gammity.json --write
```

or `POST /api/v1/nodes/convert` ([api.md](api.md#nodes-endpoints)). Before anything is written gammity checks that
the converted config resolves to exactly the same upstreams, peers, mirror rules, cluster nodes and dashboard servers.
Secrets move as written (`${env:NAME}` stays a reference); what could not be converted stays where it is, with the
reason. In a cluster only the local parts are touched, and each node converts its own file: the lists are local, so
nodes on either spelling work together.

**Going back.** After conversion the file has a `nodes` key, and a gammity older than this one does not load it. To go
back, restore the version before the conversion (Settings, Backup & history, Versions; the conversion is one version
and is in the audit log as `nodes.converted`) or the `<name>.bak` the command keeps. The reverse is not offered as an
action.

`examples/older-spelling.json` is a complete file in the older spelling; the other files in `examples/` use nodes.

## Upgrading

- **Update every member of a cluster before you use per-node sharing or policies.** A 0.8.0 node that joins after
  `own` is set shows as out of sync; the controller does not stop a node from joining, it only refuses to *change*
  node policy while a member may be older.
- **A node policy that names a transcoding profile a member lacks makes that member's config invalid**, with the same
  strictness as a shared channel that names a missing profile.
- **The DVR fallback default is now `proxy`** (it was `redirect`). Set `cluster.dvr_fallback: "redirect"` to keep the
  old behaviour. See [cluster.md](cluster.md#catch-up-from-the-node-that-has-the-range).
- A config without `nodes` behaves exactly as before.

## API and files

- `GET /api/v1/nodes`, `GET /api/v1/nodes/{id}`, the join and code routes, `POST /api/v1/nodes/convert` and the
  WebSocket topic `nodes`: [api.md](api.md#nodes-endpoints). The older `/link`, `/cluster`, `/servers` and pairing routes
  keep their shape.
- `gammity config convert-nodes`: [cli.md](cli.md#gammity-config-convert-nodes).
- Examples: [`examples/cluster.json`](../examples/cluster.json), [`examples/link-origin.json`](../examples/link-origin.json),
  [`examples/link-edge.json`](../examples/link-edge.json), [`examples/slate.json`](../examples/slate.json) (a managed
  server) and [`examples/older-spelling.json`](../examples/older-spelling.json).
