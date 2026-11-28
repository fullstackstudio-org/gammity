//! Delivery system descriptors (ETSI EN 300 468 section 6.2.13): cable (0x44), satellite
//! (0x43), terrestrial (0x5A) and the T2 extension descriptor (0x7F / 0x04).
//!
//! The structs keep the fields in the units and codes of the wire format, so that
//! `parse` followed by `write` gives back the same bytes (reserved bits are written as 1).
//! Accessors and constructors convert to and from the units people use (kHz, kBd).

use crate::psi::PsiError;

/// Value of `descriptor_tag_extension` of the T2 delivery system descriptor.
pub const EXT_TAG_T2_DELIVERY: u8 = 0x04;

/// `FEC_inner` codes.
pub mod fec {
    /// Not defined (automatic).
    pub const AUTO: u8 = 0;
    /// 1/2 conv. code rate.
    pub const R1_2: u8 = 1;
    /// 2/3.
    pub const R2_3: u8 = 2;
    /// 3/4.
    pub const R3_4: u8 = 3;
    /// 5/6.
    pub const R5_6: u8 = 4;
    /// 7/8.
    pub const R7_8: u8 = 5;
    /// 8/9.
    pub const R8_9: u8 = 6;
    /// 3/5.
    pub const R3_5: u8 = 7;
    /// 4/5.
    pub const R4_5: u8 = 8;
    /// 9/10.
    pub const R9_10: u8 = 9;
    /// No conv. coding.
    pub const NONE: u8 = 15;
}

/// Cable `modulation` codes.
pub mod cable_modulation {
    /// Not defined.
    pub const AUTO: u8 = 0;
    /// 16-QAM.
    pub const QAM16: u8 = 1;
    /// 32-QAM.
    pub const QAM32: u8 = 2;
    /// 64-QAM.
    pub const QAM64: u8 = 3;
    /// 128-QAM.
    pub const QAM128: u8 = 4;
    /// 256-QAM.
    pub const QAM256: u8 = 5;
}

/// Decodes `bytes` as packed BCD (two digits per byte); `None` for a non-decimal nibble.
fn bcd_value(bytes: &[u8]) -> Option<u32> {
    bytes.iter().try_fold(0u32, |acc, &b| {
        let (hi, lo) = (b >> 4, b & 0x0F);
        (hi <= 9 && lo <= 9).then(|| acc * 100 + u32::from(hi) * 10 + u32::from(lo))
    })
}

/// Encodes `value` as `digits` BCD digits (an even number); `None` when it does not fit.
fn bcd_encode(value: u32, digits: u32, out: &mut Vec<u8>) -> Result<(), PsiError> {
    if value >= 10u32.saturating_pow(digits) {
        return Err(PsiError::Malformed("delivery descriptor BCD field"));
    }
    let mut v = value;
    let mut buf = [0u8; 4];
    for slot in buf.iter_mut().take((digits / 2) as usize).rev() {
        let pair = (v % 100) as u8;
        *slot = ((pair / 10) << 4) | (pair % 10);
        v /= 100;
    }
    out.extend_from_slice(buf.get(..(digits / 2) as usize).unwrap_or_default());
    Ok(())
}

/// Takes exactly `N` bytes (the delivery descriptors have a fixed length).
fn exact<const N: usize>(data: &[u8], what: &'static str) -> Result<[u8; N], PsiError> {
    <[u8; N]>::try_from(data).map_err(|_| {
        if data.len() < N {
            PsiError::Truncated
        } else {
            PsiError::Malformed(what)
        }
    })
}

/// Cable delivery system descriptor (tag 0x44).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CableDelivery {
    /// `frequency` in units of 100 Hz (8 BCD digits: `0..=99_999_999`).
    pub frequency_100hz: u32,
    /// 4-bit `FEC_outer` (1 = not coded, 2 = RS(204/188)).
    pub fec_outer: u8,
    /// `modulation` (see [`cable_modulation`]).
    pub modulation: u8,
    /// `symbol_rate` in units of 100 symbols/s (7 BCD digits: `0..=9_999_999`).
    pub symbol_rate_100sps: u32,
    /// 4-bit `FEC_inner` (see [`fec`]).
    pub fec_inner: u8,
}

impl CableDelivery {
    /// Builds a descriptor from kHz and kBd; `fec_outer` is 2 (RS(204/188), DVB-C). `None`
    /// when a value does not fit the BCD field.
    #[must_use]
    pub fn new(
        frequency_khz: u32,
        symbol_rate_kbd: u32,
        modulation: u8,
        fec_inner: u8,
    ) -> Option<Self> {
        let frequency_100hz = frequency_khz.checked_mul(10).filter(|&f| f <= 99_999_999)?;
        let symbol_rate_100sps = symbol_rate_kbd
            .checked_mul(10)
            .filter(|&s| s <= 9_999_999)?;
        Some(Self {
            frequency_100hz,
            fec_outer: 2,
            modulation,
            symbol_rate_100sps,
            fec_inner: fec_inner & 0x0F,
        })
    }

    /// The frequency in kHz (rounded down).
    #[must_use]
    pub fn frequency_khz(&self) -> u32 {
        self.frequency_100hz / 10
    }

    /// The symbol rate in kBd (rounded down).
    #[must_use]
    pub fn symbol_rate_kbd(&self) -> u32 {
        self.symbol_rate_100sps / 10
    }

    /// Parses the descriptor payload (11 bytes).
    pub fn parse(data: &[u8]) -> Result<Self, PsiError> {
        let d = exact::<11>(data, "cable delivery descriptor length")?;
        let [f0, f1, f2, f3, _, fo, modulation, s0, s1, s2, s3] = d;
        Ok(Self {
            frequency_100hz: bcd_value(&[f0, f1, f2, f3])
                .ok_or(PsiError::Malformed("cable frequency"))?,
            fec_outer: fo & 0x0F,
            modulation,
            symbol_rate_100sps: bcd_value(&[s0, s1, s2, s3 & 0xF0])
                .ok_or(PsiError::Malformed("cable symbol rate"))?
                / 10,
            fec_inner: s3 & 0x0F,
        })
    }

    /// Appends the descriptor payload.
    pub fn write(&self, out: &mut Vec<u8>) -> Result<(), PsiError> {
        bcd_encode(self.frequency_100hz, 8, out)?;
        out.push(0xFF);
        out.push(0xF0 | (self.fec_outer & 0x0F));
        out.push(self.modulation);
        // 28 bits: 7 digits followed by the 4-bit inner FEC.
        let mut sr = Vec::with_capacity(4);
        bcd_encode(self.symbol_rate_100sps.saturating_mul(10), 8, &mut sr)?;
        if self.symbol_rate_100sps > 9_999_999 {
            return Err(PsiError::Malformed("cable symbol rate"));
        }
        let [a, b, c, d] = <[u8; 4]>::try_from(sr.as_slice()).map_err(|_| PsiError::Truncated)?;
        out.extend_from_slice(&[a, b, c, (d & 0xF0) | (self.fec_inner & 0x0F)]);
        Ok(())
    }
}

/// Satellite delivery system descriptor (tag 0x43).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SatelliteDelivery {
    /// `frequency` in units of 10 kHz (8 BCD digits: `0..=99_999_999`).
    pub frequency_10khz: u32,
    /// `orbital_position` in tenths of a degree (4 BCD digits: `0..=9_999`; valid up to 1800).
    pub orbital_position_tenths: u16,
    /// `west_east_flag`: `true` for east.
    pub east: bool,
    /// 2-bit `polarization` (0 horizontal, 1 vertical, 2 left, 3 right).
    pub polarization: u8,
    /// 2-bit `roll_off` (0 = 0.35, 1 = 0.25, 2 = 0.20).
    pub roll_off: u8,
    /// `modulation_system`: `false` DVB-S, `true` DVB-S2.
    pub s2: bool,
    /// 2-bit `modulation_type` (0 auto, 1 QPSK, 2 8PSK, 3 16-QAM).
    pub modulation_type: u8,
    /// `symbol_rate` in units of 100 symbols/s (7 BCD digits: `0..=9_999_999`).
    pub symbol_rate_100sps: u32,
    /// 4-bit `FEC_inner` (see [`fec`]).
    pub fec_inner: u8,
}

impl SatelliteDelivery {
    /// The frequency in kHz.
    #[must_use]
    pub fn frequency_khz(&self) -> u32 {
        self.frequency_10khz.saturating_mul(10)
    }

    /// The symbol rate in kBd (rounded down).
    #[must_use]
    pub fn symbol_rate_kbd(&self) -> u32 {
        self.symbol_rate_100sps / 10
    }

    /// Parses the descriptor payload (11 bytes).
    pub fn parse(data: &[u8]) -> Result<Self, PsiError> {
        let d = exact::<11>(data, "satellite delivery descriptor length")?;
        let [f0, f1, f2, f3, o0, o1, flags, s0, s1, s2, s3] = d;
        Ok(Self {
            frequency_10khz: bcd_value(&[f0, f1, f2, f3])
                .ok_or(PsiError::Malformed("satellite frequency"))?,
            orbital_position_tenths: u16::try_from(
                bcd_value(&[o0, o1]).ok_or(PsiError::Malformed("orbital position"))?,
            )
            .map_err(|_| PsiError::Malformed("orbital position"))?,
            east: flags & 0x80 != 0,
            polarization: (flags >> 5) & 0x03,
            roll_off: (flags >> 3) & 0x03,
            s2: flags & 0x04 != 0,
            modulation_type: flags & 0x03,
            symbol_rate_100sps: bcd_value(&[s0, s1, s2, s3 & 0xF0])
                .ok_or(PsiError::Malformed("satellite symbol rate"))?
                / 10,
            fec_inner: s3 & 0x0F,
        })
    }

    /// Appends the descriptor payload.
    pub fn write(&self, out: &mut Vec<u8>) -> Result<(), PsiError> {
        bcd_encode(self.frequency_10khz, 8, out)?;
        bcd_encode(u32::from(self.orbital_position_tenths), 4, out)?;
        out.push(
            (u8::from(self.east) << 7)
                | ((self.polarization & 0x03) << 5)
                | ((self.roll_off & 0x03) << 3)
                | (u8::from(self.s2) << 2)
                | (self.modulation_type & 0x03),
        );
        if self.symbol_rate_100sps > 9_999_999 {
            return Err(PsiError::Malformed("satellite symbol rate"));
        }
        let mut sr = Vec::with_capacity(4);
        bcd_encode(self.symbol_rate_100sps.saturating_mul(10), 8, &mut sr)?;
        let [a, b, c, d] = <[u8; 4]>::try_from(sr.as_slice()).map_err(|_| PsiError::Truncated)?;
        out.extend_from_slice(&[a, b, c, (d & 0xF0) | (self.fec_inner & 0x0F)]);
        Ok(())
    }
}

/// Terrestrial delivery system descriptor (tag 0x5A).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TerrestrialDelivery {
    /// `centre_frequency` in units of 10 Hz.
    pub centre_frequency_10hz: u32,
    /// 3-bit `bandwidth` (0 = 8 MHz, 1 = 7 MHz, 2 = 6 MHz, 3 = 5 MHz).
    pub bandwidth: u8,
    /// `priority`: `true` for high priority (or non-hierarchical).
    pub high_priority: bool,
    /// `time_slicing_indicator` (`true` means time slicing is NOT used).
    pub no_time_slicing: bool,
    /// `MPE-FEC_indicator` (`true` means MPE-FEC is NOT used).
    pub no_mpe_fec: bool,
    /// 2-bit `constellation` (0 QPSK, 1 16-QAM, 2 64-QAM).
    pub constellation: u8,
    /// 3-bit `hierarchy_information`.
    pub hierarchy: u8,
    /// 3-bit `code_rate-HP_stream` (0 1/2, 1 2/3, 2 3/4, 3 5/6, 4 7/8).
    pub code_rate_hp: u8,
    /// 3-bit `code_rate-LP_stream`.
    pub code_rate_lp: u8,
    /// 2-bit `guard_interval` (0 1/32, 1 1/16, 2 1/8, 3 1/4).
    pub guard_interval: u8,
    /// 2-bit `transmission_mode` (0 2k, 1 8k, 2 4k).
    pub transmission_mode: u8,
    /// `other_frequency_flag`.
    pub other_frequency: bool,
}

impl TerrestrialDelivery {
    /// The centre frequency in kHz (rounded down).
    #[must_use]
    pub fn frequency_khz(&self) -> u32 {
        self.centre_frequency_10hz / 100
    }

    /// Parses the descriptor payload (11 bytes).
    pub fn parse(data: &[u8]) -> Result<Self, PsiError> {
        let d = exact::<11>(data, "terrestrial delivery descriptor length")?;
        let [f0, f1, f2, f3, b4, b5, b6, ..] = d;
        Ok(Self {
            centre_frequency_10hz: u32::from_be_bytes([f0, f1, f2, f3]),
            bandwidth: b4 >> 5,
            high_priority: b4 & 0x10 != 0,
            no_time_slicing: b4 & 0x08 != 0,
            no_mpe_fec: b4 & 0x04 != 0,
            constellation: b5 >> 6,
            hierarchy: (b5 >> 3) & 0x07,
            code_rate_hp: b5 & 0x07,
            code_rate_lp: b6 >> 5,
            guard_interval: (b6 >> 3) & 0x03,
            transmission_mode: (b6 >> 1) & 0x03,
            other_frequency: b6 & 0x01 != 0,
        })
    }

    /// Appends the descriptor payload.
    pub fn write(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.centre_frequency_10hz.to_be_bytes());
        out.push(
            ((self.bandwidth & 0x07) << 5)
                | (u8::from(self.high_priority) << 4)
                | (u8::from(self.no_time_slicing) << 3)
                | (u8::from(self.no_mpe_fec) << 2)
                | 0x03,
        );
        out.push(
            ((self.constellation & 0x03) << 6)
                | ((self.hierarchy & 0x07) << 3)
                | (self.code_rate_hp & 0x07),
        );
        out.push(
            ((self.code_rate_lp & 0x07) << 5)
                | ((self.guard_interval & 0x03) << 3)
                | ((self.transmission_mode & 0x03) << 1)
                | u8::from(self.other_frequency),
        );
        out.extend_from_slice(&[0xFF; 4]);
    }
}

/// The optional second part of a T2 delivery system descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct T2Extended {
    /// 2-bit `SISO/MISO`.
    pub siso_miso: u8,
    /// 4-bit `bandwidth`.
    pub bandwidth: u8,
    /// 3-bit `guard_interval`.
    pub guard_interval: u8,
    /// 3-bit `transmission_mode`.
    pub transmission_mode: u8,
    /// `other_frequency_flag`.
    pub other_frequency: bool,
    /// `tfs_flag`.
    pub tfs: bool,
}

/// T2 delivery system descriptor (extension descriptor 0x7F, extension tag 0x04).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct T2Delivery {
    /// `plp_id`.
    pub plp_id: u8,
    /// `T2_system_id`.
    pub t2_system_id: u16,
    /// Bandwidth, guard interval, mode and flags, when the descriptor carries them.
    pub extended: Option<T2Extended>,
    /// The cell/frequency loops after the extended part, kept as raw bytes.
    pub cells: Vec<u8>,
}

impl T2Delivery {
    /// Parses the payload after the `descriptor_tag_extension` byte.
    pub fn parse(data: &[u8]) -> Result<Self, PsiError> {
        let (head, rest) = data.split_at_checked(3).ok_or(PsiError::Truncated)?;
        let [plp_id, s0, s1] = <[u8; 3]>::try_from(head).map_err(|_| PsiError::Truncated)?;
        let (extended, cells) = if rest.is_empty() {
            (None, Vec::new())
        } else {
            let (ext, cells) = rest.split_at_checked(2).ok_or(PsiError::Truncated)?;
            let [a, b] = <[u8; 2]>::try_from(ext).map_err(|_| PsiError::Truncated)?;
            (
                Some(T2Extended {
                    siso_miso: a >> 6,
                    bandwidth: (a >> 2) & 0x0F,
                    guard_interval: b >> 5,
                    transmission_mode: (b >> 2) & 0x07,
                    other_frequency: b & 0x02 != 0,
                    tfs: b & 0x01 != 0,
                }),
                cells.to_vec(),
            )
        };
        Ok(Self {
            plp_id,
            t2_system_id: u16::from_be_bytes([s0, s1]),
            extended,
            cells,
        })
    }

    /// The centre frequencies of the cells, in units of 10 Hz, in wire order and without
    /// repeats (EN 300 468, 6.4.6.3: per cell a `cell_id`, then one `centre_frequency` or,
    /// with `tfs_flag`, a frequency loop, then the subcell loop). Transposer frequencies of
    /// subcells are not included. A truncated loop yields the frequencies read so far.
    #[must_use]
    pub fn centre_frequencies(&self) -> Vec<u32> {
        let Some(ext) = self.extended else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let mut data = self.cells.as_slice();
        let add = |f: u32, out: &mut Vec<u32>| {
            if f != 0 && !out.contains(&f) {
                out.push(f);
            }
        };
        let take_u32 = |data: &mut &[u8]| -> Option<u32> {
            let (head, rest) = data.split_at_checked(4)?;
            *data = rest;
            Some(u32::from_be_bytes(<[u8; 4]>::try_from(head).ok()?))
        };
        // A cell is at least cell_id (2) + one frequency (4) + subcell length (1).
        while data.len() >= 7 {
            data = &data[2..];
            if ext.tfs {
                let Some((&len, rest)) = data.split_first() else {
                    break;
                };
                data = rest;
                let Some((mut freqs, rest)) = data.split_at_checked(usize::from(len)) else {
                    break;
                };
                data = rest;
                while let Some(f) = take_u32(&mut freqs) {
                    add(f, &mut out);
                }
            } else {
                let Some(f) = take_u32(&mut data) else { break };
                add(f, &mut out);
            }
            let Some((&sub_len, rest)) = data.split_first() else {
                break;
            };
            data = rest.get(usize::from(sub_len)..).unwrap_or_default();
        }
        out
    }

    /// Appends the payload after the `descriptor_tag_extension` byte.
    pub fn write(&self, out: &mut Vec<u8>) -> Result<(), PsiError> {
        out.push(self.plp_id);
        out.extend_from_slice(&self.t2_system_id.to_be_bytes());
        match &self.extended {
            Some(e) => {
                out.push(((e.siso_miso & 0x03) << 6) | ((e.bandwidth & 0x0F) << 2) | 0x03);
                out.push(
                    ((e.guard_interval & 0x07) << 5)
                        | ((e.transmission_mode & 0x07) << 2)
                        | (u8::from(e.other_frequency) << 1)
                        | u8::from(e.tfs),
                );
                out.extend_from_slice(&self.cells);
            }
            None if self.cells.is_empty() => {}
            None => return Err(PsiError::Malformed("T2 delivery descriptor cells")),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cable_example() {
        // 378.0000 MHz, 6.9000 Msymbol/s, 256-QAM, FEC outer RS, inner not defined.
        let bytes = [
            0x03, 0x78, 0x00, 0x00, 0xFF, 0xF2, 0x05, 0x00, 0x69, 0x00, 0x00,
        ];
        let d = CableDelivery::parse(&bytes).expect("parse");
        assert_eq!(d.frequency_khz(), 378_000);
        assert_eq!(d.symbol_rate_kbd(), 6900);
        assert_eq!(d.modulation, cable_modulation::QAM256);
        assert_eq!(d.fec_outer, 2);
        let mut out = Vec::new();
        d.write(&mut out).expect("write");
        assert_eq!(out, bytes);
        assert_eq!(
            CableDelivery::new(378_000, 6900, cable_modulation::QAM256, fec::AUTO),
            Some(d)
        );
        assert_eq!(CableDelivery::new(10_000_000, 6900, 5, 0), None);
    }

    #[test]
    fn satellite_example() {
        // 11.72725 GHz, 19.2 E, horizontal, DVB-S2 QPSK 0.35, 27.5 Msymbol/s, FEC 3/4.
        let bytes = [
            0x01, 0x17, 0x27, 0x25, 0x01, 0x92, 0x85, 0x02, 0x75, 0x00, 0x03,
        ];
        let d = SatelliteDelivery::parse(&bytes).expect("parse");
        assert_eq!(d.frequency_khz(), 11_727_250);
        assert_eq!(d.orbital_position_tenths, 192);
        assert!(d.east);
        assert_eq!(d.polarization, 0);
        assert!(d.s2);
        assert_eq!(d.modulation_type, 1);
        assert_eq!(d.symbol_rate_kbd(), 27_500);
        assert_eq!(d.fec_inner, fec::R3_4);
        let mut out = Vec::new();
        d.write(&mut out).expect("write");
        assert_eq!(out, bytes);
    }

    #[test]
    fn terrestrial_example() {
        // 474 MHz, 8 MHz, 64-QAM, 2/3, guard 1/8, 8k.
        let d = TerrestrialDelivery {
            centre_frequency_10hz: 47_400_000,
            bandwidth: 0,
            high_priority: true,
            no_time_slicing: true,
            no_mpe_fec: true,
            constellation: 2,
            hierarchy: 0,
            code_rate_hp: 1,
            code_rate_lp: 0,
            guard_interval: 2,
            transmission_mode: 1,
            other_frequency: false,
        };
        let mut out = Vec::new();
        d.write(&mut out);
        assert_eq!(
            out,
            [
                0x02, 0xD3, 0x44, 0x40, 0x1F, 0x81, 0x12, 0xFF, 0xFF, 0xFF, 0xFF
            ]
        );
        assert_eq!(TerrestrialDelivery::parse(&out), Ok(d));
        assert_eq!(d.frequency_khz(), 474_000);
    }

    #[test]
    fn t2_with_and_without_extension() {
        let short = T2Delivery {
            plp_id: 3,
            t2_system_id: 0x1234,
            extended: None,
            cells: Vec::new(),
        };
        let mut out = Vec::new();
        short.write(&mut out).expect("write");
        assert_eq!(out, [3, 0x12, 0x34]);
        assert_eq!(T2Delivery::parse(&out), Ok(short));

        let long = T2Delivery {
            plp_id: 0,
            t2_system_id: 7,
            extended: Some(T2Extended {
                siso_miso: 1,
                bandwidth: 2,
                guard_interval: 3,
                transmission_mode: 4,
                other_frequency: true,
                tfs: false,
            }),
            cells: vec![0, 1, 2, 3, 4],
        };
        let mut out = Vec::new();
        long.write(&mut out).expect("write");
        assert_eq!(T2Delivery::parse(&out), Ok(long));
        assert_eq!(T2Delivery::parse(&[1, 2]), Err(PsiError::Truncated));
        assert_eq!(T2Delivery::parse(&[1, 2, 3, 4]), Err(PsiError::Truncated));
    }

    #[test]
    fn bad_bcd_and_length_are_rejected() {
        let mut bytes = [
            0x03, 0x78, 0x00, 0x00, 0xFF, 0xF2, 0x05, 0x00, 0x69, 0x00, 0x00,
        ];
        bytes[1] = 0x7A;
        assert!(CableDelivery::parse(&bytes).is_err());
        assert_eq!(CableDelivery::parse(&bytes[..10]), Err(PsiError::Truncated));
        assert_eq!(
            CableDelivery::parse(&[0; 12]),
            Err(PsiError::Malformed("cable delivery descriptor length"))
        );
        let too_big = CableDelivery {
            frequency_100hz: 100_000_000,
            fec_outer: 2,
            modulation: 5,
            symbol_rate_100sps: 0,
            fec_inner: 0,
        };
        assert!(too_big.write(&mut Vec::new()).is_err());
    }

    #[test]
    fn t2_cell_centre_frequencies() {
        let ext = T2Extended {
            siso_miso: 0,
            bandwidth: 0,
            guard_interval: 0,
            transmission_mode: 0,
            other_frequency: false,
            tfs: false,
        };
        // Two cells: 474 MHz with one subcell, then 498 MHz (and 474 again in a third cell).
        let mut cells = vec![0x00, 0x01];
        cells.extend(47_400_000u32.to_be_bytes());
        cells.extend([5, 0x01, 0x00, 0x00, 0x00, 0x01]);
        cells.extend([0x00, 0x02]);
        cells.extend(49_800_000u32.to_be_bytes());
        cells.push(0);
        cells.extend([0x00, 0x03]);
        cells.extend(47_400_000u32.to_be_bytes());
        cells.push(0);
        let d = T2Delivery {
            plp_id: 1,
            t2_system_id: 2,
            extended: Some(ext),
            cells: cells.clone(),
        };
        assert_eq!(d.centre_frequencies(), [47_400_000, 49_800_000]);

        // TFS: a frequency loop per cell.
        let mut tfs = vec![0x00, 0x01, 8];
        tfs.extend(47_400_000u32.to_be_bytes());
        tfs.extend(50_600_000u32.to_be_bytes());
        tfs.push(0);
        let d = T2Delivery {
            extended: Some(T2Extended { tfs: true, ..ext }),
            cells: tfs,
            ..d
        };
        assert_eq!(d.centre_frequencies(), [47_400_000, 50_600_000]);

        // Truncated and garbage loops never panic.
        for len in 0..cells.len() {
            let d = T2Delivery {
                extended: Some(ext),
                cells: cells[..len].to_vec(),
                ..d.clone()
            };
            let _ = d.centre_frequencies();
        }
        let d = T2Delivery {
            extended: None,
            ..d
        };
        assert!(d.centre_frequencies().is_empty());
    }
}
