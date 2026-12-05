//! The route -> role matrix of the API, in one place.
//!
//! Every API route needs one [`Level`]. Routes in [`MATRIX`] get theirs explicitly; any other
//! route falls back to [`Level::Read`] for safe methods (GET, HEAD, OPTIONS) and
//! [`Level::Admin`] for everything else, so a route added later is never more open than
//! intended.
//!
//! | Level     | admin | operator | observer | stream |
//! |-----------|:-----:|:--------:|:--------:|:------:|
//! | `Public`  |  yes  |   yes    |   yes    |  yes   |
//! | `Read`    |  yes  |   yes    |   yes    |   no   |
//! | `Operate` |  yes  |   yes    |    no    |   no   |
//! | `Admin`   |  yes  |    no    |    no    |   no   |

use axum::http::Method;
use gammity_config::model::Role;

/// What a route requires.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// No authentication (the handler may still look at the caller).
    Public,
    /// Any dashboard role: admin, operator, observer.
    Read,
    /// Stream actions: admin and operator.
    Operate,
    /// Config and user changes: admin only.
    Admin,
}

/// Which methods an entry of the matrix applies to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum On {
    Any,
    Get,
    Post,
    Put,
    Patch,
    Delete,
}

impl On {
    fn matches(self, method: &Method) -> bool {
        match self {
            Self::Any => true,
            Self::Get => method == Method::GET || method == Method::HEAD,
            Self::Post => method == Method::POST,
            Self::Put => method == Method::PUT,
            Self::Patch => method == Method::PATCH,
            Self::Delete => method == Method::DELETE,
        }
    }
}

/// Explicit levels; `*` matches exactly one path segment. Paths are relative to `/api/v1`.
const MATRIX: &[(On, &str, Level)] = &[
    (On::Any, "/health", Level::Public),
    (On::Post, "/auth/login", Level::Public),
    (On::Post, "/auth/logout", Level::Public),
    (On::Get, "/auth/me", Level::Public),
    // What the login page offers ("Keep me signed in").
    (On::Get, "/auth/options", Level::Public),
    // The own signed-in devices (remembered logins): any dashboard user, sessions only
    // (checked by the handlers). Signing out is no config write.
    (On::Get, "/auth/devices", Level::Read),
    (On::Delete, "/auth/devices", Level::Read),
    (On::Delete, "/auth/devices/*", Level::Read),
    // Prometheus (served at the root, not under /api/v1): any dashboard role or API token.
    (On::Get, "/metrics", Level::Read),
    // Any logged-in dashboard user changes their own password (the handler refuses
    // everything but a session).
    (On::Post, "/auth/password", Level::Read),
    // Two-factor authentication of the own account (sessions only, checked by the handlers).
    (On::Post, "/auth/2fa/setup", Level::Read),
    (On::Post, "/auth/2fa/confirm", Level::Read),
    (On::Post, "/auth/2fa/disable", Level::Read),
    // Stream actions. Enable/disable write `enabled` back to the file but count as stream
    // actions, like restart.
    (On::Post, "/streams/*/restart", Level::Operate),
    // Clearing the TR 101 290 counters of a stream changes no config, like a restart.
    (On::Post, "/streams/*/tr101290/reset", Level::Operate),
    (On::Post, "/streams/*/input", Level::Operate),
    // Inserting an SCTE-35 cue (an ad break now) is a stream action; reading the cues is for
    // every dashboard role through the default.
    (On::Post, "/streams/*/scte35", Level::Operate),
    (On::Post, "/streams/*/enable", Level::Operate),
    (On::Post, "/streams/*/disable", Level::Operate),
    // The same stream actions (start, stop, restart) on any node of the cluster, from the
    // cluster-wide stream list; the other node runs its own route over the cluster link.
    (On::Post, "/cluster/nodes/*/streams/*/*", Level::Operate),
    // The picture of a stream: uploading or removing it writes `image` back to the file but
    // counts as a stream action, like enable/disable.
    (On::Post, "/streams/*/image", Level::Operate),
    (On::Delete, "/streams/*/image", Level::Operate),
    // The media library (fallback pictures and videos): uploading, renaming and deleting a file
    // are operator actions; reading the list and the thumbnails is for every dashboard role.
    (On::Post, "/media", Level::Operate),
    (On::Patch, "/media/*", Level::Operate),
    (On::Delete, "/media/*", Level::Operate),
    // Making a variant of a library file (ffmpeg in the background) is an operator action too.
    (On::Post, "/media/*/variants", Level::Operate),
    // Replacing the stored file of a library item keeps its id and name: an operator action.
    (On::Put, "/media/*/file", Level::Operate),
    // Multiplex actions, like the stream ones. Creating, replacing, patching and deleting a
    // multiplex is admin through the default for mutating methods.
    (On::Post, "/multiplexes/*/restart", Level::Operate),
    (On::Post, "/multiplexes/*/enable", Level::Operate),
    (On::Post, "/multiplexes/*/disable", Level::Operate),
    // Catch-up URLs of an archive, signed when its policy needs a token: a signed URL admits
    // whoever holds it, so building one is an operator action.
    (On::Post, "/streams/*/dvr/urls", Level::Operate),
    (On::Delete, "/sessions/*", Level::Operate),
    // Disconnecting an RTMP publisher is a session action; it may reconnect.
    (On::Delete, "/rtmp/publishers/*", Level::Operate),
    // Ending a pull of a link peer is a session action; the peer may pull again. Reading the
    // peers and their pulls (`GET /link`) is for every dashboard role, like `GET /sessions`.
    (On::Delete, "/link/sessions/*", Level::Operate),
    // Bulk actions: the route needs an operator; the actions that edit the config beyond
    // turning streams and multiplexes on or off check for an admin themselves
    // (`routes::bulk`). The dry runs follow the write they simulate.
    (On::Post, "/bulk/*", Level::Operate),
    (On::Post, "/bulk/*/plan", Level::Operate),
    // Session statistics: the summary holds numbers only (every dashboard role); the raw
    // records and their CSV export hold client IP addresses and User-Agents, so they are for
    // operators and admins.
    (On::Get, "/stats/sessions", Level::Operate),
    (On::Get, "/stats/export.csv", Level::Operate),
    (On::Get, "/stats/summary", Level::Read),
    // The audit log names users and client addresses and shows what was changed: admins only.
    (On::Get, "/audit", Level::Admin),
    // Starting an update of the server (AD-73): admins only, like the config.
    (On::Post, "/system/update", Level::Admin),
    // The Optimize page: every dashboard role reads the report (the default for GET); reading the
    // host again also runs the ffmpeg and GPU probe, so it is an operator action.
    (On::Post, "/system/optimize/refresh", Level::Operate),
    // Listing capture devices (AD-74) opens them and starts ffmpeg: administrators only, like
    // the input probe.
    (On::Get, "/capture/devices", Level::Admin),
    (On::Post, "/epg/sources/*/refresh", Level::Operate),
    // Changing a burned-in text of a transcoder while it runs (nothing is written to the
    // config); the logo files (`PUT` and `DELETE /transcoding/overlays/*`) are admin through
    // the default for mutating methods, like the config that names them.
    (On::Put, "/transcoders/*/burn/*", Level::Operate),
    // The same for the transcoder of a stream that is transcoded inline (AD-75).
    (On::Put, "/streams/*/transcode/burn/*", Level::Operate),
    // DVB adapters: reading is for every dashboard role; a restart interrupts reception (the
    // streams on the adapter see no data meanwhile), so it is an admin action, like the
    // changes of the adapter config (`POST /adapters`, `PUT` and `DELETE /adapters/*`, which
    // are admin through the default for mutating methods).
    (On::Get, "/adapters", Level::Read),
    (On::Get, "/adapters/devices", Level::Read),
    (On::Get, "/adapters/*", Level::Read),
    (On::Get, "/adapters/*/services", Level::Read),
    (On::Post, "/adapters/*/restart", Level::Admin),
    // Packet captures: the records are for every dashboard role (the default for GET); the file
    // is stream content, like `GET /streams/*/capture`, so downloading it needs an operator.
    (On::Get, "/captures/*/download", Level::Operate),
    (On::Post, "/captures", Level::Operate),
    (On::Post, "/captures/*/stop", Level::Operate),
    (On::Delete, "/captures/*", Level::Operate),
    // Saved scan results: every dashboard role reads them; removing one is an operator action
    // (it deletes a file under `<data_dir>/scans`, nothing in the config).
    (On::Delete, "/scans/*", Level::Operate),
    // Softcams: reading is for every dashboard role; a reconnect is a stream action (it
    // interrupts descrambling briefly, like a stream restart). Softcam settings change through
    // `PUT /config` (admin).
    (On::Get, "/softcams", Level::Read),
    (On::Post, "/softcams/*/reconnect", Level::Operate),
    // Simulcrypt CA systems: reading is for every dashboard role; `cas[]` changes through
    // `PUT /config` (admin).
    (On::Get, "/cas", Level::Read),
    (On::Get, "/cas/*", Level::Read),
    // Monitoring exporters: their state shows delivery errors of the receivers, and a test
    // sends a message to an outside system; both are for admins, like the exporters' config.
    (On::Get, "/monitoring", Level::Admin),
    // Hooks: the status names the hosts of the endpoints' errors and what scripts run as, and a
    // test calls an address of the body (or runs a script); both are for admins.
    (On::Get, "/hooks", Level::Admin),
    (On::Post, "/hooks/test", Level::Admin),
    (On::Post, "/monitoring/exporters/*/test", Level::Admin),
    // DRM key providers (AD-67): their errors name the key servers, and a test asks one for a
    // content key with the stored credentials; both are for admins, like `drm` in the config.
    (On::Get, "/drm/providers", Level::Admin),
    (On::Post, "/drm/providers/*/test", Level::Admin),
    // "Save & test" and probes (task 18.5): they take secrets and open connections to the
    // addresses of the body, so they are for admins (the POST default; listed to say so). They
    // change nothing and share one rate limit.
    (On::Post, "/softcams/test", Level::Admin),
    (On::Post, "/epg/sources/test", Level::Admin),
    (On::Post, "/auth/backends/test", Level::Admin),
    (On::Post, "/link/peers/test", Level::Admin),
    (On::Post, "/link/upstreams/test", Level::Admin),
    (On::Post, "/monitoring/test", Level::Admin),
    (On::Post, "/inputs/probe", Level::Admin),
    (On::Post, "/outputs/test", Level::Admin),
    // A piece of the stream as a file: stream content, so operators and admins only.
    (On::Get, "/streams/*/capture", Level::Operate),
    // The addresses of this machine's network interfaces.
    (On::Get, "/system/interfaces", Level::Operate),
    // Config and users. Validation is admin-only as well: only admins edit the config.
    // `PUT /config`, stream create/replace/patch/delete and user changes are admin through
    // the default for mutating methods. So are the dry runs of those writes
    // (`POST /config/plan`, `POST /streams/*/plan`, `/multiplexes/*/plan`, `/adapters/*/plan`):
    // a plan needs the role of the write it simulates.
    (On::Post, "/config/reload", Level::Admin),
    // Cluster alignment: asking the decider to move the group target changes what the
    // servers send to their viewers, but nothing in the config: an operator's action. Reading
    // is for every dashboard role (the default for GET).
    (On::Post, "/streams/*/align/retarget", Level::Operate),
    (On::Post, "/cluster/align/retarget", Level::Operate),
    // TLS certificates and the listener change that waits for confirmation: admins only
    // (reads included: paths of key files, the confirmation token).
    (On::Get, "/tls", Level::Admin),
    (On::Any, "/tls/*", Level::Admin),
    (On::Any, "/tls/acme/*", Level::Admin),
    (On::Get, "/config/listeners/pending", Level::Admin),
    (On::Post, "/config/listeners/confirm", Level::Admin),
    (On::Post, "/config/validate", Level::Admin),
    // Config versions hold secrets as the config file does and restoring one changes the
    // config: admins only, reading included (GET would default to every dashboard role).
    (On::Get, "/config/history", Level::Admin),
    (On::Get, "/config/history/*", Level::Admin),
    (On::Get, "/config/history/*/diff", Level::Admin),
    (On::Post, "/config/history/*/plan", Level::Admin),
    (On::Post, "/config/history/*/restore", Level::Admin),
    // Converting another platform's config writes nothing, but the body and the answer are
    // a whole config with its secrets: admin only, like editing the config.
    (On::Post, "/import/*", Level::Admin),
    // The shared config of the cluster is config (redacted): admins only.
    (On::Get, "/cluster/shared", Level::Admin),
    // Join codes and secret rotation (task 18.6): who may join this node is an admin matter.
    (On::Get, "/pairing/codes", Level::Admin),
    (On::Get, "/cluster/secret/rotation", Level::Admin),
    (On::Get, "/users", Level::Admin),
    (On::Get, "/users/*", Level::Admin),
    // Signed viewer tokens: reading the keys (public parts only) is for every dashboard role;
    // signing, rotating, revoking and showing a secret are admin through the default for
    // mutating methods (stated here so a later default cannot open them).
    (On::Post, "/access/signed/*/sign", Level::Admin),
    (On::Post, "/access/signed/*/keys/*/secret", Level::Admin),
];

fn path_matches(pattern: &str, path: &str) -> bool {
    let mut p = pattern.split('/');
    let mut q = path.trim_end_matches('/').split('/');
    loop {
        match (p.next(), q.next()) {
            (None, None) => return true,
            (Some("*"), Some(seg)) if !seg.is_empty() => {}
            (Some(a), Some(b)) if a == b => {}
            _ => return false,
        }
    }
}

/// The level `method path` requires.
#[must_use]
pub fn required(method: &Method, path: &str) -> Level {
    MATRIX
        .iter()
        .find(|(on, pattern, _)| on.matches(method) && path_matches(pattern, path))
        .map_or_else(
            || {
                if matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS) {
                    Level::Read
                } else {
                    Level::Admin
                }
            },
            |(_, _, level)| *level,
        )
}

/// Whether `role` may use a route of `level`.
#[must_use]
pub fn permits(role: Role, level: Level) -> bool {
    match role {
        Role::Admin => true,
        Role::Operator => level <= Level::Operate,
        Role::Observer => level <= Level::Read,
        Role::Stream => level == Level::Public,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_and_default_levels() {
        assert_eq!(required(&Method::GET, "/health"), Level::Public);
        assert_eq!(required(&Method::POST, "/auth/login"), Level::Public);
        assert_eq!(required(&Method::GET, "/streams"), Level::Read);
        assert_eq!(required(&Method::GET, "/metrics"), Level::Read);
        assert!(!permits(Role::Stream, required(&Method::GET, "/metrics")));
        assert!(permits(Role::Observer, required(&Method::GET, "/metrics")));
        assert_eq!(required(&Method::GET, "/ws"), Level::Read);
        assert_eq!(
            required(&Method::POST, "/streams/a/restart"),
            Level::Operate
        );
        assert_eq!(
            required(&Method::POST, "/streams/a/tr101290/reset"),
            Level::Operate
        );
        assert_eq!(required(&Method::GET, "/streams/a/tr101290"), Level::Read);
        assert_eq!(required(&Method::GET, "/cluster/streams"), Level::Read);
        assert_eq!(
            required(&Method::POST, "/cluster/nodes/n1/streams/a/restart"),
            Level::Operate
        );
        assert!(!permits(
            Role::Observer,
            required(&Method::POST, "/cluster/nodes/n1/streams/a/stop")
        ));
        assert_eq!(required(&Method::DELETE, "/sessions/7"), Level::Operate);
        assert_eq!(
            required(&Method::DELETE, "/rtmp/publishers/7"),
            Level::Operate
        );
        assert_eq!(required(&Method::GET, "/rtmp"), Level::Read);
        assert_eq!(required(&Method::GET, "/media"), Level::Read);
        assert_eq!(required(&Method::POST, "/media"), Level::Operate);
        assert_eq!(
            required(&Method::PATCH, "/media/m0123456789ab"),
            Level::Operate
        );
        assert_eq!(
            required(&Method::DELETE, "/media/m0123456789ab"),
            Level::Operate
        );
        assert_eq!(
            required(&Method::PUT, "/media/m0123456789ab/file"),
            Level::Operate
        );
        assert_eq!(
            required(&Method::GET, "/media/m0123456789ab/play"),
            Level::Read
        );
        assert_eq!(required(&Method::GET, "/link"), Level::Read);
        assert_eq!(
            required(&Method::DELETE, "/link/sessions/3"),
            Level::Operate
        );
        assert_eq!(required(&Method::GET, "/monitoring"), Level::Admin);
        assert_eq!(required(&Method::GET, "/hooks"), Level::Admin);
        // Tests and probes are admin; the capture is stream content (operator); the helpers
        // that only read the config are for every dashboard role.
        for path in [
            "/softcams/test",
            "/epg/sources/test",
            "/auth/backends/test",
            "/link/peers/test",
            "/link/upstreams/test",
            "/monitoring/test",
            "/hooks/test",
            "/inputs/probe",
            "/outputs/test",
        ] {
            assert_eq!(required(&Method::POST, path), Level::Admin, "{path}");
        }
        assert_eq!(required(&Method::GET, "/streams/a/capture"), Level::Operate);
        assert_eq!(required(&Method::GET, "/streams/a/ecm"), Level::Read);
        assert_eq!(required(&Method::GET, "/suggest/multicast"), Level::Read);
        assert_eq!(required(&Method::GET, "/system/interfaces"), Level::Operate);
        assert_eq!(
            required(&Method::POST, "/monitoring/exporters/chat/test"),
            Level::Admin
        );
        assert_eq!(
            required(&Method::GET, "/transcoding/capabilities"),
            Level::Read
        );
        // The refresh starts ffmpeg and nvidia-smi: administrators only.
        assert_eq!(
            required(&Method::POST, "/transcoding/capabilities/refresh"),
            Level::Admin
        );
        assert_eq!(
            required(&Method::PUT, "/transcoders/t/burn/bug"),
            Level::Operate
        );
        assert_eq!(required(&Method::GET, "/transcoders/t/burn"), Level::Read);
        assert_eq!(
            required(&Method::PUT, "/streams/tv/transcode/burn/bug"),
            Level::Operate
        );
        assert_eq!(
            required(&Method::POST, "/streams/tv/transcode/restart"),
            Level::Admin
        );
        assert_eq!(required(&Method::GET, "/streams/tv/transcode"), Level::Read);
        assert_eq!(
            required(&Method::PUT, "/transcoding/overlays/logo.png"),
            Level::Admin
        );
        assert_eq!(required(&Method::GET, "/transcoding/overlays"), Level::Read);
        assert_eq!(required(&Method::POST, "/bulk/sessions"), Level::Operate);
        assert_eq!(
            required(&Method::POST, "/bulk/streams/plan"),
            Level::Operate
        );
        // Session statistics: aggregates for everybody, raw records for operators.
        assert_eq!(required(&Method::GET, "/stats/summary"), Level::Read);
        assert_eq!(required(&Method::GET, "/audit"), Level::Admin);
        assert_eq!(required(&Method::GET, "/capture/devices"), Level::Admin);
        assert_eq!(required(&Method::POST, "/system/update"), Level::Admin);
        assert_eq!(required(&Method::GET, "/system/update"), Level::Read);
        // Optimize: every dashboard role reads the report, an operator reads the host again.
        assert_eq!(required(&Method::GET, "/system/optimize"), Level::Read);
        assert_eq!(
            required(&Method::POST, "/system/optimize/refresh"),
            Level::Operate
        );
        for (method, path) in [
            (Method::GET, "/config/history"),
            (Method::GET, "/config/history/0123456789abcdef"),
            (Method::GET, "/config/history/0123456789abcdef/diff"),
            (Method::POST, "/config/history/0123456789abcdef/plan"),
            (Method::POST, "/config/history/0123456789abcdef/restore"),
        ] {
            assert_eq!(required(&method, path), Level::Admin, "{method} {path}");
        }
        assert!(!permits(Role::Operator, required(&Method::GET, "/audit")));
        assert_eq!(required(&Method::GET, "/stats/sessions"), Level::Operate);
        assert_eq!(required(&Method::GET, "/stats/export.csv"), Level::Operate);
        assert!(permits(
            Role::Observer,
            required(&Method::GET, "/stats/summary")
        ));
        assert!(!permits(
            Role::Observer,
            required(&Method::GET, "/stats/sessions")
        ));
        assert!(!permits(
            Role::Observer,
            required(&Method::GET, "/stats/export.csv")
        ));
        assert!(permits(
            Role::Operator,
            required(&Method::GET, "/stats/export.csv")
        ));
        assert_eq!(required(&Method::POST, "/config/reload"), Level::Admin);
        // Cluster alignment: every dashboard role reads, operators ask the decider to move
        // the target, the stream role does neither.
        for path in ["/streams/news/align", "/cluster/align"] {
            assert_eq!(required(&Method::GET, path), Level::Read, "{path}");
            assert!(permits(Role::Observer, required(&Method::GET, path)));
            assert!(!permits(Role::Stream, required(&Method::GET, path)));
        }
        for path in ["/streams/news/align/retarget", "/cluster/align/retarget"] {
            let level = required(&Method::POST, path);
            assert_eq!(level, Level::Operate, "{path}");
            assert!(permits(Role::Admin, level));
            assert!(permits(Role::Operator, level));
            assert!(!permits(Role::Observer, level), "{path}");
            assert!(!permits(Role::Stream, level), "{path}");
        }
        // Config mutations (task 3.5).
        assert_eq!(required(&Method::PUT, "/config"), Level::Admin);
        assert_eq!(required(&Method::POST, "/config/validate"), Level::Admin);
        assert_eq!(required(&Method::POST, "/streams"), Level::Admin);
        assert_eq!(required(&Method::PATCH, "/streams/a"), Level::Admin);
        assert_eq!(required(&Method::DELETE, "/streams/a"), Level::Admin);
        assert_eq!(required(&Method::GET, "/streams/a"), Level::Read);
        assert_eq!(required(&Method::POST, "/streams/a/enable"), Level::Operate);
        assert_eq!(
            required(&Method::POST, "/streams/a/disable"),
            Level::Operate
        );
        // DVB adapters (task 7.6): read for every dashboard role, restart and changes admin.
        assert_eq!(required(&Method::GET, "/adapters"), Level::Read);
        assert_eq!(required(&Method::GET, "/adapters/devices"), Level::Read);
        assert_eq!(required(&Method::GET, "/adapters/a1"), Level::Read);
        assert_eq!(required(&Method::GET, "/adapters/a1/services"), Level::Read);
        assert_eq!(
            required(&Method::POST, "/adapters/a1/restart"),
            Level::Admin
        );
        assert_eq!(required(&Method::POST, "/adapters"), Level::Admin);
        assert_eq!(required(&Method::PUT, "/adapters/a1"), Level::Admin);
        assert_eq!(required(&Method::DELETE, "/adapters/a1"), Level::Admin);
        assert!(!permits(
            Role::Operator,
            required(&Method::POST, "/adapters/a1/restart")
        ));
        assert!(!permits(
            Role::Observer,
            required(&Method::POST, "/adapters/a1/restart")
        ));
        // Saved scans: read for every dashboard role, removing one for operators.
        assert_eq!(required(&Method::GET, "/scans"), Level::Read);
        assert_eq!(
            required(&Method::GET, "/scans/a1-20261203T101500Z"),
            Level::Read
        );
        assert_eq!(required(&Method::DELETE, "/scans/a1-1"), Level::Operate);
        assert!(!permits(
            Role::Observer,
            required(&Method::DELETE, "/scans/a1-1")
        ));
        // Softcams (task 8.7): read for every dashboard role, reconnect for operators.
        assert_eq!(required(&Method::GET, "/softcams"), Level::Read);
        assert_eq!(
            required(&Method::POST, "/softcams/cam1/reconnect"),
            Level::Operate
        );
        assert!(!permits(Role::Stream, required(&Method::GET, "/softcams")));
        assert_eq!(required(&Method::GET, "/cas"), Level::Read);
        assert_eq!(required(&Method::GET, "/cas/cas1"), Level::Read);
        assert!(!permits(Role::Stream, required(&Method::GET, "/cas")));
        // Multiplexes (task 6.2g).
        assert_eq!(required(&Method::GET, "/multiplexes"), Level::Read);
        assert_eq!(required(&Method::GET, "/multiplexes/m/status"), Level::Read);
        assert_eq!(required(&Method::POST, "/multiplexes"), Level::Admin);
        assert_eq!(required(&Method::PUT, "/multiplexes/m"), Level::Admin);
        assert_eq!(required(&Method::PATCH, "/multiplexes/m"), Level::Admin);
        assert_eq!(required(&Method::DELETE, "/multiplexes/m"), Level::Admin);
        assert_eq!(
            required(&Method::POST, "/multiplexes/m/restart"),
            Level::Operate
        );
        assert_eq!(
            required(&Method::POST, "/multiplexes/m/enable"),
            Level::Operate
        );
        assert_eq!(required(&Method::GET, "/users"), Level::Admin);
        assert_eq!(required(&Method::POST, "/users"), Level::Admin);
        assert_eq!(required(&Method::PUT, "/users/ann"), Level::Admin);
        assert_eq!(required(&Method::POST, "/users/ann/password"), Level::Admin);
        assert_eq!(required(&Method::POST, "/auth/password"), Level::Read);
        // Change plans need the role of the write (admin).
        assert_eq!(required(&Method::POST, "/config/plan"), Level::Admin);
        assert_eq!(required(&Method::POST, "/streams/a/plan"), Level::Admin);
        assert_eq!(required(&Method::POST, "/streams/a/rename"), Level::Admin);
        assert_eq!(required(&Method::POST, "/multiplexes/m/plan"), Level::Admin);
        assert_eq!(required(&Method::POST, "/adapters/a1/plan"), Level::Admin);
        // The converter between the two models of transcoding proposes a config change.
        assert_eq!(
            required(&Method::POST, "/transcoders/t/convert/inline"),
            Level::Admin
        );
        assert_eq!(
            required(&Method::POST, "/streams/a/transcode/convert/standalone"),
            Level::Admin
        );
        // Unknown mutations default to admin, unknown reads to read.
        assert_eq!(required(&Method::PUT, "/streams/a"), Level::Admin);
        assert_eq!(
            required(&Method::POST, "/streams/a/b/restart"),
            Level::Admin
        );
        assert_eq!(required(&Method::GET, "/whatever"), Level::Read);
        // The built-in ACME client: its status holds key paths, ordering changes the config.
        assert_eq!(required(&Method::GET, "/tls/acme"), Level::Admin);
        assert_eq!(required(&Method::POST, "/tls/acme"), Level::Admin);
        assert_eq!(required(&Method::POST, "/tls/acme/renew"), Level::Admin);
        // `*` never matches an empty segment.
        assert_eq!(required(&Method::POST, "/streams//restart"), Level::Admin);
    }

    #[test]
    fn role_permissions() {
        use Level::{Admin, Operate, Public, Read};
        let table = [
            (Role::Admin, [true, true, true, true]),
            (Role::Operator, [true, true, true, false]),
            (Role::Observer, [true, true, false, false]),
            (Role::Stream, [true, false, false, false]),
        ];
        for (role, expected) in table {
            for (level, want) in [Public, Read, Operate, Admin].into_iter().zip(expected) {
                assert_eq!(permits(role, level), want, "{role:?} {level:?}");
            }
        }
    }
}
