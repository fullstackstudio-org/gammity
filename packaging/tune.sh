#!/usr/bin/env bash
# gammity tune: set a Linux host up for carrying many MPEG-TS streams.
#
#   sudo bash tune.sh check            # what would change (default; changes nothing)
#   sudo bash tune.sh apply            # apply now (lost at reboot)
#   sudo bash tune.sh install          # apply and keep after a reboot
#   sudo gammity-tune uninstall        # remove everything and put the old values back
#
# Everything this script touches is saved first in /var/lib/gammity-tune/backup-<timestamp>, so
# `restore` and `uninstall` bring back the exact previous values. Documentation:
# https://gammity.com/docs/quick-start/tune (docs/quick-start/tune.md in the repository).
#
# For tests the whole tree it reads and writes can be moved with TUNE_SYSROOT=<dir> (proc/, sys/,
# etc/, var/ below that directory); nothing outside it is touched and no system service is called.
set -euo pipefail

TUNE_VERSION="1.0"

# ----------------------------------------------------------------------------- locations
SYSROOT="${TUNE_SYSROOT:-}"
SYSROOT="${SYSROOT%/}"
P_PROC="$SYSROOT/proc"
P_SYSCTL="$P_PROC/sys"
P_SYS="$SYSROOT/sys"
STATE_DIR="$SYSROOT/var/lib/gammity-tune"
SYSCTL_FILE="$SYSROOT/etc/sysctl.d/91-gammity-tune.conf"
MODULES_FILE="$SYSROOT/etc/modules-load.d/gammity-tune.conf"
CONF_FILE="$SYSROOT/etc/gammity-tune.conf"
UNIT_FILE="$SYSROOT/etc/systemd/system/gammity-tune.service"
DROPIN_FILE="$SYSROOT/etc/systemd/system/gammity.service.d/90-gammity-tune.conf"
# Where the script copies itself on `install` (the boot unit runs it from there).
INSTALLED_PATH="/usr/local/sbin/gammity-tune"
INSTALLED_FILE="$SYSROOT$INSTALLED_PATH"
ETHTOOL="${TUNE_ETHTOOL:-ethtool}"

# ----------------------------------------------------------------------------- output
if [ -t 1 ] && [ -z "${NO_COLOR:-}" ] && [ "${TERM:-dumb}" != "dumb" ]; then
    C_RED=$'\033[31m'
    C_GREEN=$'\033[32m'
    C_YELLOW=$'\033[33m'
    C_DIM=$'\033[2m'
    C_BOLD=$'\033[1m'
    C_OFF=$'\033[0m'
else
    C_RED="" C_GREEN="" C_YELLOW="" C_DIM="" C_BOLD="" C_OFF=""
fi

say() { printf '%s\n' "$*"; }
warn() { printf '%swarning:%s %s\n' "$C_YELLOW" "$C_OFF" "$*" >&2; }
die() {
    printf '%serror:%s %s\n' "$C_RED" "$C_OFF" "$*" >&2
    exit 1
}

usage() {
    cat <<'USAGE'
gammity tune: set a Linux host up for carrying many MPEG-TS streams

Usage: tune.sh [command] [options]

Commands:
  check       Show every setting: now, recommended, and why. Changes nothing. (default)
              Also runs `gammity doctor net` when gammity is installed.
  apply       Apply the settings now. They are lost at the next reboot.
  install     Apply, and keep them: writes /etc/sysctl.d/91-gammity-tune.conf, the unit
              gammity-tune.service (re-applies what sysctl cannot hold, before gammity.service)
              and a drop-in that raises LimitNOFILE of gammity.service.
  uninstall   Remove everything `install` wrote and put the saved previous values back.
  restore     Put the saved previous values back (keeps what `install` wrote).
  status      Show what is installed, the saved backups and how many settings are at the
              recommended value.

Options:
  --dry-run           With apply/install/uninstall/restore: show what would be done, do nothing.
  --rp-filter=0|1|2   Reverse path filter. Default: strict (1) becomes loose (2), 0 stays 0.
  --igmp=2|3          2 forces IGMPv2 (switch or router that does not speak v3), 3 puts the
                      kernel default (v3 with fallback) back. Default: leave as it is.
  --irq-affinity      Spread NIC and DVB card interrupts over the CPUs. Stops and disables
                      irqbalance (enabled again on uninstall/restore). Off by default.
  --no-conntrack-udp  Do not raise nf_conntrack_max (see the NOTRACK hint in the output).
  -h, --help          This text.
  --version           Print the version.

Options given to `install` are remembered in /etc/gammity-tune.conf.
The script needs root for everything except check, status and --dry-run, and runs on Linux only.
USAGE
}

# ----------------------------------------------------------------------------- options
CMD=""
DRY=0
RP_FILTER=""
IGMP=""
IRQ_AFFINITY=0
CONNTRACK=1
NO_BACKUP=0

# Remembered options (written by `install`), read before the command line so that the line wins.
# The file is parsed, never sourced.
load_conf() {
    local line k v
    [ -r "$CONF_FILE" ] || return 0
    while IFS= read -r line || [ -n "$line" ]; do
        case "$line" in '' | '#'*) continue ;; esac
        k="${line%%=*}"
        v="${line#*=}"
        case "$k" in
            RP_FILTER) case "$v" in '' | 0 | 1 | 2) RP_FILTER="$v" ;; esac ;;
            IGMP) case "$v" in '' | 2 | 3) IGMP="$v" ;; esac ;;
            IRQ_AFFINITY) case "$v" in 0 | 1) IRQ_AFFINITY="$v" ;; esac ;;
            CONNTRACK) case "$v" in 0 | 1) CONNTRACK="$v" ;; esac ;;
        esac
    done <"$CONF_FILE"
}

parse_args() {
    while [ $# -gt 0 ]; do
        case "$1" in
            -h | --help | help)
                usage
                exit 0
                ;;
            --version)
                say "gammity tune $TUNE_VERSION"
                exit 0
                ;;
            --dry-run | -n) DRY=1 ;;
            --rp-filter=*)
                RP_FILTER="${1#*=}"
                case "$RP_FILTER" in 0 | 1 | 2) ;; *) die "--rp-filter takes 0, 1 or 2" ;; esac
                ;;
            --igmp=*)
                IGMP="${1#*=}"
                case "$IGMP" in 2 | 3) ;; *) die "--igmp takes 2 or 3" ;; esac
                ;;
            --irq-affinity) IRQ_AFFINITY=1 ;;
            --no-conntrack-udp) CONNTRACK=0 ;;
            check | apply | install | uninstall | restore | status | boot)
                [ -z "$CMD" ] || die "only one command at a time (got '$CMD' and '$1')"
                CMD="$1"
                ;;
            -*) die "unknown option: $1 (see --help)" ;;
            *) die "unknown command: $1 (see --help)" ;;
        esac
        shift
    done
    [ -n "$CMD" ] || CMD="check"
}

require_linux() {
    [ -n "$SYSROOT" ] || [ "$(uname -s)" = "Linux" ] || die "gammity runs on Linux only (this is $(uname -s))"
}

require_root() {
    [ "$DRY" = 1 ] && return 0
    [ -n "$SYSROOT" ] && return 0
    [ "$(id -u)" -eq 0 ] || die "run this as root: sudo bash $0 $CMD"
    return 0
}

# ----------------------------------------------------------------------------- reading
# The content of a file with whitespace collapsed (sysctl vectors use tabs), or failure.
rd() {
    local v
    [ -r "$1" ] || return 1
    v="$(tr -s '[:space:]' ' ' <"$1" 2>/dev/null)" || return 1
    v="${v# }"
    v="${v% }"
    printf '%s' "$v"
}

is_num() {
    case "$1" in '' | *[!0-9]*) return 1 ;; esac
    return 0
}

# Writes one value into a /proc or /sys file.
write_val() {
    printf '%s\n' "$2" >"$1" 2>/dev/null
}

# "0-3,5" into the array CPUS.
parse_cpulist() {
    local IFS=, part a b
    CPUS=()
    for part in $1; do
        case "$part" in
            *-*)
                a="${part%-*}"
                b="${part#*-}"
                if is_num "$a" && is_num "$b"; then
                    while [ "$a" -le "$b" ]; do
                        CPUS+=("$a")
                        a=$((a + 1))
                    done
                fi
                ;;
            '' | *[!0-9]*) ;;
            *) CPUS+=("$part") ;;
        esac
    done
}

# Is a kernel module loaded, built in or installable?
module_available() {
    local m="$1"
    if [ -n "$SYSROOT" ]; then
        [ -e "$SYSROOT/modules/$m" ]
        return
    fi
    [ -d "/sys/module/$m" ] && return 0
    if command -v modinfo >/dev/null 2>&1 && modinfo -n "$m" >/dev/null 2>&1; then
        return 0
    fi
    grep -qs "/$m\.ko" "/lib/modules/$(uname -r)/modules.builtin" 2>/dev/null
}

# Services: systemd on a real host, marker files below run/svc/ in the sandbox.
svc_active() {
    if [ -n "$SYSROOT" ]; then
        [ -e "$SYSROOT/run/svc/$1.active" ]
    else
        command -v systemctl >/dev/null 2>&1 && systemctl is-active --quiet "$1" 2>/dev/null
    fi
}
svc_enabled() {
    if [ -n "$SYSROOT" ]; then
        [ -e "$SYSROOT/run/svc/$1.enabled" ]
    else
        command -v systemctl >/dev/null 2>&1 && systemctl is-enabled --quiet "$1" 2>/dev/null
    fi
}
svc_set() { # name active(0|1) enabled(0|1)
    local name="$1" active="$2" enabled="$3"
    if [ -n "$SYSROOT" ]; then
        mkdir -p "$SYSROOT/run/svc"
        if [ "$active" = 1 ]; then : >"$SYSROOT/run/svc/$name.active"; else rm -f "$SYSROOT/run/svc/$name.active"; fi
        if [ "$enabled" = 1 ]; then : >"$SYSROOT/run/svc/$name.enabled"; else rm -f "$SYSROOT/run/svc/$name.enabled"; fi
        return 0
    fi
    command -v systemctl >/dev/null 2>&1 || return 1
    if [ "$enabled" = 1 ]; then systemctl enable "$name" >/dev/null 2>&1 || true; else systemctl disable "$name" >/dev/null 2>&1 || true; fi
    if [ "$active" = 1 ]; then systemctl start "$name" >/dev/null 2>&1 || true; else systemctl stop "$name" >/dev/null 2>&1 || true; fi
}

# systemctl for the unit files this script installs; a no-op in the sandbox or without systemd.
sysd() {
    if [ -n "$SYSROOT" ]; then
        say "  (sandbox) skipped: systemctl $*"
        return 0
    fi
    if ! command -v systemctl >/dev/null 2>&1 || [ ! -d /run/systemd/system ]; then
        warn "systemd is not running here: skipped 'systemctl $*'"
        return 0
    fi
    systemctl "$@" || warn "'systemctl $*' failed"
    return 0
}

# ----------------------------------------------------------------------------- the plan
# One entry per thing to set. final == cur means "already fine".
A_KIND=()    # sysctl | gov | ring | irq | svc
A_KEY=()     # sysctl path below /proc/sys, cpuN, interface, irq number, service name
A_CUR=()
A_FIN=()
A_GROUP=()   # one line in the report per group
A_WHY=()
A_PERSIST=() # 0 not in sysctl.d, 1 in sysctl.d, 2 in sysctl.d with the ignore-errors prefix
SKIPPED=()   # "what|why"
NOTES=()
NEED_MODULES=()

push() { # kind key cur final group why persist
    A_KIND+=("$1")
    A_KEY+=("$2")
    A_CUR+=("$3")
    A_FIN+=("$4")
    A_GROUP+=("$5")
    A_WHY+=("$6")
    A_PERSIST+=("$7")
}

disp() { # a sysctl path as a dotted name
    local k="$1"
    printf '%s' "${k//\//.}"
}

# decide MODE CURRENT TARGET: prints the value the setting should have.
#   set  exactly TARGET
#   min  at least TARGET (a larger value stays)
#   vec  per field at least the TARGET field, "-" leaves the field as it is
#   rpf  strict (1) becomes TARGET, 0 and 2 stay
decide() {
    local mode="$1" cur="$2" target="$3"
    case "$mode" in
        set) printf '%s' "$target" ;;
        min)
            is_num "$cur" || return 1
            if [ "$cur" -ge "$target" ]; then printf '%s' "$cur"; else printf '%s' "$target"; fi
            ;;
        vec)
            local -a cv tv
            local i v out=""
            read -r -a cv <<<"$cur"
            read -r -a tv <<<"$target"
            [ "${#cv[@]}" -eq "${#tv[@]}" ] || return 1
            for i in "${!cv[@]}"; do
                if [ "${tv[$i]}" = "-" ] || ! is_num "${cv[$i]}" || [ "${cv[$i]}" -ge "${tv[$i]}" ]; then
                    v="${cv[$i]}"
                else
                    v="${tv[$i]}"
                fi
                out="$out${out:+ }$v"
            done
            printf '%s' "$out"
            ;;
        rpf)
            if [ "$cur" = 1 ]; then printf '%s' "$target"; else printf '%s' "$cur"; fi
            ;;
        *) return 1 ;;
    esac
}

# add_sysctl PATH MODE TARGET WHY [GROUP] [PERSIST]
add_sysctl() {
    local key="$1" mode="$2" target="$3" why="$4" group="${5:-}" persist="${6:-1}" cur final
    [ -n "$group" ] || group="$(disp "$key")"
    if ! cur="$(rd "$P_SYSCTL/$key")"; then
        SKIPPED+=("$(disp "$key")|not present on this kernel")
        return 0
    fi
    if ! final="$(decide "$mode" "$cur" "$target")"; then
        SKIPPED+=("$(disp "$key")|unexpected value '$cur'")
        return 0
    fi
    # A strict-filter default that stays 0 is not ours: never write it into sysctl.d.
    if [ "$mode" = rpf ] && [ "$final" = 0 ]; then persist=0; fi
    push sysctl "$key" "$cur" "$final" "$group" "$why" "$persist"
}

plan_sysctl() {
    local ram_kb pages
    add_sysctl net/core/rmem_max min 67108864 \
        "caps the receive buffer of every UDP, RTP and SRT input; a burst overflows a small one and the kernel drops datagrams without a trace"
    add_sysctl net/core/wmem_max min 67108864 \
        "caps the send buffer; paced UDP outputs queue datagrams ahead of the wire"
    add_sysctl net/core/rmem_default min 4194304 \
        "receive buffer of UDP sockets that ask for none (the usual 208 KiB holds only about 200 ms of one 8 Mbit/s stream)"
    add_sysctl net/core/wmem_default min 1048576 \
        "send buffer of UDP sockets that ask for none"
    ram_kb="$(awk '/^MemTotal:/ { print $2 }' "$P_PROC/meminfo" 2>/dev/null || true)"
    if is_num "$ram_kb" && [ "$ram_kb" -gt 0 ]; then
        pages=$((ram_kb / 4))
        add_sysctl net/ipv4/udp_mem vec "$((pages / 32)) $((pages / 16)) $((pages / 8))" \
            "pages all UDP sockets may hold together (low, pressure, max), scaled to this host's RAM; many streams with big buffers need room"
    else
        SKIPPED+=("net.ipv4.udp_mem|RAM size unknown")
    fi
    add_sysctl net/ipv4/tcp_rmem vec "- - 33554432" \
        "ceiling for TCP receive auto-tuning (HTTP and HLS inputs over long paths); memory is only used when needed"
    add_sysctl net/ipv4/tcp_wmem vec "- - 33554432" \
        "ceiling for TCP send auto-tuning (HTTP-TS and HLS viewers over long paths); memory is only used when needed"
    add_sysctl net/core/netdev_max_backlog min 32768 \
        "per-CPU queue between the NIC and the protocol stack; when it is full, packets drop before any socket sees them"
    add_sysctl net/core/netdev_budget min 600 \
        "packets one receive softirq round may process; a small budget ends the round early and defers the work"
    add_sysctl net/core/netdev_budget_usecs min 8000 \
        "time one receive softirq round may take"
    add_sysctl net/core/somaxconn min 4096 \
        "listen queue ceiling of the HTTP listeners; many viewers connecting at once overflow a small one"
    add_sysctl net/ipv4/tcp_slow_start_after_idle set 0 \
        "keeps the TCP window of long-lived HLS and HTTP-TS connections between segment requests instead of restarting slow start"

    if module_available sch_fq; then
        NEED_MODULES+=(sch_fq)
        add_sysctl net/core/default_qdisc set fq \
            "fq paces per flow: needed for kernel pacing (settings.net.txtime) and recommended with bbr; applies to interfaces brought up afterwards" "" 2
    else
        SKIPPED+=("net.core.default_qdisc|sch_fq is not available")
    fi
    if module_available tcp_bbr; then
        NEED_MODULES+=(tcp_bbr)
        add_sysctl net/ipv4/tcp_congestion_control set bbr \
            "bbr keeps the throughput of TCP viewers up on lossy paths" "" 2
    else
        SKIPPED+=("net.ipv4.tcp_congestion_control|tcp_bbr is not available")
    fi

    if [ -e "$P_SYSCTL/net/netfilter/nf_conntrack_max" ]; then
        NOTES+=("conntrack is active: every UDP flow the firewall tracks takes a table entry. Exempting the stream traffic (a NOTRACK rule in the raw table) beats raising the table; see docs/quick-start/tune.md.")
        if [ "$CONNTRACK" = 1 ]; then
            add_sysctl net/netfilter/nf_conntrack_max min 262144 \
                "conntrack table size; a full table drops new connections (raised only because conntrack is loaded)" "" 2
        else
            SKIPPED+=("net.netfilter.nf_conntrack_max|--no-conntrack-udp")
        fi
    fi

    add_sysctl fs/nr_open min 1048576 \
        "per-process descriptor ceiling; the service asks for LimitNOFILE=1048576"
    add_sysctl fs/file-max min 2097152 \
        "system-wide descriptor ceiling; every input, output and viewer takes one"
}

plan_rp_filter() {
    local mode target why d name
    if [ -n "$RP_FILTER" ]; then
        mode="set"
        target="$RP_FILTER"
        case "$RP_FILTER" in
            0) why="reverse path filter off: multicast from any network is accepted" ;;
            1) why="strict reverse path filter (as chosen with --rp-filter=1)" ;;
            *) why="loose reverse path filter: multicast from another subnet is accepted as long as the source is routable at all" ;;
        esac
    else
        mode=rpf
        target=2
        why="strict (1) drops multicast whose source is not reachable through the receiving interface; loose (2) keeps the protection and accepts it"
    fi
    local g="net.ipv4.conf.*.rp_filter"
    add_sysctl net/ipv4/conf/all/rp_filter "$mode" "$target" "$why" "$g" 1
    add_sysctl net/ipv4/conf/default/rp_filter "$mode" "$target" "$why" "$g" 1
    # The kernel takes the larger of "all" and the interface's own value, so lower both.
    for d in "$P_SYSCTL"/net/ipv4/conf/*; do
        [ -d "$d" ] || continue
        name="${d##*/}"
        case "$name" in all | default | lo | '*') continue ;; esac
        add_sysctl "net/ipv4/conf/$name/rp_filter" "$mode" "$target" "$why" "$g" 0
    done
}

plan_igmp() {
    case "$IGMP" in
        2)
            add_sysctl net/ipv4/conf/all/force_igmp_version set 2 \
                "forces IGMPv2: for a switch or router whose querier or snooping does not understand v3 reports" \
                "net.ipv4.conf.*.force_igmp_version" 1
            add_sysctl net/ipv4/conf/default/force_igmp_version set 2 \
                "forces IGMPv2 on interfaces that appear later" "net.ipv4.conf.*.force_igmp_version" 1
            ;;
        3)
            add_sysctl net/ipv4/conf/all/force_igmp_version set 0 \
                "back to the kernel default: IGMPv3, falling back to the version of the querier" \
                "net.ipv4.conf.*.force_igmp_version" 1
            add_sysctl net/ipv4/conf/default/force_igmp_version set 0 \
                "back to the kernel default" "net.ipv4.conf.*.force_igmp_version" 1
            ;;
        *)
            NOTES+=("IGMP version left at the kernel default (v3, with fallback). Use --igmp=2 when the switch or router does not speak v3 and multicast stops after a few minutes.")
            ;;
    esac
}

plan_governor() {
    local d n avail cur found=0
    for d in "$P_SYS"/devices/system/cpu/cpu[0-9]*; do
        [ -r "$d/cpufreq/scaling_governor" ] || continue
        found=1
        n="${d##*/}"
        avail="$(rd "$d/cpufreq/scaling_available_governors" 2>/dev/null || true)"
        if [ -n "$avail" ]; then
            case " $avail " in *" performance "*) ;; *) continue ;; esac
        fi
        cur="$(rd "$d/cpufreq/scaling_governor")" || continue
        push gov "$n" "$cur" performance "cpu governor" \
            "a CPU that clocks down answers the pacer thread late; performance keeps the clock up" 0
    done
    if [ "$found" = 0 ]; then
        SKIPPED+=("cpu governor|no cpufreq (a virtual machine, or no driver)")
    fi
}

physical_interfaces() { # names of the NICs that have hardware behind them
    local d name
    for d in "$P_SYS"/class/net/*; do
        [ -e "$d/device" ] || continue
        name="${d##*/}"
        [ "$name" = lo ] && continue
        printf '%s\n' "$name"
    done
}

plan_rings() {
    local iface out line mrx mtx crx ctx nrx ntx
    if ! command -v "$ETHTOOL" >/dev/null 2>&1; then
        SKIPPED+=("NIC ring sizes|ethtool is not installed")
        return 0
    fi
    while IFS= read -r iface; do
        [ -n "$iface" ] || continue
        if ! out="$("$ETHTOOL" -g "$iface" 2>/dev/null)"; then
            SKIPPED+=("NIC ring sizes ($iface)|ethtool -g is not supported")
            continue
        fi
        line="$(printf '%s\n' "$out" | awk '
            /^Pre-set maximums:/ { s = "max"; next }
            /^Current hardware settings:/ { s = "cur"; next }
            /^RX:/ { if (s == "max") mrx = $2; else if (s == "cur") crx = $2 }
            /^TX:/ { if (s == "max") mtx = $2; else if (s == "cur") ctx = $2 }
            END { print (mrx == "" ? "-" : mrx), (mtx == "" ? "-" : mtx), (crx == "" ? "-" : crx), (ctx == "" ? "-" : ctx) }')"
        read -r mrx mtx crx ctx <<<"$line"
        nrx="$crx"
        ntx="$ctx"
        if is_num "$mrx" && is_num "$crx" && [ "$crx" -lt "$mrx" ]; then nrx="$mrx"; fi
        if is_num "$mtx" && is_num "$ctx" && [ "$ctx" -lt "$mtx" ]; then ntx="$mtx"; fi
        push ring "$iface" "$crx $ctx" "$nrx $ntx" "NIC ring sizes ($iface, rx tx)" \
            "bigger rings absorb a burst before the driver is polled; rx_missed and rx_fifo errors are the sign they are too small" 0
    done < <(physical_interfaces)
}

plan_irq() {
    local online ncpu idx=0 iface irqs irq cur cpu dvb f any=0
    online="$(rd "$P_SYS/devices/system/cpu/online" 2>/dev/null || true)"
    parse_cpulist "$online"
    ncpu="${#CPUS[@]}"
    if [ "$ncpu" -lt 2 ]; then
        SKIPPED+=("IRQ affinity|fewer than two online CPUs")
        return 0
    fi
    local why="spreads the interrupts of NICs and DVB cards over the CPUs; one busy core saturates long before the link does"
    while IFS= read -r iface; do
        [ -n "$iface" ] || continue
        irqs=""
        if [ -d "$P_SYS/class/net/$iface/device/msi_irqs" ]; then
            irqs="$(for f in "$P_SYS/class/net/$iface/device/msi_irqs"/*; do if [ -e "$f" ]; then printf '%s\n' "${f##*/}"; fi; done | sort -n)"
        elif [ -r "$P_SYS/class/net/$iface/device/irq" ]; then
            irqs="$(rd "$P_SYS/class/net/$iface/device/irq")"
        fi
        for irq in $irqs; do
            is_num "$irq" || continue
            cur="$(rd "$P_PROC/irq/$irq/smp_affinity_list" 2>/dev/null)" || continue
            cpu="${CPUS[$((idx % ncpu))]}"
            idx=$((idx + 1))
            push irq "$irq" "$cur" "$cpu" "IRQ affinity ($iface)" "$why" 0
            any=1
        done
    done < <(physical_interfaces)
    dvb="$(awk '/(tbsecp3|ddbridge|saa716x|cx23885|ngene|dm1105|netup|dvb)/ { n = $1; sub(/:$/, "", n); print n }' "$P_PROC/interrupts" 2>/dev/null || true)"
    for irq in $dvb; do
        is_num "$irq" || continue
        cur="$(rd "$P_PROC/irq/$irq/smp_affinity_list" 2>/dev/null)" || continue
        cpu="${CPUS[$((idx % ncpu))]}"
        idx=$((idx + 1))
        push irq "$irq" "$cur" "$cpu" "IRQ affinity (DVB cards)" "$why" 0
        any=1
    done
    if [ "$any" = 0 ]; then
        SKIPPED+=("IRQ affinity|no NIC or DVB card interrupts found")
    fi
    # irqbalance would move the pinned interrupts again.
    local act=0 en=0
    if svc_active irqbalance; then act=1; fi
    if svc_enabled irqbalance; then en=1; fi
    if [ "$act" = 1 ] || [ "$en" = 1 ]; then
        push svc irqbalance "active=$act enabled=$en" "active=0 enabled=0" "irqbalance" \
            "irqbalance would undo the pinned interrupts, so it is stopped and disabled; uninstall and restore bring it back" 0
    fi
}

build_plan() {
    A_KIND=()
    A_KEY=()
    A_CUR=()
    A_FIN=()
    A_GROUP=()
    A_WHY=()
    A_PERSIST=()
    SKIPPED=()
    NOTES=()
    NEED_MODULES=()
    plan_sysctl
    plan_rp_filter
    plan_igmp
    plan_governor
    plan_rings
    if [ "$IRQ_AFFINITY" = 1 ]; then
        plan_irq
    else
        NOTES+=("IRQ affinity not touched (irqbalance stays as it is). Use --irq-affinity to spread NIC and DVB card interrupts over the CPUs.")
    fi
}

changes_pending() {
    local i n=0
    for i in "${!A_KEY[@]}"; do
        if [ "${A_CUR[$i]}" != "${A_FIN[$i]}" ]; then n=$((n + 1)); fi
    done
    printf '%s' "$n"
}

# "a (3x), b" from the lines on stdin.
summarize() {
    awk '{ if (!($0 in c)) o[++n] = $0; c[$0]++ }
         END { for (i = 1; i <= n; i++) { v = o[i]; printf "%s%s%s", (i > 1 ? ", " : ""), v, (c[v] > 1 ? " (" c[v] "x)" : "") } }'
}

print_plan() {
    local i j g seen=$'\n' total changed curs fins why pad mark color
    for i in "${!A_GROUP[@]}"; do
        g="${A_GROUP[$i]}"
        case "$seen" in *$'\n'"$g"$'\n'*) continue ;; esac
        seen="$seen$g"$'\n'
        total=0
        changed=0
        curs=""
        fins=""
        why="${A_WHY[$i]}"
        for j in "${!A_GROUP[@]}"; do
            [ "${A_GROUP[$j]}" = "$g" ] || continue
            total=$((total + 1))
            curs="$curs${A_CUR[$j]}"$'\n'
            if [ "${A_CUR[$j]}" != "${A_FIN[$j]}" ]; then
                changed=$((changed + 1))
                fins="$fins${A_FIN[$j]}"$'\n'
            fi
        done
        pad="$(printf '%-44s' "$g")"
        if [ "$changed" -eq 0 ]; then
            mark="ok    "
            color="$C_GREEN"
            printf '  %s%s%s %s %s\n' "$color" "$mark" "$C_OFF" "$pad" "$(printf '%s' "$curs" | sed '/^$/d' | summarize)"
        else
            mark="CHANGE"
            color="$C_YELLOW"
            printf '  %s%s%s %s %s -> %s%s\n' "$color" "$mark" "$C_OFF" "$pad" \
                "$(printf '%s' "$curs" | sed '/^$/d' | summarize)" \
                "$(printf '%s' "$fins" | sed '/^$/d' | summarize)" \
                "$([ "$total" -gt 1 ] && printf '  (%s of %s)' "$changed" "$total" || true)"
            printf '         %s%s%s\n' "$C_DIM" "$why" "$C_OFF"
        fi
    done
    local s what reason
    for s in "${SKIPPED[@]+"${SKIPPED[@]}"}"; do
        what="${s%%|*}"
        reason="${s#*|}"
        printf '  %sskip  %s %s %s%s\n' "$C_DIM" "$C_OFF" "$(printf '%-44s' "$what")" "$C_DIM$reason" "$C_OFF"
    done
    if [ "${#NOTES[@]}" -gt 0 ]; then
        say ""
        for s in "${NOTES[@]}"; do
            printf '  %snote:%s %s\n' "$C_BOLD" "$C_OFF" "$s"
        done
    fi
}

# ----------------------------------------------------------------------------- backup
BACKUP_DIR=""

backup_open() {
    local ts base n=1
    ts="$(date +%Y%m%d-%H%M%S)"
    base="$STATE_DIR/backup-$ts"
    BACKUP_DIR="$base"
    while [ -e "$BACKUP_DIR" ]; do
        BACKUP_DIR="$base-$n"
        n=$((n + 1))
    done
    mkdir -p "$BACKUP_DIR"
    chmod 0700 "$STATE_DIR" "$BACKUP_DIR" 2>/dev/null || true
    : >"$BACKUP_DIR/items.tsv"
    {
        printf 'version=%s\n' "$TUNE_VERSION"
        printf 'time=%s\n' "$ts"
        printf 'command=%s\n' "$CMD"
    } >"$BACKUP_DIR/meta"
    say "Saving the previous values in $BACKUP_DIR"
}

backup_item() { # kind key value
    [ -n "$BACKUP_DIR" ] || return 0
    printf '%s\t%s\t%s\n' "$1" "$2" "$3" >>"$BACKUP_DIR/items.tsv"
}

# ----------------------------------------------------------------------------- applying
ensure_modules() {
    local m
    [ -n "$SYSROOT" ] && return 0
    for m in "${NEED_MODULES[@]+"${NEED_MODULES[@]}"}"; do
        [ -d "/sys/module/$m" ] || modprobe -q "$m" 2>/dev/null || warn "could not load the module $m"
    done
    return 0
}

ring_args() { # "rx tx" -> arguments for ethtool -G (numbers only)
    local rx tx out=""
    read -r rx tx <<<"$1"
    if is_num "$rx"; then out="rx $rx"; fi
    if is_num "$tx"; then out="$out${out:+ }tx $tx"; fi
    printf '%s' "$out"
}

apply_one() { # index
    local i="$1" kind key fin args
    kind="${A_KIND[$i]}"
    key="${A_KEY[$i]}"
    fin="${A_FIN[$i]}"
    case "$kind" in
        sysctl)
            if write_val "$P_SYSCTL/$key" "$fin"; then
                say "  set $(disp "$key") ${A_CUR[$i]} -> $fin"
            else
                warn "could not set $(disp "$key") (read-only here, or not permitted)"
            fi
            ;;
        gov)
            if write_val "$P_SYS/devices/system/cpu/$key/cpufreq/scaling_governor" "$fin"; then
                say "  set $key governor ${A_CUR[$i]} -> $fin"
            else
                warn "could not set the governor of $key"
            fi
            ;;
        ring)
            args="$(ring_args "$fin")"
            # shellcheck disable=SC2086 # word splitting of the numeric arguments is intended
            if [ -n "$args" ] && "$ETHTOOL" -G "$key" $args >/dev/null 2>&1; then
                say "  set $key ring (rx tx) ${A_CUR[$i]} -> $fin"
            else
                warn "could not change the ring sizes of $key"
            fi
            ;;
        irq)
            if write_val "$P_PROC/irq/$key/smp_affinity_list" "$fin"; then
                say "  set irq $key affinity ${A_CUR[$i]} -> $fin"
            else
                warn "could not pin irq $key (managed by the driver?)"
            fi
            ;;
        svc)
            svc_set "$key" 0 0 || warn "could not stop $key"
            say "  stopped and disabled $key"
            ;;
    esac
}

do_apply() {
    local i n
    n="$(changes_pending)"
    if [ "$n" -eq 0 ]; then
        say "Nothing to change: every setting is already at the recommended value."
        return 0
    fi
    if [ "$DRY" = 1 ]; then
        say "Dry run: $n setting(s) would change. Nothing was written."
        return 0
    fi
    if [ "$NO_BACKUP" = 0 ]; then
        backup_open
    fi
    ensure_modules
    for i in "${!A_KEY[@]}"; do
        [ "${A_CUR[$i]}" != "${A_FIN[$i]}" ] || continue
        backup_item "${A_KIND[$i]}" "${A_KEY[$i]}" "${A_CUR[$i]}"
        apply_one "$i"
    done
    say "Applied $n setting(s)."
}

# ----------------------------------------------------------------------------- restoring
restore_item() { # kind key value
    local kind="$1" key="$2" val="$3" act en args
    case "$kind" in
        sysctl)
            if write_val "$P_SYSCTL/$key" "$val"; then say "  restored $(disp "$key") = $val"; else warn "could not restore $(disp "$key")"; fi
            ;;
        gov)
            if write_val "$P_SYS/devices/system/cpu/$key/cpufreq/scaling_governor" "$val"; then say "  restored $key governor = $val"; else warn "could not restore the governor of $key"; fi
            ;;
        ring)
            args="$(ring_args "$val")"
            # shellcheck disable=SC2086 # word splitting of the numeric arguments is intended
            if [ -n "$args" ] && command -v "$ETHTOOL" >/dev/null 2>&1 && "$ETHTOOL" -G "$key" $args >/dev/null 2>&1; then
                say "  restored $key ring (rx tx) = $val"
            else
                warn "could not restore the ring sizes of $key"
            fi
            ;;
        irq)
            if write_val "$P_PROC/irq/$key/smp_affinity_list" "$val"; then say "  restored irq $key affinity = $val"; else warn "could not restore the affinity of irq $key"; fi
            ;;
        svc)
            act=0
            en=0
            case "$val" in *active=1*) act=1 ;; esac
            case "$val" in *enabled=1*) en=1 ;; esac
            svc_set "$key" "$act" "$en" || warn "could not restore $key"
            say "  restored $key (active=$act enabled=$en)"
            ;;
    esac
}

# Puts back the oldest saved value of everything that was changed, then removes the backups.
do_restore() {
    local d list="" all kind key val
    if [ -d "$STATE_DIR" ]; then
        for d in "$STATE_DIR"/backup-*; do
            if [ -f "$d/items.tsv" ]; then list="$list$d"$'\n'; fi
        done
    fi
    if [ -z "$list" ]; then
        say "No saved values found in $STATE_DIR: nothing to restore."
        return 0
    fi
    # Oldest first; the first value seen for a setting is the one from before the first change.
    all="$(printf '%s' "$list" | sort | while IFS= read -r d; do cat "$d/items.tsv"; done |
        awk -F'\t' '!seen[$1 FS $2]++')"
    if [ -n "$all" ]; then
        # Services last: a restarted irqbalance would otherwise move the interrupts again.
        local pass
        for pass in 1 2; do
            while IFS=$'\t' read -r kind key val; do
                [ -n "$kind" ] || continue
                if [ "$pass" = 1 ] && [ "$kind" = svc ]; then continue; fi
                if [ "$pass" = 2 ] && [ "$kind" != svc ]; then continue; fi
                if [ "$DRY" = 1 ]; then
                    say "  would restore $kind $key = $val"
                else
                    restore_item "$kind" "$key" "$val"
                fi
            done <<<"$all"
        done
    fi
    if [ "$DRY" = 1 ]; then
        say "Dry run: nothing restored."
        return 0
    fi
    while IFS= read -r d; do
        [ -n "$d" ] || continue
        case "$d" in "$STATE_DIR"/backup-*) rm -rf "$d" ;; esac
    done <<<"$list"
    rmdir "$STATE_DIR" 2>/dev/null || true
    say "Restored the previous values and removed the saved backups."
}

# ----------------------------------------------------------------------------- files
put_file() { # path mode  (content on stdin)
    local path="$1" mode="$2" tmp shown="${1#"$SYSROOT"}"
    if [ "$DRY" = 1 ]; then
        say "  would write $shown"
        cat >/dev/null
        return 0
    fi
    mkdir -p "$(dirname "$path")"
    tmp="$(mktemp "$path.XXXXXX")"
    cat >"$tmp"
    chmod "$mode" "$tmp"
    if [ -f "$path" ] && cmp -s "$tmp" "$path"; then
        rm -f "$tmp"
        say "  unchanged $shown"
    else
        mv -f "$tmp" "$path"
        say "  wrote $shown"
    fi
}

remove_file() {
    if [ -e "$1" ]; then
        if [ "$DRY" = 1 ]; then
            say "  would remove ${1#"$SYSROOT"}"
        else
            rm -f "$1"
            say "  removed ${1#"$SYSROOT"}"
        fi
    fi
    return 0
}

write_sysctl_file() {
    local i key prefix
    {
        printf '# Written by gammity tune (tune.sh install). tune.sh uninstall removes this file.\n'
        printf '# Sorted after 90-gammity.conf of "gammity service install", so these values win.\n'
        printf '# A larger value that was already set is kept at install time and written back as it is.\n'
        for i in "${!A_KEY[@]}"; do
            [ "${A_KIND[$i]}" = sysctl ] || continue
            [ "${A_PERSIST[$i]}" != 0 ] || continue
            key="${A_KEY[$i]}"
            prefix=""
            [ "${A_PERSIST[$i]}" = 2 ] && prefix="-"
            printf '\n# %s\n%s%s = %s\n' "${A_WHY[$i]}" "$prefix" "$(disp "$key")" "${A_FIN[$i]}"
        done
    } | put_file "$SYSCTL_FILE" 0644
}

write_modules_file() {
    local m
    if [ "${#NEED_MODULES[@]}" -eq 0 ]; then
        remove_file "$MODULES_FILE"
        return 0
    fi
    {
        printf '# Written by gammity tune: modules the sysctl values need loaded before they are applied.\n'
        for m in "${NEED_MODULES[@]}"; do printf '%s\n' "$m"; done
    } | put_file "$MODULES_FILE" 0644
}

write_conf_file() {
    {
        printf '# Written by gammity tune (tune.sh install): the options gammity-tune.service applies at boot.\n'
        printf 'RP_FILTER=%s\n' "$RP_FILTER"
        printf 'IGMP=%s\n' "$IGMP"
        printf 'IRQ_AFFINITY=%s\n' "$IRQ_AFFINITY"
        printf 'CONNTRACK=%s\n' "$CONNTRACK"
    } | put_file "$CONF_FILE" 0644
}

write_unit_files() {
    put_file "$UNIT_FILE" 0644 <<UNIT
# Written by gammity tune (tune.sh install). tune.sh uninstall removes it.
# Re-applies what sysctl.d cannot hold (per-interface rp_filter, CPU governor, NIC rings, IRQ
# affinity) before gammity starts. The values themselves are in /etc/sysctl.d/91-gammity-tune.conf.
[Unit]
Description=gammity host tuning
Documentation=https://gammity.com/docs/quick-start/tune
After=network-online.target systemd-sysctl.service systemd-modules-load.service
Wants=network-online.target
Before=gammity.service

[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=$INSTALLED_PATH boot

[Install]
WantedBy=multi-user.target
UNIT
    put_file "$DROPIN_FILE" 0644 <<'DROPIN'
# Written by gammity tune (tune.sh install). tune.sh uninstall removes it.
[Unit]
Wants=gammity-tune.service
After=gammity-tune.service

[Service]
LimitNOFILE=1048576
DROPIN
}

install_self() {
    local src="${BASH_SOURCE[0]}"
    [ -f "$src" ] || die "cannot copy the script: it was not started from a file (download tune.sh first)"
    if [ "$DRY" = 1 ]; then
        say "  would copy this script to $INSTALLED_PATH"
        return 0
    fi
    mkdir -p "$(dirname "$INSTALLED_FILE")"
    if [ -f "$INSTALLED_FILE" ] && cmp -s "$src" "$INSTALLED_FILE"; then
        say "  unchanged $INSTALLED_PATH"
    else
        cp "$src" "$INSTALLED_FILE.new"
        chmod 0755 "$INSTALLED_FILE.new"
        mv -f "$INSTALLED_FILE.new" "$INSTALLED_FILE"
        say "  wrote $INSTALLED_PATH"
    fi
}

# ----------------------------------------------------------------------------- commands
dry_label() {
    if [ "$DRY" = 1 ]; then printf ' (dry run)'; fi
    return 0
}

banner() {
    printf '%sgammity tune %s%s: %s%s\n\n' "$C_BOLD" "$TUNE_VERSION" "$C_OFF" "$1" "${SYSROOT:+ (sandbox $SYSROOT)}"
}

find_gammity() {
    if command -v gammity >/dev/null 2>&1; then
        command -v gammity
    elif [ -x /usr/local/bin/gammity ]; then
        printf '/usr/local/bin/gammity'
    fi
    return 0
}

cmd_check() {
    local n bin
    banner "check (nothing is changed)"
    build_plan
    print_plan
    n="$(changes_pending)"
    say ""
    if [ "$n" -eq 0 ]; then
        say "All settings that apply to this host are at the recommended value."
    else
        say "$n setting(s) would change. 'apply' sets them now, 'install' also keeps them after a reboot."
    fi
    bin=""
    [ -n "$SYSROOT" ] || bin="$(find_gammity)"
    if [ -n "$bin" ]; then
        say ""
        say "${C_BOLD}gammity doctor net${C_OFF} ($bin)"
        "$bin" doctor net || true
    fi
    return 0
}

cmd_apply() {
    banner "apply$(dry_label)"
    require_root
    build_plan
    print_plan
    say ""
    do_apply
    return 0
}

cmd_install() {
    banner "install$(dry_label)"
    require_root
    build_plan
    print_plan
    say ""
    do_apply
    say ""
    say "Writing the files that keep the settings after a reboot:"
    write_sysctl_file
    write_modules_file
    write_conf_file
    install_self
    write_unit_files
    if [ "$DRY" = 1 ]; then
        say ""
        say "Dry run: nothing was written."
        return 0
    fi
    sysd daemon-reload
    sysd enable --now gammity-tune.service
    say ""
    say "Done. Restart gammity to pick up the raised file limit: systemctl restart gammity"
    say "Undo everything with: sudo gammity-tune uninstall"
    return 0
}

cmd_restore() {
    banner "restore$(dry_label)"
    require_root
    do_restore
    return 0
}

cmd_uninstall() {
    banner "uninstall$(dry_label)"
    require_root
    if [ -e "$UNIT_FILE" ]; then
        if [ "$DRY" = 1 ]; then
            say "  would stop and disable gammity-tune.service"
        else
            sysd disable --now gammity-tune.service
        fi
    fi
    remove_file "$SYSCTL_FILE"
    remove_file "$MODULES_FILE"
    remove_file "$CONF_FILE"
    remove_file "$UNIT_FILE"
    remove_file "$DROPIN_FILE"
    if [ "$DRY" != 1 ]; then
        rmdir "$(dirname "$DROPIN_FILE")" 2>/dev/null || true
        sysd daemon-reload
    fi
    do_restore
    # The script may be running from this very file; removing it last is safe on Linux.
    remove_file "$INSTALLED_FILE"
    if [ "$DRY" != 1 ]; then
        say "Restart gammity to drop the file limit drop-in: systemctl restart gammity"
    fi
    return 0
}

cmd_boot() {
    # Run by gammity-tune.service: the same as apply, without a backup (the values from before the
    # first change are already saved, and a reboot started from sysctl.d values).
    NO_BACKUP=1
    require_root
    build_plan
    do_apply
    return 0
}

cmd_status() {
    local f n total i d count=0 latest="" state
    banner "status"
    for f in "$SYSCTL_FILE" "$MODULES_FILE" "$CONF_FILE" "$UNIT_FILE" "$DROPIN_FILE" "$INSTALLED_FILE"; do
        if [ -e "$f" ]; then
            printf '  %sinstalled%s  %s\n' "$C_GREEN" "$C_OFF" "${f#"$SYSROOT"}"
        else
            printf '  %snot there%s  %s\n' "$C_DIM" "$C_OFF" "${f#"$SYSROOT"}"
        fi
    done
    if [ -n "$SYSROOT" ]; then
        state="(sandbox)"
    elif command -v systemctl >/dev/null 2>&1 && systemctl is-active --quiet gammity-tune.service 2>/dev/null; then
        state="active"
    else
        state="not active"
    fi
    say "  gammity-tune.service: $state"
    if [ -d "$STATE_DIR" ]; then
        for d in "$STATE_DIR"/backup-*; do
            [ -d "$d" ] || continue
            count=$((count + 1))
            latest="${d##*/}"
        done
    fi
    if [ "$count" -gt 0 ]; then
        say "  saved previous values: $count backup(s) in ${STATE_DIR#"$SYSROOT"}, newest $latest"
    else
        say "  saved previous values: none"
    fi
    build_plan
    total="${#A_KEY[@]}"
    n="$(changes_pending)"
    i=$((total - n))
    say "  settings at the recommended value: $i of $total"
    if [ "$n" -gt 0 ]; then
        say "  Run 'check' to see the $n that differ."
    fi
    return 0
}

# The remembered options come first, the command line then overrides them.
merge_conf() {
    local r="$RP_FILTER" g="$IGMP" q="$IRQ_AFFINITY" ct="$CONNTRACK"
    RP_FILTER=""
    IGMP=""
    IRQ_AFFINITY=0
    CONNTRACK=1
    load_conf
    if [ -n "$r" ]; then RP_FILTER="$r"; fi
    if [ -n "$g" ]; then IGMP="$g"; fi
    if [ "$q" = 1 ]; then IRQ_AFFINITY=1; fi
    if [ "$ct" = 0 ]; then CONNTRACK=0; fi
    return 0
}

main() {
    parse_args "$@"
    require_linux
    merge_conf
    case "$CMD" in
        check) cmd_check ;;
        apply) cmd_apply ;;
        install) cmd_install ;;
        uninstall) cmd_uninstall ;;
        restore) cmd_restore ;;
        status) cmd_status ;;
        boot) cmd_boot ;;
    esac
}

main "$@"
