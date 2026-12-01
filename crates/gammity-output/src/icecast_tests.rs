//! Tests of the Icecast output: frame cutting, the metadata block maths, the track choice,
//! and the output task with listeners on its endpoint.

use std::task::Poll;
use std::time::Duration;

use gammity_config::model::IcecastOutput;
use gammity_core::mock::wait_until;
use gammity_core::stats::OutputStats;
use gammity_core::{StreamBusTx, TsChunk};
use gammity_segment::testing::chunks;
use gammity_ts::descriptor::Descriptor;
use gammity_ts::es_mux::{AacConfig, EsCodec, EsFrame, EsMuxer, adts};
use gammity_ts::psi::pmt::PmtStream;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use super::*;
use crate::testing::read_fixture;

#[allow(clippy::needless_pass_by_value)]
fn cfg(v: serde_json::Value) -> IcecastOutput {
    let mut base = serde_json::json!({ "id": "radio" });
    for (k, val) in v.as_object().into_iter().flatten() {
        base[k] = val.clone();
    }
    serde_json::from_value(base).unwrap()
}

/// An ADTS frame of `total` bytes (AAC-LC, 44.1 kHz, stereo) filled with `fill`.
fn adts_frame(total: usize, fill: u8) -> Vec<u8> {
    let config = AacConfig::lc(44_100, 2).unwrap();
    let mut out = Vec::new();
    assert!(adts(&config, &vec![fill; total - 7], &mut out));
    out
}

/// An MPEG-1 layer II frame at 128 kbit/s and 44.1 kHz: 417 bytes.
fn mp2_frame(fill: u8) -> Vec<u8> {
    let mut out = vec![fill; 417];
    out[..4].copy_from_slice(&[0xFF, 0xFD, 0x80, 0xC0]);
    out
}

#[test]
fn framer_cuts_whole_adts_frames_across_pes_boundaries() {
    let frames: Vec<Vec<u8>> = (0..12u8)
        .map(|i| adts_frame(180 + usize::from(i) * 7, i))
        .collect();
    let all: Vec<u8> = frames.concat();
    // Cut the stream at awkward places: inside headers, inside payloads.
    for step in [1, 5, 6, 7, 8, 100, 181, 1000] {
        let mut framer = Framer::new(AudioFormat::Aac);
        let mut got = Vec::new();
        let mut micros = 0;
        for part in all.chunks(step) {
            if let Some(f) = framer.push(part) {
                // Every chunk is a whole number of frames: it ends where a frame ends.
                let mut at = 0;
                while at < f.chunk.data.len() {
                    let Parsed::Frame(fr) = parse_frame(AudioCodec::Aac, &f.chunk.data[at..])
                    else {
                        panic!("step {step}: chunk does not hold whole frames");
                    };
                    at += fr.len;
                }
                assert_eq!(at, f.chunk.data.len(), "step {step}");
                micros += f.chunk.duration_us;
                got.extend_from_slice(&f.chunk.data);
            }
        }
        assert_eq!(got, all, "step {step}");
        // 12 frames of 1024 samples at 44.1 kHz (each rounded down to a microsecond).
        assert!((micros as i64 - 12 * 23_219).abs() < 50, "{micros}");
    }
}

#[test]
fn framer_skips_junk_and_resynchronises() {
    let mut framer = Framer::new(AudioFormat::Aac);
    let mut data = vec![0x12, 0x34, 0x56];
    data.extend(adts_frame(100, 1));
    data.extend([0xFF, 0x00]);
    data.extend(adts_frame(120, 2));
    let f = framer.push(&data).unwrap();
    let mut expected = adts_frame(100, 1);
    expected.extend(adts_frame(120, 2));
    assert_eq!(f.chunk.data.as_ref(), expected.as_slice());
}

#[test]
fn framer_cuts_mpeg_audio_frames_and_reports_the_bit_rate() {
    let all: Vec<u8> = (0..6).flat_map(mp2_frame).collect();
    let mut framer = Framer::new(AudioFormat::Mpeg);
    let mut got = Vec::new();
    let mut bitrate = 0;
    for part in all.chunks(300) {
        if let Some(f) = framer.push(part) {
            assert_eq!(f.chunk.data.len() % 417, 0);
            bitrate = f.bitrate;
            got.extend_from_slice(&f.chunk.data);
        }
    }
    assert_eq!(got, all);
    assert_eq!(bitrate, 128_000);
}

#[test]
fn metadata_block_maths() {
    // "StreamTitle='Hello';" is 20 bytes: two units of 16.
    let block = metadata_block("Hello");
    assert_eq!(block[0], 2);
    assert_eq!(block.len(), 1 + 32);
    assert_eq!(&block[1..21], b"StreamTitle='Hello';");
    assert!(block[21..].iter().all(|b| *b == 0));
    // Exactly 16 bytes of text need one unit and no padding.
    let block = metadata_block("abc");
    assert_eq!("StreamTitle='abc';".len(), 18);
    assert_eq!(block[0], 2);
    let block = metadata_block("a");
    assert_eq!("StreamTitle='a';".len(), 16);
    assert_eq!(block[0], 1);
    assert_eq!(block.len(), 17);
    assert_eq!(&block[1..], b"StreamTitle='a';");
    // An empty title is still a block.
    let block = metadata_block("");
    assert_eq!(block[0], 1);
    assert_eq!(&block[1..16], b"StreamTitle='';");
}

#[test]
fn metadata_block_cleans_and_caps_the_title() {
    // A quote would end the value early; control characters are removed.
    let block = metadata_block("Rock 'n' Roll\r\n;\x00");
    let text = String::from_utf8(block[1..].to_vec()).unwrap();
    assert!(
        text.starts_with("StreamTitle='Rock \u{2019}n\u{2019} Roll;';"),
        "{text}"
    );
    // A very long title is cut to the 255 units a block can have, on a character boundary.
    let long = "é".repeat(5000);
    let block = metadata_block(&long);
    assert_eq!(block[0], 255);
    assert_eq!(block.len(), 1 + 255 * 16);
    let text = String::from_utf8(block[1..].to_vec()).expect("valid UTF-8 after the cut");
    let text = text.trim_end_matches('\0');
    assert!(text.starts_with("StreamTitle='é"));
    assert!(text.ends_with("';"));
}

#[test]
fn interleaver_puts_a_block_after_every_metaint_bytes() {
    let title: Arc<str> = Arc::from("Song");
    let audio: Vec<u8> = (0..100u8).collect();
    let mut icy = IcyInterleaver::new(40);
    let mut out = Vec::new();
    icy.feed(&audio, &title, &mut out);
    // 100 bytes: blocks after bytes 40 and 80. The first one carries the title (32 bytes of
    // text and a length byte for "StreamTitle='Song';" = 19 bytes: 2 units), the second is
    // the zero byte (same title).
    let block = metadata_block("Song");
    assert_eq!(block.len(), 33);
    let mut expected = audio[..40].to_vec();
    expected.extend_from_slice(&block);
    expected.extend_from_slice(&audio[40..80]);
    expected.push(0);
    expected.extend_from_slice(&audio[80..]);
    assert_eq!(out, expected);
}

#[test]
fn interleaver_gives_the_same_bytes_however_the_audio_is_cut() {
    let audio: Vec<u8> = (0..255u8).cycle().take(1000).collect();
    let title: Arc<str> = Arc::from("t");
    let reference = {
        let mut icy = IcyInterleaver::new(64);
        let mut out = Vec::new();
        icy.feed(&audio, &title, &mut out);
        out
    };
    for step in [1, 7, 64, 65, 333] {
        let mut icy = IcyInterleaver::new(64);
        let mut out = Vec::new();
        for part in audio.chunks(step) {
            icy.feed(part, &title, &mut out);
        }
        assert_eq!(out, reference, "step {step}");
    }
    // 1000 audio bytes with a block every 64: 15 blocks, the first filled, 14 empty.
    assert_eq!(reference.len(), 1000 + metadata_block("t").len() + 14);
}

#[test]
fn interleaver_announces_a_changed_title_at_the_next_block() {
    let mut icy = IcyInterleaver::new(4);
    let mut out = Vec::new();
    icy.feed(&[1, 2, 3, 4], &Arc::from("x"), &mut out);
    icy.feed(&[5, 6, 7, 8], &Arc::from("x"), &mut out);
    icy.feed(&[9, 10, 11, 12], &Arc::from("y"), &mut out);
    let mut expected = vec![1, 2, 3, 4];
    expected.extend(metadata_block("x"));
    expected.extend([5, 6, 7, 8, 0, 9, 10, 11, 12]);
    expected.extend(metadata_block("y"));
    assert_eq!(out, expected);
}

fn pmt_with(streams: Vec<PmtStream>) -> Pmt {
    Pmt {
        program_number: 1,
        version: 0,
        current_next: true,
        section_number: 0,
        last_section_number: 0,
        pcr_pid: 0x100,
        program_descriptors: vec![],
        streams,
    }
}

fn audio_stream(pid: u16, stream_type: u8, lang: Option<&[u8; 3]>) -> PmtStream {
    PmtStream {
        stream_type,
        pid,
        descriptors: lang
            .map(|l| {
                let mut data = l.to_vec();
                data.push(0);
                vec![Descriptor { tag: 0x0A, data }]
            })
            .unwrap_or_default(),
    }
}

#[test]
fn audio_selection_follows_language_then_codec() {
    // Stream type 0x0F is AAC (ADTS), 0x03 MPEG-1 audio, 0x81 AC-3.
    let pmt = pmt_with(vec![
        audio_stream(0x101, 0x0F, Some(b"eng")),
        audio_stream(0x102, 0x03, Some(b"nld")),
        audio_stream(0x103, 0x81, Some(b"deu")),
    ]);
    let pick = |lang: Option<&str>| select_audio(&pmt, lang);
    assert_eq!(
        pick(None),
        Selection::Audio {
            pid: 0x101,
            format: AudioFormat::Aac
        }
    );
    assert_eq!(
        pick(Some("nld")),
        Selection::Audio {
            pid: 0x102,
            format: AudioFormat::Mpeg
        }
    );
    // German is AC-3: not carried, so the first carriable track is used.
    assert_eq!(
        pick(Some("deu")),
        Selection::Audio {
            pid: 0x101,
            format: AudioFormat::Aac
        }
    );
    assert_eq!(
        pick(Some("fra")),
        Selection::Audio {
            pid: 0x101,
            format: AudioFormat::Aac
        }
    );
}

#[test]
fn audio_selection_reports_what_it_cannot_carry() {
    let ac3 = pmt_with(vec![audio_stream(0x101, 0x81, None)]);
    let Selection::Unsupported(reason) = select_audio(&ac3, None) else {
        panic!("AC-3 is not carried");
    };
    assert!(reason.contains("AC-3"), "{reason}");
    let none = pmt_with(vec![PmtStream {
        stream_type: 0x1B,
        pid: 0x100,
        descriptors: vec![],
    }]);
    let Selection::Unsupported(reason) = select_audio(&none, None) else {
        panic!("no audio");
    };
    assert!(reason.contains("no audio"), "{reason}");
}

#[test]
fn path_defaults_alias_and_validation() {
    let reg = IcecastRegistry::default();
    let f = IcecastFactory::new("fm1", None, &cfg(serde_json::json!({})), reg.clone()).unwrap();
    assert_eq!(f.path(), "/radio/fm1");
    assert_eq!(f.alias(), "/fm1/shoutcast");
    let f = IcecastFactory::new(
        "fm1",
        Some("FM One"),
        &cfg(serde_json::json!({ "path": "/live/{id}.mp3" })),
        reg.clone(),
    )
    .unwrap();
    assert_eq!(f.path(), "/live/fm1.mp3");
    for bad in ["radio", "/a?b", "/", "/api/x", "/a//b"] {
        assert!(
            IcecastFactory::new(
                "fm1",
                None,
                &cfg(serde_json::json!({"path": bad})),
                reg.clone()
            )
            .is_err(),
            "{bad}"
        );
    }
}

struct Running {
    bus: StreamBusTx,
    registry: IcecastRegistry,
    sessions: SessionRegistry,
    cancel: CancellationToken,
    task: JoinHandle<Result<(), OutputError>>,
    status: watch::Receiver<OutputStatus>,
}

impl Running {
    async fn start(output: serde_json::Value) -> Self {
        Self::start_with(output, IcecastRegistry::default(), Some("Radio One")).await
    }

    async fn start_with(
        output: serde_json::Value,
        registry: IcecastRegistry,
        name: Option<&str>,
    ) -> Self {
        let factory = IcecastFactory::new("s1", name, &cfg(output), registry.clone()).unwrap();
        let bus = StreamBusTx::new(1 << 16);
        let cancel = CancellationToken::new();
        let (status_tx, status) = watch::channel(OutputStatus::Idle);
        let ctx = OutputCtx {
            stream_id: StreamId::new("s1"),
            output_id: OutputId::new("radio"),
            bus: bus.subscribe(),
            status: status_tx,
            cancel: cancel.clone(),
            stats: Arc::new(OutputStats::default()),
            gate: gammity_core::gate::SendGate::open(),
        };
        let task = tokio::spawn(factory.create().unwrap().run(ctx));
        assert!(
            wait_until(Duration::from_secs(5), || registry
                .lookup("/radio/s1")
                .is_some())
            .await
        );
        Self {
            bus,
            registry,
            sessions: SessionRegistry::new(),
            cancel,
            task,
            status,
        }
    }

    fn endpoint(&self) -> Arc<IcecastEndpoint> {
        self.registry.lookup("/radio/s1").unwrap()
    }

    async fn send(&self, data: &[u8], times: usize) {
        for _ in 0..times {
            for (i, c) in chunks(data).into_iter().enumerate() {
                self.bus.send(TsChunk::new_unchecked(c, Instant::now()));
                if i % 64 == 63 {
                    tokio::task::yield_now().await;
                }
            }
        }
    }

    fn listener(&self, meta: bool) -> Result<IcecastClient, IcecastError> {
        self.endpoint().open_client(
            &self.sessions,
            ClientRequest {
                remote: Some("192.0.2.9:4000".parse().unwrap()),
                user_agent: Some("test-player".into()),
                ..ClientRequest::default()
            },
            meta,
        )
    }

    async fn stop(self) {
        self.cancel.cancel();
        self.task.await.unwrap().unwrap();
    }
}

/// Everything the listener has been sent so far, without waiting for more.
async fn take_ready(client: &mut IcecastClient) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let next = std::future::poll_fn(|cx| match client.poll_next_chunk(cx) {
            Poll::Pending => Poll::Ready(None),
            Poll::Ready(v) => Poll::Ready(Some(v)),
        })
        .await;
        match next {
            Some(Some(bytes)) => out.extend_from_slice(&bytes),
            _ => return out,
        }
    }
}

/// A transport stream with `frames` AAC frames (audio only, with PAT and PMT).
fn aac_ts(frames: usize) -> Vec<u8> {
    let config = AacConfig::lc(44_100, 2).unwrap();
    let mut mux = EsMuxer::new(&[EsCodec::Aac(config)]).unwrap();
    let mut out = Vec::new();
    for i in 0..frames {
        let mut es = Vec::new();
        assert!(adts(&config, &[(i % 251) as u8; 200], &mut es));
        let pts = 90_000 + i as u64 * 2090;
        assert!(mux.write(
            &EsFrame {
                track: 0,
                pts,
                dts: pts,
                keyframe: true,
                data: &es,
            },
            pts,
            &mut out,
        ));
    }
    out
}

/// Splits `data` with ICY metadata every `metaint` bytes into audio and the blocks' titles.
fn strip_metadata(data: &[u8], metaint: usize) -> (Vec<u8>, Vec<String>) {
    let mut audio = Vec::new();
    let mut titles = Vec::new();
    let mut at = 0;
    while at + metaint < data.len() {
        audio.extend_from_slice(&data[at..at + metaint]);
        at += metaint;
        let units = usize::from(data[at]);
        at += 1;
        if units > 0 {
            let text = &data[at..at + units * 16];
            let text = String::from_utf8(text.to_vec()).unwrap();
            titles.push(text.trim_end_matches('\0').to_owned());
            at += units * 16;
        }
    }
    audio.extend_from_slice(&data[at..]);
    (audio, titles)
}

#[tokio::test]
async fn serves_adts_aac_with_burst_and_icy_metadata() {
    let out = Running::start(serde_json::json!({ "genre": "Talk", "name": "FM One" })).await;
    // Nothing known about the audio yet.
    assert_eq!(out.listener(false).unwrap_err(), IcecastError::NotReady);

    let ts = aac_ts(400);
    out.send(&ts, 1).await;
    assert!(
        wait_until(Duration::from_secs(5), || *out.status.borrow()
            == OutputStatus::Running)
        .await,
        "{:?}",
        *out.status.borrow()
    );
    let head = out.endpoint().describe(true).unwrap();
    assert_eq!(head.content_type, "audio/aac");
    assert_eq!(head.name, "FM One");
    assert_eq!(head.genre.as_deref(), Some("Talk"));
    assert_eq!(head.metaint, Some(METAINT));
    // 207-byte frames of 23.2 ms: about 71 kbit/s.
    let kbps = head.bitrate_kbps.unwrap();
    assert!((68..=74).contains(&kbps), "{kbps}");
    assert_eq!(out.endpoint().describe(false).unwrap().metaint, None);

    // A listener without metadata gets plain ADTS: the burst of about two seconds.
    let mut plain = out.listener(false).unwrap();
    assert_eq!(plain.head().metaint, None);
    let audio = take_ready(&mut plain).await;
    let frames = audio.len() / 207;
    assert_eq!(audio.len() % 207, 0);
    assert!((85..=95).contains(&frames), "burst of {frames} frames");
    assert!(
        audio
            .chunks(207)
            .all(|f| f[0] == 0xFF && f[1] & 0xF6 == 0xF0)
    );

    // A second listener asks for metadata; keep the audio coming until it has seen a block.
    let mut meta = out.listener(true).unwrap();
    assert_eq!(meta.head().metaint, Some(METAINT));
    let mut got = take_ready(&mut meta).await;
    out.send(&aac_ts(400), 1).await;
    assert!(
        wait_until(Duration::from_secs(5), || {
            got.extend(futures_ready(&mut meta));
            got.len() > METAINT + 100
        })
        .await
    );
    let (audio, titles) = strip_metadata(&got, METAINT);
    assert_eq!(titles, vec!["StreamTitle='Radio One';".to_owned()]);
    assert!(audio.len() >= METAINT);
    // The audio is still a run of whole ADTS frames (the cut of a new PES may drop frames, so
    // only look at the first burst).
    assert_eq!(&audio[..2], &[0xFF, 0xF1]);

    // Both are sessions of protocol `icecast`.
    let sessions = out.sessions.list();
    assert_eq!(sessions.len(), 2);
    assert!(
        sessions
            .iter()
            .all(|s| s.protocol() == SessionProtocol::Icecast
                && s.user_agent() == Some("test-player"))
    );
    drop(plain);
    drop(meta);
    assert!(wait_until(Duration::from_secs(5), || out.sessions.is_empty()).await);
    let registry = out.registry.clone();
    out.stop().await;
    assert!(registry.paths().is_empty());
}

/// Synchronous drain of what a listener has ready (for use inside `wait_until`).
fn futures_ready(client: &mut IcecastClient) -> Vec<u8> {
    use std::task::{Context, Waker};
    let mut out = Vec::new();
    let mut cx = Context::from_waker(Waker::noop());
    while let Poll::Ready(Some(bytes)) = client.poll_next_chunk(&mut cx) {
        out.extend_from_slice(&bytes);
    }
    out
}

#[tokio::test]
async fn path_alias_and_titles_from_the_source() {
    #[derive(Debug)]
    struct Titles;
    impl TitleSource for Titles {
        fn now_playing(&self, stream: &str) -> Option<String> {
            (stream == "s1").then(|| "Journaal".to_owned())
        }
    }
    let registry = IcecastRegistry::default();
    registry.set_titles(Arc::new(Titles));
    let out = Running::start_with(serde_json::json!({}), registry.clone(), None).await;
    assert!(Arc::ptr_eq(
        &out.endpoint(),
        &registry.lookup("/s1/shoutcast").unwrap()
    ));
    out.send(&aac_ts(300), 1).await;
    assert!(
        wait_until(Duration::from_secs(5), || out
            .endpoint()
            .describe(false)
            .is_ok())
        .await
    );
    let mut meta = out.listener(true).unwrap();
    let mut got = take_ready(&mut meta).await;
    out.send(&aac_ts(300), 1).await;
    assert!(
        wait_until(Duration::from_secs(5), || {
            got.extend(futures_ready(&mut meta));
            got.len() > METAINT + 100
        })
        .await
    );
    let (_, titles) = strip_metadata(&got, METAINT);
    assert_eq!(titles, vec!["StreamTitle='Journaal';".to_owned()]);
    drop(meta);
    out.stop().await;
}

#[tokio::test]
async fn mpeg_audio_is_audio_mpeg() {
    let out = Running::start(serde_json::json!({})).await;
    out.send(&read_fixture("mpeg2_mp2_spts.ts"), 1).await;
    assert!(
        wait_until(Duration::from_secs(5), || out
            .endpoint()
            .describe(false)
            .is_ok())
        .await,
        "{:?}",
        *out.status.borrow()
    );
    let head = out.endpoint().describe(false).unwrap();
    assert_eq!(head.content_type, "audio/mpeg");
    let mut l = out.listener(false).unwrap();
    let audio = take_ready(&mut l).await;
    assert!(audio.len() > 1000);
    assert_eq!(audio[0], 0xFF);
    assert_eq!(audio[1] & 0xE0, 0xE0);
    out.stop().await;
}

#[tokio::test]
async fn ac3_gives_unsupported_codec_and_recovers_on_an_input_switch() {
    let out = Running::start(serde_json::json!({})).await;
    out.send(&read_fixture("hevc_ac3_spts.ts"), 1).await;
    let mut status = out.status.clone();
    assert!(
        wait_until(Duration::from_secs(5), || matches!(
            *status.borrow_and_update(),
            OutputStatus::UnsupportedCodec { .. }
        ))
        .await,
        "{:?}",
        *out.status.borrow()
    );
    let IcecastError::Unsupported(reason) = out.listener(false).unwrap_err() else {
        panic!("expected unsupported");
    };
    assert!(reason.contains("AC-3"), "{reason}");
    // AAC after an input switch works again.
    out.send(&read_fixture("h264_aac_spts.ts"), 2).await;
    assert!(
        wait_until(Duration::from_secs(5), || *out.status.borrow()
            == OutputStatus::Running)
        .await
    );
    assert!(out.listener(false).is_ok());
    out.stop().await;
}

#[tokio::test]
async fn a_format_change_closes_the_listeners() {
    let out = Running::start(serde_json::json!({})).await;
    out.send(&read_fixture("h264_aac_spts.ts"), 2).await;
    assert!(
        wait_until(Duration::from_secs(5), || out
            .endpoint()
            .describe(false)
            .is_ok())
        .await
    );
    let l = out.listener(false).unwrap();
    out.send(&read_fixture("mpeg2_mp2_spts.ts"), 1).await;
    assert!(
        wait_until(Duration::from_secs(5), || l.session().is_closed()).await,
        "listener kept"
    );
    assert_eq!(l.abort_reason(), Some(REASON_FORMAT_CHANGED));
    out.stop().await;
}

#[tokio::test]
async fn max_clients_and_stopping_the_output() {
    let out = Running::start(serde_json::json!({ "max_clients": 1 })).await;
    out.send(&aac_ts(100), 1).await;
    assert!(
        wait_until(Duration::from_secs(5), || out
            .endpoint()
            .describe(false)
            .is_ok())
        .await
    );
    let first = out.listener(false).unwrap();
    assert_eq!(out.listener(false).unwrap_err(), IcecastError::Full);
    let session = Arc::clone(first.session());
    let ep = out.endpoint();
    out.stop().await;
    assert!(wait_until(Duration::from_secs(5), || session.is_closed()).await);
    // A normal end, not an error for the player.
    assert_eq!(first.abort_reason(), None);
    assert!(ep.cancel.is_cancelled());
}

fn framed(len: usize) -> Framed {
    Framed {
        chunk: AudioChunk {
            data: Bytes::from(vec![0xFF; len]),
            duration_us: 100_000,
        },
        bitrate: 0,
    }
}

#[tokio::test]
async fn a_stalled_listener_is_closed_as_slow_and_never_holds_up_the_others() {
    let hub = Hub::new("n".into(), None, "t");
    hub.set_format(Some(AudioFormat::Aac), None);
    let sessions = SessionRegistry::new();
    let stats = Arc::new(OutputStats::default());
    let add = |capacity: usize, policy: SlowPolicy| {
        let guard = sessions
            .open(
                NewSession {
                    stream: StreamId::new("s1"),
                    output: OutputId::new("radio"),
                    remote: None,
                    user_agent: None,
                    protocol: SessionProtocol::Icecast,
                    peer_info: None,
                    user: None,
                    query: Vec::new(),
                    parent_cancel: CancellationToken::new(),
                },
                None,
            )
            .unwrap();
        let (tx, rx) = mpsc::channel(capacity);
        let session = Arc::clone(guard.session());
        hub.lock().listeners.push(Listener {
            id: 0,
            tx,
            lag: LagTracker::new(policy),
            session: Arc::clone(&session),
            stats: Arc::clone(&stats),
        });
        (guard, session, rx)
    };
    let policy = SlowPolicy {
        episodes: 3,
        window: Duration::from_secs(10),
        stall: Duration::from_millis(50),
    };
    let (_g1, stuck, _stuck_rx) = add(4, policy);
    let (_g2, live, mut live_rx) = add(1024, policy);
    // The stuck queue holds 4 chunks; the fifth is dropped, which is counted but not fatal.
    for _ in 0..5 {
        hub.publish(&framed(10));
    }
    assert_eq!(stuck.dropped_chunks.get(), 1);
    assert!(!stuck.is_closed());
    // Still full after the stall limit: out, with the slow-consumer reason.
    tokio::time::sleep(Duration::from_millis(80)).await;
    hub.publish(&framed(10));
    assert!(stuck.is_closed());
    assert_eq!(stuck.close_reason(), Some(REASON_SLOW_CONSUMER));
    assert_eq!(stuck.lag_events.get(), 1);
    assert_eq!(hub.lock().listeners.len(), 1);
    // The other listener got everything.
    hub.publish(&framed(10));
    let mut n = 0;
    while live_rx.try_recv().is_ok() {
        n += 1;
    }
    assert_eq!(n, 7);
    assert!(!live.is_closed());
}

#[test]
fn hub_keeps_about_the_burst() {
    let hub = Hub::new("n".into(), None, "t");
    hub.set_format(Some(AudioFormat::Aac), None);
    for _ in 0..100 {
        hub.publish(&Framed {
            chunk: AudioChunk {
                data: Bytes::from_static(&[0xFF; 100]),
                duration_us: 100_000,
            },
            bitrate: 0,
        });
    }
    let st = hub.lock();
    // 100 ms chunks: the ring covers 2.0 s to 2.1 s, never less than the burst.
    assert!(
        st.ring_us >= BURST_US && st.ring_us < BURST_US + 100_000,
        "{}",
        st.ring_us
    );
    assert_eq!(st.ring.len() as u64 * 100_000, st.ring_us);
    assert_eq!(st.ring_bytes, st.ring.len() * 100);
}
