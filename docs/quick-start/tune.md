# System tune

A restreamer is a small program on a busy network path. The Linux defaults assume a desktop or a web server: socket
buffers of about 200 KiB, a strict reverse path filter, a CPU that clocks down. With a few streams that is fine; with
many multicast inputs, a burst overflows a buffer and the kernel drops datagrams without a trace, which shows up as
continuity errors on a stream whose source is healthy.

`tune.sh` sets the host up for that job. It is a single shell script that

- shows what it would change, and why, before it changes anything (`check`);
- applies the settings (`apply`), or applies and keeps them after a reboot (`install`);
- saves every value it replaces first, so `restore` and `uninstall` put the exact old values back;
- only touches settings that exist on the running kernel, and only settings a TS restreamer cares about. There is no
  general "hardening".

It complements `gammity doctor net`, which only reads the same things and tells you what holds delivery back
([Performance: tuning guide](../perf.md#tuning-guide-gammity-doctor-net-task-173)). `check` runs it for you when
gammity is installed.

## Get the script

The script is a file in the gammity repository (`packaging/tune.sh`) and a download on the website.

> [!WARNING]
> The script runs as root. Check the signature and read it before you run it.

```sh
$ curl -fsSLO https://gammity.com/tune.sh
$ curl -fsSLO https://github.com/fullstackstudio-org/gammity/releases/latest/download/SHA256SUMS
$ curl -fsSLO https://github.com/fullstackstudio-org/gammity/releases/latest/download/SHA256SUMS.minisig
$ minisign -Vm SHA256SUMS -P RWQa4jntbo9XHh4Q5HpBBLIaB3T06TXwkgE7TTxAstR0p7GMjqSIZy4U
$ sha256sum -c --ignore-missing SHA256SUMS      # must say: tune.sh: OK
$ less tune.sh                                   # read it; it is about a thousand lines of plain bash
```

The release lists `tune.sh` in `SHA256SUMS` (signed with the release key), and the release archive contains it
next to the binary. From a checkout of the repository, or from an unpacked release, use `packaging/tune.sh`. It
needs bash 4 or newer, runs on Linux only and needs root for everything except `check`, `status` and `--dry-run`.

## Look first

```sh
$ sudo bash tune.sh check
```

Nothing is changed. Every setting is listed with the value now, the recommended value and a line on why:

```text
  CHANGE net.core.rmem_max                            212992 -> 67108864
         caps the receive buffer of every UDP, RTP and SRT input; a burst overflows a small one and ...
  ok     net.core.wmem_max                            67108864
  skip   cpu governor                                 no cpufreq (a virtual machine, or no driver)
```

`CHANGE` is something `apply` would set, `ok` is already fine (a larger value you chose is never lowered), `skip`
says why a setting does not apply to this host. Notes at the end point at things the script leaves alone on
purpose, such as the IGMP version. The exit code is 0.

## Apply

```sh
$ sudo bash tune.sh apply            # now, lost at the next reboot
$ sudo bash tune.sh install          # now, and again at every boot
$ sudo bash tune.sh install --dry-run
```

> [!TIP]
> Try `apply` first and watch the streams; `install` when you are happy. Both are safe to run again: a second run
> changes nothing and saves nothing.

`install` writes these files (nothing else on the system is changed):

| File | What it holds |
| --- | --- |
| `/etc/sysctl.d/91-gammity-tune.conf` | The sysctl values, each with its reason. It sorts after the `90-gammity.conf` of `gammity service install`, so the larger values win. |
| `/etc/modules-load.d/gammity-tune.conf` | `tcp_bbr` and `sch_fq`, when they are used, so they are loaded before the sysctl values that need them. |
| `/etc/systemd/system/gammity-tune.service` | A one-shot unit that runs before `gammity.service` and re-applies what sysctl cannot hold: the per-interface `rp_filter`, the CPU governor, NIC rings and IRQ affinity. |
| `/etc/systemd/system/gammity.service.d/90-gammity-tune.conf` | A drop-in that makes `gammity.service` wait for the tune unit and sets `LimitNOFILE=1048576`. |
| `/etc/gammity-tune.conf` | The options you gave to `install`, which the unit uses at boot. |
| `/usr/local/sbin/gammity-tune` | A copy of the script, so `gammity-tune status` and `gammity-tune uninstall` work without the download. |

> [!IMPORTANT]
> Restart gammity after the first `install` so it picks up the drop-in: `sudo systemctl restart gammity`. A restart
> interrupts every stream for a few seconds, so choose a quiet moment.

### Options

| Option | What it does |
| --- | --- |
| `--dry-run` | With `apply`, `install`, `restore` and `uninstall`: print what would be done, write nothing. |
| `--rp-filter=0\|1\|2` | The reverse path filter, see [below](#reverse-path-filter-rp_filter). |
| `--igmp=2\|3` | The IGMP version, see [below](#igmp-version). |
| `--irq-affinity` | Spread NIC and DVB card interrupts over the CPUs, see [below](#irq-affinity). Off by default. |
| `--no-conntrack-udp` | Do not raise the connection tracking table, see [below](#connection-tracking). |

`sudo bash tune.sh --help` prints the same.

## What it sets

Every value is the recommended one for a host that carries many streams. A value that is already larger is left
alone.

### Socket buffers and the network queue

| Setting | Value | Why |
| --- | --- | --- |
| `net.core.rmem_max` | 64 MiB | The ceiling for the receive buffer of every UDP, RTP and SRT input (`socket_buffer_kb`). A small ceiling is the most common cause of silent loss: a burst fills the buffer and the kernel drops the rest. |
| `net.core.wmem_max` | 64 MiB | The ceiling for the send buffer. Paced UDP outputs queue datagrams ahead of the wire. |
| `net.core.rmem_default` | 4 MiB | The buffer of UDP sockets that ask for none. The usual 208 KiB holds about 200 ms of one 8 Mbit/s stream. |
| `net.core.wmem_default` | 1 MiB | The same for sending. |
| `net.ipv4.udp_mem` | 3 %, 6 % and 12 % of RAM, in pages | How much memory all UDP sockets together may hold (low, pressure, max). Scaled to this host's RAM; each field is only raised. Buffers use memory only while data waits in them. |
| `net.ipv4.tcp_rmem`, `tcp_wmem` | maximum 32 MiB | The ceiling for TCP auto-tuning: HTTP inputs and viewers of HTTP-TS and HLS over long paths. |
| `net.core.netdev_max_backlog` | 32768 | The per-CPU queue between the NIC and the protocol stack. When it is full, packets are dropped before any socket sees them (`gammity doctor net`: `softnet.drops`). |
| `net.core.netdev_budget`, `netdev_budget_usecs` | 600, 8000 | How much one receive round may process. A small budget ends the round early and leaves work for the next one (`softnet.squeeze`). |
| `net.core.somaxconn` | 4096 | The listen queue of the HTTP listeners. Many viewers connecting at the same moment overflow a small one. |
| `net.ipv4.tcp_slow_start_after_idle` | 0 | HLS and HTTP-TS connections idle between requests. This keeps their TCP window instead of starting from the beginning each time. |

### Queueing and congestion control

| Setting | Value | Why |
| --- | --- | --- |
| `net.core.default_qdisc` | `fq` | `fq` paces per flow. Kernel pacing of UDP outputs (`settings.net.txtime`) needs it, and `bbr` works best with it. Only set when the `sch_fq` module exists. It applies to interfaces that come up afterwards; for a running one use `sudo tc qdisc replace dev eth0 root fq`. |
| `net.ipv4.tcp_congestion_control` | `bbr` | Keeps TCP viewers' throughput up on lossy paths. Only set when `tcp_bbr` exists. |

### Reverse path filter (`rp_filter`)

A strict filter (`1`) drops a packet when the route back to its source would not use the interface it came in on.
Multicast from another subnet and sources behind a router often fail that test, so the stream never arrives and
nothing says why. The recommendation is **loose** (`2`): it keeps the protection against sources that are not routable
at all.

By default the script changes only a strict value (`1`) to `2`, on `all`, `default` and every existing interface (the
kernel takes the larger of `all` and the interface's own value, so all of them are lowered). A `0` stays `0`. Choose
the value yourself with `--rp-filter=0`, `1` or `2`.

### IGMP version

By default the kernel speaks IGMPv3 and falls back to the version of the querier it hears. The script leaves it
alone. Force version 2 with `--igmp=2` when

- the switch or router is IGMPv2 only, or its snooping does not understand v3 reports;
- multicast arrives for a few minutes after a join and then stops;
- `gammity doctor net` reports a V1 or V2 querier on an interface with joined groups.

`--igmp=3` puts the kernel default back. Source-specific joins (`#src=`) need IGMPv3 on the network, so do not force
v2 where you use them.

### Connection tracking

If the `nf_conntrack` module is loaded (a firewall with state, Docker, NAT), every UDP flow takes a table entry, and a
full table drops new packets. When conntrack is active the script raises `net.netfilter.nf_conntrack_max` to at least
262144; it does not touch it otherwise, and `--no-conntrack-udp` leaves it alone.

A better fix for multicast is not to track it at all. With nftables, for example:

```nft
table inet gammity_notrack {
    chain prerouting {
        type filter hook prerouting priority raw; policy accept;
        ip daddr 239.0.0.0/8 meta l4proto udp notrack
    }
    chain output {
        type filter hook output priority raw; policy accept;
        ip daddr 239.0.0.0/8 meta l4proto udp notrack
    }
}
```

Load it with `nft -f` and make it permanent in your firewall configuration. Adapt the address range to your own.

### File limits

| Setting | Value | Why |
| --- | --- | --- |
| `fs.nr_open` | 1048576 | The per-process ceiling. The service asks for `LimitNOFILE=1048576`; the kernel refuses more than this. |
| `fs.file-max` | 2097152 | The system-wide ceiling. Every input, output and viewer takes a descriptor. |
| `LimitNOFILE` of `gammity.service` | 1048576 | Set by the drop-in `install` writes. The packaged unit has it already; this keeps it when a unit is replaced. |

### CPU governor

With `cpufreq`, every CPU is set to `performance`. A CPU that clocks down answers the pacer thread late, which shows
as jitter in the PCR. There is no `cpufreq` in most virtual machines; the line is then skipped. The original governor
of every CPU is saved.

### NIC ring sizes

For a physical network card the receive and transmit rings are set to the maximum the card allows (`ethtool -G`),
so a burst waits in the ring while the driver catches up. It is the answer to `rx_missed_errors` and
`rx_fifo_errors` that keep growing in `gammity doctor net`. It needs `ethtool`; virtual interfaces and cards that do
not support it are skipped. A larger ring adds a little latency under overload.

### IRQ affinity

Off unless you ask. Each queue of a network card, and each DVB card of the supported kinds (`tbsecp3`, `ddbridge` and
a few others), raises its own interrupt. `--irq-affinity` pins them to the online CPUs one after the other, so that
one busy core does not saturate long before the link does. `irqbalance`, which would move them again, is stopped and
disabled; `uninstall` and `restore` enable it again. Without the option, interrupts and `irqbalance` are left as
they are.

```sh
$ sudo bash tune.sh check --irq-affinity
$ sudo bash tune.sh install --irq-affinity
```

> [!NOTE]
> Interrupts that the driver manages itself cannot be pinned; the script says so and goes on. On a machine with
> several CPU sockets, pin the NIC to the CPUs near it by hand instead.

## Check the result

```sh
$ sudo gammity-tune status        # what is installed, how many backups, how many settings are at the recommended value
$ gammity doctor net              # the read-only report; look for warnings that remain
```

The dashboard shows the same in *Settings, Optimize* ([Optimize page](../operations.md#optimize-page)): every check there
recommends exactly the values this script sets, with the command to fix what is off, and a counter of dropped UDP
datagrams that tells you whether the loss is still happening.

Run `gammity doctor net` while the load is on. Drop counters run since boot, so compare them before and after.

## Go back

Before it changes anything, the script saves the previous value of every setting in
`/var/lib/gammity-tune/backup-<date>-<time>/items.tsv`: sysctl values, governors, IRQ affinities, NIC ring sizes and
the state of `irqbalance`. Each run that changes something makes a new backup; a run that changes nothing makes none.

```sh
$ sudo gammity-tune restore --dry-run    # what would be put back
$ sudo gammity-tune restore              # put the saved values back, keep the installed files
$ sudo gammity-tune uninstall            # remove everything install wrote, then restore the values
```

Restoring takes, for every setting, the value from the **oldest** backup, which is the value from before the script
touched it, even after several runs or after you changed a setting in between. When it is done the backups are
removed. `uninstall` also removes the unit, the sysctl and modules files, the drop-in and the copy of the script;
restart gammity afterwards to drop the `LimitNOFILE` drop-in.

> [!NOTE]
> Two things are not undone: a kernel module that was loaded stays loaded until a reboot (it does nothing without the
> setting), and a queueing discipline created with `default_qdisc = fq` on an interface that came up in between stays
> until the interface is reset.

## Other things to know

- `gammity service install` already writes `/etc/sysctl.d/90-gammity.conf` with `rmem_max` and `wmem_max` of 16 MiB.
  The tune file loads after it and raises them to 64 MiB; both can stay.
- The script reads only `/proc` and `/sys` and uses `ethtool`, `modprobe` and `systemctl` when it needs them. It does
  not change firewall rules, routes, addresses or the gammity config.
- Settings that do not exist on the running kernel (an old kernel, a module that is not available) are listed as
  `skip` and left alone.
- Run it again after a kernel upgrade, a change of network card or a RAM upgrade: `udp_mem` is computed at install
  time from the RAM.
