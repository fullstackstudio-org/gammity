//! The recognizer: the ocrs engine on the rten runtime, fed with the line images of
//! [`crate::preprocess`].
//!
//! Subtitle lines are found from the bitmap layout already, so the detection model is
//! normally not needed: every line image goes to the recognition model as one text line.
//! The recognised characters then get their diacritics back ([`crate::accents`]).

use std::path::Path;

use ocrs::{ImageSource, OcrEngine, OcrEngineParams, TextItem};
use rten_imageproc::{RectF, RotatedRect};

use crate::accents::{CharBox, restore, strip_marks};
use crate::models::{self, ModelError};
use crate::preprocess::{GreyImage, OcrLine};

/// The recognition alphabet of the ocrs models (the "E" of the upstream string is the
/// euro sign).
const ALPHABET: &str = " 0123456789!\"#$%&'()*+,-./:;<=>?@[\\]^_`{|}~€ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

/// Vertical gap between line images stacked into one picture.
const GAP: usize = 16;

/// A loaded OCR engine.
pub struct Engine {
    ocr: OcrEngine,
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine").finish_non_exhaustive()
    }
}

fn load(dir: &Path, file: &models::ModelFile) -> Result<rten::Model, ModelError> {
    let data = models::read_verified(dir, file)?;
    rten::Model::load(data).map_err(|e| ModelError::Load {
        path: dir.join(file.file),
        reason: e.to_string(),
    })
}

impl Engine {
    /// Loads and verifies the models in `dir`.
    ///
    /// # Errors
    ///
    /// A missing, damaged or unloadable model file.
    pub fn load(dir: &Path) -> Result<Self, ModelError> {
        let recognition = load(dir, &models::RECOGNITION)?;
        let detection = load(dir, &models::DETECTION)?;
        let ocr = OcrEngine::new(OcrEngineParams {
            detection_model: Some(detection),
            recognition_model: Some(recognition),
            alphabet: Some(ALPHABET.to_owned()),
            ..OcrEngineParams::default()
        })
        .map_err(|e| ModelError::Load {
            path: dir.to_owned(),
            reason: e.to_string(),
        })?;
        Ok(Self { ocr })
    }

    /// Recognises every line (one string per line, empty when nothing was read).
    ///
    /// # Errors
    ///
    /// The engine failed (a text message).
    pub fn recognize(&self, lines: &[&OcrLine]) -> Result<Vec<String>, String> {
        if lines.is_empty() {
            return Ok(Vec::new());
        }
        // Stack the line images into one picture: one engine call reads them all.
        let width = lines.iter().map(|l| l.image.width).max().unwrap_or(1);
        let height: usize = lines.iter().map(|l| l.image.height + GAP).sum();
        let mut canvas = GreyImage::white(width, height);
        let mut offsets = Vec::with_capacity(lines.len());
        let mut y = 0;
        for l in lines {
            let clean = strip_marks(&l.image);
            for row in 0..l.image.height {
                let src = &clean.data[row * l.image.width..(row + 1) * l.image.width];
                let dst = (y + row) * width;
                canvas.data[dst..dst + l.image.width].copy_from_slice(src);
            }
            offsets.push(y);
            y += l.image.height + GAP;
        }
        let source = ImageSource::from_bytes(&canvas.data, (width as u32, height as u32))
            .map_err(|e| e.to_string())?;
        let input = self.ocr.prepare_input(source).map_err(|e| e.to_string())?;
        let rects: Vec<Vec<RotatedRect>> = lines
            .iter()
            .zip(&offsets)
            .map(|(l, &oy)| {
                vec![RotatedRect::from_rect(RectF::from_tlhw(
                    oy as f32,
                    0.0,
                    l.image.height as f32,
                    l.image.width as f32,
                ))]
            })
            .collect();
        let found = self
            .ocr
            .recognize_text(&input, &rects)
            .map_err(|e| e.to_string())?;
        Ok(lines
            .iter()
            .zip(found)
            .map(|(l, text)| {
                let Some(text) = text else {
                    return String::new();
                };
                let boxes: Vec<CharBox> = text
                    .chars()
                    .iter()
                    .map(|c| CharBox {
                        c: c.char,
                        x0: c.rect.left(),
                        x1: c.rect.right(),
                    })
                    .collect();
                tidy(&restore(&l.image, &boxes))
            })
            .collect())
    }
}

/// Collapses runs of spaces and trims.
fn tidy(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for word in s.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alphabet_matches_upstream_length() {
        assert_eq!(ALPHABET.chars().count(), 96);
        assert_eq!(tidy("  a   b "), "a b");
    }
}
