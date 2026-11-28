//! The only `unsafe` code of gammity-dvb: thin wrappers around `open`, `read` and the DVB
//! ioctls (Linux only). The constants and structures they use are in [`crate::uapi`].
//!
//! Every wrapper takes a borrowed descriptor and fully initialised Rust values, checks the
//! lengths the kernel relies on (DiSEqC at most 6 bytes, at most
//! [`DTV_IOCTL_MAX_MSGS`](crate::uapi::DTV_IOCTL_MAX_MSGS) properties) before the call, and
//! turns `-1` into the `errno` as [`io::Error`]. Descriptors are owned by [`OwnedFd`], so they
//! close on drop.

#![allow(unsafe_code)]

use std::{
    ffi::CStr,
    io,
    os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd},
};

use crate::modulator::digital_devices::uapi::{
    DVB_MOD_CHANNEL_SET, DVB_MOD_SET, DvbModChannelParams, DvbModParams,
};
use crate::uapi::{
    CA_GET_SLOT_INFO, CaSlotInfo, DMX_SET_BUFFER_SIZE, DMX_SET_PES_FILTER, DTV_IOCTL_MAX_MSGS,
    DmxPesFilterParams, DtvProperties, DtvProperty, DvbDiseqcMasterCmd, DvbFrontendInfo,
    FE_DISEQC_SEND_MASTER_CMD, FE_GET_INFO, FE_GET_PROPERTY, FE_READ_STATUS, FE_SET_PROPERTY,
};

/// The request type of `libc::ioctl`: `c_ulong` on glibc, `c_int` on musl.
#[cfg(target_env = "musl")]
type Request = libc::c_int;
#[cfg(not(target_env = "musl"))]
type Request = libc::c_ulong;

/// Converts an ioctl number to the libc request type. On musl the number is reinterpreted as
/// a signed int, exactly as the C macros do.
fn request(nr: u32) -> Request {
    #[allow(clippy::cast_possible_wrap, clippy::useless_conversion)]
    {
        nr as Request
    }
}

fn check(ret: libc::c_int) -> io::Result<libc::c_int> {
    if ret < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(ret)
    }
}

/// Opens a device node with `flags` (`O_CLOEXEC` is always added).
///
/// # Errors
///
/// The `errno` of `open`.
pub fn open(path: &CStr, flags: libc::c_int) -> io::Result<OwnedFd> {
    // SAFETY: `path` is a valid NUL-terminated string for the duration of the call; the
    // returned descriptor is new and owned by nobody else, so wrapping it in `OwnedFd` is
    // sound.
    unsafe {
        let fd = check(libc::open(path.as_ptr(), flags | libc::O_CLOEXEC))?;
        Ok(OwnedFd::from_raw_fd(fd))
    }
}

/// `read(2)` into `buf`.
///
/// # Errors
///
/// The `errno` of `read` (`EAGAIN` when nothing is there on a non-blocking descriptor,
/// `EOVERFLOW` after the DVR buffer overflowed).
pub fn read(fd: BorrowedFd<'_>, buf: &mut [u8]) -> io::Result<usize> {
    // SAFETY: `buf` is valid for writes of `buf.len()` bytes and outlives the call; `fd` is a
    // live descriptor borrowed for the call.
    let n = unsafe { libc::read(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
    if n < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(usize::try_from(n).unwrap_or(0))
    }
}

/// Registers a descriptor with the tokio reactor for readability. Must be called on a tokio
/// runtime.
///
/// # Errors
///
/// When the reactor refuses the descriptor.
pub fn register_readable(fd: OwnedFd) -> io::Result<tokio::io::unix::AsyncFd<OwnedFd>> {
    // SAFETY: an `OwnedFd` holds a valid, open descriptor that nothing else closes; its
    // `as_raw_fd` always returns that same descriptor, and it stays open until the `AsyncFd`
    // (which takes ownership) is dropped.
    let registered = unsafe {
        tokio::io::unix::AsyncFd::register_with_interest(fd, tokio::io::Interest::READABLE)
    };
    Ok(registered?)
}

/// An ioctl whose argument is an integer value (`_IO` with an int, enum or unsigned long).
///
/// # Errors
///
/// The `errno` of the ioctl.
pub fn ioctl_value(fd: BorrowedFd<'_>, nr: u32, value: libc::c_ulong) -> io::Result<()> {
    // SAFETY: the `_IO` requests used here (FE_SET_TONE, FE_SET_VOLTAGE, FE_DISEQC_SEND_BURST,
    // FE_ENABLE_HIGH_LNB_VOLTAGE, DMX_SET_BUFFER_SIZE, DMX_START, DMX_STOP, CA_RESET) take
    // their argument by value and never dereference it.
    check(unsafe { libc::ioctl(fd.as_raw_fd(), request(nr), value) }).map(|_| ())
}

/// `FE_GET_INFO`.
///
/// # Errors
///
/// The `errno` of the ioctl.
pub fn fe_get_info(fd: BorrowedFd<'_>) -> io::Result<DvbFrontendInfo> {
    let mut info = DvbFrontendInfo::default();
    // SAFETY: `info` is a properly sized and aligned `struct dvb_frontend_info` that the
    // kernel fills in; every bit pattern is a valid value of its integer fields.
    check(unsafe {
        libc::ioctl(
            fd.as_raw_fd(),
            request(FE_GET_INFO),
            std::ptr::from_mut(&mut info),
        )
    })?;
    Ok(info)
}

/// `FE_READ_STATUS`: the raw status bits.
///
/// # Errors
///
/// The `errno` of the ioctl.
pub fn fe_read_status(fd: BorrowedFd<'_>) -> io::Result<u32> {
    read_u32(fd, FE_READ_STATUS)
}

/// A `_IOR` ioctl that returns a `__u32` (`FE_READ_STATUS`, `FE_READ_BER`,
/// `FE_READ_UNCORRECTED_BLOCKS`).
///
/// # Errors
///
/// The `errno` of the ioctl.
pub fn read_u32(fd: BorrowedFd<'_>, nr: u32) -> io::Result<u32> {
    let mut value: u32 = 0;
    // SAFETY: `nr` is one of the 4-byte `_IOR` requests named above; the kernel writes 4
    // bytes into `value`, which is valid and aligned for them.
    check(unsafe { libc::ioctl(fd.as_raw_fd(), request(nr), std::ptr::from_mut(&mut value)) })?;
    Ok(value)
}

/// A `_IOR` ioctl that returns a `__u16` (`FE_READ_SIGNAL_STRENGTH`, `FE_READ_SNR`).
///
/// # Errors
///
/// The `errno` of the ioctl.
pub fn read_u16(fd: BorrowedFd<'_>, nr: u32) -> io::Result<u16> {
    let mut value: u16 = 0;
    // SAFETY: `nr` is one of the 2-byte `_IOR` requests named above; the kernel writes 2
    // bytes into `value`, which is valid and aligned for them.
    check(unsafe { libc::ioctl(fd.as_raw_fd(), request(nr), std::ptr::from_mut(&mut value)) })?;
    Ok(value)
}

fn properties(fd: BorrowedFd<'_>, nr: u32, props: &mut [DtvProperty]) -> io::Result<()> {
    if props.is_empty() || props.len() > DTV_IOCTL_MAX_MSGS {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a property call takes 1 to 64 properties",
        ));
    }
    let mut list = DtvProperties {
        num: u32::try_from(props.len()).unwrap_or(0),
        props: props.as_mut_ptr(),
    };
    // SAFETY: `list.props` points to `list.num` initialised `struct dtv_property` values
    // (packed, 76 bytes each) that stay borrowed mutably for the duration of the call; the
    // kernel reads `num` entries and, for FE_GET_PROPERTY, writes into their value unions.
    // Every bit pattern is valid for those byte arrays.
    check(unsafe { libc::ioctl(fd.as_raw_fd(), request(nr), std::ptr::from_mut(&mut list)) })?;
    Ok(())
}

/// `FE_SET_PROPERTY` with `props`.
///
/// # Errors
///
/// `InvalidInput` for an empty or too long list, else the `errno` of the ioctl.
pub fn fe_set_property(fd: BorrowedFd<'_>, props: &mut [DtvProperty]) -> io::Result<()> {
    properties(fd, FE_SET_PROPERTY, props)
}

/// `FE_GET_PROPERTY` into `props` (their `cmd` fields say what to read).
///
/// # Errors
///
/// `InvalidInput` for an empty or too long list, else the `errno` of the ioctl.
pub fn fe_get_property(fd: BorrowedFd<'_>, props: &mut [DtvProperty]) -> io::Result<()> {
    properties(fd, FE_GET_PROPERTY, props)
}

/// `write(2)` of `buf`; returns how many bytes the kernel accepted. Blocks while the device is
/// full (modulator cards pace the stream this way).
///
/// # Errors
///
/// The `errno` of `write`.
pub fn write(fd: BorrowedFd<'_>, buf: &[u8]) -> io::Result<usize> {
    // SAFETY: `buf` is valid for reads of `buf.len()` bytes for the duration of the call and
    // `fd` is a live descriptor borrowed for the call.
    let n = unsafe { libc::write(fd.as_raw_fd(), buf.as_ptr().cast(), buf.len()) };
    if n < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(usize::try_from(n).unwrap_or(0))
    }
}

/// `DVB_MOD_SET` of the Digital Devices modulator API.
///
/// # Errors
///
/// The `errno` of the ioctl.
pub fn dvb_mod_set(fd: BorrowedFd<'_>, params: &DvbModParams) -> io::Result<()> {
    let mut copy = *params;
    // SAFETY: `copy` is a valid `struct dvb_mod_params` (two `u32`, no padding) borrowed for
    // the call; the kernel reads it.
    check(unsafe {
        libc::ioctl(
            fd.as_raw_fd(),
            request(DVB_MOD_SET),
            std::ptr::from_mut(&mut copy),
        )
    })
    .map(|_| ())
}

/// `DVB_MOD_CHANNEL_SET` of the Digital Devices modulator API.
///
/// # Errors
///
/// The `errno` of the ioctl.
pub fn dvb_mod_channel_set(fd: BorrowedFd<'_>, params: &DvbModChannelParams) -> io::Result<()> {
    let mut copy = *params;
    // SAFETY: `copy` is a valid `struct dvb_mod_channel_params` whose padding is explicit
    // fields (so every byte is initialised), borrowed for the call; the kernel reads it.
    check(unsafe {
        libc::ioctl(
            fd.as_raw_fd(),
            request(DVB_MOD_CHANNEL_SET),
            std::ptr::from_mut(&mut copy),
        )
    })
    .map(|_| ())
}

/// `FE_DISEQC_SEND_MASTER_CMD`.
///
/// # Errors
///
/// `InvalidInput` unless the command has 3 to 6 bytes, else the `errno` of the ioctl.
pub fn fe_diseqc_send(fd: BorrowedFd<'_>, cmd: &DvbDiseqcMasterCmd) -> io::Result<()> {
    if !(3..=6).contains(&cmd.msg_len) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a DiSEqC command has 3 to 6 bytes",
        ));
    }
    let mut copy = *cmd;
    // SAFETY: `copy` is a valid `struct dvb_diseqc_master_cmd` with `msg_len <= 6`, so the
    // kernel reads only initialised bytes of `msg`; it is borrowed for the call.
    check(unsafe {
        libc::ioctl(
            fd.as_raw_fd(),
            request(FE_DISEQC_SEND_MASTER_CMD),
            std::ptr::from_mut(&mut copy),
        )
    })
    .map(|_| ())
}

/// `DMX_SET_PES_FILTER`.
///
/// # Errors
///
/// The `errno` of the ioctl.
pub fn dmx_set_pes_filter(fd: BorrowedFd<'_>, params: &DmxPesFilterParams) -> io::Result<()> {
    let mut copy = *params;
    // SAFETY: `copy` is a valid, initialised `struct dmx_pes_filter_params` (padding included,
    // it is a plain copy of a `Default`-built value) borrowed for the call; the kernel reads it.
    check(unsafe {
        libc::ioctl(
            fd.as_raw_fd(),
            request(DMX_SET_PES_FILTER),
            std::ptr::from_mut(&mut copy),
        )
    })
    .map(|_| ())
}

/// `DMX_SET_BUFFER_SIZE` in bytes.
///
/// # Errors
///
/// The `errno` of the ioctl.
pub fn dmx_set_buffer_size(fd: BorrowedFd<'_>, bytes: usize) -> io::Result<()> {
    ioctl_value(
        fd,
        DMX_SET_BUFFER_SIZE,
        libc::c_ulong::try_from(bytes).unwrap_or(libc::c_ulong::MAX),
    )
}

/// `CA_GET_SLOT_INFO` of slot `slot`.
///
/// # Errors
///
/// The `errno` of the ioctl.
pub fn ca_get_slot_info(fd: BorrowedFd<'_>, slot: i32) -> io::Result<CaSlotInfo> {
    let mut info = CaSlotInfo {
        num: slot,
        ..CaSlotInfo::default()
    };
    // SAFETY: `info` is a properly sized and aligned `struct ca_slot_info` (three 4-byte
    // integers, no padding) that the kernel reads `num` from and writes back; it outlives the
    // call.
    check(unsafe {
        libc::ioctl(
            fd.as_raw_fd(),
            request(CA_GET_SLOT_INFO),
            std::ptr::from_mut(&mut info),
        )
    })?;
    Ok(info)
}

/// Waits until `fd` is readable (`POLLIN`) or writable (`POLLOUT`, `write = true`), at most
/// `timeout_ms`; returns whether it is.
///
/// # Errors
///
/// The `errno` of `poll` (`EINTR` counts as "not ready").
pub fn poll_one(fd: BorrowedFd<'_>, write: bool, timeout_ms: i32) -> io::Result<bool> {
    let mut pfd = libc::pollfd {
        fd: fd.as_raw_fd(),
        events: if write { libc::POLLOUT } else { libc::POLLIN },
        revents: 0,
    };
    // SAFETY: `pfd` is one valid `struct pollfd` that outlives the call; the count is 1.
    let n = unsafe { libc::poll(std::ptr::from_mut(&mut pfd), 1, timeout_ms) };
    if n < 0 {
        let err = io::Error::last_os_error();
        return if err.kind() == io::ErrorKind::Interrupted {
            Ok(false)
        } else {
            Err(err)
        };
    }
    if pfd.revents & (libc::POLLERR | libc::POLLNVAL) != 0 {
        return Err(io::Error::other("the device reported an error"));
    }
    Ok(n > 0 && pfd.revents & (libc::POLLIN | libc::POLLOUT | libc::POLLHUP) != 0)
}

/// `dup(2)`: a second descriptor of the same open file.
///
/// # Errors
///
/// The `errno` of `fcntl`.
pub fn dup(fd: BorrowedFd<'_>) -> io::Result<OwnedFd> {
    fd.try_clone_to_owned()
}

#[cfg(test)]
mod tests {
    use std::os::fd::AsFd;

    use super::*;

    #[test]
    fn opening_a_missing_node_reports_not_found() {
        let err = open(c"/dev/dvb/adapter63/frontend63", libc::O_RDWR).unwrap_err();
        assert_eq!(err.raw_os_error(), Some(libc::ENOENT));
    }

    #[test]
    fn dvb_ioctls_on_a_non_dvb_node_fail_cleanly() {
        // /dev/null answers every ioctl with ENOTTY: the wrappers must turn that into errors
        // and never touch memory they were not given.
        let fd = open(c"/dev/null", libc::O_RDWR).unwrap();
        assert!(fe_get_info(fd.as_fd()).is_err());
        assert!(fe_read_status(fd.as_fd()).is_err());
        let mut props = [DtvProperty::query(crate::uapi::DTV_ENUM_DELSYS)];
        assert!(fe_get_property(fd.as_fd(), &mut props).is_err());
        assert!(dmx_set_pes_filter(fd.as_fd(), &DmxPesFilterParams::ts_tap(0x2000)).is_err());
        assert!(dmx_set_buffer_size(fd.as_fd(), 4 << 20).is_err());
        let cmd = DvbDiseqcMasterCmd::new(&[0xE0, 0x10, 0x38, 0xF0]).unwrap();
        assert!(fe_diseqc_send(fd.as_fd(), &cmd).is_err());
    }

    #[test]
    fn length_checks_come_before_the_call() {
        let fd = open(c"/dev/null", libc::O_RDWR).unwrap();
        let err = fe_set_property(fd.as_fd(), &mut []).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        let mut many = vec![DtvProperty::query(0); DTV_IOCTL_MAX_MSGS + 1];
        let err = fe_set_property(fd.as_fd(), &mut many).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        let bad = DvbDiseqcMasterCmd {
            msg: [0; 6],
            msg_len: 7,
        };
        let err = fe_diseqc_send(fd.as_fd(), &bad).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn reads_come_through() {
        let fd = open(c"/dev/zero", libc::O_RDONLY).unwrap();
        let mut buf = [1u8; 64];
        assert_eq!(read(fd.as_fd(), &mut buf).unwrap(), 64);
        assert!(buf.iter().all(|b| *b == 0));
    }
}
