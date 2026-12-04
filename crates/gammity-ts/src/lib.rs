//! Pure MPEG-TS parsing and muxing primitives (no I/O).
//!
//! This crate contains the building blocks that every other gammity crate uses to look at
//! and produce MPEG transport streams:
//!
//! - [`packet`]: a zero-copy [`TsPacket`] view on a 188-byte packet plus in-place mutators.
//! - [`aligner`]: [`TsAligner`] turns an arbitrary byte stream into whole, sync-aligned packets.
//! - [`crc`]: the CRC-32/MPEG-2 used by PSI/SI sections.
//! - [`pcap`]: pcap/pcapng reading, UDP/RTP decoding of frames, and a pcap writer.
//! - [`pcr`]: the program clock reference value type.
//! - [`section`]: reassembly of PSI sections from packets and packetization of sections.
//! - [`psi`]: table models (PAT, PMT, CAT, SDT, NIT, EIT, TDT, TOT) with byte-exact parse
//!   and serialize.
//! - [`descriptor`]: raw descriptors plus typed views of the common ones.
//! - [`delivery`]: cable, satellite, terrestrial and T2 delivery system descriptors.
//! - [`text`]: DVB text strings (ISO 6937, ISO 8859-x, UTF-8).
//! - [`pes`]: PES header parsing.
//! - [`es_mux`]: [`es_mux::EsMuxer`] muxes H.264/H.265/AAC access units into an SPTS.
//! - [`subtitle`]: the format-neutral subtitle model ([`subtitle::Screen`], [`subtitle::Cue`]).
//! - [`teletext`]: EBU teletext subtitle page decoding.
//! - [`teletext_encode`]: EBU teletext subtitle page encoding (a [`subtitle::Screen`] to packets).
//! - [`dvbsub`]: DVB bitmap subtitle decoding and encoding.
//! - [`cea608`]: CEA-608 closed captions from video SEI / user data.
//! - [`keyframe`]: packet-by-packet keyframe detection for H.264, HEVC and MPEG-2 video.
//! - [`scte35`]: SCTE-35 splice information sections (ad cues): parse, serialize, `pts_adjustment`.
//! - [`timeline`]: [`TimelineRewriter`] folds PCR/PTS/DTS jumps into one continuous timeline.
//! - [`tools`]: offline file tools: [`tools::Resync`], [`tools::Fixer`] and [`tools::Retimer`].
//! - [`source_switch`]: [`SourceSwitch`] keeps one reader's stream continuous when its source
//!   changes (counters, table versions, timestamps).
//! - [`t2mi`]: T2-MI (DVB-T2 modulator interface) decapsulation: the inner TS of one PLP.
//!
//! Everything here is synchronous, allocation-aware and never panics on untrusted input:
//! parsers return `Result`/`Option` instead.
#![forbid(unsafe_code)]

pub mod aligner;
pub mod av1;
pub mod cea608;
pub mod crc;
pub mod delivery;
pub mod descriptor;
pub mod dvbsub;
pub mod es_mux;
pub mod keyframe;
pub mod packet;
pub mod pcap;
pub mod pcr;
pub mod pes;
pub mod psi;
pub mod scte35;
pub mod section;
pub mod source_switch;
pub mod subtitle;
pub mod t2mi;
pub mod teletext;
pub mod teletext_encode;
pub mod text;
pub mod timeline;
pub mod tools;

pub use aligner::{Aligned, TsAligner};
pub use crc::crc32_mpeg2;
pub use descriptor::{Descriptor, KnownDescriptor};
pub use keyframe::{FrameInfo, KeyframeScanner, VideoCodec};
pub use packet::{AdaptationField, AdaptationFieldControl, PacketError, TsPacket};
pub use pcr::Pcr;
pub use pes::{PesError, PesHeader};
pub use psi::PsiError;
pub use psi::cat::Cat;
pub use psi::eit::{Eit, EitEvent, EitService};
pub use psi::nit::{Nit, NitTransportStream};
pub use psi::pat::{Pat, PatEntry};
pub use psi::pmt::{Codec, Pmt, PmtStream, StreamKind};
pub use psi::sdt::{Sdt, SdtService};
pub use psi::tdt_tot::{BcdDuration, Tdt, Tot, UtcTime};
pub use section::{SectionAssembler, SectionPacketizer};
pub use source_switch::SourceSwitch;
pub use t2mi::T2miDecap;
pub use text::{Charset, DvbString};
pub use timeline::TimelineRewriter;
