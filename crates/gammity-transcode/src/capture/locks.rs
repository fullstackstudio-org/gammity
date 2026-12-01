//! The runtime lock of capture devices: one device feeds one input.
//!
//! The config validation refuses two inputs that name the same device path, but a path can be
//! spelled two ways (`/dev/video0` and its `/dev/v4l/by-id/...` symlink) and a worker of a
//! removed input may still hold the device while the replacement starts. So the supervisor
//! takes a lock on the resolved device before it starts ffmpeg and holds it until the process
//! has exited. A lock that cannot be taken means the device is busy: the input waits
//! (`waiting_for_device`) instead of fighting for it.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

/// Why a device cannot be locked.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{device} is in use by {owner}")]
pub struct Busy {
    /// The device (as the lock key names it: `/dev/video0`, `hw:1,0`).
    pub device: String,
    /// The owner that holds it.
    pub owner: String,
}

/// The table of locked devices. Cheap to clone; clones share the table.
#[derive(Debug, Clone, Default)]
pub struct DeviceLocks {
    held: Arc<Mutex<HashMap<String, String>>>,
}

/// A held lock; the devices are free again when it is dropped.
#[derive(Debug)]
pub struct DeviceLock {
    locks: DeviceLocks,
    keys: Vec<String>,
}

impl DeviceLocks {
    /// The lock key of a video device: the resolved path, so a by-id symlink and the node it
    /// points at are the same device. An unresolvable path is its own key.
    #[must_use]
    pub fn video_key(path: &str) -> String {
        let resolved = std::fs::canonicalize(Path::new(path))
            .map_or_else(|_| path.to_owned(), |p| p.display().to_string());
        format!("video:{resolved}")
    }

    /// The lock key of an ALSA device name.
    #[must_use]
    pub fn audio_key(name: &str) -> String {
        format!("audio:{name}")
    }

    /// Locks every key for `owner`, or none: when one is taken the error names it.
    ///
    /// # Errors
    /// [`Busy`] with the first key that another owner holds.
    pub fn acquire(&self, owner: &str, keys: &[String]) -> Result<DeviceLock, Busy> {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((key, other)) = keys
            .iter()
            .find_map(|k| held.get(k).filter(|o| *o != owner).map(|o| (k, o)))
        {
            return Err(Busy {
                device: display(key),
                owner: other.clone(),
            });
        }
        for key in keys {
            held.insert(key.clone(), owner.to_owned());
        }
        Ok(DeviceLock {
            locks: self.clone(),
            keys: keys.to_vec(),
        })
    }

    /// Who holds the lock on `key`, if anyone.
    #[must_use]
    pub fn owner_of(&self, key: &str) -> Option<String> {
        self.held
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(key)
            .cloned()
    }

    /// Every held lock as `(device, owner)`, for the discovery listing.
    #[must_use]
    pub fn held(&self) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = self
            .held
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|(k, o)| (display(k), o.clone()))
            .collect();
        out.sort();
        out
    }
}

/// The device a key names, without its `video:` or `audio:` prefix.
fn display(key: &str) -> String {
    key.split_once(':').map_or(key, |(_, d)| d).to_owned()
}

impl Drop for DeviceLock {
    fn drop(&mut self) {
        let mut held = self
            .locks
            .held
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for key in &self.keys {
            held.remove(key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_device_has_one_owner_until_the_lock_drops() {
        let locks = DeviceLocks::default();
        let keys = vec![DeviceLocks::video_key("/dev/video-nonexistent-0")];
        let first = locks.acquire("cam/usb", &keys).unwrap();
        let busy = locks.acquire("other/usb", &keys).unwrap_err();
        assert_eq!(busy.owner, "cam/usb");
        assert_eq!(busy.device, "/dev/video-nonexistent-0");
        assert_eq!(locks.held().len(), 1);
        drop(first);
        assert!(locks.acquire("other/usb", &keys).is_ok());
    }

    #[test]
    fn a_lock_on_several_devices_is_all_or_nothing() {
        let locks = DeviceLocks::default();
        let _audio = locks
            .acquire("a", &[DeviceLocks::audio_key("hw:1,0")])
            .unwrap();
        let both = [
            DeviceLocks::video_key("/dev/video-x"),
            DeviceLocks::audio_key("hw:1,0"),
        ];
        assert!(locks.acquire("b", &both).is_err());
        assert!(locks.owner_of(&both[0]).is_none(), "nothing half-taken");
    }

    #[test]
    fn a_symlink_and_its_target_are_one_device() {
        let dir = std::env::temp_dir().join(format!("gammity-locks-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let node = dir.join("video0");
        std::fs::write(&node, b"").unwrap();
        let link = dir.join("by-id");
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&node, &link).unwrap();
        assert_eq!(
            DeviceLocks::video_key(&node.display().to_string()),
            DeviceLocks::video_key(&link.display().to_string())
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
