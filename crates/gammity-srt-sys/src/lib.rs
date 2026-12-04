//! Minimal hand-written FFI bindings to libsrt 1.5 (only what `gammity-srt` uses).
//!
//! libsrt is built statically from `vendor/` by `build.rs` (see there), against the crypto part
//! of mbedTLS from `gammity-mbedtls-sys`; with the feature `srt-system` the system libsrt is linked instead. The
//! declarations follow `vendor/srt/srtcore/srt.h`; the test module checks the structure
//! layout and a few constants against the C headers.
//!
//! Everything here is a raw binding: the safe wrapper lives in `gammity-srt`.

#![allow(unsafe_code)] // FFI declarations only.
#![allow(non_camel_case_types)]

use libc::{c_char, c_int, c_void, sockaddr};

// Links libgammity_mbedcrypto.a, which libsrt's haicrypt calls.
use gammity_mbedtls_sys as _;

/// An SRT socket id.
pub type SRTSOCKET = i32;

/// Returned instead of a socket on failure.
pub const SRT_INVALID_SOCK: SRTSOCKET = -1;
/// Generic failure return value.
pub const SRT_ERROR: c_int = -1;

// Socket options (`SRT_SOCKOPT`), only the ones used.
pub const SRTO_SNDSYN: c_int = 1;
pub const SRTO_RCVSYN: c_int = 2;
pub const SRTO_UDP_SNDBUF: c_int = 8;
pub const SRTO_UDP_RCVBUF: c_int = 9;
pub const SRTO_REUSEADDR: c_int = 15;
/// `int64_t`, bytes per second; 0 = relative to the input rate, -1 = unlimited.
pub const SRTO_MAXBW: c_int = 16;
pub const SRTO_RCVDATA: c_int = 20;
/// `int64_t`, bytes per second; 0 = measure the input rate.
pub const SRTO_INPUTBW: c_int = 24;
/// `int`, percent (5 to 100) above the input rate for retransmissions.
pub const SRTO_OHEADBW: c_int = 25;
pub const SRTO_PASSPHRASE: c_int = 26;
pub const SRTO_PBKEYLEN: c_int = 27;
pub const SRTO_CONNTIMEO: c_int = 36;
pub const SRTO_RCVLATENCY: c_int = 43;
pub const SRTO_PEERLATENCY: c_int = 44;
pub const SRTO_STREAMID: c_int = 46;
pub const SRTO_PAYLOADSIZE: c_int = 49;
pub const SRTO_TRANSTYPE: c_int = 50;
pub const SRTO_ENFORCEDENCRYPTION: c_int = 53;
pub const SRTO_IPV6ONLY: c_int = 54;
pub const SRTO_PEERIDLETIMEO: c_int = 55;
/// `int`, set on a listener to accept group (bonded) connections.
pub const SRTO_GROUPCONNECT: c_int = 57;
/// `int`, ms: minimum link stability timeout of a backup group.
pub const SRTO_GROUPMINSTABLETIMEO: c_int = 58;
/// `int`, read-only: the group type a caller asks for, readable in the listen callback.
pub const SRTO_GROUPTYPE: c_int = 59;
/// String, packet filter configuration such as `fec,cols:10,rows:5`.
pub const SRTO_PACKETFILTER: c_int = 60;

/// Bit 30 of a socket id marks a socket group.
pub const SRTGROUP_MASK: SRTSOCKET = 1 << 30;

// Group types (`SRT_GROUP_TYPE`).
pub const SRT_GTYPE_UNDEFINED: c_int = 0;
pub const SRT_GTYPE_BROADCAST: c_int = 1;
pub const SRT_GTYPE_BACKUP: c_int = 2;

// Member states (`SRT_MEMBERSTATUS`).
pub const SRT_GST_PENDING: c_int = 0;
pub const SRT_GST_IDLE: c_int = 1;
pub const SRT_GST_RUNNING: c_int = 2;
pub const SRT_GST_BROKEN: c_int = 3;

/// `SRTT_LIVE` for `SRTO_TRANSTYPE`.
pub const SRTT_LIVE: c_int = 0;

// Socket states (`SRT_SOCKSTATUS`).
pub const SRTS_INIT: c_int = 1;
pub const SRTS_OPENED: c_int = 2;
pub const SRTS_LISTENING: c_int = 3;
pub const SRTS_CONNECTING: c_int = 4;
pub const SRTS_CONNECTED: c_int = 5;
pub const SRTS_BROKEN: c_int = 6;
pub const SRTS_CLOSING: c_int = 7;
pub const SRTS_CLOSED: c_int = 8;
pub const SRTS_NONEXIST: c_int = 9;

// Error codes (`SRT_ERRNO`), only the ones used.
pub const SRT_ENOSERVER: c_int = 1001;
pub const SRT_ECONNREJ: c_int = 1002;
pub const SRT_ECONNLOST: c_int = 2001;
pub const SRT_ENOCONN: c_int = 2002;
pub const SRT_EINVSOCK: c_int = 5004;
pub const SRT_ELARGEMSG: c_int = 5012;
pub const SRT_EASYNCSND: c_int = 6001;
pub const SRT_EASYNCRCV: c_int = 6002;
pub const SRT_ETIMEOUT: c_int = 6003;

// Reject reasons (`SRT_REJECT_REASON`) and the extended codes of `access_control.h`.
pub const SRT_REJ_UNKNOWN: c_int = 0;
pub const SRT_REJ_SYSTEM: c_int = 1;
pub const SRT_REJ_PEER: c_int = 2;
pub const SRT_REJ_RESOURCE: c_int = 3;
pub const SRT_REJ_ROGUE: c_int = 4;
pub const SRT_REJ_BACKLOG: c_int = 5;
pub const SRT_REJ_IPE: c_int = 6;
pub const SRT_REJ_CLOSE: c_int = 7;
pub const SRT_REJ_VERSION: c_int = 8;
pub const SRT_REJ_RDVCOOKIE: c_int = 9;
pub const SRT_REJ_BADSECRET: c_int = 10;
pub const SRT_REJ_UNSECURE: c_int = 11;
pub const SRT_REJ_MESSAGEAPI: c_int = 12;
pub const SRT_REJ_CONGESTION: c_int = 13;
pub const SRT_REJ_FILTER: c_int = 14;
pub const SRT_REJ_GROUP: c_int = 15;
pub const SRT_REJ_TIMEOUT: c_int = 16;
pub const SRT_REJ_CRYPTO: c_int = 17;
/// First "predefined" (HTTP-like) reject code: `1000 + status`.
pub const SRT_REJC_PREDEFINED: c_int = 1000;
pub const SRT_REJX_BAD_REQUEST: c_int = 1400;
pub const SRT_REJX_UNAUTHORIZED: c_int = 1401;
pub const SRT_REJX_OVERLOAD: c_int = 1402;
pub const SRT_REJX_FORBIDDEN: c_int = 1403;
pub const SRT_REJX_NOTFOUND: c_int = 1404;
/// First user-defined reject code.
pub const SRT_REJC_USERDEFINED: c_int = 2000;

// Epoll event flags (`SRT_EPOLL_OPT`) and container flags.
pub const SRT_EPOLL_IN: c_int = 0x1;
pub const SRT_EPOLL_OUT: c_int = 0x4;
pub const SRT_EPOLL_ERR: c_int = 0x8;
pub const SRT_EPOLL_ET: c_int = 1 << 31;
pub const SRT_EPOLL_ENABLE_EMPTY: i32 = 1;

// Log levels (syslog values) and log flags.
pub const LOG_CRIT: c_int = 2;
pub const LOG_ERR: c_int = 3;
pub const LOG_WARNING: c_int = 4;
pub const LOG_NOTICE: c_int = 5;
pub const SRT_LOGF_DISABLE_TIME: c_int = 1;
pub const SRT_LOGF_DISABLE_THREADNAME: c_int = 2;
pub const SRT_LOGF_DISABLE_SEVERITY: c_int = 4;
pub const SRT_LOGF_DISABLE_EOL: c_int = 8;

/// One event reported by `srt_epoll_uwait`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct SRT_EPOLL_EVENT {
    pub fd: SRTSOCKET,
    pub events: c_int,
}

/// Connection statistics (`SRT_TRACEBSTATS`, `struct CBytePerfMon` in srt.h).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
#[allow(non_snake_case)]
pub struct SRT_TRACEBSTATS {
    pub msTimeStamp: i64,
    pub pktSentTotal: i64,
    pub pktRecvTotal: i64,
    pub pktSndLossTotal: c_int,
    pub pktRcvLossTotal: c_int,
    pub pktRetransTotal: c_int,
    pub pktSentACKTotal: c_int,
    pub pktRecvACKTotal: c_int,
    pub pktSentNAKTotal: c_int,
    pub pktRecvNAKTotal: c_int,
    pub usSndDurationTotal: i64,
    pub pktSndDropTotal: c_int,
    pub pktRcvDropTotal: c_int,
    pub pktRcvUndecryptTotal: c_int,
    pub byteSentTotal: u64,
    pub byteRecvTotal: u64,
    pub byteRcvLossTotal: u64,
    pub byteRetransTotal: u64,
    pub byteSndDropTotal: u64,
    pub byteRcvDropTotal: u64,
    pub byteRcvUndecryptTotal: u64,
    pub pktSent: i64,
    pub pktRecv: i64,
    pub pktSndLoss: c_int,
    pub pktRcvLoss: c_int,
    pub pktRetrans: c_int,
    pub pktRcvRetrans: c_int,
    pub pktSentACK: c_int,
    pub pktRecvACK: c_int,
    pub pktSentNAK: c_int,
    pub pktRecvNAK: c_int,
    pub mbpsSendRate: f64,
    pub mbpsRecvRate: f64,
    pub usSndDuration: i64,
    pub pktReorderDistance: c_int,
    pub pktRcvAvgBelatedTime: f64,
    pub pktRcvBelated: i64,
    pub pktSndDrop: c_int,
    pub pktRcvDrop: c_int,
    pub pktRcvUndecrypt: c_int,
    pub byteSent: u64,
    pub byteRecv: u64,
    pub byteRcvLoss: u64,
    pub byteRetrans: u64,
    pub byteSndDrop: u64,
    pub byteRcvDrop: u64,
    pub byteRcvUndecrypt: u64,
    pub usPktSndPeriod: f64,
    pub pktFlowWindow: c_int,
    pub pktCongestionWindow: c_int,
    pub pktFlightSize: c_int,
    pub msRTT: f64,
    pub mbpsBandwidth: f64,
    pub byteAvailSndBuf: c_int,
    pub byteAvailRcvBuf: c_int,
    pub mbpsMaxBW: f64,
    pub byteMSS: c_int,
    pub pktSndBuf: c_int,
    pub byteSndBuf: c_int,
    pub msSndBuf: c_int,
    pub msSndTsbPdDelay: c_int,
    pub pktRcvBuf: c_int,
    pub byteRcvBuf: c_int,
    pub msRcvBuf: c_int,
    pub msRcvTsbPdDelay: c_int,
    pub pktSndFilterExtraTotal: c_int,
    pub pktRcvFilterExtraTotal: c_int,
    pub pktRcvFilterSupplyTotal: c_int,
    pub pktRcvFilterLossTotal: c_int,
    pub pktSndFilterExtra: c_int,
    pub pktRcvFilterExtra: c_int,
    pub pktRcvFilterSupply: c_int,
    pub pktRcvFilterLoss: c_int,
    pub pktReorderTolerance: c_int,
    pub pktSentUniqueTotal: i64,
    pub pktRecvUniqueTotal: i64,
    pub byteSentUniqueTotal: u64,
    pub byteRecvUniqueTotal: u64,
    pub pktSentUnique: i64,
    pub pktRecvUnique: i64,
    pub byteSentUnique: u64,
    pub byteRecvUnique: u64,
}

/// One member of a socket group (`SRT_SOCKGROUPDATA`), as reported by `srt_group_data`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct SRT_SOCKGROUPDATA {
    pub id: SRTSOCKET,
    pub peeraddr: libc::sockaddr_storage,
    /// `SRT_SOCKSTATUS`.
    pub sockstate: c_int,
    pub weight: u16,
    /// `SRT_MEMBERSTATUS`.
    pub memberstate: c_int,
    pub result: c_int,
    pub token: c_int,
}

/// One link to connect in a group (`SRT_SOCKGROUPCONFIG`), made by `srt_prepare_endpoint`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct SRT_SOCKGROUPCONFIG {
    pub id: SRTSOCKET,
    pub srcaddr: libc::sockaddr_storage,
    pub peeraddr: libc::sockaddr_storage,
    pub weight: u16,
    /// `SRT_SOCKOPT_CONFIG*`, per-link options; null for none.
    pub config: *mut c_void,
    pub errorcode: c_int,
    pub token: c_int,
}

impl std::fmt::Debug for SRT_SOCKGROUPDATA {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SRT_SOCKGROUPDATA")
            .field("id", &self.id)
            .field("sockstate", &self.sockstate)
            .field("weight", &self.weight)
            .field("memberstate", &self.memberstate)
            .field("result", &self.result)
            .field("token", &self.token)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for SRT_SOCKGROUPCONFIG {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SRT_SOCKGROUPCONFIG")
            .field("id", &self.id)
            .field("weight", &self.weight)
            .field("errorcode", &self.errorcode)
            .field("token", &self.token)
            .finish_non_exhaustive()
    }
}

/// Listener callback, called on a libsrt thread for every handshake on a listening socket
/// before it is accepted. Return 0 to continue, -1 to reject (set the reason with
/// `srt_setrejectreason` on `ns`).
pub type srt_listen_callback_fn = unsafe extern "C" fn(
    opaq: *mut c_void,
    ns: SRTSOCKET,
    hsversion: c_int,
    peeraddr: *const sockaddr,
    streamid: *const c_char,
) -> c_int;

/// Log handler, called on libsrt threads.
pub type SRT_LOG_HANDLER_FN = unsafe extern "C" fn(
    opaque: *mut c_void,
    level: c_int,
    file: *const c_char,
    line: c_int,
    area: *const c_char,
    message: *const c_char,
);

unsafe extern "C" {
    pub fn srt_startup() -> c_int;
    pub fn srt_cleanup() -> c_int;
    pub fn srt_getversion() -> u32;

    pub fn srt_create_socket() -> SRTSOCKET;
    pub fn srt_bind(u: SRTSOCKET, name: *const sockaddr, namelen: c_int) -> c_int;
    pub fn srt_listen(u: SRTSOCKET, backlog: c_int) -> c_int;
    pub fn srt_accept(u: SRTSOCKET, addr: *mut sockaddr, addrlen: *mut c_int) -> SRTSOCKET;
    pub fn srt_listen_callback(
        lsn: SRTSOCKET,
        hook_fn: srt_listen_callback_fn,
        hook_opaque: *mut c_void,
    ) -> c_int;
    pub fn srt_connect(u: SRTSOCKET, name: *const sockaddr, namelen: c_int) -> c_int;
    pub fn srt_close(u: SRTSOCKET) -> c_int;
    pub fn srt_getpeername(u: SRTSOCKET, name: *mut sockaddr, namelen: *mut c_int) -> c_int;
    pub fn srt_getsockname(u: SRTSOCKET, name: *mut sockaddr, namelen: *mut c_int) -> c_int;
    pub fn srt_getsockflag(
        u: SRTSOCKET,
        opt: c_int,
        optval: *mut c_void,
        optlen: *mut c_int,
    ) -> c_int;
    pub fn srt_setsockflag(u: SRTSOCKET, opt: c_int, optval: *const c_void, optlen: c_int)
    -> c_int;

    pub fn srt_sendmsg2(u: SRTSOCKET, buf: *const c_char, len: c_int, mctrl: *mut c_void) -> c_int;
    pub fn srt_recvmsg(u: SRTSOCKET, buf: *mut c_char, len: c_int) -> c_int;

    pub fn srt_getlasterror_str() -> *const c_char;
    pub fn srt_getlasterror(errno_loc: *mut c_int) -> c_int;
    pub fn srt_clearlasterror();

    pub fn srt_bstats(u: SRTSOCKET, perf: *mut SRT_TRACEBSTATS, clear: c_int) -> c_int;
    pub fn srt_getsockstate(u: SRTSOCKET) -> c_int;

    pub fn srt_epoll_create() -> c_int;
    pub fn srt_epoll_add_usock(eid: c_int, u: SRTSOCKET, events: *const c_int) -> c_int;
    pub fn srt_epoll_update_usock(eid: c_int, u: SRTSOCKET, events: *const c_int) -> c_int;
    pub fn srt_epoll_remove_usock(eid: c_int, u: SRTSOCKET) -> c_int;
    pub fn srt_epoll_uwait(
        eid: c_int,
        fds_set: *mut SRT_EPOLL_EVENT,
        fds_size: c_int,
        ms_timeout: i64,
    ) -> c_int;
    pub fn srt_epoll_set(eid: c_int, flags: i32) -> i32;
    pub fn srt_epoll_release(eid: c_int) -> c_int;

    pub fn srt_setloglevel(ll: c_int);
    pub fn srt_setloghandler(opaque: *mut c_void, handler: SRT_LOG_HANDLER_FN);
    pub fn srt_setlogflags(flags: c_int);

    pub fn srt_create_group(gtype: c_int) -> SRTSOCKET;
    pub fn srt_groupof(socket: SRTSOCKET) -> SRTSOCKET;
    pub fn srt_group_data(
        socketgroup: SRTSOCKET,
        output: *mut SRT_SOCKGROUPDATA,
        inoutlen: *mut libc::size_t,
    ) -> c_int;
    pub fn srt_prepare_endpoint(
        src: *const sockaddr,
        adr: *const sockaddr,
        namelen: c_int,
    ) -> SRT_SOCKGROUPCONFIG;
    pub fn srt_connect_group(
        group: SRTSOCKET,
        name: *mut SRT_SOCKGROUPCONFIG,
        arraysize: c_int,
    ) -> c_int;

    pub fn srt_getrejectreason(sock: SRTSOCKET) -> c_int;
    pub fn srt_setrejectreason(sock: SRTSOCKET, value: c_int) -> c_int;
    pub fn srt_rejectreason_str(id: c_int) -> *const c_char;
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::mem::{offset_of, size_of};

    use super::*;

    unsafe extern "C" {
        fn gammity_srt_layout(what: c_int) -> usize;
    }

    fn c(what: c_int) -> usize {
        // SAFETY: a pure function of `src/layout.c` without pointers.
        unsafe { gammity_srt_layout(what) }
    }

    #[test]
    fn layout_matches_the_c_headers() {
        assert_eq!(c(0), size_of::<SRT_TRACEBSTATS>());
        assert_eq!(c(1), offset_of!(SRT_TRACEBSTATS, pktRcvDropTotal));
        assert_eq!(c(2), offset_of!(SRT_TRACEBSTATS, pktRcvRetrans));
        assert_eq!(c(3), offset_of!(SRT_TRACEBSTATS, msRTT));
        assert_eq!(c(4), offset_of!(SRT_TRACEBSTATS, mbpsBandwidth));
        assert_eq!(c(5), offset_of!(SRT_TRACEBSTATS, pktSentUniqueTotal));
        assert_eq!(c(6), offset_of!(SRT_TRACEBSTATS, byteRecvUnique));
        assert_eq!(c(7), size_of::<SRT_EPOLL_EVENT>());
        assert_eq!(c(8), SRTO_PEERIDLETIMEO as usize);
        assert_eq!(c(9), SRTO_STREAMID as usize);
        assert_eq!(c(10), SRT_ECONNLOST as usize);
        assert_eq!(c(11), SRT_EASYNCRCV as usize);
        assert_eq!(c(12), SRT_REJ_BADSECRET as usize);
        assert_eq!(c(13), SRTS_NONEXIST as usize);
        assert_eq!(c(14), SRT_ENOSERVER as usize);
        assert_eq!(c(15), SRTO_MAXBW as usize);
        assert_eq!(c(16), SRTO_INPUTBW as usize);
        assert_eq!(c(17), SRTO_OHEADBW as usize);
        assert_eq!(c(18), SRTO_PACKETFILTER as usize);
        assert_eq!(c(19), size_of::<SRT_SOCKGROUPDATA>());
        assert_eq!(c(20), offset_of!(SRT_SOCKGROUPDATA, weight));
        assert_eq!(c(21), offset_of!(SRT_SOCKGROUPDATA, token));
        assert_eq!(c(22), size_of::<SRT_SOCKGROUPCONFIG>());
        assert_eq!(c(23), offset_of!(SRT_SOCKGROUPCONFIG, weight));
        assert_eq!(c(24), offset_of!(SRT_SOCKGROUPCONFIG, config));
        assert_eq!(c(25), offset_of!(SRT_SOCKGROUPCONFIG, token));
        assert_eq!(c(26), SRTO_GROUPCONNECT as usize);
        assert_eq!(c(27), SRTO_GROUPTYPE as usize);
        assert_eq!(c(28), SRT_GTYPE_BACKUP as usize);
        assert_eq!(c(29), SRT_GST_BROKEN as usize);
    }

    #[test]
    fn library_starts_and_reports_its_version() {
        // SAFETY: plain library calls without arguments.
        unsafe {
            assert!(srt_startup() >= 0);
            assert!(srt_getversion() >= 0x0001_0500);
        }
    }
}
