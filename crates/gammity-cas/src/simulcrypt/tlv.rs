//! The generic message format of ETSI TS 103 197 (DVB Simulcrypt head-end interfaces).
//!
//! Every message is `protocol_version` (1 byte), `message_type` (2), `message_length` (2) and
//! `message_length` bytes of parameters; every parameter is `parameter_type` (2),
//! `parameter_length` (2) and the value. All integers are big-endian.
//!
//! This codec only frames: it knows nothing about which parameters a message type needs (see
//! [`super::ecmg`] and [`super::emmg`]). It never panics on malformed input and refuses
//! messages longer than [`MAX_MESSAGE`].

use std::fmt;

/// Longest message accepted or written (header included), 64 KiB.
pub const MAX_MESSAGE: usize = 64 * 1024;

/// Length of the message header.
pub const HEADER_LEN: usize = 5;

/// A framing problem. The error status codes of both interfaces have the same values for
/// these cases.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TlvError {
    /// `message_length` makes the message longer than [`MAX_MESSAGE`].
    #[error("message of {0} bytes is too long")]
    TooLong(usize),
    /// A parameter runs past the end of the message.
    #[error("parameter runs past the end of the message")]
    Truncated,
}

/// One parameter: type and raw value.
#[derive(Clone, PartialEq, Eq)]
pub struct Param {
    /// `parameter_type`.
    pub kind: u16,
    /// The value.
    pub value: Vec<u8>,
}

/// Values are not printed: some parameters carry control words, ECMs or EMMs (CAS-AD-10).
impl fmt::Debug for Param {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Param({:#06x}, {} bytes)", self.kind, self.value.len())
    }
}

/// One message with its parameters in wire order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    /// `protocol_version`.
    pub version: u8,
    /// `message_type`.
    pub kind: u16,
    /// The parameters in wire order.
    pub params: Vec<Param>,
}

impl Message {
    /// A message without parameters.
    #[must_use]
    pub fn new(version: u8, kind: u16) -> Self {
        Self {
            version,
            kind,
            params: Vec::new(),
        }
    }

    /// Appends a parameter.
    #[must_use]
    pub fn with(mut self, kind: u16, value: impl Into<Vec<u8>>) -> Self {
        self.push(kind, value);
        self
    }

    /// Appends a parameter.
    pub fn push(&mut self, kind: u16, value: impl Into<Vec<u8>>) {
        self.params.push(Param {
            kind,
            value: value.into(),
        });
    }

    /// Appends a `u8` parameter.
    pub fn push_u8(&mut self, kind: u16, v: u8) {
        self.push(kind, vec![v]);
    }

    /// Appends a `u16` parameter.
    pub fn push_u16(&mut self, kind: u16, v: u16) {
        self.push(kind, v.to_be_bytes().to_vec());
    }

    /// Appends a `u32` parameter.
    pub fn push_u32(&mut self, kind: u16, v: u32) {
        self.push(kind, v.to_be_bytes().to_vec());
    }

    /// The length of the encoded message.
    #[must_use]
    pub fn encoded_len(&self) -> usize {
        HEADER_LEN + self.params.iter().map(|p| 4 + p.value.len()).sum::<usize>()
    }

    /// Writes the message to `out`. Fails when it would exceed [`MAX_MESSAGE`] or a parameter
    /// is longer than 65535 bytes.
    pub fn encode(&self, out: &mut Vec<u8>) -> Result<(), TlvError> {
        let len = self.encoded_len();
        if len > MAX_MESSAGE
            || self
                .params
                .iter()
                .any(|p| p.value.len() > usize::from(u16::MAX))
        {
            return Err(TlvError::TooLong(len));
        }
        let body = u16::try_from(len - HEADER_LEN).map_err(|_| TlvError::TooLong(len))?;
        out.reserve(len);
        out.push(self.version);
        out.extend_from_slice(&self.kind.to_be_bytes());
        out.extend_from_slice(&body.to_be_bytes());
        for p in &self.params {
            out.extend_from_slice(&p.kind.to_be_bytes());
            out.extend_from_slice(&(p.value.len() as u16).to_be_bytes());
            out.extend_from_slice(&p.value);
        }
        Ok(())
    }

    /// The encoded message.
    pub fn to_bytes(&self) -> Result<Vec<u8>, TlvError> {
        let mut out = Vec::new();
        self.encode(&mut out)?;
        Ok(out)
    }

    /// Decodes the first message of `buf`: `Ok(None)` when `buf` does not hold a whole message
    /// yet, else the message and the number of bytes it used.
    pub fn decode(buf: &[u8]) -> Result<Option<(Self, usize)>, TlvError> {
        let Some(header) = buf.get(..HEADER_LEN) else {
            return Ok(None);
        };
        let body = usize::from(u16::from_be_bytes([header[3], header[4]]));
        let total = HEADER_LEN + body;
        if total > MAX_MESSAGE {
            return Err(TlvError::TooLong(total));
        }
        let Some(bytes) = buf.get(HEADER_LEN..total) else {
            return Ok(None);
        };
        let mut params = Vec::new();
        let mut rest = bytes;
        while !rest.is_empty() {
            let (Some(t), Some(l)) = (rest.get(0..2), rest.get(2..4)) else {
                return Err(TlvError::Truncated);
            };
            let len = usize::from(u16::from_be_bytes([l[0], l[1]]));
            let value = rest.get(4..4 + len).ok_or(TlvError::Truncated)?;
            params.push(Param {
                kind: u16::from_be_bytes([t[0], t[1]]),
                value: value.to_vec(),
            });
            rest = &rest[4 + len..];
        }
        Ok(Some((
            Self {
                version: header[0],
                kind: u16::from_be_bytes([header[1], header[2]]),
                params,
            },
            total,
        )))
    }

    /// The first value of parameter `kind`.
    #[must_use]
    pub fn get(&self, kind: u16) -> Option<&[u8]> {
        self.params
            .iter()
            .find(|p| p.kind == kind)
            .map(|p| p.value.as_slice())
    }

    /// Every value of parameter `kind`, in wire order.
    pub fn all(&self, kind: u16) -> impl Iterator<Item = &[u8]> + '_ {
        self.params
            .iter()
            .filter(move |p| p.kind == kind)
            .map(|p| p.value.as_slice())
    }
}

/// Why a typed message could not be read from a [`Message`]; maps onto the error status codes
/// of the interface (see [`super::ecmg::status`] and [`super::emmg::status`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ParamError {
    /// The message type is not one of the interface.
    #[error("unknown message type {0:#06x}")]
    UnknownMessage(u16),
    /// A mandatory parameter is missing.
    #[error("missing parameter {0:#06x}")]
    Missing(u16),
    /// A parameter has the wrong length for its type.
    #[error("parameter {0:#06x} has an inconsistent length")]
    BadLength(u16),
    /// A parameter has a value that is not allowed.
    #[error("parameter {0:#06x} has an invalid value")]
    BadValue(u16),
}

/// Typed reading of parameters.
pub(crate) trait Params {
    fn u8_of(&self, kind: u16) -> Result<u8, ParamError>;
    fn u16_of(&self, kind: u16) -> Result<u16, ParamError>;
    fn u32_of(&self, kind: u16) -> Result<u32, ParamError>;
    fn opt_u8(&self, kind: u16) -> Result<Option<u8>, ParamError>;
    fn opt_u16(&self, kind: u16) -> Result<Option<u16>, ParamError>;
    fn bytes_of(&self, kind: u16) -> Result<Vec<u8>, ParamError>;
}

fn fixed<const N: usize>(kind: u16, v: &[u8]) -> Result<[u8; N], ParamError> {
    v.try_into().map_err(|_| ParamError::BadLength(kind))
}

impl Params for Message {
    fn u8_of(&self, kind: u16) -> Result<u8, ParamError> {
        self.opt_u8(kind)?.ok_or(ParamError::Missing(kind))
    }

    fn u16_of(&self, kind: u16) -> Result<u16, ParamError> {
        self.opt_u16(kind)?.ok_or(ParamError::Missing(kind))
    }

    fn u32_of(&self, kind: u16) -> Result<u32, ParamError> {
        let v = self.get(kind).ok_or(ParamError::Missing(kind))?;
        Ok(u32::from_be_bytes(fixed::<4>(kind, v)?))
    }

    fn opt_u8(&self, kind: u16) -> Result<Option<u8>, ParamError> {
        self.get(kind)
            .map(|v| fixed::<1>(kind, v).map(|b| b[0]))
            .transpose()
    }

    fn opt_u16(&self, kind: u16) -> Result<Option<u16>, ParamError> {
        self.get(kind)
            .map(|v| fixed::<2>(kind, v).map(u16::from_be_bytes))
            .transpose()
    }

    fn bytes_of(&self, kind: u16) -> Result<Vec<u8>, ParamError> {
        self.get(kind)
            .map(<[u8]>::to_vec)
            .ok_or(ParamError::Missing(kind))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_partial_input() {
        let m = Message::new(3, 0x0001)
            .with(0x000E, 7u16.to_be_bytes())
            .with(0x0001, 0x7F01_0000u32.to_be_bytes());
        let bytes = m.to_bytes().unwrap();
        assert_eq!(&bytes[..5], &[3, 0x00, 0x01, 0x00, 14]);
        for n in 0..bytes.len() {
            assert_eq!(Message::decode(&bytes[..n]), Ok(None), "{n} bytes");
        }
        let mut two = bytes.clone();
        two.extend_from_slice(&bytes);
        let (back, used) = Message::decode(&two).unwrap().unwrap();
        assert_eq!((back, used), (m, bytes.len()));
    }

    #[test]
    fn rejects_overlong_and_truncated() {
        assert_eq!(
            Message::decode(&[2, 0, 1, 0, 6, 0, 1, 0]),
            Ok(None),
            "waits for the body"
        );
        assert_eq!(
            Message::decode(&[2, 0, 1, 0, 3, 0, 1, 0]),
            Err(TlvError::Truncated),
            "a parameter header cut short"
        );
        assert_eq!(
            Message::decode(&[2, 0, 1, 0, 5, 0, 1, 0, 9, 1]),
            Err(TlvError::Truncated)
        );
        let mut big = Message::new(2, 1);
        big.push(1, vec![0u8; 65535]);
        assert!(matches!(big.to_bytes(), Err(TlvError::TooLong(_))));
    }

    #[test]
    fn debug_hides_values() {
        let m = Message::new(3, 0x0201).with(0x0014, vec![0xAB; 10]);
        let text = format!("{m:?}");
        assert!(text.contains("10 bytes") && !text.contains("171"));
    }
}
