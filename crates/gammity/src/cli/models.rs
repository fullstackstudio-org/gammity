//! `gammity models`: the OCR model files that turn DVB picture subtitles into text subtitles.
//!
//! Without `-c` and `--dir` the config is found the way `gammity status` finds it: the `-c` of
//! the systemd unit, else `/etc/gammity/gammity.json`. The command says which directory it uses.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context as _, Result, anyhow, bail};
use gammity::docs;
use gammity::term::{self, Level, Steps, Style};
use gammity_ocr::models::{self, Fetched, ModelError, Step};

use super::{ops, service};

/// How the config file was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Found {
    /// `-c`.
    Flag,
    /// The `-c` of the systemd unit.
    Unit,
    /// The default location.
    Default,
}

impl Found {
    fn describe(self) -> &'static str {
        match self {
            Self::Flag => "given with -c",
            Self::Unit => "the config of the systemd unit",
            Self::Default => "the default location",
        }
    }
}

/// The config file to use: `-c`, else the one of the unit, else the default when it exists.
fn pick_config(
    flag: Option<&Path>,
    unit: Option<PathBuf>,
    default_exists: bool,
) -> Option<(PathBuf, Found)> {
    if let Some(path) = flag {
        return Some((path.to_owned(), Found::Flag));
    }
    if let Some(path) = unit {
        return Some((path, Found::Unit));
    }
    default_exists.then(|| (PathBuf::from(service::DEFAULT_CONFIG), Found::Default))
}

/// Where the models are and what the directory was derived from.
#[derive(Debug)]
struct Target {
    dir: PathBuf,
    /// The config file, when one was found (it may not load).
    config: Option<(PathBuf, Found)>,
    /// The loaded config, for the OCR usage.
    loaded: Option<gammity_config::Config>,
}

fn locate(config: Option<&Path>, dir: Option<&Path>) -> Result<Target> {
    let picked = pick_config(
        config,
        ops::unit_config(),
        Path::new(service::DEFAULT_CONFIG).is_file(),
    );
    let loaded = picked
        .as_ref()
        .and_then(|(p, _)| gammity_config::load_file(p).ok())
        .map(|l| l.config);
    if let Some(dir) = dir {
        return Ok(Target {
            dir: dir.to_owned(),
            config: picked,
            loaded,
        });
    }
    let Some((path, found)) = picked else {
        bail!(
            "no gammity config found (looked at the systemd unit and {}); give the config with \
             -c <PATH>, or the directory with --dir <DIR>",
            service::DEFAULT_CONFIG
        );
    };
    let config = gammity_config::load_file(&path).map_err(|e| {
        let first = e
            .issues()
            .first()
            .map_or_else(String::new, ToString::to_string);
        anyhow!("{}: the config does not load: {first}", path.display())
    })?;
    let dir = models::dir(&gammity_api::data_dir(&config.config, &path));
    Ok(Target {
        dir: std::path::absolute(&dir).unwrap_or(dir),
        config: Some((path, found)),
        loaded: Some(config.config),
    })
}

/// The command that fetches the models into the place this run looked at.
fn fetch_command(target: &Target, dir_flag: bool) -> String {
    match (&target.config, dir_flag) {
        (_, true) => format!("gammity models fetch --dir {}", target.dir.display()),
        (Some((path, Found::Flag)), false) => {
            format!("gammity models fetch -c {}", path.display())
        }
        _ => "gammity models fetch".to_owned(),
    }
}

/// The "Models" and "Config" rows below the title.
fn where_rows(style: Style, target: &Target, dir_flag: bool) -> String {
    let mut rows = vec![("Models", target.dir.display().to_string())];
    if let Some((path, found)) = &target.config {
        let how = found.describe();
        rows.push((
            "Config",
            if dir_flag {
                format!(
                    "{} ({how}; --dir decides where the models go)",
                    path.display()
                )
            } else {
                format!("{} ({how})", path.display())
            },
        ));
    }
    term::rows(style, &rows)
}

/// Whether and how the config uses OCR subtitles.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct OcrUse {
    /// `settings.subtitles.ocr`: `auto` selections also read DVB subtitles.
    pub auto: bool,
    /// Streams with a track or an insert that reads DVB subtitles (`"source": "dvb"`).
    pub streams: Vec<String>,
}

impl OcrUse {
    /// Whether any stream needs the models.
    #[must_use]
    pub fn needed(&self) -> bool {
        self.auto || !self.streams.is_empty()
    }
}

fn mentions_dvb_source(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Object(map) => {
            map.get("source").and_then(serde_json::Value::as_str) == Some("dvb")
                || map.values().any(mentions_dvb_source)
        }
        serde_json::Value::Array(items) => items.iter().any(mentions_dvb_source),
        _ => false,
    }
}

/// Which streams use OCR subtitles.
#[must_use]
pub fn ocr_use(config: &gammity_config::Config) -> OcrUse {
    let streams = config
        .streams
        .iter()
        .filter(|s| {
            serde_json::to_value(s)
                .map(|v| mentions_dvb_source(&v))
                .unwrap_or(false)
        })
        .map(|s| s.id.to_string())
        .collect();
    OcrUse {
        auto: config.settings.subtitles.ocr,
        streams,
    }
}

/// The line that says whether the models are needed.
fn usage_line(style: Style, usage: &OcrUse, models_ok: bool) -> String {
    let (level, text) = if !usage.needed() {
        (
            Level::Info,
            "No stream uses OCR subtitles; the models are not needed.".to_owned(),
        )
    } else {
        let mut why = Vec::new();
        if usage.auto {
            why.push("settings.subtitles.ocr is on".to_owned());
        }
        if !usage.streams.is_empty() {
            why.push(format!(
                "{} read DVB subtitles ({})",
                term::count(usage.streams.len(), "stream"),
                list_short(&usage.streams)
            ));
        }
        let why = why.join("; ");
        if models_ok {
            (Level::Ok, format!("OCR subtitles are in use ({why})."))
        } else {
            (
                Level::Warn,
                format!("OCR subtitles are in use ({why}) but the models are missing."),
            )
        }
    };
    term::line(style, level, &text)
}

fn list_short(ids: &[String]) -> String {
    const SHOWN: usize = 4;
    let mut text = ids
        .iter()
        .take(SHOWN)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if ids.len() > SHOWN {
        text.push_str(&format!(", and {} more", ids.len() - SHOWN));
    }
    text
}

fn title_name(model: &models::ModelFile) -> String {
    let mut chars = model.role.chars();
    chars
        .next()
        .map_or_else(String::new, |c| c.to_uppercase().chain(chars).collect())
}

/// Downloads the pinned model files, verifies their SHA-256 and stores them.
pub fn fetch(config: Option<&Path>, dir: Option<&Path>) -> Result<()> {
    let style = Style::detect();
    let target = locate(config, dir)?;
    print!("{}", term::title(style, "gammity models fetch"));
    print!("{}", where_rows(style, &target, dir.is_some()));
    println!();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("cannot build tokio runtime")?;
    let mut steps = Steps::new(std::io::stdout(), style);
    let mut current = String::new();
    let result = runtime.block_on(models::fetch_with(&target.dir, |step, done| {
        let (model, verb) = match step {
            Step::Checking(m) => (m, "Checking"),
            Step::Downloading(m) => (m, "Downloading"),
        };
        let name = format!(
            "{} model ({})",
            title_name(&model),
            term::format_size(model.size)
        );
        match done {
            None => {
                current.clone_from(&name);
                steps.start(&format!("{verb} {}", name.to_lowercase()));
            }
            Some(Fetched::Present(_)) => {
                steps.done(&format!("{name} already present, checksum ok"))
            }
            Some(Fetched::Downloaded(_)) => {
                steps.done(&format!("{name} downloaded, checksum verified"));
            }
        }
    }));
    match result {
        Ok(_) => {
            println!("\n{}", term::boxed(style, true, "The OCR models are ready"));
            let mut rows = vec![("Check", "gammity models status".to_owned())];
            match target.loaded.as_ref().map(ocr_use) {
                Some(u) if u.needed() => rows.push((
                    "Apply",
                    "outputs that start from now on read DVB subtitles".to_owned(),
                )),
                _ => rows.push((
                    "Use them",
                    "set settings.subtitles.ocr to true, or add a track with \"source\": \"dvb\""
                        .to_owned(),
                )),
            }
            print!("{}", term::rows(style, &rows));
            println!(
                "\n  {}",
                style.dim("The models are licensed CC-BY-SA 4.0 by the ocrs project (https://huggingface.co/robertknight/ocrs).")
            );
            println!("  {}", docs::line(style, docs::OCR));
            Ok(())
        }
        Err(e) => {
            steps.failed(&format!("{current}: failed"));
            eprintln!("\n  {}", docs::line(Style::detect_stderr(), docs::OCR));
            Err(anyhow!("{e}"))
        }
    }
}

/// How one model file is doing, as a report line.
fn model_line(style: Style, dir: &Path, model: &models::ModelFile) -> (bool, String) {
    let name = format!("{:<17}", model.role);
    let size = term::format_size(model.size);
    match models::read_verified(dir, model) {
        Ok(_) => (
            true,
            term::line(
                style,
                Level::Ok,
                &format!("{name} {}  {size}, checksum ok", model.file),
            ),
        ),
        Err(ModelError::Missing(_)) => (
            false,
            term::line(
                style,
                Level::Fail,
                &format!("{name} {}  missing", model.file),
            ),
        ),
        Err(ModelError::Checksum { .. }) => (
            false,
            term::line(
                style,
                Level::Fail,
                &format!(
                    "{name} {}  wrong checksum (damaged or incomplete download)",
                    model.file
                ),
            ),
        ),
        Err(e) => (
            false,
            term::line(style, Level::Fail, &format!("{name} {e}")),
        ),
    }
}

/// Reports whether the model files are present and intact. Exit code 1 when one is not.
pub fn status(config: Option<&Path>, dir: Option<&Path>) -> Result<ExitCode> {
    let style = Style::detect();
    let target = locate(config, dir)?;
    print!("{}", term::title(style, "gammity models status"));
    print!("{}", where_rows(style, &target, dir.is_some()));
    println!();
    let mut ok = true;
    for m in models::ALL {
        let (good, line) = model_line(style, &target.dir, &m);
        ok &= good;
        print!("{line}");
    }
    if let Some(config) = &target.loaded {
        println!();
        print!("{}", usage_line(style, &ocr_use(config), ok));
    }
    if ok {
        println!("\n  {}", docs::line(style, docs::OCR));
        Ok(ExitCode::SUCCESS)
    } else {
        println!();
        print!(
            "{}",
            term::rows(style, &[("Fix", fetch_command(&target, dir.is_some()))])
        );
        println!("\n  {}", docs::line(style, docs::OCR));
        Ok(ExitCode::FAILURE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_config_is_the_flag_then_the_unit_then_the_default() {
        let flag = Some(Path::new("/x/g.json"));
        let unit = Some(PathBuf::from("/u/g.json"));
        assert_eq!(
            pick_config(flag, unit.clone(), true),
            Some((PathBuf::from("/x/g.json"), Found::Flag))
        );
        assert_eq!(
            pick_config(None, unit, true),
            Some((PathBuf::from("/u/g.json"), Found::Unit))
        );
        assert_eq!(
            pick_config(None, None, true),
            Some((PathBuf::from(service::DEFAULT_CONFIG), Found::Default))
        );
        assert_eq!(pick_config(None, None, false), None);
    }

    #[test]
    fn dvb_sources_are_found_anywhere_in_a_stream() {
        let with = serde_json::json!({ "outputs": [{ "tracks": [{ "from": { "source": "dvb", "pid": 5 } }] }] });
        let without = serde_json::json!({ "outputs": [{ "tracks": [{ "from": { "source": "teletext" } }] }] });
        assert!(mentions_dvb_source(&with));
        assert!(!mentions_dvb_source(&without));
    }

    #[test]
    fn the_usage_line_says_whether_the_models_matter() {
        let style = Style::plain();
        let none = OcrUse::default();
        assert_eq!(
            usage_line(style, &none, false),
            "  [info] No stream uses OCR subtitles; the models are not needed.\n"
        );
        let used = OcrUse {
            auto: false,
            streams: vec!["news".into(), "sport".into()],
        };
        assert_eq!(
            usage_line(style, &used, false),
            "  [warn] OCR subtitles are in use (2 streams read DVB subtitles (news, sport)) but the models are missing.\n"
        );
        assert!(usage_line(style, &used, true).starts_with("  [ok] OCR subtitles are in use"));
        let many = OcrUse {
            auto: true,
            streams: (1..=6).map(|n| format!("s{n}")).collect(),
        };
        assert!(
            usage_line(style, &many, true)
                .contains("settings.subtitles.ocr is on; 6 streams read DVB subtitles (s1, s2, s3, s4, and 2 more)")
        );
    }

    #[test]
    fn model_lines_show_missing_and_damaged_files() {
        let dir = std::env::temp_dir().join(format!("gammity-models-cli-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap_or_default();
        let (ok, line) = model_line(Style::plain(), &dir, &models::DETECTION);
        assert!(!ok);
        assert!(line.starts_with("  [fail] text detection"), "{line}");
        assert!(line.contains("missing"), "{line}");
        std::fs::write(dir.join(models::DETECTION.file), b"junk").unwrap_or_default();
        let (ok, line) = model_line(Style::plain(), &dir, &models::DETECTION);
        assert!(!ok);
        assert!(line.contains("wrong checksum"), "{line}");
        std::fs::remove_dir_all(&dir).unwrap_or_default();
    }
}
