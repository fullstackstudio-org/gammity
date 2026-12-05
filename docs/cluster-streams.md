# The cluster-wide stream list

In a cluster, the **Streams** page shows every stream of the cluster with its state on every node, in one list, and
lets you start, stop and restart a stream on any node from there. A standalone server (no `cluster` section) shows its
plain stream list, exactly as before.

## The node filter

Above the list, **Node** chooses what the list shows:

- **All nodes** (the default): one row per stream and one column per node. A cell shows the stream on that node: the
  lamp and state (`On air`, `Error`, `Off`, `Starting`, `Idle`, `No input`), the bit rate and the viewers there, and
  for a placed stream its role on that node (`Ingest`, `Transcode`, `Record`, `Deliver`). `–` means the node does not
  have the stream; `?` means the node does not answer, so nothing is known.
- **One node**: that node's streams, with state, role, bit rate and viewers, and the actions in the row (Restart and
  the on/off switch).
- **This server**: the usual stream list of this server, with every column, the views, the bulk actions and the
  filters of the status board.

The choice is remembered in the browser. The search above the list finds streams by name, id and category.

## Actions on any node

In **All nodes**, click a cell: a small menu offers, for that stream on that node,

- **Open**: the page of the stream. For this server it opens here; for another node it opens the stream on that
  node's own dashboard in a new tab (its `api_url` in `cluster.nodes`). Without an `api_url` it opens this server's
  page of the stream, when this server has it too.
- **Restart**: restarts the stream task and its inputs on that node (confirmed first).
- **Turn off** / **Turn on**: writes `enabled: false` or `true` for the stream in that node's config (turning off is
  confirmed first).

In the view of one node the same actions sit in each row. Actions need the **operator** role (or admin); an observer
sees the list without them.

The browser only talks to this server. For another node, this server forwards the action over the signed cluster
link; the other node runs its own stream route, so it applies exactly the same rules as on its own dashboard (a
disabled stream has nothing to restart, a stream from a link mirror rule cannot be turned off, a stream of a shared
config that only the controller may change says so). Its answer comes back as it is.

Both audit logs record the action: this server as `stream.enable`, `stream.disable` or `stream.restart` by the user,
with the node in `detail.node`; the other node as the same action by `cluster:<this server>`, with the user in
`detail.original_actor`.

## Where the numbers come from

This server asks the other nodes for their stream lists over the cluster link, at most once every 2 seconds however
many dashboards are open, and the page reads the list again every 3 seconds. A node that does not answer is shown
with a note and `?` in its column. A node with an older gammity that does not have the stream list yet is shown from
its last catalogue: its enabled streams with state and bit rate, without disabled streams and viewers (it needs an
update for actions from other nodes as well).

## API

- `GET /api/v1/cluster/streams`: the list, see [api.md](api.md#cluster-endpoints).
- `POST /api/v1/cluster/nodes/{id}/streams/{stream}/start`, `/stop` and `/restart`: an action on node `id`.

Between nodes, the list is `GET /cluster/v1/stream-list` and an action `POST /cluster/v1/stream-action`, both signed like
every cluster route (see [cluster.md](cluster.md)); there is no new route without authentication.
