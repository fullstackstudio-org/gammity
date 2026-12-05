//! Default values and the matching "is this the default" predicates used by
//! `skip_serializing_if`, so a serialized config omits everything that equals its default.

/// Generate `get()` (the default) and `is()` (equals the default) for one field.
macro_rules! default_value {
    ($name:ident: $ty:ty = $val:expr) => {
        pub(crate) mod $name {
            #[allow(unused_imports)]
            use super::*;

            pub(crate) fn get() -> $ty {
                $val
            }

            pub(crate) fn is(v: &$ty) -> bool {
                *v == $val
            }

            /// Record the default in the JSON schema (`skip_serializing_if` hides it otherwise).
            pub(crate) fn schema(schema: &mut schemars::Schema) {
                schema.insert("default".to_owned(), serde_json::json!($val));
            }
        }
    };
}

#[allow(unused_imports)]
use crate::model::{FailOn, ListenerRole};

pub(crate) fn is_default<T: Default + PartialEq>(v: &T) -> bool {
    *v == T::default()
}

/// Record `T::default()` as the schema default of a field.
pub(crate) fn default_schema<T: Default + serde::Serialize>(schema: &mut schemars::Schema) {
    if let Ok(value) = serde_json::to_value(T::default()) {
        schema.insert("default".to_owned(), value);
    }
}

pub(crate) fn is_false(v: &bool) -> bool {
    !*v
}

pub(crate) fn is_zero_u16(v: &u16) -> bool {
    *v == 0
}

// settings
default_value!(flush_ms: u32 = 5);
default_value!(udp_flush_ms: u32 = 4);
default_value!(udp_read_ms: u32 = 10);
default_value!(http_flush_ms: u32 = 20);
default_value!(source_bus_chunks: u32 = 512);
default_value!(stream_bus_chunks: u32 = 1024);
default_value!(preview_concurrency: u32 = 2);
default_value!(ocr_threads: u32 = 1);
default_value!(yes: bool = true);
default_value!(tls_expiry_days: u32 = 14);
default_value!(tr101290_p1_threshold: u32 = 1);
default_value!(tr101290_p2_threshold: u32 = 10);
default_value!(tr101290_p3_threshold: u32 = 0);
default_value!(session_retention_days: u32 = 90);
default_value!(media_max_video_mb: u32 = 500);
default_value!(audit_retention_days: u32 = 365);
default_value!(config_history_keep: u32 = 50);

// http
default_value!(listener_roles: Vec<ListenerRole> = vec![ListenerRole::Api, ListenerRole::Ui, ListenerRole::Play]);

// auth
default_value!(session_ttl_s: u32 = 43_200);
default_value!(login_rate_limit: u32 = 5);
default_value!(remember_days: u32 = 30);
default_value!(auth_timeout_ms: u32 = 2000);
default_value!(auth_cache_s: u32 = 30);
default_value!(auth_deny_cache_s: u32 = 5);
default_value!(auth_max_concurrency: u32 = 32);
default_value!(token_leeway_s: u32 = 30);
default_value!(signed_recheck_s: u32 = 60);
default_value!(notice_s: u32 = 300);

// logging
default_value!(ring_size: u32 = 2000);
default_value!(log_max_size_mb: u32 = 50);
default_value!(log_keep: u32 = 5);
default_value!(log_max_age_days: u32 = 14);
default_value!(log_path: String = "/var/log/gammity/gammity.log".to_owned());
default_value!(syslog_app_name: String = "gammity".to_owned());

// transcoding
default_value!(transcode_max_processes: u32 = 8);
default_value!(transcode_nice: u32 = 5);
default_value!(transcode_start_grace_s: u32 = 30);
default_value!(transcode_max_concurrent_starts: u32 = 4);

// scte35
default_value!(scte35_pid: u16 = 500);

// monitoring
default_value!(monitoring_interval_s: u32 = 10);
default_value!(zabbix_interval_s: u32 = 60);
default_value!(monitoring_timeout_s: u32 = 5);
default_value!(webhook_retries: u32 = 5);
default_value!(webhook_queue: u32 = 1000);
default_value!(alert_cooldown_s: u32 = 0);
default_value!(alert_group_s: u32 = 0);
default_value!(rule_for_s: u32 = 60);
default_value!(rule_clear_s: u32 = 15);
default_value!(rule_repeat_s: u32 = 0);

// epg
default_value!(epg_refresh_s: u32 = 21_600);
default_value!(epg_timeout_s: u32 = 60);
default_value!(epg_export_days: u32 = 7);
default_value!(epg_write_interval_s: u32 = 60);

// stream
default_value!(on_demand_idle_s: u32 = 30);
default_value!(failover_down_after_s: u32 = 5);
default_value!(failover_return_after_s: u32 = 10);
default_value!(failover_start_delay_s: u32 = 5);
default_value!(fail_on: Vec<FailOn> = vec![FailOn::NoData, FailOn::NoPsi]);
default_value!(failover_warm_grace_s: u32 = 10);
default_value!(failover_low_bitrate_percent: u8 = 50);
default_value!(failover_low_bitrate_s: u32 = 3);
default_value!(failover_switch_settle_ms: u32 = 300);
default_value!(failover_switch_max_wait_s: u32 = 10);

// align
default_value!(align_min_s: u32 = 2);
default_value!(align_max_s: u32 = 30);
default_value!(align_max_bitrate_mbps: u32 = 20);
default_value!(align_tolerance_ms: u32 = 100);
default_value!(align_slew_ppm: u32 = 200);
default_value!(align_raise_after_s: u32 = 60);
default_value!(align_memory_mb: u32 = 1024);

// inputs
default_value!(udp_port: u16 = 1234);
default_value!(http_connect_timeout_s: u32 = 10);
default_value!(http_reconnect_delay_s: u32 = 2);
default_value!(hls_segment_timeout_s: u32 = 10);
default_value!(hls_live_edge_segments: u32 = 3);
default_value!(srt_latency_ms: u32 = 120);
default_value!(srt_connect_timeout_s: u32 = 5);
default_value!(rist_buffer_ms: u32 = 1000);
default_value!(srt_shared_port: u16 = 8891);
default_value!(rtsp_connect_timeout_s: u32 = 5);
default_value!(stable_delay_s: u32 = 15);
default_value!(stable_hold_s: u32 = 5);
default_value!(stable_max_bitrate_mbps: u32 = 20);

// rtmp
default_value!(rtmp_app: String = "live".to_owned());
default_value!(rtmp_max_connections: u32 = 256);
default_value!(rtmp_max_connections_per_ip: u32 = 16);
default_value!(rtmp_reconnect_s: u32 = 5);
default_value!(rtsp_max_connections: u32 = 256);
default_value!(rtsp_max_connections_per_ip: u32 = 16);
default_value!(rtsp_udp_port_min: u16 = 30000);
default_value!(rtsp_udp_port_max: u16 = 30999);
default_value!(rtsp_session_timeout_s: u32 = 60);
default_value!(webrtc_listen: std::net::SocketAddr = std::net::SocketAddr::from(([0, 0, 0, 0], 8189)));
default_value!(webrtc_max_sessions: u32 = 512);
default_value!(webrtc_max_sessions_per_ip: u32 = 16);
default_value!(webrtc_credential_ttl_s: u32 = 86_400);
default_value!(image_width: u32 = 1280);
default_value!(image_height: u32 = 720);
default_value!(image_fps: u32 = 25);
default_value!(image_video_bitrate_kbps: u32 = 300);

// dvr
default_value!(dvr_segment_s: u32 = 6);
default_value!(dvr_min_free_gb: u32 = 5);
default_value!(dvr_max_clip_h: u32 = 6);
default_value!(programme_retention_h: u32 = 168);
default_value!(dvr_max_event_h: u32 = 6);
default_value!(dvr_max_exports: u32 = 4);

// softcam
default_value!(softcam_timeout_s: u32 = 8);
default_value!(softcam_ecm_timeout_ms: u32 = 3000);
default_value!(softcam_max_ecm_per_s: u32 = 50);
default_value!(softcam_reconnect_delay_s: u32 = 5);

// cas
default_value!(cas_cp_s: u32 = 10);
default_value!(cas_protocol_version: u8 = 3);
default_value!(cas_timeout_s: u32 = 5);
default_value!(cas_emm_max_kbps: u32 = 100);

// outputs
default_value!(udp_ttl: u8 = 32);
default_value!(udp_packets_per_datagram: u8 = 7);
default_value!(udp_ts_size: u16 = 188);
default_value!(segment_s: u32 = 4);
default_value!(segmented_idle_s: u32 = 120);
default_value!(hls_window: u32 = 5);
default_value!(hls_rotate_s: u32 = 3600);
default_value!(push_timeout_s: u32 = 10);
default_value!(push_retries: u32 = 3);
default_value!(push_queue: u32 = 64);
default_value!(push_sigv4_service: String = "s3".to_owned());
default_value!(drm_content_id: String = "{stream}".to_owned());
default_value!(drm_timeout_s: u32 = 10);
default_value!(drm_retries: u32 = 2);
default_value!(drm_max_stale_s: u32 = 600);
default_value!(widevine_track_type: String = "SD".to_owned());
default_value!(http_push_method: crate::model::PushMethod = crate::model::PushMethod::Post);
default_value!(hls_part_ms: u32 = 500);
default_value!(preview_interval_s: u32 = 30);
default_value!(preview_cache_s: u32 = 10);
default_value!(preview_width: u32 = 480);
default_value!(preview_quality: u8 = 5);

// hooks
default_value!(hook_timeout_ms: u32 = 3000);
default_value!(epg_hook_timeout_ms: u32 = 30_000);
default_value!(hook_max_stale_s: u32 = 300);
default_value!(hook_scripts_dir: String = "/etc/gammity/hooks.d".to_owned());
default_value!(session_hook_timeout_ms: u32 = 10_000);
default_value!(session_hook_batch_max: u32 = 200);
default_value!(session_hook_batch_ms: u32 = 1000);
default_value!(session_hook_spool_mb: u32 = 64);
default_value!(session_hook_max_age_s: u32 = 86_400);
default_value!(hook_quick_timeout_ms: u32 = 1000);
default_value!(hook_redirect_timeout_ms: u32 = 500);
default_value!(select_refresh_s: u32 = 60);
default_value!(scte35_max_break_s: u32 = 600);
default_value!(provisioning_refresh_s: u32 = 3600);
default_value!(provisioning_max_missing_pct: u32 = 20);
default_value!(provisioning_max_channels: u32 = 5000);

// multiplexes
default_value!(mux_delay_ms: u32 = 250);
default_value!(mux_pid_start: u16 = 256);
default_value!(mux_pid_block: u16 = 16);
default_value!(mux_nit_interval_ms: u32 = 2000);
default_value!(mux_eit_max_kbps: u32 = 500);

pub(crate) fn is_zero_u8(v: &u8) -> bool {
    *v == 0
}

// processing
default_value!(pat_interval_ms: u32 = 100);
default_value!(pmt_interval_ms: u32 = 100);
default_value!(sdt_interval_ms: u32 = 500);
