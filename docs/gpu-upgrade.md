# Moving a ladder from the CPU to a GPU

In a cluster the scheduler places a transcode ladder on the best node it has: one where the whole ladder fits on
GPUs, else one where part of it does, and only as a last resort the CPU. When no GPU node had room at that moment, for
example after a cold start where the GPU node joined a few seconds after the controller placed the ladder, or while
every GPU was full, the ladder runs on the CPU.

Once a node of the ladder's group has room for the whole ladder on its GPUs, the scheduler moves the ladder there,
once. The move is make-before-break: the new node starts the ladder, and the old node keeps running it until the new
one delivers, so viewers see no gap. Deliver nodes and ABR masters follow the ladder to its new node at once
([Stage derivation](cluster.md#stage-derivation)).

## When a ladder moves

A ladder moves to a GPU node when all of these hold:

- it asks for a GPU (`hw` other than `none`, and at least one rendition is encoded);
- its node reports it running on air and encoding video on the CPU (job report `software: true`) for a reason other
  than a degraded GPU (a degraded GPU has its own rule, see [cluster.md](cluster.md#transcode-ladders));
- another node of its group fits the whole ladder on GPUs, and that node is the best candidate;
- some node has had that room for `cluster.scheduler.gpu_upgrade_after_s` (default 120 s) without a break.

## Guards against flapping

- **Hysteresis:** the room must last for the whole wait. A round in which no node has it starts the wait over.
- **At most once per ladder in 10 minutes:** a ladder that moved to a GPU does not move that way again within 10
  minutes, even if it ends up on the CPU of its new node.
- **One at a time per node:** per round one ladder leaves a node and one reaches a node for this reason.
- **Only a full fit counts:** a node where part of the ladder would still run on the CPU is no reason to move.
- **Operator choices stay:** a ladder moved by hand (`POST /api/v1/cluster/jobs/{id}/move`, or *Move* in the
  dashboard) stays where it was put. An exclusive ladder (a rendition stream with a push output or Simulcrypt) never
  moves for this: its move would be break-before-make.
- A new controller starts the waits from scratch.

## Settings

```json
"cluster": {
  "scheduler": { "gpu_upgrade": true, "gpu_upgrade_after_s": 120 }
}
```

- `cluster.scheduler.gpu_upgrade` (default `true`): `false` switches the move off for the whole cluster.
- `cluster.scheduler.gpu_upgrade_after_s` (5 to 3600, default 120): how long a GPU node must have room first.
- `transcoders[].placement.gpu_upgrade` (and `streams[].transcode.placement.gpu_upgrade`, default `true`): `false`
  keeps this ladder where it is placed.

## What you see

- **Cluster, Jobs:** a GPU ladder shows where it encodes: *On a GPU*, *Partly on the CPU* or *On the CPU*. A ladder
  that moved shows *Moved to GPU on n2*, and *Moving to GPU on n2* during the handover. `GET /api/v1/cluster/jobs`
  carries `cause` (why the job got its node, here `gpu_upgrade`) and `encoding` (`gpu`, `partial` or `cpu`).
- **Events:** `cluster_job_moved` with the text `transcode:ladder moved to GPU on n2 (it ran on the CPU of n1)`; the
  move cause in the API and the log is `gpu_upgrade`.

## A single server

Without a cluster there is nowhere to move to, and the node's own GPU manager does not move a running ladder: a ladder
that started on the CPU because the GPU was full or absent uses the GPU at its next start (a restart, a config change,
or `POST /api/v1/transcoders/{id}/restart`, which interrupts its renditions briefly).
