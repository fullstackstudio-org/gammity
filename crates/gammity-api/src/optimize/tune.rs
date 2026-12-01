//! The values `packaging/tune.sh` sets, so the page recommends exactly what the script does.
//!
//! The test at the bottom reads the script and fails when a value here and the script drift
//! apart. Change both together (and `docs/quick-start/tune.md`).

/// `net.core.rmem_max`.
pub const RMEM_MAX: u64 = 67_108_864;
/// `net.core.wmem_max`.
pub const WMEM_MAX: u64 = 67_108_864;
/// `net.core.rmem_default`.
pub const RMEM_DEFAULT: u64 = 4_194_304;
/// `net.core.wmem_default`.
pub const WMEM_DEFAULT: u64 = 1_048_576;
/// `net.core.netdev_max_backlog`.
pub const NETDEV_MAX_BACKLOG: u64 = 32_768;
/// `net.core.netdev_budget`.
pub const NETDEV_BUDGET: u64 = 600;
/// `net.core.netdev_budget_usecs`.
pub const NETDEV_BUDGET_USECS: u64 = 8_000;
/// `fs.nr_open`, also the `LimitNOFILE` of the service.
pub const NR_OPEN: u64 = 1_048_576;
/// `fs.file-max`.
pub const FILE_MAX: u64 = 2_097_152;
/// `LimitNOFILE` of `gammity.service`.
pub const LIMIT_NOFILE: u64 = 1_048_576;

/// `net.ipv4.udp_mem` (low, pressure, max in pages) for a host with `mem_total_kb` of RAM: 1/32,
/// 1/16 and 1/8 of the pages, like the script.
#[must_use]
pub fn udp_mem(mem_total_kb: u64) -> [u64; 3] {
    let pages = mem_total_kb / 4;
    [pages / 32, pages / 16, pages / 8]
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCRIPT: &str = include_str!("../../../../packaging/tune.sh");

    fn sets(key: &str, value: u64) {
        let line = format!("add_sysctl {key} min {value}");
        assert!(
            SCRIPT.contains(&line),
            "tune.sh no longer says `{line}`: update crates/gammity-api/src/optimize/tune.rs"
        );
    }

    #[test]
    fn values_match_the_tune_script() {
        sets("net/core/rmem_max", RMEM_MAX);
        sets("net/core/wmem_max", WMEM_MAX);
        sets("net/core/rmem_default", RMEM_DEFAULT);
        sets("net/core/wmem_default", WMEM_DEFAULT);
        sets("net/core/netdev_max_backlog", NETDEV_MAX_BACKLOG);
        sets("net/core/netdev_budget", NETDEV_BUDGET);
        sets("net/core/netdev_budget_usecs", NETDEV_BUDGET_USECS);
        sets("fs/nr_open", NR_OPEN);
        sets("fs/file-max", FILE_MAX);
        assert!(SCRIPT.contains(&format!("LimitNOFILE={LIMIT_NOFILE}")));
    }

    #[test]
    fn udp_mem_follows_the_script_formula() {
        assert!(SCRIPT.contains("pages=$((ram_kb / 4))"));
        assert!(SCRIPT.contains("\"$((pages / 32)) $((pages / 16)) $((pages / 8))\""));
        // 16 GiB: 4 Mi pages.
        assert_eq!(udp_mem(16 * 1024 * 1024), [131_072, 262_144, 524_288]);
    }
}
