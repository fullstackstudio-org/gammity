//! Interop probe: the gammity SRT layer (libsrt) against external libsrt peers, used by
//! `scripts/srt-interop-proof.sh`. See `docs/decisions/srt.md`.
//!
//! ```text
//! srtprobe <recv-listen|recv-call|send-listen|send-call> <addr> <seconds> [passphrase|-] [pbkeylen] [latency_ms]
//! ```
//!
//! Receivers write the payload to stdout; senders read stdin in 1316-byte messages. A
//! listener sets no key length (it takes the caller's). Statistics go to stderr as one
//! `PROBE ...` line.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use gammity_srt::{Sent, SrtConnection, SrtOptions, SrtPassphrase, SrtServer};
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
    let keylen: u8 = args.get(5).and_then(|s| s.parse().ok()).unwrap_or(16);
    let latency: u64 = args.get(6).and_then(|s| s.parse().ok()).unwrap_or(120);

    let opts = SrtOptions {
        latency: Duration::from_millis(latency),
        passphrase: pass.map(|p| SrtPassphrase::new(p).expect("passphrase")),
        pbkeylen: keylen,
        connect_timeout: Duration::from_secs(10),
        ..SrtOptions::default()
    };
    let t0 = Instant::now();
    let conn = if mode.ends_with("listen") {
        let local: SocketAddr = addr.parse().expect("listen address");
        let opts = SrtOptions {
            local_ip: Some(local.ip()),
            ..opts
        };
        let mut server = SrtServer::bind(local.port(), &opts, Some(1))
            .await
            .expect("bind");
        let deadline = tokio::time::sleep(Duration::from_secs(secs));
        tokio::pin!(deadline);
        loop {
            let request = tokio::select! {
                () = &mut deadline => {
                    eprintln!("PROBE connect error after {:?}: no caller", t0.elapsed());
                    std::process::exit(2);
                }
                r = server.next_request() => r.expect("listener stopped"),
            };
            match request.accept().await {
                Ok(c) => break Ok(c),
                Err(e) => eprintln!("PROBE refused caller after {:?}: {e}", t0.elapsed()),
            }
        }
    } else {
        gammity_srt::connect(addr, &opts).await
    };
    let mut conn: SrtConnection = match conn {
        Ok(c) => c,
        Err(e) => {
            eprintln!("PROBE connect error after {:?}: {e}", t0.elapsed());
            std::process::exit(2);
        }
    };
    eprintln!("PROBE connected in {:?}: {}", t0.elapsed(), conn.peer());

    let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
    let mut bytes = 0u64;
    let mut dropped = 0u64;
    if mode.starts_with("recv") {
        let mut out = tokio::io::stdout();
        // Sample the statistics now and then: the last sample survives the peer's close.
        let mut tick = tokio::time::interval(Duration::from_millis(500));
        loop {
            tokio::select! {
                () = tokio::time::sleep_until(deadline) => break,
                _ = tick.tick() => { let _ = conn.stats(); }
                item = conn.recv() => match item {
                    Some(data) => {
                        bytes += data.len() as u64;
                        out.write_all(&data).await.unwrap();
                    }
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
            if bytes % (1316 * 512) < 1316 {
                let _ = conn.stats();
            }
            match conn.send(&buf[..filled]) {
                Ok(Sent::Queued) => {}
                Ok(Sent::Dropped) => dropped += 1,
                Err(e) => {
                    eprintln!("PROBE send error: {e}");
                    break;
                }
            }
        }
        // Give retransmissions of the last packets time before closing.
        tokio::time::sleep(Duration::from_millis(latency * 4 + 500)).await;
    }
    match conn.stats() {
        Some(s) => eprintln!(
            "PROBE bytes={bytes} send_dropped={dropped} rtt={:?} rx_packets={} rx_lost={} \
             rx_retrans={} rx_dropped={} rx_decrypt_err={} tx_packets={} tx_retrans={} \
             tx_lost={} tx_dropped={} nak_tx={} nak_rx={}",
            s.rtt,
            s.rx_packets,
            s.rx_lost,
            s.rx_retransmitted,
            s.rx_dropped,
            s.rx_decrypt_errors,
            s.tx_packets,
            s.tx_retransmitted,
            s.tx_lost,
            s.tx_dropped,
            s.rx_loss_reports,
            s.tx_loss_reports
        ),
        None => eprintln!("PROBE bytes={bytes} (no stats)"),
    }
    conn.close().await;
}
