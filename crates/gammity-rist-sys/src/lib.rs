//! Minimal hand-written FFI bindings to librist 0.2 (only what `gammity-rist` uses).
//!
//! librist is built statically from `vendor/librist` by `build.rs` (see there), against the
//! crypto part of mbedTLS from `gammity-mbedtls-sys`. The declarations follow
//! `vendor/librist/include/librist/*.h`; the test module checks the structure layout and a
//! few constants against the C headers.
//!
//! Peer configurations are built by librist itself from a URL (`rist_parse_address2`) and
//! only passed back as opaque pointers, so their (versioned, large) structure is not mirrored
//! here. Statistics are read from the JSON librist renders (`stats_json`), so only the head of
//! `struct rist_stats` is declared.
//!
//! Everything here is a raw binding: the safe wrapper lives in `gammity-rist`.

#![allow(unsafe_code)] // FFI declarations only.
#![allow(non_camel_case_types)]

use libc::{FILE, c_char, c_int, c_void, size_t};

// Links libgammity_mbedcrypto.a, which librist's PSK encryption calls.
use gammity_mbedtls_sys as _;

/// `enum rist_profile`.
pub type rist_profile = c_int;
pub const RIST_PROFILE_SIMPLE: rist_profile = 0;
pub const RIST_PROFILE_MAIN: rist_profile = 1;
pub const RIST_PROFILE_ADVANCED: rist_profile = 2;

/// `enum rist_log_level`.
pub type rist_log_level = c_int;
pub const RIST_LOG_DISABLE: rist_log_level = -1;
pub const RIST_LOG_ERROR: rist_log_level = 3;
pub const RIST_LOG_WARN: rist_log_level = 4;
pub const RIST_LOG_NOTICE: rist_log_level = 5;
pub const RIST_LOG_INFO: rist_log_level = 6;
pub const RIST_LOG_DEBUG: rist_log_level = 7;

/// `enum rist_connection_status`.
pub type rist_connection_status = c_int;
pub const RIST_CONNECTION_ESTABLISHED: rist_connection_status = 0;
pub const RIST_CONNECTION_TIMED_OUT: rist_connection_status = 1;
pub const RIST_CLIENT_CONNECTED: rist_connection_status = 2;
pub const RIST_CLIENT_TIMED_OUT: rist_connection_status = 3;

/// `enum rist_stats_type`.
pub type rist_stats_type = c_int;
pub const RIST_STATS_SENDER_PEER: rist_stats_type = 0;
pub const RIST_STATS_RECEIVER_FLOW: rist_stats_type = 1;

/// Receiver flags of [`rist_data_block::flags`].
pub const RIST_DATA_FLAGS_DISCONTINUITY: u32 = 1 << 0;
pub const RIST_DATA_FLAGS_FLOW_BUFFER_START: u32 = 1 << 1;
pub const RIST_DATA_FLAGS_OVERFLOW: u32 = 1 << 2;

/// `LIBRIST_API_VERSION` of the vendored headers (4.13.0; meson writes the decimal digits
/// as a hex literal).
pub const LIBRIST_API_VERSION: usize = 0x41300;

/// Largest payload `rist_sender_data_write` accepts (`RIST_MAX_PACKET_SIZE - 32`).
pub const RIST_MAX_PAYLOAD: usize = 10_000 - 32;

/// `struct rist_ctx` (opaque).
#[repr(C)]
#[derive(Debug)]
pub struct rist_ctx {
    _private: [u8; 0],
}

/// `struct rist_peer` (opaque).
#[repr(C)]
#[derive(Debug)]
pub struct rist_peer {
    _private: [u8; 0],
}

/// `struct rist_peer_config` (opaque here: built and freed by librist).
#[repr(C)]
#[derive(Debug)]
pub struct rist_peer_config {
    _private: [u8; 0],
}

/// `struct rist_ref` (opaque).
#[repr(C)]
#[derive(Debug)]
pub struct rist_ref {
    _private: [u8; 0],
}

/// `struct rist_data_block`.
#[repr(C)]
#[derive(Debug)]
pub struct rist_data_block {
    pub payload: *const c_void,
    pub payload_len: size_t,
    pub ts_ntp: u64,
    pub virt_src_port: u16,
    pub virt_dst_port: u16,
    pub peer: *mut rist_peer,
    pub flow_id: u32,
    pub seq: u64,
    pub flags: u32,
    pub r#ref: *mut rist_ref,
}

/// Log callback of [`rist_logging_settings`].
pub type rist_log_cb = Option<
    unsafe extern "C" fn(arg: *mut c_void, level: rist_log_level, msg: *const c_char) -> c_int,
>;

/// `struct rist_logging_settings`. librist keeps a pointer to it for the life of the context.
#[repr(C)]
#[derive(Debug)]
pub struct rist_logging_settings {
    pub log_level: rist_log_level,
    pub log_cb: rist_log_cb,
    pub log_cb_arg: *mut c_void,
    pub log_socket: c_int,
    pub log_stream: *mut FILE,
}

/// The head of `struct rist_stats`: the rendered JSON, the version and the type. The union
/// that follows is not declared (only read through the JSON).
#[repr(C)]
#[derive(Debug)]
pub struct rist_stats {
    pub json_size: u32,
    pub stats_json: *mut c_char,
    pub version: u16,
    pub stats_type: rist_stats_type,
}

/// Statistics callback ([`rist_stats_callback_set`]); the receiver frees the container with
/// [`rist_stats_free`].
pub type rist_stats_cb =
    Option<unsafe extern "C" fn(arg: *mut c_void, stats: *const rist_stats) -> c_int>;

/// Connection status callback ([`rist_connection_status_callback_set`]).
pub type rist_connection_status_cb = Option<
    unsafe extern "C" fn(arg: *mut c_void, peer: *mut rist_peer, status: rist_connection_status),
>;

/// Connect callback of [`rist_auth_handler_set`]: a negative return refuses the peer.
pub type rist_auth_connect_cb = Option<
    unsafe extern "C" fn(
        arg: *mut c_void,
        conn_ip: *const c_char,
        conn_port: u16,
        local_ip: *const c_char,
        local_port: u16,
        peer: *mut rist_peer,
    ) -> c_int,
>;

/// Disconnect callback of [`rist_auth_handler_set`].
pub type rist_auth_disconnect_cb =
    Option<unsafe extern "C" fn(arg: *mut c_void, peer: *mut rist_peer) -> c_int>;

/// `librist_verifier_lookup_data_t`: what an SRP lookup callback fills in. `verifier`, `salt`
/// and the two ASCII strings must be allocated with `malloc` (librist frees them).
#[repr(C)]
#[derive(Debug)]
pub struct librist_verifier_lookup_data_t {
    pub verifier_len: size_t,
    pub verifier: *mut u8,
    pub salt_len: size_t,
    pub salt: *mut u8,
    pub default_ng: bool,
    pub n_modulus_ascii: *mut c_char,
    pub generator_ascii: *mut c_char,
}

/// `user_verifier_lookup_2_t`: called on librist's thread while a client authenticates. A
/// verifier length of 0 on return means the user is unknown. `hashversion` is the highest
/// verifier version the client can use (0 legacy, 1 correct); `generation` is a cache
/// counter the callback may set (0 = do not cache).
pub type user_verifier_lookup_2_t = Option<
    unsafe extern "C" fn(
        username: *mut c_char,
        lookup_data: *mut librist_verifier_lookup_data_t,
        hashversion: *mut c_int,
        generation: *mut u64,
        user_data: *mut c_void,
    ),
>;

/// `LIBRIST_SRP_NG_2048` of `librist_srp_ng_e`: the 2048-bit group librist uses by default.
pub const LIBRIST_SRP_NG_2048: c_int = 3;

unsafe extern "C" {
    pub fn rist_enable_eap_srp_2(
        peer: *mut rist_peer,
        username: *const c_char,
        password: *const c_char,
        lookup: user_verifier_lookup_2_t,
        userdata: *mut c_void,
    ) -> c_int;
    pub fn librist_get_ng_constants(
        ng_pair: c_int,
        n: *mut *const c_char,
        g: *mut *const c_char,
    ) -> c_int;
    pub fn librist_crypto_srp_create_verifier(
        n_hex: *const c_char,
        g_hex: *const c_char,
        username: *const c_char,
        password: *const c_char,
        bytes_s: *mut *mut u8,
        len_s: *mut size_t,
        bytes_v: *mut *mut u8,
        len_v: *mut size_t,
        correct: bool,
    ) -> c_int;
    /// `src/eap_wrap.c`: the SRP user name an authenticated peer logged in with, or NULL.
    pub fn gammity_rist_peer_srp_username(peer: *const rist_peer) -> *const c_char;
}

unsafe extern "C" {
    pub fn rist_receiver_create(
        ctx: *mut *mut rist_ctx,
        profile: rist_profile,
        logging_settings: *mut rist_logging_settings,
    ) -> c_int;
    pub fn rist_sender_create(
        ctx: *mut *mut rist_ctx,
        profile: rist_profile,
        flow_id: u32,
        logging_settings: *mut rist_logging_settings,
    ) -> c_int;
    pub fn rist_flow_id_create() -> u32;
    pub fn rist_parse_address2(url: *const c_char, config: *mut *mut rist_peer_config) -> c_int;
    pub fn rist_peer_config_free2(config: *mut *mut rist_peer_config) -> c_int;
    pub fn rist_peer_create(
        ctx: *mut rist_ctx,
        peer: *mut *mut rist_peer,
        config: *const rist_peer_config,
    ) -> c_int;
    pub fn rist_peer_destroy(ctx: *mut rist_ctx, peer: *mut rist_peer) -> c_int;
    pub fn rist_peer_get_id(peer: *const rist_peer) -> u32;
    pub fn rist_start(ctx: *mut rist_ctx) -> c_int;
    pub fn rist_destroy(ctx: *mut rist_ctx) -> c_int;
    pub fn rist_jitter_max_set(ctx: *mut rist_ctx, t: c_int) -> c_int;
    pub fn rist_receiver_set_output_fifo_size(ctx: *mut rist_ctx, desired_size: u32) -> c_int;
    pub fn rist_receiver_data_read2(
        ctx: *mut rist_ctx,
        block: *mut *mut rist_data_block,
        timeout: c_int,
    ) -> c_int;
    pub fn rist_receiver_data_block_free2(block: *mut *mut rist_data_block);
    pub fn rist_receiver_data_notify_fd_set(ctx: *mut rist_ctx, fd: c_int) -> c_int;
    pub fn rist_sender_data_write(ctx: *mut rist_ctx, block: *const rist_data_block) -> c_int;
    pub fn rist_stats_callback_set(
        ctx: *mut rist_ctx,
        interval_ms: c_int,
        cb: rist_stats_cb,
        arg: *mut c_void,
    ) -> c_int;
    pub fn rist_stats_free(stats: *const rist_stats) -> c_int;
    pub fn rist_connection_status_callback_set(
        ctx: *mut rist_ctx,
        cb: rist_connection_status_cb,
        arg: *mut c_void,
    ) -> c_int;
    pub fn rist_auth_handler_set(
        ctx: *mut rist_ctx,
        connect: rist_auth_connect_cb,
        disconnect: rist_auth_disconnect_cb,
        arg: *mut c_void,
    ) -> c_int;
    pub fn rist_logging_set_global(settings: *mut rist_logging_settings) -> c_int;
    pub fn librist_version() -> *const c_char;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{offset_of, size_of};

    unsafe extern "C" {
        fn gammity_rist_layout(what: c_int) -> size_t;
    }

    fn c(what: c_int) -> usize {
        // SAFETY: a pure function of the layout check object, no pointers involved.
        unsafe { gammity_rist_layout(what) }
    }

    #[test]
    fn layout_matches_the_c_headers() {
        assert_eq!(c(0), size_of::<rist_data_block>());
        assert_eq!(c(1), offset_of!(rist_data_block, payload_len));
        assert_eq!(c(2), offset_of!(rist_data_block, ts_ntp));
        assert_eq!(c(3), offset_of!(rist_data_block, virt_src_port));
        assert_eq!(c(4), offset_of!(rist_data_block, virt_dst_port));
        assert_eq!(c(5), offset_of!(rist_data_block, peer));
        assert_eq!(c(6), offset_of!(rist_data_block, flow_id));
        assert_eq!(c(7), offset_of!(rist_data_block, seq));
        assert_eq!(c(8), offset_of!(rist_data_block, flags));
        assert_eq!(c(9), offset_of!(rist_data_block, r#ref));
        assert_eq!(c(10), size_of::<rist_logging_settings>());
        assert_eq!(c(11), offset_of!(rist_logging_settings, log_cb));
        assert_eq!(c(12), offset_of!(rist_logging_settings, log_cb_arg));
        assert_eq!(c(13), offset_of!(rist_logging_settings, log_socket));
        assert_eq!(c(14), offset_of!(rist_logging_settings, log_stream));
        assert_eq!(c(15), offset_of!(rist_stats, stats_json));
        assert_eq!(c(16), offset_of!(rist_stats, version));
        assert_eq!(c(17), offset_of!(rist_stats, stats_type));
        assert_eq!(c(24), size_of::<librist_verifier_lookup_data_t>());
        assert_eq!(c(25), offset_of!(librist_verifier_lookup_data_t, verifier));
        assert_eq!(c(26), offset_of!(librist_verifier_lookup_data_t, salt_len));
        assert_eq!(
            c(27),
            offset_of!(librist_verifier_lookup_data_t, default_ng)
        );
        assert_eq!(
            c(28),
            offset_of!(librist_verifier_lookup_data_t, n_modulus_ascii)
        );
        assert_eq!(
            c(29),
            offset_of!(librist_verifier_lookup_data_t, generator_ascii)
        );
    }

    #[test]
    fn constants_match_the_c_headers() {
        assert_eq!(c(18), RIST_PROFILE_ADVANCED as usize);
        assert_eq!(c(30), LIBRIST_SRP_NG_2048 as usize);
        assert_eq!(c(19), RIST_CLIENT_TIMED_OUT as usize);
        assert_eq!(c(20), RIST_LOG_DEBUG as usize);
        assert_eq!(c(21), RIST_STATS_RECEIVER_FLOW as usize);
        assert_eq!(c(22), RIST_DATA_FLAGS_OVERFLOW as usize);
        assert_eq!(c(23), LIBRIST_API_VERSION);
    }

    #[test]
    fn library_reports_the_vendored_version() {
        // SAFETY: returns a pointer to a static NUL-terminated string.
        let v = unsafe { std::ffi::CStr::from_ptr(librist_version()) };
        assert_eq!(v.to_str().unwrap_or_default(), "v0.2.20");
    }
}
