use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::*;
use crate::testing::{FakeClock, FakeDisk, TempDir, segment};
use crate::{Clock, DvrConfig, DvrManager, FreeSpace, PushOutcome, RetentionConfig};

const T0: i64 = 1_796_000_000_000;

/// A segment of `packets` TS packets on `pid` whose first packet carries a PCR (adaptation
/// field only, so it does not count in the continuity counter) and whose other packets are
/// payload packets.
fn ts_data(pid: u16, cc: u8, packets: usize) -> Bytes {
    let mut v = Vec::new();
    let mut p = [0xFFu8; TS_PACKET_SIZE];
    p[0] = 0x47;
    p[1] = (pid >> 8) as u8 & 0x1F;
    p[2] = pid as u8;
    p[3] = 0x20 | (cc & 0x0F);
    p[4] = 183;
    p[5] = 0x10;
    p[6..12].copy_from_slice(&[0, 0, 0, 1, 0x7E, 0]);
    v.extend_from_slice(&p);
    let mut next = cc;
    for _ in 1..packets {
        next = (next + 1) & 0x0F;
        let mut q = [0xAAu8; TS_PACKET_SIZE];
        q[0] = 0x47;
        q[1] = (pid >> 8) as u8 & 0x1F;
        q[2] = pid as u8;
        q[3] = 0x10 | next;
        v.extend_from_slice(&q);
    }
    Bytes::from(v)
}

fn meta(start_ms: i64, dur_ms: u32, len: usize) -> SegmentMeta {
    SegmentMeta {
        extent: 0,
        sequence: u64::try_from(start_ms / 1000).unwrap(),
        start_ms,
        duration_90k: dur_ms * 90,
        start_pts: None,
        offset: 0,
        len: u32::try_from(len).unwrap(),
        discontinuity: false,
        keyframe: true,
        gap_before: false,
    }
}

/// An in-memory archive that tests can grow.
#[derive(Default)]
struct Fake {
    segs: Mutex<Vec<(SegmentMeta, Option<Bytes>)>>,
}

impl Fake {
    fn push(&self, m: SegmentMeta, data: Bytes) {
        self.segs.lock().unwrap().push((m, Some(data)));
    }

    fn remove_data(&self, start_ms: i64) {
        for (m, d) in self.segs.lock().unwrap().iter_mut() {
            if m.start_ms == start_ms {
                *d = None;
            }
        }
    }
}

impl SegmentSource for Fake {
    async fn first(&self, from_ms: i64) -> io::Result<Option<SegmentMeta>> {
        let segs = self.segs.lock().unwrap();
        Ok(segs.iter().map(|(m, _)| *m).find(|m| m.end_ms() > from_ms))
    }

    async fn next(&self, prev: &SegmentMeta) -> io::Result<Option<SegmentMeta>> {
        let segs = self.segs.lock().unwrap();
        Ok(segs
            .iter()
            .map(|(m, _)| *m)
            .find(|m| m.start_ms > prev.start_ms))
    }

    async fn read(&self, m: &SegmentMeta) -> io::Result<Option<Bytes>> {
        let segs = self.segs.lock().unwrap();
        Ok(segs
            .iter()
            .find(|(s, _)| s.start_ms == m.start_ms)
            .and_then(|(_, d)| d.clone()))
    }
}

/// `n` segments of `dur_ms` of `len` bytes each, back to back from `T0`.
fn filled(n: i64, dur_ms: u32, len: usize) -> Arc<Fake> {
    let f = Arc::new(Fake::default());
    for i in 0..n {
        f.push(
            meta(T0 + i * i64::from(dur_ms), dur_ms, len),
            Bytes::from(vec![i as u8; len]),
        );
    }
    f
}

/// Collects `(elapsed since start, bytes)` until the channel closes.
fn collect(mut rx: mpsc::Receiver<Bytes>) -> tokio::task::JoinHandle<Vec<(Duration, Bytes)>> {
    let start = Instant::now();
    tokio::spawn(async move {
        let mut out = Vec::new();
        while let Some(b) = rx.recv().await {
            out.push((start.elapsed(), b));
        }
        out
    })
}

#[tokio::test(start_paused = true)]
async fn a_timeshift_sends_the_first_segment_at_once_then_one_per_duration() {
    let src = filled(5, 2000, 376);
    let (tx, rx) = mpsc::channel(8);
    let got = collect(rx);
    let cancel = CancellationToken::new();
    let first = src.first(T0).await.unwrap().unwrap();
    let feed = {
        let (src, cancel) = (Arc::clone(&src), cancel.clone());
        tokio::spawn(async move {
            run_timeshift(&*src, first, &tx, &cancel, FeedOptions::default()).await
        })
    };
    sleep(Duration::from_secs(9)).await;
    cancel.cancel();
    assert!(matches!(feed.await.unwrap(), End::Cancelled));
    let got = got.await.unwrap();
    let times: Vec<u64> = got.iter().map(|(t, _)| t.as_secs()).collect();
    assert_eq!(times, [0, 2, 4, 6, 8]);
    for (i, (_, b)) in got.iter().enumerate() {
        assert_eq!(b.len(), 376);
        assert!(b.iter().all(|&x| x == i as u8));
    }
}

#[tokio::test(start_paused = true)]
async fn a_timeshift_that_reaches_the_live_edge_waits_for_new_segments() {
    let src = filled(2, 2000, 188);
    let (tx, rx) = mpsc::channel(8);
    let got = collect(rx);
    let cancel = CancellationToken::new();
    let first = src.first(T0).await.unwrap().unwrap();
    let feed = {
        let (src, cancel) = (Arc::clone(&src), cancel.clone());
        tokio::spawn(async move {
            run_timeshift(&*src, first, &tx, &cancel, FeedOptions::default()).await
        })
    };
    // Segments 3 and 4 appear at 5.2 s, after the stream caught up at 4 s.
    sleep(Duration::from_millis(5200)).await;
    src.push(meta(T0 + 4000, 2000, 188), Bytes::from(vec![2u8; 188]));
    src.push(meta(T0 + 6000, 2000, 188), Bytes::from(vec![3u8; 188]));
    sleep(Duration::from_secs(6)).await;
    cancel.cancel();
    assert!(matches!(feed.await.unwrap(), End::Cancelled));
    let got = got.await.unwrap();
    let ms: Vec<u128> = got.iter().map(|(t, _)| t.as_millis()).collect();
    assert_eq!(ms.len(), 4);
    assert_eq!(&ms[..2], &[0, 2000]);
    // Found by the poll at 5.5 s (sent at once, no burst), the next one a segment later.
    assert_eq!(ms[2], 5500);
    assert_eq!(ms[3], 7500);
}

#[tokio::test(start_paused = true)]
async fn a_gap_gets_a_discontinuity_packet_on_the_pcr_pid() {
    let src = Arc::new(Fake::default());
    src.push(meta(T0, 2000, 188 * 4), ts_data(0x100, 0, 4));
    let mut after = meta(T0 + 10_000, 2000, 188 * 3);
    after.gap_before = true;
    // The PCR packet of the new segment has counter 9 and no payload.
    src.push(after, ts_data(0x100, 9, 3));
    let (tx, rx) = mpsc::channel(16);
    let got = collect(rx);
    let cancel = CancellationToken::new();
    let first = src.first(T0).await.unwrap().unwrap();
    let feed = {
        let (src, cancel) = (Arc::clone(&src), cancel.clone());
        tokio::spawn(async move {
            run_timeshift(&*src, first, &tx, &cancel, FeedOptions::default()).await
        })
    };
    sleep(Duration::from_secs(3)).await;
    cancel.cancel();
    assert!(matches!(feed.await.unwrap(), End::Cancelled));
    let got = got.await.unwrap();
    assert_eq!(got.len(), 3, "segment, marker, segment");
    assert_eq!(got[0].1.len(), 188 * 4);
    let marker = &got[1].1;
    assert_eq!(marker.len(), 188);
    assert_eq!(marker[..], discontinuity_packet(0x100, 9).unwrap()[..]);
    let p = TsPacket::new(marker[..].try_into().unwrap());
    assert!(p.discontinuity());
    assert_eq!(p.pid(), 0x100);
    assert_eq!(got[2].1.len(), 188 * 3);
    // A hole is not waited for: the schedule counts recorded media time.
    assert_eq!(got[1].0, got[2].0);
    assert_eq!(got[2].0, Duration::from_secs(2));
}

#[tokio::test(start_paused = true)]
async fn data_without_a_pcr_gets_no_marker() {
    assert_eq!(discontinuity_before(&[0u8; 1880]), None);
    assert_eq!(discontinuity_before(&[]), None);
    let mut d = ts_data(0x20, 3, 2).to_vec();
    // A payload packet first: the PCR packet comes later, here nowhere.
    d[5] = 0x00;
    assert_eq!(discontinuity_before(&d), None);
    // With a payload, the counter before it is used.
    let mut p = [0xFFu8; TS_PACKET_SIZE];
    p[..4].copy_from_slice(&[0x47, 0x01, 0x00, 0x37]);
    p[4] = 7;
    p[5] = 0x10;
    let m = discontinuity_before(&p).unwrap();
    assert_eq!(m[3] & 0x0F, 6);
}

#[tokio::test(start_paused = true)]
async fn a_client_that_does_not_read_is_cut_off_after_the_stall() {
    // 4 chunks of 64 KiB per segment, a channel that holds one and nobody reading.
    let src = filled(3, 2000, 256 * 1024);
    let (tx, _rx) = mpsc::channel(1);
    let cancel = CancellationToken::new();
    let first = src.first(T0).await.unwrap().unwrap();
    let opts = FeedOptions {
        chunk: 64 * 1024,
        ..FeedOptions::default()
    };
    let start = Instant::now();
    let end = run_timeshift(&*src, first, &tx, &cancel, opts).await;
    assert!(matches!(end, End::SlowConsumer));
    assert_eq!(start.elapsed(), opts.stall);
}

#[tokio::test(start_paused = true)]
async fn a_client_slower_than_real_time_is_cut_off_by_the_lag() {
    let src = filled(30, 1000, 188);
    let (tx, mut rx) = mpsc::channel(1);
    let cancel = CancellationToken::new();
    let first = src.first(T0).await.unwrap().unwrap();
    let reader = tokio::spawn(async move {
        let mut n = 0;
        // One segment every 3 s while the stream plays one per second.
        while rx.recv().await.is_some() {
            n += 1;
            sleep(Duration::from_secs(3)).await;
        }
        n
    });
    let end = run_timeshift(&*src, first, &tx, &cancel, FeedOptions::default()).await;
    assert!(matches!(end, End::SlowConsumer));
    drop(tx);
    let read = reader.await.unwrap();
    assert!((5..=9).contains(&read), "{read}");
}

#[tokio::test(start_paused = true)]
async fn a_client_that_leaves_ends_the_feed_even_while_waiting() {
    let src = filled(1, 2000, 188);
    let (tx, rx) = mpsc::channel(4);
    let cancel = CancellationToken::new();
    let first = src.first(T0).await.unwrap().unwrap();
    let feed = {
        let (src, cancel) = (Arc::clone(&src), cancel.clone());
        tokio::spawn(async move {
            run_timeshift(&*src, first, &tx, &cancel, FeedOptions::default()).await
        })
    };
    sleep(Duration::from_secs(1)).await;
    drop(rx);
    assert!(matches!(feed.await.unwrap(), End::ClientGone));
}

#[tokio::test(start_paused = true)]
async fn a_removed_segment_is_skipped_with_a_marker() {
    let src = Arc::new(Fake::default());
    src.push(meta(T0, 2000, 188 * 2), ts_data(0x100, 0, 2));
    src.push(meta(T0 + 2000, 2000, 188 * 2), ts_data(0x100, 2, 2));
    src.push(meta(T0 + 4000, 2000, 188 * 2), ts_data(0x100, 4, 2));
    src.remove_data(T0 + 2000);
    let (tx, rx) = mpsc::channel(16);
    let got = collect(rx);
    let cancel = CancellationToken::new();
    let first = src.first(T0).await.unwrap().unwrap();
    let feed = {
        let (src, cancel) = (Arc::clone(&src), cancel.clone());
        tokio::spawn(async move {
            run_timeshift(&*src, first, &tx, &cancel, FeedOptions::default()).await
        })
    };
    sleep(Duration::from_secs(7)).await;
    cancel.cancel();
    feed.await.unwrap();
    let got = got.await.unwrap();
    let sizes: Vec<usize> = got.iter().map(|(_, b)| b.len()).collect();
    assert_eq!(sizes, [376, 188, 376]);
}

#[tokio::test(start_paused = true)]
async fn an_export_sends_every_byte_at_once_and_finishes() {
    let src = filled(6, 2000, 188 * 5);
    let metas: Vec<SegmentMeta> = {
        let segs = src.segs.lock().unwrap();
        segs.iter().map(|(m, _)| *m).collect()
    };
    let (tx, rx) = mpsc::channel(2);
    let got = collect(rx);
    let cancel = CancellationToken::new();
    let opts = FeedOptions {
        chunk: 300,
        ..FeedOptions::default()
    };
    let end = run_export(&*src, &metas, &tx, &cancel, opts).await;
    drop(tx);
    assert!(matches!(end, End::Finished));
    let got = got.await.unwrap();
    let total: usize = got.iter().map(|(_, b)| b.len()).sum();
    assert_eq!(total, 6 * 188 * 5);
    assert!(got.iter().all(|(t, b)| t.is_zero() && b.len() <= 300));
    // Content in order.
    let all: Vec<u8> = got.iter().flat_map(|(_, b)| b.iter().copied()).collect();
    for i in 0..6usize {
        assert!(all[i * 940..(i + 1) * 940].iter().all(|&x| x == i as u8));
    }
}

#[tokio::test(start_paused = true)]
async fn an_export_marks_gaps_and_a_slow_client_is_cut_off() {
    let src = Arc::new(Fake::default());
    src.push(meta(T0, 2000, 188 * 2), ts_data(0x100, 0, 2));
    let mut m2 = meta(T0 + 20_000, 2000, 188 * 2);
    m2.discontinuity = true;
    src.push(m2, ts_data(0x100, 7, 2));
    let metas: Vec<SegmentMeta> = src.segs.lock().unwrap().iter().map(|(m, _)| *m).collect();
    let (tx, rx) = mpsc::channel(16);
    let got = collect(rx);
    let cancel = CancellationToken::new();
    let end = run_export(&*src, &metas, &tx, &cancel, FeedOptions::default()).await;
    drop(tx);
    assert!(matches!(end, End::Finished));
    let sizes: Vec<usize> = got.await.unwrap().iter().map(|(_, b)| b.len()).collect();
    assert_eq!(sizes, [376, 188, 376]);

    // Nobody reads.
    let (tx, _rx) = mpsc::channel(1);
    let big = filled(2, 2000, 512 * 1024);
    let metas: Vec<SegmentMeta> = big.segs.lock().unwrap().iter().map(|(m, _)| *m).collect();
    let opts = FeedOptions {
        chunk: 64 * 1024,
        ..FeedOptions::default()
    };
    let start = Instant::now();
    let end = run_export(&*big, &metas, &tx, &cancel, opts).await;
    assert!(matches!(end, End::SlowConsumer));
    assert_eq!(start.elapsed(), opts.stall);
    cancel.cancel();
    let end = run_export(&*big, &metas, &tx, &cancel, opts).await;
    assert!(matches!(end, End::Cancelled));
}

// --- the ArchiveReader as a source -------------------------------------------------------

fn archive(tag: &str) -> (TempDir, DvrManager, Arc<FakeClock>) {
    let tmp = TempDir::new(tag);
    let clock = FakeClock::new(T0);
    let disk = FakeDisk::new(u64::MAX / 2);
    let mut cfg = DvrConfig::new(tmp.path().join("dvr"));
    cfg.background = false;
    let c: Arc<dyn Clock> = clock.clone();
    let d: Arc<dyn FreeSpace> = disk;
    let m = DvrManager::with_providers(cfg, c, d).expect("manager");
    (tmp, m, clock)
}

#[tokio::test(flavor = "multi_thread")]
async fn the_reader_finds_starts_and_followers_across_holes() {
    let (_tmp, m, clock) = archive("ts-reader");
    let h = m.open_archive("a", RetentionConfig::default()).unwrap();
    // Segments at 0, 6, 12 s, a hole of 120 s, segments at 138 and 144 s.
    let starts = [0, 6000, 12_000, 138_000, 144_000];
    for (i, s) in starts.iter().enumerate() {
        clock.set(T0 + s);
        assert_eq!(
            h.push(segment(940, i as u64, 6000), T0 + s),
            PushOutcome::Queued
        );
    }
    h.flush().unwrap();
    let r = m.reader("a").unwrap();

    // Inside a segment, at its start.
    let m1 = r.first(T0 + 7000).await.unwrap().unwrap();
    assert_eq!(m1.start_ms, T0 + 6000);
    assert_eq!(r.first(T0).await.unwrap().unwrap().start_ms, T0);
    // Before the archive: the first segment.
    assert_eq!(r.first(T0 - 50_000).await.unwrap().unwrap().start_ms, T0);
    // In the hole: the first segment after it.
    assert_eq!(
        r.first(T0 + 60_000).await.unwrap().unwrap().start_ms,
        T0 + 138_000
    );
    // At the live edge, just past the end, and far past it.
    assert_eq!(
        r.first(T0 + 151_000).await.unwrap().unwrap().start_ms,
        T0 + 144_000
    );
    assert_eq!(r.first(T0 + 151_000 + 10 * 60_000).await.unwrap(), None);

    // Followers, also across the hole; none after the last one.
    let m3 = r.next(&m1).await.unwrap().unwrap();
    assert_eq!(m3.start_ms, T0 + 12_000);
    let after_hole = r.next(&m3).await.unwrap().unwrap();
    assert_eq!(after_hole.start_ms, T0 + 138_000);
    assert!(after_hole.gap_before);
    let last = r.next(&after_hole).await.unwrap().unwrap();
    assert_eq!(last.start_ms, T0 + 144_000);
    assert_eq!(r.next(&last).await.unwrap(), None);

    // The bytes come through the trait.
    let data = SegmentSource::read(&r, &last).await.unwrap().unwrap();
    assert_eq!(data.len(), 940);
}
