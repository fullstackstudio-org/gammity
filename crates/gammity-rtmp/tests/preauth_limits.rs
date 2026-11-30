//! Pathological input from an unauthenticated peer: a [`ServerSession`] must refuse it with
//! a protocol error before it allocates much.
//!
//! A counting global allocator measures the peak heap growth of the test thread while the
//! session parses the input (each test runs on its own thread, so parallel tests do not
//! disturb the measurement).
#![allow(unsafe_code, clippy::unwrap_used)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use gammity_rtmp::session::{
    MAX_COMMAND_MESSAGE, PRE_PUBLISH_MAX_AMF_VALUES, PRE_PUBLISH_MAX_MESSAGE,
};
use gammity_rtmp::*;

thread_local! {
    static CURRENT: Cell<usize> = const { Cell::new(0) };
    static PEAK: Cell<usize> = const { Cell::new(0) };
}

fn grow(n: usize) {
    let _ = CURRENT.try_with(|c| {
        let v = c.get() + n;
        c.set(v);
        let _ = PEAK.try_with(|p| p.set(p.get().max(v)));
    });
}

fn shrink(n: usize) {
    let _ = CURRENT.try_with(|c| c.set(c.get().saturating_sub(n)));
}

/// Forwards to the system allocator and counts the live bytes per thread.
struct Counting;

// SAFETY: every call is forwarded unchanged to `System`; the bookkeeping only touches
// thread-local `Cell`s with const initialisers, which never allocate or unwind.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        grow(layout.size());
        // SAFETY: the caller upholds `GlobalAlloc::alloc`'s contract, which we pass on.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        grow(layout.size());
        // SAFETY: as for `alloc`.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        shrink(layout.size());
        // SAFETY: `ptr` was allocated by `System` with `layout` (all our allocations are).
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // Old and new block may both be live during the copy.
        grow(new_size);
        shrink(layout.size());
        // SAFETY: as for `dealloc`, and the caller upholds `realloc`'s size contract.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// Runs `f` and returns its result and the peak heap growth (bytes) of this thread meanwhile.
fn peak_during<R>(f: impl FnOnce() -> R) -> (R, usize) {
    let base = CURRENT.with(Cell::get);
    PEAK.with(|p| p.set(base));
    let r = f();
    (r, PEAK.with(Cell::get).saturating_sub(base))
}

/// A server session after the handshake, plus the client's chunk writer.
fn handshaken() -> (ServerSession, ChunkWriter) {
    let mut s = ServerSession::new(ServerConfig::default());
    let mut hs = ClientHandshake::new(0, 1);
    let mut c0c1 = Vec::new();
    hs.start(&mut c0c1).unwrap();
    s.push(&c0c1).unwrap();
    let mut c2 = Vec::new();
    hs.push(&s.take_output(), &mut c2).unwrap();
    s.push(&c2).unwrap();
    (s, ChunkWriter::new())
}

/// The AMF0 start of a `connect` command: the name and the transaction id.
fn connect_prefix() -> Vec<u8> {
    amf0::encode_all(&[Amf0Value::string("connect"), Amf0Value::Number(1.0)])
}

/// A complete command message (type 20) on chunk stream 3 with `payload`, chunked by `w`.
fn command(w: &mut ChunkWriter, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    w.write_parts(3, 0, message_type::COMMAND_AMF0, 0, payload, &mut out)
        .unwrap();
    out
}

#[test]
fn amf_null_bomb_is_refused_with_bounded_memory() {
    let (mut s, mut w) = handshaken();
    // Just under the pre-publish message limit, all nulls: 60 000 values of 32 bytes each
    // would be about 2 MiB; the value budget stops after 1024.
    let mut payload = connect_prefix();
    payload.resize(60_000, 0x05);
    let bytes = command(&mut w, &payload);
    let (r, peak) = peak_during(|| s.push(&bytes));
    assert_eq!(r, Err(RtmpError::AmfTooManyValues));
    assert!(peak < 512 * 1024, "peak {peak} bytes");
}

#[test]
fn null_bomb_in_a_large_message_is_refused_at_the_header() {
    let (mut s, mut w) = handshaken();
    // 4 MiB of nulls (was: accepted up to 8 MiB, then 128 Mi values). The header alone is
    // refused now; feed the first 64 KiB to show nothing of it is buffered.
    let mut payload = connect_prefix();
    payload.resize(4 << 20, 0x05);
    let bytes = command(&mut w, &payload);
    let (r, peak) = peak_during(|| s.push(&bytes[..64 * 1024]));
    assert_eq!(r, Err(RtmpError::MessageTooLarge(4 << 20)));
    assert!(peak < 256 * 1024, "peak {peak} bytes");
}

#[test]
fn nested_strict_arrays_with_huge_counts_reserve_little() {
    let (mut s, mut w) = handshaken();
    // 16 nested strict arrays that each announce 2^32 - 1 elements, then 60 000 bytes the
    // decoder may count as elements. Reserving min(count, remaining) per level was
    // 60 000 x 32 bytes x 16 levels (about 30 MiB).
    let mut payload = connect_prefix();
    for _ in 0..amf0::MAX_DEPTH {
        payload.extend_from_slice(&[0x0a, 0xff, 0xff, 0xff, 0xff]);
    }
    payload.resize(60_000, 0x05);
    let bytes = command(&mut w, &payload);
    let (r, peak) = peak_during(|| s.push(&bytes));
    assert_eq!(r, Err(RtmpError::AmfTooManyValues));
    assert!(peak < 512 * 1024, "peak {peak} bytes");
}

#[test]
fn announced_length_is_not_reserved() {
    let (mut s, _) = handshaken();
    // A header announcing 8 MiB - 1 and one 128-byte chunk: refused, nothing reserved.
    let mut bytes = vec![0x03, 0, 0, 0, 0x7f, 0xff, 0xff, 20, 0, 0, 0, 0];
    bytes.extend_from_slice(&[0x05; 128]);
    let (r, peak) = peak_during(|| s.push(&bytes));
    assert_eq!(r, Err(RtmpError::MessageTooLarge(0x7f_ffff)));
    assert!(peak < 64 * 1024, "peak {peak} bytes");

    // Within the limit (60 000 bytes announced), the partial message grows with its chunks:
    // header plus one chunk reserve about one chunk.
    let (mut s, _) = handshaken();
    let mut bytes = vec![0x03, 0, 0, 0, 0x00, 0xea, 0x60, 20, 0, 0, 0, 0];
    bytes.extend_from_slice(&[0x05; 128]);
    let (r, peak) = peak_during(|| s.push(&bytes));
    assert_eq!(r, Ok(()));
    assert!(peak < 16 * 1024, "peak {peak} bytes");
}

#[test]
fn many_partial_messages_hit_the_pre_publish_budget() {
    let (mut s, _) = handshaken();
    // Messages of 60 000 bytes started on many chunk streams: the third exceeds the
    // 128 KiB of partial messages an unauthenticated peer may have in progress.
    let mut bytes = Vec::new();
    for csid in 3u8..40 {
        bytes.extend_from_slice(&[csid, 0, 0, 0, 0x00, 0xea, 0x60, 20, 0, 0, 0, 0]);
        bytes.extend_from_slice(&[0x05; 128]);
    }
    let (r, peak) = peak_during(|| s.push(&bytes));
    assert_eq!(r, Err(RtmpError::ResourceLimit));
    assert!(peak < 64 * 1024, "peak {peak} bytes");
}

/// A session that accepted `connect` and a publish on stream 1, ready for media.
fn publishing() -> (ServerSession, ChunkWriter) {
    let (mut s, mut w) = handshaken();
    let mut bytes = Vec::new();
    let connect = Command::Connect {
        transaction_id: 1.0,
        command_object: vec![("app".into(), Amf0Value::string("live"))],
        args: vec![],
    };
    w.write_parts(3, 0, 20, 0, &connect.encode(), &mut bytes)
        .unwrap();
    s.push(&bytes).unwrap();
    assert!(matches!(
        s.poll_event(),
        Some(SessionEvent::ConnectRequest { .. })
    ));
    s.accept_connect().unwrap();
    let mut bytes = Vec::new();
    w.write_parts(
        3,
        0,
        20,
        0,
        &Command::CreateStream {
            transaction_id: 2.0,
        }
        .encode(),
        &mut bytes,
    )
    .unwrap();
    let publish = Command::Publish {
        transaction_id: 3.0,
        name: "studio?key=s3cret-key".into(),
        publish_type: "live".into(),
    };
    w.write_parts(8, 0, 20, 1, &publish.encode(), &mut bytes)
        .unwrap();
    s.push(&bytes).unwrap();
    assert!(matches!(
        s.poll_event(),
        Some(SessionEvent::PublishRequest { stream_id: 1, .. })
    ));
    s.accept_publish(1).unwrap();
    (s, w)
}

#[test]
fn publish_start_does_not_echo_the_key() {
    let (mut s, _) = publishing();
    let out = s.take_output();
    let mut r = ChunkReader::new();
    r.push(&out);
    let mut descriptions = Vec::new();
    while let Some(m) = r.next_message().unwrap() {
        if m.type_id == message_type::COMMAND_AMF0
            && let Some(st) = Command::decode_message(m.type_id, &m.payload)
                .unwrap()
                .status()
        {
            descriptions.push(st.description);
        }
    }
    assert_eq!(
        descriptions.last().map(String::as_str),
        Some("studio is now published.")
    );
    assert!(descriptions.iter().all(|d| !d.contains("s3cret")));
}

#[test]
fn an_admitted_publisher_gets_the_full_limits() {
    let (mut s, mut w) = publishing();
    // A large onMetaData (2000 properties, about 40 KiB, beyond the pre-publish value budget).
    let props: Vec<(String, Amf0Value)> = (0..2000)
        .map(|i| (format!("k{i}"), Amf0Value::Number(f64::from(i))))
        .collect();
    assert!(props.len() > PRE_PUBLISH_MAX_AMF_VALUES);
    let data = DataMessage::SetDataFrame {
        name: "onMetaData".into(),
        value: Amf0Value::EcmaArray(props),
    };
    let mut bytes = Vec::new();
    w.write_parts(5, 0, 18, 1, &data.encode(), &mut bytes)
        .unwrap();
    // A 2 MiB video message (a large keyframe) beyond the pre-publish message limit.
    let video = vec![0x17u8; 2 << 20];
    assert!(video.len() > PRE_PUBLISH_MAX_MESSAGE as usize);
    w.write_parts(6, 0, 9, 1, &video, &mut bytes).unwrap();
    s.push(&bytes).unwrap();
    let mut metadata = false;
    let mut media = 0;
    while let Some(ev) = s.poll_event() {
        match ev {
            SessionEvent::Metadata { value, .. } => {
                metadata = value.as_object().is_some_and(|o| o.len() == 2000);
            }
            SessionEvent::Media(m) => media = m.data.len(),
            _ => {}
        }
    }
    assert!(metadata);
    assert_eq!(media, video.len());

    // Commands stay limited: a 2 MiB command is refused even now.
    let mut huge = connect_prefix();
    huge.resize(MAX_COMMAND_MESSAGE as usize + 1, 0x05);
    let bytes = command(&mut w, &huge);
    assert_eq!(
        s.push(&bytes),
        Err(RtmpError::MessageTooLarge(MAX_COMMAND_MESSAGE + 1))
    );
}

#[test]
fn urls_and_client_configs_redact_the_stream_in_debug() {
    let url = RtmpUrl::parse("rtmp://a.rtmp.youtube.com/live2/abcd-efgh-ijkl?key=zz").unwrap();
    let shown = format!("{url:?}");
    assert!(shown.contains("a.rtmp.youtube.com") && shown.contains("live2"));
    assert!(!shown.contains("abcd") && !shown.contains("zz"), "{shown}");
    let config = ClientConfig::from_url(&url, ClientRole::Publish).unwrap();
    let shown = format!("{config:?}");
    assert!(!shown.contains("abcd") && !shown.contains("zz"), "{shown}");
    let session = ClientSession::new(config).unwrap();
    let shown = format!("{session:?}");
    assert!(!shown.contains("abcd") && !shown.contains("zz"));
}
