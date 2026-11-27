//! Pure MPEG-TS parsing and muxing primitives (no I/O).
//!
//! This crate contains the building blocks that every other gammity crate uses to look at
//! and produce MPEG transport streams:
//!
//! - [`packet`]: a zero-copy [`TsPacket`] view on a 188-byte packet plus in-place mutators.
//! - [`aligner`]: [`TsAligner`] turns an arbitrary byte stream into whole, sync-aligned packets.
//! - [`crc`]: the CRC-32/MPEG-2 used by PSI/SI sections.
//! - [`pcr`]: the program clock reference value type.
//! - [`section`]: reassembly of PSI sections from packets and packetization of sections.
//! - [`psi`]: table models (PAT, PMT) with byte-exact parse and serialize.
//! - [`descriptor`]: raw descriptors plus typed views of the common ones.
//!
//! Everything here is synchronous, allocation-aware and never panics on untrusted input:
//! parsers return `Result`/`Option` instead.
#![forbid(unsafe_code)]

pub mod aligner;
pub mod crc;
pub mod descriptor;
pub mod packet;
pub mod pcr;
pub mod psi;
pub mod section;

pub use aligner::{Aligned, TsAligner};
pub use crc::crc32_mpeg2;
pub use descriptor::{Descriptor, KnownDescriptor};
pub use packet::{AdaptationField, AdaptationFieldControl, PacketError, TsPacket};
pub use pcr::Pcr;
pub use psi::PsiError;
pub use psi::pat::{Pat, PatEntry};
pub use psi::pmt::{Codec, Pmt, PmtStream, StreamKind};
pub use section::{SectionAssembler, SectionPacketizer};
