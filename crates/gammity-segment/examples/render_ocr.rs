//! Renders a line of text as a DVB subtitle and reads it back with OCR, dumping the line
//! images (original and with marks stripped) as PGM files. A development tool:
//! `cargo run -p gammity-segment --example render_ocr -- <models> <out dir> <text>`.

use std::io::Write as _;
use std::path::Path;

use gammity_ocr::accents::strip_marks;
use gammity_ocr::engine::Engine;
use gammity_ocr::preprocess::{self, GreyImage};
use gammity_segment::subtitles::render::Renderer;
use gammity_ts::dvbsub::encode::display_set;
use gammity_ts::dvbsub::{DisplayDefinition, DvbSubDecoder};
use gammity_ts::subtitle::{Colour, Line, Screen, Span};

fn pgm(path: &Path, img: &GreyImage) -> std::io::Result<()> {
    let mut f = std::fs::File::create(path)?;
    write!(f, "P5\n{} {}\n255\n", img.width, img.height)?;
    f.write_all(&img.data)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 4 {
        return Err("usage: render_ocr <models> <out dir> <text>".into());
    }
    let engine = Engine::load(Path::new(&args[1]))?;
    let out = Path::new(&args[2]);
    let s = Screen {
        lines: vec![Line {
            row: 20,
            spans: vec![Span {
                text: args[3].clone(),
                colour: Colour::White,
                italic: false,
            }],
        }],
        rows: 24,
    };
    let d = DisplayDefinition::default();
    let region = Renderer::new().render(&s, d).ok_or("nothing rendered")?;
    let payload = display_set(1, 0, 10, d, &[region]);
    let mut dec = DvbSubDecoder::new(1, None);
    let mut sets = Vec::new();
    dec.push_pes(Some(0), &payload, &mut sets);
    let lines = preprocess::lines(&sets[0]);
    for (i, l) in lines.iter().enumerate() {
        pgm(&out.join(format!("orig{i}.pgm")), &l.image)?;
        pgm(&out.join(format!("clean{i}.pgm")), &strip_marks(&l.image))?;
    }
    let refs: Vec<_> = lines.iter().collect();
    for t in engine.recognize(&refs)? {
        println!("{t}");
    }
    Ok(())
}
