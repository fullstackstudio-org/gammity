//! The overlay plan of a transcoder (AD-62): which logo and which burn-ins each rendition gets,
//! where they sit, and on which PID the rendered plane of a rendition travels.
//!
//! The plan is a pure function of the resolved transcoder, so the command builder (filter
//! graph, inputs) and the runtime (renderer, injector) work from the same numbers. Nothing a
//! user typed is turned into a filter string here: texts, formats and font names stay in the
//! [`ItemPlan`]s the renderer reads; the builder only uses positions, offsets, opacities and
//! file paths below `<data_dir>/overlays/`.

use std::path::{Component, Path, PathBuf};

use gammity_config::model::{Burn, BurnKind, Logo, LogoWhen, Offset, Position, Video};

use crate::profile::ResolvedTranscoder;

/// First PID of the plane streams. A plane stream takes the first free PID from here on (PIDs
/// of the source service are skipped), one per rendition that burns text into its picture.
pub const PLANE_PID_BASE: u16 = 0x1F40;

/// Default text height in pixels of a 1080-line picture.
pub const DEFAULT_SIZE: u32 = 36;
/// Default opacity of the box behind a text.
pub const DEFAULT_BOX_OPACITY: f64 = 0.5;
/// Default padding of the box behind a text, in pixels.
pub const DEFAULT_BOX_PADDING: u32 = 4;

/// Why a transcoder's overlays cannot be planned.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OverlayError {
    /// A burn-in needs the output size to know where the text goes.
    #[error("rendition {rendition:?}: burn-ins need both width and height")]
    NeedsSize {
        /// The rendition.
        rendition: String,
    },
    /// A logo file that is not a plain relative path below the overlay directory.
    #[error(
        "rendition {rendition:?}: the logo file {file:?} must be a relative path below overlays/"
    )]
    BadFile {
        /// The rendition (`*` for the transcoder's own logo).
        rendition: String,
        /// The file.
        file: String,
    },
    /// A `before_resize` logo is applied once for all renditions, so a rendition cannot change it.
    #[error(
        "rendition {rendition:?}: a logo set on a rendition must be after_resize, and a before_resize logo of the transcoder is shared by all renditions"
    )]
    BeforeResizeConflict {
        /// The rendition.
        rendition: String,
    },
    /// More plane streams than free PIDs.
    #[error("no free PID for the overlay plane of rendition {rendition:?}")]
    NoFreePid {
        /// The rendition.
        rendition: String,
    },
    /// A colour that is not `#rrggbb`.
    #[error("{what}: {value:?} is not a colour like #rrggbb")]
    BadColor {
        /// Which setting.
        what: &'static str,
        /// The value.
        value: String,
    },
}

/// A resolved logo.
#[derive(Debug, Clone, PartialEq)]
pub struct LogoPlan {
    /// Absolute path of the PNG.
    pub path: PathBuf,
    /// Where it sits.
    pub position: Position,
    /// Distance from the edge.
    pub offset: Offset,
    /// Opacity, 0 to 1.
    pub opacity: f64,
}

/// What an item of the plane shows.
#[derive(Debug, Clone, PartialEq)]
pub enum ItemKind {
    /// A text; the API can replace it while the worker runs.
    Text(String),
    /// The wall clock.
    Clock {
        /// `strftime` format.
        format: String,
        /// `utc`, `local` or an IANA name.
        timezone: String,
    },
    /// Subtitles of the source.
    Subtitles {
        /// `auto` or a language code.
        track: String,
    },
}

/// The box behind an item.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoxPlan {
    /// Colour.
    pub color: [u8; 3],
    /// Alpha, 0 to 255.
    pub alpha: u8,
    /// Space between the text and the edge of the box.
    pub padding: u32,
}

/// One text, clock or subtitle item of a plane.
#[derive(Debug, Clone, PartialEq)]
pub struct ItemPlan {
    /// The name the API knows it by.
    pub name: Option<String>,
    /// What it shows.
    pub kind: ItemKind,
    /// Font file below `<data_dir>/fonts/`; the bundled font when `None`.
    pub font: Option<PathBuf>,
    /// Text height in pixels of this rendition.
    pub size_px: u32,
    /// Text colour.
    pub color: [u8; 3],
    /// Where it sits.
    pub position: Position,
    /// Distance from the edge.
    pub offset: Offset,
    /// A box behind it.
    pub box_: Option<BoxPlan>,
}

/// The plane of a rendition: its size, its PID and its items.
#[derive(Debug, Clone, PartialEq)]
pub struct PlanePlan {
    /// PID of the DVB subtitle stream that carries the plane into ffmpeg.
    pub pid: u16,
    /// Width of the rendition's picture.
    pub width: u32,
    /// Height of the rendition's picture.
    pub height: u32,
    /// The items, drawn in this order.
    pub items: Vec<ItemPlan>,
}

/// What one rendition gets.
#[derive(Debug, Clone, PartialEq)]
pub struct RenditionOverlay {
    /// Rendition id.
    pub id: String,
    /// Position among the encoded renditions: the label `[v<ordinal>]` of its graph output.
    pub ordinal: usize,
    /// Logo applied after scaling.
    pub logo: Option<LogoPlan>,
    /// Burn-ins.
    pub plane: Option<PlanePlan>,
}

/// All overlays of a transcoder.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct OverlayPlan {
    /// Logo applied once on the decoded picture, for every rendition.
    pub shared_logo: Option<LogoPlan>,
    /// The renditions that have an overlay, in config order.
    pub renditions: Vec<RenditionOverlay>,
}

impl OverlayPlan {
    /// Nothing to overlay.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.shared_logo.is_none() && self.renditions.is_empty()
    }

    /// The size of the canvas every plane stream is drawn on: the largest plane. A plane of a
    /// smaller rendition uses the top-left part of it (the overlay filter crops the rest), so
    /// ffmpeg never has to scale a plane.
    #[must_use]
    pub fn canvas(&self) -> Option<(u32, u32)> {
        self.planes()
            .map(|(_, p)| (p.width, p.height))
            .reduce(|a, b| (a.0.max(b.0), a.1.max(b.1)))
    }

    /// The planes, with the rendition they belong to.
    pub fn planes(&self) -> impl Iterator<Item = (&str, &PlanePlan)> {
        self.renditions
            .iter()
            .filter_map(|r| r.plane.as_ref().map(|p| (r.id.as_str(), p)))
    }
}

/// `#rrggbb` to bytes.
pub(crate) fn parse_rgb(what: &'static str, text: &str) -> Result<[u8; 3], OverlayError> {
    let bad = || OverlayError::BadColor {
        what,
        value: text.to_owned(),
    };
    let hex = text.strip_prefix('#').ok_or_else(bad)?;
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(bad());
    }
    let v = u32::from_str_radix(hex, 16).map_err(|_| bad())?;
    Ok([(v >> 16) as u8, (v >> 8) as u8, v as u8])
}

/// A file below `dir`, if `file` is a plain relative path (no `..`, no root, no prefix).
pub(crate) fn below(dir: &Path, file: &str) -> Option<PathBuf> {
    let path = Path::new(file);
    if file.is_empty() || !path.components().all(|c| matches!(c, Component::Normal(_))) {
        return None;
    }
    Some(dir.join(path))
}

fn logo_plan(rendition: &str, dir: &Path, logo: &Logo) -> Result<LogoPlan, OverlayError> {
    let path = below(dir, &logo.file).ok_or_else(|| OverlayError::BadFile {
        rendition: rendition.to_owned(),
        file: logo.file.clone(),
    })?;
    Ok(LogoPlan {
        path,
        position: logo.position.unwrap_or(Position::TopRight),
        offset: logo.offset.unwrap_or_default(),
        opacity: logo.opacity.unwrap_or(1.0).clamp(0.0, 1.0),
    })
}

fn item_plan(b: &Burn, height: u32) -> Result<ItemPlan, OverlayError> {
    let kind = match b.kind {
        BurnKind::Text => ItemKind::Text(b.text.clone().unwrap_or_default()),
        BurnKind::Time => ItemKind::Clock {
            format: b.format.clone().unwrap_or_else(|| "%H:%M:%S".to_owned()),
            timezone: b.timezone.clone().unwrap_or_else(|| "local".to_owned()),
        },
        BurnKind::Subtitles => ItemKind::Subtitles {
            track: b.track.clone().unwrap_or_else(|| "auto".to_owned()),
        },
    };
    let size = b.size.unwrap_or(DEFAULT_SIZE);
    let size_px = (u64::from(size) * u64::from(height) + 540) / 1080;
    let size_px = u32::try_from(size_px).unwrap_or(u32::MAX).clamp(8, 800);
    let box_ = match &b.box_ {
        None => None,
        Some(bx) => Some(BoxPlan {
            color: parse_rgb("burn box colour", bx.color.as_deref().unwrap_or("#000000"))?,
            alpha: (bx.opacity.unwrap_or(DEFAULT_BOX_OPACITY).clamp(0.0, 1.0) * 255.0).round()
                as u8,
            padding: bx.padding.unwrap_or(DEFAULT_BOX_PADDING),
        }),
    };
    Ok(ItemPlan {
        name: b.name.clone(),
        kind,
        font: b.font.as_deref().and_then(|f| below(Path::new(""), f)),
        size_px,
        color: parse_rgb("burn colour", b.color.as_deref().unwrap_or("#ffffff"))?,
        position: b.position.unwrap_or(Position::Bottom),
        offset: b.offset.unwrap_or_default(),
        box_,
    })
}

/// The text burn-ins `t` defines, by name, with their configured text (what the API can change
/// at run time).
#[must_use]
pub fn text_defaults(t: &ResolvedTranscoder) -> std::collections::BTreeMap<String, String> {
    let mut out = std::collections::BTreeMap::new();
    let renditions = t.renditions.iter().filter_map(|r| match &r.video {
        Video::Encode(v) => Some(v.burn.as_slice()),
        Video::Copy(_) => None,
    });
    for burns in std::iter::once(t.burn.as_slice()).chain(renditions) {
        for b in burns {
            if let (BurnKind::Text, Some(name), Some(text)) = (b.kind, &b.name, &b.text) {
                out.entry(name.clone()).or_insert_with(|| text.clone());
            }
        }
    }
    out
}

/// Plans the overlays of `t`. `logo_dir` is `<data_dir>/overlays`; `used` are the PIDs of the
/// source service (plane PIDs avoid them).
///
/// # Errors
/// [`OverlayError`] for combinations that cannot be built.
pub fn plan(
    t: &ResolvedTranscoder,
    logo_dir: &Path,
    used: &[u16],
) -> Result<OverlayPlan, OverlayError> {
    let mut plan = OverlayPlan::default();
    let shared_before = t
        .logo
        .as_ref()
        .is_some_and(|l| l.when == Some(LogoWhen::BeforeResize));
    if shared_before && let Some(logo) = &t.logo {
        plan.shared_logo = Some(logo_plan("*", logo_dir, logo)?);
    }
    let mut taken: Vec<u16> = used.to_vec();
    let mut next = PLANE_PID_BASE;
    let mut ordinal = 0_usize;
    for r in &t.renditions {
        // The transcoder's logo and burn-ins are defaults for encoded renditions; a copied
        // video has no picture to draw on.
        let Video::Encode(v) = &r.video else {
            continue;
        };
        let this = ordinal;
        ordinal += 1;
        // A rendition's own logo replaces the transcoder's; a shared before_resize logo cannot
        // be replaced.
        let own = v.logo.as_ref();
        if let Some(l) = own
            && l.when == Some(LogoWhen::BeforeResize)
        {
            return Err(OverlayError::BeforeResizeConflict {
                rendition: r.id.clone(),
            });
        }
        if own.is_some() && shared_before {
            return Err(OverlayError::BeforeResizeConflict {
                rendition: r.id.clone(),
            });
        }
        let logo = match (own, &t.logo, shared_before) {
            (Some(l), _, _) => Some(logo_plan(&r.id, logo_dir, l)?),
            (None, Some(l), false) => Some(logo_plan(&r.id, logo_dir, l)?),
            _ => None,
        };
        let burns: &[Burn] = if v.burn.is_empty() { &t.burn } else { &v.burn };
        let plane = if burns.is_empty() {
            None
        } else {
            let (Some(w), Some(h)) = (v.width, v.height) else {
                return Err(OverlayError::NeedsSize {
                    rendition: r.id.clone(),
                });
            };
            let pid = (next..=0x1FF0)
                .find(|p| !taken.contains(p))
                .ok_or_else(|| OverlayError::NoFreePid {
                    rendition: r.id.clone(),
                })?;
            taken.push(pid);
            next = pid + 1;
            let items = burns
                .iter()
                .map(|b| item_plan(b, h))
                .collect::<Result<Vec<_>, _>>()?;
            Some(PlanePlan {
                pid,
                width: w,
                height: h,
                items,
            })
        };
        if logo.is_some() || plane.is_some() {
            plan.renditions.push(RenditionOverlay {
                id: r.id.clone(),
                ordinal: this,
                logo,
                plane,
            });
        }
    }
    Ok(plan)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_parse() {
        assert_eq!(parse_rgb("c", "#ff8000").unwrap(), [255, 128, 0]);
        assert!(parse_rgb("c", "ff8000").is_err());
        assert!(parse_rgb("c", "#ff80").is_err());
        assert!(parse_rgb("c", "#gg8000").is_err());
    }

    #[test]
    fn files_stay_below_the_directory() {
        let dir = Path::new("/data/overlays");
        assert_eq!(
            below(dir, "a/b.png"),
            Some(PathBuf::from("/data/overlays/a/b.png"))
        );
        assert_eq!(below(dir, "../x.png"), None);
        assert_eq!(below(dir, "/etc/passwd"), None);
        assert_eq!(below(dir, "a/../../x.png"), None);
        assert_eq!(below(dir, ""), None);
    }
}
