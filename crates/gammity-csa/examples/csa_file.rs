//! Scrambles or descrambles a TS file with one fixed control word, for interop checks
//! against other implementations (for example TSDuck's `tsp -P scrambler`).
//!
//! ```text
//! cargo run --release -p gammity-csa --example csa_file -- descramble <cw> <in.ts> <out.ts>
//! cargo run --release -p gammity-csa --example csa_file -- scramble <cw> <pid,pid,..> <in.ts> <out.ts>
//! ```
//!
//! `<cw>` is 16 hex digits, used as given (both parities). `scramble` marks packets even.

use std::process::ExitCode;

use gammity_csa::{Key, KeyPair, PACKET_SIZE, Parity, descramble_packets, scramble_packets_where};

fn parse_cw(text: &str) -> Option<[u8; 8]> {
    if text.len() != 16 {
        return None;
    }
    let mut cw = [0u8; 8];
    for (i, b) in cw.iter_mut().enumerate() {
        *b = u8::from_str_radix(text.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(cw)
}

fn run(args: &[String]) -> Result<(), String> {
    let usage = "usage: csa_file descramble <cw> <in> <out> | scramble <cw> <pids> <in> <out>";
    let (mode, cw) = match args {
        [mode, cw, ..] => (mode.as_str(), parse_cw(cw).ok_or("bad control word")?),
        _ => return Err(usage.into()),
    };
    let key = Key::new(cw);
    let (pids, input, output) = match (mode, &args[2..]) {
        ("descramble", [input, output]) => (Vec::new(), input, output),
        ("scramble", [pids, input, output]) => {
            let pids = pids
                .split(',')
                .map(|p| p.parse::<u16>().map_err(|e| format!("bad pid {p}: {e}")))
                .collect::<Result<Vec<_>, _>>()?;
            (pids, input, output)
        }
        _ => return Err(usage.into()),
    };
    let mut data = std::fs::read(input).map_err(|e| format!("{input}: {e}"))?;
    let (packets, _) = data.as_chunks_mut::<PACKET_SIZE>();
    if mode == "descramble" {
        let stats = descramble_packets(packets, &KeyPair::same(key));
        eprintln!("{stats:?}");
    } else {
        let stats = scramble_packets_where(packets, &key, Parity::Even, |p| {
            pids.contains(&(u16::from(p[1] & 0x1F) << 8 | u16::from(p[2])))
        });
        eprintln!("{stats:?}");
    }
    std::fs::write(output, &data).map_err(|e| format!("{output}: {e}"))
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}
