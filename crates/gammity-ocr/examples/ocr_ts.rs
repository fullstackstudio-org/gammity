//! Reads the DVB subtitles of a transport stream file and prints what OCR makes of them,
//! with the time per display set. A development tool:
//!
//! ```text
//! cargo run --release -p gammity-ocr --example ocr_ts -- <file.ts> <pid> <models dir> [page] [dump dir]
//! ```
//!
//! With a dump directory every line image is written there as a PGM file.

use std::collections::HashMap;
use std::io::Write as _;
use std::path::Path;
use std::time::Instant;

use gammity_ocr::engine::Engine;
use gammity_ocr::preprocess;
use gammity_ts::PesHeader;
use gammity_ts::TsPacket;
use gammity_ts::dvbsub::{DisplaySet, DvbSubDecoder};
use gammity_ts::packet::TS_PACKET_SIZE;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 4 {
        eprintln!("usage: ocr_ts <file.ts> <pid> <models dir> [page] [dump dir]");
        std::process::exit(2);
    }
    let data = std::fs::read(&args[1])?;
    let pid: u16 = args[2].parse()?;
    let engine = Engine::load(Path::new(&args[3]))?;
    let page: Option<u16> = args.get(4).and_then(|p| p.parse().ok());
    let dump = args.get(5).map(Path::new);

    let mut decoders: HashMap<u16, DvbSubDecoder> = HashMap::new();
    let mut pes: Vec<u8> = Vec::new();
    let mut sets: Vec<DisplaySet> = Vec::new();
    let mut flush = |pes: &mut Vec<u8>, sets: &mut Vec<DisplaySet>| {
        if let Ok(h) = PesHeader::parse(pes)
            && let Some(payload) = pes.get(h.payload_offset..)
        {
            // Find the composition pages in the first segments when no page is given.
            let pages: Vec<u16> = match page {
                Some(p) => vec![p],
                None => {
                    let mut v = Vec::new();
                    let mut i = 2;
                    while i + 6 <= payload.len() && payload[i] == 0x0F {
                        let pg = u16::from_be_bytes([payload[i + 2], payload[i + 3]]);
                        if payload[i + 1] == 0x10 && !v.contains(&pg) {
                            v.push(pg);
                        }
                        let len = usize::from(u16::from_be_bytes([payload[i + 4], payload[i + 5]]));
                        i += 6 + len;
                    }
                    v
                }
            };
            for pg in pages {
                decoders
                    .entry(pg)
                    .or_insert_with(|| DvbSubDecoder::new(pg, None))
                    .push_pes(h.pts, payload, sets);
            }
        }
        pes.clear();
    };
    for raw in data.as_chunks::<TS_PACKET_SIZE>().0 {
        let p = TsPacket::new(raw);
        if p.pid() != pid {
            continue;
        }
        let Some(payload) = p.payload() else { continue };
        if p.pusi() {
            flush(&mut pes, &mut sets);
        }
        pes.extend_from_slice(payload);
    }
    flush(&mut pes, &mut sets);

    let first = sets.first().map_or(0, |s| s.pts);
    let mut total_ms = 0.0;
    let mut n = 0;
    let mut previous = None;
    let mut lines_written = 0;
    for s in &sets {
        let t = (s.pts.wrapping_sub(first) & ((1 << 33) - 1)) as f64 / 90_000.0;
        if s.is_empty() {
            println!("{t:8.2}  (clear)");
            continue;
        }
        let hash = preprocess::set_hash(s);
        if previous == Some(hash) {
            println!("{t:8.2}  (repeat)");
            continue;
        }
        previous = Some(hash);
        let started = Instant::now();
        let lines = preprocess::lines(s);
        let refs: Vec<&preprocess::OcrLine> = lines.iter().collect();
        let texts = engine.recognize(&refs)?;
        let ms = started.elapsed().as_secs_f64() * 1000.0;
        total_ms += ms;
        n += 1;
        for (l, text) in lines.iter().zip(&texts) {
            println!(
                "{t:8.2}  {ms:6.1} ms  row {:2} {:?}  {text}",
                l.row, l.colour
            );
            if let Some(dir) = dump {
                let path = dir.join(format!("line{lines_written:04}.pgm"));
                let mut f = std::fs::File::create(path)?;
                write!(f, "P5\n{} {}\n255\n", l.image.width, l.image.height)?;
                f.write_all(&l.image.data)?;
                let clean = gammity_ocr::accents::strip_marks(&l.image);
                let path = dir.join(format!("clean{lines_written:04}.pgm"));
                let mut f = std::fs::File::create(path)?;
                write!(f, "P5\n{} {}\n255\n", clean.width, clean.height)?;
                f.write_all(&clean.data)?;
                lines_written += 1;
            }
        }
    }
    if n > 0 {
        eprintln!(
            "{} display sets, {n} recognised, {:.1} ms average",
            sets.len(),
            total_ms / f64::from(n)
        );
    }
    Ok(())
}
