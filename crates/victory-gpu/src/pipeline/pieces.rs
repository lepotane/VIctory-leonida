//! Pipeline states made from the loose pieces named by the console device
//! methods at table offsets 0x1c8 (graphics) and 0x218 (compute). Both take
//! `(this, description, interface id, out)`, name a root signature and then
//! pieces that lie apart in title memory, each as an address and a length.
//!
//! The layouts below are written from the device ABI itself. The two
//! descriptions are integers with no padding, so they are read where the
//! title has them and copied into owned values. Every address is untrusted:
//! a piece is copied through the fault-safe reader, with a bounded length,
//! before anything looks inside it. Nothing here writes to title memory and
//! nothing goes to the card.
//!
//! ```text
//! compute description, 0x48 bytes
//! +0x00 u64 root signature
//! +0x08 address, length: the packet, 0x1c bytes
//! +0x18 address, length: pipeline metadata, 0x14 bytes (not read)
//! +0x28 address, length: the code
//! +0x38 address, length: the metadata
//!
//! graphics description, 0x108 bytes
//! +0x00 u64 root signature
//! +0x08 address, length: the packet
//! +0x18 address, length: the state piece
//! +0x28 address, length: pixel code; +0x38 pixel metadata
//! +0x48 address, length: vertex code; +0x58 vertex metadata
//! +0x68..+0x107 twenty words, zero in the calls the layout came from
//!
//! compute packet, 0x1c bytes
//! +0x0c u16 thread-group x, y, z; +0x12 u16 flags, bit 4 wave32
//! +0x14 u32 code resource register 1; +0x18 u32 code resource register 2
//!
//! metadata piece: u32 signature at +0x00 (0x403 compute, 2 graphics),
//! 32-byte records from +0x18 (compute) or +0x10 (graphics)
//! ```
//!
//! Which thread: the title's, while it creates pipelines. A call reads,
//! checks and hashes its pieces and hands the container to the usual pipeline
//! path; translation waits for the workers as it does for every shader.
//! A description that is not understood well enough answers as it does with
//! the switch off: `out` stays null and the call returns a failure.

use std::mem::size_of;

use victory_shader::FourCC;

use super::{hand_out, shader};
use crate::object::{HRESULT, Iid, This};

/// Why a description is not made into a pipeline. Named after the field that
/// failed, so a log line says what a later change would have to cover.
pub(crate) type Refusal = &'static str;

const COMPUTE_PACKET: usize = 0x1c;
const COMPUTE_PIPELINE_PIECE: usize = 0x14;
const MAX_CODE: usize = 4 << 20;
const MAX_METADATA: usize = 64 << 10;
const MAX_PACKET: usize = 0x400;
const MAX_STATE: usize = 0x400;
/// Nothing the title passes as a piece lives in the first 64 KiB.
const MIN_ADDRESS: u64 = 0x1_0000;
const COMPUTE_METADATA_SIGNATURE: u32 = 0x403;
const PACKET_THREADS: usize = 0x0c;
const PACKET_FLAGS: usize = 0x12;
const PACKET_WAVE32: u16 = 1 << 4;
const PACKET_RSRC1: usize = 0x14;
const PACKET_RSRC2: usize = 0x18;
const FSPX_SIGNATURE: &[u8; 4] = b"FSPX";
const FSPX_VERSION: u32 = 1;
const FSPX_HEADER: usize = 0x10;
const FSPX_ENTRY: usize = 16;
const FSPX_PACKET_KIND: u32 = 0;
const FSPX_CODE_KIND: u32 = 6;
const FSPX_METADATA_KIND: u32 = 7;
const FSPX_RECORDS: usize = 0x18;
const FSPX_RECORD: usize = 32;
const STAGE_VERTEX: u8 = 1;
const STAGE_PIXEL: u8 = 2;

/// `VICTORY_PIPELINE_PIECES=1`, read once. With it unset the device methods
/// keep their earlier behaviour: they answer failure with `out` null.
pub(crate) fn asked() -> bool {
    static ASKED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ASKED.get_or_init(|| std::env::var("VICTORY_PIPELINE_PIECES").is_ok_and(|v| v == "1"))
}

/// `VICTORY_PIPELINE_PIECES_COMPUTE=1`, read once, and only with the main
/// switch on. The compute description's layout is understood less well than
/// the graphics one, so making a compute pipeline from it stays opt-in.
pub(crate) fn compute_asked() -> bool {
    static ASKED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ASKED.get_or_init(|| {
        asked() && std::env::var("VICTORY_PIPELINE_PIECES_COMPUTE").is_ok_and(|v| v == "1")
    })
}

/// One address and length pair of a description.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Pair {
    address: u64,
    len: u64,
}

/// The description method 0x218 takes. What follows it belongs to the
/// caller's list node, so no more than these nine words is read.
#[repr(C)]
#[derive(Default)]
struct ComputeDesc {
    root: u64,
    packet: Pair,
    pipeline: Pair,
    code: Pair,
    metadata: Pair,
}
const _: () = assert!(size_of::<ComputeDesc>() == 0x48);

/// The description method 0x1c8 takes. The trailing words are room for more
/// stages; any of them set names a stage this module cannot place, so the
/// description is refused instead of drawn with two stages of three.
#[repr(C)]
#[derive(Default)]
struct GraphicsDesc {
    root: u64,
    packet: Pair,
    state: Pair,
    pixel_code: Pair,
    pixel_metadata: Pair,
    vertex_code: Pair,
    vertex_metadata: Pair,
    rest: [u64; 20],
}
const _: () = assert!(size_of::<GraphicsDesc>() == 0x108);

fn u16_at(data: &[u8], at: usize) -> Option<u16> {
    data.get(at..at + 2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
}

fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    data.get(at..at + 4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

/// The register values a compute packet carries, checked against the sizes a
/// host device can dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ComputePacket {
    pub(crate) threads: [u32; 3],
    pub(crate) wave32: bool,
    pub(crate) rsrc1: u32,
    pub(crate) rsrc2: u32,
}

/// Reads the packet's thread-group sides, wave size and resource registers.
pub(crate) fn parse_compute_packet(packet: &[u8]) -> Result<ComputePacket, Refusal> {
    if packet.len() != COMPUTE_PACKET {
        return Err("a compute packet that is not 0x1c bytes long");
    }
    let threads: [u32; 3] =
        std::array::from_fn(|i| u16_at(packet, PACKET_THREADS + 2 * i).map_or(0, u32::from));
    // Three 16-bit sides multiplied in 32 bits can wrap, so the product is
    // taken in 64.
    let total: u64 = threads.iter().map(|&n| u64::from(n)).product();
    let limits = [1024, 1024, 64];
    if threads.iter().zip(limits).any(|(&n, max)| n == 0 || n > max) || total > 1024 {
        return Err("a compute packet with an implausible thread-group size");
    }
    let flags = u16_at(packet, PACKET_FLAGS).unwrap_or(0);
    Ok(ComputePacket {
        threads,
        wave32: flags & PACKET_WAVE32 != 0,
        rsrc1: u32_at(packet, PACKET_RSRC1).unwrap_or(0),
        rsrc2: u32_at(packet, PACKET_RSRC2).unwrap_or(0),
    })
}

/// A description read where the title has it; `None` if fewer than `least`
/// of its bytes are there. `T` is integers without padding, so any bytes are
/// a value of theirs.
fn described<T: Default>(desc: *const u8, least: usize) -> Option<T> {
    let mut d = T::default();
    // SAFETY: the destination is `size_of::<T>()` writable bytes of a value
    // whose every bit pattern is valid; the source is checked for null.
    let bytes =
        unsafe { std::slice::from_raw_parts_mut((&raw mut d).cast::<u8>(), size_of::<T>()) };
    (!desc.is_null() && crate::host::read_there(desc, bytes) >= least).then_some(d)
}

/// A piece's length if its address and length are one a piece can have.
fn len(piece: Pair, most: usize) -> Result<usize, Refusal> {
    if piece.address < MIN_ADDRESS || piece.len == 0 || piece.len > most as u64 {
        return Err("a piece with no address or an implausible length");
    }
    Ok(piece.len as usize)
}

/// Copies a whole piece into `to`, which its caller sized from `len`.
fn read(piece: Pair, to: &mut [u8]) -> Result<(), Refusal> {
    if crate::host::read_there(piece.address as *const u8, to) != to.len() {
        return Err("a piece that is not all there to read");
    }
    Ok(())
}

/// The root signature must be an address, not a small integer. It is not used
/// further: as with other pipelines, the root signature at a draw is the one
/// on the command list.
fn rooted(root: u64) -> Result<(), Refusal> {
    if root >= MIN_ADDRESS {
        Ok(())
    } else {
        Err("a description whose first word is not a root signature")
    }
}

/// A DXBC container: a header, the part offsets, then each tagged part.
fn container(parts: &[(FourCC, &[u8])]) -> Vec<u8> {
    let table = 0x20 + 4 * parts.len();
    let total = table + parts.iter().map(|(_, d)| 8 + d.len()).sum::<usize>();
    let mut bytes = vec![0u8; total];
    bytes[..4].copy_from_slice(b"DXBC");
    bytes[0x14..0x16].copy_from_slice(&1u16.to_le_bytes());
    bytes[0x18..0x1c].copy_from_slice(&(total as u32).to_le_bytes());
    bytes[0x1c..0x20].copy_from_slice(&(parts.len() as u32).to_le_bytes());
    let mut at = table;
    let mut data = Vec::with_capacity(parts.len());
    for (i, (fourcc, d)) in parts.iter().enumerate() {
        let offset = 0x20 + 4 * i;
        bytes[offset..offset + 4].copy_from_slice(&(at as u32).to_le_bytes());
        bytes[at..at + 4].copy_from_slice(&fourcc.0);
        bytes[at + 4..at + 8].copy_from_slice(&(d.len() as u32).to_le_bytes());
        data.push(at + 8);
        at += 8 + d.len();
    }
    for ((_, d), at) in parts.iter().zip(data) {
        bytes[at..at + d.len()].copy_from_slice(d);
    }
    bytes
}

/// An entry of the compute program's own container: a kind, an offset and a
/// size. The three entries are the packet, the code and the metadata.
fn fspx_entry(to: &mut [u8], kind: u32, offset: usize, size: usize) {
    to[..4].copy_from_slice(&kind.to_le_bytes());
    to[4..8].copy_from_slice(&(offset as u32).to_le_bytes());
    to[8..12].copy_from_slice(&(size as u32).to_le_bytes());
}

/// The compute program's container. The packet and the two pieces are the
/// program's own: the reader the translator already has understands their
/// three entries, so the pipeline needs no new shader format.
fn compute_container(packet: &[u8], code: &[u8], metadata: &[u8]) -> Result<Vec<u8>, Refusal> {
    if metadata.len() < FSPX_RECORDS
        || !(metadata.len() - FSPX_RECORDS).is_multiple_of(FSPX_RECORD)
    {
        return Err("compute metadata that is not a header and whole records");
    }
    if u32_at(metadata, 0) != Some(COMPUTE_METADATA_SIGNATURE) {
        return Err("compute metadata with an unexpected signature");
    }
    if u32_at(metadata, 8).is_none_or(|words| words as usize * 4 != code.len()) {
        return Err("compute metadata whose code size disagrees");
    }
    let packet_at = FSPX_HEADER + FSPX_ENTRY * 3;
    let code_at = packet_at + packet.len();
    let metadata_at = code_at + code.len();
    let mut part = vec![0u8; packet_at];
    part[..4].copy_from_slice(FSPX_SIGNATURE);
    part[4..8].copy_from_slice(&FSPX_VERSION.to_le_bytes());
    part[8..12].copy_from_slice(&3u32.to_le_bytes());
    for (i, (kind, offset, size)) in [
        (FSPX_PACKET_KIND, packet_at, packet.len()),
        (FSPX_CODE_KIND, code_at, code.len()),
        (FSPX_METADATA_KIND, metadata_at, metadata.len()),
    ]
    .into_iter()
    .enumerate()
    {
        let at = FSPX_HEADER + FSPX_ENTRY * i;
        fspx_entry(&mut part[at..at + FSPX_ENTRY], kind, offset, size);
    }
    part.extend_from_slice(packet);
    part.extend_from_slice(code);
    part.extend_from_slice(metadata);
    Ok(container(&[(FourCC::ACCC, &part)]))
}

/// Says once per reason what the registers of a packet that does not parse
/// held. A reason names a field; the values say what a later change has to
/// cover. Log only: nothing is kept.
fn unparsed(why: Refusal, packet: &[u8], state: &[u8]) {
    use std::sync::Mutex;
    use victory_shader::native::pieces::Graphics;

    static SEEN: Mutex<Vec<Refusal>> = Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if !seen.contains(&why) {
        seen.push(why);
        tracing::warn!(
            reason = why,
            description = %Graphics::describe(packet, state),
            "a graphics description from pieces is not understood (logged once for this reason)"
        );
    }
}

/// The container of one graphics stage. The packet and state are read into a
/// part of ours that carries the stage's register values, and the stage's
/// signatures are made from them: without those rows the translator has no
/// position, parameter or render target to export to. The two pieces are
/// copied into the room the builder left for them, then checked against each
/// other before a pipeline is made.
fn graphics_container(
    stage: u8,
    packet: &[u8],
    state: &[u8],
    code: &[u8],
    metadata: &[u8],
) -> Result<Vec<u8>, Refusal> {
    use victory_shader::native::pieces::{self, Graphics};

    let g = Graphics::parse(packet, state, stage == STAGE_PIXEL)
        .inspect_err(|why| unparsed(why, packet, state))?;
    let mut draft = match stage {
        STAGE_VERTEX => g.vertex(code.len(), metadata.len())?,
        STAGE_PIXEL => g.pixel(code.len(), metadata.len())?,
        _ => return Err("a graphics stage that is neither vertex nor pixel"),
    };
    draft.bytes[draft.code.clone()].copy_from_slice(code);
    draft.bytes[draft.metadata.clone()].copy_from_slice(metadata);
    let c = victory_shader::Container::parse(&draft.bytes)
        .map_err(|_| "pieces that do not parse as a container")?;
    let part = c
        .part(FourCC(*b"VPP1"))
        .ok_or("a container without its piece part")?;
    pieces::check(part.data).map_err(|e| match e {
        victory_shader::ShaderError::Malformed(why) => why,
        victory_shader::ShaderError::Unsupported { what, .. } => what,
        _ => "pieces that do not parse",
    })?;
    Ok(draft.bytes)
}

/// Device method 0x218: a compute pipeline from the pieces `desc` names, or
/// why it is not made. `out` is left as the caller's null on a refusal.
pub(crate) fn compute(desc: *const u8, iid: *const Iid, out: *mut This) -> Result<HRESULT, Refusal> {
    let d: ComputeDesc =
        described(desc, size_of::<ComputeDesc>()).ok_or("a description that is not there to read")?;
    rooted(d.root)?;
    if d.packet.len != COMPUTE_PACKET as u64
        || d.pipeline.len != COMPUTE_PIPELINE_PIECE as u64
    {
        return Err("a compute description whose first pieces are not 0x1c and 0x14 bytes");
    }
    let mut packet = [0u8; COMPUTE_PACKET];
    let mut pipeline = [0u8; COMPUTE_PIPELINE_PIECE];
    let mut code = vec![0u8; len(d.code, MAX_CODE)?];
    let mut metadata = vec![0u8; len(d.metadata, MAX_METADATA)?];
    read(d.packet, &mut packet)?;
    read(d.pipeline, &mut pipeline)?;
    read(d.code, &mut code)?;
    read(d.metadata, &mut metadata)?;
    parse_compute_packet(&packet)?;
    let bytes = compute_container(&packet, &code, &metadata)?;
    let stage = shader("compute", &bytes);
    Ok(hand_out(
        vec![stage],
        #[cfg(windows)]
        None,
        iid,
        out,
    ))
}

/// Device method 0x1c8: a graphics pipeline from the pieces `desc` names, or
/// why it is not made. A pixel stage is present whole or not at all.
pub(crate) fn graphics(
    desc: *const u8,
    iid: *const Iid,
    out: *mut This,
) -> Result<HRESULT, Refusal> {
    let d: GraphicsDesc = described(desc, 0x68).ok_or("a description that is not there to read")?;
    rooted(d.root)?;
    if d.rest.iter().any(|&word| word != 0) {
        return Err("a graphics description with a stage past the vertex stage");
    }
    let pixel = [d.pixel_code, d.pixel_metadata];
    let has_pixel = pixel.iter().any(|p| p.address != 0 || p.len != 0);
    if has_pixel && pixel.iter().any(|p| p.address == 0 || p.len == 0) {
        return Err("a graphics description with half a pixel stage");
    }
    let mut packet = vec![0u8; len(d.packet, MAX_PACKET)?];
    let mut state = vec![0u8; len(d.state, MAX_STATE)?];
    let mut vertex_code = vec![0u8; len(d.vertex_code, MAX_CODE)?];
    let mut vertex_metadata = vec![0u8; len(d.vertex_metadata, MAX_METADATA)?];
    read(d.packet, &mut packet)?;
    read(d.state, &mut state)?;
    read(d.vertex_code, &mut vertex_code)?;
    read(d.vertex_metadata, &mut vertex_metadata)?;
    let (mut pixel_code, mut pixel_metadata) = if has_pixel {
        (
            vec![0u8; len(d.pixel_code, MAX_CODE)?],
            vec![0u8; len(d.pixel_metadata, MAX_METADATA)?],
        )
    } else {
        (Vec::new(), Vec::new())
    };
    if has_pixel {
        read(d.pixel_code, &mut pixel_code)?;
        read(d.pixel_metadata, &mut pixel_metadata)?;
    }
    let mut stages = vec![shader(
        "vertex",
        &graphics_container(
            STAGE_VERTEX,
            &packet,
            &state,
            &vertex_code,
            &vertex_metadata,
        )?,
    )];
    if has_pixel {
        stages.push(shader(
            "pixel",
            &graphics_container(
                STAGE_PIXEL,
                &packet,
                &state,
                &pixel_code,
                &pixel_metadata,
            )?,
        ));
    }
    Ok(hand_out(
        stages,
        #[cfg(windows)]
        None,
        iid,
        out,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put64(to: &mut [u8], at: usize, value: u64) {
        to[at..at + 8].copy_from_slice(&value.to_le_bytes());
    }

    fn put32(to: &mut [u8], at: usize, value: u32) {
        to[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn put16(to: &mut [u8], at: usize, value: u16) {
        to[at..at + 2].copy_from_slice(&value.to_le_bytes());
    }

    #[test]
    fn descriptions_have_the_console_sizes() {
        assert_eq!(size_of::<ComputeDesc>(), 0x48);
        assert_eq!(size_of::<GraphicsDesc>(), 0x108);
        assert_eq!(size_of::<Pair>(), 0x10);
        // The shader-side reader and this builder must agree on all three
        // sizes: a change on one side alone would read the pieces shifted.
        let shader = victory_shader::native::pieces::COMPUTE_DESCRIPTOR;
        assert_eq!(size_of::<ComputeDesc>(), shader);
        assert_eq!(
            size_of::<GraphicsDesc>(),
            victory_shader::native::pieces::GRAPHICS_DESCRIPTOR
        );
        assert_eq!(COMPUTE_PACKET, victory_shader::native::pieces::COMPUTE_PACKET);
        assert_eq!(
            0x18,
            victory_shader::native::pieces::COMPACT_HEADER,
            "the part's four sizes must end where this builder writes its packet"
        );
    }

    #[test]
    fn compute_description_reads_its_nine_words() {
        let mut bytes = [0u8; 0x48];
        put64(&mut bytes, 0x00, 0x1_0000);
        put64(&mut bytes, 0x08, 0x2_0000);
        put64(&mut bytes, 0x10, COMPUTE_PACKET as u64);
        put64(&mut bytes, 0x18, 0x3_0000);
        put64(&mut bytes, 0x20, COMPUTE_PIPELINE_PIECE as u64);
        put64(&mut bytes, 0x28, 0x4_0000);
        put64(&mut bytes, 0x30, 64);
        put64(&mut bytes, 0x38, 0x5_0000);
        put64(&mut bytes, 0x40, 0x20);
        let d = described::<ComputeDesc>(bytes.as_ptr(), size_of::<ComputeDesc>()).unwrap();
        assert_eq!(d.root, 0x1_0000);
        assert_eq!((d.packet.address, d.packet.len), (0x2_0000, 0x1c));
        assert_eq!((d.pipeline.address, d.pipeline.len), (0x3_0000, 0x14));
        assert_eq!((d.code.address, d.code.len), (0x4_0000, 64));
        assert_eq!((d.metadata.address, d.metadata.len), (0x5_0000, 0x20));
    }

    #[test]
    fn graphics_description_reads_stages_and_extra_words() {
        let mut bytes = [0u8; 0x108];
        put64(&mut bytes, 0x00, 0x1_0000);
        put64(&mut bytes, 0x08, 0x2_0000);
        put64(&mut bytes, 0x10, 0x180);
        put64(&mut bytes, 0x18, 0x3_0000);
        put64(&mut bytes, 0x20, 0x80);
        put64(&mut bytes, 0x48, 0x4_0000);
        put64(&mut bytes, 0x50, 0x400);
        let d = described::<GraphicsDesc>(bytes.as_ptr(), 0x68).unwrap();
        assert_eq!(d.root, 0x1_0000);
        assert_eq!((d.packet.address, d.packet.len), (0x2_0000, 0x180));
        assert_eq!(d.vertex_code.len, 0x400);
        assert_eq!(d.pixel_code.len, 0);
        assert!(d.rest.iter().all(|&w| w == 0));
        put64(&mut bytes, 0x68, 1);
        let d = described::<GraphicsDesc>(bytes.as_ptr(), 0x68).unwrap();
        assert!(d.rest.iter().any(|w| *w != 0));
    }

    #[test]
    fn null_description_is_not_read() {
        assert!(described::<ComputeDesc>(std::ptr::null(), 0x48).is_none());
        assert!(described::<GraphicsDesc>(std::ptr::null(), 0x68).is_none());
    }

    #[test]
    fn bad_descriptions_leave_no_pipeline() {
        let mut out: This = std::ptr::null();
        assert_eq!(
            compute(std::ptr::null(), std::ptr::null(), &mut out),
            Err("a description that is not there to read")
        );
        assert_eq!(
            graphics(std::ptr::null(), std::ptr::null(), &mut out),
            Err("a description that is not there to read")
        );
        assert!(out.is_null());
    }

    #[test]
    fn broken_pieces_are_refused() {
        assert_eq!(
            len(Pair::default(), MAX_CODE),
            Err("a piece with no address or an implausible length")
        );
        assert_eq!(
            len(
                Pair {
                    address: 0x1_0000,
                    len: (MAX_CODE + 1) as u64
                },
                MAX_CODE
            ),
            Err("a piece with no address or an implausible length")
        );
        assert_eq!(
            rooted(0),
            Err("a description whose first word is not a root signature")
        );
        assert!(rooted(0x1_0000).is_ok());
    }

    #[test]
    fn compute_packet_fields_are_read() {
        let mut packet = [0u8; COMPUTE_PACKET];
        put16(&mut packet, PACKET_THREADS, 64);
        put16(&mut packet, PACKET_THREADS + 2, 8);
        put16(&mut packet, PACKET_THREADS + 4, 2);
        put16(&mut packet, PACKET_FLAGS, PACKET_WAVE32);
        put32(&mut packet, PACKET_RSRC1, 0x2a);
        put32(&mut packet, PACKET_RSRC2, 0x1234);
        assert_eq!(
            parse_compute_packet(&packet),
            Ok(ComputePacket {
                threads: [64, 8, 2],
                wave32: true,
                rsrc1: 0x2a,
                rsrc2: 0x1234,
            })
        );
        let mut wave64 = packet;
        put16(&mut wave64, PACKET_FLAGS, 0);
        assert!(!parse_compute_packet(&wave64).unwrap().wave32);
    }

    #[test]
    fn implausible_compute_packets_are_refused() {
        assert!(parse_compute_packet(&[0u8; 0x1b]).is_err());
        let mut packet = [0u8; COMPUTE_PACKET];
        assert_eq!(
            parse_compute_packet(&packet),
            Err("a compute packet with an implausible thread-group size")
        );
        put16(&mut packet, PACKET_THREADS, 0x8000);
        put16(&mut packet, PACKET_THREADS + 2, 0x8000);
        put16(&mut packet, PACKET_THREADS + 4, 4);
        assert!(parse_compute_packet(&packet).is_err());
    }

    fn metadata(code_len: usize) -> Vec<u8> {
        let mut bytes = vec![0u8; FSPX_RECORDS];
        put32(&mut bytes, 0, COMPUTE_METADATA_SIGNATURE);
        put32(&mut bytes, 8, (code_len / 4) as u32);
        bytes
    }

    #[test]
    fn compute_container_carries_the_three_pieces() {
        let code = [0x11u8; 64];
        let container =
            compute_container(&[0x22u8; COMPUTE_PACKET], &code, &metadata(code.len())).unwrap();
        let parsed = victory_shader::Container::parse(&container).unwrap();
        let part = parsed.part(FourCC::ACCC).unwrap().data;
        assert_eq!(&part[..4], FSPX_SIGNATURE);
        assert_eq!(u32_at(part, 4), Some(FSPX_VERSION));
        assert_eq!(u32_at(part, 8), Some(3));
        let program = &victory_shader::native_programs(part).unwrap()[0];
        assert_eq!(program.code, code);
        assert!(matches!(program.io, victory_shader::native::StageIo::Cs(_)));
    }

    #[test]
    fn malformed_metadata_is_refused() {
        let packet = [0u8; COMPUTE_PACKET];
        let code = [0u8; 64];
        let mut bad = metadata(code.len());
        put32(&mut bad, 0, 7);
        assert_eq!(
            compute_container(&packet, &code, &bad),
            Err("compute metadata with an unexpected signature")
        );
        let mut short = metadata(code.len());
        short.push(0);
        assert_eq!(
            compute_container(&packet, &code, &short),
            Err("compute metadata that is not a header and whole records")
        );
        assert_eq!(
            compute_container(&packet, &code, &metadata(68)),
            Err("compute metadata whose code size disagrees")
        );
    }

    /// A packet with one parameter export and no input controls.
    fn graphics_packet(pixel: bool) -> Vec<u8> {
        let second = 0x38 + 12;
        let mut p = vec![0u8; 0x138 + second];
        put16(&mut p, 0x28, 0x11c);
        put16(&mut p, 0x2a, second as u16);
        put32(&mut p, 0x38, 1);
        put32(&mut p, 0x3c, 8 << 1);
        put32(&mut p, 0x84, 0);
        put32(&mut p, 0x90, 4);
        if pixel {
            put32(&mut p, 0x4c, 1);
            put32(&mut p, 0x50, 8 << 1);
        }
        p
    }

    /// A state piece with an empty input layout.
    fn state_piece() -> Vec<u8> {
        let mut s = vec![0u8; 0x50];
        put32(&mut s, 0x1c, u32::MAX);
        put32(&mut s, 0x28, 1);
        put32(&mut s, 0x38, 4);
        s[0x26] = 3;
        s
    }

    #[test]
    fn graphics_container_keeps_the_stage_and_pieces() {
        let code = [0x33u8; 64];
        let mut meta = vec![0u8; 0x10 + 32];
        put32(&mut meta, 0, 2); // the graphics metadata tag
        put32(&mut meta, 8, (code.len() / 4 - 10) as u32);
        meta[0x10] = 0x43; // the hash record ends the stream
        let packet = graphics_packet(false);
        let state = state_piece();
        let container = graphics_container(STAGE_VERTEX, &packet, &state, &code, &meta).unwrap();
        let parsed = victory_shader::Container::parse(&container).unwrap();
        let part = parsed.part(FourCC(*b"VPP1")).unwrap().data;
        assert_eq!(&part[..4], victory_shader::native::pieces::MAGIC);
        assert_eq!(part[4], STAGE_VERTEX);
        assert_eq!(u32_at(part, 8), Some(8));
        assert_eq!(u32_at(part, 0x20), Some(0));
        assert_eq!(u32_at(part, 0x24), Some(code.len() as u32));
        assert_eq!(u32_at(part, 0x28), Some(meta.len() as u32));
        assert!(parsed.part(FourCC(*b"ISG1")).is_some());
        assert!(parsed.part(FourCC(*b"OSG1")).is_some());
    }

    #[test]
    fn graphics_metadata_is_checked() {
        let code = [0u8; 64];
        let mut meta = vec![0u8; 0x10 + 32];
        put32(&mut meta, 0, 2); // the graphics metadata tag
        put32(&mut meta, 8, (code.len() / 4 - 10) as u32);
        meta[0x10] = 0x43;
        let packet = graphics_packet(true);
        let state = state_piece();
        assert!(graphics_container(STAGE_PIXEL, &packet, &state, &code, &meta).is_ok());
        put32(&mut meta, 0, 0x403);
        assert!(graphics_container(STAGE_PIXEL, &packet, &state, &code, &meta).is_err());
    }
}
