#!/usr/bin/env bash
# Tests packaging/tune.sh against a fake /proc, /sys and /etc tree (TUNE_SYSROOT), so no root, no
# Linux and no change to the host is needed:
#
#   scripts/tune-sandbox-test.sh
#
# It checks the plan (`check`, `apply --dry-run`), that `apply` sets what it should and keeps a
# larger value, that a second run changes nothing, that `restore` and `uninstall` bring the tree
# back byte for byte (also after a value was changed in between), and what `install` writes.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
tune="$here/../packaging/tune.sh"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
root="$work/root"
bin="$work/bin"
mkdir -p "$root" "$bin"

pass=0
failed=0
ok() {
    pass=$((pass + 1))
    printf '  ok    %s\n' "$1"
}
bad() {
    failed=$((failed + 1))
    printf '  FAIL  %s\n' "$1"
}
expect_eq() { # description actual expected
    if [ "$2" = "$3" ]; then
        ok "$1"
    elif [ "${#2}" -gt 200 ]; then
        bad "$1 (diff follows)"
        diff <(printf '%s\n' "$3") <(printf '%s\n' "$2") | head -20 || true
    else
        bad "$1: got '$2', expected '$3'"
    fi
}
expect_has() { # description text needle
    case "$2" in *"$3"*) ok "$1" ;; *) bad "$1: '$3' not found in: $2" ;; esac
}
expect_lacks() {
    case "$2" in *"$3"*) bad "$1: '$3' found in: $2" ;; *) ok "$1" ;; esac
}

mk() { # path-below-root content
    mkdir -p "$(dirname "$root/$1")"
    printf '%s\n' "$2" >"$root/$1"
}
val() { tr -s '[:space:]' ' ' <"$root/$1" | sed 's/^ //; s/ $//'; }

# A fake ethtool: ring sizes live in files below $root/ethstate.
cat >"$bin/ethtool" <<'FAKE'
#!/bin/sh
state="$FAKE_ETHTOOL_STATE/rings-$2"
case "$1" in
-g)
    [ -f "$state" ] || exit 1
    read -r rx tx <"$state"
    printf 'Ring parameters for %s:\nPre-set maximums:\nRX:\t\t4096\nRX Mini:\t\tn/a\nRX Jumbo:\t\tn/a\nTX:\t\t4096\nCurrent hardware settings:\nRX:\t\t%s\nRX Mini:\t\tn/a\nRX Jumbo:\t\tn/a\nTX:\t\t%s\n' "$2" "$rx" "$tx"
    ;;
-G)
    iface="$2"
    shift 2
    read -r rx tx <"$state"
    while [ $# -gt 1 ]; do
        case "$1" in rx) rx="$2" ;; tx) tx="$2" ;; esac
        shift 2
    done
    printf '%s %s\n' "$rx" "$tx" >"$FAKE_ETHTOOL_STATE/rings-$iface"
    ;;
esac
FAKE
chmod +x "$bin/ethtool"
export FAKE_ETHTOOL_STATE="$root/ethstate"
export TUNE_ETHTOOL="$bin/ethtool"
export TUNE_SYSROOT="$root"
export NO_COLOR=1

build_tree() {
    rm -rf "$root"
    mkdir -p "$root"
    local s="proc/sys"
    mk "$s/net/core/rmem_max" 212992
    mk "$s/net/core/wmem_max" 134217728 # larger than recommended: must stay
    mk "$s/net/core/rmem_default" 212992
    mk "$s/net/core/wmem_default" 212992
    mk "$s/net/core/netdev_max_backlog" 1000
    mk "$s/net/core/netdev_budget" 300
    mk "$s/net/core/netdev_budget_usecs" 2000
    mk "$s/net/core/somaxconn" 4096
    mk "$s/net/core/default_qdisc" fq_codel
    mkdir -p "$root/$s/net/ipv4"
    printf '94191\t125588\t188382\n' >"$root/$s/net/ipv4/udp_mem"
    printf '4096\t131072\t6291456\n' >"$root/$s/net/ipv4/tcp_rmem"
    printf '4096\t16384\t4194304\n' >"$root/$s/net/ipv4/tcp_wmem"
    mk "$s/net/ipv4/tcp_slow_start_after_idle" 1
    mk "$s/net/ipv4/tcp_congestion_control" cubic
    local i
    for i in all default eth0; do
        mk "$s/net/ipv4/conf/$i/rp_filter" 1
        mk "$s/net/ipv4/conf/$i/force_igmp_version" 0
    done
    mk "$s/net/ipv4/conf/eth1/rp_filter" 0
    mk "$s/net/ipv4/conf/lo/rp_filter" 1
    mk "$s/net/netfilter/nf_conntrack_max" 65536
    mk "$s/fs/nr_open" 1048576
    mk "$s/fs/file-max" 100000
    mk "proc/meminfo" "MemTotal:        8000000 kB"
    mk "proc/interrupts" "           CPU0       CPU1
 24:          1          0   PCI-MSI  eth0-TxRx-0
 25:          1          0   PCI-MSI  eth0-TxRx-1
 30:          1          0   PCI-MSI  tbsecp3
NMI:          0          0   Non-maskable interrupts"
    for i in 24 25 30; do mk "proc/irq/$i/smp_affinity_list" "0-3"; done
    mk "sys/devices/system/cpu/online" "0-3"
    for i in 0 1 2 3; do
        mk "sys/devices/system/cpu/cpu$i/cpufreq/scaling_governor" powersave
        mk "sys/devices/system/cpu/cpu$i/cpufreq/scaling_available_governors" "performance powersave"
    done
    mkdir -p "$root/sys/class/net/eth0/device/msi_irqs"
    : >"$root/sys/class/net/eth0/device/msi_irqs/24"
    : >"$root/sys/class/net/eth0/device/msi_irqs/25"
    mkdir -p "$root/sys/class/net/lo" "$root/sys/class/net/veth0"
    mkdir -p "$root/modules"
    : >"$root/modules/sch_fq"
    : >"$root/modules/tcp_bbr"
    mkdir -p "$root/run/svc"
    : >"$root/run/svc/irqbalance.active"
    : >"$root/run/svc/irqbalance.enabled"
    mkdir -p "$FAKE_ETHTOOL_STATE"
    printf '256 256\n' >"$FAKE_ETHTOOL_STATE/rings-eth0"
}

snapshot() {
    (
        cd "$root"
        find . -type f | LC_ALL=C sort | while IFS= read -r f; do
            printf '== %s\n' "$f"
            # The kernel prints vectors with tabs and accepts spaces: compare them alike.
            tr "\t" " " <"$f"
        done
    )
}

t() { bash "$tune" "$@" 2>&1; }

echo "tune.sh in a sandbox"
build_tree
s0="$(snapshot)"

echo "check"
out="$(t check)"
expect_has "check lists rmem_max as a change" "$out" "CHANGE net.core.rmem_max"
expect_has "check shows the old and new value" "$out" "212992 -> 67108864"
expect_has "check leaves a larger wmem_max alone" "$out" "ok     net.core.wmem_max"
expect_has "check plans the governor of all CPUs" "$out" "powersave (4x) -> performance (4x)"
expect_has "check plans loose rp_filter" "$out" "1 (3x), 0 -> 2 (3x)"
expect_has "check leaves a rp_filter of 0 alone" "$out" "(3 of 4)"
expect_has "check plans the NIC rings" "$out" "256 256 -> 4096 4096"
expect_has "check mentions the conntrack hint" "$out" "NOTRACK"
expect_has "check says what IRQ affinity needs" "$out" "--irq-affinity"
expect_lacks "check does not plan irq pinning by default" "$out" "IRQ affinity (eth0)"
expect_eq "check changes nothing" "$(snapshot)" "$s0"

echo "apply --dry-run"
out="$(t apply --dry-run --irq-affinity)"
expect_has "dry run reports" "$out" "Dry run"
expect_has "dry run plans irq pinning" "$out" "IRQ affinity (eth0)"
expect_eq "dry run changes nothing" "$(snapshot)" "$s0"

echo "apply"
t apply --irq-affinity --igmp=2 >"$work/apply.out"
expect_eq "rmem_max raised" "$(val proc/sys/net/core/rmem_max)" 67108864
expect_eq "larger wmem_max kept" "$(val proc/sys/net/core/wmem_max)" 134217728
expect_eq "udp_mem raised per field" "$(val proc/sys/net/ipv4/udp_mem)" "94191 125588 250000"
expect_eq "tcp_rmem max raised, rest kept" "$(val proc/sys/net/ipv4/tcp_rmem)" "4096 131072 33554432"
expect_eq "qdisc fq" "$(val proc/sys/net/core/default_qdisc)" fq
expect_eq "bbr" "$(val proc/sys/net/ipv4/tcp_congestion_control)" bbr
expect_eq "conntrack raised" "$(val proc/sys/net/netfilter/nf_conntrack_max)" 262144
expect_eq "file-max raised" "$(val proc/sys/fs/file-max)" 2097152
expect_eq "rp_filter all" "$(val proc/sys/net/ipv4/conf/all/rp_filter)" 2
expect_eq "rp_filter default" "$(val proc/sys/net/ipv4/conf/default/rp_filter)" 2
expect_eq "rp_filter eth0" "$(val proc/sys/net/ipv4/conf/eth0/rp_filter)" 2
expect_eq "rp_filter 0 stays" "$(val proc/sys/net/ipv4/conf/eth1/rp_filter)" 0
expect_eq "rp_filter of lo is not touched" "$(val proc/sys/net/ipv4/conf/lo/rp_filter)" 1
expect_eq "IGMPv2 forced" "$(val proc/sys/net/ipv4/conf/all/force_igmp_version)" 2
expect_eq "governor" "$(val sys/devices/system/cpu/cpu3/cpufreq/scaling_governor)" performance
expect_eq "rings" "$(val ethstate/rings-eth0)" "4096 4096"
expect_eq "irq 24 pinned" "$(val proc/irq/24/smp_affinity_list)" 0
expect_eq "irq 25 pinned" "$(val proc/irq/25/smp_affinity_list)" 1
expect_eq "DVB irq 30 pinned" "$(val proc/irq/30/smp_affinity_list)" 2
if [ -e "$root/run/svc/irqbalance.active" ] || [ -e "$root/run/svc/irqbalance.enabled" ]; then
    bad "irqbalance stopped and disabled"
else
    ok "irqbalance stopped and disabled"
fi
backups="$(find "$root/var/lib/gammity-tune" -maxdepth 1 -name 'backup-*' | wc -l | tr -d ' ')"
expect_eq "one backup directory" "$backups" 1

echo "apply again"
out="$(t apply --igmp=2)"
expect_has "second run has nothing to do" "$out" "Nothing to change"
backups="$(find "$root/var/lib/gammity-tune" -maxdepth 1 -name 'backup-*' | wc -l | tr -d ' ')"
expect_eq "no second backup" "$backups" 1

echo "restore"
out="$(t restore)"
expect_has "restore says so" "$out" "Restored the previous values"
expect_eq "everything is back byte for byte" "$(snapshot)" "$s0"

echo "restore after a change in between"
t apply >/dev/null
mk proc/sys/net/core/rmem_max 1
t apply >/dev/null
backups="$(find "$root/var/lib/gammity-tune" -maxdepth 1 -name 'backup-*' | wc -l | tr -d ' ')"
expect_eq "two backups" "$backups" 2
t restore >/dev/null
expect_eq "the oldest value wins" "$(val proc/sys/net/core/rmem_max)" 212992
expect_eq "everything is back again" "$(snapshot)" "$s0"

echo "install"
out="$(t install --irq-affinity --rp-filter=2 --igmp=3)"
expect_has "install reports" "$out" "Writing the files that keep the settings"
conf="$root/etc/sysctl.d/91-gammity-tune.conf"
if [ -f "$conf" ]; then ok "sysctl.d file written"; else bad "sysctl.d file written"; fi
dups="$(grep -E '^-?[a-z]' "$conf" | sed 's/^-//; s/ *=.*//' | sort | uniq -d)"
expect_eq "no duplicate keys in sysctl.d" "$dups" ""
expect_has "sysctl.d has rmem_max" "$(cat "$conf")" "net.core.rmem_max = 67108864"
expect_has "optional keys are ignorable" "$(cat "$conf")" "-net.core.default_qdisc = fq"
expect_lacks "per-interface keys are not in sysctl.d" "$(cat "$conf")" "eth0"
expect_has "modules file" "$(cat "$root/etc/modules-load.d/gammity-tune.conf")" "tcp_bbr"
expect_has "options remembered" "$(cat "$root/etc/gammity-tune.conf")" "IRQ_AFFINITY=1"
expect_has "unit runs before gammity" "$(cat "$root/etc/systemd/system/gammity-tune.service")" "Before=gammity.service"
expect_has "unit boots through the installed script" "$(cat "$root/etc/systemd/system/gammity-tune.service")" "ExecStart=/usr/local/sbin/gammity-tune boot"
expect_has "drop-in raises LimitNOFILE" "$(cat "$root/etc/systemd/system/gammity.service.d/90-gammity-tune.conf")" "LimitNOFILE=1048576"
if [ -x "$root/usr/local/sbin/gammity-tune" ]; then ok "script copied"; else bad "script copied"; fi
out="$(t install --irq-affinity --rp-filter=2 --igmp=3)"
expect_has "install twice changes nothing" "$out" "unchanged /etc/sysctl.d/91-gammity-tune.conf"
out="$(t status)"
expect_has "status sees the install" "$out" "installed  /etc/sysctl.d/91-gammity-tune.conf"
expect_has "status counts the backups" "$out" "1 backup(s)"

echo "boot"
mk proc/sys/net/ipv4/conf/eth0/rp_filter 1
mk sys/devices/system/cpu/cpu2/cpufreq/scaling_governor powersave
backups_before="$(find "$root/var/lib/gammity-tune" -maxdepth 1 -name 'backup-*' | wc -l | tr -d ' ')"
t boot >/dev/null
expect_eq "boot re-applies the interface value" "$(val proc/sys/net/ipv4/conf/eth0/rp_filter)" 2
expect_eq "boot re-applies the governor" "$(val sys/devices/system/cpu/cpu2/cpufreq/scaling_governor)" performance
backups_after="$(find "$root/var/lib/gammity-tune" -maxdepth 1 -name 'backup-*' | wc -l | tr -d ' ')"
expect_eq "boot keeps no new backup" "$backups_after" "$backups_before"

echo "uninstall"
out="$(t uninstall)"
expect_has "uninstall restores" "$out" "Restored the previous values"
expect_eq "the tree is exactly as before install" "$(snapshot)" "$s0"

echo "options"
build_tree
out="$(t check --no-conntrack-udp --rp-filter=0)"
expect_has "conntrack skipped on request" "$out" "--no-conntrack-udp"
expect_has "explicit rp_filter" "$out" "1 (3x), 0 -> 0 (3x)"
if bash "$tune" --rp-filter=7 >/dev/null 2>&1; then bad "rejects a bad rp_filter"; else ok "rejects a bad rp_filter"; fi
if bash "$tune" frobnicate >/dev/null 2>&1; then bad "rejects an unknown command"; else ok "rejects an unknown command"; fi
out="$(bash "$tune" --help)"
expect_has "help" "$out" "Usage: tune.sh"

echo
printf '%s passed, %s failed\n' "$pass" "$failed"
[ "$failed" -eq 0 ]
