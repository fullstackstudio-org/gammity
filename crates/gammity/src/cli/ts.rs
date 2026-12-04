//! `gammity ts fix|resync|retime`: repair tools for transport stream files, built on
//! [`gammity_ts::tools`]. They read the input file once, in blocks, write the output file next to
//! it and print what they changed. See docs/ts-tools.md.

use std::fs::File;
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use gammity::docs;
use gammity::term::{self, Style};
use gammity_ts::packet::TS_PACKET_SIZE;
use gammity_ts::tools::{Fixer, Layout, Resync, Retimer, first_time};

/// Bytes read per block.
const BLOCK: usize = 1 << 20;
/// How much of the file `--start` reads to find the first timestamp.
const PROBE_BYTES: usize = 32 << 20;

/// The files of a command.
#[derive(Debug, Clone)]
pub struct Files {
    /// The file to read.
    pub input: PathBuf,
    /// The file to write.
    pub output: PathBuf,
    /// Overwrite the output file when it exists.
    pub force: bool,
}

/// What `retime` shifts by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shift {
    /// Add this many 90 kHz ticks to every timestamp.
    Offset(i64),
    /// Make the first timestamp of the file this many 90 kHz ticks.
    Start(i64),
}

/// Parses a time as given on the command line into 90 kHz ticks: seconds (`10`, `-2.5`),
/// milliseconds (`500ms`) or `[-]hh:mm:ss[.fff]`.
pub fn parse_time(text: &str) -> Result<i64> {
    let t = text.trim();
    let (negative, body) = match t.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    let seconds = if body.contains(':') {
        let mut total = 0.0f64;
        for part in body.split(':') {
            let v: f64 = part.parse().with_context(|| {
                format!("`{text}` is not a time (try 10, -2.5, 500ms or 0:01:30)")
            })?;
            total = total * 60.0 + v;
        }
        total
    } else if let Some(ms) = body.strip_suffix("ms") {
        ms.trim()
            .parse::<f64>()
            .with_context(|| format!("`{text}` is not a time (try 10, -2.5, 500ms or 0:01:30)"))?
            / 1000.0
    } else {
        body.trim_end_matches('s')
            .trim()
            .parse::<f64>()
            .with_context(|| format!("`{text}` is not a time (try 10, -2.5, 500ms or 0:01:30)"))?
    };
    if !seconds.is_finite() || seconds.abs() > 26.0 * 3600.0 {
        bail!("`{text}` is out of range (the clock wraps after 26 hours)");
    }
    #[allow(clippy::cast_possible_truncation)]
    let ticks = (seconds * 90_000.0).round() as i64;
    Ok(if negative { -ticks } else { ticks })
}

fn open_output(files: &Files) -> Result<BufWriter<File>> {
    if same_file(&files.input, &files.output) {
        bail!("the output file is the input file: give another name");
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true);
    if files.force {
        options.create(true).truncate(true);
    } else {
        options.create_new(true);
    }
    let file = options.open(&files.output).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            anyhow::anyhow!(
                "{} exists already (use --force to overwrite it)",
                files.output.display()
            )
        } else {
            anyhow::anyhow!("cannot write {}: {e}", files.output.display())
        }
    })?;
    Ok(BufWriter::with_capacity(BLOCK, file))
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// What the common front end saw.
struct Front {
    layout: Layout,
    resync: Resync,
    input_bytes: u64,
}

/// Reads `input` in blocks, cuts it into whole TS packets (detecting 188, 192 or 204-byte
/// input unless `size` is given) and hands every run of packets to `each`.
fn run_pipeline(
    files: &Files,
    size: Option<usize>,
    mut each: impl FnMut(&mut [u8], &mut Vec<u8>),
) -> Result<(Front, u64)> {
    let mut input = File::open(&files.input)
        .with_context(|| format!("cannot read {}", files.input.display()))?;
    let mut out = open_output(files)?;
    let result = (|| -> Result<(Front, u64)> {
        let mut block = vec![0u8; BLOCK];
        let mut front: Option<Front> = None;
        let mut written = 0u64;
        let mut aligned = Vec::with_capacity(BLOCK + 4096);
        let mut produced = Vec::with_capacity(BLOCK + 4096);
        let mut total = 0u64;
        // The layout is decided on the first block that has packets in it; bytes before it are
        // kept until then.
        let mut head: Vec<u8> = Vec::new();
        loop {
            let n = input.read(&mut block)?;
            let data = &block[..n];
            total += n as u64;
            if front.is_none() {
                head.extend_from_slice(data);
                if n != 0 && head.len() < 64 * 1024 {
                    continue;
                }
                let layout = match size {
                    Some(s) => Layout::from_size(s),
                    None => Layout::detect(&head),
                }
                .context("this does not look like a transport stream (no run of 0x47 sync bytes at a packet size of 188, 192 or 204)")?;
                front = Some(Front {
                    layout,
                    resync: Resync::new(layout),
                    input_bytes: 0,
                });
                let f = front.as_mut().context("front end")?;
                f.resync.push(&head, &mut aligned);
                head.clear();
            } else if let Some(f) = front.as_mut() {
                f.resync.push(data, &mut aligned);
            }
            if n == 0
                && let Some(f) = front.as_mut()
            {
                f.resync.finish(&mut aligned);
            }
            each(&mut aligned, &mut produced);
            out.write_all(&produced)?;
            written += produced.len() as u64;
            aligned.clear();
            produced.clear();
            if n == 0 {
                break;
            }
        }
        let mut front = front.context("the input file is empty")?;
        front.input_bytes = total;
        out.flush()?;
        Ok((front, written))
    })();
    match result {
        Ok(r) => Ok(r),
        Err(e) => {
            drop(out);
            let _ = std::fs::remove_file(&files.output);
            Err(e)
        }
    }
}

fn layout_word(layout: Layout) -> &'static str {
    match layout {
        Layout::Ts188 => "188-byte packets",
        Layout::M2ts192 => "192-byte packets (timestamped, as in .m2ts)",
        Layout::Rs204 => "204-byte packets (with Reed-Solomon parity)",
    }
}

fn front_rows(front: &Front, files: &Files, packets_out: u64) -> Vec<(&'static str, String)> {
    let mut rows = vec![
        (
            "input",
            format!(
                "{} ({}, {})",
                files.input.display(),
                term::format_size(front.input_bytes),
                layout_word(front.layout)
            ),
        ),
        (
            "output",
            format!("{} ({} packets)", files.output.display(), packets_out),
        ),
    ];
    if front.resync.dropped_bytes > 0 {
        rows.push((
            "not packets",
            format!(
                "{} bytes skipped, sync lost {} times",
                front.resync.dropped_bytes, front.resync.sync_losses
            ),
        ));
    }
    rows
}

/// `gammity ts resync`.
pub fn resync(files: &Files, size: Option<usize>) -> Result<()> {
    let style = Style::detect();
    let (front, written) = run_pipeline(files, size, |aligned, out| {
        out.extend_from_slice(aligned);
    })?;
    let packets = written / TS_PACKET_SIZE as u64;
    let mut text = term::title(style, "gammity ts resync");
    text.push_str(&term::rows(style, &front_rows(&front, files, packets)));
    text.push('\n');
    text.push_str(&term::boxed(
        style,
        packets > 0,
        &format!("{packets} packets written"),
    ));
    text.push_str(&format!("\n{}\n", docs::line(style, docs::TS_TOOLS)));
    print!("{text}");
    if packets == 0 {
        bail!("no packets were found in the input");
    }
    Ok(())
}

/// `gammity ts fix`.
pub fn fix(files: &Files, size: Option<usize>) -> Result<()> {
    let style = Style::detect();
    let mut fixer = Fixer::new();
    let (front, written) = run_pipeline(files, size, |aligned, out| {
        for packet in aligned.as_chunks_mut::<TS_PACKET_SIZE>().0 {
            if fixer.process(packet).is_ok() {
                out.extend_from_slice(packet);
            }
        }
    })?;
    let s = fixer.stats;
    let packets = written / TS_PACKET_SIZE as u64;
    let mut rows = front_rows(&front, files, packets);
    rows.push(("read", format!("{} packets", s.packets)));
    rows.push((
        "broken",
        format!(
            "{} dropped (no sync, error flag, bad adaptation field)",
            s.broken
        ),
    ));
    rows.push(("duplicates", format!("{} dropped", s.duplicates)));
    rows.push(("counters", format!("{} rewritten", s.cc_fixed)));
    let mut text = term::title(style, "gammity ts fix");
    text.push_str(&term::rows(style, &rows));
    text.push('\n');
    let changed = s.broken + s.duplicates + s.cc_fixed;
    text.push_str(&term::boxed(
        style,
        true,
        &if changed == 0 {
            "nothing needed fixing".to_owned()
        } else {
            format!("fixed: {} changes in {} packets", changed, s.packets)
        },
    ));
    text.push_str(&format!("\n{}\n", docs::line(style, docs::TS_TOOLS)));
    print!("{text}");
    Ok(())
}

/// `gammity ts retime`.
pub fn retime(files: &Files, size: Option<usize>, shift: Shift) -> Result<()> {
    let style = Style::detect();
    let offset = match shift {
        Shift::Offset(ticks) => ticks,
        Shift::Start(start) => {
            let first = first_timestamp(&files.input, size)?;
            // 90 kHz ticks are 33 bits: stay in range for the signed arithmetic.
            start - i64::try_from(first).unwrap_or(0)
        }
    };
    let mut retimer = Retimer::new(offset);
    let (front, written) = run_pipeline(files, size, |aligned, out| {
        for packet in aligned.as_chunks_mut::<TS_PACKET_SIZE>().0 {
            retimer.process(packet);
        }
        out.extend_from_slice(aligned);
    })?;
    let packets = written / TS_PACKET_SIZE as u64;
    let mut rows = front_rows(&front, files, packets);
    #[allow(clippy::cast_precision_loss)]
    let secs = offset as f64 / 90_000.0;
    rows.push(("shift", format!("{secs:+.3} s on PCR, PTS and DTS")));
    rows.push(("shifted", format!("{} timestamps", retimer.shifted)));
    let mut text = term::title(style, "gammity ts retime");
    text.push_str(&term::rows(style, &rows));
    text.push('\n');
    text.push_str(&term::boxed(
        style,
        retimer.shifted > 0,
        &format!("{} timestamps shifted by {secs:+.3} s", retimer.shifted),
    ));
    text.push_str(&format!("\n{}\n", docs::line(style, docs::TS_TOOLS)));
    print!("{text}");
    if retimer.shifted == 0 {
        bail!("the file has no PCR, PTS or DTS to shift");
    }
    Ok(())
}

/// The first timestamp (90 kHz) in the first part of `path`.
fn first_timestamp(path: &Path, size: Option<usize>) -> Result<u64> {
    let file = File::open(path).with_context(|| format!("cannot read {}", path.display()))?;
    let mut head = Vec::new();
    file.take(PROBE_BYTES as u64).read_to_end(&mut head)?;
    let layout = match size {
        Some(s) => Layout::from_size(s),
        None => Layout::detect(&head),
    }
    .context("this does not look like a transport stream")?;
    let mut resync = Resync::new(layout);
    let mut aligned = Vec::new();
    resync.push(&head, &mut aligned);
    resync.finish(&mut aligned);
    first_time(&aligned).context("found no PCR or PTS to measure --start from; use --offset")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_parsed_in_the_forms_people_type() {
        assert_eq!(parse_time("10").unwrap(), 900_000);
        assert_eq!(parse_time("-2.5").unwrap(), -225_000);
        assert_eq!(parse_time("+1s").unwrap(), 90_000);
        assert_eq!(parse_time("500ms").unwrap(), 45_000);
        assert_eq!(parse_time("0:01:30").unwrap(), 90 * 90_000);
        assert_eq!(parse_time("-0:00:00.5").unwrap(), -45_000);
        assert!(parse_time("soon").is_err());
        assert!(parse_time("999999").is_err());
    }

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("gammity-ts-cli-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn packet(pid: u16, cc: u8) -> [u8; 188] {
        let mut p = [0xFFu8; 188];
        p[0] = 0x47;
        p[1] = (pid >> 8) as u8;
        p[2] = pid as u8;
        p[3] = 0x10 | cc;
        p[4] = cc;
        p
    }

    #[test]
    fn fix_writes_a_repaired_copy_and_refuses_to_overwrite() {
        let dir = scratch("fix");
        let input = dir.join("in.ts");
        let output = dir.join("out.ts");
        let mut data = Vec::new();
        for cc in [0u8, 1, 5, 6] {
            data.extend_from_slice(&packet(0x100, cc));
        }
        std::fs::write(&input, &data).unwrap();
        let files = Files {
            input: input.clone(),
            output: output.clone(),
            force: false,
        };
        fix(&files, None).unwrap();
        let fixed = std::fs::read(&output).unwrap();
        let ccs: Vec<u8> = fixed.chunks(188).map(|p| p[3] & 0x0F).collect();
        assert_eq!(ccs, [0, 1, 2, 3]);
        let again = fix(&files, None).unwrap_err().to_string();
        assert!(again.contains("--force"), "{again}");
        fix(
            &Files {
                force: true,
                ..files.clone()
            },
            None,
        )
        .unwrap();
        let same = fix(
            &Files {
                output: input,
                ..files
            },
            None,
        )
        .unwrap_err()
        .to_string();
        assert!(same.contains("input file"), "{same}");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn resync_turns_204_byte_packets_into_188() {
        let dir = scratch("resync");
        let input = dir.join("in.ts");
        let output = dir.join("out.ts");
        let mut data = Vec::new();
        for cc in 0..8u8 {
            data.extend_from_slice(&packet(0x100, cc));
            data.extend_from_slice(&[0u8; 16]);
        }
        std::fs::write(&input, &data).unwrap();
        resync(
            &Files {
                input,
                output: output.clone(),
                force: false,
            },
            None,
        )
        .unwrap();
        let out = std::fs::read(&output).unwrap();
        assert_eq!(out.len(), 8 * 188);
        assert!(out.chunks(188).all(|p| p[0] == 0x47));
        std::fs::remove_dir_all(dir).ok();
    }
}
