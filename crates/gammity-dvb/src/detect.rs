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

/// The device a stable `device_path` points at: the frontend `frontend` of the card with that
/// sysfs path, if it is present.
#[must_use]
pub fn resolve_device_path(
    devices: &[DeviceInfo],
    device_path: &str,
    frontend: u32,
) -> Option<DeviceRef> {
    devices
        .iter()
        .find(|d| d.device.frontend == frontend && d.device_path.as_deref() == Some(device_path))
        .map(|d| d.device)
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
            assert_eq!(
                resolve_device_path(&devices, &path, 0),
                Some(devices[0].device)
            );
            assert_eq!(resolve_device_path(&devices, &path, 1), None);
            assert_eq!(resolve_device_path(&devices, "/elsewhere", 0), None);
        }
    }
}
