//! Typed NetConnection/NetStream commands and data messages.
//!
//! A command message body is an AMF0 sequence: name, transaction id, command object, arguments.
//! AMF3 command and data messages (types 17 and 15) are accepted when their body is AMF0 after
//! the leading 0 byte, which is what every encoder in practice sends.

use crate::amf0::{self, Amf0Object, Amf0Value, object_get};
use crate::error::RtmpError;
use crate::message_type;

/// A command message (type 20, or type 17 with an AMF0 body).
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    /// `connect` from a client.
    Connect {
        /// Transaction id (1 by convention).
        transaction_id: f64,
        /// Command object: `app`, `tcUrl`, `flashVer`, ...
        command_object: Amf0Object,
        /// Optional user arguments.
        args: Vec<Amf0Value>,
    },
    /// `_result`: a successful response.
    Result {
        /// Transaction id of the request.
        transaction_id: f64,
        /// Properties object (or null).
        command_object: Amf0Value,
        /// Response values (information object, or the stream id for `createStream`).
        args: Vec<Amf0Value>,
    },
    /// `_error`: a failed response.
    Error {
        /// Transaction id of the request.
        transaction_id: f64,
        /// Properties object (or null).
        command_object: Amf0Value,
        /// Error information.
        args: Vec<Amf0Value>,
    },
    /// `releaseStream(name)` (FMLE-style publish preamble).
    ReleaseStream {
        /// Transaction id.
        transaction_id: f64,
        /// Stream name, including any query.
        name: String,
    },
    /// `FCPublish(name)`.
    FcPublish {
        /// Transaction id.
        transaction_id: f64,
        /// Stream name, including any query.
        name: String,
    },
    /// `FCUnpublish(name)`.
    FcUnpublish {
        /// Transaction id.
        transaction_id: f64,
        /// Stream name, including any query.
        name: String,
    },
    /// `createStream()`.
    CreateStream {
        /// Transaction id.
        transaction_id: f64,
    },
    /// `deleteStream(stream_id)`.
    DeleteStream {
        /// Transaction id.
        transaction_id: f64,
        /// Message stream id to delete.
        stream_id: f64,
    },
    /// `closeStream()` sent on the message stream to close.
    CloseStream {
        /// Transaction id.
        transaction_id: f64,
    },
    /// `publish(name, type)`.
    Publish {
        /// Transaction id.
        transaction_id: f64,
        /// Stream name, including any query.
        name: String,
        /// Publishing type (`live`, `record`, `append`).
        publish_type: String,
    },
    /// `play(name, start, duration, reset)`.
    Play {
        /// Transaction id.
        transaction_id: f64,
        /// Stream name, including any query.
        name: String,
        /// Start position or -2/-1 (live), in the unit the client chose.
        start: Option<f64>,
        /// Duration (-1 for all).
        duration: Option<f64>,
        /// Whether to flush previous playlists.
        reset: Option<bool>,
    },
    /// `onStatus(null, info)`.
    OnStatus {
        /// Transaction id (0 by convention).
        transaction_id: f64,
        /// Information object with `level`, `code` and `description`.
        info: Amf0Object,
    },
    /// Any other command.
    Other {
        /// Command name.
        name: String,
        /// Transaction id (0 when absent).
        transaction_id: f64,
        /// Command object and arguments.
        args: Vec<Amf0Value>,
    },
}

/// The fields of an `onStatus` information object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    /// `status`, `warning` or `error`.
    pub level: String,
    /// For example `NetStream.Publish.Start`.
    pub code: String,
    /// Human-readable description.
    pub description: String,
}

impl Status {
    /// Whether the level is `error`.
    pub fn is_error(&self) -> bool {
        self.level == "error"
    }

    /// The AMF0 information object for this status.
    pub fn to_object(&self) -> Amf0Object {
        vec![
            ("level".into(), Amf0Value::string(&self.level)),
            ("code".into(), Amf0Value::string(&self.code)),
            ("description".into(), Amf0Value::string(&self.description)),
        ]
    }

    /// Reads the status fields from an information object.
    pub fn from_object(info: &[(String, Amf0Value)]) -> Self {
        let field = |k: &str| {
            object_get(info, k)
                .and_then(Amf0Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        Self {
            level: field("level"),
            code: field("code"),
            description: field("description"),
        }
    }
}

impl Command {
    /// Builds an `onStatus` command.
    pub fn on_status(level: &str, code: &str, description: &str) -> Self {
        Self::OnStatus {
            transaction_id: 0.0,
            info: Status {
                level: level.into(),
                code: code.into(),
                description: description.into(),
            }
            .to_object(),
        }
    }

    /// The command name as sent on the wire.
    pub fn name(&self) -> &str {
        match self {
            Self::Connect { .. } => "connect",
            Self::Result { .. } => "_result",
            Self::Error { .. } => "_error",
            Self::ReleaseStream { .. } => "releaseStream",
            Self::FcPublish { .. } => "FCPublish",
            Self::FcUnpublish { .. } => "FCUnpublish",
            Self::CreateStream { .. } => "createStream",
            Self::DeleteStream { .. } => "deleteStream",
            Self::CloseStream { .. } => "closeStream",
            Self::Publish { .. } => "publish",
            Self::Play { .. } => "play",
            Self::OnStatus { .. } => "onStatus",
            Self::Other { name, .. } => name,
        }
    }

    /// The transaction id.
    pub fn transaction_id(&self) -> f64 {
        match self {
            Self::Connect { transaction_id, .. }
            | Self::Result { transaction_id, .. }
            | Self::Error { transaction_id, .. }
            | Self::ReleaseStream { transaction_id, .. }
            | Self::FcPublish { transaction_id, .. }
            | Self::FcUnpublish { transaction_id, .. }
            | Self::CreateStream { transaction_id }
            | Self::DeleteStream { transaction_id, .. }
            | Self::CloseStream { transaction_id }
            | Self::Publish { transaction_id, .. }
            | Self::Play { transaction_id, .. }
            | Self::OnStatus { transaction_id, .. }
            | Self::Other { transaction_id, .. } => *transaction_id,
        }
    }

    /// The status fields, for `onStatus` and for `_result`/`_error` with an information object.
    pub fn status(&self) -> Option<Status> {
        match self {
            Self::OnStatus { info, .. } => Some(Status::from_object(info)),
            Self::Result { args, .. } | Self::Error { args, .. } => args
                .iter()
                .find_map(Amf0Value::as_object)
                .map(|o| Status::from_object(o)),
            _ => None,
        }
    }

    /// Decodes a command from a message of type 20 or 17.
    pub fn decode_message(type_id: u8, payload: &[u8]) -> Result<Self, RtmpError> {
        Self::decode_message_bounded(type_id, payload, amf0::DEFAULT_MAX_VALUES)
    }

    /// Decodes a command from a message of type 20 or 17, decoding at most `max_values` AMF0
    /// values (see [`amf0::decode_all_bounded`]).
    pub fn decode_message_bounded(
        type_id: u8,
        payload: &[u8],
        max_values: usize,
    ) -> Result<Self, RtmpError> {
        let body = match type_id {
            message_type::COMMAND_AMF0 => payload,
            message_type::COMMAND_AMF3 => strip_amf3_prefix(payload),
            _ => return Err(RtmpError::InvalidCommand("not a command message")),
        };
        Self::from_values(amf0::decode_all_bounded(body, max_values)?)
    }

    /// Decodes a command from an AMF0 body.
    pub fn decode(body: &[u8]) -> Result<Self, RtmpError> {
        Self::from_values(amf0::decode_all(body)?)
    }

    /// Builds a command from decoded AMF0 values.
    pub fn from_values(values: Vec<Amf0Value>) -> Result<Self, RtmpError> {
        let mut it = values.into_iter();
        let name = match it.next() {
            Some(Amf0Value::String(s)) => s,
            _ => return Err(RtmpError::InvalidCommand("missing command name")),
        };
        let transaction_id = it.next().and_then(|v| v.as_number()).unwrap_or(0.0);
        let rest: Vec<Amf0Value> = it.collect();
        // rest[0] is the command object (usually null), rest[1..] are the arguments.
        let arg_str = |i: usize| rest.get(i).and_then(Amf0Value::as_str).map(str::to_owned);
        let arg_num = |i: usize| rest.get(i).and_then(Amf0Value::as_number);
        Ok(match name.as_str() {
            "connect" => {
                let mut rest = rest.into_iter();
                let command_object = match rest.next() {
                    Some(Amf0Value::Object(o) | Amf0Value::EcmaArray(o)) => o,
                    _ => return Err(RtmpError::InvalidCommand("connect without command object")),
                };
                Self::Connect {
                    transaction_id,
                    command_object,
                    args: rest.collect(),
                }
            }
            "_result" | "_error" => {
                let mut rest = rest.into_iter();
                let command_object = rest.next().unwrap_or(Amf0Value::Null);
                let args = rest.collect();
                if name == "_result" {
                    Self::Result {
                        transaction_id,
                        command_object,
                        args,
                    }
                } else {
                    Self::Error {
                        transaction_id,
                        command_object,
                        args,
                    }
                }
            }
            "releaseStream" => Self::ReleaseStream {
                transaction_id,
                name: arg_str(1).unwrap_or_default(),
            },
            "FCPublish" => Self::FcPublish {
                transaction_id,
                name: arg_str(1).unwrap_or_default(),
            },
            "FCUnpublish" => Self::FcUnpublish {
                transaction_id,
                name: arg_str(1).unwrap_or_default(),
            },
            "createStream" => Self::CreateStream { transaction_id },
            "deleteStream" => Self::DeleteStream {
                transaction_id,
                stream_id: arg_num(1).ok_or(RtmpError::InvalidCommand("deleteStream id"))?,
            },
            "closeStream" => Self::CloseStream { transaction_id },
            "publish" => Self::Publish {
                transaction_id,
                name: arg_str(1).ok_or(RtmpError::InvalidCommand("publish name"))?,
                publish_type: arg_str(2).unwrap_or_else(|| "live".to_owned()),
            },
            "play" => Self::Play {
                transaction_id,
                name: arg_str(1).ok_or(RtmpError::InvalidCommand("play name"))?,
                start: arg_num(2),
                duration: arg_num(3),
                reset: rest.get(4).and_then(Amf0Value::as_bool),
            },
            "onStatus" => Self::OnStatus {
                transaction_id,
                info: rest
                    .iter()
                    .find_map(Amf0Value::as_object)
                    .cloned()
                    .unwrap_or_default(),
            },
            _ => Self::Other {
                name,
                transaction_id,
                args: rest,
            },
        })
    }

    /// The AMF0 values of this command.
    pub fn to_values(&self) -> Vec<Amf0Value> {
        let head = |rest: Vec<Amf0Value>| {
            let mut v = vec![
                Amf0Value::string(self.name()),
                Amf0Value::Number(self.transaction_id()),
            ];
            v.extend(rest);
            v
        };
        match self {
            Self::Connect {
                command_object,
                args,
                ..
            } => {
                let mut rest = vec![Amf0Value::Object(command_object.clone())];
                rest.extend(args.iter().cloned());
                head(rest)
            }
            Self::Result {
                command_object,
                args,
                ..
            }
            | Self::Error {
                command_object,
                args,
                ..
            } => {
                let mut rest = vec![command_object.clone()];
                rest.extend(args.iter().cloned());
                head(rest)
            }
            Self::ReleaseStream { name, .. }
            | Self::FcPublish { name, .. }
            | Self::FcUnpublish { name, .. } => {
                head(vec![Amf0Value::Null, Amf0Value::string(name)])
            }
            Self::CreateStream { .. } | Self::CloseStream { .. } => head(vec![Amf0Value::Null]),
            Self::DeleteStream { stream_id, .. } => {
                head(vec![Amf0Value::Null, Amf0Value::Number(*stream_id)])
            }
            Self::Publish {
                name, publish_type, ..
            } => head(vec![
                Amf0Value::Null,
                Amf0Value::string(name),
                Amf0Value::string(publish_type),
            ]),
            Self::Play {
                name,
                start,
                duration,
                reset,
                ..
            } => {
                let mut rest = vec![Amf0Value::Null, Amf0Value::string(name)];
                // Optional arguments are positional: stop at the first absent one.
                if let Some(start) = start {
                    rest.push(Amf0Value::Number(*start));
                    if let Some(duration) = duration {
                        rest.push(Amf0Value::Number(*duration));
                        if let Some(reset) = reset {
                            rest.push(Amf0Value::Boolean(*reset));
                        }
                    }
                }
                head(rest)
            }
            Self::OnStatus { info, .. } => {
                head(vec![Amf0Value::Null, Amf0Value::Object(info.clone())])
            }
            Self::Other { args, .. } => head(args.clone()),
        }
    }

    /// The AMF0 body of this command.
    pub fn encode(&self) -> Vec<u8> {
        amf0::encode_all(&self.to_values())
    }
}

/// A data message (type 18, or type 15 with an AMF0 body).
#[derive(Debug, Clone, PartialEq)]
pub enum DataMessage {
    /// `@setDataFrame("onMetaData", metadata)` sent by a publisher.
    SetDataFrame {
        /// Handler name, normally `onMetaData`.
        name: String,
        /// The metadata value (usually an ECMA array).
        value: Amf0Value,
    },
    /// `onMetaData(metadata)` as sent to players.
    OnMetaData(Amf0Value),
    /// `@clearDataFrame("onMetaData")`.
    ClearDataFrame(String),
    /// Any other data message.
    Other {
        /// Handler name.
        name: String,
        /// Remaining values.
        values: Vec<Amf0Value>,
    },
}

impl DataMessage {
    /// Decodes a data message from a message of type 18 or 15.
    pub fn decode_message(type_id: u8, payload: &[u8]) -> Result<Self, RtmpError> {
        Self::decode_message_bounded(type_id, payload, amf0::DEFAULT_MAX_VALUES)
    }

    /// Decodes a data message from a message of type 18 or 15, decoding at most
    /// `max_values` AMF0 values (see [`amf0::decode_all_bounded`]).
    pub fn decode_message_bounded(
        type_id: u8,
        payload: &[u8],
        max_values: usize,
    ) -> Result<Self, RtmpError> {
        let body = match type_id {
            message_type::DATA_AMF0 => payload,
            message_type::DATA_AMF3 => strip_amf3_prefix(payload),
            _ => return Err(RtmpError::InvalidCommand("not a data message")),
        };
        let mut it = amf0::decode_all_bounded(body, max_values)?.into_iter();
        let name = match it.next() {
            Some(Amf0Value::String(s)) => s,
            _ => return Err(RtmpError::InvalidCommand("missing data handler name")),
        };
        Ok(match name.as_str() {
            "@setDataFrame" => {
                let handler = match it.next() {
                    Some(Amf0Value::String(s)) => s,
                    _ => return Err(RtmpError::InvalidCommand("@setDataFrame handler")),
                };
                Self::SetDataFrame {
                    name: handler,
                    value: it.next().unwrap_or(Amf0Value::Null),
                }
            }
            "onMetaData" => Self::OnMetaData(it.next().unwrap_or(Amf0Value::Null)),
            "@clearDataFrame" => Self::ClearDataFrame(
                it.next()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_default(),
            ),
            _ => Self::Other {
                name,
                values: it.collect(),
            },
        })
    }

    /// The metadata carried by `@setDataFrame("onMetaData", ..)` or `onMetaData(..)`.
    pub fn metadata(&self) -> Option<&Amf0Value> {
        match self {
            Self::SetDataFrame { name, value } if name == "onMetaData" => Some(value),
            Self::OnMetaData(v) => Some(v),
            _ => None,
        }
    }

    /// The AMF0 body (for message type 18).
    pub fn encode(&self) -> Vec<u8> {
        let values = match self {
            Self::SetDataFrame { name, value } => vec![
                Amf0Value::string("@setDataFrame"),
                Amf0Value::string(name),
                value.clone(),
            ],
            Self::OnMetaData(v) => vec![Amf0Value::string("onMetaData"), v.clone()],
            Self::ClearDataFrame(name) => vec![
                Amf0Value::string("@clearDataFrame"),
                Amf0Value::string(name),
            ],
            Self::Other { name, values } => {
                let mut v = vec![Amf0Value::string(name)];
                v.extend(values.iter().cloned());
                v
            }
        };
        amf0::encode_all(&values)
    }
}

fn strip_amf3_prefix(payload: &[u8]) -> &[u8] {
    match payload.first() {
        Some(0) => &payload[1..],
        _ => payload,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn round_trip(c: &Command) {
        let back = Command::decode(&c.encode()).expect("decode");
        assert_eq!(&back, c);
    }

    #[test]
    fn commands_round_trip() {
        round_trip(&Command::Connect {
            transaction_id: 1.0,
            command_object: vec![
                ("app".into(), Amf0Value::string("live")),
                ("tcUrl".into(), Amf0Value::string("rtmp://127.0.0.1/live")),
            ],
            args: vec![],
        });
        round_trip(&Command::Result {
            transaction_id: 4.0,
            command_object: Amf0Value::Null,
            args: vec![Amf0Value::Number(1.0)],
        });
        round_trip(&Command::Error {
            transaction_id: 1.0,
            command_object: Amf0Value::Null,
            args: vec![Amf0Value::Object(
                Status {
                    level: "error".into(),
                    code: "NetConnection.Connect.Rejected".into(),
                    description: "no".into(),
                }
                .to_object(),
            )],
        });
        round_trip(&Command::ReleaseStream {
            transaction_id: 2.0,
            name: "test?key=a".into(),
        });
        round_trip(&Command::FcPublish {
            transaction_id: 3.0,
            name: "test".into(),
        });
        round_trip(&Command::FcUnpublish {
            transaction_id: 6.0,
            name: "test".into(),
        });
        round_trip(&Command::CreateStream {
            transaction_id: 4.0,
        });
        round_trip(&Command::DeleteStream {
            transaction_id: 7.0,
            stream_id: 1.0,
        });
        round_trip(&Command::CloseStream {
            transaction_id: 0.0,
        });
        round_trip(&Command::Publish {
            transaction_id: 5.0,
            name: "test".into(),
            publish_type: "live".into(),
        });
        round_trip(&Command::Play {
            transaction_id: 5.0,
            name: "test".into(),
            start: Some(-2000.0),
            duration: None,
            reset: None,
        });
        round_trip(&Command::on_status(
            "status",
            "NetStream.Publish.Start",
            "Started",
        ));
        round_trip(&Command::Other {
            name: "getStreamLength".into(),
            transaction_id: 9.0,
            args: vec![Amf0Value::Null, Amf0Value::string("x")],
        });
    }

    #[test]
    fn status_is_extracted() {
        let c = Command::on_status("error", "NetStream.Publish.BadName", "taken");
        let s = c.status().expect("status");
        assert!(s.is_error());
        assert_eq!(s.code, "NetStream.Publish.BadName");
    }

    #[test]
    fn amf3_command_with_amf0_body() {
        let mut payload = vec![0u8];
        payload.extend(
            Command::CreateStream {
                transaction_id: 2.0,
            }
            .encode(),
        );
        assert_eq!(
            Command::decode_message(message_type::COMMAND_AMF3, &payload),
            Ok(Command::CreateStream {
                transaction_id: 2.0
            })
        );
    }

    #[test]
    fn data_messages_round_trip() {
        let meta = Amf0Value::EcmaArray(vec![("width".into(), Amf0Value::Number(160.0))]);
        for d in [
            DataMessage::SetDataFrame {
                name: "onMetaData".into(),
                value: meta.clone(),
            },
            DataMessage::OnMetaData(meta.clone()),
            DataMessage::ClearDataFrame("onMetaData".into()),
            DataMessage::Other {
                name: "onTextData".into(),
                values: vec![Amf0Value::Null],
            },
        ] {
            let back = DataMessage::decode_message(message_type::DATA_AMF0, &d.encode());
            assert_eq!(back.as_ref(), Ok(&d));
        }
        assert!(
            DataMessage::SetDataFrame {
                name: "onMetaData".into(),
                value: meta
            }
            .metadata()
            .is_some()
        );
    }

    #[test]
    fn malformed_commands_are_errors() {
        assert!(Command::decode(&[]).is_err());
        assert!(Command::decode(&amf0::encode_all(&[Amf0Value::Number(1.0)])).is_err());
        assert!(
            Command::decode(&amf0::encode_all(&[
                Amf0Value::string("publish"),
                Amf0Value::Number(1.0),
                Amf0Value::Null,
            ]))
            .is_err()
        );
    }

    proptest! {
        #[test]
        fn random_bytes_never_panic(bytes in prop::collection::vec(any::<u8>(), 0..256)) {
            let _ = Command::decode_message(message_type::COMMAND_AMF0, &bytes);
            let _ = Command::decode_message(message_type::COMMAND_AMF3, &bytes);
            let _ = DataMessage::decode_message(message_type::DATA_AMF0, &bytes);
        }
    }
}
