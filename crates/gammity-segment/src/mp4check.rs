//! A small, independent ISO BMFF parser for tests: checks box sizes, the boxes CMAF needs
//! and the consistency of `trun` with `mdat`, and returns what the tests compare (timescale,
//! decode times, sample durations).

#![allow(clippy::missing_panics_doc)]

/// A parsed box.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mp4Box {
    /// Four-character type.
    pub kind: String,
    /// Offset of the box in the parsed buffer.
    pub offset: usize,
    /// Total size (header included).
    pub size: usize,
    /// The payload (after the 8-byte header).
    pub payload: Vec<u8>,
    /// Child boxes, for container types.
    pub children: Vec<Mp4Box>,
}

const CONTAINERS: [&str; 10] = [
    "moov", "trak", "mdia", "minf", "stbl", "mvex", "moof", "traf", "dinf", "edts",
];

fn be32(b: &[u8], at: usize) -> Result<u32, String> {
    b.get(at..at + 4)
        .map(|s| u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
        .ok_or_else(|| format!("truncated at {at}"))
}

fn be64(b: &[u8], at: usize) -> Result<u64, String> {
    Ok((u64::from(be32(b, at)?) << 32) | u64::from(be32(b, at + 4)?))
}

/// Parses a sequence of boxes that must fill `data` exactly.
pub fn parse_boxes(data: &[u8], base: usize) -> Result<Vec<Mp4Box>, String> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < data.len() {
        let mut size = be32(data, at)? as usize;
        let mut header = 8;
        if size == 1 {
            // A 64-bit `largesize` follows the type.
            size = usize::try_from(be64(data, at + 8)?).map_err(|_| "box too large")?;
            header = 16;
        }
        let kind = data
            .get(at + 4..at + 8)
            .map(|k| String::from_utf8_lossy(k).into_owned())
            .ok_or("truncated box header")?;
        if size < header || at + size > data.len() {
            return Err(format!("box {kind} at {} has bad size {size}", base + at));
        }
        let payload = data[at + header..at + size].to_vec();
        let children = if CONTAINERS.contains(&kind.as_str()) {
            parse_boxes(&payload, base + at + header)?
        } else {
            Vec::new()
        };
        out.push(Mp4Box {
            kind,
            offset: base + at,
            size,
            payload,
            children,
        });
        at += size;
    }
    Ok(out)
}

fn find<'a>(boxes: &'a [Mp4Box], path: &str) -> Result<&'a Mp4Box, String> {
    let mut level = boxes;
    let mut found = None;
    for part in path.split('/') {
        let b = level
            .iter()
            .find(|b| b.kind == part)
            .ok_or_else(|| format!("missing box {path} ({part})"))?;
        level = &b.children;
        found = Some(b);
    }
    found.ok_or_else(|| "empty path".into())
}

/// What an init segment declares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitInfo {
    /// `mdhd` timescale.
    pub timescale: u32,
    /// `hdlr` handler type (`vide` / `soun`).
    pub handler: String,
    /// The sample entry type (`avc1`, `hvc1`, `mp4a`, `ac-3`, `ec-3`, `Opus`).
    pub sample_entry: String,
    /// `tkhd` track id.
    pub track_id: u32,
}

/// Checks an init segment: `ftyp`, `moov` with `mvhd`, one `trak` (`tkhd`, `mdhd`, `hdlr`,
/// `stsd` with one entry) and `mvex`/`trex` for the same track.
pub fn check_init(data: &[u8]) -> Result<InitInfo, String> {
    let boxes = parse_boxes(data, 0)?;
    if boxes.first().map(|b| b.kind.as_str()) != Some("ftyp") {
        return Err("init segment must start with ftyp".into());
    }
    find(&boxes, "moov/mvhd")?;
    let tkhd = find(&boxes, "moov/trak/tkhd")?;
    let track_id = be32(&tkhd.payload, 12)?;
    let mdhd = find(&boxes, "moov/trak/mdia/mdhd")?;
    let timescale = be32(&mdhd.payload, 12)?;
    let hdlr = find(&boxes, "moov/trak/mdia/hdlr")?;
    let handler =
        String::from_utf8_lossy(hdlr.payload.get(8..12).ok_or("short hdlr")?).into_owned();
    find(&boxes, "moov/trak/mdia/minf/dinf/dref")?;
    let stsd = find(&boxes, "moov/trak/mdia/minf/stbl/stsd")?;
    if be32(&stsd.payload, 4)? != 1 {
        return Err("stsd must have one entry".into());
    }
    let entries = parse_boxes(stsd.payload.get(8..).ok_or("short stsd")?, 0)?;
    let entry = entries.first().ok_or("no sample entry")?;
    for b in ["stts", "stsc", "stsz", "stco"] {
        find(&boxes, &format!("moov/trak/mdia/minf/stbl/{b}"))?;
    }
    let trex = find(&boxes, "moov/mvex/trex")?;
    if be32(&trex.payload, 4)? != track_id {
        return Err("trex is for another track".into());
    }
    if timescale == 0 {
        return Err("timescale 0".into());
    }
    Ok(InitInfo {
        timescale,
        handler,
        sample_entry: entry.kind.clone(),
        track_id,
    })
}

/// What a media segment holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FragmentInfo {
    /// `mfhd` sequence number.
    pub sequence: u32,
    /// `tfdt` base media decode time.
    pub base_time: u64,
    /// Sample durations.
    pub durations: Vec<u32>,
    /// Sample sizes.
    pub sizes: Vec<u32>,
    /// Sample flags.
    pub flags: Vec<u32>,
    /// Composition offsets (0 when absent).
    pub cts: Vec<i32>,
}

impl FragmentInfo {
    /// Sum of the durations.
    pub fn duration(&self) -> u64 {
        self.durations.iter().map(|d| u64::from(*d)).sum()
    }
}

/// Checks a media segment: optional `styp`, `moof` (`mfhd`, `traf` with `tfhd`, `tfdt`,
/// `trun`) and `mdat`; the `trun` data offset must point at the `mdat` payload and the
/// sample sizes must add up to it.
pub fn check_fragment(data: &[u8]) -> Result<FragmentInfo, String> {
    let boxes = parse_boxes(data, 0)?;
    let moof = boxes.iter().find(|b| b.kind == "moof").ok_or("no moof")?;
    let mdat = boxes.iter().find(|b| b.kind == "mdat").ok_or("no mdat")?;
    if mdat.offset < moof.offset {
        return Err("mdat before moof".into());
    }
    let mfhd = find(&moof.children, "mfhd")?;
    let sequence = be32(&mfhd.payload, 4)?;
    let tfhd = find(&moof.children, "traf/tfhd")?;
    let tfhd_flags = be32(&tfhd.payload, 0)? & 0x00FF_FFFF;
    if tfhd_flags & 0x02_0000 == 0 {
        return Err("tfhd without default-base-is-moof".into());
    }
    let tfdt = find(&moof.children, "traf/tfdt")?;
    let base_time = if tfdt.payload.first() == Some(&1) {
        be64(&tfdt.payload, 4)?
    } else {
        u64::from(be32(&tfdt.payload, 4)?)
    };
    let trun = find(&moof.children, "traf/trun")?;
    let p = &trun.payload;
    let flags = be32(p, 0)? & 0x00FF_FFFF;
    let count = be32(p, 4)? as usize;
    let mut at = 8;
    let data_offset = if flags & 1 != 0 {
        at += 4;
        Some(be32(p, 8)? as i32)
    } else {
        None
    };
    if flags & 4 != 0 {
        at += 4;
    }
    let mut info = FragmentInfo {
        sequence,
        base_time,
        durations: Vec::with_capacity(count),
        sizes: Vec::with_capacity(count),
        flags: Vec::with_capacity(count),
        cts: Vec::with_capacity(count),
    };
    for _ in 0..count {
        let mut field = |bit: u32| -> Result<Option<u32>, String> {
            if flags & bit != 0 {
                let v = be32(p, at)?;
                at += 4;
                Ok(Some(v))
            } else {
                Ok(None)
            }
        };
        info.durations
            .push(field(0x100)?.ok_or("no sample durations")?);
        info.sizes.push(field(0x200)?.ok_or("no sample sizes")?);
        info.flags.push(field(0x400)?.unwrap_or(0));
        // Version 1 offsets are signed; version 0 ones are small enough to fit.
        info.cts.push(field(0x800)?.unwrap_or(0) as i32);
    }
    if at != p.len() {
        return Err(format!("trun has {} trailing bytes", p.len() - at));
    }
    let offset = data_offset.ok_or("trun without data offset")?;
    let expected = (mdat.offset + 8 - moof.offset) as i32;
    if offset != expected {
        return Err(format!(
            "trun data offset {offset}, mdat payload at {expected}"
        ));
    }
    let total: u64 = info.sizes.iter().map(|s| u64::from(*s)).sum();
    if total != (mdat.size - 8) as u64 {
        return Err(format!(
            "sample sizes {total} != mdat payload {}",
            mdat.size - 8
        ));
    }
    if count == 0 {
        return Err("empty fragment".into());
    }
    Ok(info)
}

/// Checks a media segment made of CMAF chunks (LL-HLS): an optional `styp` first, then one
/// or more `moof` + `mdat` pairs, each a valid fragment ([`check_fragment`]), with `mfhd`
/// sequence numbers that increase and decode times that follow on (`tfdt` of a chunk is the
/// `tfdt` plus the duration of the one before). A plain one-fragment segment passes as one
/// chunk. Returns the chunks in order.
pub fn check_chunked(data: &[u8]) -> Result<Vec<FragmentInfo>, String> {
    let boxes = parse_boxes(data, 0)?;
    let mut rest = boxes.as_slice();
    if rest.first().is_some_and(|b| b.kind == "styp") {
        rest = &rest[1..];
    }
    if rest.is_empty() {
        return Err("no chunk".into());
    }
    let mut out: Vec<FragmentInfo> = Vec::new();
    for pair in rest.chunks(2) {
        let [moof, mdat] = pair else {
            return Err("a moof without mdat".into());
        };
        if moof.kind != "moof" || mdat.kind != "mdat" {
            return Err(format!(
                "expected moof + mdat, found {} + {}",
                moof.kind, mdat.kind
            ));
        }
        let info = check_fragment(&data[moof.offset..mdat.offset + mdat.size])?;
        if let Some(prev) = out.last() {
            if info.sequence <= prev.sequence {
                return Err(format!(
                    "mfhd sequence {} after {}",
                    info.sequence, prev.sequence
                ));
            }
            if info.base_time != prev.base_time + prev.duration() {
                return Err(format!(
                    "chunk at {} does not follow on from {} + {}",
                    info.base_time,
                    prev.base_time,
                    prev.duration()
                ));
            }
        }
        out.push(info);
    }
    Ok(out)
}

/// Checks that a length-prefixed video sample is a sequence of complete NAL units.
pub fn check_length_prefixed(sample: &[u8]) -> Result<usize, String> {
    let mut at = 0;
    let mut nals = 0;
    while at < sample.len() {
        let len = be32(sample, at)? as usize;
        if len == 0 || at + 4 + len > sample.len() {
            return Err(format!("bad NAL length {len} at {at}"));
        }
        at += 4 + len;
        nals += 1;
    }
    Ok(nals)
}

/// The common encryption an init segment declares (AD-67).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitProtectionInfo {
    /// The sample entry type (`encv` / `enca`).
    pub sample_entry: String,
    /// `frma`: the original sample entry type.
    pub original_format: String,
    /// `schm` scheme type (`cenc` / `cbcs`).
    pub scheme: String,
    /// `tenc` default key id.
    pub kid: [u8; 16],
    /// `tenc` default per-sample IV size.
    pub iv_size: u8,
    /// `tenc` default pattern (crypt, skip); (0, 0) for a version 0 `tenc`.
    pub pattern: (u8, u8),
    /// `tenc` default constant IV (when the IV size is 0).
    pub constant_iv: Option<[u8; 16]>,
    /// System ids of the `pssh` boxes in the `moov`.
    pub pssh_systems: Vec<[u8; 16]>,
}

fn arr16(b: &[u8], at: usize) -> Result<[u8; 16], String> {
    b.get(at..at + 16)
        .and_then(|s| s.try_into().ok())
        .ok_or_else(|| format!("truncated at {at}"))
}

/// What a `tenc` payload declares: protected, pattern, IV size, key id, constant IV.
type Tenc = (u8, (u8, u8), u8, [u8; 16], Option<[u8; 16]>);

fn parse_tenc(p: &[u8]) -> Result<Tenc, String> {
    let version = *p.first().ok_or("short tenc")?;
    let pattern_byte = *p.get(5).ok_or("short tenc")?;
    let pattern = if version >= 1 {
        (pattern_byte >> 4, pattern_byte & 0x0F)
    } else {
        (0, 0)
    };
    let protected = *p.get(6).ok_or("short tenc")?;
    let iv_size = *p.get(7).ok_or("short tenc")?;
    let kid = arr16(p, 8)?;
    let constant_iv = if protected == 1 && iv_size == 0 {
        let n = *p.get(24).ok_or("tenc without constant IV")?;
        if n != 16 {
            return Err(format!("constant IV of {n} bytes"));
        }
        Some(arr16(p, 25)?)
    } else {
        None
    };
    if iv_size != 0 && iv_size != 8 && iv_size != 16 {
        return Err(format!("per-sample IV size {iv_size}"));
    }
    Ok((protected, pattern, iv_size, kid, constant_iv))
}

/// Checks the protection of an init segment: the sample entry is `encv`/`enca` with a
/// `sinf` holding `frma`, `schm` (`cenc` or `cbcs`, version 1.0) and `schi`/`tenc`. `None`
/// for a clear init segment.
pub fn check_init_protection(data: &[u8]) -> Result<Option<InitProtectionInfo>, String> {
    let boxes = parse_boxes(data, 0)?;
    let stsd = find(&boxes, "moov/trak/mdia/minf/stbl/stsd")?;
    let entries = parse_boxes(stsd.payload.get(8..).ok_or("short stsd")?, 0)?;
    let entry = entries.first().ok_or("no sample entry")?;
    let header = match entry.kind.as_str() {
        "encv" => 78,
        "enca" => 28,
        _ => return Ok(None),
    };
    let children = parse_boxes(entry.payload.get(header..).ok_or("short sample entry")?, 0)?;
    let sinf = children
        .iter()
        .find(|b| b.kind == "sinf")
        .ok_or("encrypted sample entry without sinf")?;
    let parts = parse_boxes(&sinf.payload, 0)?;
    let get = |kind: &str| {
        parts
            .iter()
            .find(|b| b.kind == kind)
            .ok_or_else(|| format!("sinf without {kind}"))
    };
    let frma = get("frma")?;
    let original_format =
        String::from_utf8_lossy(frma.payload.get(..4).ok_or("short frma")?).into_owned();
    let schm = get("schm")?;
    let scheme = String::from_utf8_lossy(schm.payload.get(4..8).ok_or("short schm")?).into_owned();
    if scheme != "cenc" && scheme != "cbcs" {
        return Err(format!("scheme {scheme}"));
    }
    if be32(&schm.payload, 8)? != 0x0001_0000 {
        return Err("schm version is not 1.0".into());
    }
    let schi = parse_boxes(&get("schi")?.payload, 0)?;
    let tenc = schi
        .iter()
        .find(|b| b.kind == "tenc")
        .ok_or("schi without tenc")?;
    let (protected, pattern, iv_size, kid, constant_iv) = parse_tenc(&tenc.payload)?;
    if protected != 1 {
        return Err("tenc: not protected".into());
    }
    if scheme == "cbcs" && (iv_size != 0 || constant_iv.is_none()) {
        return Err("cbcs without a constant IV".into());
    }
    if scheme == "cenc" && iv_size == 0 {
        return Err("cenc without per-sample IVs".into());
    }
    let moov = find(&boxes, "moov")?;
    let pssh_systems = moov
        .children
        .iter()
        .filter(|b| b.kind == "pssh")
        .map(|b| arr16(&b.payload, 4))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Some(InitProtectionInfo {
        sample_entry: entry.kind.clone(),
        original_format,
        scheme,
        kid,
        iv_size,
        pattern,
        constant_iv,
        pssh_systems,
    }))
}

/// One sample's `senc` entry: its IV and its subsamples (clear, protected).
pub type SencEntry = (Vec<u8>, Vec<(u16, u32)>);

/// The sample encryption of one CMAF chunk (`moof` + `mdat`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkProtection {
    /// Per sample: its `senc` entry.
    pub samples: Vec<SencEntry>,
    /// The samples, as they are in the `mdat` (still encrypted).
    pub data: Vec<Vec<u8>>,
    /// The key id of the `seig` sample group, if the chunk has one.
    pub seig_kid: Option<[u8; 16]>,
    /// System ids of the `pssh` boxes in the `moof`.
    pub pssh_systems: Vec<[u8; 16]>,
}

fn u16_at(b: &[u8], at: usize) -> Result<u16, String> {
    b.get(at..at + 2)
        .map(|s| u16::from_be_bytes([s[0], s[1]]))
        .ok_or_else(|| format!("truncated at {at}"))
}

fn child<'a>(parent: &'a Mp4Box, kind: &str) -> Result<&'a Mp4Box, String> {
    parent
        .children
        .iter()
        .find(|b| b.kind == kind)
        .ok_or_else(|| format!("{} without {kind}", parent.kind))
}

/// Reads the `senc` entries of `count` samples (sizes `sizes`) and returns them with the
/// size of each entry.
fn parse_senc(
    p: &[u8],
    iv_size: u8,
    sizes: &[u32],
) -> Result<(Vec<SencEntry>, Vec<usize>), String> {
    let flags = be32(p, 0)? & 0x00FF_FFFF;
    let count = be32(p, 4)? as usize;
    if count != sizes.len() {
        return Err(format!("senc has {count} samples, trun {}", sizes.len()));
    }
    let mut at = 8;
    let mut samples = Vec::with_capacity(count);
    let mut entry_sizes = Vec::with_capacity(count);
    for size in sizes {
        let start = at;
        let iv = p
            .get(at..at + usize::from(iv_size))
            .ok_or("truncated senc")?
            .to_vec();
        at += usize::from(iv_size);
        let mut subs = Vec::new();
        if flags & 2 != 0 {
            let n = u16_at(p, at)?;
            at += 2;
            for _ in 0..n {
                subs.push((u16_at(p, at)?, be32(p, at + 2)?));
                at += 6;
            }
            let total: u64 = subs
                .iter()
                .map(|(c, p)| u64::from(*c) + u64::from(*p))
                .sum();
            if total != u64::from(*size) {
                return Err(format!("subsamples cover {total} of {size} bytes"));
            }
        }
        entry_sizes.push(at - start);
        samples.push((iv, subs));
    }
    if at != p.len() {
        return Err(format!("senc has {} trailing bytes", p.len() - at));
    }
    Ok((samples, entry_sizes))
}

/// Checks that `saiz` lists `sizes` for every `senc` entry.
fn check_saiz(z: &[u8], sizes: &[usize]) -> Result<(), String> {
    if be32(z, 0)? & 1 != 0 {
        return Err("saiz with aux_info_type".into());
    }
    let default = *z.get(4).ok_or("short saiz")?;
    if be32(z, 5)? as usize != sizes.len() {
        return Err("saiz sample count differs".into());
    }
    for (k, size) in sizes.iter().enumerate() {
        let listed = if default > 0 {
            default
        } else {
            *z.get(9 + k).ok_or("short saiz")?
        };
        if usize::from(listed) != *size {
            return Err(format!("saiz says {listed} for an entry of {size}"));
        }
    }
    Ok(())
}

/// The key id of the `seig` group of a `traf`, after checking that `sbgp` maps all `count`
/// samples to it; `None` without a `sgpd`.
fn seig_kid(traf: &Mp4Box, count: usize) -> Result<Option<[u8; 16]>, String> {
    let Ok(sgpd) = child(traf, "sgpd") else {
        return Ok(None);
    };
    let g = &sgpd.payload;
    if g.get(4..8) != Some(b"seig") || g.first() != Some(&1) {
        return Err("sgpd is not a version 1 seig".into());
    }
    let s = &child(traf, "sbgp")?.payload;
    if s.get(4..8) != Some(b"seig")
        || be32(s, 8)? != 1
        || be32(s, 12)? as usize != count
        || be32(s, 16)? != 0x0001_0001
    {
        return Err("sbgp does not map every sample to the seig entry".into());
    }
    // Version and flags, grouping type, default_length, entry_count, then the entry:
    // reserved, pattern, isProtected, IV size, key id.
    Ok(Some(arr16(g, 16 + 4)?))
}

/// Checks the sample encryption boxes of every chunk of a media segment of a track with
/// per-sample IVs of `iv_size` bytes: `senc` lists every sample of `trun`, `saiz` gives the
/// size of every `senc` entry, `saio` points at the first entry (relative to the `moof`),
/// subsamples cover each sample exactly, and a `sbgp` maps every sample to the `seig` entry
/// of a `sgpd` when there is one.
pub fn check_fragment_protection(data: &[u8], iv_size: u8) -> Result<Vec<ChunkProtection>, String> {
    let boxes = parse_boxes(data, 0)?;
    let mut out = Vec::new();
    for (i, moof) in boxes.iter().enumerate().filter(|(_, b)| b.kind == "moof") {
        let mdat = boxes
            .get(i + 1)
            .filter(|b| b.kind == "mdat")
            .ok_or("moof without mdat")?;
        let info = check_fragment(&data[moof.offset..mdat.offset + mdat.size])?;
        let traf = find(&moof.children, "traf")?;
        let samples = match child(traf, "senc") {
            Ok(senc) => {
                let (samples, entry_sizes) = parse_senc(&senc.payload, iv_size, &info.sizes)?;
                check_saiz(&child(traf, "saiz")?.payload, &entry_sizes)?;
                let o = &child(traf, "saio")?.payload;
                if be32(o, 4)? != 1 {
                    return Err("saio must have one offset".into());
                }
                let offset = if o.first() == Some(&1) {
                    be64(o, 8)? as usize
                } else {
                    be32(o, 8)? as usize
                };
                let expected = senc.offset + 16 - moof.offset;
                if offset != expected {
                    return Err(format!("saio offset {offset}, senc entries at {expected}"));
                }
                samples
            }
            // Full-sample encryption with a constant IV has no auxiliary information.
            Err(_) if iv_size == 0 => {
                if child(traf, "saiz").is_ok() || child(traf, "saio").is_ok() {
                    return Err("saiz or saio without senc".into());
                }
                vec![(Vec::new(), Vec::new()); info.sizes.len()]
            }
            Err(e) => return Err(e),
        };
        let seig_kid = seig_kid(traf, samples.len())?;
        let pssh_systems = moof
            .children
            .iter()
            .filter(|b| b.kind == "pssh")
            .map(|b| arr16(&b.payload, 4))
            .collect::<Result<Vec<_>, _>>()?;
        let mut sample_data = Vec::with_capacity(samples.len());
        let mut at = 0;
        for size in &info.sizes {
            sample_data.push(mdat.payload[at..at + *size as usize].to_vec());
            at += *size as usize;
        }
        out.push(ChunkProtection {
            samples,
            data: sample_data,
            seig_kid,
            pssh_systems,
        });
    }
    if out.is_empty() {
        return Err("no moof".into());
    }
    Ok(out)
}

/// One track of a whole MP4 file ([`check_file`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileTrackInfo {
    /// `tkhd` track id.
    pub track_id: u32,
    /// `hdlr` handler type.
    pub handler: String,
    /// `mdhd` timescale.
    pub timescale: u32,
    /// The sample entry type.
    pub sample_entry: String,
    /// Samples of the track in the file.
    pub samples: usize,
    /// Sum of the sample durations (timescale units).
    pub duration: u64,
}

/// What a whole MP4 file holds ([`check_file`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileInfo {
    /// The file is fragmented (`mvex`, `moof`/`mdat` pairs).
    pub fragmented: bool,
    /// The `moov` comes before the media (always for a fragmented file).
    pub moov_first: bool,
    /// `mvhd` duration and its timescale.
    pub duration: (u64, u32),
    /// The tracks in `moov` order.
    pub tracks: Vec<FileTrackInfo>,
}

/// The version and the payload after version and flags of a full box.
fn full_payload(b: &Mp4Box) -> (u8, &[u8]) {
    (
        b.payload.first().copied().unwrap_or(0),
        &b.payload[4.min(b.payload.len())..],
    )
}

/// Reads the sample tables of a progressive track and checks them against the `mdat`
/// payload (`[start, end)` in file offsets): returns the samples and their total duration.
fn progressive_track(
    stbl: &Mp4Box,
    track_id: u32,
    start: u64,
    end: u64,
) -> Result<(usize, u64), String> {
    let stts = child(stbl, "stts")?;
    let n = be32(&stts.payload, 4)? as usize;
    let mut count = 0usize;
    let mut dur = 0u64;
    for k in 0..n {
        let c = be32(&stts.payload, 8 + 8 * k)?;
        let d = be32(&stts.payload, 12 + 8 * k)?;
        count += c as usize;
        dur += u64::from(c) * u64::from(d);
    }
    let stsz = child(stbl, "stsz")?;
    let fixed = be32(&stsz.payload, 4)?;
    let sizes_n = be32(&stsz.payload, 8)? as usize;
    if sizes_n != count {
        return Err(format!(
            "track {track_id}: stts has {count} samples, stsz {sizes_n}"
        ));
    }
    let sizes: Vec<u64> = (0..sizes_n)
        .map(|k| {
            if fixed == 0 {
                be32(&stsz.payload, 12 + 4 * k).map(u64::from)
            } else {
                Ok(u64::from(fixed))
            }
        })
        .collect::<Result<_, _>>()?;
    let offsets: Vec<u64> = if let Ok(co) = child(stbl, "co64") {
        (0..be32(&co.payload, 4)? as usize)
            .map(|k| be64(&co.payload, 8 + 8 * k))
            .collect::<Result<_, _>>()?
    } else {
        let co = child(stbl, "stco")?;
        (0..be32(&co.payload, 4)? as usize)
            .map(|k| be32(&co.payload, 8 + 4 * k).map(u64::from))
            .collect::<Result<_, _>>()?
    };
    let stsc = child(stbl, "stsc")?;
    let entries: Vec<(u32, u32)> = (0..be32(&stsc.payload, 4)? as usize)
        .map(|k| {
            Ok((
                be32(&stsc.payload, 8 + 12 * k)?,
                be32(&stsc.payload, 12 + 12 * k)?,
            ))
        })
        .collect::<Result<_, String>>()?;
    let mut sample = 0usize;
    for (c, offset) in offsets.iter().enumerate() {
        let chunk = u32::try_from(c + 1).unwrap_or(u32::MAX);
        let per = entries
            .iter()
            .rev()
            .find(|(first, _)| *first <= chunk)
            .map(|(_, n)| *n as usize)
            .ok_or("stsc does not cover the first chunk")?;
        let len: u64 = sizes
            .get(sample..sample + per)
            .ok_or("stsc names more samples than stsz")?
            .iter()
            .sum();
        if *offset < start || offset + len > end {
            return Err(format!("track {track_id}: chunk {chunk} outside the mdat"));
        }
        sample += per;
    }
    if sample != count {
        return Err(format!(
            "track {track_id}: chunks hold {sample} samples, stsz {count}"
        ));
    }
    Ok((count, dur))
}

/// Checks a whole MP4 file with any number of tracks (the MP4 export of the archive):
///
/// - fragmented: `ftyp`, `moov` with one `trak` per track id and an `mvex` with a `trex` for
///   each, then `moof` + `mdat` pairs, each a valid fragment ([`check_fragment`]) of a known
///   track whose `tfdt` does not go back;
/// - progressive: `ftyp`, `moov` with complete sample tables (`stts`, `stsz`, `stsc`,
///   `stco`/`co64`, whose counts must agree) and an `mdat` that holds every chunk.
pub fn check_file(data: &[u8]) -> Result<FileInfo, String> {
    let boxes = parse_boxes(data, 0)?;
    if boxes.first().map(|b| b.kind.as_str()) != Some("ftyp") {
        return Err("file must start with ftyp".into());
    }
    let moov_at = boxes
        .iter()
        .position(|b| b.kind == "moov")
        .ok_or("no moov")?;
    let moov = &boxes[moov_at];
    let (v, p) = full_payload(child(moov, "mvhd")?);
    let duration = if v == 1 {
        (be64(p, 20)?, be32(p, 16)?)
    } else {
        (u64::from(be32(p, 12)?), be32(p, 8)?)
    };
    let fragmented = moov.children.iter().any(|b| b.kind == "mvex");
    let mut tracks: Vec<FileTrackInfo> = Vec::new();
    let mut tables = Vec::new();
    for trak in moov.children.iter().filter(|b| b.kind == "trak") {
        let (v, p) = full_payload(child(trak, "tkhd")?);
        let track_id = be32(p, if v == 1 { 16 } else { 8 })?;
        let (v, p) = full_payload(find(&trak.children, "mdia/mdhd")?);
        let timescale = be32(p, if v == 1 { 16 } else { 8 })?;
        if timescale == 0 {
            return Err(format!("track {track_id}: timescale 0"));
        }
        let hdlr = find(&trak.children, "mdia/hdlr")?;
        let handler =
            String::from_utf8_lossy(hdlr.payload.get(8..12).ok_or("short hdlr")?).into_owned();
        let stbl = find(&trak.children, "mdia/minf/stbl")?;
        let stsd = child(stbl, "stsd")?;
        let entries = parse_boxes(stsd.payload.get(8..).ok_or("short stsd")?, 0)?;
        let sample_entry = entries.first().ok_or("no sample entry")?.kind.clone();
        if tracks.iter().any(|t| t.track_id == track_id) {
            return Err(format!("track id {track_id} twice"));
        }
        tracks.push(FileTrackInfo {
            track_id,
            handler,
            timescale,
            sample_entry,
            samples: 0,
            duration: 0,
        });
        tables.push(stbl);
    }
    if tracks.is_empty() {
        return Err("no track".into());
    }
    if fragmented {
        let mvex = child(moov, "mvex")?;
        for t in &tracks {
            if !mvex
                .children
                .iter()
                .filter(|b| b.kind == "trex")
                .any(|b| be32(&b.payload, 4).ok() == Some(t.track_id))
            {
                return Err(format!("no trex for track {}", t.track_id));
            }
        }
        let mut last: std::collections::HashMap<u32, u64> = std::collections::HashMap::new();
        let rest = &boxes[moov_at + 1..];
        let mut i = 0;
        while i < rest.len() {
            let moof = &rest[i];
            if moof.kind != "moof" {
                return Err(format!("{} where a moof was expected", moof.kind));
            }
            let mdat = rest
                .get(i + 1)
                .filter(|b| b.kind == "mdat")
                .ok_or("moof without mdat")?;
            let info = check_fragment(&data[moof.offset..mdat.offset + mdat.size])?;
            let id = be32(&find(&moof.children, "traf/tfhd")?.payload, 4)?;
            let t = tracks
                .iter_mut()
                .find(|t| t.track_id == id)
                .ok_or_else(|| format!("fragment of unknown track {id}"))?;
            if let Some(prev) = last.insert(id, info.base_time)
                && info.base_time < prev
            {
                return Err(format!("track {id}: tfdt goes back"));
            }
            t.samples += info.sizes.len();
            t.duration += info.duration();
            i += 2;
        }
        return Ok(FileInfo {
            fragmented,
            moov_first: true,
            duration,
            tracks,
        });
    }
    let mdat_at = boxes
        .iter()
        .position(|b| b.kind == "mdat")
        .ok_or("no mdat")?;
    let mdat = &boxes[mdat_at];
    let end = (mdat.offset + mdat.size) as u64;
    let start = end - mdat.payload.len() as u64;
    for (t, stbl) in tracks.iter_mut().zip(&tables) {
        let (samples, duration) = progressive_track(stbl, t.track_id, start, end)?;
        t.samples = samples;
        t.duration = duration;
    }
    Ok(FileInfo {
        fragmented,
        moov_first: moov_at < mdat_at,
        duration,
        tracks,
    })
}
