# Memory

## Memory after streams stop

After streams are stopped, the process RSS of gammity stays high for a long time. This is not a leak:
`scripts/memory-cycle.sh` (enable and disable the same streams in cycles) shows a plateau, not a baseline
that rises with every cycle. The memory is retained by the allocator (mimalloc 3.3.2, the default of the
`mimalloc` crate).

### Setting that helps: `MIMALLOC_ARENA_EAGER_COMMIT=0`

mimalloc reserves a 1 GiB arena at the first allocation and, by default, commits arena memory eagerly
(`arena_eager_commit=2`, on for systems with overcommit). With `MIMALLOC_ARENA_EAGER_COMMIT=0` the memory is
committed on demand and handed back when freed. `MIMALLOC_ALLOW_THP=0` gives the same result on the test host
(transparent huge pages in `madvise` mode); the other purge options did not help.

```sh
MIMALLOC_ARENA_EAGER_COMMIT=0 gammity run -c gammity.json
```

The systemd unit that gammity ships (`packaging/gammity.service`, also written by `gammity service install`) sets
`Environment=MIMALLOC_ARENA_EAGER_COMMIT=0` since 0.8.3. A unit installed earlier can get it with `systemctl edit gammity`
(or `gammity service install --force`, which backs up the old unit).
Nothing changes in the configuration file or in the behaviour of the streams.

### Measurements

Linux VM (8 cores, x86_64, THP `madvise`), release build, 20 streams (synthetic 4 Mbit/s TS file input, outputs
HTTP-TS + HLS + UDP, 2 HTTP-TS viewers per stream), 2 enable/disable cycles of 34 s running and 15 s stopped
(`STREAMS=20 CLIENTS=2 CYCLES=2 scripts/memory-cycle.sh`). Every variant ran twice; the values are the two runs
(MB). RSS after stop is the value 60 s after the last stop (35 s after the stop, the value was the same to
within 1 MB, except where noted below). CPU is the process CPU while the streams run (percent of one core, average of the cycles).
The VM was shared with other jobs, so differences of a few percent in CPU are noise.

| Setting                          | Idle baseline | RSS after stop (+60 s) | Peak RSS (VmHWM) | CPU while running |
|----------------------------------|--------------:|-----------------------:|-----------------:|------------------:|
| default                          |      92 / 63  |            125 / 124   |      146 / 140   |         52 / 45 % |
| `MIMALLOC_PURGE_DELAY=0`         |      60 / 61  |            111 / 132 * |      135 / 135   |         46 / 46 % |
| `MIMALLOC_PURGE_DELAY=100`       |      61 / 62  |            108 / 134   |      138 / 151   |         48 / 50 % |
| `MIMALLOC_ARENA_EAGER_COMMIT=0`  |      56 / 57  |         **79 / 81**    |    **84 / 86**   |         48 / 50 % |
| `MIMALLOC_PURGE_DECOMMITS=1`     |      62 / 61  |            124 / 129   |      143 / 144   |         46 / 48 % |
| `MIMALLOC_ARENA_PURGE_MULT=1`    |      63 / 63  |            122 / 110   |      158 / 147   |         44 / 46 % |
| `MIMALLOC_ALLOW_THP=0`           |      57 / 56  |             77 / 80    |       86 / 86    |         48 / 49 % |

\* `PURGE_DELAY=0`, second run: 113 MB at the end of the cycles, then 122 and 132 MB at +35 s and +60 s; the
retention is not stable with this setting.

- `PURGE_DECOMMITS=1` is the default in this mimalloc version (the option exists, v3 name); setting it
  changes nothing, as the table shows.
- With `ARENA_EAGER_COMMIT=0` (or `ALLOW_THP=0`) the RSS after stop is 36 % lower than the default (124 to 80
  MB; 62 MB over the idle baseline becomes 24 MB), the peak is 40 % lower, and CPU did not move outside the
  noise.
- `PURGE_DELAY` (0 or 100 ms) and `ARENA_PURGE_MULT=1` are within the spread between the two runs of the
  default. Purging sooner does not return the memory, because the retained pages sit in an arena that is
  committed and, with THP, backed by huge pages that one live block keeps resident.

### Why it is not the built-in default

The option has to be in place before the first allocation: mimalloc creates its arena before `main` runs
(the Rust runtime allocates first). Setting it in `main` with `mi_option_set` through `libmimalloc-sys`
(option index 4 in mimalloc 3.3.2, whose default we read back as 2) was measured and has no effect: RSS after
stop was 118 / 123 MB (default) against 140 / 121 MB (set in `main`), within the noise. The remaining ways to
make it the default are re-executing the binary with the variable set, a constructor that runs before the
allocator, or building mimalloc with a different compile-time default (needs a patched `libmimalloc-sys`);
none is small or safe enough for an allocator setting, so it is documented for now.

### Reproduce

```sh
scripts/gen-synthetic-ts.py in.ts 4 20
PORT=18437 STREAMS=20 CLIENTS=2 CYCLES=2 scripts/memory-cycle.sh target/release/gammity in.ts /tmp/memcycle
MIMALLOC_ARENA_EAGER_COMMIT=0 PORT=18437 STREAMS=20 CLIENTS=2 CYCLES=2 scripts/memory-cycle.sh \
  target/release/gammity in.ts /tmp/memcycle
```

The script prints the RSS at every step, the CPU of the running phases, the RSS 35 and 60 s after the last
stop and the peak RSS (`VmHWM`). Variables: `PORT`, `STREAMS`, `CLIENTS`, `CYCLES`, `RUNS`, `OFFS`, `OUTS`.
Only confirmed on the Linux VM; a production headend with other stream mixes (transcoding, DVB) is not measured.
