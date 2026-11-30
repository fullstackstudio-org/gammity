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
        let size = be32(data, at)? as usize;
        let kind = data
            .get(at + 4..at + 8)
            .map(|k| String::from_utf8_lossy(k).into_owned())
            .ok_or("truncated box header")?;
        if size < 8 || at + size > data.len() {
            return Err(format!("box {kind} at {} has bad size {size}", base + at));
        }
        let payload = data[at + 8..at + size].to_vec();
        let children = if CONTAINERS.contains(&kind.as_str()) {
            parse_boxes(&payload, base + at + 8)?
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
