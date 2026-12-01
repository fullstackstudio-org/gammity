# TCP zero-copy (`MSG_ZEROCOPY`) for HTTP-TS: dropped (task 17.2, AD-71)

Date: 2026-12-01.

## Question

Would `MSG_ZEROCOPY` (or a `sendfile`-style send from a shared ring) cut the CPU of plain-HTTP HTTP-TS delivery
enough to be worth an `unsafe` socket module, the error-queue completion handling and a fallback path? The
acceptance bar of task 17.2 is at least 15 % less CPU per Gbit/s at 5 Gbit/s, with no latency regression.

## Measurement

The HTTP-TS fan-out of the bench harness (`bench/bench.py http`), one 4.9 Mbit/s stream to 1000 clients on
loopback (4.9 Gbit/s in total), release build, on the Lima VM (14 vCPUs of an Apple silicon Mac, aarch64,
Ubuntu 26.04, kernel 7.0). `perf record` (499 Hz, DWARF call graphs, 10 s) of the gammity process, after the
shared fan-out of the same change (one reader per output, clients written once per 20 ms window, see
[perf.md](../perf.md#datapath-wake-ups-per-window-udp-read-window-and-http-ts-fan-out)):

| Where the process spends its CPU (1000 clients) | Share |
|---|---:|
| `writev` in total (TCP send path, including the loopback receive work charged to the sender) | 64 % |
| of which copying the payload into the kernel (`__arch_copy_from_user`) | **3.7 %** |
| futex (waking tokio workers) | 3.8 % |
| user space (hyper, tokio, the fan-out) | 23 % |

`MSG_ZEROCOPY` removes only the payload copy, so it can save at most about 4 % of the process CPU here, against a
bar of 15 %. It also costs per send: pinning the user pages, a completion notification on the error queue that
must be read (one more system call per batch of completions) and a buffer that must stay unchanged until the
completion arrives. The kernel documentation puts the break-even around 10 KB per send; the pieces here are
about 12 KB (20 ms at 4.9 Mbit/s), so the net gain would be smaller still or negative. On loopback the kernel
copies anyway (zero-copy degrades to a copy for local delivery), which would also make it impossible to show a
gain with this harness.

Before the fan-out the picture was different (one `writev` per 1316-byte chunk per client, 270 000 `writev` per
second at 1000 clients), but there the cost was the number of system calls and wake-ups, not the copy, and
writing fewer, larger pieces removed it (551 % to 62 % of a core).

## Decision

No `MSG_ZEROCOPY` and no shared-ring `sendfile` for HTTP-TS. No prototype code was merged. HLS segment responses
were not measured; DVR `sendfile` (the other half
of task 17.2) was not part of this measurement and stays open.

Revisit when a profile on a real NIC at 10 Gbit/s or more shows the payload copy above 15 % of the process CPU.
