//! Types of the packet captures (`/api/v1/captures`): a recording of what one input receives
//! or one output sends, kept as a file below `<data_dir>/captures`. See
//! `docs/packet-capture.md`.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Which side of a stream is captured.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PacketCaptureSide {
    /// An input: what gammity receives.
    Input,
    /// An output: what gammity sends.
    Output,
}

impl PacketCaptureSide {
    /// The word in the API.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Input => "input",
            Self::Output => "output",
        }
    }
}

/// The file format of a capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PacketCaptureFormat {
    /// A pcap file that Wireshark, `tcpdump` and TSDuck read: the real UDP or RTP datagrams
    /// where the input or output is UDP, else the TS in synthetic UDP/IP datagrams.
    Pcap,
    /// The transport stream bytes only.
    Ts,
}

impl PacketCaptureFormat {
    /// The file extension.
    #[must_use]
    pub fn extension(self) -> &'static str {
        match self {
            Self::Pcap => "pcap",
            Self::Ts => "ts",
        }
    }
}

/// Where a capture is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PacketCaptureState {
    /// Recording.
    Running,
    /// Finished; the file can be downloaded.
    Done,
    /// Ended by a person before the time was up; the file holds what was recorded.
    Stopped,
    /// Could not be recorded (see `error`).
    Failed,
}

/// What the file of a capture holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PacketCaptureContent {
    /// The real UDP datagrams as the UDP input received them or the UDP output sent them (RTP
    /// headers included). The source address of a received datagram is not recorded and shows
    /// as a documentation address.
    Udp,
    /// The TS as gammity saw it, in synthetic UDP/IP datagrams of up to 7 packets (a protocol
    /// other than UDP: SRT, HTTP, HLS, DVB, ...).
    TsInUdp,
    /// A plain `.ts` file.
    Ts,
}

/// Why a capture ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PacketCaptureEnd {
    /// The time was up.
    Time,
    /// The size limit was reached.
    Size,
    /// A person stopped it.
    Stopped,
    /// Something failed.
    Error,
}

/// One capture.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PacketCapture {
    /// The id; also the name of the file without its extension.
    pub id: String,
    /// The stream.
    pub stream: String,
    /// Input or output.
    pub side: PacketCaptureSide,
    /// The id of the input or output.
    pub target: String,
    /// The file format.
    pub format: PacketCaptureFormat,
    /// Where the capture is.
    pub state: PacketCaptureState,
    /// What the file holds; known once data came in.
    pub content: Option<PacketCaptureContent>,
    /// The name of the download.
    pub file_name: String,
    /// Start, milliseconds since the Unix epoch.
    pub started_ms: u64,
    /// End, milliseconds since the Unix epoch; empty while running.
    pub finished_ms: Option<u64>,
    /// The time asked for, in seconds.
    pub seconds: u32,
    /// The size limit, in bytes.
    pub max_bytes: u64,
    /// Bytes in the file so far.
    pub size_bytes: u64,
    /// Records in the file: datagrams for a pcap file, TS packets for a `.ts` file.
    pub records: u64,
    /// Records dropped because the writer could not keep up (the stream is never held back).
    pub dropped: u64,
    /// Why it ended.
    pub ended_by: Option<PacketCaptureEnd>,
    /// What went wrong, for a failed capture.
    pub error: Option<String>,
    /// Who started it.
    pub by: Option<String>,
}

/// The body of `POST /captures`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PacketCaptureStart {
    /// The stream.
    pub stream: String,
    /// Input or output.
    pub side: PacketCaptureSide,
    /// The id of the input or output.
    pub target: String,
    /// The file format. Default: `pcap`.
    #[serde(default)]
    pub format: Option<PacketCaptureFormat>,
    /// How long to record, in seconds: 1 to 600. Default: 30.
    #[serde(default)]
    pub seconds: Option<u32>,
    /// The size limit in MiB: 1 to 1024. Default: 128.
    #[serde(default)]
    pub max_mb: Option<u32>,
}

/// The list of captures (`GET /captures`), newest first, and the limits of this server.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PacketCaptureList {
    /// The captures.
    pub captures: Vec<PacketCapture>,
    /// The directory the files are in on the server, for the `pcap` input.
    pub dir: String,
    /// How many may run at the same time.
    pub max_running: u32,
    /// The longest capture, in seconds.
    pub max_seconds: u32,
    /// The disk all captures together may use, in bytes.
    pub max_total_bytes: u64,
    /// Bytes the captures use now.
    pub used_bytes: u64,
    /// How long a finished capture is kept, in hours.
    pub retention_hours: u32,
}
