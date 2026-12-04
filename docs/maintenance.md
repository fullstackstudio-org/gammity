# Maintenance of a cluster node

Before you update, reboot or repair a server of a cluster, put it in **maintenance**. Everything that depends on it
moves away calmly, without a gap on air, and nothing comes back to it until maintenance ends.

On the Nodes page (`#/nodes`) every neighbor has a **Maintenance** action (the row and the page of the node). The confirmation says what will
happen: how many streams on the other nodes take their input from this node, how many of them will switch to their
next input, and how many cannot (they have no other input) and stay on it. While a node is in maintenance it carries
a **Maintenance** badge, its row shows the progress ("Moved 8 of 12 streams, 2 moving") and the streams that cannot
move with the reason, and **End maintenance** brings it back.

## What moves

- **Jobs** of the node (placed ingest, transcoding, recording, multiplexes) move to the other members of their group,
  one at a time, as described under [Drain](cluster.md#placement-and-the-scheduler) in the cluster documentation.
  Maintenance and drain are the same flag.
- **Streams on other nodes** whose input pulls from the node (a `gammity` input that names it, directly or through a
  group, also over SRT) switch to their next input in the failover order, **make-before-break**:
  1. the next input in priority order starts (an input that also only comes from nodes in maintenance is skipped);
  2. gammity waits until it delivers clean: healthy by the same checks failover uses (`settings.failover.fail_on`),
     for 2 seconds;
  3. the stream switches at a keyframe of the new input, exactly as a failover or return does (with
     [stable mode](inputs.md#stable-mode) the switch is buffered and seamless);
  4. then the old input stops.

  If the next input fails while it starts, the one after it is tried. If none becomes healthy within 30 seconds, the
  stream stays where it is and is listed as `no healthy input`; it still moves as soon as an input turns healthy.
- **Calmly.** Each node moves at most 2 of its streams at the same time; the others wait their turn, still on air
  from the node in maintenance. Nothing is cut off.
- **Not chosen again.** While the node is in maintenance, failover does not pick an input that comes from it, and a
  `gammity` input with several nodes in `from` pulls from another node first. Only when nothing else can serve (every
  other input failed) is the node in maintenance used, so a stream never goes off air because of maintenance.
- **Viewers.** The [balancer](cluster.md#the-balancer) sends new viewers to the node only when no other node can serve.

A `gammity` input that names another node as well (`"from": ["n1", "n2"]` or a group) is not cut off either: the
stream first switches to its next input, and once the input is stopped it may start again and pulls from the other
node; it then returns by the usual failover rules (`return_after`).

## What stays

A stream stays on the node in maintenance, and is listed under "cannot move", when:

| Reason | Meaning |
| --- | --- |
| no other input | The stream has no other enabled input, or all of them also come only from nodes in maintenance. |
| no other input is healthy | The other inputs started but none became healthy within 30 seconds. |
| input selected by hand | An operator selected the input; a manual selection is never overridden. |

Give such streams a second input (from another node, or another source) before maintenance if they must stay on air
while the node is down.

## After maintenance

**End maintenance** makes the node take jobs again (nothing moves back by itself) and lifts the marks of the streams
gradually, 2 streams per second, so they do not all return at once. From then on the normal failover rules apply: a
stream returns to a higher priority input once it has been healthy for `return_after`.

## Under the hood

- The flag is the drain flag of the node: `POST /api/v1/cluster/nodes/{id}/drain` starts maintenance and
  `POST /api/v1/cluster/nodes/{id}/undrain` ends it (on any node; operator role). It is kept in
  `<data_dir>/cluster/drain.json`, so a restarted node stays in maintenance.
- Every node runs the stream part for its own streams, once a second, from what it knows of the others (their state in
  the cluster view) and what its link pulls from. It reports per node it pulls from what would move and what moved, in
  its status document (`pulls_from`); `GET /api/v1/cluster/nodes` merges them into `maintenance` of each node:
  `active`, `streams` (pull from it now or did before maintenance moved them), `moved`, `moving`, `movable` (what would
  switch when maintenance starts) and `blocked` (`node`, `stream`, `reason`: `no_other_input`, `no_healthy_input`,
  `manual`).
- An input switch for maintenance is a `stream.event` `input_switch` with the cause `maintenance` and the measured gap,
  like any other switch. The failover state of a stream shows the inputs that are avoided and the input it is moving
  to.
- Maintenance is runtime state: nothing is written to the config of the streams.
