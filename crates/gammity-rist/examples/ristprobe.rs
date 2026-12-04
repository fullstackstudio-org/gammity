//! RIST probe for the interop proof (`scripts/rist-interop.sh`, docs/decisions/rist.md): the
//! gammity RIST layer as a plain sender or receiver, so external RIST tools can be tested
//! against it without a full server.
//!
//! ```text
//! ristprobe recv <profile> <peer> <seconds> <secret|-> <buffer_ms>  > received.ts
//! ristprobe send <profile> <peer> <secret|-> <buffer_ms>            < input.ts (paced)
//! ```
//!
//! `<profile>` is `simple`, `main` or `advanced`; `<peer>` is `listen:<ip>:<port>` or
//! `call:<host>:<port>`. Receiving stops after `<seconds>`; sending stops at the end of the
//! input (after the buffer has drained). The figures are printed on stderr as one line
//! starting with `PROBE`.
//!
//! SRP authentication (main and advanced profile) comes from the environment:
//! `RISTPROBE_SRP_COMPAT=1` (the SRP format of librist before 0.2.16, for the old distribution
//! tools), `RISTPROBE_SRP_USER` and `RISTPROBE_SRP_PASSWORD` (what a caller presents, or the one user
//! a listener accepts) and `RISTPROBE_SRP_USERS=name:password,name:password` (a listener's
//! accounts).

#![allow(clippy::print_stderr, clippy::unwrap_used, clippy::expect_used)]

use std::io::{Read, Write};
use std::time::Duration;

use gammity_rist::{Peer, Profile, RistOptions, RistReceiver, RistSender, RistStats, SrpUser};

fn usage() -> ! {
    eprintln!(
        "usage: ristprobe recv <profile> <peer> <seconds> <secret|-> <buffer_ms>\n       ristprobe send <profile> <peer> <secret|-> <buffer_ms>\n<peer>: listen:<ip>:<port> | call:<host>:<port>"
    );
    std::process::exit(2);
}

fn profile(s: &str) -> Profile {
    match s {
        "simple" => Profile::Simple,
        "main" => Profile::Main,
        "advanced" => Profile::Advanced,
        _ => usage(),
    }
}

fn peer(s: &str) -> Peer {
    let (kind, rest) = s.split_once(':').unwrap_or_else(|| usage());
    let (host, port) = rest.rsplit_once(':').unwrap_or_else(|| usage());
    Peer {
        listen: match kind {
            "listen" => true,
            "call" => false,
            _ => usage(),
        },
        host: Some(host.to_owned()),
        port: port.parse().unwrap_or_else(|_| usage()),
        interface: None,
        weight: 0,
    }
}

fn srp_from_env() -> (Option<SrpUser>, Vec<SrpUser>) {
    let user = match (
        std::env::var("RISTPROBE_SRP_USER"),
        std::env::var("RISTPROBE_SRP_PASSWORD"),
    ) {
        (Ok(username), Ok(password)) => Some(SrpUser { username, password }),
        _ => None,
    };
    let users = std::env::var("RISTPROBE_SRP_USERS")
        .unwrap_or_default()
        .split(',')
        .filter_map(|pair| pair.split_once(':'))
        .map(|(username, password)| SrpUser {
            username: username.to_owned(),
            password: password.to_owned(),
        })
        .collect();
    (user, users)
}

fn options(profile_arg: &str, peer_arg: &str, secret: &str, buffer: &str) -> RistOptions {
    let (srp_user, srp_users) = srp_from_env();
    RistOptions {
        srp_user,
        srp_users,
        srp_compat: std::env::var("RISTPROBE_SRP_COMPAT").is_ok_and(|v| v == "1"),
        profile: profile(profile_arg),
        peers: vec![peer(peer_arg)],
        buffer_ms: buffer.parse().unwrap_or_else(|_| usage()),
        secret: (secret != "-").then(|| secret.to_owned()),
        label: "ristprobe".into(),
        ..RistOptions::default()
    }
}

fn report(what: &str, bytes: u64, s: &RistStats) {
    eprintln!(
        "PROBE {what} bytes={bytes} packets={} missing={} recovered={} lost={} retransmitted={} rtt_us={} peers={} quality={}",
        s.packets, s.missing, s.recovered, s.lost, s.retransmitted, s.rtt_us, s.peers, s.quality
    );
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("recv") if args.len() == 6 => {
            let opts = options(&args[1], &args[2], &args[4], &args[5]);
            let secs: u64 = args[3].parse().unwrap_or_else(|_| usage());
            let mut rx = RistReceiver::start(&opts).expect("start the receiver");
            let mut out = std::io::stdout().lock();
            let mut bytes = 0u64;
            let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
            loop {
                tokio::select! {
                    batch = rx.recv_batch() => {
                        let batch = batch.expect("receive");
                        bytes += batch.len() as u64;
                        out.write_all(&batch).expect("write stdout");
                    }
                    () = tokio::time::sleep_until(deadline) => break,
                }
            }
            out.flush().expect("flush stdout");
            report("recv", bytes, &rx.stats());
            rx.close().await;
        }
        Some("send") if args.len() == 5 => {
            let opts = options(&args[1], &args[2], &args[3], &args[4]);
            let buffer = Duration::from_millis(u64::from(opts.buffer_ms));
            let tx = RistSender::start(&opts).expect("start the sender");
            // stdin is read on a thread: it is paced by the producer (tsp -P regulate).
            let (feed, mut chunks) = tokio::sync::mpsc::channel::<Vec<u8>>(256);
            std::thread::spawn(move || {
                let mut input = std::io::stdin().lock();
                let mut buf = vec![0u8; 7 * 188];
                loop {
                    match input.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if feed.blocking_send(buf[..n].to_vec()).is_err() {
                                break;
                            }
                        }
                    }
                }
            });
            let mut bytes = 0u64;
            let mut pending = Vec::new();
            while let Some(chunk) = chunks.recv().await {
                pending.extend_from_slice(&chunk);
                let whole = pending.len() / 188 * 188;
                if whole > 0 {
                    bytes += whole as u64;
                    tx.send(&pending[..whole]);
                    pending.drain(..whole);
                }
            }
            // Let retransmissions of the tail finish, and one statistics interval pass.
            tokio::time::sleep(buffer * 2 + Duration::from_millis(1200)).await;
            report("send", bytes, &tx.stats());
            tx.close().await;
        }
        _ => usage(),
    }
}
