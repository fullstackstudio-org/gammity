//! Interop probe: raw srt-tokio (without the gammity layer) against libsrt, used by
//! `scripts/srt-interop-proof.sh`. See `docs/decisions/srt.md`.
//!
//! ```text
//! srtprobe <recv-listen|recv-call|send-listen|send-call> <addr> <seconds> [passphrase|-] [pbkeylen] [latency_ms]
//! ```
//!
//! Receivers write the payload to stdout; senders read stdin in 1316-byte messages.
//! Set `PROBE_MSS_FIX=1` to advertise MSS 1500 in the handshake (the workaround that
//! `gammity-srt` always applies). Statistics go to stderr as one `PROBE ...` line.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use srt_tokio::SrtSocket;
use srt_tokio::options::PacketSize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 4 {
        eprintln!("usage: srtprobe <mode> <addr> <seconds> [passphrase|-] [pbkeylen] [latency_ms]");
        std::process::exit(64);
    }
    let mode = args[1].as_str();
    let addr = args[2].as_str();
    let secs: u64 = args[3].parse().expect("seconds");
    let pass = args.get(4).filter(|s| !s.is_empty() && *s != "-").cloned();
    let keylen: u16 = args.get(5).and_then(|s| s.parse().ok()).unwrap_or(16);
    let latency: u64 = args.get(6).and_then(|s| s.parse().ok()).unwrap_or(120);
    let mss_fix = std::env::var_os("PROBE_MSS_FIX").is_some();

    let mut builder = SrtSocket::builder()
        .latency(Duration::from_millis(latency))
        .set(|o| {
            o.connect.timeout = Duration::from_secs(10);
            if mss_fix {
                o.sender.max_payload_size = PacketSize(1500);
            }
        });
    if let Some(p) = &pass {
        builder = builder.encryption(keylen, p.clone());
    }
    let t0 = Instant::now();
    let sock = if mode.ends_with("listen") {
        builder.listen_on(addr).await
    } else {
        builder.call(addr, None).await
    };
    let mut sock = match sock {
        Ok(s) => s,
        Err(e) => {
            eprintln!(
                "PROBE connect error after {:?}: {e} (kind {:?})",
                t0.elapsed(),
                e.kind()
            );
            std::process::exit(2);
        }
    };
    eprintln!(
        "PROBE connected in {:?}: {}",
        t0.elapsed(),
        sock.settings().remote
    );

    let latest = Arc::new(Mutex::new(None));
    let mut stats_rx = sock.statistics().clone();
    let sink = Arc::clone(&latest);
    tokio::spawn(async move {
        while let Some(s) = stats_rx.next().await {
            *sink.lock().unwrap() = Some(s);
        }
    });

    let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
    let mut bytes = 0u64;
    if mode.starts_with("recv") {
        let mut out = tokio::io::stdout();
        loop {
            tokio::select! {
                () = tokio::time::sleep_until(deadline) => break,
                item = sock.next() => match item {
                    Some(Ok((_, data))) => {
                        bytes += data.len() as u64;
                        out.write_all(&data).await.unwrap();
                    }
                    Some(Err(e)) => { eprintln!("PROBE recv error: {e}"); break; }
                    None => { eprintln!("PROBE peer closed"); break; }
                }
            }
        }
        out.flush().await.unwrap();
    } else {
        let mut input = tokio::io::stdin();
        let mut buf = vec![0u8; 1316];
        loop {
            let mut filled = 0;
            while filled < buf.len() {
                let n = input.read(&mut buf[filled..]).await.unwrap();
                if n == 0 {
                    break;
                }
                filled += n;
            }
            if filled == 0 || tokio::time::Instant::now() > deadline {
                break;
            }
            bytes += filled as u64;
            let message = Bytes::copy_from_slice(&buf[..filled]);
            if sock.send((Instant::now(), message)).await.is_err() {
                eprintln!("PROBE send error");
                break;
            }
        }
        let _ = sock.close().await;
    }
    // Let the last statistics report arrive.
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let snapshot = latest.lock().unwrap().clone();
    match snapshot {
        Some(s) => eprintln!(
            "PROBE bytes={bytes} rx_data={} rx_unique={} rx_retrans={} rx_dropped={} \
             rx_decrypt_err={} tx_data={} tx_retrans={} tx_loss={} tx_dropped={} nak_tx={} nak_rx={}",
            s.rx_data,
            s.rx_unique_data,
            s.rx_retransmit_data,
            s.rx_dropped_data,
            s.rx_decrypt_errors,
            s.tx_data,
            s.tx_retransmit_data,
            s.tx_loss_data,
            s.tx_dropped_data,
            s.tx_nak,
            s.rx_nak
        ),
        None => eprintln!("PROBE bytes={bytes} (no stats)"),
    }
}
