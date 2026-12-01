//! T2-MI decapsulation settings, shared by `adapters[]` and the `udp`, `http`, `srt` and `file`
//! inputs.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Lowest PID a T2-MI stream can use (PIDs below 32 are reserved for DVB SI).
pub const T2MI_PID_MIN: u16 = 32;
/// Highest PID a T2-MI stream can use (8191 is the null PID).
pub const T2MI_PID_MAX: u16 = 8190;

/// Take the inner transport stream out of a T2-MI feed (ETSI TS 102 773): the source delivers
/// the stream that is carried in one PLP of a DVB-T2 multiplex instead of the outer stream.
///
/// Untested on real feeds: only synthetic fixtures were available when this was written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct T2mi {
    /// PID of the outer transport stream that carries the T2-MI packets (32 to 8190).
    #[schemars(range(min = 32, max = 8190))]
    pub pid: u16,
    /// PLP to extract (0 to 255). Default: 0.
    #[serde(default, skip_serializing_if = "is_zero")]
    #[schemars(range(min = 0, max = 255))]
    #[schemars(extend("default" = 0))]
    pub plp: u8,
}

fn is_zero(v: &u8) -> bool {
    *v == 0
}

impl T2mi {
    /// Compact form for source keys and logs: `pid:plp`, for example `4096:0`.
    #[must_use]
    pub fn key(&self) -> String {
        format!("{}:{}", self.pid, self.plp)
    }

    /// Whether the PID is usable for T2-MI.
    #[must_use]
    pub fn pid_in_range(&self) -> bool {
        (T2MI_PID_MIN..=T2MI_PID_MAX).contains(&self.pid)
    }
}
