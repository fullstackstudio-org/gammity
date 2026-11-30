//! Fixture tool for the T2-MI cross-check against TSDuck (`scripts/t2mi-crosscheck.sh`).
//!
//! ```text
//! t2mi_tool gen <packets> <seed> <inner.ts>
//! t2mi_tool encap <inner.ts> <outer.ts> <pid> <plp> <normal|hem> <npd 0|1> <issyi 0|1> <data-field-bytes> [aligned]
//! t2mi_tool decap <outer.ts> <out.ts> <pid> <plp>
//! t2mi_tool strip-null <in.ts> <out.ts>
//! ```
//!
//! Synthetic fixtures only: untested on real feeds.

use gammity_ts::T2miDecap;
use gammity_ts::t2mi::testing::{
    Mode, OuterOptions, PlpConfig, PlpInput, encapsulate, inner_stream,
};
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("t2mi_tool: {message}");
            ExitCode::FAILURE
        }
    }
}

fn arg(args: &[String], i: usize) -> Result<&str, String> {
    args.get(i)
        .map(String::as_str)
        .ok_or_else(|| format!("missing argument {i}"))
}

fn num<T: std::str::FromStr>(args: &[String], i: usize) -> Result<T, String> {
    arg(args, i)?
        .parse()
        .map_err(|_| format!("argument {i} is not a number"))
}

fn write(path: &str, data: &[u8]) -> Result<(), String> {
    std::fs::write(path, data).map_err(|e| e.to_string())
}

fn read(path: &str) -> Result<Vec<u8>, String> {
    std::fs::read(path).map_err(|e| e.to_string())
}

fn run(args: &[String]) -> Result<(), String> {
    match arg(args, 0)? {
        "gen" => write(arg(args, 3)?, &inner_stream(num(args, 1)?, num(args, 2)?)),
        "encap" => {
            let mode = match arg(args, 5)? {
                "normal" => Mode::Normal,
                "hem" => Mode::HighEfficiency,
                other => return Err(format!("unknown mode {other}")),
            };
            let config = PlpConfig::new(num(args, 4)?)
                .mode(mode)
                .npd(num::<u8>(args, 6)? != 0)
                .issyi(num::<u8>(args, 7)? != 0)
                .data_field_bytes(num(args, 8)?);
            let plp = PlpInput {
                config,
                inner: read(arg(args, 1)?)?,
            };
            let mut options = OuterOptions::new(num(args, 3)?);
            options.align = args.get(9).map(String::as_str) == Some("aligned");
            let outer = encapsulate(&[plp], &options);
            write(arg(args, 2)?, &outer)
        }
        "decap" => {
            let mut decap = T2miDecap::new(num(args, 3)?, num(args, 4)?);
            let mut out = Vec::new();
            decap.push(&read(arg(args, 1)?)?, &mut out);
            eprintln!("{:?}", decap.stats());
            write(arg(args, 2)?, &out)
        }
        "strip-null" => {
            let data = read(arg(args, 1)?)?;
            let kept: Vec<u8> = data
                .as_chunks::<188>()
                .0
                .iter()
                .filter(|p| !(p[1] & 0x1F == 0x1F && p[2] == 0xFF))
                .flatten()
                .copied()
                .collect();
            write(arg(args, 2)?, &kept)
        }
        other => Err(format!("unknown command {other}")),
    }
}
