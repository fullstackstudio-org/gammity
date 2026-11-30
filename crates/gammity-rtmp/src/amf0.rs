//! AMF0 values: a bounded decoder and an encoder.
//!
//! Supported types: number, boolean, string, object, null, undefined, ECMA array, strict array
//! and long string. Strings decode lossily (invalid UTF-8 becomes U+FFFD) so odd encoders do not
//! break a session. Nesting is limited to [`MAX_DEPTH`] levels, the number of values one call
//! decodes is limited (a value budget, [`DEFAULT_MAX_VALUES`] unless the caller passes a smaller
//! one) and no collection preallocates from a count the peer announced: one encoded byte (a
//! null) can become a 32-byte value, so the budget, not the input size, bounds the memory.

use crate::error::RtmpError;

/// Maximum nesting depth of objects and arrays.
pub const MAX_DEPTH: usize = 16;
/// Most values (every scalar, object, array and property value counts) one decode call
/// decodes unless the caller passes another budget.
pub const DEFAULT_MAX_VALUES: usize = 16_384;
/// Most elements a strict array reserves room for before they are parsed.
const MAX_PREALLOC: usize = 64;

const MARKER_NUMBER: u8 = 0x00;
const MARKER_BOOLEAN: u8 = 0x01;
const MARKER_STRING: u8 = 0x02;
const MARKER_OBJECT: u8 = 0x03;
const MARKER_NULL: u8 = 0x05;
const MARKER_UNDEFINED: u8 = 0x06;
const MARKER_ECMA_ARRAY: u8 = 0x08;
const MARKER_OBJECT_END: u8 = 0x09;
const MARKER_STRICT_ARRAY: u8 = 0x0a;
const MARKER_LONG_STRING: u8 = 0x0c;

/// An ordered list of key/value pairs (AMF0 object or ECMA array).
pub type Amf0Object = Vec<(String, Amf0Value)>;

/// One AMF0 value.
#[derive(Debug, Clone, PartialEq)]
pub enum Amf0Value {
    /// IEEE 754 double.
    Number(f64),
    /// Boolean.
    Boolean(bool),
    /// UTF-8 string. Encoded as a long string when it is longer than 65535 bytes.
    String(String),
    /// Anonymous object.
    Object(Amf0Object),
    /// Null.
    Null,
    /// Undefined.
    Undefined,
    /// ECMA (associative) array.
    EcmaArray(Amf0Object),
    /// Strict (dense) array.
    StrictArray(Vec<Amf0Value>),
}

impl Amf0Value {
    /// Builds a string value.
    pub fn string(s: impl Into<String>) -> Self {
        Self::String(s.into())
    }

    /// The number, if this is a number.
    pub fn as_number(&self) -> Option<f64> {
        match self {
            Self::Number(n) => Some(*n),
            _ => None,
        }
    }

    /// The string, if this is a string.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s),
            _ => None,
        }
    }

    /// The boolean, if this is a boolean.
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Boolean(b) => Some(*b),
            _ => None,
        }
    }

    /// The key/value pairs, if this is an object or an ECMA array.
    pub fn as_object(&self) -> Option<&Amf0Object> {
        match self {
            Self::Object(o) | Self::EcmaArray(o) => Some(o),
            _ => None,
        }
    }

    /// Looks up `key` in an object or ECMA array.
    pub fn get(&self, key: &str) -> Option<&Amf0Value> {
        self.as_object().and_then(|o| object_get(o, key))
    }

    /// Appends the encoding of this value to `out`.
    pub fn encode(&self, out: &mut Vec<u8>) {
        match self {
            Self::Number(n) => {
                out.push(MARKER_NUMBER);
                out.extend_from_slice(&n.to_be_bytes());
            }
            Self::Boolean(b) => {
                out.push(MARKER_BOOLEAN);
                out.push(u8::from(*b));
            }
            Self::String(s) => match u16::try_from(s.len()) {
                Ok(len) => {
                    out.push(MARKER_STRING);
                    out.extend_from_slice(&len.to_be_bytes());
                    out.extend_from_slice(s.as_bytes());
                }
                Err(_) => {
                    out.push(MARKER_LONG_STRING);
                    // Strings beyond 4 GiB cannot be represented; clamp (never happens within
                    // the message size limit).
                    let len = u32::try_from(s.len()).unwrap_or(u32::MAX);
                    out.extend_from_slice(&len.to_be_bytes());
                    out.extend_from_slice(&s.as_bytes()[..len as usize]);
                }
            },
            Self::Object(o) => {
                out.push(MARKER_OBJECT);
                encode_properties(o, out);
            }
            Self::Null => out.push(MARKER_NULL),
            Self::Undefined => out.push(MARKER_UNDEFINED),
            Self::EcmaArray(o) => {
                out.push(MARKER_ECMA_ARRAY);
                let len = u32::try_from(o.len()).unwrap_or(u32::MAX);
                out.extend_from_slice(&len.to_be_bytes());
                encode_properties(o, out);
            }
            Self::StrictArray(items) => {
                out.push(MARKER_STRICT_ARRAY);
                let len = u32::try_from(items.len()).unwrap_or(u32::MAX);
                out.extend_from_slice(&len.to_be_bytes());
                for item in items.iter().take(len as usize) {
                    item.encode(out);
                }
            }
        }
    }

    /// Decodes one value from the front of `input`, returning it and the bytes consumed.
    pub fn decode(input: &[u8]) -> Result<(Self, usize), RtmpError> {
        let mut r = Reader::new(input, DEFAULT_MAX_VALUES);
        let v = r.value(0)?;
        Ok((v, r.pos))
    }
}

/// Looks up `key` in a list of properties.
pub fn object_get<'a>(object: &'a [(String, Amf0Value)], key: &str) -> Option<&'a Amf0Value> {
    object.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

/// Encodes a sequence of values back to back.
pub fn encode_all(values: &[Amf0Value]) -> Vec<u8> {
    let mut out = Vec::new();
    for v in values {
        v.encode(&mut out);
    }
    out
}

/// Decodes values back to back until `input` is exhausted, with the default value budget.
pub fn decode_all(input: &[u8]) -> Result<Vec<Amf0Value>, RtmpError> {
    decode_all_bounded(input, DEFAULT_MAX_VALUES)
}

/// Decodes values back to back until `input` is exhausted, decoding at most `max_values`
/// values in total (nested ones included); more is [`RtmpError::AmfTooManyValues`].
pub fn decode_all_bounded(input: &[u8], max_values: usize) -> Result<Vec<Amf0Value>, RtmpError> {
    let mut r = Reader::new(input, max_values);
    let mut values = Vec::new();
    while r.pos < r.buf.len() {
        values.push(r.value(0)?);
    }
    Ok(values)
}

fn encode_properties(o: &[(String, Amf0Value)], out: &mut Vec<u8>) {
    for (k, v) in o {
        // Property names are short strings; longer names are truncated (never seen in practice).
        let name = &k.as_bytes()[..k.len().min(u16::MAX as usize)];
        out.extend_from_slice(&(name.len() as u16).to_be_bytes());
        out.extend_from_slice(name);
        v.encode(out);
    }
    out.extend_from_slice(&[0, 0, MARKER_OBJECT_END]);
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
    /// Values that may still be decoded.
    budget: usize,
}

impl<'a> Reader<'a> {
    fn new(buf: &'a [u8], budget: usize) -> Self {
        Self {
            buf,
            pos: 0,
            budget,
        }
    }

    fn remaining(&self) -> usize {
        self.buf.len() - self.pos
    }

    fn take(&mut self, n: usize) -> Result<&[u8], RtmpError> {
        if self.remaining() < n {
            return Err(RtmpError::Truncated("AMF0 value"));
        }
        let s = &self.buf[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }

    fn u8(&mut self) -> Result<u8, RtmpError> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, RtmpError> {
        let b = self.take(2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }

    fn u32(&mut self) -> Result<u32, RtmpError> {
        let b = self.take(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn utf8(&mut self, len: usize) -> Result<String, RtmpError> {
        let b = self.take(len)?;
        Ok(String::from_utf8_lossy(b).into_owned())
    }

    fn value(&mut self, depth: usize) -> Result<Amf0Value, RtmpError> {
        self.budget = self
            .budget
            .checked_sub(1)
            .ok_or(RtmpError::AmfTooManyValues)?;
        let marker = self.u8()?;
        Ok(match marker {
            MARKER_NUMBER => {
                let b = self.take(8)?;
                let mut a = [0u8; 8];
                a.copy_from_slice(b);
                Amf0Value::Number(f64::from_be_bytes(a))
            }
            MARKER_BOOLEAN => Amf0Value::Boolean(self.u8()? != 0),
            MARKER_STRING => {
                let len = self.u16()? as usize;
                Amf0Value::String(self.utf8(len)?)
            }
            MARKER_LONG_STRING => {
                let len = self.u32()? as usize;
                Amf0Value::String(self.utf8(len)?)
            }
            MARKER_OBJECT => {
                Self::check_depth(depth)?;
                Amf0Value::Object(self.properties(depth + 1)?)
            }
            MARKER_NULL => Amf0Value::Null,
            MARKER_UNDEFINED => Amf0Value::Undefined,
            MARKER_ECMA_ARRAY => {
                Self::check_depth(depth)?;
                // The count is advisory; the array ends with the object-end marker.
                let _count = self.u32()?;
                Amf0Value::EcmaArray(self.properties(depth + 1)?)
            }
            MARKER_STRICT_ARRAY => {
                Self::check_depth(depth)?;
                let count = self.u32()? as usize;
                // The count is the peer's claim: reserve only a little, grow as elements parse
                // (each one spends the budget, which bounds the growth).
                let mut items = Vec::with_capacity(
                    count
                        .min(self.remaining())
                        .min(self.budget)
                        .min(MAX_PREALLOC),
                );
                for _ in 0..count {
                    items.push(self.value(depth + 1)?);
                }
                Amf0Value::StrictArray(items)
            }
            other => return Err(RtmpError::UnsupportedAmfType(other)),
        })
    }

    fn check_depth(depth: usize) -> Result<(), RtmpError> {
        if depth >= MAX_DEPTH {
            Err(RtmpError::AmfTooDeep)
        } else {
            Ok(())
        }
    }

    fn properties(&mut self, depth: usize) -> Result<Amf0Object, RtmpError> {
        let mut props = Vec::new();
        loop {
            let len = self.u16()? as usize;
            if len == 0 {
                // An empty name followed by the object-end marker closes the object. Some
                // encoders omit the marker at the very end of a message; accept that too.
                if self.remaining() == 0 {
                    return Ok(props);
                }
                if self.buf[self.pos] == MARKER_OBJECT_END {
                    self.pos += 1;
                    return Ok(props);
                }
            }
            let key = self.utf8(len)?;
            let value = self.value(depth)?;
            props.push((key, value));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn round_trip(v: &Amf0Value) {
        let mut buf = Vec::new();
        v.encode(&mut buf);
        let (back, used) = Amf0Value::decode(&buf).expect("decode");
        assert_eq!(used, buf.len());
        assert_eq!(&back, v);
    }

    #[test]
    fn scalar_round_trips() {
        round_trip(&Amf0Value::Number(0.0));
        round_trip(&Amf0Value::Number(-2000.5));
        round_trip(&Amf0Value::Boolean(true));
        round_trip(&Amf0Value::Boolean(false));
        round_trip(&Amf0Value::string(""));
        round_trip(&Amf0Value::string("connect"));
        round_trip(&Amf0Value::Null);
        round_trip(&Amf0Value::Undefined);
    }

    #[test]
    fn long_string_round_trips() {
        let s = "x".repeat(70_000);
        let v = Amf0Value::String(s);
        let mut buf = Vec::new();
        v.encode(&mut buf);
        assert_eq!(buf[0], MARKER_LONG_STRING);
        round_trip(&v);
    }

    #[test]
    fn composite_round_trips() {
        let v = Amf0Value::Object(vec![
            ("app".into(), Amf0Value::string("live")),
            ("fpad".into(), Amf0Value::Boolean(false)),
            ("audioCodecs".into(), Amf0Value::Number(3575.0)),
            (
                "nested".into(),
                Amf0Value::EcmaArray(vec![(
                    "list".into(),
                    Amf0Value::StrictArray(vec![Amf0Value::Null, Amf0Value::Number(1.0)]),
                )]),
            ),
        ]);
        round_trip(&v);
        assert_eq!(v.get("app").and_then(Amf0Value::as_str), Some("live"));
    }

    #[test]
    fn known_bytes_decode() {
        // "_result", 1.0, null
        let bytes = [
            0x02, 0x00, 0x07, b'_', b'r', b'e', b's', b'u', b'l', b't', 0x00, 0x3f, 0xf0, 0, 0, 0,
            0, 0, 0, 0x05,
        ];
        let values = decode_all(&bytes).expect("decode");
        assert_eq!(
            values,
            vec![
                Amf0Value::string("_result"),
                Amf0Value::Number(1.0),
                Amf0Value::Null
            ]
        );
    }

    #[test]
    fn depth_limit_is_enforced() {
        let mut ok = Amf0Value::Null;
        for _ in 0..MAX_DEPTH {
            ok = Amf0Value::StrictArray(vec![ok]);
        }
        round_trip(&ok);
        let too_deep = Amf0Value::StrictArray(vec![ok]);
        let mut buf = Vec::new();
        too_deep.encode(&mut buf);
        assert_eq!(Amf0Value::decode(&buf), Err(RtmpError::AmfTooDeep));
    }

    #[test]
    fn huge_strict_array_count_does_not_allocate() {
        let bytes = [MARKER_STRICT_ARRAY, 0xff, 0xff, 0xff, 0xff, MARKER_NULL];
        assert!(Amf0Value::decode(&bytes).is_err());
    }

    #[test]
    fn value_budget_is_enforced() {
        // A null bomb: every byte is a value.
        let bytes = vec![MARKER_NULL; 2000];
        assert_eq!(
            decode_all_bounded(&bytes, 1000),
            Err(RtmpError::AmfTooManyValues)
        );
        assert_eq!(decode_all_bounded(&bytes, 2000).map(|v| v.len()), Ok(2000));
        // Nested values count too: an object with empty-key properties.
        let mut obj = vec![MARKER_OBJECT];
        for _ in 0..600 {
            obj.extend_from_slice(&[0, 0, MARKER_NULL]);
        }
        obj.extend_from_slice(&[0, 0, MARKER_OBJECT_END]);
        assert_eq!(
            decode_all_bounded(&obj, 600),
            Err(RtmpError::AmfTooManyValues)
        );
        assert!(decode_all_bounded(&obj, 601).is_ok());
    }

    #[test]
    fn nested_huge_strict_arrays_reserve_little() {
        let mut bytes = Vec::new();
        for _ in 0..MAX_DEPTH {
            bytes.extend_from_slice(&[MARKER_STRICT_ARRAY, 0xff, 0xff, 0xff, 0xff]);
        }
        bytes.extend(std::iter::repeat_n(MARKER_NULL, 4096));
        assert_eq!(
            decode_all_bounded(&bytes, 1024),
            Err(RtmpError::AmfTooManyValues)
        );
    }

    #[test]
    fn unsupported_marker_is_an_error() {
        assert_eq!(
            Amf0Value::decode(&[0x0b]),
            Err(RtmpError::UnsupportedAmfType(0x0b))
        );
        assert!(Amf0Value::decode(&[]).is_err());
    }

    fn arb_value() -> impl Strategy<Value = Amf0Value> {
        let leaf = prop_oneof![
            (-1.0e12f64..1.0e12).prop_map(Amf0Value::Number),
            any::<bool>().prop_map(Amf0Value::Boolean),
            "[a-zA-Z0-9 ._@-]{0,24}".prop_map(Amf0Value::String),
            Just(Amf0Value::Null),
            Just(Amf0Value::Undefined),
        ];
        leaf.prop_recursive(6, 64, 6, |inner| {
            prop_oneof![
                prop::collection::vec(("[a-zA-Z]{1,8}", inner.clone()), 0..6)
                    .prop_map(Amf0Value::Object),
                prop::collection::vec(("[a-zA-Z]{1,8}", inner.clone()), 0..6)
                    .prop_map(Amf0Value::EcmaArray),
                prop::collection::vec(inner, 0..6).prop_map(Amf0Value::StrictArray),
            ]
        })
    }

    proptest! {
        #[test]
        fn random_values_round_trip(v in arb_value()) {
            round_trip(&v);
        }

        #[test]
        fn random_bytes_never_panic(bytes in prop::collection::vec(any::<u8>(), 0..512)) {
            let _ = Amf0Value::decode(&bytes);
            let _ = decode_all(&bytes);
        }
    }
}
