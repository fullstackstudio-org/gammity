//! DVB checks: the adapters the kernel lists, their drivers, whether the device nodes can be
//! opened, and firmware errors in the kernel log (only when that log is readable without root).

use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::{ErrorKind, Read};
use std::os::unix::fs::OpenOptionsExt;

use gammity_dvb::detect::{ACCESS_HINT, parse_frontend_name};

use super::{Check, CheckCategory, CheckStatus, Context, Fix};
use crate::doctor::net::Host;

const DVB: CheckCategory = CheckCategory::Dvb;

/// Most kernel log records read in one run.
const MAX_RECORDS: usize = 20_000;

/// One DVB adapter as sysfs shows it.
struct Adapter {
    number: u32,
    frontends: u32,
    driver: Option<String>,
    version: Option<String>,
    denied: bool,
}

pub(super) fn checks(ctx: &Context) -> Vec<Check> {
    let adapters = adapters(&ctx.host);
    let mut out = vec![adapters_check(&adapters)];
    if !adapters.is_empty() {
        out.push(firmware(&ctx.host, &adapters));
    }
    out
}

/// The adapters under `/sys/class/dvb`, with the driver of the first frontend.
fn adapters(host: &Host) -> Vec<Adapter> {
    let mut map: BTreeMap<u32, Adapter> = BTreeMap::new();
    for name in host.list("sys/class/dvb") {
        let Some(dev) = parse_frontend_name(&name) else {
            continue;
        };
        let entry = map.entry(dev.adapter).or_insert_with(|| Adapter {
            number: dev.adapter,
            frontends: 0,
            driver: None,
            version: None,
            denied: false,
        });
        entry.frontends += 1;
        if entry.driver.is_none() {
            entry.driver = std::fs::read_link(
                host.root
                    .join(format!("sys/class/dvb/{name}/device/driver")),
            )
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()));
            entry.version = entry.driver.as_ref().and_then(|d| {
                host.read(&format!("sys/module/{}/version", d.replace('-', "_")))
                    .ok()
            });
        }
        let node = host.root.join(format!(
            "dev/dvb/adapter{}/frontend{}",
            dev.adapter, dev.frontend
        ));
        if let Err(e) = OpenOptions::new().read(true).write(true).open(node)
            && e.kind() == ErrorKind::PermissionDenied
        {
            entry.denied = true;
        }
    }
    map.into_values().collect()
}

fn adapters_check(adapters: &[Adapter]) -> Check {
    let id = "dvb.adapters";
    let title = "DVB adapters and drivers";
    let detail = "The adapters the kernel lists under /sys/class/dvb, with the driver module \
                  that serves them. The user that runs gammity must be able to open the device \
                  nodes in /dev/dvb (the `video` group).";
    if adapters.is_empty() {
        return Check::new(
            id,
            DVB,
            title,
            CheckStatus::Info,
            "no DVB adapter found (fine without DVB cards)",
        )
        .detail(detail);
    }
    let rows: Vec<String> = adapters
        .iter()
        .map(|a| {
            let mut row = format!("adapter{}", a.number);
            if let Some(d) = &a.driver {
                row.push_str(&format!(" {d}"));
                if let Some(v) = &a.version {
                    row.push_str(&format!(" {v}"));
                }
            }
            if a.frontends > 1 {
                row.push_str(&format!(" ({} frontends)", a.frontends));
            }
            if a.denied {
                row.push_str(" no access");
            }
            row
        })
        .collect();
    let current = rows.join(", ");
    if !adapters.iter().any(|a| a.denied) {
        return Check::new(id, DVB, title, CheckStatus::Ok, current).detail(detail);
    }
    Check::new(id, DVB, title, CheckStatus::Warn, current)
        .recommended("device nodes the gammity user can open")
        .detail(detail)
        .fix(Fix::command(
            ACCESS_HINT.to_owned(),
            "ls -l /dev/dvb/adapter0/\nsudo usermod -aG video gammity   # then restart gammity",
        ))
}

/// Records of the kernel log (`/dev/kmsg`), without the header and the key=value lines.
fn read_kernel_log(host: &Host) -> Result<Vec<String>, String> {
    let flags = i32::try_from(rustix::fs::OFlags::NONBLOCK.bits()).unwrap_or(0);
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(flags)
        .open(host.root.join("dev/kmsg"))
        .map_err(|e| match e.kind() {
            ErrorKind::PermissionDenied => {
                "the kernel log is not readable without root (dmesg_restrict)".to_owned()
            }
            ErrorKind::NotFound => "no kernel log device on this host".to_owned(),
            _ => format!("cannot read the kernel log: {e}"),
        })?;
    let mut lines = Vec::new();
    let mut buf = vec![0u8; 16 * 1024];
    for _ in 0..MAX_RECORDS {
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => lines.extend(messages(&String::from_utf8_lossy(&buf[..n]))),
            // The end of the log (non-blocking), or a record that was overwritten meanwhile.
            Err(e) if e.kind() == ErrorKind::WouldBlock => break,
            Err(e) if e.raw_os_error() == Some(32) => continue,
            Err(e) if e.kind() == ErrorKind::PermissionDenied => {
                return Err(
                    "the kernel log is not readable without root (dmesg_restrict)".to_owned(),
                );
            }
            Err(e) => return Err(format!("cannot read the kernel log: {e}")),
        }
    }
    Ok(lines)
}

/// The messages in a chunk of `/dev/kmsg`: `6,339,5140900,-;message` and continuation lines that
/// start with a space.
fn messages(chunk: &str) -> Vec<String> {
    chunk
        .lines()
        .filter(|l| !l.starts_with(' ') && !l.is_empty())
        .map(|l| {
            let mut fields = l.splitn(2, ';');
            match (fields.next(), fields.next()) {
                (Some(head), Some(msg))
                    if head.split(',').count() >= 4
                        && head.split(',').next().is_some_and(|n| {
                            !n.is_empty() && n.chars().all(|c| c.is_ascii_digit())
                        }) =>
                {
                    msg.to_owned()
                }
                _ => l.to_owned(),
            }
        })
        .collect()
}

/// Lines about firmware that did not load, for a DVB driver.
fn firmware_errors(lines: &[String], drivers: &[String]) -> Vec<String> {
    lines
        .iter()
        .filter(|l| {
            let l = l.to_ascii_lowercase();
            l.contains("firmware")
                && ["failed", "error", "not found", "unable", "cannot", "can't"]
                    .iter()
                    .any(|w| l.contains(w))
                && (l.contains("dvb") || drivers.iter().any(|d| l.contains(d.as_str())))
        })
        .cloned()
        .collect()
}

fn firmware(host: &Host, adapters: &[Adapter]) -> Check {
    let id = "dvb.firmware";
    let title = "DVB firmware errors in the kernel log";
    let detail = "Many tuner and demodulator chips load firmware when the driver starts. A \
                  firmware file that is missing leaves the adapter listed but unable to tune.";
    let lines = match read_kernel_log(host) {
        Ok(l) => l,
        Err(why) => {
            return Check::unknown(
                id,
                DVB,
                title,
                format!("{why}; look yourself with: dmesg | grep -i firmware"),
            );
        }
    };
    let drivers: Vec<String> = adapters
        .iter()
        .filter_map(|a| a.driver.as_ref().map(|d| d.to_ascii_lowercase()))
        .collect();
    let errors = firmware_errors(&lines, &drivers);
    if errors.is_empty() {
        return Check::new(
            id,
            DVB,
            title,
            CheckStatus::Ok,
            "no firmware errors in the kernel log",
        )
        .detail(detail);
    }
    let shown: Vec<&str> = errors.iter().take(3).map(String::as_str).collect();
    Check::new(
        id,
        DVB,
        title,
        CheckStatus::Warn,
        format!("{} firmware error(s): {}", errors.len(), shown.join(" | ")),
    )
    .recommended("no firmware errors")
    .detail(detail)
    .fix(Fix::command(
        "Install the firmware file the log names (the `linux-firmware` package, or the one of the \
         card's vendor) into /lib/firmware, then reload the driver or reboot.",
        "dmesg | grep -i firmware\nsudo apt install linux-firmware",
    ))
}

#[cfg(test)]
mod tests {
    use super::super::testutil::{Tree, find};
    use super::*;

    fn dvb_tree() -> Tree {
        let tree = Tree::new(&[
            ("sys/class/dvb/dvb0.frontend0/dev", "212:3\n"),
            ("sys/class/dvb/dvb1.frontend0/dev", "212:19\n"),
            ("sys/class/dvb/dvb1.frontend1/dev", "212:20\n"),
            ("sys/class/dvb/dvb0.demux0/dev", "212:4\n"),
            ("sys/module/tbsecp3/version", "1.0.4\n"),
            ("dev/dvb/adapter0/frontend0", ""),
        ]);
        tree.link(
            "sys/class/dvb/dvb0.frontend0/device/driver",
            "../../../../bus/pci/drivers/tbsecp3",
        );
        tree.link(
            "sys/class/dvb/dvb1.frontend0/device/driver",
            "../../../../bus/pci/drivers/ddbridge",
        );
        tree
    }

    #[test]
    fn adapters_are_listed_with_driver_and_module_version() {
        let tree = dvb_tree();
        let found = adapters(&tree.host());
        assert_eq!(found.len(), 2, "the demux entry is not an adapter");
        let c = adapters_check(&found);
        assert_eq!(c.status, CheckStatus::Ok);
        assert_eq!(
            c.current,
            "adapter0 tbsecp3 1.0.4, adapter1 ddbridge (2 frontends)"
        );
    }

    #[test]
    fn no_adapters_is_informational_and_skips_the_firmware_check() {
        let tree = Tree::new(&[]);
        let list = checks(&tree.context());
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].status, CheckStatus::Info);
        assert!(list[0].current.starts_with("no DVB adapter found"));
    }

    #[cfg(unix)]
    #[test]
    fn a_frontend_that_cannot_be_opened_warns_with_the_group() {
        use std::os::unix::fs::PermissionsExt;
        let tree = dvb_tree();
        let node = tree.0.join("dev/dvb/adapter0/frontend0");
        std::fs::set_permissions(&node, std::fs::Permissions::from_mode(0o000)).unwrap();
        if OpenOptions::new()
            .read(true)
            .write(true)
            .open(&node)
            .is_ok()
        {
            return; // running as root
        }
        let c = adapters_check(&adapters(&tree.host()));
        assert_eq!(c.status, CheckStatus::Warn);
        assert!(
            c.current.contains("adapter0 tbsecp3 1.0.4 no access"),
            "{}",
            c.current
        );
        assert!(
            c.fix
                .unwrap()
                .command
                .unwrap()
                .contains("usermod -aG video")
        );
        std::fs::set_permissions(&node, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    #[test]
    fn kmsg_records_are_reduced_to_messages() {
        let chunk = "6,339,5140900,-;tbsecp3 0000:03:00.0: Direct firmware load for dvb-demod-x.fw failed with error -2\n SUBSYSTEM=pci\n DEVICE=+pci:0000:03:00.0\n";
        assert_eq!(
            messages(chunk),
            vec![
                "tbsecp3 0000:03:00.0: Direct firmware load for dvb-demod-x.fw failed with error -2"
            ]
        );
        assert_eq!(messages("plain line\n"), vec!["plain line"]);
    }

    #[test]
    fn firmware_errors_for_the_dvb_drivers_only() {
        let tree = dvb_tree();
        tree.write(
            "dev/kmsg",
            "6,1,1,-;usb 1-1: Direct firmware load for brcm/x.fw failed with error -2\n6,2,2,-;tbsecp3 0000:03:00.0: Direct firmware load for dvb-demod-x.fw failed with error -2\n6,3,3,-;ddbridge: probe ok\n",
        );
        let c = firmware(&tree.host(), &adapters(&tree.host()));
        assert_eq!(c.status, CheckStatus::Warn);
        assert!(
            c.current.starts_with("1 firmware error(s): tbsecp3"),
            "{}",
            c.current
        );
        assert!(
            c.fix
                .unwrap()
                .command
                .unwrap()
                .contains("dmesg | grep -i firmware")
        );

        tree.write("dev/kmsg", "6,3,3,-;ddbridge: probe ok\n");
        assert_eq!(
            firmware(&tree.host(), &adapters(&tree.host())).status,
            CheckStatus::Ok
        );
    }

    #[test]
    fn an_unreadable_kernel_log_is_unknown_with_the_command() {
        let tree = dvb_tree();
        let c = firmware(&tree.host(), &adapters(&tree.host()));
        assert_eq!(c.status, CheckStatus::Unknown);
        assert!(
            c.current.contains("dmesg | grep -i firmware"),
            "{}",
            c.current
        );
        let list = checks(&tree.context());
        find(&list, "dvb.adapters");
        find(&list, "dvb.firmware");
    }
}
