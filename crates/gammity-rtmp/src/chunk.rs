//! The RTMP chunk stream: [`ChunkReader`] reassembles messages, [`ChunkWriter`] splits them.
//!
//! The reader keeps per-chunk-stream header state (formats 0..3, timestamp deltas, extended
//! timestamps) and applies Set Chunk Size and Abort messages itself, because they change how
//! the following bytes are framed. It returns those messages too, so a session can see them.
//!
//! The reader's memory is bounded by [`ChunkLimits`], which a session tightens before the
//! peer is authenticated. A partial message grows as its chunks arrive: an announced length
//! is checked against the limits but never reserved up front.

use std::collections::HashMap;

use bytes::Bytes;

use crate::error::RtmpError;
use crate::{MAX_CHUNK_SIZE, MAX_MESSAGE_SIZE, PROTOCOL_CHUNK_SIZE, message_type};

/// Timestamp field value that signals an extended (32-bit) timestamp after the header.
const EXTENDED_TIMESTAMP: u32 = 0x00ff_ffff;
/// Maximum number of distinct chunk streams a peer may use on one connection.
const MAX_CHUNK_STREAMS: usize = 1024;
/// Lowest and highest chunk stream id (ids 0 and 1 are header escapes).
const MIN_CSID: u32 = 2;
const MAX_CSID: u32 = 65599;

/// What a [`ChunkReader`] accepts; see [`ChunkReader::set_limits`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChunkLimits {
    /// Largest audio or video message (at most [`MAX_MESSAGE_SIZE`]).
    pub max_media_message: u32,
    /// Largest message of any other type: commands, data, control (at most
    /// [`MAX_MESSAGE_SIZE`]).
    pub max_other_message: u32,
    /// Most announced bytes of all messages that are partially received at once.
    pub max_partial_bytes: usize,
}

impl Default for ChunkLimits {
    /// [`MAX_MESSAGE_SIZE`] for every message, twice that partially received at once.
    fn default() -> Self {
        Self {
            max_media_message: MAX_MESSAGE_SIZE,
            max_other_message: MAX_MESSAGE_SIZE,
            max_partial_bytes: 2 * MAX_MESSAGE_SIZE as usize,
        }
    }
}

impl ChunkLimits {
    fn max_message(&self, type_id: u8) -> u32 {
        let limit = match type_id {
            message_type::AUDIO | message_type::VIDEO => self.max_media_message,
            _ => self.max_other_message,
        };
        limit.min(MAX_MESSAGE_SIZE)
    }
}

/// One complete RTMP message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    /// Chunk stream id the message travelled on (2..=65599).
    pub csid: u32,
    /// Message timestamp in milliseconds (wraps at 2^32).
    pub timestamp: u32,
    /// Message type id (see [`crate::message_type`]).
    pub type_id: u8,
    /// Message stream id (0 for control and NetConnection messages).
    pub stream_id: u32,
    /// Message payload.
    pub payload: Bytes,
}

#[derive(Debug, Default)]
struct InState {
    /// Absolute timestamp of the last message header.
    timestamp: u32,
    /// Raw timestamp field of the last header (absolute after format 0, delta otherwise).
    ts_field: u32,
    length: u32,
    type_id: u8,
    stream_id: u32,
    /// Whether the last header carried an extended timestamp.
    extended: bool,
    /// Payload received so far for the message in progress.
    partial: Option<Vec<u8>>,
}

/// Turns a byte stream into complete [`Message`]s.
///
/// Feed bytes with [`push`](Self::push) and take messages with
/// [`next_message`](Self::next_message) until it returns `Ok(None)`.
#[derive(Debug)]
pub struct ChunkReader {
    buf: Vec<u8>,
    pos: usize,
    chunk_size: u32,
    streams: HashMap<u32, InState>,
    /// Announced length of the messages in progress.
    partial_bytes: usize,
    bytes_received: u64,
    limits: ChunkLimits,
}

impl Default for ChunkReader {
    fn default() -> Self {
        Self::new()
    }
}

impl ChunkReader {
    /// A reader using the protocol default chunk size of 128.
    pub fn new() -> Self {
        Self {
            buf: Vec::new(),
            pos: 0,
            chunk_size: PROTOCOL_CHUNK_SIZE,
            streams: HashMap::new(),
            partial_bytes: 0,
            bytes_received: 0,
            limits: ChunkLimits::default(),
        }
    }

    /// The limits in effect.
    pub fn limits(&self) -> ChunkLimits {
        self.limits
    }

    /// Changes the limits. They apply to message headers read from now on; messages already
    /// in progress complete under the limits they started with.
    pub fn set_limits(&mut self, limits: ChunkLimits) {
        self.limits = limits;
    }

    /// The chunk size currently used to read chunks.
    pub fn chunk_size(&self) -> u32 {
        self.chunk_size
    }

    /// Total bytes pushed into this reader.
    pub fn bytes_received(&self) -> u64 {
        self.bytes_received
    }

    /// Bytes pushed but not yet consumed as chunks.
    pub fn buffered(&self) -> usize {
        self.buf.len() - self.pos
    }

    /// Appends received bytes.
    pub fn push(&mut self, data: &[u8]) {
        if self.pos > 0 && (self.pos == self.buf.len() || self.pos >= 64 * 1024) {
            self.buf.drain(..self.pos);
            self.pos = 0;
        }
        self.buf.extend_from_slice(data);
        self.bytes_received += data.len() as u64;
    }

    /// Returns the next complete message, `Ok(None)` when more bytes are needed.
    pub fn next_message(&mut self) -> Result<Option<Message>, RtmpError> {
        loop {
            match self.read_chunk()? {
                ChunkOutcome::NeedMore => return Ok(None),
                ChunkOutcome::Progress => continue,
                ChunkOutcome::Message(msg) => {
                    self.apply_control(&msg)?;
                    return Ok(Some(msg));
                }
            }
        }
    }

    fn apply_control(&mut self, msg: &Message) -> Result<(), RtmpError> {
        match msg.type_id {
            message_type::SET_CHUNK_SIZE => {
                let size = read_u32(&msg.payload, "Set Chunk Size")? & 0x7fff_ffff;
                if size == 0 || size > MAX_CHUNK_SIZE {
                    return Err(RtmpError::InvalidChunkSize(size));
                }
                self.chunk_size = size;
            }
            message_type::ABORT => {
                let csid = read_u32(&msg.payload, "Abort")?;
                if let Some(state) = self.streams.get_mut(&csid)
                    && state.partial.take().is_some()
                {
                    self.partial_bytes -= (state.length as usize).min(self.partial_bytes);
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn read_chunk(&mut self) -> Result<ChunkOutcome, RtmpError> {
        let buf = &self.buf[self.pos..];
        let Some(&b0) = buf.first() else {
            return Ok(ChunkOutcome::NeedMore);
        };
        let fmt = b0 >> 6;
        let (csid, mut off) = match b0 & 0x3f {
            0 => match buf.get(1) {
                Some(&b1) => (64 + u32::from(b1), 2),
                None => return Ok(ChunkOutcome::NeedMore),
            },
            1 => match (buf.get(1), buf.get(2)) {
                (Some(&b1), Some(&b2)) => (64 + u32::from(b1) + 256 * u32::from(b2), 3),
                _ => return Ok(ChunkOutcome::NeedMore),
            },
            id => (u32::from(id), 1),
        };
        debug_assert!((MIN_CSID..=MAX_CSID).contains(&csid));

        let header_len = match fmt {
            0 => 11,
            1 => 7,
            2 => 3,
            _ => 0,
        };
        if buf.len() < off + header_len {
            return Ok(ChunkOutcome::NeedMore);
        }
        let h = &buf[off..off + header_len];
        off += header_len;

        let existing = self.streams.get(&csid);
        if fmt != 0 && existing.is_none() {
            return Err(RtmpError::MissingChunkHeader(csid));
        }
        if existing.is_none() && self.streams.len() >= MAX_CHUNK_STREAMS {
            return Err(RtmpError::ResourceLimit);
        }
        let prev = existing.map_or((0u32, 0u32, 0u32, 0u8, 0u32, false, false), |s| {
            (
                s.timestamp,
                s.ts_field,
                s.length,
                s.type_id,
                s.stream_id,
                s.extended,
                s.partial.is_some(),
            )
        });
        let (prev_ts, prev_field, prev_len, prev_type, prev_sid, prev_ext, in_progress) = prev;

        // A continuation chunk is a format 3 chunk while a message is in progress. A chunk with
        // a full header in the middle of a message abandons the partial message (lenient).
        let continuation = fmt == 3 && in_progress;

        let mut ts_field = prev_field;
        let mut length = prev_len;
        let mut type_id = prev_type;
        let mut stream_id = prev_sid;
        if fmt <= 2 {
            ts_field = u24(&h[0..3]);
        }
        if fmt <= 1 {
            length = u24(&h[3..6]);
            type_id = h[6];
        }
        if fmt == 0 {
            stream_id = u32::from_le_bytes([h[7], h[8], h[9], h[10]]);
        }

        let mut extended = prev_ext;
        if fmt <= 2 {
            extended = ts_field == EXTENDED_TIMESTAMP;
            if extended {
                if buf.len() < off + 4 {
                    return Ok(ChunkOutcome::NeedMore);
                }
                ts_field = be_u32(&buf[off..off + 4]);
                off += 4;
            }
        } else if prev_ext {
            if buf.len() < off + 4 {
                return Ok(ChunkOutcome::NeedMore);
            }
            let value = be_u32(&buf[off..off + 4]);
            if !continuation || value == prev_field {
                // A new message on a format 3 chunk always repeats the extended field. On
                // continuation chunks most peers repeat it too; accept it only when it matches
                // so peers that omit it still parse.
                ts_field = value;
                off += 4;
            }
        }

        if !continuation && length > self.limits.max_message(type_id) {
            return Err(RtmpError::MessageTooLarge(length));
        }

        let received = if continuation {
            existing
                .and_then(|s| s.partial.as_ref())
                .map_or(0, Vec::len)
        } else {
            0
        };
        let remaining = length as usize - received.min(length as usize);
        let take = remaining.min(self.chunk_size as usize);
        if buf.len() < off + take {
            return Ok(ChunkOutcome::NeedMore);
        }

        // The whole chunk is buffered: commit.
        let data_start = self.pos + off;
        self.pos += off + take;
        let state = self.streams.entry(csid).or_default();
        if !continuation {
            if state.partial.take().is_some() {
                // `state.length` is still the abandoned message's length.
                self.partial_bytes -= (state.length as usize).min(self.partial_bytes);
            }
            let timestamp = if fmt == 0 {
                ts_field
            } else {
                prev_ts.wrapping_add(ts_field)
            };
            state.timestamp = timestamp;
            state.ts_field = ts_field;
            state.length = length;
            state.type_id = type_id;
            state.stream_id = stream_id;
            state.extended = extended;
            if length as usize > take {
                if self.partial_bytes + length as usize > self.limits.max_partial_bytes {
                    return Err(RtmpError::ResourceLimit);
                }
                // Room for what arrived only: the announced length is a claim, the bytes
                // have to come first.
                let payload = self.buf[data_start..data_start + take].to_vec();
                self.partial_bytes += length as usize;
                state.partial = Some(payload);
                return Ok(ChunkOutcome::Progress);
            }
            let payload = Bytes::copy_from_slice(&self.buf[data_start..data_start + take]);
            return Ok(ChunkOutcome::Message(Message {
                csid,
                timestamp: state.timestamp,
                type_id,
                stream_id,
                payload,
            }));
        }

        let Some(partial) = state.partial.as_mut() else {
            return Ok(ChunkOutcome::Progress);
        };
        let length = state.length as usize;
        let needed = partial.len() + take;
        if needed > partial.capacity() {
            // Grow geometrically (amortised copies) but never past the announced length.
            let target = (partial.capacity() * 2).clamp(needed, length.max(needed));
            partial.reserve_exact(target - partial.len());
        }
        partial.extend_from_slice(&self.buf[data_start..data_start + take]);
        if partial.len() < length {
            return Ok(ChunkOutcome::Progress);
        }
        let payload = state.partial.take().unwrap_or_default();
        self.partial_bytes -= length.min(self.partial_bytes);
        Ok(ChunkOutcome::Message(Message {
            csid,
            timestamp: state.timestamp,
            type_id: state.type_id,
            stream_id: state.stream_id,
            payload: Bytes::from(payload),
        }))
    }
}

enum ChunkOutcome {
    NeedMore,
    Progress,
    Message(Message),
}

#[derive(Debug, Clone, Copy)]
struct OutState {
    timestamp: u32,
    ts_field: u32,
    length: u32,
    type_id: u8,
    stream_id: u32,
}

/// Splits messages into chunks with header compression (formats 0..3).
#[derive(Debug)]
pub struct ChunkWriter {
    chunk_size: u32,
    streams: HashMap<u32, OutState>,
}

impl Default for ChunkWriter {
    fn default() -> Self {
        Self::new()
    }
}

impl ChunkWriter {
    /// A writer using the protocol default chunk size of 128.
    ///
    /// Call [`set_chunk_size`](Self::set_chunk_size) to announce and switch to a larger one.
    pub fn new() -> Self {
        Self {
            chunk_size: PROTOCOL_CHUNK_SIZE,
            streams: HashMap::new(),
        }
    }

    /// The chunk size used for outgoing chunks.
    pub fn chunk_size(&self) -> u32 {
        self.chunk_size
    }

    /// Writes a Set Chunk Size message (with the old size) and switches to `size`.
    pub fn set_chunk_size(&mut self, size: u32, out: &mut Vec<u8>) -> Result<(), RtmpError> {
        if size == 0 || size > MAX_CHUNK_SIZE {
            return Err(RtmpError::InvalidChunkSize(size));
        }
        self.write_parts(
            2,
            0,
            message_type::SET_CHUNK_SIZE,
            0,
            &size.to_be_bytes(),
            out,
        )?;
        self.chunk_size = size;
        Ok(())
    }

    /// Switches the outgoing chunk size without announcing it (the caller already did).
    pub fn set_chunk_size_silently(&mut self, size: u32) -> Result<(), RtmpError> {
        if size == 0 || size > MAX_CHUNK_SIZE {
            return Err(RtmpError::InvalidChunkSize(size));
        }
        self.chunk_size = size;
        Ok(())
    }

    /// Appends the chunks of `msg` to `out`.
    pub fn write(&mut self, msg: &Message, out: &mut Vec<u8>) -> Result<(), RtmpError> {
        self.write_parts(
            msg.csid,
            msg.timestamp,
            msg.type_id,
            msg.stream_id,
            &msg.payload,
            out,
        )
    }

    /// Appends the chunks of a message given by its parts to `out`.
    pub fn write_parts(
        &mut self,
        csid: u32,
        timestamp: u32,
        type_id: u8,
        stream_id: u32,
        payload: &[u8],
        out: &mut Vec<u8>,
    ) -> Result<(), RtmpError> {
        if !(MIN_CSID..=MAX_CSID).contains(&csid) {
            return Err(RtmpError::InvalidState("chunk stream id out of range"));
        }
        let length = u32::try_from(payload.len())
            .ok()
            .filter(|l| *l <= MAX_MESSAGE_SIZE)
            .ok_or(RtmpError::MessageTooLarge(
                u32::try_from(payload.len()).unwrap_or(u32::MAX),
            ))?;

        let prev = self.streams.get(&csid).copied();
        let (fmt, ts_field) = match prev {
            Some(p) if p.stream_id == stream_id && timestamp >= p.timestamp => {
                let delta = timestamp - p.timestamp;
                if p.length != length || p.type_id != type_id {
                    (1u8, delta)
                } else if delta != p.ts_field {
                    (2, delta)
                } else {
                    (3, delta)
                }
            }
            _ => (0, timestamp),
        };
        self.streams.insert(
            csid,
            OutState {
                timestamp,
                ts_field,
                length,
                type_id,
                stream_id,
            },
        );

        let extended = ts_field >= EXTENDED_TIMESTAMP;
        let field = if extended {
            EXTENDED_TIMESTAMP
        } else {
            ts_field
        };
        out.reserve(payload.len() + 18 + payload.len() / self.chunk_size as usize * 8);
        write_basic_header(fmt, csid, out);
        if fmt <= 2 {
            out.extend_from_slice(&field.to_be_bytes()[1..]);
        }
        if fmt <= 1 {
            out.extend_from_slice(&length.to_be_bytes()[1..]);
            out.push(type_id);
        }
        if fmt == 0 {
            out.extend_from_slice(&stream_id.to_le_bytes());
        }
        if extended {
            out.extend_from_slice(&ts_field.to_be_bytes());
        }
        let mut chunks = payload.chunks(self.chunk_size as usize);
        if let Some(first) = chunks.next() {
            out.extend_from_slice(first);
        }
        for chunk in chunks {
            write_basic_header(3, csid, out);
            if extended {
                out.extend_from_slice(&ts_field.to_be_bytes());
            }
            out.extend_from_slice(chunk);
        }
        Ok(())
    }
}

fn write_basic_header(fmt: u8, csid: u32, out: &mut Vec<u8>) {
    let f = fmt << 6;
    if csid < 64 {
        out.push(f | csid as u8);
    } else if csid < 64 + 256 {
        out.push(f);
        out.push((csid - 64) as u8);
    } else {
        let v = csid - 64;
        out.push(f | 1);
        out.push((v & 0xff) as u8);
        out.push((v >> 8) as u8);
    }
}

fn u24(b: &[u8]) -> u32 {
    (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2])
}

fn be_u32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

fn read_u32(payload: &[u8], what: &'static str) -> Result<u32, RtmpError> {
    if payload.len() < 4 {
        return Err(RtmpError::InvalidControl(what));
    }
    Ok(be_u32(payload))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn msg(csid: u32, timestamp: u32, type_id: u8, stream_id: u32, payload: &[u8]) -> Message {
        Message {
            csid,
            timestamp,
            type_id,
            stream_id,
            payload: Bytes::copy_from_slice(payload),
        }
    }

    fn read_all(bytes: &[u8], chunk_size: u32) -> Vec<Message> {
        let mut r = ChunkReader::new();
        r.chunk_size = chunk_size;
        r.push(bytes);
        let mut out = Vec::new();
        while let Some(m) = r.next_message().expect("valid") {
            out.push(m);
        }
        assert_eq!(r.buffered(), 0);
        out
    }

    #[test]
    fn format_0_single_chunk() {
        let bytes = [
            0x03, // fmt 0, csid 3
            0x00, 0x00, 0x10, // timestamp 16
            0x00, 0x00, 0x03, // length 3
            0x14, // type 20
            0x01, 0x00, 0x00, 0x00, // stream id 1 (little endian)
            b'a', b'b', b'c',
        ];
        let m = read_all(&bytes, 128);
        assert_eq!(m, vec![msg(3, 16, 20, 1, b"abc")]);
    }

    #[test]
    fn formats_1_2_3_use_deltas() {
        let mut bytes = vec![
            0x04, 0, 0, 100, 0, 0, 2, 8, 1, 0, 0, 0, b'a', b'b', // fmt0 ts=100 len=2 audio
            0x44, 0, 0, 20, 0, 0, 3, 9, b'c', b'd', b'e', // fmt1 delta=20 len=3 video
            0x84, 0, 0, 5, b'f', b'g', b'h', // fmt2 delta=5
        ];
        bytes.extend_from_slice(&[0xc4, b'i', b'j', b'k']); // fmt3 repeats delta 5
        let m = read_all(&bytes, 128);
        assert_eq!(
            m,
            vec![
                msg(4, 100, 8, 1, b"ab"),
                msg(4, 120, 9, 1, b"cde"),
                msg(4, 125, 9, 1, b"fgh"),
                msg(4, 130, 9, 1, b"ijk"),
            ]
        );
    }

    #[test]
    fn format_3_after_format_0_adds_the_timestamp_field() {
        // Matches ffmpeg and librtmp: a new message on a type 3 chunk right after a type 0
        // header adds the type 0 timestamp field again.
        let bytes = [0x05, 0, 0, 40, 0, 0, 1, 8, 0, 0, 0, 0, b'x', 0xc5, b'y'];
        let m = read_all(&bytes, 128);
        assert_eq!(m[1].timestamp, 80);
    }

    #[test]
    fn message_split_over_chunks() {
        let payload: Vec<u8> = (0..300u16).map(|i| i as u8).collect();
        let mut bytes = vec![0x06, 0, 0, 0, 0x00, 0x01, 0x2c, 9, 1, 0, 0, 0];
        bytes.extend_from_slice(&payload[..128]);
        bytes.push(0xc6);
        bytes.extend_from_slice(&payload[128..256]);
        bytes.push(0xc6);
        bytes.extend_from_slice(&payload[256..]);
        let m = read_all(&bytes, 128);
        assert_eq!(m, vec![msg(6, 0, 9, 1, &payload)]);
    }

    #[test]
    fn interleaved_chunk_streams() {
        let a: Vec<u8> = vec![0xaa; 200];
        let v: Vec<u8> = vec![0xbb; 150];
        let mut bytes = vec![0x04, 0, 0, 1, 0, 0, 200, 8, 1, 0, 0, 0];
        bytes.extend_from_slice(&a[..128]);
        bytes.extend_from_slice(&[0x06, 0, 0, 2, 0, 0, 150, 9, 1, 0, 0, 0]);
        bytes.extend_from_slice(&v[..128]);
        bytes.push(0xc4);
        bytes.extend_from_slice(&a[128..]);
        bytes.push(0xc6);
        bytes.extend_from_slice(&v[128..]);
        let m = read_all(&bytes, 128);
        assert_eq!(m, vec![msg(4, 1, 8, 1, &a), msg(6, 2, 9, 1, &v)]);
    }

    #[test]
    fn extended_timestamp_on_type_0_and_type_3_chunks() {
        let ts: u32 = 0x0123_4567;
        let payload = vec![7u8; 200];
        let mut bytes = vec![0x07, 0xff, 0xff, 0xff, 0, 0, 200, 9, 1, 0, 0, 0];
        bytes.extend_from_slice(&ts.to_be_bytes());
        bytes.extend_from_slice(&payload[..128]);
        bytes.push(0xc7);
        bytes.extend_from_slice(&ts.to_be_bytes()); // repeated on the continuation chunk
        bytes.extend_from_slice(&payload[128..]);
        let m = read_all(&bytes, 128);
        assert_eq!(m, vec![msg(7, ts, 9, 1, &payload)]);
    }

    #[test]
    fn extended_timestamp_omitted_on_continuation_still_parses() {
        let ts: u32 = 0x0123_4567;
        let payload = vec![7u8; 200];
        let mut bytes = vec![0x07, 0xff, 0xff, 0xff, 0, 0, 200, 9, 1, 0, 0, 0];
        bytes.extend_from_slice(&ts.to_be_bytes());
        bytes.extend_from_slice(&payload[..128]);
        bytes.push(0xc7);
        bytes.extend_from_slice(&payload[128..]);
        let m = read_all(&bytes, 128);
        assert_eq!(m, vec![msg(7, ts, 9, 1, &payload)]);
    }

    #[test]
    fn extended_timestamp_on_type_1_and_2_and_new_type_3() {
        let delta: u32 = 0x0100_0000;
        let mut bytes = vec![0x08, 0, 0, 0, 0, 0, 1, 8, 0, 0, 0, 0, b'a'];
        bytes.extend_from_slice(&[0x48, 0xff, 0xff, 0xff, 0, 0, 1, 8]);
        bytes.extend_from_slice(&delta.to_be_bytes());
        bytes.push(b'b');
        bytes.extend_from_slice(&[0xc8]);
        bytes.extend_from_slice(&delta.to_be_bytes());
        bytes.push(b'c');
        bytes.extend_from_slice(&[0x88, 0, 0, 1, b'd']);
        let m = read_all(&bytes, 128);
        let ts: Vec<u32> = m.iter().map(|m| m.timestamp).collect();
        assert_eq!(ts, vec![0, delta, 2 * delta, 2 * delta + 1]);
    }

    #[test]
    fn two_and_three_byte_basic_headers() {
        let mut w = ChunkWriter::new();
        let mut out = Vec::new();
        w.write(&msg(64, 1, 8, 1, b"a"), &mut out).expect("write");
        w.write(&msg(319, 2, 8, 1, b"b"), &mut out).expect("write");
        w.write(&msg(320, 3, 8, 1, b"c"), &mut out).expect("write");
        w.write(&msg(65599, 4, 8, 1, b"d"), &mut out)
            .expect("write");
        assert_eq!(out[0], 0x00);
        let m = read_all(&out, 128);
        let ids: Vec<u32> = m.iter().map(|m| m.csid).collect();
        assert_eq!(ids, vec![64, 319, 320, 65599]);
    }

    #[test]
    fn set_chunk_size_is_applied() {
        let mut w = ChunkWriter::new();
        let mut out = Vec::new();
        w.set_chunk_size(4096, &mut out).expect("size");
        let big = vec![1u8; 5000];
        w.write(&msg(6, 0, 9, 1, &big), &mut out).expect("write");
        let mut r = ChunkReader::new();
        r.push(&out);
        let first = r.next_message().expect("ok").expect("message");
        assert_eq!(first.type_id, message_type::SET_CHUNK_SIZE);
        assert_eq!(r.chunk_size(), 4096);
        let second = r.next_message().expect("ok").expect("message");
        assert_eq!(second.payload.len(), 5000);
    }

    #[test]
    fn invalid_chunk_size_is_rejected() {
        let mut bytes = vec![0x02, 0, 0, 0, 0, 0, 4, 1, 0, 0, 0, 0];
        bytes.extend_from_slice(&(MAX_CHUNK_SIZE + 1).to_be_bytes());
        let mut r = ChunkReader::new();
        r.push(&bytes);
        assert_eq!(
            r.next_message(),
            Err(RtmpError::InvalidChunkSize(MAX_CHUNK_SIZE + 1))
        );
    }

    #[test]
    fn abort_drops_partial_message() {
        let mut bytes = vec![0x06, 0, 0, 0, 0, 1, 0, 9, 1, 0, 0, 0];
        bytes.extend_from_slice(&[0u8; 128]);
        bytes.extend_from_slice(&[0x02, 0, 0, 0, 0, 0, 4, 2, 0, 0, 0, 0, 0, 0, 0, 6]);
        bytes.extend_from_slice(&[0x46, 0, 0, 1, 0, 0, 2, 9, b'o', b'k']);
        let m = read_all(&bytes, 128);
        assert_eq!(m.len(), 2);
        assert_eq!(m[0].type_id, message_type::ABORT);
        assert_eq!(&m[1].payload[..], b"ok");
    }

    #[test]
    fn oversized_message_is_rejected() {
        let bytes = [0x06, 0, 0, 0, 0x81, 0, 0, 9, 1, 0, 0, 0];
        let mut r = ChunkReader::new();
        r.push(&bytes);
        assert!(matches!(
            r.next_message(),
            Err(RtmpError::MessageTooLarge(_))
        ));
    }

    #[test]
    fn limits_apply_per_message_type() {
        let mut r = ChunkReader::new();
        r.set_limits(ChunkLimits {
            max_media_message: 1000,
            max_other_message: 100,
            max_partial_bytes: 1500,
        });
        // A 200-byte command is too large, a 200-byte video message is fine.
        r.push(&[0x03, 0, 0, 0, 0, 0, 200, 20, 0, 0, 0, 0]);
        assert_eq!(r.next_message(), Err(RtmpError::MessageTooLarge(200)));
        let mut w = ChunkWriter::new();
        let mut out = Vec::new();
        w.write(&msg(6, 0, 9, 1, &[1u8; 200]), &mut out)
            .expect("write");
        let mut r2 = ChunkReader::new();
        r2.set_limits(r.limits());
        r2.push(&out);
        assert_eq!(
            r2.next_message().expect("ok").expect("msg").payload.len(),
            200
        );
        // Two partial 1000-byte messages exceed the partial budget.
        let mut r3 = ChunkReader::new();
        r3.set_limits(r.limits());
        let mut bytes = vec![0x04, 0, 0, 0, 0, 0x03, 0xe8, 9, 1, 0, 0, 0];
        bytes.extend_from_slice(&[0u8; 128]);
        bytes.extend_from_slice(&[0x06, 0, 0, 0, 0, 0x03, 0xe8, 9, 1, 0, 0, 0]);
        bytes.extend_from_slice(&[0u8; 128]);
        r3.push(&bytes);
        assert_eq!(r3.next_message(), Err(RtmpError::ResourceLimit));
    }

    #[test]
    fn partial_messages_grow_as_chunks_arrive() {
        // A header announcing 8 MiB with one 128-byte chunk reserves about that chunk only.
        let mut bytes = vec![0x06, 0, 0, 0, 0x7f, 0xff, 0xff, 9, 1, 0, 0, 0];
        bytes.extend_from_slice(&[0u8; 128]);
        let mut r = ChunkReader::new();
        r.push(&bytes);
        assert_eq!(r.next_message(), Ok(None));
        let cap = r.streams[&6].partial.as_ref().map_or(0, Vec::capacity);
        assert!(cap < 1024, "{cap}");
        // A complete message ends with exactly its length of capacity at most twice over.
        let payload = vec![5u8; 10_000];
        let mut w = ChunkWriter::new();
        let mut out = Vec::new();
        w.write(&msg(6, 0, 9, 1, &payload), &mut out)
            .expect("write");
        let mut r = ChunkReader::new();
        r.push(&out);
        let m = r.next_message().expect("ok").expect("msg");
        assert_eq!(&m.payload[..], &payload[..]);
        assert_eq!(r.partial_bytes, 0);
    }

    #[test]
    fn compressed_header_without_history_is_rejected() {
        let mut r = ChunkReader::new();
        r.push(&[0x45, 0, 0, 0, 0, 0, 0, 9]);
        assert_eq!(r.next_message(), Err(RtmpError::MissingChunkHeader(5)));
    }

    #[test]
    fn byte_by_byte_feeding() {
        let mut w = ChunkWriter::new();
        let mut out = Vec::new();
        let msgs = vec![
            msg(3, 0, 20, 0, &[1u8; 300]),
            msg(4, 10, 8, 1, &[2u8; 10]),
            msg(3, 20, 20, 0, &[3u8; 129]),
        ];
        for m in &msgs {
            w.write(m, &mut out).expect("write");
        }
        let mut r = ChunkReader::new();
        let mut got = Vec::new();
        for b in &out {
            r.push(std::slice::from_ref(b));
            while let Some(m) = r.next_message().expect("ok") {
                got.push(m);
            }
        }
        assert_eq!(got, msgs);
    }

    #[test]
    fn writer_selects_compressed_formats() {
        let mut w = ChunkWriter::new();
        let mut out = Vec::new();
        w.write(&msg(4, 0, 8, 1, b"aa"), &mut out).expect("w");
        assert_eq!(out[0] >> 6, 0);
        let mark = out.len();
        w.write(&msg(4, 23, 8, 1, b"bbb"), &mut out).expect("w");
        assert_eq!(out[mark] >> 6, 1);
        let mark = out.len();
        w.write(&msg(4, 46, 8, 1, b"ccc"), &mut out).expect("w");
        assert_eq!(out[mark] >> 6, 3, "same delta and length");
        let mark = out.len();
        w.write(&msg(4, 50, 8, 1, b"ddd"), &mut out).expect("w");
        assert_eq!(out[mark] >> 6, 2);
        let mark = out.len();
        w.write(&msg(4, 10, 8, 1, b"eee"), &mut out).expect("w");
        assert_eq!(out[mark] >> 6, 0, "timestamp went backwards");
    }

    fn arb_message() -> impl Strategy<Value = Message> {
        (
            prop_oneof![2u32..10, 60u32..70, 315u32..325, 65590u32..=65599],
            prop_oneof![0u32..100_000, 0x00ff_fff0u32..0x0100_0010, any::<u32>()],
            prop_oneof![Just(8u8), Just(9u8), Just(18u8), Just(20u8)],
            0u32..3,
            prop::collection::vec(any::<u8>(), 0..700),
        )
            .prop_map(|(csid, timestamp, type_id, stream_id, payload)| Message {
                csid,
                timestamp,
                type_id,
                stream_id,
                payload: Bytes::from(payload),
            })
    }

    proptest! {
        #[test]
        fn writer_output_reads_back_identically(
            msgs in prop::collection::vec(arb_message(), 1..24),
            chunk_size in prop_oneof![Just(1u32), Just(128u32), 64u32..1000, Just(4096u32)],
            split in 1usize..64,
        ) {
            let mut w = ChunkWriter::new();
            let mut out = Vec::new();
            w.set_chunk_size(chunk_size, &mut out).expect("size");
            for m in &msgs {
                w.write(m, &mut out).expect("write");
            }
            let mut r = ChunkReader::new();
            let mut got = Vec::new();
            for part in out.chunks(split) {
                r.push(part);
                while let Some(m) = r.next_message().expect("valid") {
                    if m.type_id != message_type::SET_CHUNK_SIZE {
                        got.push(m);
                    }
                }
            }
            prop_assert_eq!(got, msgs);
        }

        #[test]
        fn random_bytes_never_panic(bytes in prop::collection::vec(any::<u8>(), 0..2048)) {
            let mut r = ChunkReader::new();
            r.push(&bytes);
            for _ in 0..4096 {
                match r.next_message() {
                    Ok(Some(_)) => {}
                    Ok(None) | Err(_) => break,
                }
            }
        }

        #[test]
        fn random_bytes_after_valid_prefix_never_panic(
            bytes in prop::collection::vec(any::<u8>(), 0..2048),
        ) {
            let mut w = ChunkWriter::new();
            let mut out = Vec::new();
            w.write(&msg(3, 0x00ff_ffff, 20, 0, &[0u8; 300]), &mut out).expect("w");
            out.truncate(140);
            out.extend_from_slice(&bytes);
            let mut r = ChunkReader::new();
            r.push(&out);
            for _ in 0..4096 {
                match r.next_message() {
                    Ok(Some(_)) => {}
                    Ok(None) | Err(_) => break,
                }
            }
        }
    }
}
