//! Hardware detection through sysfs: `/sys/class/dvb/dvb{N}.frontend{M}` lists the
//! frontends, the `device` link of each gives the stable path of the card.
//!
//! The walk over sysfs is plain file system code and works on every platform (tests point it
//! at a scratch directory); asking a frontend for its name and systems needs an ioctl and is
//! passed in by the backend.

use std::{fs, io, path::Path};

use crate::backend::{DeviceInfo, DeviceRef, FrontendInfo};

/// Where the kernel lists DVB devices.
pub const SYSFS_DVB: &str = "/sys/class/dvb";

/// The hint shown when a device node cannot be opened for lack of permission.
pub const ACCESS_HINT: &str = "permission denied on the DVB device nodes: add the service user \
                               to the `video` group";

/// Parses a sysfs entry name of a frontend (`dvb0.frontend1`).
#[must_use]
pub fn parse_frontend_name(name: &str) -> Option<DeviceRef> {
    let rest = name.strip_prefix("dvb")?;
    let (adapter, frontend) = rest.split_once(".frontend")?;
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !digits(adapter) || !digits(frontend) {
        return None;
    }
    Some(DeviceRef {
        adapter: adapter.parse().ok()?,
        frontend: frontend.parse().ok()?,
    })
}

/// A readable message for an error opening or querying a device node.
#[must_use]
pub fn access_message(err: &io::Error) -> String {
    if err.kind() == io::ErrorKind::PermissionDenied {
        ACCESS_HINT.to_owned()
    } else {
        err.to_string()
    }
}

/// Lists the frontends under `root` (normally [`SYSFS_DVB`]), sorted by adapter and frontend.
/// `query` asks one frontend for its capabilities; when it fails, the device is listed as not
/// accessible with the reason. A missing `root` (no DVB driver loaded) gives an empty list.
pub fn probe_sysfs(
    root: &Path,
    query: &dyn Fn(DeviceRef) -> io::Result<FrontendInfo>,
) -> Vec<DeviceInfo> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut devices: Vec<DeviceInfo> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name();
            let device = parse_frontend_name(name.to_str()?)?;
            let device_path = fs::canonicalize(entry.path().join("device"))
                .ok()
                .map(|p| p.display().to_string());
            Some(match query(device) {
                Ok(info) => DeviceInfo {
                    device,
                    name: info.name,
                    systems: info.systems,
                    frequency_min_khz: info.frequency_min_khz,
                    frequency_max_khz: info.frequency_max_khz,
                    device_path,
                    accessible: true,
                    access_error: None,
                },
                Err(err) => DeviceInfo {
                    device,
                    name: String::new(),
                    systems: Vec::new(),
                    frequency_min_khz: 0,
                    frequency_max_khz: 0,
                    device_path,
                    accessible: false,
                    access_error: Some(access_message(&err)),
                },
            })
        })
        .collect();
    devices.sort_by_key(|d| d.device);
    devices
}

/// The adapter numbers of the card at sysfs path `device_path`, sorted. A multi-tuner card (an
/// octa DVB-C/T2 PCIe card, say) lists all its adapters under one path.
#[must_use]
pub fn card_adapters(devices: &[DeviceInfo], device_path: &str) -> Vec<u32> {
    let mut numbers: Vec<u32> = devices
        .iter()
        .filter(|d| d.device_path.as_deref() == Some(device_path))
        .map(|d| d.device.adapter)
        .collect();
    numbers.sort_unstable();
    numbers.dedup();
    numbers
}

/// Where `dev` sits on its card: the card's sysfs path, the index of its adapter among the
/// card's adapters (in adapter-number order) and how many adapters the card has. `None` when
/// the device is not listed or has no sysfs path.
#[must_use]
pub fn card_position(devices: &[DeviceInfo], dev: DeviceRef) -> Option<(String, u32, u32)> {
    let path = devices
        .iter()
        .find(|d| d.device == dev)?
        .device_path
        .clone()?;
    let numbers = card_adapters(devices, &path);
    let index = numbers.iter().position(|&n| n == dev.adapter)?;
    Some((
        path,
        u32::try_from(index).ok()?,
        u32::try_from(numbers.len()).ok()?,
    ))
}

/// How an adapter of the config names its device by card: the stable sysfs path, optionally
/// which adapter of the card (`index`), the configured adapter number (used to pick one of the
/// card's adapters when `index` is not set) and the frontend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CardRef<'a> {
    /// The sysfs path of the card (`device_path`).
    pub path: &'a str,
    /// The adapter of the card, counted from 0 in adapter-number order (`device_index`).
    pub index: Option<u32>,
    /// The configured adapter number (`adapter`).
    pub adapter: u32,
    /// The frontend number (`frontend`).
    pub frontend: u32,
}

/// Why a [`CardRef`] does not name exactly one present frontend.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ResolveError {
    /// No card with that path is present (a USB card that is unplugged, say).
    #[error("no card at device_path {path}")]
    NotPresent {
        /// The configured path.
        path: String,
    },
    /// The card is there but has no adapter with that index, or that adapter has no such
    /// frontend.
    #[error(
        "the card at device_path {path} has {count} adapter{plural} ({numbers}); device_index \
         {index} frontend {frontend} is not one of them",
        plural = if *count == 1 { "" } else { "s" },
        numbers = list(numbers)
    )]
    NoSuchAdapter {
        /// The configured path.
        path: String,
        /// The configured index.
        index: u32,
        /// The configured frontend.
        frontend: u32,
        /// How many adapters the card has.
        count: usize,
        /// The adapter numbers of the card.
        numbers: Vec<u32>,
    },
    /// The card carries several adapters, no `device_index` is set and the configured adapter
    /// number is not one of them: gammity will not guess.
    #[error(
        "device_path {path} is a card with {count} adapters ({numbers}) and adapter {adapter} is \
         not one of them; set device_index (0 to {last}) to say which",
        count = candidates.len(),
        numbers = list(candidates),
        last = candidates.len().saturating_sub(1)
    )]
    Ambiguous {
        /// The configured path.
        path: String,
        /// The configured adapter number.
        adapter: u32,
        /// The adapter numbers of the card.
        candidates: Vec<u32>,
    },
}

fn list(numbers: &[u32]) -> String {
    let text: Vec<String> = numbers.iter().map(u32::to_string).collect();
    format!("adapter {}", text.join(", "))
}

/// The frontend a [`CardRef`] names, given what the backend found:
///
/// - with an `index`: frontend `frontend` of the `index`-th adapter of the card;
/// - without one, on a card with one adapter: that adapter (its number may change between
///   boots, which is what `device_path` is for);
/// - without one, on a card with several adapters: the configured `adapter` number when it is one
///   of the card's, else [`ResolveError::Ambiguous`] (never silently another adapter: on a
///   multi-tuner card that is a tuner some other adapter uses).
///
/// # Errors
///
/// See [`ResolveError`].
pub fn resolve_card(devices: &[DeviceInfo], card: CardRef<'_>) -> Result<DeviceRef, ResolveError> {
    let numbers = card_adapters(devices, card.path);
    if numbers.is_empty() {
        return Err(ResolveError::NotPresent {
            path: card.path.to_owned(),
        });
    }
    let present = |adapter: u32| {
        let dev = DeviceRef {
            adapter,
            frontend: card.frontend,
        };
        devices
            .iter()
            .any(|d| d.device == dev && d.device_path.as_deref() == Some(card.path))
            .then_some(dev)
    };
    let missing = |index: u32| ResolveError::NoSuchAdapter {
        path: card.path.to_owned(),
        index,
        frontend: card.frontend,
        count: numbers.len(),
        numbers: numbers.clone(),
    };
    if let Some(index) = card.index {
        let adapter = usize::try_from(index)
            .ok()
            .and_then(|i| numbers.get(i).copied())
            .ok_or_else(|| missing(index))?;
        return present(adapter).ok_or_else(|| missing(index));
    }
    let adapter = match numbers.as_slice() {
        [only] => *only,
        _ if numbers.contains(&card.adapter) => card.adapter,
        _ => {
            return Err(ResolveError::Ambiguous {
                path: card.path.to_owned(),
                adapter: card.adapter,
                candidates: numbers,
            });
        }
    };
    let index = numbers
        .iter()
        .position(|&n| n == adapter)
        .and_then(|i| u32::try_from(i).ok())
        .unwrap_or_default();
    present(adapter).ok_or_else(|| missing(index))
}

/// Which other processes hold a frontend open, from `/proc/<pid>/fd` under `proc_root`
/// (normally `/proc`): the frontend and `comm (pid)` of each holder, the process `own_pid`
/// left out. Unreadable processes (other users' when not root) are skipped, so the answer can
/// be incomplete; it is a hint for the dashboard, never a reason to refuse anything.
#[must_use]
pub fn frontend_holders(proc_root: &Path, own_pid: u32) -> Vec<(DeviceRef, String)> {
    let Ok(entries) = fs::read_dir(proc_root) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.filter_map(Result::ok) {
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(|n| n.parse::<u32>().ok()) else {
            continue;
        };
        if pid == own_pid {
            continue;
        }
        let Ok(fds) = fs::read_dir(entry.path().join("fd")) else {
            continue;
        };
        let mut held: Vec<DeviceRef> = fds
            .filter_map(Result::ok)
            .filter_map(|fd| fs::read_link(fd.path()).ok())
            .filter_map(|target| parse_frontend_node(target.to_str()?))
            .collect();
        if held.is_empty() {
            continue;
        }
        held.sort_unstable();
        held.dedup();
        let comm = fs::read_to_string(entry.path().join("comm"))
            .map(|c| c.trim().to_owned())
            .unwrap_or_default();
        let who = if comm.is_empty() {
            format!("pid {pid}")
        } else {
            format!("{comm} ({pid})")
        };
        out.extend(held.into_iter().map(|dev| (dev, who.clone())));
    }
    out.sort();
    out
}

/// Parses a frontend device node (`/dev/dvb/adapter3/frontend0`).
#[must_use]
pub fn parse_frontend_node(path: &str) -> Option<DeviceRef> {
    let rest = path.strip_prefix("/dev/dvb/adapter")?;
    let (adapter, frontend) = rest.split_once("/frontend")?;
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !digits(adapter) || !digits(frontend) {
        return None;
    }
    Some(DeviceRef {
        adapter: adapter.parse().ok()?,
        frontend: frontend.parse().ok()?,
    })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::params::DeliverySystem;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("gammity-dvb-detect-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn frontend_names() {
        assert_eq!(
            parse_frontend_name("dvb0.frontend0"),
            Some(DeviceRef {
                adapter: 0,
                frontend: 0
            })
        );
        assert_eq!(
            parse_frontend_name("dvb12.frontend3"),
            Some(DeviceRef {
                adapter: 12,
                frontend: 3
            })
        );
        for bad in [
            "dvb0.demux0",
            "dvb0.dvr0",
            "dvb.frontend0",
            "dvb0.frontend",
            "dvb-1.frontend0",
            "dvb0.frontend0x",
            "adapter0",
        ] {
            assert_eq!(parse_frontend_name(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_missing_sysfs_gives_no_devices() {
        let devices = probe_sysfs(Path::new("/nonexistent/sys/class/dvb"), &|_| {
            unreachable!("nothing to query")
        });
        assert!(devices.is_empty());
    }

    #[test]
    fn devices_are_listed_with_their_card_path_and_access() {
        let dir = TempDir::new("walk");
        let sys = dir.0.join("class-dvb");
        let card = dir.0.join("devices/pci0000:00/0000:03:00.0");
        fs::create_dir_all(&card).unwrap();
        for entry in [
            "dvb1.frontend0",
            "dvb0.frontend0",
            "dvb0.demux0",
            "dvb0.dvr0",
        ] {
            fs::create_dir_all(sys.join(entry)).unwrap();
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(&card, sys.join("dvb0.frontend0/device")).unwrap();

        let devices = probe_sysfs(&sys, &|dev| {
            if dev.adapter == 1 {
                Err(io::Error::from_raw_os_error(libc::EACCES))
            } else {
                Ok(FrontendInfo {
                    name: "Test S2".to_owned(),
                    systems: vec![DeliverySystem::DvbS, DeliverySystem::DvbS2],
                    frequency_min_khz: 950_000,
                    frequency_max_khz: 2_150_000,
                })
            }
        });
        assert_eq!(devices.len(), 2);
        assert_eq!(devices[0].device.adapter, 0);
        assert!(devices[0].accessible);
        assert_eq!(devices[0].name, "Test S2");
        #[cfg(unix)]
        assert_eq!(
            devices[0].device_path.as_deref(),
            Some(
                fs::canonicalize(&card)
                    .unwrap()
                    .display()
                    .to_string()
                    .as_str()
            )
        );
        assert!(!devices[1].accessible);
        assert_eq!(devices[1].access_error.as_deref(), Some(ACCESS_HINT));

        #[cfg(unix)]
        {
            let path = devices[0].device_path.clone().unwrap();
            let card = |frontend| CardRef {
                path: &path,
                index: None,
                adapter: 7,
                frontend,
            };
            // One adapter on the card: its number does not have to match.
            assert_eq!(resolve_card(&devices, card(0)), Ok(devices[0].device));
            assert!(matches!(
                resolve_card(&devices, card(1)),
                Err(ResolveError::NoSuchAdapter { .. })
            ));
            assert!(matches!(
                resolve_card(
                    &devices,
                    CardRef {
                        path: "/elsewhere",
                        ..card(0)
                    }
                ),
                Err(ResolveError::NotPresent { .. })
            ));
        }
    }

    /// A sysfs tree like the one of a headend with two TBS 6209 style octa cards: adapters 0..7
    /// on one PCI device and 8..15 on the other, each with frontend 0 only, listed out of order.
    #[cfg(unix)]
    fn octa_tree(dir: &TempDir) -> (Vec<DeviceInfo>, String, String) {
        let sys = dir.0.join("class-dvb");
        let first = dir.0.join("devices/pci0000:00/0000:00:1c.0/0000:01:00.0");
        let second = dir.0.join("devices/pci0000:00/0000:00:1c.4/0000:08:00.0");
        fs::create_dir_all(&first).unwrap();
        fs::create_dir_all(&second).unwrap();
        for n in (0..16u32).rev() {
            let entry = sys.join(format!("dvb{n}.frontend0"));
            fs::create_dir_all(&entry).unwrap();
            for other in ["demux0", "dvr0", "net0"] {
                fs::create_dir_all(sys.join(format!("dvb{n}.{other}"))).unwrap();
            }
            let card = if n < 8 { &first } else { &second };
            std::os::unix::fs::symlink(card, entry.join("device")).unwrap();
        }
        let devices = probe_sysfs(&sys, &|_| {
            Ok(FrontendInfo {
                name: "Silicon Labs Si2183".to_owned(),
                systems: vec![DeliverySystem::DvbCAnnexA, DeliverySystem::DvbT2],
                frequency_min_khz: 42_000,
                frequency_max_khz: 870_000,
            })
        });
        let canon = |p: &PathBuf| fs::canonicalize(p).unwrap().display().to_string();
        (devices, canon(&first), canon(&second))
    }

    #[cfg(unix)]
    #[test]
    fn every_adapter_of_a_multi_tuner_card_has_its_own_identity() {
        let dir = TempDir::new("octa");
        let (devices, first, second) = octa_tree(&dir);
        assert_eq!(devices.len(), 16);
        // All eight adapters of a card share the path of the card.
        assert_eq!(card_adapters(&devices, &first), (0..8).collect::<Vec<_>>());
        assert_eq!(
            card_adapters(&devices, &second),
            (8..16).collect::<Vec<_>>()
        );
        let at = |adapter| DeviceRef {
            adapter,
            frontend: 0,
        };
        assert_eq!(
            card_position(&devices, at(10)),
            Some((second.clone(), 2, 8))
        );
        assert_eq!(card_position(&devices, at(0)), Some((first, 0, 8)));

        // The index names each adapter of the card, whatever number it got at boot.
        for index in 0..8 {
            let card = CardRef {
                path: &second,
                index: Some(index),
                adapter: 0,
                frontend: 0,
            };
            assert_eq!(resolve_card(&devices, card), Ok(at(8 + index)));
        }
        let beyond = CardRef {
            path: &second,
            index: Some(8),
            adapter: 0,
            frontend: 0,
        };
        let err = resolve_card(&devices, beyond).unwrap_err();
        assert!(matches!(err, ResolveError::NoSuchAdapter { count: 8, .. }));
        assert!(err.to_string().contains("has 8 adapters"), "{err}");
    }

    /// The production bug: a config with `device_path` of a multi-tuner card and the adapter
    /// number of its second tuner opened the card's first tuner (already in use by another
    /// adapter: EBUSY in a retry loop). Without `device_index` the configured number must pick
    /// the adapter, and a number that is not on the card is an error naming the candidates.
    #[cfg(unix)]
    #[test]
    fn a_shared_card_path_never_resolves_to_another_adapter() {
        let dir = TempDir::new("octa-compat");
        let (devices, first, second) = octa_tree(&dir);
        let legacy = |path, adapter| CardRef {
            path,
            index: None,
            adapter,
            frontend: 0,
        };
        let at = |adapter| DeviceRef {
            adapter,
            frontend: 0,
        };
        assert_eq!(resolve_card(&devices, legacy(&first, 1)), Ok(at(1)));
        assert_eq!(resolve_card(&devices, legacy(&second, 10)), Ok(at(10)));
        assert_eq!(resolve_card(&devices, legacy(&first, 0)), Ok(at(0)));

        let err = resolve_card(&devices, legacy(&second, 0)).unwrap_err();
        assert_eq!(
            err,
            ResolveError::Ambiguous {
                path: second,
                adapter: 0,
                candidates: (8..16).collect(),
            }
        );
        let text = err.to_string();
        assert!(
            text.contains("adapter 8, 9, 10, 11, 12, 13, 14, 15"),
            "{text}"
        );
        assert!(text.contains("device_index (0 to 7)"), "{text}");
    }

    #[test]
    fn frontend_nodes() {
        assert_eq!(
            parse_frontend_node("/dev/dvb/adapter26/frontend0"),
            Some(DeviceRef {
                adapter: 26,
                frontend: 0
            })
        );
        for bad in [
            "/dev/dvb/adapter1/demux0",
            "/dev/dvb/adapter/frontend0",
            "/dev/null",
            "socket:[1234]",
        ] {
            assert_eq!(parse_frontend_node(bad), None, "{bad}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn other_processes_holding_a_frontend_are_found() {
        let dir = TempDir::new("proc");
        let proc_root = dir.0.join("proc");
        let process = |pid: u32, comm: &str, targets: &[&str]| {
            let fd = proc_root.join(pid.to_string()).join("fd");
            fs::create_dir_all(&fd).unwrap();
            fs::write(
                proc_root.join(pid.to_string()).join("comm"),
                format!("{comm}\n"),
            )
            .unwrap();
            for (i, t) in targets.iter().enumerate() {
                std::os::unix::fs::symlink(t, fd.join(i.to_string())).unwrap();
            }
        };
        process(
            100,
            "tvheadend",
            &["/dev/dvb/adapter3/frontend0", "/dev/dvb/adapter3/dvr0"],
        );
        process(200, "gammity", &["/dev/dvb/adapter4/frontend0"]);
        process(300, "bash", &["/dev/null"]);
        fs::create_dir_all(proc_root.join("self")).unwrap();
        let holders = frontend_holders(&proc_root, 200);
        assert_eq!(
            holders,
            vec![(
                DeviceRef {
                    adapter: 3,
                    frontend: 0
                },
                "tvheadend (100)".to_owned()
            )]
        );
        assert!(frontend_holders(Path::new("/nonexistent/proc"), 1).is_empty());
    }
}
