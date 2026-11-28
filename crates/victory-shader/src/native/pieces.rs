//! Programs a caller passes as loose pieces instead of a container.
//!
//! Two device methods of the console (table offsets 0x1c8 and 0x218) build a
//! pipeline from a packet of register values, a piece of pipeline state and,
//! per stage, a code piece and a metadata piece. The metadata is the same
//! record stream an `ACCC` part's kind 7 entry holds; only its header differs.
//! This module reads those pieces and makes a native program of them, so the
//! existing translation path takes the result unchanged.
//!
//! The caller's graphics description is 0x108 bytes and its compute
//! description 0x48 bytes; the packet and state offsets are the ones the
//! pipeline builder uses. Two part layouts are read:
//!
//! ```text
//! compact (the part the pipeline builder writes)
//!   +0x00 "VPP1", u8 stage, u8 x3
//!   +0x08 u32 code size, u32 metadata size, u32 packet size, u32 state size
//!   +0x20 packet, state, code, metadata
//!
//! full (a part whose register values were derived before wrapping)
//!   +0x00 "VPP1", u8 stage, u8 flag, u16 VGPRs, u32 user SGPRs
//!   +0x0c u32 x5 by stage, +0x20 u32 extra, code and metadata sizes, u32 0
//!   +0x30 stage extra, code, metadata
//! ```
//!
//! The two layouts carry the same information: the compact one derives the
//! register values from the packet and state, the full one has them already.
//! Only what a stage's translation depends on is kept, so two pipelines that
//! differ in blend state alone share a program.
//!
//! Reading a part is opt-in: `VICTORY_PIPELINE_PIECES=1`, read once. With the
//! switch off, no part of this module is reached by `native_programs`.

use std::ops::Range;

use crate::ShaderError::{self, Malformed};
use crate::dxbc::{FourCC, u16_at as dxbc_u16, u32_at};
use crate::native::{
    self, COMPUTE_PIECES, ComputeIo, HwStage, NativeProgram, PIXEL_PIECES, PsInput, RootParam,
    RootType, StageIo, Usage, VERTEX_BUFFERS, VsFetch, VsOutput,
};

/// What starts the part of ours.
pub const MAGIC: &[u8; 4] = b"VPP1";
/// Lengths of the two descriptions and of the compute packet.
pub const COMPUTE_DESCRIPTOR: usize = 0x48;
pub const GRAPHICS_DESCRIPTOR: usize = 0x108;
pub const COMPUTE_PACKET: usize = 0x1c;
pub const COMPUTE_PIPELINE_PIECE: usize = 0x14;
/// Bounds on pieces; longer ones are refused before anything is allocated.
pub const MAX_CODE: usize = 4 << 20;
pub const MAX_METADATA: usize = 64 << 10;
pub const MAX_PACKET: usize = 0x400;
pub const MAX_STATE: usize = 0x400;

/// Why a description is not made into a program. Each refusal names the
/// field or piece it is about.
pub type Refusal = &'static str;

/// `VICTORY_PIPELINE_PIECES=1`, read once. With it unset, the device methods
/// keep their earlier behaviour and a part of ours is never read.
pub fn asked() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_PIPELINE_PIECES").is_ok_and(|v| v == "1"))
}

/// Whether a declared heap view gets a root parameter of ours. Tests read
/// views as the live switch does, without depending on a process environment.
fn heap_views_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| cfg!(test) || std::env::var_os("VICTORY_HEAP_VIEW").is_some())
}

/// The reason for the first listed field of `value` that lies outside what is
/// handled; `other` where none of them does.
fn outside(value: u32, unhandled: u32, fields: &[(u32, Refusal)], other: Refusal) -> Refusal {
    fields
        .iter()
        .find(|(mask, _)| value & unhandled & mask != 0)
        .map_or(other, |&(_, why)| why)
}

// The compute packet.
const C_THREADS: usize = 0x0c;
const C_FLAGS: usize = 0x12;
const C_WAVE32: u16 = 1 << 4;
const C_RSRC1: usize = 0x14;
const C_RSRC2: usize = 0x18;

// The graphics packet: register values at fixed offsets, no register numbers.
const G_FIXED_SIZE: usize = 0x28;
const G_SECOND_SIZE: usize = 0x2a;
const G_FIXED: u16 = 0x11c;
const G_SECOND: usize = 0x138;
const G_SECOND_HEAD: usize = 0x38;
const G_TARGET_INFO: usize = 12;
const G_RSRC1_VS: usize = 0x38;
const G_RSRC2_VS: usize = 0x3c;
const G_RSRC1_PS: usize = 0x4c;
const G_RSRC2_PS: usize = 0x50;
const G_PS_INPUT_ADDR: usize = 0x58;
const G_PS_IN_CONTROL: usize = 0x5c;
const G_Z_FORMAT: usize = 0x60;
const G_DB_SHADER_CONTROL: usize = 0x68;
const G_COL_FORMAT: usize = 0x70;
const G_CB_COLOR_CONTROL: usize = 0x7c;
const G_VS_OUT_CONFIG: usize = 0x84;
const G_POS_FORMAT: usize = 0x90;
const G_VS_OUT_CNTL: usize = 0x98;
const G_CLIP_CNTL: usize = 0x9c;
const G_SU_SC_MODE_CNTL: usize = 0xa0;
const G_DEPTH_BIAS: usize = 0xac;
const G_DEPTH_CONTROL: usize = 0xb8;
const G_STENCIL_CONTROL: usize = 0xbc;
const G_STENCILREFMASK: usize = 0xc0;
const G_UNKNOWN: usize = 0xc8;
const G_TARGET_MASK: usize = 0xcc;
const G_BLEND: usize = 0xd0;
const G_INPUT_CNTL: usize = 0x170;

// The state piece.
const S_TARGETS: usize = 0x10;
const S_SAMPLE_MASK: usize = 0x1c;
const S_DEPTH: usize = 0x24;
const S_COUNT: usize = 0x25;
const S_TOPOLOGY: usize = 0x26;
const S_SAMPLES: usize = 0x28;
const S_BLOCK_SIZE: usize = 0x38;
const S_BLOCK: usize = 0x4c;

// The metadata piece: (tag, where its records start, code bytes uncounted).
const COMPUTE_METADATA: (u32, usize, usize) = (0x403, 0x18, 0);
const GRAPHICS_METADATA: (u32, usize, usize) = (2, 0x10, 0x28);
const RECORD: usize = 32;

/// Header size of the compact part, shared with the pipeline builder.
pub const COMPACT_HEADER: usize = 0x18;
const HEAD_FULL: usize = 0x30;
const COMPUTE: u8 = 0;
const VERTEX: u8 = 1;
const PIXEL: u8 = 2;
const WAVE32: u8 = 1;
const ELEMENT: usize = 48;
const NAME: usize = 32;
const MAX_ELEMENTS: usize = 16;

/// `SPI_PS_IN_CONTROL.PS_W32_EN`.
const PS_W32_EN: u32 = 1 << 15;
/// `SPI_PS_INPUT_CNTL.OFFSET` of an input that is a constant.
const CONSTANT_OFFSET: u32 = 0x20;
/// Fields of `DB_SHADER_CONTROL` whose meaning on the host is known.
const DB_HANDLED: u32 = 0x1 | 0x30 | 0x40 | 0x1000 | 0x6000 | 0x8000;
/// Fields of `SPI_PS_INPUT_CNTL` that are not handled.
const INPUT_CNTL_FIELDS: [(u32, Refusal); 11] = [
    (0x20, "SPI_PS_INPUT_CNTL OFFSET (bits 0-5) of 0x21 or more"),
    (
        1 << 10,
        "SPI_PS_INPUT_CNTL FLAT_SHADE (bit 10) with the constant offset",
    ),
    (
        0x300,
        "SPI_PS_INPUT_CNTL DEFAULT_VAL (bits 8-9) with a parameter offset",
    ),
    (1 << 11, "SPI_PS_INPUT_CNTL ROTATE_PC_PTR (bit 11)"),
    (1 << 12, "SPI_PS_INPUT_CNTL PRIM_ATTR (bit 12)"),
    (0x1_e000, "SPI_PS_INPUT_CNTL CYL_WRAP (bits 13-16)"),
    (1 << 17, "SPI_PS_INPUT_CNTL PT_SPRITE_TEX (bit 17)"),
    (1 << 18, "SPI_PS_INPUT_CNTL DUP (bit 18)"),
    (1 << 19, "SPI_PS_INPUT_CNTL FP16_INTERP_MODE (bit 19)"),
    (
        0x00f0_0000,
        "SPI_PS_INPUT_CNTL second attribute defaults (bits 20-23)",
    ),
    (
        0x0300_0000,
        "SPI_PS_INPUT_CNTL ATTR0_VALID and ATTR1_VALID (bits 24-25)",
    ),
];

/// `PA_CL_VS_OUT_CNTL` bits the vertex lowering can place.
const CL_CLIP_DIST_ENA: u32 = 0xff;
const CL_CCDIST0_VEC: u32 = 1 << 22;
const CL_CCDIST1_VEC: u32 = 1 << 23;

/// DXGI formats of the input elements whose fetch is known, as (bytes,
/// channels).
pub(crate) fn element_shape(format: u32) -> Option<(u32, u8)> {
    match format {
        2 => Some((16, 4)),
        6 => Some((12, 3)),
        16 => Some((8, 2)),
        41 => Some((4, 1)),
        28 => Some((4, 4)),
        _ => None,
    }
}

/// What a render target takes from a pixel program's exports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetKind {
    Float,
    Uint,
    Sint,
}

/// The host output type a render target's DXGI format wants.
pub fn target_kind(format: u8) -> TargetKind {
    match format {
        3 | 7 | 12 | 17 | 25 | 30 | 36 | 42 | 50 | 57 | 62 => TargetKind::Uint,
        4 | 8 | 14 | 18 | 32 | 38 | 43 | 52 | 59 | 64 => TargetKind::Sint,
        _ => TargetKind::Float,
    }
}

fn word(data: &[u8], at: usize) -> u32 {
    u32_at(data, at).unwrap_or(0)
}

fn byte(data: &[u8], at: usize) -> u8 {
    data.get(at).copied().unwrap_or(0)
}

fn vgprs(rsrc1: u32, wave32: bool) -> u16 {
    (((rsrc1 & 0x3f) + 1) * if wave32 { 8 } else { 4 }).min(256) as u16
}

/// How many clip distances a vertex program exports after its position.
fn clip_distances(pos_format: u32, out_cntl: u32) -> Result<u8, Refusal> {
    if pos_format & 0xf != 4 {
        return Err("SPI_SHADER_POS_FORMAT POS0_EXPORT_FORMAT other than 4COMP (4)");
    }
    let rest = out_cntl & !(CL_CLIP_DIST_ENA | CL_CCDIST0_VEC | CL_CCDIST1_VEC);
    if rest != 0 {
        return Err(outside(
            out_cntl,
            rest,
            &[
                (
                    0xff00,
                    "PA_CL_VS_OUT_CNTL CULL_DIST_ENA_0..7 (bits 8-15): the channel of a cull distance is not settled",
                ),
                (
                    0x1f_0000,
                    "PA_CL_VS_OUT_CNTL USE_VTX_POINT_SIZE, EDGE_FLAG, RENDER_TARGET_INDX, VIEWPORT_INDX or KILL_FLAG (bits 16-20)",
                ),
                (1 << 21, "PA_CL_VS_OUT_CNTL VS_OUT_MISC_VEC_ENA (bit 21)"),
                (
                    1 << 24,
                    "PA_CL_VS_OUT_CNTL VS_OUT_MISC_SIDE_BUS_ENA (bit 24)",
                ),
            ],
            "PA_CL_VS_OUT_CNTL bits above bit 24",
        ));
    }
    let clip = out_cntl & CL_CLIP_DIST_ENA;
    if clip & (clip + 1) != 0 {
        return Err("PA_CL_VS_OUT_CNTL CLIP_DIST_ENA_0..7 that do not count up from 0");
    }
    let vectors = [clip & 0xf != 0, clip & 0xf0 != 0];
    let enabled = (
        out_cntl & CL_CCDIST0_VEC != 0,
        out_cntl & CL_CCDIST1_VEC != 0,
    );
    if enabled != (vectors[0], vectors[1]) {
        return Err(
            "PA_CL_VS_OUT_CNTL VS_OUT_CCDIST0_VEC_ENA or _CCDIST1_VEC_ENA that disagree with CLIP_DIST_ENA",
        );
    }
    let wanted = 4 | (u32::from(vectors[0]) * 0x40) | (u32::from(vectors[1]) * 0x400);
    if pos_format != wanted {
        return Err("SPI_SHADER_POS_FORMAT that disagrees with PA_CL_VS_OUT_CNTL");
    }
    Ok(clip.count_ones() as u8)
}

/// One element of the input layout a vertex program fetches itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Element {
    /// A plain semantic name: letters, digits and underscores.
    pub name: String,
    pub format: u32,
    pub offset: u32,
}

/// The fixed-function registers of a graphics packet, as stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Registers {
    pub cb_color_control: u32,
    pub pa_cl_clip_cntl: u32,
    pub pa_su_sc_mode_cntl: u32,
    pub db_depth_control: u32,
    pub db_stencil_control: u32,
    pub db_stencilrefmask: u32,
    pub db_stencilrefmask_bf: u32,
    pub cb_target_mask: u32,
    pub cb_blend_control: [u32; 8],
}

/// A pixel program's part of a graphics packet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pixel {
    pub vgprs: u16,
    pub wave32: bool,
    pub user_sgprs: u32,
    pub input_addr: u32,
    pub db_shader_control: u32,
    pub col_format: u32,
    /// `SPI_PS_INPUT_CNTL` of each interpolant.
    pub controls: Vec<u32>,
}

/// A graphics pipeline's packet and state piece, read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Graphics {
    pub registers: Registers,
    /// DXGI formats of the render targets, `targets` of them.
    pub target_formats: [u8; 8],
    pub targets: u8,
    pub depth_format: u8,
    /// 3 triangles, 19 the console's rectangles.
    pub topology: u8,
    pub elements: Vec<Element>,
    pub vertex_vgprs: u16,
    pub vertex_user_sgprs: u32,
    /// `exp param<n>` of the vertex program, n below this.
    pub params: u32,
    pub clips: u8,
    pub pixel: Option<Pixel>,
}

impl Graphics {
    /// Reads a graphics packet and its state piece; `pixel` says whether the
    /// description has a pixel stage. Refuses every value whose meaning for
    /// a translated program is not known.
    pub fn parse(packet: &[u8], state: &[u8], pixel: bool) -> Result<Graphics, Refusal> {
        let second = usize::from(dxbc_u16(packet, G_SECOND_SIZE).unwrap_or(0));
        if packet.len() > MAX_PACKET
            || packet.len() < G_INPUT_CNTL + G_TARGET_INFO
            || dxbc_u16(packet, G_FIXED_SIZE) != Ok(G_FIXED)
            || packet.len() != G_SECOND + second
        {
            return Err("a graphics packet of an unknown shape");
        }
        let controls = second - G_SECOND_HEAD - G_TARGET_INFO;
        if !controls.is_multiple_of(4) {
            return Err("a graphics packet of an unknown shape");
        }
        let out = word(packet, G_VS_OUT_CONFIG);
        let params = match out {
            0x80 => 0,
            _ if out & !0x3e == 0 => (out >> 1 & 0x1f) + 1,
            _ => return Err("SPI_VS_OUT_CONFIG bits that are not handled"),
        };
        let clips = clip_distances(word(packet, G_POS_FORMAT), word(packet, G_VS_OUT_CNTL))?;
        // Words no call of this method had set, named so a refusal says
        // which one carried a value.
        for i in 0..3 {
            if word(packet, G_DEPTH_BIAS + 4 * i) != 0 {
                return Err([
                    "a graphics packet with a value at +0xac, where depth bias was guessed",
                    "a graphics packet with a value at +0xb0, where depth bias was guessed",
                    "a graphics packet with a value at +0xb4, where depth bias was guessed",
                ][i]);
            }
        }
        if word(packet, G_UNKNOWN) != 0 {
            return Err("a graphics packet with a value at +0xc8, a word not identified");
        }
        let pixel = if pixel {
            if word(packet, G_RSRC1_PS) == 0 {
                return Err("a pixel stage whose packet has none");
            }
            let control = word(packet, G_PS_IN_CONTROL);
            let interpolants = (control & 0x3f) as usize;
            let handled = 0x3f | PS_W32_EN;
            if control & !handled != 0 {
                return Err(outside(
                    control,
                    !handled,
                    &[
                        (1 << 6, "SPI_PS_IN_CONTROL PARAM_GEN (bit 6)"),
                        (1 << 7, "SPI_PS_IN_CONTROL OFFCHIP_PARAM_EN (bit 7)"),
                        (1 << 8, "SPI_PS_IN_CONTROL LATE_PC_DEALLOC (bit 8)"),
                        (0x3e00, "SPI_PS_IN_CONTROL NUM_PRIM_INTERP (bits 9-13)"),
                        (1 << 14, "SPI_PS_IN_CONTROL BC_OPTIMIZE_DISABLE (bit 14)"),
                    ],
                    "SPI_PS_IN_CONTROL bits above bit 15",
                ));
            }
            if interpolants > controls / 4 {
                return Err(
                    "SPI_PS_IN_CONTROL NUM_INTERP counts more inputs than the packet has controls",
                );
            }
            let wave32 = control & PS_W32_EN != 0;
            let controls: Vec<u32> = (0..interpolants)
                .map(|k| word(packet, G_INPUT_CNTL + 4 * k))
                .collect();
            for &c in &controls {
                if c & 0x3f == CONSTANT_OFFSET {
                    if c & !(0x3f | 0x300) != 0 {
                        return Err(outside(
                            c,
                            !(0x3f | 0x300),
                            &INPUT_CNTL_FIELDS,
                            "SPI_PS_INPUT_CNTL bits outside its documented fields",
                        ));
                    }
                    continue;
                }
                if c & !0x41f != 0 {
                    return Err(outside(
                        c,
                        !0x41f,
                        &INPUT_CNTL_FIELDS,
                        "SPI_PS_INPUT_CNTL bits outside its documented fields",
                    ));
                }
                if c & 0x1f >= params {
                    return Err(
                        "SPI_PS_INPUT_CNTL OFFSET names a parameter the vertex program does not export",
                    );
                }
            }
            let is_param = |c: &u32| c & 0x3f != CONSTANT_OFFSET;
            for a in controls.iter().filter(|c| is_param(c)) {
                if controls
                    .iter()
                    .filter(|c| is_param(c))
                    .any(|b| a & 0x1f == b & 0x1f && a != b)
                {
                    return Err("a vertex parameter read both flat and interpolated");
                }
            }
            let db = word(packet, G_DB_SHADER_CONTROL);
            if db & !DB_HANDLED != 0 {
                return Err(outside(
                    db,
                    !DB_HANDLED,
                    &[
                        (
                            1 << 1,
                            "DB_SHADER_CONTROL STENCIL_TEST_VAL_EXPORT_ENABLE (bit 1)",
                        ),
                        (
                            1 << 2,
                            "DB_SHADER_CONTROL STENCIL_OP_VAL_EXPORT_ENABLE (bit 2)",
                        ),
                        (1 << 3, "DB_SHADER_CONTROL bit 3, which has no field"),
                        (1 << 7, "DB_SHADER_CONTROL COVERAGE_TO_MASK_ENABLE (bit 7)"),
                        (1 << 8, "DB_SHADER_CONTROL MASK_EXPORT_ENABLE (bit 8)"),
                        (1 << 9, "DB_SHADER_CONTROL EXEC_ON_HIER_FAIL (bit 9)"),
                        (1 << 10, "DB_SHADER_CONTROL EXEC_ON_NOOP (bit 10)"),
                        (1 << 11, "DB_SHADER_CONTROL ALPHA_TO_MASK_DISABLE (bit 11)"),
                        (
                            1 << 16,
                            "DB_SHADER_CONTROL PRIMITIVE_ORDERED_PIXEL_SHADER (bit 16)",
                        ),
                        (1 << 17, "DB_SHADER_CONTROL EXEC_IF_OVERLAPPED (bit 17)"),
                        (
                            0x70_0000,
                            "DB_SHADER_CONTROL POPS_OVERLAP_NUM_SAMPLES (bits 20-22)",
                        ),
                        (
                            1 << 23,
                            "DB_SHADER_CONTROL PRE_SHADER_DEPTH_COVERAGE_ENABLE (bit 23)",
                        ),
                    ],
                    "DB_SHADER_CONTROL bits in a gap between its fields",
                ));
            }
            let conservative = db >> 13 & 3;
            if conservative == 3 {
                return Err("DB_SHADER_CONTROL CONSERVATIVE_Z_EXPORT (bits 13-14) of 3, reserved");
            }
            if conservative != 0 && db & 1 == 0 {
                return Err(
                    "DB_SHADER_CONTROL CONSERVATIVE_Z_EXPORT (bits 13-14) without Z_EXPORT_ENABLE (bit 0)",
                );
            }
            if word(packet, G_Z_FORMAT) != db & 1 {
                return Err(
                    "SPI_SHADER_Z_FORMAT other than 32_R with Z_EXPORT_ENABLE, or 32_R without it",
                );
            }
            Some(Pixel {
                vgprs: vgprs(word(packet, G_RSRC1_PS), wave32),
                wave32,
                user_sgprs: word(packet, G_RSRC2_PS) >> 1 & 0x1f,
                input_addr: word(packet, G_PS_INPUT_ADDR),
                db_shader_control: db,
                col_format: word(packet, G_COL_FORMAT),
                controls,
            })
        } else {
            if word(packet, G_RSRC1_PS) != 0 {
                return Err("a packet for a pixel stage the description lacks");
            }
            None
        };

        let block = word(state, S_BLOCK_SIZE) as usize;
        if state.len() > MAX_STATE
            || state.len() < S_BLOCK + 4
            || block < 4
            || state.len() != (S_BLOCK + block).next_multiple_of(4)
        {
            return Err("a state piece of an unknown shape");
        }
        let targets = byte(state, S_COUNT);
        let mut target_formats = [0u8; 8];
        target_formats.copy_from_slice(&state[S_TARGETS..S_TARGETS + 8]);
        if targets > 8
            || target_formats
                .iter()
                .enumerate()
                .any(|(i, &f)| (f != 0) != (i < usize::from(targets)))
        {
            return Err("a state piece whose render targets disagree with their count");
        }
        if word(state, S_SAMPLES) != 1 || word(state, S_SAMPLE_MASK) != u32::MAX {
            return Err("a multisampled pipeline, or one with a sample mask");
        }
        let topology = byte(state, S_TOPOLOGY);
        if !matches!(topology, 3 | 19) {
            return Err("a primitive topology type other than triangles and rectangles");
        }
        if let Some(p) = &pixel {
            for n in 0..8 {
                let kind = if n < usize::from(targets) {
                    target_kind(target_formats[n])
                } else {
                    TargetKind::Float
                };
                match (p.col_format >> (4 * n) & 0xf, kind) {
                    (0..=3 | 9, _) | (4, TargetKind::Float) => {}
                    (4, _) => {
                        return Err(
                            "SPI_SHADER_COL_FORMAT FP16_ABGR (4) for an integer render target",
                        );
                    }
                    (5, _) => return Err("SPI_SHADER_COL_FORMAT UNORM16_ABGR (5)"),
                    (6, _) => return Err("SPI_SHADER_COL_FORMAT SNORM16_ABGR (6)"),
                    (7, TargetKind::Uint) | (8, TargetKind::Sint) => {}
                    (7, _) => {
                        return Err(
                            "SPI_SHADER_COL_FORMAT UINT16_ABGR (7) for a target that is not unsigned",
                        );
                    }
                    (8, _) => {
                        return Err(
                            "SPI_SHADER_COL_FORMAT SINT16_ABGR (8) for a target that is not signed",
                        );
                    }
                    _ => return Err("SPI_SHADER_COL_FORMAT of 10 or more, which has no format"),
                }
            }
        }
        let layout = &state[S_BLOCK..S_BLOCK + block];
        let count = word(layout, 0) as usize;
        if count > MAX_ELEMENTS {
            return Err("an input layout with an implausible element count");
        }
        let mut elements = Vec::with_capacity(count);
        let mut at = 4;
        for _ in 0..count {
            const BAD: Refusal = "an input layout that does not parse";
            let len = u32_at(layout, at).map_err(|_| BAD)? as usize;
            let name = layout
                .get(at + 4..(at + 4).saturating_add(len))
                .ok_or(BAD)?;
            let Some((&0, name)) = name.split_last() else {
                return Err(BAD);
            };
            if name.is_empty()
                || name.len() >= NAME
                || !name.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_')
                || name.last().is_some_and(u8::is_ascii_digit)
                || name[..name.len().min(3)].eq_ignore_ascii_case(b"SV_")
            {
                return Err("an input element with a name that is not a plain semantic");
            }
            at += 4 + len;
            let w: [u32; 6] = match layout.get(at..at + 24) {
                Some(w) => std::array::from_fn(|i| word(w, 4 * i)),
                None => return Err(BAD),
            };
            at += 24;
            // The other words sit where a host's element description would
            // have its semantic index, slot, class and step rate; none was
            // set in a call this layout came from.
            for (at, why) in [
                (
                    0,
                    "an input element with a value in word 0 (the semantic index, by a guess)",
                ),
                (
                    2,
                    "an input element with a value in word 2 (the slot, by a guess)",
                ),
                (
                    4,
                    "an input element with a value in word 4 (the class, by a guess)",
                ),
                (
                    5,
                    "an input element with a value in word 5 (the step rate, by a guess)",
                ),
            ] {
                if w[at] != 0 {
                    return Err(why);
                }
            }
            if w[3] > 0x800 {
                return Err("an input element at an implausible byte offset");
            }
            elements.push(Element {
                name: String::from_utf8_lossy(name).into_owned(),
                format: w[1],
                offset: w[3],
            });
        }
        if at != block {
            return Err("an input layout that does not fill its block");
        }
        Ok(Graphics {
            registers: Registers {
                cb_color_control: word(packet, G_CB_COLOR_CONTROL),
                pa_cl_clip_cntl: word(packet, G_CLIP_CNTL),
                pa_su_sc_mode_cntl: word(packet, G_SU_SC_MODE_CNTL),
                db_depth_control: word(packet, G_DEPTH_CONTROL),
                db_stencil_control: word(packet, G_STENCIL_CONTROL),
                db_stencilrefmask: word(packet, G_STENCILREFMASK),
                db_stencilrefmask_bf: word(packet, G_STENCILREFMASK + 4),
                cb_target_mask: word(packet, G_TARGET_MASK),
                cb_blend_control: std::array::from_fn(|i| word(packet, G_BLEND + 4 * i)),
            },
            target_formats,
            targets,
            depth_format: byte(state, S_DEPTH),
            topology,
            elements,
            vertex_vgprs: vgprs(word(packet, G_RSRC1_VS), false),
            vertex_user_sgprs: word(packet, G_RSRC2_VS) >> 1 & 0x1f,
            params,
            clips,
            pixel,
        })
    }

    /// The registers that were judged, as `name=value` for a log line. No
    /// value is kept: this says what a later change would have to cover.
    pub fn describe(packet: &[u8], state: &[u8]) -> String {
        use std::fmt::Write;
        let mut out = String::new();
        let mut note = |name: &str, at: usize, from: &[u8]| {
            match u32_at(from, at) {
                Ok(v) => write!(out, "{name}={v:#x} "),
                Err(_) => write!(out, "{name}=none "),
            }
            .ok();
        };
        for (name, at) in [
            ("SPI_PS_IN_CONTROL", G_PS_IN_CONTROL),
            ("SPI_PS_INPUT_ADDR", G_PS_INPUT_ADDR),
            ("DB_SHADER_CONTROL", G_DB_SHADER_CONTROL),
            ("SPI_SHADER_Z_FORMAT", G_Z_FORMAT),
            ("SPI_SHADER_COL_FORMAT", G_COL_FORMAT),
            ("CB_COLOR_CONTROL", G_CB_COLOR_CONTROL),
            ("SPI_VS_OUT_CONFIG", G_VS_OUT_CONFIG),
            ("SPI_SHADER_POS_FORMAT", G_POS_FORMAT),
            ("PA_CL_VS_OUT_CNTL", G_VS_OUT_CNTL),
            ("+0xac", G_DEPTH_BIAS),
            ("+0xb0", G_DEPTH_BIAS + 4),
            ("+0xb4", G_DEPTH_BIAS + 8),
            ("+0xc8", G_UNKNOWN),
        ] {
            note(name, at, packet);
        }
        let count = (u32_at(packet, G_PS_IN_CONTROL).unwrap_or(0) & 0x3f).min(8) as usize;
        for k in 0..count {
            note(&format!("SPI_PS_INPUT_CNTL_{k}"), G_INPUT_CNTL + 4 * k, packet);
        }
        let byte = |at: usize| state.get(at).map_or_else(|| "none".into(), |b| b.to_string());
        write!(
            out,
            "depth_format={} targets={} formats={:?}",
            byte(S_DEPTH),
            byte(S_COUNT),
            state.get(S_TARGETS..S_TARGETS + 8).unwrap_or(&[])
        )
        .ok();
        out
    }

    /// Whether the description has a pixel stage.
    pub fn has_pixel(&self) -> bool {
        self.pixel.is_some()
    }

    /// Bit per vertex parameter the pixel program reads flat.
    fn flat(&self) -> u32 {
        self.pixel
            .iter()
            .flat_map(|p| &p.controls)
            .filter(|&&c| c & 0x3f != CONSTANT_OFFSET && c & 0x400 != 0)
            .fold(0, |m, &c| m | 1 << (c & 0x1f))
    }

    /// The stage extra of a vertex part: each element's name and its semantic
    /// index, format, slot and byte offset, in 48 bytes.
    pub fn vertex_extra(&self) -> Vec<u8> {
        let mut extra = vec![0u8; ELEMENT * self.elements.len()];
        for (e, to) in self.elements.iter().zip(extra.chunks_exact_mut(ELEMENT)) {
            to[..e.name.len()].copy_from_slice(e.name.as_bytes());
            for (i, v) in [0, e.format, 0, e.offset].into_iter().enumerate() {
                to[NAME + 4 * i..NAME + 4 * i + 4].copy_from_slice(&v.to_le_bytes());
            }
        }
        extra
    }

    /// The stage extra of a pixel part: the input controls as stored.
    pub fn pixel_extra(&self) -> Vec<u8> {
        self.pixel
            .iter()
            .flat_map(|p| &p.controls)
            .flat_map(|c| c.to_le_bytes())
            .collect()
    }

    /// The derived header values of a vertex program.
    pub fn vertex_head(&self) -> Head {
        Head {
            stage: VERTEX,
            flags: 0,
            vgprs: self.vertex_vgprs,
            user_sgprs: self.vertex_user_sgprs,
            words: [self.params, self.flat(), self.elements.len() as u32, 0, 0],
        }
    }

    /// The derived header values of a pixel program.
    pub fn pixel_head(&self) -> Result<Head, Refusal> {
        let p = self
            .pixel
            .as_ref()
            .ok_or("a pixel stage whose packet has none")?;
        Ok(Head {
            stage: PIXEL,
            flags: if p.wave32 { WAVE32 } else { 0 },
            vgprs: p.vgprs,
            user_sgprs: p.user_sgprs,
            words: [
                p.input_addr,
                p.db_shader_control,
                p.col_format,
                self.params,
                p.controls.len() as u32,
            ],
        })
    }

    /// The container of the vertex program, with room for its two pieces.
    /// Parameters travel as `TEXCOORD<n>`; the position follows them and the
    /// clip distances follow the position, four to a row.
    pub fn vertex(&self, code: usize, metadata: usize) -> Result<Draft, Refusal> {
        sizes(code, metadata)?;
        let extra = self.vertex_extra();
        let inputs: Vec<Row> = self
            .elements
            .iter()
            .enumerate()
            .filter_map(|(i, e)| {
                let (_, channels) = element_shape(e.format)?;
                Some(Row {
                    name: &e.name,
                    index: 0,
                    system: 0,
                    component: 3,
                    register: i as u32,
                    mask: (1 << channels) - 1,
                })
            })
            .collect();
        let mut outputs: Vec<Row> = (0..self.params)
            .map(|p| Row {
                name: "TEXCOORD",
                index: p,
                system: 0,
                // A flat parameter travels as an integer so the bits the
                // vertex program exported arrive unchanged.
                component: if self.flat() >> p & 1 != 0 { 1 } else { 3 },
                register: p,
                mask: 0xf,
            })
            .collect();
        outputs.push(Row {
            name: "SV_Position",
            index: 0,
            system: 1,
            component: 3,
            register: self.params,
            mask: 0xf,
        });
        for v in 0..u32::from(self.clips).div_ceil(4) {
            let left = u32::from(self.clips) - 4 * v;
            outputs.push(Row {
                name: "SV_ClipDistance",
                index: v,
                system: 2,
                component: 3,
                register: self.params + 1 + v,
                mask: ((1u32 << left.min(4)) - 1) as u8,
            });
        }
        Ok(draft(
            &self.vertex_head(),
            &extra,
            code,
            metadata,
            Some([&inputs, &outputs]),
        ))
    }

    /// The container of the pixel program, with room for its two pieces.
    /// System inputs the packet enables get rows beside the parameters, and
    /// each render target's export gets a row of its own type.
    pub fn pixel(&self, code: usize, metadata: usize) -> Result<Draft, Refusal> {
        let p = self.pixel.as_ref().ok_or("a pixel stage whose packet has none")?;
        sizes(code, metadata)?;
        let mut read: Vec<u32> = p
            .controls
            .iter()
            .filter(|&&c| c & 0x3f != CONSTANT_OFFSET)
            .map(|c| c & 0x1f)
            .collect();
        read.sort_unstable();
        read.dedup();
        let mut inputs: Vec<Row> = read
            .into_iter()
            .map(|p| Row {
                name: "TEXCOORD",
                index: p,
                system: 0,
                component: if self.flat() >> p & 1 != 0 { 1 } else { 3 },
                register: p,
                mask: 0xf,
            })
            .collect();
        // Bit 15 is the fixed-point position, made from the position's x and
        // y, so it brings the position row as well.
        if p.input_addr & 0x8f00 != 0 {
            inputs.push(Row {
                name: "SV_Position",
                index: 0,
                system: 1,
                component: 3,
                register: self.params,
                mask: 0xf,
            });
        }
        if p.input_addr & 0x1000 != 0 {
            inputs.push(Row {
                name: "SV_IsFrontFace",
                index: 0,
                system: 9,
                component: 1,
                register: self.params + 1,
                mask: 1,
            });
        }
        let mut outputs = Vec::new();
        for n in 0..8usize {
            let kind = if n < usize::from(self.targets) {
                target_kind(self.target_formats[n])
            } else {
                TargetKind::Float
            };
            let component = match (p.col_format >> (4 * n) & 0xf, kind) {
                (0, _) => continue,
                (4, _) => 6,
                (7, _) => 4,
                (8, _) => 5,
                (_, TargetKind::Float) => 3,
                (_, TargetKind::Uint) => 1,
                (_, TargetKind::Sint) => 2,
            };
            outputs.push(Row {
                name: "SV_Target",
                index: n as u32,
                system: 64,
                component,
                register: n as u32,
                mask: 0xf,
            });
        }
        if p.db_shader_control & 1 != 0 {
            let system = match p.db_shader_control >> 13 & 3 {
                1 => 68,
                2 => 67,
                _ => 65,
            };
            outputs.push(Row {
                name: "SV_Depth",
                index: 0,
                system,
                component: 3,
                register: u32::MAX,
                mask: 1,
            });
        }
        Ok(draft(
            &self.pixel_head()?,
            &self.pixel_extra(),
            code,
            metadata,
            Some([&inputs, &outputs]),
        ))
    }
}

/// A stage's container, whole but for the code and metadata the caller reads
/// into `bytes[code]` and `bytes[metadata]`. [`check`] then says whether the
/// two pieces agree.
#[derive(Debug)]
pub struct Draft {
    pub bytes: Vec<u8>,
    pub code: Range<usize>,
    pub metadata: Range<usize>,
}

/// One row of an `ISG1` or `OSG1` part. The pieces name no semantics, so a
/// parameter is `TEXCOORD<n>` on both sides and the system rows come from the
/// packet's export registers.
struct Row<'a> {
    name: &'a str,
    index: u32,
    /// `D3D_NAME` (1 position, 2 clip distance, 9 front face, 64 target,
    /// 65 depth, 67/68 conservative depth).
    system: u32,
    /// `D3D_REGISTER_COMPONENT_TYPE` (1 uint, 2 sint, 3 float).
    component: u32,
    register: u32,
    mask: u8,
}

/// `ISG1`/`OSG1`: a count, the rows' offset, 32-byte rows, then the names.
fn signature(rows: &[Row]) -> Vec<u8> {
    let mut names = 8 + 32 * rows.len();
    let mut out = Vec::with_capacity(names + rows.iter().map(|r| r.name.len() + 1).sum::<usize>());
    out.extend_from_slice(&(rows.len() as u32).to_le_bytes());
    out.extend_from_slice(&8u32.to_le_bytes());
    for r in rows {
        for v in [0, names as u32, r.index, r.system, r.component, r.register] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(&[r.mask, 0, 0, 0]);
        out.extend_from_slice(&0u32.to_le_bytes());
        names += r.name.len() + 1;
    }
    for r in rows {
        out.extend_from_slice(r.name.as_bytes());
        out.push(0);
    }
    out
}

/// Whether two lengths can be a code piece and a metadata piece.
fn sizes(code: usize, metadata: usize) -> Result<(), Refusal> {
    if code == 0 || !code.is_multiple_of(4) || code > MAX_CODE {
        return Err("a code piece that is empty, not whole dwords or implausibly long");
    }
    if metadata < GRAPHICS_METADATA.1 + RECORD
        || metadata > MAX_METADATA
        || !(metadata - GRAPHICS_METADATA.1).is_multiple_of(RECORD)
    {
        return Err("a metadata piece that is not a header and whole records");
    }
    Ok(())
}

/// The container of a stage: a part of ours with `head` and `extra` written
/// and room for the two pieces, then the stages' signatures. The reader of
/// the part derives the same register values from either layout.
fn draft(
    head: &Head,
    extra: &[u8],
    code: usize,
    metadata: usize,
    signatures: Option<[&[Row]; 2]>,
) -> Draft {
    let sigs = signatures.map(|[i, o]| [signature(i), signature(o)]);
    let part = HEAD_FULL + extra.len() + code + metadata;
    let mut parts = vec![(FourCC(*b"VPP1"), part)];
    if let Some([i, o]) = &sigs {
        parts.push((FourCC(*b"ISG1"), i.len()));
        parts.push((FourCC(*b"OSG1"), o.len()));
    }
    let table = 0x20 + 4 * parts.len();
    let total = table + parts.iter().map(|(_, n)| 8 + n).sum::<usize>();
    let mut bytes = vec![0u8; total];
    bytes[..4].copy_from_slice(b"DXBC");
    // (the digest stays zero: it names no shader anyone listed)
    bytes[0x14..0x16].copy_from_slice(&1u16.to_le_bytes());
    bytes[0x18..0x1c].copy_from_slice(&(total as u32).to_le_bytes());
    bytes[0x1c..0x20].copy_from_slice(&(parts.len() as u32).to_le_bytes());
    let mut at = table;
    let mut data = Vec::with_capacity(parts.len());
    for (i, (fourcc, n)) in parts.iter().enumerate() {
        bytes[0x20 + 4 * i..0x24 + 4 * i].copy_from_slice(&(at as u32).to_le_bytes());
        bytes[at..at + 4].copy_from_slice(&fourcc.0);
        bytes[at + 4..at + 8].copy_from_slice(&(*n as u32).to_le_bytes());
        data.push(at + 8);
        at += 8 + n;
    }
    let p = data[0];
    bytes[p..p + 4].copy_from_slice(MAGIC);
    bytes[p + 4] = head.stage;
    bytes[p + 5] = head.flags;
    bytes[p + 6..p + 8].copy_from_slice(&head.vgprs.to_le_bytes());
    bytes[p + 8..p + 12].copy_from_slice(&head.user_sgprs.to_le_bytes());
    for (i, w) in head.words.iter().enumerate() {
        bytes[p + 12 + 4 * i..p + 16 + 4 * i].copy_from_slice(&w.to_le_bytes());
    }
    for (i, n) in [extra.len(), code, metadata, 0].into_iter().enumerate() {
        bytes[p + 0x20 + 4 * i..p + 0x24 + 4 * i].copy_from_slice(&(n as u32).to_le_bytes());
    }
    let code_at = p + HEAD_FULL + extra.len();
    bytes[p + HEAD_FULL..code_at].copy_from_slice(extra);
    if let Some(sigs) = &sigs {
        for (sig, &at) in sigs.iter().zip(&data[1..]) {
            bytes[at..at + sig.len()].copy_from_slice(sig);
        }
    }
    Draft {
        bytes,
        code: code_at..code_at + code,
        metadata: code_at + code..code_at + code + metadata,
    }
}

/// The register values a stage's translation depends on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Head {
    pub stage: u8,
    pub flags: u8,
    pub vgprs: u16,
    pub user_sgprs: u32,
    pub words: [u32; 5],
}

/// Parse the thread-group sides, wave size and resource registers of a
/// compute packet. The product is taken in 64 bits: three 16-bit sides can
/// wrap a 32-bit multiplication.
pub fn parse_compute_packet(packet: &[u8]) -> Result<(Head, Vec<u8>), Refusal> {
    if packet.len() != COMPUTE_PACKET {
        return Err("a compute packet that is not 0x1c bytes long");
    }
    let threads: [u32; 3] =
        std::array::from_fn(|i| dxbc_u16(packet, C_THREADS + 2 * i).map_or(0, u32::from));
    let total: u64 = threads.iter().map(|&n| u64::from(n)).product();
    let limits = [1024, 1024, 64];
    if threads
        .iter()
        .zip(limits)
        .any(|(&n, max)| n == 0 || n > max)
        || total > 1024
    {
        return Err("a compute packet with an implausible thread-group size");
    }
    let wave32 = dxbc_u16(packet, C_FLAGS).unwrap_or(0) & C_WAVE32 != 0;
    let rsrc2 = word(packet, C_RSRC2);
    Ok((
        Head {
            stage: COMPUTE,
            flags: if wave32 { WAVE32 } else { 0 },
            vgprs: vgprs(word(packet, C_RSRC1), wave32),
            user_sgprs: rsrc2 >> 1 & 0x1f,
            words: [rsrc2, threads[0], threads[1], threads[2], 0],
        },
        Vec::new(),
    ))
}

/// The header and stage extra of a part, whichever of the two layouts it
/// holds. The compact one derives the values from the packet and state.
fn header(part: &[u8]) -> Result<(Head, Vec<u8>, &[u8], &[u8]), ShaderError> {
    const SHORT: ShaderError = Malformed("a part made from pieces is cut short");
    if part.get(..4) != Some(&MAGIC[..]) {
        return Err(Malformed("not a part made from pieces"));
    }
    let size = |at: usize| -> Option<usize> {
        u32_at(part, at).ok().and_then(|n| usize::try_from(n).ok())
    };
    // The compact layout's four sizes explain the part exactly; prefer it.
    // The full layout has a longer header and its three sizes at +0x20.
    let compact_fits = match (size(8), size(0xc), size(0x10), size(0x14)) {
        (Some(code), Some(meta), Some(packet), Some(state)) => {
            COMPACT_HEADER
                .checked_add(code)
                .and_then(|n| n.checked_add(meta))
                .and_then(|n| n.checked_add(packet))
                .and_then(|n| n.checked_add(state))
                == Some(part.len())
        }
        _ => false,
    };
    let full = !compact_fits
        && part.len() >= HEAD_FULL
        && size(0x2c) == Some(0)
        && match (size(0x20), size(0x24), size(0x28)) {
            (Some(extra), Some(code), Some(meta)) => {
                HEAD_FULL
                    .checked_add(extra)
                    .and_then(|n| n.checked_add(code))
                    .and_then(|n| n.checked_add(meta))
                    == Some(part.len())
            }
            _ => false,
        };
    let (head, extra, code, meta) = if full {
        let h = part.get(..HEAD_FULL).ok_or(SHORT)?;
        let head = Head {
            stage: h[4],
            flags: h[5],
            vgprs: dxbc_u16(h, 6)?,
            user_sgprs: u32_at(h, 8)?,
            words: std::array::from_fn(|i| word(h, 12 + 4 * i)),
        };
        let mut at = HEAD_FULL;
        let mut take = |n: usize| -> Result<&[u8], ShaderError> {
            let piece = part.get(at..at.checked_add(n).ok_or(SHORT)?).ok_or(SHORT)?;
            at += n;
            Ok(piece)
        };
        let extra = take(size(0x20).ok_or(SHORT)?)?;
        let code = take(size(0x24).ok_or(SHORT)?)?;
        let meta = take(size(0x28).ok_or(SHORT)?)?;
        (head, extra.to_vec(), code, meta)
    } else {
        let h = part.get(..COMPACT_HEADER).ok_or(SHORT)?;
        let (code_n, meta_n, packet_n, state_n) = (
            size(8).ok_or(SHORT)?,
            size(0xc).ok_or(SHORT)?,
            size(0x10).ok_or(SHORT)?,
            size(0x14).ok_or(SHORT)?,
        );
        let body = part.get(COMPACT_HEADER..).ok_or(SHORT)?;
        let packet = body.get(..packet_n).ok_or(SHORT)?;
        let state = body
            .get(packet_n..packet_n.checked_add(state_n).ok_or(SHORT)?)
            .ok_or(SHORT)?;
        let code = body
            .get(packet_n + state_n..packet_n + state_n + code_n)
            .ok_or(SHORT)?;
        let meta = body
            .get(packet_n + state_n + code_n..packet_n + state_n + code_n + meta_n)
            .ok_or(SHORT)?;
        let stage = h[4];
        let (head, extra) = match stage {
            COMPUTE => parse_compute_packet(packet).map_err(Malformed)?,
            VERTEX => {
                if state_n > MAX_STATE {
                    return Err(Malformed("a state piece that is implausibly long"));
                }
                let g = Graphics::parse(packet, state, false).map_err(Malformed)?;
                (g.vertex_head(), g.vertex_extra())
            }
            PIXEL => {
                if state_n > MAX_STATE {
                    return Err(Malformed("a state piece that is implausibly long"));
                }
                let g = Graphics::parse(packet, state, true).map_err(Malformed)?;
                (g.pixel_head().map_err(Malformed)?, g.pixel_extra())
            }
            _ => return Err(Malformed("a part made from pieces of an unknown stage")),
        };
        (head, extra, code, meta)
    };
    if head.vgprs > 256 || head.user_sgprs > 32 {
        return Err(Malformed("implausible register counts"));
    }
    Ok((head, extra, code, meta))
}

/// The program in the data of a part of ours, with its code filled in.
pub(crate) fn program(part: &[u8]) -> Result<NativeProgram, ShaderError> {
    let (program, code) = read(part)?;
    let mut program = program;
    program.code = code.to_vec();
    Ok(program)
}

/// Checks that a part holds a code and a metadata piece that agree. Nothing
/// is copied: this runs on the thread that makes a pipeline.
pub fn check(part: &[u8]) -> Result<(), ShaderError> {
    read(part).map(|_| ())
}

/// Moves the resource heap's base one SGPR down when the code shows that the
/// last user SGPR is not it. A pieces program can keep an unused sampler heap
/// in that place; the registers it reads on entry say where the base is.
/// Only tried when the layout made by `read` does not trace, and only where
/// no other root parameter holds the lower SGPR.
pub fn place_heap(native: &mut NativeProgram, p: &crate::ir::Program) -> bool {
    use crate::ir::Reg;
    let made = native.layout.iter().any(|q| {
        matches!(q.root, RootType::Other(c) if c == COMPUTE_PIECES || c == PIXEL_PIECES || c == VERTEX_BUFFERS)
    });
    let Some(heap) = native
        .layout
        .iter()
        .position(|q| q.root == RootType::ResourceHeap)
    else {
        return false;
    };
    if !made
        || native
            .layout
            .iter()
            .any(|q| q.root == RootType::SamplerHeap)
    {
        return false;
    }
    let last = native.layout[heap].user_data;
    let reads = |n: u8| p.inputs.iter().any(|&(r, _)| r == Reg::S(n));
    // (a vertex program's first three SGPRs belong to the system)
    let floor = if native.stage == HwStage::Vs { 4 } else { 1 };
    if last < floor || reads(last) || !reads(last - 1) {
        return false;
    }
    let lower = u32::from(last - 1);
    match native
        .layout
        .iter()
        .position(|q| u32::from(q.user_data) <= lower && lower < u32::from(q.user_data) + q.sgprs)
    {
        Some(c) if native.layout[c].root == RootType::Constants && native.layout[c].sgprs > 1 => {
            native.layout[c].sgprs -= 1;
        }
        Some(_) => return false,
        None => {}
    }
    native.layout[heap].user_data = last - 1;
    true
}

/// The program of a part, without its code, and the code where it lies.
fn read(part: &[u8]) -> Result<(NativeProgram, &[u8]), ShaderError> {
    let (head, extra, code, meta) = header(part)?;
    let (tag, records_at, uncounted) = match head.stage {
        COMPUTE => COMPUTE_METADATA,
        VERTEX | PIXEL => GRAPHICS_METADATA,
        _ => return Err(Malformed("a part made from pieces of an unknown stage")),
    };
    if code.is_empty() || !code.len().is_multiple_of(4) || code.len() > MAX_CODE {
        return Err(Malformed(
            "a code piece that is empty, not whole dwords or too long",
        ));
    }
    if meta.len() > MAX_METADATA || meta.len() < records_at + RECORD {
        return Err(Malformed(
            "a metadata piece that is not a header and whole records",
        ));
    }
    if u32_at(meta, 0)? != tag {
        return Err(Malformed("a metadata piece of an unknown kind"));
    }
    let declared = (u32_at(meta, 8)? as usize)
        .checked_mul(4)
        .and_then(|n| n.checked_add(uncounted));
    if declared != Some(code.len()) {
        return Err(Malformed(
            "the metadata's code size disagrees with the code piece",
        ));
    }
    let recs = &meta[records_at..];
    let (chunks, rest) = recs.as_chunks::<RECORD>();
    if !rest.is_empty() || chunks.last().is_none_or(|e| e[0] != 0x43) {
        return Err(Malformed(
            "metadata records that do not end in the shader hash",
        ));
    }
    let mut r = native::records(
        recs,
        native::RecordRules {
            constants: true,
            strides: true,
        },
    )?;
    if r.heap_view && heap_views_on() {
        // No record places the base of a view from the heap: put it in the
        // last user SGPR, or the one before a heap sampler. A program with
        // no room there keeps its refusal until `place_heap` looks at the
        // code.
        let at = head
            .user_sgprs
            .checked_sub(1 + u32::from(r.heap_sampler))
            .filter(|&at| head.stage != VERTEX || at >= 3);
        if let Some(at) = at
            && r.layout.iter().all(|p| u32::from(p.user_data) < at)
        {
            r.layout.push(RootParam {
                root: RootType::ResourceHeap,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: at as u8,
                slot: u8::MAX,
            });
        }
    }
    if r.heap_sampler {
        if head.stage == COMPUTE {
            return Err(ShaderError::Unsupported {
                offset: 0,
                what: "a sampler from the heap in a program made from pieces",
            });
        }
        let last = head
            .user_sgprs
            .checked_sub(1)
            .ok_or(Malformed("a heap sampler without user SGPRs"))?;
        if r.layout.iter().any(|p| u32::from(p.user_data) >= last) {
            return Err(Malformed("no user SGPR is left for the sampler heap"));
        }
        r.layout.push(RootParam {
            root: RootType::SamplerHeap,
            table_offset_dwords: 0,
            sgprs: 1,
            base_register: 0,
            user_data: last as u8,
            slot: u8::MAX,
        });
    }
    native::size_constants(&mut r.layout, head.user_sgprs)?;
    let io = match head.stage {
        COMPUTE => {
            r.layout.push(RootParam {
                root: RootType::Other(COMPUTE_PIECES),
                table_offset_dwords: 0,
                sgprs: 0,
                base_register: 0,
                user_data: 0,
                slot: u8::MAX,
            });
            StageIo::Cs(ComputeIo {
                rsrc2: head.words[0],
                threads: [head.words[1], head.words[2], head.words[3]],
            })
        }
        VERTEX => {
            // s0 and s1 hold the vertex buffer table's address, s2 the base
            // vertex: no root parameter may claim them.
            if r.layout.iter().any(|p| p.user_data < 3) || head.user_sgprs < 3 {
                return Err(Malformed(
                    "a root parameter in the vertex program's system SGPRs",
                ));
            }
            r.layout.push(RootParam {
                root: RootType::Other(VERTEX_BUFFERS),
                table_offset_dwords: 0,
                sgprs: 2,
                base_register: 0,
                user_data: 0,
                slot: u8::MAX,
            });
            let (elements, rest) = extra.as_chunks::<ELEMENT>();
            if !rest.is_empty() || elements.len() != head.words[2] as usize || head.words[0] > 32 {
                return Err(Malformed(
                    "a vertex part whose elements disagree with their count",
                ));
            }
            StageIo::Vs {
                inputs: Vec::new(),
                outputs: (0..head.words[0] as u8)
                    .map(|n| VsOutput {
                        usage: Usage::Generic,
                        row: n,
                        param: n,
                        fp16: false,
                        pack2: false,
                    })
                    .collect(),
                fetch: elements
                    .iter()
                    .enumerate()
                    .map(|(i, e)| {
                        let w = |k: usize| word(e, NAME + 4 * k);
                        let format = w(1);
                        VsFetch {
                            row: i as u8,
                            slot: w(2),
                            offset: w(3),
                            bytes: element_shape(format).map_or(0, |s| s.0),
                            format,
                        }
                    })
                    .collect(),
            }
        }
        _ => {
            r.layout.push(RootParam {
                root: RootType::Other(PIXEL_PIECES),
                table_offset_dwords: 0,
                sgprs: 0,
                base_register: 0,
                user_data: 0,
                slot: u8::MAX,
            });
            let (controls, rest) = extra.as_chunks::<4>();
            if !rest.is_empty() || controls.len() != head.words[4] as usize || controls.len() > 32 {
                return Err(Malformed(
                    "a pixel part whose inputs disagree with their count",
                ));
            }
            StageIo::Ps {
                inputs: controls
                    .iter()
                    .enumerate()
                    .map(|(k, c)| {
                        let c = u32::from_le_bytes(*c);
                        // An input that is a constant names no parameter:
                        // its row names which constant it is.
                        let row = if c & 0x3f == CONSTANT_OFFSET {
                            PsInput::constant_row((c >> 8 & 3) as u8)
                        } else {
                            (c & 0x1f) as u8
                        };
                        PsInput {
                            usage: Usage::Generic,
                            row,
                            mask: 0xf,
                            attr: k as u8,
                            flat: c & 0x400 != 0 && c & 0x3f != CONSTANT_OFFSET,
                            fp16: false,
                            pack2: false,
                            row2: 0,
                        }
                    })
                    .collect(),
                input_addr: head.words[0],
                db_shader_control: head.words[1],
                patches: Vec::new(),
            }
        }
    };
    Ok((
        NativeProgram {
            stage: match head.stage {
                COMPUTE => HwStage::Cs,
                VERTEX => HwStage::Vs,
                _ => HwStage::Ps,
            },
            wave64: head.flags & WAVE32 == 0,
            vgprs: head.vgprs,
            layout: r.layout,
            used: r.used,
            io,
            code: Vec::new(),
        },
        code,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::{ResourceType, UsedResource};

    const END: u32 = 0xBF81_0000;

    fn put(to: &mut [u8], at: usize, v: u32) {
        to[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }

    /// A metadata record with the fields the reader looks at.
    fn record(tag: u8, kind: u8, root: u8, fields: [u32; 3], tail: [u8; 3]) -> [u8; 32] {
        let mut e = [0u8; 32];
        e[0] = tag;
        (e[4], e[5]) = (kind, root);
        put(&mut e, 8, fields[0]);
        put(&mut e, 12, fields[1]);
        put(&mut e, 16, fields[2]);
        e[20..23].copy_from_slice(&tail);
        e
    }

    fn resource(kind: u8, root: u8, register: u32, stride: u32, user: u8, slot: u8) -> [u8; 32] {
        record(0x41, kind, root, [0, register, stride], [8, user, slot])
    }

    /// A 0x42 declaration; byte 8 of 2 names a view from the heap.
    fn declaration(byte8: u8, class: u8, register: u32) -> [u8; 32] {
        let mut e = [0u8; 32];
        (e[0], e[8], e[9]) = (0x42, byte8, class);
        put(&mut e, 12, register);
        e
    }

    fn hash() -> [u8; 32] {
        let mut e = [0u8; 32];
        e[0] = 0x43;
        e[4..20].copy_from_slice(&(1u8..17).collect::<Vec<_>>());
        e
    }

    fn metadata(kind: (u32, usize, usize), code: usize, records: &[[u8; 32]]) -> Vec<u8> {
        let mut m = vec![0u8; kind.1];
        put(&mut m, 0, kind.0);
        put(&mut m, 8, ((code - kind.2) / 4) as u32);
        m.extend(records.iter().flatten());
        m
    }

    fn code(dwords: usize) -> Vec<u8> {
        let mut c = END.to_le_bytes().to_vec();
        c.resize(4 * dwords, 0);
        c
    }

    fn compute_packet(user: u32) -> [u8; COMPUTE_PACKET] {
        let mut p = [0u8; COMPUTE_PACKET];
        p[C_THREADS..C_THREADS + 6].copy_from_slice(&[8, 0, 4, 0, 2, 0]);
        put(&mut p, C_RSRC1, 1);
        put(&mut p, C_RSRC2, user << 1 | 1 << 7);
        p
    }

    /// The compact part the pipeline builder writes.
    fn compact(stage: u8, packet: &[u8], state: &[u8], code: &[u8], meta: &[u8]) -> Vec<u8> {
        let mut part = Vec::new();
        part.extend_from_slice(MAGIC);
        part.extend_from_slice(&[stage, 0, 0, 0]);
        for n in [code.len(), meta.len(), packet.len(), state.len()] {
            part.extend_from_slice(&(n as u32).to_le_bytes());
        }
        part.extend_from_slice(packet);
        part.extend_from_slice(state);
        part.extend_from_slice(code);
        part.extend_from_slice(meta);
        part
    }

    /// The full part, with the register values already derived.
    fn full(head: &Head, extra: &[u8], code: &[u8], meta: &[u8]) -> Vec<u8> {
        let mut part = Vec::new();
        part.extend_from_slice(MAGIC);
        part.push(head.stage);
        part.push(head.flags);
        part.extend_from_slice(&head.vgprs.to_le_bytes());
        part.extend_from_slice(&head.user_sgprs.to_le_bytes());
        for w in head.words {
            part.extend_from_slice(&w.to_le_bytes());
        }
        for n in [extra.len(), code.len(), meta.len(), 0] {
            part.extend_from_slice(&(n as u32).to_le_bytes());
        }
        part.extend_from_slice(extra);
        part.extend_from_slice(code);
        part.extend_from_slice(meta);
        part
    }

    fn compute_part(user: u32, records: &[[u8; 32]]) -> Vec<u8> {
        let c = code(2);
        let mut all = records.to_vec();
        all.push(hash());
        let meta = metadata(COMPUTE_METADATA, c.len(), &all);
        compact(COMPUTE, &compute_packet(user), &[], &c, &meta)
    }

    fn graphics_packet(pixel: bool, params: u32, controls: &[(u32, bool)]) -> Vec<u8> {
        let second = G_SECOND_HEAD + G_TARGET_INFO + 4 * controls.len();
        let mut p = vec![0u8; G_SECOND + second];
        put(&mut p, 0x28, G_FIXED as u32);
        p[G_SECOND_SIZE..G_SECOND_SIZE + 2].copy_from_slice(&(second as u16).to_le_bytes());
        put(&mut p, G_RSRC1_VS, 1);
        put(&mut p, G_RSRC2_VS, 10 << 1);
        put(
            &mut p,
            G_VS_OUT_CONFIG,
            if params == 0 { 0x80 } else { (params - 1) << 1 },
        );
        put(&mut p, G_POS_FORMAT, 4);
        if pixel {
            put(&mut p, G_RSRC1_PS, 1);
            put(&mut p, G_RSRC2_PS, 10 << 1);
            put(&mut p, G_PS_IN_CONTROL, controls.len() as u32 | PS_W32_EN);
            put(&mut p, G_Z_FORMAT, 0);
            put(&mut p, G_DB_SHADER_CONTROL, 0);
        }
        for (i, &(c, flat)) in controls.iter().enumerate() {
            put(
                &mut p,
                G_INPUT_CNTL + 4 * i,
                c | if flat { 0x400 } else { 0 },
            );
        }
        p
    }

    /// One layout element named `POS`, format 41, at byte 8.
    fn elements() -> Vec<u8> {
        let mut e = vec![0u8; 4 + 4 + 4 + 24];
        e[0] = 1; // one element
        e[4..8].copy_from_slice(&4u32.to_le_bytes()); // name length with its NUL
        e[8..12].copy_from_slice(b"POS\0");
        e[12 + 4..12 + 8].copy_from_slice(&41u32.to_le_bytes()); // format
        e[12 + 12..12 + 16].copy_from_slice(&8u32.to_le_bytes()); // byte offset
        e
    }

    fn state_piece(elements: &[u8]) -> Vec<u8> {
        let block = elements.len().max(4);
        let mut s = vec![0u8; S_BLOCK + block];
        s[S_SAMPLE_MASK..S_SAMPLE_MASK + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        put(&mut s, S_SAMPLES, 1);
        s[S_COUNT] = 0;
        s[S_TOPOLOGY] = 3;
        put(&mut s, S_BLOCK_SIZE, block as u32);
        s[S_BLOCK..S_BLOCK + elements.len()].copy_from_slice(elements);
        s
    }

    fn pixel_part(input_addr: u32, controls: &[(u32, bool)]) -> Vec<u8> {
        let mut packet = graphics_packet(true, 2, controls);
        put(&mut packet, G_PS_INPUT_ADDR, input_addr);
        let state = state_piece(&[]);
        let c = code(11);
        let meta = metadata(GRAPHICS_METADATA, c.len(), &[hash()]);
        compact(PIXEL, &packet, &state, &c, &meta)
    }

    #[test]
    fn vpp1_magic_and_compute_packet_are_read() {
        let part = compute_part(8, &[]);
        assert_eq!(&part[..4], MAGIC);
        let p = program(&part).unwrap();
        assert_eq!(p.stage, HwStage::Cs);
        assert!(p.wave64);
        assert_eq!(p.vgprs, 8);
        assert_eq!(p.code, code(2));
        match p.io {
            StageIo::Cs(cs) => {
                assert_eq!(cs.threads, [8, 4, 2]);
                assert_eq!(cs.rsrc2, 8 << 1 | 1 << 7);
            }
            _ => panic!("not a compute program"),
        }
        assert!(
            p.layout
                .iter()
                .any(|q| q.root == RootType::Other(COMPUTE_PIECES))
        );
        assert!(check(&part).is_ok());
        // The descriptor sizes the pipeline builder reads.
        assert_eq!(COMPUTE_DESCRIPTOR, 0x48);
        assert_eq!(GRAPHICS_DESCRIPTOR, 0x108);
        assert_eq!(COMPUTE_PACKET, 0x1c);
    }

    #[test]
    fn a_wave32_packet_and_an_implausible_group_are_checked() {
        let mut packet = compute_packet(8);
        packet[C_FLAGS..C_FLAGS + 2].copy_from_slice(&C_WAVE32.to_le_bytes());
        let (head, _) = parse_compute_packet(&packet).unwrap();
        assert!(head.flags & WAVE32 != 0);
        assert_eq!(head.vgprs, 16);
        let mut odd = compute_packet(8);
        put(&mut odd, C_THREADS, 2048);
        assert_eq!(
            parse_compute_packet(&odd),
            Err("a compute packet with an implausible thread-group size")
        );
    }

    #[test]
    fn a_full_layout_part_reads_its_derived_values() {
        let head = Head {
            stage: COMPUTE,
            flags: 0,
            vgprs: 24,
            user_sgprs: 8,
            words: [0x1234, 64, 8, 2, 0],
        };
        let c = code(2);
        let meta = metadata(COMPUTE_METADATA, c.len(), &[hash()]);
        let part = full(&head, &[], &c, &meta);
        let p = program(&part).unwrap();
        match p.io {
            StageIo::Cs(cs) => {
                assert_eq!(cs.threads, [64, 8, 2]);
                assert_eq!(cs.rsrc2, 0x1234);
            }
            _ => panic!("not a compute program"),
        }
        assert_eq!(p.vgprs, 24);
        assert_eq!(p.code, c);
    }

    #[test]
    fn pixel_system_inputs_become_input_rows() {
        // Parameter 0 read normally, parameter 1 flat, and the constant
        // (0,0,0,1) read as a row of its own.
        let part = pixel_part(0x8080, &[(0, false), (1, true), (0x20 | 0x100, false)]);
        let p = program(&part).unwrap();
        assert_eq!(p.stage, HwStage::Ps);
        assert!(
            p.layout
                .iter()
                .any(|q| q.root == RootType::Other(PIXEL_PIECES))
        );
        match p.io {
            StageIo::Ps {
                inputs,
                input_addr,
                db_shader_control,
                ..
            } => {
                assert_eq!(input_addr, 0x8080);
                assert_eq!(db_shader_control, 0);
                assert_eq!(inputs.len(), 3);
                assert_eq!((inputs[0].row, inputs[0].flat), (0, false));
                assert_eq!((inputs[1].row, inputs[1].flat), (1, true));
                assert_eq!(inputs[2].row, PsInput::constant_row(1));
                assert_eq!(PsInput::default_value(inputs[2].row), Some(1));
                assert_eq!(PsInput::default_channel(1, 3), 1.0);
            }
            _ => panic!("not a pixel program"),
        }
        // Bit 15 names the fixed-point position, made from the position
        // row rather than from a parameter.
        let mut packet = graphics_packet(true, 1, &[(0, false)]);
        put(&mut packet, G_PS_INPUT_ADDR, 0x8080);
        let g = Graphics::parse(&packet, &state_piece(&[]), true).unwrap();
        assert_eq!(g.pixel_head().unwrap().words[0], 0x8080);
    }

    /// A vertex part's container carries the signature the translator needs:
    /// a row for each parameter, the position after them, and the clip
    /// distances after that.
    #[test]
    fn a_vertex_container_has_the_export_rows() {
        let mut packet = graphics_packet(false, 2, &[]);
        put(&mut packet, G_POS_FORMAT, 0x44);
        put(&mut packet, G_VS_OUT_CNTL, 1 | 1 << 22);
        let g = Graphics::parse(&packet, &state_piece(&elements()), false).unwrap();
        let c = code(11);
        let meta = metadata(GRAPHICS_METADATA, c.len(), &[hash()]);
        let d = g.vertex(c.len(), meta.len()).unwrap();
        let container = crate::Container::parse(&d.bytes).unwrap();
        let os = crate::emit::signature(container.part(FourCC(*b"OSG1")).unwrap().data).unwrap();
        assert_eq!(os.len(), 4); // two parameters, position, one clip distance
        assert_eq!((os[0].kind, os[0].row), (0, Some(0)));
        assert_eq!((os[1].kind, os[1].row), (0, Some(1)));
        assert_eq!((os[2].kind, os[2].row), (3, Some(2)));
        assert_eq!((os[3].kind, os[3].row), (6, Some(3)));
        let ins = crate::emit::signature(container.part(FourCC(*b"ISG1")).unwrap().data).unwrap();
        assert_eq!(ins.len(), 1);
        assert_eq!((ins[0].row, ins[0].cols), (Some(0), 1));
    }

    /// The ordinary translation path with the pieces reader called directly:
    /// the live one gates the reader behind an environment switch, which a
    /// unit test must not depend on.
    fn translate_pieces(bytes: &[u8]) -> Result<crate::emit::HostShader, ShaderError> {
        let c = crate::Container::parse(bytes)?;
        let part = c
            .part(FourCC(*b"VPP1"))
            .ok_or(Malformed("a container without a piece part"))?;
        let native = program(part.data)?;
        let p = crate::spill::build(&native)?;
        let st = crate::structure::structure(&p);
        let res = crate::resource::track(&p, &native.layout, native.stage, st.as_ref().ok())?;
        let io = crate::io::raise(&p, &native)?;
        let st = st?;
        crate::emit::emit(&c, &native, &p, &st, &io, &res)
    }

    /// A program made from pieces translates through the ordinary path when
    /// its container carries the rows its exports name.
    #[test]
    fn a_vertex_program_from_pieces_translates() {
        let g = Graphics::parse(
            &graphics_packet(false, 1, &[]),
            &state_piece(&[]),
            false,
        )
        .unwrap();
        let words = [
            0xF800_1A0Fu32, // exp param0, v4, v5, v6, v7 done vm
            0x0706_0504,
            0xF800_08CF, // exp pos0, v4, v5, v6, v7 done
            0x0706_0504,
            END,
        ];
        let mut c = vec![0u8; 44];
        for (i, w) in words.iter().enumerate() {
            put(&mut c, 4 * i, *w);
        }
        let meta = metadata(GRAPHICS_METADATA, c.len(), &[hash()]);
        let mut d = g.vertex(c.len(), meta.len()).unwrap();
        d.bytes[d.code.clone()].copy_from_slice(&c);
        d.bytes[d.metadata.clone()].copy_from_slice(&meta);
        let shader = translate_pieces(&d.bytes).unwrap();
        assert_eq!(shader.stage, HwStage::Vs);
        let container = crate::Container::parse(&shader.dxil).unwrap();
        assert!(container.part(FourCC(*b"DXIL")).is_some());
        #[cfg(windows)]
        if let Ok(mut validator) = crate::emit::validator::Validator::load(
            crate::emit::validator::Validator::default_path().as_deref(),
        ) {
            let mut dxil = shader.dxil.clone();
            validator
                .validate(&mut dxil)
                .expect("a vertex program made from pieces validates");
        }
    }

    /// The system inputs a pixel packet enables get rows beside the
    /// parameters, including the fixed-point position and the front face.
    #[test]
    fn a_pixel_container_has_the_system_input_rows() {
        let mut packet = graphics_packet(true, 1, &[(0, false)]);
        put(&mut packet, G_PS_INPUT_ADDR, 0x9080);
        let g = Graphics::parse(&packet, &state_piece(&[]), true).unwrap();
        let c = code(11);
        let meta = metadata(GRAPHICS_METADATA, c.len(), &[hash()]);
        let d = g.pixel(c.len(), meta.len()).unwrap();
        let container = crate::Container::parse(&d.bytes).unwrap();
        let ins = crate::emit::signature(container.part(FourCC(*b"ISG1")).unwrap().data).unwrap();
        assert_eq!(ins.len(), 3);
        assert_eq!(ins[0].kind, 0);
        assert_eq!(ins[1].kind, 3); // position, from bit 15 and bits 8-11
        assert_eq!(ins[2].kind, 13); // front face
        assert_eq!(ins[2].row, Some(2));
    }

    #[test]
    fn vertex_fetch_elements_are_read() {
        let g = Graphics::parse(
            &graphics_packet(false, 1, &[]),
            &state_piece(&elements()),
            false,
        )
        .unwrap();
        let c = code(11);
        let meta = metadata(GRAPHICS_METADATA, c.len(), &[hash()]);
        let head = g.vertex_head();
        let part = full(&head, &g.vertex_extra(), &c, &meta);
        let p = program(&part).unwrap();
        match p.io {
            StageIo::Vs { fetch, outputs, .. } => {
                assert_eq!(outputs.len(), 1);
                assert_eq!(fetch.len(), 1);
                assert_eq!(fetch[0].format, 41);
                assert_eq!(fetch[0].offset, 8);
                assert_eq!(fetch[0].bytes, 4);
            }
            _ => panic!("not a vertex program"),
        }
        assert!(
            p.layout
                .iter()
                .any(|q| q.root == RootType::Other(VERTEX_BUFFERS))
        );
    }

    #[test]
    fn a_heap_view_gets_the_last_user_sgpr() {
        // Tables in s4 and s5, constants from s6 up to the heap in s7.
        let records = [
            resource(0, 3, 7, 4, 4, 0),
            resource(0, 3, 8, 4, 5, 1),
            resource(2, 0, 9, 0, 6, 2),
            declaration(2, 0, 0),
        ];
        let p = program(&compute_part(8, &records)).unwrap();
        let roots: Vec<_> = p
            .layout
            .iter()
            .map(|q| (q.root, q.user_data, q.sgprs))
            .collect();
        assert!(roots.contains(&(RootType::ResourceHeap, 7, 1)), "{roots:?}");
        assert!(roots.contains(&(RootType::Constants, 6, 1)), "{roots:?}");
        // Without the declaration the constants run to the end.
        let p = program(&compute_part(8, &records[..3])).unwrap();
        assert!(p.layout.iter().all(|q| q.root != RootType::ResourceHeap));
        assert!(
            p.layout
                .iter()
                .any(|q| { q.root == RootType::Constants && q.user_data == 6 && q.sgprs == 2 })
        );
        // A parameter at the heap's place leaves no heap entry.
        let taken = [resource(0, 3, 7, 4, 7, 0), declaration(2, 0, 0)];
        let p = program(&compute_part(8, &taken)).unwrap();
        assert!(p.layout.iter().all(|q| q.root != RootType::ResourceHeap));
    }

    #[test]
    fn the_heap_moves_when_the_last_sgpr_is_never_read() {
        let records = [
            resource(0, 3, 7, 4, 4, 0),
            resource(2, 0, 9, 0, 5, 1),
            declaration(2, 0, 0),
        ];
        let bytes = compute_part(8, &records);
        let mut native = program(&bytes).unwrap();
        let words = [
            0xBE90_0306u32, // s_mov_b32 s16, s6
            0xBE91_0380,    // s_mov_b32 s17, 0
            0x8F09_8505,    // s_lshl_b32 s9, s5, 5
            0xF408_0508,
            0x1200_0000, // s_load_dwordx4 s[20:23], s[16:17], s9
            END,
        ];
        let p = crate::ir::build(
            &words
                .iter()
                .flat_map(|w| w.to_le_bytes())
                .collect::<Vec<_>>(),
            false,
            256,
        )
        .unwrap();
        assert!(place_heap(&mut native, &p));
        assert!(
            native
                .layout
                .iter()
                .any(|q| { q.root == RootType::ResourceHeap && q.user_data == 6 && q.sgprs == 1 })
        );
        assert!(
            native
                .layout
                .iter()
                .any(|q| { q.root == RootType::Constants && q.user_data == 5 && q.sgprs == 1 })
        );
        // The last SGPR read too: nothing moves.
        let mut native = program(&bytes).unwrap();
        let mut reads_last = words[..words.len() - 1].to_vec();
        reads_last.push(0xBE92_0307); // s_mov_b32 s18, s7
        reads_last.push(END);
        let p = crate::ir::build(
            &reads_last
                .iter()
                .flat_map(|w| w.to_le_bytes())
                .collect::<Vec<_>>(),
            false,
            256,
        )
        .unwrap();
        let before = native.layout.clone();
        assert!(!place_heap(&mut native, &p));
        assert_eq!(native.layout, before);
    }

    #[test]
    fn metadata_and_header_mistakes_are_refused() {
        let good = compute_part(8, &[]);
        let mut bad = good.clone();
        bad[0x20 + 0x1c + 0x18] ^= 1; // the metadata tag
        assert!(program(&bad).is_err());
        let mut short = good.clone();
        short.truncate(short.len() - 1);
        assert!(program(&short).is_err());
        let mut odd = compute_packet(8);
        put(&mut odd, C_RSRC1, 0);
        part_odd_size(odd);
    }

    fn part_odd_size(packet: [u8; COMPUTE_PACKET]) {
        let c = code(2);
        let meta = metadata(COMPUTE_METADATA, c.len(), &[hash()]);
        let mut part = compact(COMPUTE, &packet, &[], &c, &meta);
        put(&mut part, 8, (c.len() + 1) as u32);
        assert!(program(&part).is_err());
    }

    #[test]
    fn record_reading_keeps_the_title_stream_as_it_was() {
        let mut recs = Vec::new();
        recs.extend_from_slice(&record(0x41, 0, 3, [4, 7, 99], [1, 0, 2]));
        recs.extend_from_slice(&record(0x42, 1, 3, [0, 7, 0], [0, 0, 0]));
        recs.extend_from_slice(&record(0x41, 3, 1, [0, 2, 55], [2, 2, 3]));
        recs.extend_from_slice(&record(0x43, 0, 0, [0; 3], [0; 3]));
        let part = compute_part(8, recs.as_chunks::<32>().0);
        let p = program(&part).unwrap();
        assert_eq!(p.used.len(), 2);
        assert_eq!(p.used[0].stride, 99);
        assert_eq!(p.used[1].stride, 55);
        assert!(p.layout.iter().any(|q| q.root == RootType::Table));
        assert!(p.used.iter().any(|u| u.kind == ResourceType::Uav));
        let u: &UsedResource = &p.used[0];
        assert_eq!(u.lower_bound, 7);
    }
}
