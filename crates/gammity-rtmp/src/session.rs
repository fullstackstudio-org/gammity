//! High-level sans-I/O sessions for the three roles gammity needs.
//!
//! - [`ServerSession`]: accepts a connection and a publisher (`connect`, `releaseStream`,
//!   `FCPublish`, `createStream`, `publish`), asks the caller to admit the connection and the
//!   stream name, then yields metadata and media.
//! - [`ClientSession`] with [`ClientRole::Play`]: connects, plays a stream and yields media.
//! - [`ClientSession`] with [`ClientRole::Publish`]: connects, publishes a stream and lets the
//!   caller send metadata and media.
//!
//! All sessions work the same way: [`push`](ServerSession::push) received bytes, then drain
//! [`poll_event`](ServerSession::poll_event) and send what
//! [`take_output`](ServerSession::take_output) returns. Protocol control (chunk size, window
//! acknowledgements, ping) is handled inside the session.

use std::collections::VecDeque;

use bytes::Bytes;

use crate::amf0::{Amf0Object, Amf0Value};
use crate::chunk::{ChunkLimits, ChunkReader, ChunkWriter, Message};
use crate::command::{Command, DataMessage, Status};
use crate::control::{BandwidthLimit, ControlMessage, UserControlEvent};
use crate::error::RtmpError;
use crate::handshake::{ClientHandshake, HandshakeStatus, ServerHandshake};
use crate::url::RtmpUrl;
use crate::{DEFAULT_OUT_CHUNK_SIZE, message_type};

/// Chunk stream for protocol control messages.
const CSID_CONTROL: u32 = 2;
/// Chunk stream for command messages.
const CSID_COMMAND: u32 = 3;
/// Chunk stream for audio messages.
const CSID_AUDIO: u32 = 4;
/// Chunk stream for data (metadata) messages.
const CSID_DATA: u32 = 5;
/// Chunk stream for video messages.
const CSID_VIDEO: u32 = 6;
/// Window acknowledgement size we announce.
const DEFAULT_WINDOW: u32 = 2_500_000;
/// Maximum number of message streams one connection may create on our server.
const MAX_STREAMS: usize = 8;
/// Largest message a server accepts before a publish was admitted (64 KiB): `connect`,
/// `createStream` and `publish` of real encoders are a few hundred bytes.
pub const PRE_PUBLISH_MAX_MESSAGE: u32 = 64 * 1024;
/// Most announced bytes of partially received messages before a publish was admitted.
pub const PRE_PUBLISH_MAX_PARTIAL: usize = 2 * PRE_PUBLISH_MAX_MESSAGE as usize;
/// Most AMF0 values one command or data message may hold before a publish was admitted.
pub const PRE_PUBLISH_MAX_AMF_VALUES: usize = 1024;
/// Largest command or data message (`onMetaData`) of an admitted publisher (1 MiB). Media
/// messages may be up to [`crate::MAX_MESSAGE_SIZE`].
pub const MAX_COMMAND_MESSAGE: u32 = 1024 * 1024;
/// Most AMF0 values one command or data message of an admitted publisher may hold.
pub const MAX_AMF_VALUES: usize = crate::amf0::DEFAULT_MAX_VALUES;

/// Chunk reader limits of a server session before a publish was admitted.
const PRE_PUBLISH_LIMITS: ChunkLimits = ChunkLimits {
    max_media_message: PRE_PUBLISH_MAX_MESSAGE,
    max_other_message: PRE_PUBLISH_MAX_MESSAGE,
    max_partial_bytes: PRE_PUBLISH_MAX_PARTIAL,
};
/// Chunk reader limits of a server session once a publish was admitted.
const PUBLISHING_LIMITS: ChunkLimits = ChunkLimits {
    max_media_message: crate::MAX_MESSAGE_SIZE,
    max_other_message: MAX_COMMAND_MESSAGE,
    max_partial_bytes: 2 * crate::MAX_MESSAGE_SIZE as usize,
};

/// `onStatus` code for a publish name that is unknown or already taken.
pub const CODE_PUBLISH_BAD_NAME: &str = "NetStream.Publish.BadName";
/// `onStatus` code for a publisher that failed authentication.
pub const CODE_PUBLISH_UNAUTHORIZED: &str = "NetStream.Publish.Unauthorized";
/// `onStatus` code for a play request that was refused.
pub const CODE_PLAY_FAILED: &str = "NetStream.Play.Failed";
/// `onStatus` code for a play request for a stream that does not exist.
pub const CODE_PLAY_NOT_FOUND: &str = "NetStream.Play.StreamNotFound";

/// Kind of a media message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    /// Audio message (FLV audio tag body).
    Audio,
    /// Video message (FLV video tag body).
    Video,
}

/// One audio or video message. Parse `data` with [`crate::flv`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Media {
    /// Audio or video.
    pub kind: MediaKind,
    /// Message stream id it arrived on.
    pub stream_id: u32,
    /// RTMP timestamp in milliseconds (wraps at 2^32; the caller unwraps).
    pub timestamp_ms: u32,
    /// FLV tag body.
    pub data: Bytes,
}

/// Something a session reports to its caller.
#[derive(Debug, Clone, PartialEq)]
pub enum SessionEvent {
    /// Server: a client sent `connect`. Answer with [`ServerSession::accept_connect`] or
    /// [`ServerSession::reject_connect`].
    ConnectRequest {
        /// The `app` property (may carry a query).
        app: String,
        /// The `tcUrl` property, when present.
        tc_url: Option<String>,
        /// The whole command object.
        command_object: Amf0Object,
    },
    /// Server: a client wants to publish. Answer with [`ServerSession::accept_publish`] or
    /// [`ServerSession::reject_publish`].
    PublishRequest {
        /// Message stream id of the publish.
        stream_id: u32,
        /// Stream name including its query (`name?key=..`).
        name: String,
        /// Publishing type (`live`, `record`, `append`).
        publish_type: String,
    },
    /// Server: a client wants to play a stream. Answer with [`ServerSession::accept_play`] or
    /// [`ServerSession::reject_play`].
    PlayRequest {
        /// Message stream id of the play.
        stream_id: u32,
        /// Stream name including its query (`name?token=..`).
        name: String,
        /// The `start` argument (-2 and -1 mean live).
        start: Option<f64>,
    },
    /// Client: the server accepted `connect`.
    Connected,
    /// Client (publish): the server started our publish; media may be sent now.
    Publishing {
        /// Message stream id.
        stream_id: u32,
    },
    /// Client (play): playback started.
    Playing {
        /// Message stream id.
        stream_id: u32,
    },
    /// Client: the server refused `connect`, `createStream`, `publish` or `play`. The caller
    /// should close the connection.
    Rejected {
        /// The status the server sent.
        status: Status,
    },
    /// Client: any `onStatus` received (also the ones that cause other events).
    Status {
        /// Message stream id.
        stream_id: u32,
        /// The status.
        status: Status,
    },
    /// Stream metadata (`@setDataFrame onMetaData` or `onMetaData`).
    Metadata {
        /// Message stream id.
        stream_id: u32,
        /// Usually an ECMA array.
        value: Amf0Value,
    },
    /// Client (play): a data message other than the metadata, for example `onCuePoint`.
    Data {
        /// Message stream id.
        stream_id: u32,
        /// Handler name.
        name: String,
        /// The values after the name.
        values: Vec<Amf0Value>,
    },
    /// Audio or video data.
    Media(Media),
    /// The publisher stopped (server), the player went away (server) or the played stream
    /// ended (client).
    StreamEnded {
        /// Message stream id.
        stream_id: u32,
    },
}

/// Connection plumbing shared by all roles.
#[derive(Debug)]
struct Conn {
    reader: ChunkReader,
    writer: ChunkWriter,
    out: Vec<u8>,
    events: VecDeque<SessionEvent>,
    /// Window the peer asked us to acknowledge (0 = none yet).
    peer_window: u32,
    /// Byte count at our last Acknowledgement.
    last_ack: u64,
    /// Window acknowledgement size we last announced.
    our_window: u32,
}

impl Conn {
    fn new() -> Self {
        Self {
            reader: ChunkReader::new(),
            writer: ChunkWriter::new(),
            out: Vec::new(),
            events: VecDeque::new(),
            peer_window: 0,
            last_ack: 0,
            our_window: 0,
        }
    }

    fn send_control(&mut self, msg: &ControlMessage) -> Result<(), RtmpError> {
        if let ControlMessage::SetChunkSize(size) = msg {
            return self.writer.set_chunk_size(*size, &mut self.out);
        }
        if let ControlMessage::WindowAckSize(w) = msg {
            self.our_window = *w;
        }
        let (type_id, payload) = msg.encode();
        self.writer
            .write_parts(CSID_CONTROL, 0, type_id, 0, &payload, &mut self.out)
    }

    fn send_command(&mut self, stream_id: u32, cmd: &Command) -> Result<(), RtmpError> {
        let payload = cmd.encode();
        self.writer.write_parts(
            CSID_COMMAND,
            0,
            message_type::COMMAND_AMF0,
            stream_id,
            &payload,
            &mut self.out,
        )
    }

    fn send_data(&mut self, stream_id: u32, data: &DataMessage) -> Result<(), RtmpError> {
        let payload = data.encode();
        self.writer.write_parts(
            CSID_DATA,
            0,
            message_type::DATA_AMF0,
            stream_id,
            &payload,
            &mut self.out,
        )
    }

    fn send_media(
        &mut self,
        kind: MediaKind,
        stream_id: u32,
        timestamp_ms: u32,
        payload: &[u8],
    ) -> Result<(), RtmpError> {
        let (csid, type_id) = match kind {
            MediaKind::Audio => (CSID_AUDIO, message_type::AUDIO),
            MediaKind::Video => (CSID_VIDEO, message_type::VIDEO),
        };
        self.writer.write_parts(
            csid,
            timestamp_ms,
            type_id,
            stream_id,
            payload,
            &mut self.out,
        )
    }

    /// Handles protocol control messages. Returns the User Control event, if any, for the role.
    fn handle_control(&mut self, msg: &Message) -> Result<Option<UserControlEvent>, RtmpError> {
        let Some(ctrl) = ControlMessage::decode(msg.type_id, &msg.payload)? else {
            return Ok(None);
        };
        match ctrl {
            // The chunk reader already applied Set Chunk Size and Abort.
            ControlMessage::SetChunkSize(_)
            | ControlMessage::Abort(_)
            | ControlMessage::Acknowledgement(_) => {}
            ControlMessage::WindowAckSize(w) => self.peer_window = w,
            ControlMessage::SetPeerBandwidth { window, .. } => {
                // Answer with our window acknowledgement size when it differs.
                if window != self.our_window {
                    self.send_control(&ControlMessage::WindowAckSize(window))?;
                }
            }
            ControlMessage::UserControl(UserControlEvent::PingRequest(t)) => {
                self.send_control(&ControlMessage::UserControl(
                    UserControlEvent::PingResponse(t),
                ))?;
            }
            ControlMessage::UserControl(ev) => return Ok(Some(ev)),
        }
        Ok(None)
    }

    /// Sends an Acknowledgement when a full window of bytes arrived since the last one.
    fn acknowledge(&mut self) -> Result<(), RtmpError> {
        let received = self.reader.bytes_received();
        if self.peer_window > 0 && received - self.last_ack >= u64::from(self.peer_window) {
            self.last_ack = received;
            // The sequence number is the byte count modulo 2^32.
            self.send_control(&ControlMessage::Acknowledgement(received as u32))?;
        }
        Ok(())
    }
}

/// Settings for a [`ServerSession`].
#[derive(Debug, Clone)]
pub struct ServerConfig {
    /// Outgoing chunk size announced after `connect` is accepted.
    pub chunk_size: u32,
    /// Window acknowledgement size and peer bandwidth announced to the client.
    pub window_ack_size: u32,
    /// Handshake time field (ms).
    pub epoch: u32,
    /// Seed for the handshake random bytes.
    pub seed: u64,
    /// Enhanced RTMP video FourCCs announced in the `connect` reply (`fourCcList` and
    /// `videoFourCcInfoMap` with CanForward) to a client that announced enhanced RTMP itself.
    pub video_fourccs: Vec<String>,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            chunk_size: DEFAULT_OUT_CHUNK_SIZE,
            window_ack_size: DEFAULT_WINDOW,
            epoch: 0,
            seed: 0x0067_616d_6d69_7479,
            video_fourccs: ["av01", "hvc1", "avc1"].map(String::from).to_vec(),
        }
    }
}

/// `FourCcInfoMask` of enhanced RTMP: the codec can be decoded.
pub const FOURCC_CAN_DECODE: f64 = 1.0;
/// `FourCcInfoMask`: the codec can be encoded.
pub const FOURCC_CAN_ENCODE: f64 = 2.0;
/// `FourCcInfoMask`: the codec can be forwarded.
pub const FOURCC_CAN_FORWARD: f64 = 4.0;
/// `CapsExMask` of enhanced RTMP: ModEx packets are understood.
const CAPS_EX_MOD_EX: f64 = 4.0;

/// Whether a `connect` command object announces enhanced RTMP.
fn announces_enhanced(object: &[(String, Amf0Value)]) -> bool {
    [
        "fourCcList",
        "videoFourCcInfoMap",
        "audioFourCcInfoMap",
        "capsEx",
    ]
    .iter()
    .any(|k| crate::amf0::object_get(object, k).is_some())
}

/// The `fourCcList` and `videoFourCcInfoMap` properties for `fourccs` with `flags`.
fn fourcc_properties(fourccs: &[String], flags: f64) -> [(String, Amf0Value); 2] {
    [
        (
            "fourCcList".into(),
            Amf0Value::StrictArray(fourccs.iter().map(Amf0Value::string).collect()),
        ),
        (
            "videoFourCcInfoMap".into(),
            Amf0Value::Object(
                fourccs
                    .iter()
                    .map(|f| (f.clone(), Amf0Value::Number(flags)))
                    .collect(),
            ),
        ),
    ]
}

/// The video codecs a server named in its `connect` reply (enhanced RTMP).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ServerVideoCodecs {
    /// `fourCcList` entries.
    pub list: Vec<String>,
    /// `videoFourCcInfoMap` entries with their `FourCcInfoMask`.
    pub map: Vec<(String, f64)>,
}

impl ServerVideoCodecs {
    /// Reads `fourCcList` and `videoFourCcInfoMap` from the properties and information
    /// objects of a `connect` reply; `None` when neither names a codec.
    fn from_reply(objects: &[&Amf0Value]) -> Option<Self> {
        let mut found = Self::default();
        let mut any = false;
        for object in objects {
            let Some(o) = object.as_object() else {
                continue;
            };
            if let Some(Amf0Value::StrictArray(list)) = crate::amf0::object_get(o, "fourCcList") {
                any = true;
                found
                    .list
                    .extend(list.iter().filter_map(Amf0Value::as_str).map(str::to_owned));
            }
            if let Some(map) =
                crate::amf0::object_get(o, "videoFourCcInfoMap").and_then(Amf0Value::as_object)
            {
                any = true;
                found.map.extend(
                    map.iter()
                        .map(|(k, v)| (k.clone(), v.as_number().unwrap_or(0.0))),
                );
            }
        }
        any.then_some(found)
    }

    /// Whether the server accepts `fourcc` (the `*` wildcard included). A
    /// `videoFourCcInfoMap` entry counts when it has any capability flag.
    #[must_use]
    pub fn accepts(&self, fourcc: &str) -> bool {
        let listed = self.list.iter().any(|f| f == fourcc || f == "*");
        let mapped = self
            .map
            .iter()
            .any(|(f, flags)| (f == fourcc || f == "*") && *flags >= 1.0 && flags.fract() == 0.0);
        listed || mapped
    }

    /// Every FourCC the server named, without duplicates.
    #[must_use]
    pub fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        for f in self.list.iter().chain(self.map.iter().map(|(f, _)| f)) {
            if !names.contains(f) {
                names.push(f.clone());
            }
        }
        names
    }
}

#[derive(Clone, PartialEq, Eq)]
enum ServerStream {
    Created,
    PublishPending { name: String },
    Publishing { name: String },
    PlayPending { name: String },
    Playing { name: String },
}

impl std::fmt::Debug for ServerStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The publish name without its query: the query carries the stream key.
        let shown = |name: &str| crate::url::split_stream_name(name).0.to_owned();
        match self {
            Self::Created => f.write_str("Created"),
            Self::PublishPending { name } => f
                .debug_struct("PublishPending")
                .field("name", &shown(name))
                .finish(),
            Self::Publishing { name } => f
                .debug_struct("Publishing")
                .field("name", &shown(name))
                .finish(),
            Self::PlayPending { name } => f
                .debug_struct("PlayPending")
                .field("name", &shown(name))
                .finish(),
            Self::Playing { name } => f
                .debug_struct("Playing")
                .field("name", &shown(name))
                .finish(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConnectState {
    Waiting,
    Pending {
        transaction_id_bits: u64,
        /// The client announced enhanced RTMP: the reply names our codecs.
        enhanced: bool,
    },
    Accepted,
    Rejected,
}

/// Server role: accepts one connection and publishers on it.
#[derive(Debug)]
pub struct ServerSession {
    config: ServerConfig,
    handshake: ServerHandshake,
    conn: Conn,
    connect: ConnectState,
    streams: Vec<(u32, ServerStream)>,
    next_stream_id: u32,
    /// A publish was admitted: the peer gets the full message limits.
    admitted: bool,
}

impl ServerSession {
    /// A new session waiting for the client's C0+C1.
    ///
    /// Until a publish is admitted ([`accept_publish`](Self::accept_publish)) the peer is
    /// unauthenticated and held to small limits: messages up to [`PRE_PUBLISH_MAX_MESSAGE`],
    /// [`PRE_PUBLISH_MAX_PARTIAL`] bytes partially received and [`PRE_PUBLISH_MAX_AMF_VALUES`]
    /// values per command. Afterwards media may be up to [`crate::MAX_MESSAGE_SIZE`] and
    /// commands and data up to [`MAX_COMMAND_MESSAGE`] with [`MAX_AMF_VALUES`] values.
    pub fn new(config: ServerConfig) -> Self {
        let mut conn = Conn::new();
        conn.reader.set_limits(PRE_PUBLISH_LIMITS);
        Self {
            handshake: ServerHandshake::new(config.epoch, config.seed),
            config,
            conn,
            connect: ConnectState::Waiting,
            streams: Vec::new(),
            next_stream_id: 1,
            admitted: false,
        }
    }

    /// Most AMF0 values one command or data message may hold now.
    fn amf_budget(&self) -> usize {
        if self.admitted {
            MAX_AMF_VALUES
        } else {
            PRE_PUBLISH_MAX_AMF_VALUES
        }
    }

    /// Most unparsed input buffered while a caller decision is pending: two messages of the
    /// current limit plus slack for the chunk headers.
    fn max_buffer_while_pending(&self) -> usize {
        let limits = self.conn.reader.limits();
        2 * limits.max_media_message.max(limits.max_other_message) as usize + 64 * 1024
    }

    /// Feeds received bytes. Errors are protocol errors: close the connection.
    ///
    /// While a `ConnectRequest` or `PublishRequest` waits for an answer, later messages stay
    /// buffered (about two messages' worth of the current limits) and are processed once the
    /// caller accepts or rejects.
    pub fn push(&mut self, input: &[u8]) -> Result<(), RtmpError> {
        if self.handshake.is_done() {
            self.conn.reader.push(input);
        } else {
            match self.handshake.push(input, &mut self.conn.out)? {
                HandshakeStatus::InProgress => return Ok(()),
                HandshakeStatus::Done { remaining } => self.conn.reader.push(&remaining),
            }
        }
        self.process()
    }

    /// Whether a connect or publish request waits for the caller's answer.
    pub fn awaiting_decision(&self) -> bool {
        matches!(self.connect, ConnectState::Pending { .. })
            || self.streams.iter().any(|(_, s)| {
                matches!(
                    s,
                    ServerStream::PublishPending { .. } | ServerStream::PlayPending { .. }
                )
            })
    }

    fn process(&mut self) -> Result<(), RtmpError> {
        while !self.awaiting_decision() {
            let Some(msg) = self.conn.reader.next_message()? else {
                break;
            };
            self.handle(&msg)?;
        }
        if self.awaiting_decision() && self.conn.reader.buffered() > self.max_buffer_while_pending()
        {
            return Err(RtmpError::ResourceLimit);
        }
        self.conn.acknowledge()
    }

    /// The next event, if any.
    pub fn poll_event(&mut self) -> Option<SessionEvent> {
        self.conn.events.pop_front()
    }

    /// Bytes to send to the client.
    pub fn take_output(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.conn.out)
    }

    /// Whether a stream is currently publishing.
    pub fn is_publishing(&self, stream_id: u32) -> bool {
        matches!(
            self.stream(stream_id),
            Some(ServerStream::Publishing { .. })
        )
    }

    /// Accepts the pending `connect`, then processes input buffered meanwhile (poll events
    /// again afterwards).
    pub fn accept_connect(&mut self) -> Result<(), RtmpError> {
        let ConnectState::Pending {
            transaction_id_bits,
            enhanced,
        } = self.connect
        else {
            return Err(RtmpError::InvalidState("no connect pending"));
        };
        let window = self.config.window_ack_size;
        self.conn
            .send_control(&ControlMessage::WindowAckSize(window))?;
        self.conn.send_control(&ControlMessage::SetPeerBandwidth {
            window,
            limit: BandwidthLimit::Dynamic,
        })?;
        self.conn
            .send_control(&ControlMessage::SetChunkSize(self.config.chunk_size))?;
        let mut info = Status {
            level: "status".into(),
            code: "NetConnection.Connect.Success".into(),
            description: "Connection succeeded.".into(),
        }
        .to_object();
        info.push(("objectEncoding".into(), Amf0Value::Number(0.0)));
        let mut properties = vec![
            ("fmsVer".into(), Amf0Value::string("FMS/3,0,1,123")),
            ("capabilities".into(), Amf0Value::Number(31.0)),
        ];
        if enhanced && !self.config.video_fourccs.is_empty() {
            properties.extend(fourcc_properties(
                &self.config.video_fourccs,
                FOURCC_CAN_FORWARD,
            ));
            properties.push(("capsEx".into(), Amf0Value::Number(CAPS_EX_MOD_EX)));
        }
        self.conn.send_command(
            0,
            &Command::Result {
                transaction_id: f64::from_bits(transaction_id_bits),
                command_object: Amf0Value::Object(properties),
                args: vec![Amf0Value::Object(info)],
            },
        )?;
        self.connect = ConnectState::Accepted;
        self.process()
    }

    /// Rejects the pending `connect` with a description. The caller should close the
    /// connection once the output is sent.
    pub fn reject_connect(&mut self, description: &str) -> Result<(), RtmpError> {
        let ConnectState::Pending {
            transaction_id_bits,
            ..
        } = self.connect
        else {
            return Err(RtmpError::InvalidState("no connect pending"));
        };
        let info = Status {
            level: "error".into(),
            code: "NetConnection.Connect.Rejected".into(),
            description: description.into(),
        }
        .to_object();
        self.conn.send_command(
            0,
            &Command::Error {
                transaction_id: f64::from_bits(transaction_id_bits),
                command_object: Amf0Value::Null,
                args: vec![Amf0Value::Object(info)],
            },
        )?;
        self.connect = ConnectState::Rejected;
        self.process()
    }

    /// Accepts the pending publish on `stream_id`; media is reported from now on. Input
    /// buffered meanwhile is processed (poll events again afterwards).
    pub fn accept_publish(&mut self, stream_id: u32) -> Result<(), RtmpError> {
        let Some(ServerStream::PublishPending { name }) = self.stream(stream_id).cloned() else {
            return Err(RtmpError::InvalidState("no publish pending on this stream"));
        };
        self.conn
            .send_control(&ControlMessage::UserControl(UserControlEvent::StreamBegin(
                stream_id,
            )))?;
        // The name without its query: the query carries the stream key.
        let (shown, _) = crate::url::split_stream_name(&name);
        self.conn.send_command(
            stream_id,
            &Command::on_status(
                "status",
                "NetStream.Publish.Start",
                &format!("{shown} is now published."),
            ),
        )?;
        self.set_stream(stream_id, ServerStream::Publishing { name });
        if !self.admitted {
            self.admitted = true;
            self.conn.reader.set_limits(PUBLISHING_LIMITS);
        }
        self.process()
    }

    /// Rejects the pending publish on `stream_id` with an `onStatus` error.
    ///
    /// Use [`CODE_PUBLISH_BAD_NAME`] or [`CODE_PUBLISH_UNAUTHORIZED`] as `code`.
    pub fn reject_publish(
        &mut self,
        stream_id: u32,
        code: &str,
        description: &str,
    ) -> Result<(), RtmpError> {
        if !matches!(
            self.stream(stream_id),
            Some(ServerStream::PublishPending { .. })
        ) {
            return Err(RtmpError::InvalidState("no publish pending on this stream"));
        }
        self.conn
            .send_command(stream_id, &Command::on_status("error", code, description))?;
        self.set_stream(stream_id, ServerStream::Created);
        self.process()
    }

    /// Whether a stream is currently playing to this client.
    pub fn is_playing(&self, stream_id: u32) -> bool {
        matches!(self.stream(stream_id), Some(ServerStream::Playing { .. }))
    }

    /// Accepts the pending play on `stream_id`: Stream Begin, `NetStream.Play.Reset` and
    /// `NetStream.Play.Start`. The caller sends the metadata, the sequence headers and the
    /// media next ([`send_play_data`](Self::send_play_data),
    /// [`send_play_video`](Self::send_play_video), [`send_play_audio`](Self::send_play_audio)).
    ///
    /// A play client stays under the small limits of an unauthenticated peer: it has nothing
    /// to send but acknowledgements, pings and commands.
    pub fn accept_play(&mut self, stream_id: u32) -> Result<(), RtmpError> {
        let Some(ServerStream::PlayPending { name }) = self.stream(stream_id).cloned() else {
            return Err(RtmpError::InvalidState("no play pending on this stream"));
        };
        // The name without its query: the query carries the credentials.
        let (shown, _) = crate::url::split_stream_name(&name);
        self.conn
            .send_control(&ControlMessage::UserControl(UserControlEvent::StreamBegin(
                stream_id,
            )))?;
        self.conn.send_command(
            stream_id,
            &Command::on_status(
                "status",
                "NetStream.Play.Reset",
                &format!("Playing and resetting {shown}."),
            ),
        )?;
        self.conn.send_command(
            stream_id,
            &Command::on_status(
                "status",
                "NetStream.Play.Start",
                &format!("Started playing {shown}."),
            ),
        )?;
        self.set_stream(stream_id, ServerStream::Playing { name });
        self.process()
    }

    /// Rejects the pending play on `stream_id` with an `onStatus` error.
    ///
    /// Use [`CODE_PLAY_NOT_FOUND`] or [`CODE_PLAY_FAILED`] as `code`.
    pub fn reject_play(
        &mut self,
        stream_id: u32,
        code: &str,
        description: &str,
    ) -> Result<(), RtmpError> {
        if !matches!(
            self.stream(stream_id),
            Some(ServerStream::PlayPending { .. })
        ) {
            return Err(RtmpError::InvalidState("no play pending on this stream"));
        }
        self.conn
            .send_command(stream_id, &Command::on_status("error", code, description))?;
        self.set_stream(stream_id, ServerStream::Created);
        self.process()
    }

    /// Play: sends a data message (`onMetaData`, `onCuePoint`) on a playing stream.
    pub fn send_play_data(&mut self, stream_id: u32, data: &DataMessage) -> Result<(), RtmpError> {
        self.require_playing(stream_id)?;
        self.conn.send_data(stream_id, data)
    }

    /// Play: sends an FLV audio tag body on a playing stream.
    pub fn send_play_audio(
        &mut self,
        stream_id: u32,
        timestamp_ms: u32,
        data: &[u8],
    ) -> Result<(), RtmpError> {
        self.require_playing(stream_id)?;
        self.conn
            .send_media(MediaKind::Audio, stream_id, timestamp_ms, data)
    }

    /// Play: sends an FLV video tag body on a playing stream.
    pub fn send_play_video(
        &mut self,
        stream_id: u32,
        timestamp_ms: u32,
        data: &[u8],
    ) -> Result<(), RtmpError> {
        self.require_playing(stream_id)?;
        self.conn
            .send_media(MediaKind::Video, stream_id, timestamp_ms, data)
    }

    /// Play: tells the client the stream ended (`NetStream.Play.UnpublishNotify`, Stream EOF).
    pub fn end_play(&mut self, stream_id: u32) -> Result<(), RtmpError> {
        self.require_playing(stream_id)?;
        self.conn.send_command(
            stream_id,
            &Command::on_status(
                "status",
                "NetStream.Play.UnpublishNotify",
                "The stream ended.",
            ),
        )?;
        self.conn
            .send_control(&ControlMessage::UserControl(UserControlEvent::StreamEof(
                stream_id,
            )))?;
        self.set_stream(stream_id, ServerStream::Created);
        Ok(())
    }

    fn require_playing(&self, stream_id: u32) -> Result<(), RtmpError> {
        if self.is_playing(stream_id) {
            Ok(())
        } else {
            Err(RtmpError::InvalidState("not playing"))
        }
    }

    fn stream(&self, stream_id: u32) -> Option<&ServerStream> {
        self.streams
            .iter()
            .find(|(id, _)| *id == stream_id)
            .map(|(_, s)| s)
    }

    fn set_stream(&mut self, stream_id: u32, state: ServerStream) {
        if let Some(entry) = self.streams.iter_mut().find(|(id, _)| *id == stream_id) {
            entry.1 = state;
        }
    }

    /// Ends a publish on `stream_id` (if one is pending or active) and reports it.
    fn end_publish(&mut self, stream_id: u32) {
        match self.stream(stream_id) {
            Some(ServerStream::Publishing { .. }) => {
                self.set_stream(stream_id, ServerStream::Created);
                self.conn
                    .events
                    .push_back(SessionEvent::StreamEnded { stream_id });
            }
            Some(ServerStream::PublishPending { .. } | ServerStream::PlayPending { .. }) => {
                self.set_stream(stream_id, ServerStream::Created);
            }
            Some(ServerStream::Playing { .. }) => {
                // The player stopped: reported like the end of a publish, the caller knows
                // which of the two the stream was.
                self.set_stream(stream_id, ServerStream::Created);
                self.conn
                    .events
                    .push_back(SessionEvent::StreamEnded { stream_id });
            }
            _ => {}
        }
    }

    fn handle(&mut self, msg: &Message) -> Result<(), RtmpError> {
        match msg.type_id {
            message_type::COMMAND_AMF0 | message_type::COMMAND_AMF3 => {
                let cmd =
                    Command::decode_message_bounded(msg.type_id, &msg.payload, self.amf_budget())?;
                self.handle_command(msg.stream_id, cmd)
            }
            message_type::DATA_AMF0 | message_type::DATA_AMF3 => {
                // Data messages are informational: a malformed one is ignored (and only
                // decoded for a stream that publishes).
                if self.is_publishing(msg.stream_id)
                    && let Ok(data) = DataMessage::decode_message_bounded(
                        msg.type_id,
                        &msg.payload,
                        self.amf_budget(),
                    )
                {
                    if let Some(value) = data.metadata() {
                        self.conn.events.push_back(SessionEvent::Metadata {
                            stream_id: msg.stream_id,
                            value: value.clone(),
                        });
                    } else if let DataMessage::Other { name, values } = data {
                        self.conn.events.push_back(SessionEvent::Data {
                            stream_id: msg.stream_id,
                            name,
                            values,
                        });
                    }
                }
                Ok(())
            }
            message_type::AUDIO | message_type::VIDEO => {
                if self.is_publishing(msg.stream_id) && !msg.payload.is_empty() {
                    let kind = if msg.type_id == message_type::AUDIO {
                        MediaKind::Audio
                    } else {
                        MediaKind::Video
                    };
                    self.conn.events.push_back(SessionEvent::Media(Media {
                        kind,
                        stream_id: msg.stream_id,
                        timestamp_ms: msg.timestamp,
                        data: msg.payload.clone(),
                    }));
                }
                Ok(())
            }
            _ => {
                // Clients do not send meaningful User Control events to a publish server.
                self.conn.handle_control(msg)?;
                Ok(())
            }
        }
    }

    fn handle_command(&mut self, msg_stream: u32, cmd: Command) -> Result<(), RtmpError> {
        if let Command::Connect {
            transaction_id,
            command_object,
            ..
        } = cmd
        {
            if self.connect != ConnectState::Waiting {
                return Err(RtmpError::InvalidState("duplicate connect"));
            }
            let get = |k: &str| {
                crate::amf0::object_get(&command_object, k)
                    .and_then(Amf0Value::as_str)
                    .map(str::to_owned)
            };
            let app = get("app").unwrap_or_default();
            let tc_url = get("tcUrl");
            self.connect = ConnectState::Pending {
                transaction_id_bits: transaction_id.to_bits(),
                enhanced: announces_enhanced(&command_object),
            };
            self.conn.events.push_back(SessionEvent::ConnectRequest {
                app,
                tc_url,
                command_object,
            });
            return Ok(());
        }
        if self.connect != ConnectState::Accepted {
            // Nothing but connect is valid before the connection is accepted.
            return Ok(());
        }
        match cmd {
            Command::ReleaseStream { transaction_id, .. }
            | Command::FcPublish { transaction_id, .. } => {
                if transaction_id != 0.0 {
                    self.conn.send_command(
                        0,
                        &Command::Result {
                            transaction_id,
                            command_object: Amf0Value::Null,
                            args: vec![Amf0Value::Undefined],
                        },
                    )?;
                }
            }
            Command::CreateStream { transaction_id } => {
                if self.streams.len() >= MAX_STREAMS {
                    self.conn.send_command(
                        0,
                        &Command::Error {
                            transaction_id,
                            command_object: Amf0Value::Null,
                            args: vec![Amf0Value::Object(
                                Status {
                                    level: "error".into(),
                                    code: "NetConnection.Call.Failed".into(),
                                    description: "Too many streams.".into(),
                                }
                                .to_object(),
                            )],
                        },
                    )?;
                    return Ok(());
                }
                let id = self.next_stream_id;
                self.next_stream_id = self.next_stream_id.wrapping_add(1).max(1);
                self.streams.push((id, ServerStream::Created));
                self.conn.send_command(
                    0,
                    &Command::Result {
                        transaction_id,
                        command_object: Amf0Value::Null,
                        args: vec![Amf0Value::Number(f64::from(id))],
                    },
                )?;
            }
            Command::Publish {
                name, publish_type, ..
            } => match self.stream(msg_stream) {
                Some(ServerStream::Created) => {
                    self.set_stream(
                        msg_stream,
                        ServerStream::PublishPending { name: name.clone() },
                    );
                    self.conn.events.push_back(SessionEvent::PublishRequest {
                        stream_id: msg_stream,
                        name,
                        publish_type,
                    });
                }
                Some(_) => {
                    self.conn.send_command(
                        msg_stream,
                        &Command::on_status(
                            "error",
                            CODE_PUBLISH_BAD_NAME,
                            "Stream is already publishing.",
                        ),
                    )?;
                }
                None => {
                    self.conn.send_command(
                        msg_stream,
                        &Command::on_status("error", CODE_PUBLISH_BAD_NAME, "Unknown stream."),
                    )?;
                }
            },
            Command::Play { name, start, .. } => match self.stream(msg_stream) {
                Some(ServerStream::Created) => {
                    self.set_stream(msg_stream, ServerStream::PlayPending { name: name.clone() });
                    self.conn.events.push_back(SessionEvent::PlayRequest {
                        stream_id: msg_stream,
                        name,
                        start,
                    });
                }
                Some(_) => {
                    self.conn.send_command(
                        msg_stream,
                        &Command::on_status("error", CODE_PLAY_FAILED, "Stream is already in use."),
                    )?;
                }
                None => {
                    self.conn.send_command(
                        msg_stream,
                        &Command::on_status("error", CODE_PLAY_FAILED, "Unknown stream."),
                    )?;
                }
            },
            Command::FcUnpublish { name, .. } => {
                let found = self.streams.iter().find_map(|(id, s)| match s {
                    ServerStream::Publishing { name: n }
                    | ServerStream::PublishPending { name: n }
                        if *n == name =>
                    {
                        Some(*id)
                    }
                    _ => None,
                });
                if let Some(id) = found {
                    self.end_publish(id);
                }
            }
            Command::CloseStream { .. } => self.end_publish(msg_stream),
            Command::DeleteStream { stream_id, .. }
                if stream_id >= 0.0 && stream_id <= f64::from(u32::MAX) =>
            {
                let id = stream_id as u32;
                self.end_publish(id);
                self.streams.retain(|(s, _)| *s != id);
            }
            _ => {}
        }
        Ok(())
    }
}

/// What a [`ClientSession`] does once connected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientRole {
    /// Play (pull) a stream.
    Play,
    /// Publish (push) a stream.
    Publish,
}

/// Settings for a [`ClientSession`].
///
/// Its `Debug` output redacts `stream` (which may be the stream key or carry one).
#[derive(Clone)]
pub struct ClientConfig {
    /// Play or publish.
    pub role: ClientRole,
    /// `tcUrl` sent in `connect`.
    pub tc_url: String,
    /// Application name sent in `connect`.
    pub app: String,
    /// Stream name to play or publish, including any query.
    pub stream: String,
    /// `flashVer` sent in `connect`.
    pub flash_ver: String,
    /// Outgoing chunk size announced after the handshake.
    pub chunk_size: u32,
    /// Buffer length announced to the server when playing (ms).
    pub buffer_ms: u32,
    /// Handshake time field (ms).
    pub epoch: u32,
    /// Seed for the handshake random bytes.
    pub seed: u64,
    /// Enhanced RTMP video FourCCs announced in `connect` (`fourCcList`, and for a publisher
    /// `videoFourCcInfoMap` with CanEncode). Empty sends a classic `connect`. A player gets
    /// the codecs it can receive by default; a publisher sets the codec it will send.
    pub video_fourccs: Vec<String>,
}

impl std::fmt::Debug for ClientConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientConfig")
            .field("role", &self.role)
            .field("tc_url", &self.tc_url)
            .field("app", &self.app)
            .field("stream", &crate::url::Redacted)
            .field("flash_ver", &self.flash_ver)
            .field("chunk_size", &self.chunk_size)
            .field("buffer_ms", &self.buffer_ms)
            .field("epoch", &self.epoch)
            .field("seed", &self.seed)
            .field("video_fourccs", &self.video_fourccs)
            .finish()
    }
}

impl ClientConfig {
    /// Settings for `url`, which must name a stream (`rtmp://host/app/stream`).
    pub fn from_url(url: &RtmpUrl, role: ClientRole) -> Result<Self, RtmpError> {
        let stream = url
            .stream
            .clone()
            .ok_or(RtmpError::InvalidUrl("missing stream name"))?;
        let flash_ver = match role {
            ClientRole::Play => "LNX 9,0,124,2",
            ClientRole::Publish => "FMLE/3.0 (compatible; gammity)",
        };
        Ok(Self {
            role,
            tc_url: url.tc_url(),
            app: url.app.clone(),
            stream,
            flash_ver: flash_ver.into(),
            chunk_size: DEFAULT_OUT_CHUNK_SIZE,
            buffer_ms: 3000,
            epoch: 0,
            seed: 0x0072_746d_7063_6c69,
            video_fourccs: match role {
                // Enhanced RTMP: we can receive AV1, HEVC and AVC in the extended layout.
                ClientRole::Play => ["av01", "hvc1", "avc1"].map(String::from).to_vec(),
                ClientRole::Publish => Vec::new(),
            },
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClientState {
    Handshake,
    Connecting,
    CreatingStream,
    Starting,
    Active,
    Failed,
}

/// Client role: plays or publishes one stream.
#[derive(Debug)]
pub struct ClientSession {
    config: ClientConfig,
    handshake: ClientHandshake,
    conn: Conn,
    state: ClientState,
    next_transaction: f64,
    connect_txn: f64,
    create_stream_txn: f64,
    stream_id: Option<u32>,
    server_codecs: Option<ServerVideoCodecs>,
}

impl ClientSession {
    /// A new session; C0+C1 are ready in [`take_output`](Self::take_output).
    pub fn new(config: ClientConfig) -> Result<Self, RtmpError> {
        let mut handshake = ClientHandshake::new(config.epoch, config.seed);
        let mut conn = Conn::new();
        handshake.start(&mut conn.out)?;
        Ok(Self {
            config,
            handshake,
            conn,
            state: ClientState::Handshake,
            next_transaction: 1.0,
            connect_txn: 0.0,
            create_stream_txn: 0.0,
            stream_id: None,
            server_codecs: None,
        })
    }

    /// Feeds received bytes. Errors are protocol errors: close the connection.
    pub fn push(&mut self, input: &[u8]) -> Result<(), RtmpError> {
        if self.handshake.is_done() {
            self.conn.reader.push(input);
        } else {
            match self.handshake.push(input, &mut self.conn.out)? {
                HandshakeStatus::InProgress => return Ok(()),
                HandshakeStatus::Done { remaining } => {
                    self.send_connect()?;
                    self.conn.reader.push(&remaining);
                }
            }
        }
        while let Some(msg) = self.conn.reader.next_message()? {
            self.handle(&msg)?;
        }
        self.conn.acknowledge()
    }

    /// The next event, if any.
    pub fn poll_event(&mut self) -> Option<SessionEvent> {
        self.conn.events.pop_front()
    }

    /// Bytes to send to the server.
    pub fn take_output(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.conn.out)
    }

    /// The message stream id, once `createStream` succeeded.
    pub fn stream_id(&self) -> Option<u32> {
        self.stream_id
    }

    /// The video codecs the server named in its `connect` reply (enhanced RTMP `fourCcList`
    /// or `videoFourCcInfoMap`); `None` before the reply and when it named none (a server
    /// that does not speak enhanced RTMP, or does not say).
    pub fn server_video_codecs(&self) -> Option<&ServerVideoCodecs> {
        self.server_codecs.as_ref()
    }

    /// Whether publishing or playing has started.
    pub fn is_active(&self) -> bool {
        self.state == ClientState::Active
    }

    /// Publish role: sends `@setDataFrame("onMetaData", metadata)`.
    pub fn send_metadata(&mut self, metadata: Amf0Value) -> Result<(), RtmpError> {
        let stream_id = self.publishing_stream()?;
        self.conn.send_data(
            stream_id,
            &DataMessage::SetDataFrame {
                name: "onMetaData".into(),
                value: metadata,
            },
        )
    }

    /// Publish role: sends a data message (`onCuePoint`) on the published stream.
    pub fn send_data(&mut self, data: &DataMessage) -> Result<(), RtmpError> {
        let stream_id = self.publishing_stream()?;
        self.conn.send_data(stream_id, data)
    }

    /// Publish role: sends an FLV audio tag body.
    pub fn send_audio(&mut self, timestamp_ms: u32, data: &[u8]) -> Result<(), RtmpError> {
        let stream_id = self.publishing_stream()?;
        self.conn
            .send_media(MediaKind::Audio, stream_id, timestamp_ms, data)
    }

    /// Publish role: sends an FLV video tag body.
    pub fn send_video(&mut self, timestamp_ms: u32, data: &[u8]) -> Result<(), RtmpError> {
        let stream_id = self.publishing_stream()?;
        self.conn
            .send_media(MediaKind::Video, stream_id, timestamp_ms, data)
    }

    /// Ends the publish or playback politely (`FCUnpublish` and `deleteStream`).
    pub fn close(&mut self) -> Result<(), RtmpError> {
        let Some(stream_id) = self.stream_id.take() else {
            return Ok(());
        };
        if self.config.role == ClientRole::Publish {
            let txn = self.next_txn();
            self.conn.send_command(
                0,
                &Command::FcUnpublish {
                    transaction_id: txn,
                    name: self.config.stream.clone(),
                },
            )?;
        }
        let txn = self.next_txn();
        self.conn.send_command(
            0,
            &Command::DeleteStream {
                transaction_id: txn,
                stream_id: f64::from(stream_id),
            },
        )?;
        self.state = ClientState::Failed;
        Ok(())
    }

    fn publishing_stream(&self) -> Result<u32, RtmpError> {
        match (self.config.role, self.state, self.stream_id) {
            (ClientRole::Publish, ClientState::Active, Some(id)) => Ok(id),
            _ => Err(RtmpError::InvalidState("not publishing")),
        }
    }

    fn next_txn(&mut self) -> f64 {
        let t = self.next_transaction;
        self.next_transaction += 1.0;
        t
    }

    fn send_connect(&mut self) -> Result<(), RtmpError> {
        self.conn
            .send_control(&ControlMessage::SetChunkSize(self.config.chunk_size))?;
        let mut object = vec![
            ("app".into(), Amf0Value::string(&self.config.app)),
            ("type".into(), Amf0Value::string("nonprivate")),
            ("flashVer".into(), Amf0Value::string(&self.config.flash_ver)),
            ("tcUrl".into(), Amf0Value::string(&self.config.tc_url)),
        ];
        let fourccs = &self.config.video_fourccs;
        match self.config.role {
            ClientRole::Play => {
                object.extend([
                    ("fpad".into(), Amf0Value::Boolean(false)),
                    ("capabilities".into(), Amf0Value::Number(15.0)),
                    ("audioCodecs".into(), Amf0Value::Number(4071.0)),
                    ("videoCodecs".into(), Amf0Value::Number(252.0)),
                    ("videoFunction".into(), Amf0Value::Number(1.0)),
                ]);
                if !fourccs.is_empty() {
                    object.push((
                        "fourCcList".into(),
                        Amf0Value::StrictArray(fourccs.iter().map(Amf0Value::string).collect()),
                    ));
                }
            }
            ClientRole::Publish if !fourccs.is_empty() => {
                object.extend(fourcc_properties(fourccs, FOURCC_CAN_ENCODE));
            }
            ClientRole::Publish => {}
        }
        let txn = self.next_txn();
        self.connect_txn = txn;
        self.conn.send_command(
            0,
            &Command::Connect {
                transaction_id: txn,
                command_object: object,
                args: vec![],
            },
        )?;
        self.state = ClientState::Connecting;
        Ok(())
    }

    fn fail(&mut self, status: Status) {
        self.state = ClientState::Failed;
        self.conn
            .events
            .push_back(SessionEvent::Rejected { status });
    }

    fn handle(&mut self, msg: &Message) -> Result<(), RtmpError> {
        let ours = self.stream_id.is_some_and(|id| id == msg.stream_id);
        match msg.type_id {
            message_type::COMMAND_AMF0 | message_type::COMMAND_AMF3 => {
                let cmd = Command::decode_message(msg.type_id, &msg.payload)?;
                self.handle_command(msg.stream_id, cmd)
            }
            message_type::DATA_AMF0 | message_type::DATA_AMF3 => {
                if ours && let Ok(data) = DataMessage::decode_message(msg.type_id, &msg.payload) {
                    if let Some(value) = data.metadata() {
                        self.conn.events.push_back(SessionEvent::Metadata {
                            stream_id: msg.stream_id,
                            value: value.clone(),
                        });
                    } else if let DataMessage::Other { name, values } = data
                        && self.config.role == ClientRole::Play
                    {
                        self.conn.events.push_back(SessionEvent::Data {
                            stream_id: msg.stream_id,
                            name,
                            values,
                        });
                    }
                }
                Ok(())
            }
            message_type::AUDIO | message_type::VIDEO => {
                if ours && self.config.role == ClientRole::Play && !msg.payload.is_empty() {
                    let kind = if msg.type_id == message_type::AUDIO {
                        MediaKind::Audio
                    } else {
                        MediaKind::Video
                    };
                    self.conn.events.push_back(SessionEvent::Media(Media {
                        kind,
                        stream_id: msg.stream_id,
                        timestamp_ms: msg.timestamp,
                        data: msg.payload.clone(),
                    }));
                }
                Ok(())
            }
            _ => {
                if let Some(UserControlEvent::StreamEof(id)) = self.conn.handle_control(msg)?
                    && Some(id) == self.stream_id
                    && self.state == ClientState::Active
                {
                    self.conn
                        .events
                        .push_back(SessionEvent::StreamEnded { stream_id: id });
                }
                Ok(())
            }
        }
    }

    fn handle_command(&mut self, msg_stream: u32, cmd: Command) -> Result<(), RtmpError> {
        match cmd {
            Command::Result {
                transaction_id,
                command_object,
                args,
            } => {
                if self.state == ClientState::Connecting && transaction_id == self.connect_txn {
                    let mut objects = vec![&command_object];
                    objects.extend(args.iter());
                    self.server_codecs = ServerVideoCodecs::from_reply(&objects);
                    self.conn.events.push_back(SessionEvent::Connected);
                    self.request_stream()?;
                } else if self.state == ClientState::CreatingStream
                    && transaction_id == self.create_stream_txn
                {
                    let id = args
                        .iter()
                        .find_map(Amf0Value::as_number)
                        .filter(|n| *n >= 1.0 && *n <= f64::from(u32::MAX) && n.fract() == 0.0)
                        .ok_or(RtmpError::InvalidCommand("createStream result"))?;
                    self.start_stream(id as u32)?;
                }
            }
            Command::Error { transaction_id, .. }
                if transaction_id == self.connect_txn
                    || transaction_id == self.create_stream_txn =>
            {
                let status = cmd.status().unwrap_or(Status {
                    level: "error".into(),
                    code: "NetConnection.Call.Failed".into(),
                    description: String::new(),
                });
                self.fail(status);
            }
            Command::OnStatus { ref info, .. } => {
                let status = Status::from_object(info);
                self.conn.events.push_back(SessionEvent::Status {
                    stream_id: msg_stream,
                    status: status.clone(),
                });
                self.handle_status(msg_stream, status);
            }
            _ => {}
        }
        Ok(())
    }

    fn handle_status(&mut self, msg_stream: u32, status: Status) {
        if self.state == ClientState::Failed {
            return;
        }
        if status.is_error() {
            self.fail(status);
            return;
        }
        let Some(stream_id) = self.stream_id else {
            return;
        };
        if msg_stream != stream_id && msg_stream != 0 {
            return;
        }
        match (self.config.role, status.code.as_str()) {
            (ClientRole::Publish, "NetStream.Publish.Start")
                if self.state == ClientState::Starting =>
            {
                self.state = ClientState::Active;
                self.conn
                    .events
                    .push_back(SessionEvent::Publishing { stream_id });
            }
            (ClientRole::Play, "NetStream.Play.Start") if self.state == ClientState::Starting => {
                self.state = ClientState::Active;
                self.conn
                    .events
                    .push_back(SessionEvent::Playing { stream_id });
            }
            (
                ClientRole::Play,
                "NetStream.Play.UnpublishNotify"
                | "NetStream.Play.Stop"
                | "NetStream.Play.Complete",
            ) if self.state == ClientState::Active => {
                self.conn
                    .events
                    .push_back(SessionEvent::StreamEnded { stream_id });
            }
            _ => {}
        }
    }

    fn request_stream(&mut self) -> Result<(), RtmpError> {
        if self.config.role == ClientRole::Publish {
            let name = self.config.stream.clone();
            let t = self.next_txn();
            self.conn.send_command(
                0,
                &Command::ReleaseStream {
                    transaction_id: t,
                    name: name.clone(),
                },
            )?;
            let t = self.next_txn();
            self.conn.send_command(
                0,
                &Command::FcPublish {
                    transaction_id: t,
                    name,
                },
            )?;
        }
        let t = self.next_txn();
        self.create_stream_txn = t;
        self.conn
            .send_command(0, &Command::CreateStream { transaction_id: t })?;
        self.state = ClientState::CreatingStream;
        Ok(())
    }

    fn start_stream(&mut self, stream_id: u32) -> Result<(), RtmpError> {
        self.stream_id = Some(stream_id);
        let name = self.config.stream.clone();
        let t = self.next_txn();
        match self.config.role {
            ClientRole::Publish => {
                self.conn.send_command(
                    stream_id,
                    &Command::Publish {
                        transaction_id: t,
                        name,
                        publish_type: "live".into(),
                    },
                )?;
            }
            ClientRole::Play => {
                self.conn.send_command(
                    stream_id,
                    &Command::Play {
                        transaction_id: t,
                        name,
                        start: Some(-2000.0),
                        duration: None,
                        reset: None,
                    },
                )?;
                self.conn.send_control(&ControlMessage::UserControl(
                    UserControlEvent::SetBufferLength {
                        stream_id,
                        buffer_ms: self.config.buffer_ms,
                    },
                ))?;
            }
        }
        self.state = ClientState::Starting;
        Ok(())
    }
}
