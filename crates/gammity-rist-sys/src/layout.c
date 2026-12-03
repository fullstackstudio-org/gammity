/*
 * Layout facts of the librist C API, compared against the hand-written Rust definitions by
 * a unit test of gammity-rist-sys (no bindgen in the build).
 */
#include <stddef.h>
#include <librist/librist.h>
#include <librist/version.h>
#include <librist/librist_srp.h>
#include "crypto/srp_constants.h"

size_t gammity_rist_layout(int what)
{
    switch (what) {
    case 0: return sizeof(struct rist_data_block);
    case 1: return offsetof(struct rist_data_block, payload_len);
    case 2: return offsetof(struct rist_data_block, ts_ntp);
    case 3: return offsetof(struct rist_data_block, virt_src_port);
    case 4: return offsetof(struct rist_data_block, virt_dst_port);
    case 5: return offsetof(struct rist_data_block, peer);
    case 6: return offsetof(struct rist_data_block, flow_id);
    case 7: return offsetof(struct rist_data_block, seq);
    case 8: return offsetof(struct rist_data_block, flags);
    case 9: return offsetof(struct rist_data_block, ref);
    case 10: return sizeof(struct rist_logging_settings);
    case 11: return offsetof(struct rist_logging_settings, log_cb);
    case 12: return offsetof(struct rist_logging_settings, log_cb_arg);
    case 13: return offsetof(struct rist_logging_settings, log_socket);
    case 14: return offsetof(struct rist_logging_settings, log_stream);
    case 15: return offsetof(struct rist_stats, stats_json);
    case 16: return offsetof(struct rist_stats, version);
    case 17: return offsetof(struct rist_stats, stats_type);
    case 18: return (size_t)RIST_PROFILE_ADVANCED;
    case 19: return (size_t)RIST_CLIENT_TIMED_OUT;
    case 20: return (size_t)RIST_LOG_DEBUG;
    case 21: return (size_t)RIST_STATS_RECEIVER_FLOW;
    case 22: return (size_t)RIST_DATA_FLAGS_OVERFLOW;
    case 23: return (size_t)LIBRIST_API_VERSION;
    case 24: return sizeof(librist_verifier_lookup_data_t);
    case 25: return offsetof(librist_verifier_lookup_data_t, verifier);
    case 26: return offsetof(librist_verifier_lookup_data_t, salt_len);
    case 27: return offsetof(librist_verifier_lookup_data_t, default_ng);
    case 28: return offsetof(librist_verifier_lookup_data_t, n_modulus_ascii);
    case 29: return offsetof(librist_verifier_lookup_data_t, generator_ascii);
    case 30: return (size_t)LIBRIST_SRP_NG_2048;
    default: return 0;
    }
}
