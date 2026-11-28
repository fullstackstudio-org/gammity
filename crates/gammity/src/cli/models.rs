//! `gammity models`: the OCR model files for DVB subtitles.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use gammity_ocr::models::{self, Fetched};

/// Where the models go: `--dir`, else `<data_dir>/models` of the config file.
fn target_dir(config: Option<&Path>, dir: Option<&Path>) -> Result<PathBuf> {
    if let Some(dir) = dir {
        return Ok(dir.to_owned());
    }
    let path = config.context("give --config <PATH> or --dir <DIR>")?;
    let loaded =
        gammity_config::load_file(path).map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
    Ok(models::dir(&gammity_api::data_dir(&loaded.config, path)))
}

/// Downloads the pinned model files, verifies their SHA-256 and stores them.
pub fn fetch(config: Option<&Path>, dir: Option<&Path>) -> Result<()> {
    let dir = target_dir(config, dir)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("cannot build tokio runtime")?;
    for m in models::ALL {
        println!("{} model: {} ({} bytes)", m.role, m.url, m.size);
    }
    let done = runtime
        .block_on(models::fetch(&dir))
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    for f in done {
        match f {
            Fetched::Downloaded(p) => println!("stored {} (checksum verified)", p.display()),
            Fetched::Present(p) => println!("{} is already present", p.display()),
        }
    }
    println!(
        "The models are licensed CC-BY-SA 4.0 by the ocrs project \
         (https://huggingface.co/robertknight/ocrs)."
    );
    Ok(())
}

/// Reports whether the model files are present and intact.
pub fn status(config: Option<&Path>, dir: Option<&Path>) -> Result<()> {
    let dir = target_dir(config, dir)?;
    let mut ok = true;
    for m in models::ALL {
        match models::read_verified(&dir, &m) {
            Ok(_) => println!("ok       {}", dir.join(m.file).display()),
            Err(e) => {
                ok = false;
                println!("missing  {e}");
            }
        }
    }
    if ok {
        Ok(())
    } else {
        anyhow::bail!("the OCR models are not complete: run gammity models fetch")
    }
}
