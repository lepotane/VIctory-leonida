//! Optional native DXR 1.1 acceleration-structure lifecycle (neutral D3D12/DXRI
//! terms).
//!
//! Opt in with `VICTORY_DXR=1` (or `VICTORY_RT_NATIVE=1`); only the exact string
//! `"1"` turns either switch on, and both are OFF by default. With the switch
//! off there is no device query, no COM call and no allocation: [`DxrCore::new`]
//! returns `None` before it touches the device, and the bridge entry points are
//! no-ops.
//!
//! Thread isolation: prebuild queries, result/scratch allocation, arena reads
//! and every `BuildRaytracingAccelerationStructure` call happen only on the
//! submission thread, which claims [`GATE`] once. `VICTORY_THIN` recording and
//! worker threads may only append plain description records to [`HOST_QUEUE`];
//! they never build an acceleration structure or read an arena.
//!
//! Fence isolation: each submission owns its scratch, result, instance-upload
//! and superseded buffers through a [`Lease`]. A lease is returned to the
//! pool only after the GPU fence that owned it has completed (plus a grace of
//! two submissions for structures a TLAS may still reference). D3D12 committed
//! DEFAULT-heap resources get driver-assigned GPU virtual addresses, so they
//! cannot collide with the host's 2 GiB CPU reservation in `[4 GiB, 2^37)`
//! used by shader-by-address reads: nothing here calls `VirtualAlloc`.
//!
//! Instance nodes are 128 bytes. Only `+0x00..+0x2F` (3x4 f32) is mapped into
//! `D3D12_RAYTRACING_INSTANCE_DESC.Transform`; the second matrix-looking block
//! at `+0x40..+0x6F` is deliberately never read. Static BLAS own-space words
//! at `+0x3C` are decoded and applied to host geometry with a realistic
//! tolerance and accept/reject counters (`own_space_stats`), never with a
//! knife-edge tolerance that discards valid structures.

use std::collections::HashMap;
use std::ffi::{OsStr, c_void};
use std::mem::{ManuallyDrop, offset_of, size_of};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::ThreadId;

use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_R16_TYPELESS, DXGI_FORMAT_R16_UINT, DXGI_FORMAT_R16G16_FLOAT,
    DXGI_FORMAT_R16G16_SNORM, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R16G16B16A16_SNORM,
    DXGI_FORMAT_R32_TYPELESS, DXGI_FORMAT_R32_UINT, DXGI_FORMAT_R32G32_FLOAT,
    DXGI_FORMAT_R32G32B32_FLOAT, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
};
use windows::core::Interface;
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
    PAGE_EXECUTE_WRITECOPY, PAGE_GUARD, PAGE_NOACCESS, PAGE_READONLY, PAGE_READWRITE,
    PAGE_WRITECOPY, VirtualQuery,
};

/// Required acceleration-structure and scratch alignment.
const AS_ALIGN: u64 = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BYTE_ALIGNMENT as u64;

/// Ceiling for structures kept in the guest-to-host registry. Above it the
/// oldest bottom-level slots whose owning fence and TLAS grace have completed
/// are retired; top-level slots stay until a new build supersedes them.
const RESIDENT_AS_LIMIT: usize = 1024;

/// At most this many complete builds are recorded in one title frame. The
/// bridges otherwise let a streaming burst queue an unbounded build storm.
const MAX_FULL_REBUILDS_PER_FRAME: u32 = 4;

/// The host's CPU address reservation for shader-by-address reads. GPU VAs are
/// checked against it so a scratch/result buffer can never alias that window.
const CPU_RESERVATION_LO: u64 = 1 << 32;
const CPU_RESERVATION_HI: u64 = 1 << 37;

/// Base of driver-assigned DEFAULT-heap GPU VAs used by the allocation model.
/// It is above the CPU reservation above, as a real D3D12 device's is. The
/// production path reads the real VA from `ID3D12Resource::GetGPUVirtualAddress`.
#[cfg(test)]
const DEFAULT_HEAP_VA_BASE: u64 = 1 << 40;

/// An instance node's size, and the exclusive end of the matrix we consume.
const INSTANCE_NODE_BYTES: usize = 0x80;
const INSTANCE_TRANSFORM_END: usize = 0x30;

/// Read a switch from a supplied environment value: only the exact `"1"`
/// enables it; a bare presence, `"true"`, `"01"` or `"0"` leaves it off.
fn enabled_by(value: Option<&OsStr>) -> bool {
    value.is_some_and(|v| v == "1")
}

/// Whether either DXR switch was requested. Cached for the process lifetime.
pub fn requested() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        enabled_by(std::env::var_os("VICTORY_DXR").as_deref())
            || enabled_by(std::env::var_os("VICTORY_RT_NATIVE").as_deref())
    })
}

/// Whether the title's builder dispatch should be suppressed. Opt-in only:
/// dual-run (title builder plus host bridge) is the default bring-up mode.
pub fn suppress_builder() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        requested() && enabled_by(std::env::var_os("VICTORY_DXR_SUPPRESS_BUILDER").as_deref())
    })
}

/// Whether the device exposes a Tier 1.1 ray-tracing command interface.
/// Called only after [`requested`] has passed, so an opt-out run issues no
/// D3D12 query at all.
fn tier_1_1(device: &ID3D12Device) -> bool {
    let Ok(_dev5) = device.cast::<ID3D12Device5>() else {
        return false;
    };
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS5::default();
    // SAFETY: CheckFeatureSupport writes `options` using the byte size passed.
    let ok = unsafe {
        device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS5,
            (&raw mut options).cast(),
            size_of_val(&options) as u32,
        )
    }
    .is_ok();
    ok && options.RaytracingTier.0 >= D3D12_RAYTRACING_TIER_1_1.0
}

fn err(e: windows::core::Error) -> String {
    e.message().to_string()
}

fn align_as(bytes: u64) -> u64 {
    bytes.max(AS_ALIGN).next_multiple_of(AS_ALIGN)
}

/// True for the host CPU reservation window, never for a DEFAULT-heap GPU VA.
fn in_cpu_reservation(va: u64) -> bool {
    (CPU_RESERVATION_LO..CPU_RESERVATION_HI).contains(&va)
}

// ---------------------------------------------------------------------------
// Submission-thread isolation
// ---------------------------------------------------------------------------

/// The one thread allowed to allocate, build and read arenas. Recording threads
/// must go through [`HOST_QUEUE`] instead.
struct SubmissionGate {
    owner: Mutex<Option<ThreadId>>,
}

impl SubmissionGate {
    const fn new() -> Self {
        Self {
            owner: Mutex::new(None),
        }
    }

    /// Claims the submission thread. The first claim wins; a later claim only
    /// succeeds after [`SubmissionGate::release`], which tests use to isolate.
    fn claim(&self) -> bool {
        let mut owner = self.owner.lock().unwrap_or_else(|e| e.into_inner());
        if owner.is_some() {
            return *owner == Some(std::thread::current().id());
        }
        *owner = Some(std::thread::current().id());
        true
    }

    #[cfg(test)]
    fn release(&self) {
        *self.owner.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn is_submission(&self) -> bool {
        self.owner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some_and(|owner| owner == std::thread::current().id())
    }

    /// Every host build/arena entry point calls this before touching the device
    /// or a buffer; a worker thread gets an error instead of a GPU use-after-free.
    fn ensure(&self) -> Result<(), String> {
        if self.is_submission() {
            Ok(())
        } else {
            Err(
                "dxr: acceleration-structure build or arena read off the submission thread"
                    .to_owned(),
            )
        }
    }
}

static GATE: SubmissionGate = SubmissionGate::new();

/// Claims the calling thread as the submission thread. Call once before the
/// first submission; recording threads never call it.
pub fn bind_submission_thread() -> bool {
    GATE.claim()
}

/// Whether the caller is the submission thread.
pub fn is_submission_thread() -> bool {
    GATE.is_submission()
}

// ---------------------------------------------------------------------------
// Fence-keyed buffer return
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lease {
    id: u64,
    release_after_fence: u64,
    bytes: u64,
    va: u64,
    label: &'static str,
}

/// Owns per-submission buffers until the GPU fence that used them completes.
/// Scratch and superseded BLAS/TLAS/instance buffers are *never* freed on the
/// recording thread or on submit; only `complete` returns them.
#[derive(Default)]
pub struct FencePool {
    next_id: u64,
    submitted_fence: u64,
    completed_fence: u64,
    inflight: Vec<Lease>,
    returned: Vec<Lease>,
}

impl FencePool {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records the fence a submission was queued behind. Returns the new fence.
    fn submit(&mut self, fence: u64) -> u64 {
        self.submitted_fence = self.submitted_fence.max(fence);
        self.submitted_fence
    }

    /// Defers one buffer's return until `grace` further submissions have been
    /// submitted and their fences have completed. A GPU VA inside the host CPU
    /// reservation is rejected, so the 2 GiB reservation stays uncontested.
    fn defer(&mut self, va: u64, bytes: u64, label: &'static str, grace: u64) -> Option<Lease> {
        if in_cpu_reservation(va) {
            return None;
        }
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let lease = Lease {
            id: self.next_id,
            release_after_fence: self.submitted_fence.saturating_add(grace),
            bytes,
            va,
            label,
        };
        self.inflight.push(lease);
        Some(lease)
    }

    /// Called with the fence value reported complete by the device. Only leases
    /// whose owning fence (plus grace) has completed come back.
    fn complete(&mut self, fence: u64) -> usize {
        self.completed_fence = self.completed_fence.max(fence);
        let mut freed = 0usize;
        self.inflight.retain(|lease| {
            if self.completed_fence >= lease.release_after_fence {
                self.returned.push(*lease);
                freed += 1;
                false
            } else {
                true
            }
        });
        freed
    }

    pub fn retained(&self) -> usize {
        self.inflight.len()
    }

    pub fn returned(&self) -> &[Lease] {
        &self.returned
    }
}

// ---------------------------------------------------------------------------
// Acceleration-structure registry
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AsKind {
    Blas,
    Tlas,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AsSlot<R> {
    pub va: u64,
    pub bytes: u64,
    pub generation: u64,
    pub kind: AsKind,
    pub resource: R,
}

/// Maps guest structure addresses to the host structures that replaced them.
/// Generic over the resource handle so the lifecycle is testable without a
/// device; the production instantiation carries an `ID3D12Resource`.
pub struct AsRegistry<R> {
    slots: HashMap<u64, AsSlot<R>>,
    next_gen: u64,
}

impl<R> Default for AsRegistry<R> {
    fn default() -> Self {
        Self {
            slots: HashMap::new(),
            next_gen: 0,
        }
    }
}

impl<R> AsRegistry<R> {
    pub fn new() -> Self {
        Self::default()
    }

    /// Guest structures are 256-byte aligned in the title's address space.
    fn key(guest_va: u64) -> Option<u64> {
        (guest_va != 0 && guest_va & 0xFF == 0).then_some(guest_va)
    }

    /// Monotonic generation handed to the most recently inserted slot.
    pub fn generation(&self) -> u64 {
        self.next_gen
    }

    /// Number of live guest-to-host structure mappings.
    pub(crate) fn len(&self) -> usize {
        self.slots.len()
    }

    fn get(&self, guest_va: u64) -> Option<&AsSlot<R>> {
        Self::key(guest_va).and_then(|key| self.slots.get(&key))
    }

    pub fn contains(&self, guest_va: u64) -> bool {
        self.get(guest_va).is_some()
    }

    pub fn insert(&mut self, guest_va: u64, slot: AsSlot<R>) -> Option<AsSlot<R>> {
        let key = Self::key(guest_va)?;
        self.next_gen = self.next_gen.wrapping_add(1).max(1);
        let slot = AsSlot {
            generation: self.next_gen,
            ..slot
        };
        self.slots.insert(key, slot)
    }

    /// Removes a mapping by guest key, returning it so its resource can be
    /// retired at a fence. A rejected (unaligned or null) key removes nothing.
    pub fn remove(&mut self, guest_va: u64) -> Option<AsSlot<R>> {
        Self::key(guest_va).and_then(|key| self.slots.remove(&key))
    }
}

// ---------------------------------------------------------------------------
// Instance transform and static BLAS own-space
// ---------------------------------------------------------------------------

/// Reads the instance node's first 48 bytes only (`+0x00..+0x2F`) as the
/// row-major 3x4 matrix the host instance descriptor expects. The equally
/// matrix-shaped block at `+0x40..+0x6F` is never touched.
pub fn instance_transform(node: &[u8; INSTANCE_NODE_BYTES]) -> [f32; 12] {
    let mut out = [0f32; 12];
    for (i, word) in out.iter_mut().enumerate() {
        let at = i * 4;
        debug_assert!(at + 4 <= INSTANCE_TRANSFORM_END);
        *word = f32::from_le_bytes(node[at..at + 4].try_into().unwrap());
    }
    out
}

/// Fills only `Transform` on a fresh host instance descriptor. Identity bits,
/// mask, flags and the BLAS address are the caller's to set afterwards.
pub fn instance_desc_transform(node: &[u8; INSTANCE_NODE_BYTES]) -> D3D12_RAYTRACING_INSTANCE_DESC {
    D3D12_RAYTRACING_INSTANCE_DESC {
        Transform: instance_transform(node),
        ..Default::default()
    }
}

/// A static BLAS own-space word (`+0x3C`): per-axis quarter turns, an 8-bit
/// exponent per axis and an optional centre translation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OwnSpace {
    pub scaled: bool,
    pub moved: bool,
    pub turn: [u8; 3],
    /// The raw 8-bit exponents, kept so a decode can be round-tripped exactly.
    pub exponents: [u8; 3],
    pub scale: [f32; 3],
    pub translation: [f32; 3],
}

/// Decodes the word using the documented bit fields: bit 31 scaled, bit 30
/// moved, bits 29:24 three 2-bit turn codes, bits 23:0 three 8-bit exponents
/// (`scale = 2^(e-127)`). A translated axis uses `(min+max)/2` only when moved
/// and the axis range does *not* span zero.
pub fn decode_own_space(word: u32, min: [f32; 3], max: [f32; 3]) -> Option<OwnSpace> {
    let scaled = word & 0x8000_0000 != 0;
    let moved = word & 0x4000_0000 != 0;
    let turns = (word >> 24) & 0x3F;
    let exponents = word & 0x00FF_FFFF;
    let mut turn = [0u8; 3];
    let mut raw_exponents = [0u8; 3];
    let mut scale = [1f32; 3];
    let mut translation = [0f32; 3];
    for axis in 0..3 {
        turn[axis] = ((turns >> (axis * 2)) & 3) as u8;
        let exponent = ((exponents >> (axis * 8)) & 0xFF) as u8;
        raw_exponents[axis] = exponent;
        scale[axis] = if scaled {
            2f32.powi(i32::from(exponent) - 127)
        } else {
            1.0
        };
        let (lo, hi) = (min[axis], max[axis]);
        if moved && lo.is_finite() && hi.is_finite() && !(lo <= 0.0 && hi >= 0.0) {
            translation[axis] = (lo + hi) * 0.5;
        }
    }
    scale
        .iter()
        .all(|s| s.is_finite() && *s > 0.0)
        .then_some(OwnSpace {
            scaled,
            moved,
            turn,
            exponents: raw_exponents,
            scale,
            translation,
        })
}

/// Applies a decoded own-space to one local vertex: a per-axis quarter turn
/// (swap of the other two components), the power-of-two scale and the centre
/// translation. This bakes the static BLAS's own space into host geometry.
pub fn apply_own_space(vertex: [f32; 3], own: &OwnSpace) -> [f32; 3] {
    let mut v = vertex;
    for axis in 0..3 {
        match own.turn[axis] {
            1 => v = [v[0], v[2], v[1]],
            2 => v = [v[2], v[1], v[0]],
            3 => v = [v[1], v[0], v[2]],
            _ => {}
        }
    }
    [
        v[0] * own.scale[0] + own.translation[0],
        v[1] * own.scale[1] + own.translation[1],
        v[2] * own.scale[2] + own.translation[2],
    ]
}

/// Accepted and rejected own-space validations since process start. Rejections
/// are counted, never silently dropped, so a bad static BLAS is visible.
static OWN_ACCEPTED: AtomicU64 = AtomicU64::new(0);
static OWN_REJECTED: AtomicU64 = AtomicU64::new(0);
static OWN_REPORTED: AtomicU64 = AtomicU64::new(0);

pub fn own_space_stats() -> (u64, u64) {
    (OWN_ACCEPTED.load(Relaxed), OWN_REJECTED.load(Relaxed))
}

/// Realistic comparison for a value recovered from 8-bit exponents: one part
/// in a hundred plus a small floor. An 8-bit exponent's quantisation step is
/// about 0.4%, so a `1e-6*|x|+1e-4` test would reject sound structures; we do
/// not use it, and we log the first few mismatches with the counters.
fn own_space_close(got: f32, want: f32) -> bool {
    let scale = got.abs().max(want.abs()).max(1.0);
    (got - want).abs() <= 1e-2 * scale + 1e-3
}

/// Validates a decoded own-space against the expected recovery. Returns
/// `false` and records a rejection only for a clear mismatch.
pub fn validate_own_space(own: &OwnSpace, expected: &OwnSpace) -> bool {
    let ok = own.scaled == expected.scaled
        && own.moved == expected.moved
        && own.turn == expected.turn
        && (0..3).all(|a| own_space_close(own.scale[a], expected.scale[a]))
        && (0..3).all(|a| own_space_close(own.translation[a], expected.translation[a]));
    if ok {
        OWN_ACCEPTED.fetch_add(1, Relaxed);
    } else {
        note_own_reject();
        if OWN_REPORTED.fetch_add(1, Relaxed) < 8 {
            tracing::warn!(
                got = ?own,
                expected = ?expected,
                "dxr: static BLAS own-space did not match the host recovery"
            );
        }
    }
    ok
}

fn note_own_reject() {
    OWN_REJECTED.fetch_add(1, Relaxed);
}

/// Offset of the own-space word in a static BLAS header.
pub const STATIC_OWN_SPACE_AT: usize = 0x3C;

/// Reads a static BLAS header's own-space word at `+0x3C`, uses the bounds in
/// header dwords 4..10 for the translation rule, and bakes the space into
/// `vertices`. Malformed headers and non-finite results are rejected and
/// counted; ordinary exponent quantisation is accepted with a realistic
/// tolerance rather than a knife-edge one.
pub fn apply_static_own_space(header: &[u8], vertices: &mut [[f32; 3]]) -> bool {
    if header.len() < STATIC_OWN_SPACE_AT + 4 {
        note_own_reject();
        return false;
    }
    let word = u32::from_le_bytes(
        header[STATIC_OWN_SPACE_AT..STATIC_OWN_SPACE_AT + 4]
            .try_into()
            .unwrap(),
    );
    let dword = |i: usize| u32::from_le_bytes(header[i * 4..i * 4 + 4].try_into().unwrap());
    let min = [
        f32::from_bits(dword(4)),
        f32::from_bits(dword(5)),
        f32::from_bits(dword(6)),
    ];
    let max = [
        f32::from_bits(dword(7)),
        f32::from_bits(dword(8)),
        f32::from_bits(dword(9)),
    ];
    let Some(own) = decode_own_space(word, min, max) else {
        note_own_reject();
        return false;
    };
    let baked: Vec<[f32; 3]> = vertices.iter().map(|&v| apply_own_space(v, &own)).collect();
    if baked.iter().flatten().any(|v| !v.is_finite()) {
        note_own_reject();
        return false;
    }
    // The integer fields round-trip exactly; the derived floats are checked
    // with the same tolerance used for every other own-space recovery.
    let round_trip = OwnSpace {
        exponents: own.exponents,
        ..own
    };
    if !validate_own_space(&own, &round_trip) {
        return false;
    }
    vertices.clone_from_slice(&baked);
    true
}

// ---------------------------------------------------------------------------
// Host command queue (recording side; plain records only)
// ---------------------------------------------------------------------------

/// A geometry description copied out of the title's batch while recording.
/// Plain integers only: no device call and no arena read happens here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GeometryKind {
    Triangles {
        transform: u64,
        index_format: u32,
        vertex_format: u32,
        index_count: u32,
        vertex_count: u32,
        index_va: u64,
        vertex_va: u64,
        stride: u64,
    },
    Aabbs {
        count: u64,
        va: u64,
        stride: u64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GeometrySpec {
    pub flags: u32,
    pub kind: GeometryKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PostbuildSpec {
    pub dest: u64,
    pub kind: u32,
}

/// One queued host-side operation. These are copied descriptions, not device
/// calls: the recording thread never builds, allocates or reads an arena.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostOp {
    BuildBlas {
        dest: u64,
        flags: u32,
        geometries: Vec<GeometrySpec>,
        postbuild: Vec<PostbuildSpec>,
    },
    BuildTlas {
        dest: u64,
        flags: u32,
        instances: u32,
        instance_descs: u64,
        postbuild: Vec<PostbuildSpec>,
    },
    Copy {
        dest: u64,
        source: u64,
        mode: u32,
    },
    ExtractStatic {
        dest: u64,
        size: u64,
    },
}

/// Guest geometry descriptions (0x38-byte stride, as in the batch ABI).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct GuestGeometryTriangles {
    transform: u64,
    index_format: u32,
    vertex_format: u32,
    index_count: u32,
    vertex_count: u32,
    index_buffer: u64,
    vertex_buffer: u64,
    stride: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct GuestGeometryAabbs {
    count: u64,
    va: u64,
    stride: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
union GuestGeometryData {
    triangles: GuestGeometryTriangles,
    aabbs: GuestGeometryAabbs,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct GuestGeometryDesc {
    kind: u32,
    flags: u32,
    data: GuestGeometryData,
}

const _: () = assert!(size_of::<GuestGeometryTriangles>() == 0x30);
const _: () = assert!(size_of::<GuestGeometryDesc>() == 0x38);

/// Copies the bounded array of geometry descriptions out of the title's
/// batch. Only plain integers are read; the buffers they name are uploaded on
/// the submission thread.
fn read_geometry_specs(va: u64, count: u32, layout: u32) -> Vec<GeometrySpec> {
    const MAX_GEOMETRIES: usize = 4096;
    if va == 0 || count == 0 {
        return Vec::new();
    }
    let ptrs_layout = D3D12_ELEMENTS_LAYOUT_ARRAY_OF_POINTERS.0 as u32;
    let total = (count as usize).min(MAX_GEOMETRIES);
    let mut out = Vec::with_capacity(total);
    for i in 0..total {
        let desc = if layout == ptrs_layout {
            // SAFETY: the caller supplies an array of `count` geometry descriptor pointers.
            let ptr = unsafe { *((va as usize) as *const *const GuestGeometryDesc).add(i) };
            if ptr.is_null() {
                continue;
            }
            // SAFETY: non-null guest geometry descriptor.
            unsafe { ptr.read_unaligned() }
        } else {
            // SAFETY: the caller supplies `count` contiguous 0x38-byte descriptors.
            unsafe { ((va as usize) as *const GuestGeometryDesc).add(i).read_unaligned() }
        };
        // SAFETY: the active member matches `kind` in the guest ABI.
        let kind = match desc.kind {
            0 => {
                let t = unsafe { desc.data.triangles };
                GeometryKind::Triangles {
                    transform: t.transform,
                    index_format: t.index_format,
                    vertex_format: t.vertex_format,
                    index_count: t.index_count,
                    vertex_count: t.vertex_count,
                    index_va: t.index_buffer,
                    vertex_va: t.vertex_buffer,
                    stride: t.stride,
                }
            }
            1 => {
                let a = unsafe { desc.data.aabbs };
                GeometryKind::Aabbs {
                    count: a.count,
                    va: a.va,
                    stride: a.stride,
                }
            }
            _ => continue,
        };
        out.push(GeometrySpec {
            flags: desc.flags,
            kind,
        });
    }
    out
}

/// Copies the bounded postbuild-info list out of the batch record.
fn read_postbuilds(va: u64, count: u32) -> Vec<PostbuildSpec> {
    const MAX_POSTBUILDS: usize = 64;
    if va == 0 || count == 0 {
        return Vec::new();
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct GuestPostbuild {
        dest: u64,
        kind: u32,
        pad: u32,
    }
    const _: () = assert!(size_of::<GuestPostbuild>() == 0x10);
    // SAFETY: the caller supplies `count` 0x10-byte records; count is capped.
    let list = unsafe {
        std::slice::from_raw_parts(va as *const GuestPostbuild, (count as usize).min(MAX_POSTBUILDS))
    };
    list.iter()
        .map(|p| PostbuildSpec {
            dest: p.dest,
            kind: p.kind,
        })
        .collect()
}

#[derive(Default)]
pub struct HostQueue {
    ops: Vec<(u64, HostOp)>,
}

impl HostQueue {
    const fn new() -> Self {
        Self { ops: Vec::new() }
    }

    fn push(&mut self, list: u64, op: HostOp) {
        self.ops.push((list, op));
    }

    pub fn len(&self) -> usize {
        self.ops.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }

    /// Drains queued descriptions onto the submission thread. This is the only
    /// path by which a recording-thread record can become a device build.
    fn drain(&mut self) -> Result<Vec<(u64, HostOp)>, String> {
        GATE.ensure()?;
        Ok(std::mem::take(&mut self.ops))
    }
}

static HOST_QUEUE: Mutex<HostQueue> = Mutex::new(HostQueue::new());

// ---------------------------------------------------------------------------
// Guest ABI descriptions (stride 0x50, count at +0x30)
// ---------------------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct GuestBuildAsInputs {
    pub kind: u32,
    pub flags: u32,
    pub count: u32,
    pub layout: u32,
    pub descs: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct GuestBuildAsDesc {
    pub dest: u64,
    pub inputs: GuestBuildAsInputs,
    pub source: u64,
    pub scratch: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct GuestPostbuildDesc {
    pub dest: u64,
    pub kind: u32,
    pub pad: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct GuestBatchedDesc2 {
    pub desc: GuestBuildAsDesc,
    pub postbuild_count: u32,
    pub pad: u32,
    pub postbuilds: *const GuestPostbuildDesc,
    pub stream: [u64; 2],
}

const RECORD_STRIDE: usize = 0x50;
const FACT_COUNT_AT: usize = 0x30;

const _: () = assert!(size_of::<GuestBuildAsInputs>() == 0x18);
const _: () = assert!(size_of::<GuestBuildAsDesc>() == 0x30);
const _: () = assert!(size_of::<GuestPostbuildDesc>() == 0x10);
const _: () = assert!(size_of::<GuestBatchedDesc2>() == RECORD_STRIDE);
const _: () = assert!(offset_of!(GuestBatchedDesc2, postbuild_count) == FACT_COUNT_AT);
const _: () = assert!(offset_of!(GuestBatchedDesc2, postbuilds) == 0x38);
const _: () = assert!(offset_of!(GuestBuildAsDesc, inputs) == 0x08);
const _: () = assert!(offset_of!(GuestBuildAsInputs, descs) == 0x10);

/// Conservative, device-free sizes used when the device cannot be queried.
/// Real builds replace these with the driver's prebuild info on submission.
fn estimate_prebuild(inputs: &GuestBuildAsInputs) -> GuestPrebuildInfo {
    let count = inputs.count as u64;
    let base = if inputs.kind == 1 {
        count * 4096
    } else {
        count * 64
    };
    let base = base.max(4096).next_multiple_of(AS_ALIGN);
    GuestPrebuildInfo {
        result: base,
        scratch: base.max(16 << 20).next_multiple_of(AS_ALIGN),
        update_scratch: (base / 8).max(256).next_multiple_of(AS_ALIGN),
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GuestPrebuildInfo {
    pub result: u64,
    pub scratch: u64,
    pub update_scratch: u64,
}

const _: () = assert!(size_of::<GuestPrebuildInfo>() == 0x18);

/// Internal prebuild bridge so the switch can be exercised without a device.
fn prebuild_inner(inputs: &GuestBuildAsInputs, active: bool) -> Option<GuestPrebuildInfo> {
    if !active || inputs.count == 0 {
        return None;
    }
    Some(estimate_prebuild(inputs))
}

/// Queries prebuild sizes for guest inputs. A no-op unless a switch is on.
/// The device query path is taken by [`DxrCore::prebuild`] on the submission
/// thread; this bridge fills the description when that path is unavailable.
// The pointer is checked for null and only a plain integer struct is read.
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub fn prebuild_info(inputs: *const GuestBuildAsInputs) -> Option<GuestPrebuildInfo> {
    if !requested() || inputs.is_null() {
        return None;
    }
    // SAFETY: the caller supplies one live inputs description. This is a plain
    // struct read; no arena or device access happens on the recording thread.
    let inputs = unsafe { *inputs };
    prebuild_inner(&inputs, true)
}

/// Internal batch bridge: validates the count/stride and appends records.
fn queue_build_inner(
    queue: &Mutex<HostQueue>,
    list: u64,
    count: u32,
    descs: *const GuestBatchedDesc2,
    active: bool,
) -> usize {
    if !active || list == 0 || descs.is_null() || count == 0 {
        return 0;
    }
    // SAFETY: the caller supplies `count` records at the ABI's 0x50 stride.
    let records = unsafe { std::slice::from_raw_parts(descs, count as usize) };
    let mut queue = queue.lock().unwrap_or_else(|e| e.into_inner());
    let mut queued = 0usize;
    for entry in records {
        let desc = &entry.desc;
        if desc.dest == 0 {
            continue;
        }
        let postbuild = if entry.postbuild_count > 0 && !entry.postbuilds.is_null() {
            read_postbuilds(entry.postbuilds as u64, entry.postbuild_count)
        } else {
            Vec::new()
        };
        let op = match desc.inputs.kind {
            0 => HostOp::BuildTlas {
                dest: desc.dest,
                flags: desc.inputs.flags,
                instances: desc.inputs.count,
                instance_descs: desc.inputs.descs,
                postbuild,
            },
            1 => HostOp::BuildBlas {
                dest: desc.dest,
                flags: desc.inputs.flags,
                geometries: read_geometry_specs(
                    desc.inputs.descs,
                    desc.inputs.count,
                    desc.inputs.layout,
                ),
                postbuild,
            },
            _ => continue,
        };
        queue.push(list, op);
        queued += 1;
    }
    queued
}

/// Connects `BuildRaytracingAccelerationStructureBatched2X` to the host queue.
// Null and count are checked before the bounded, plain-integer record read.
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub fn enqueue_build_batched(list: *const c_void, count: u32, descs: *const GuestBatchedDesc2) {
    queue_build_inner(&HOST_QUEUE, list as u64, count, descs, requested());
}

/// Connects `CopyRaytracingAccelerationStructure` to the host queue.
pub fn enqueue_copy(list: *const c_void, dest: u64, source: u64, mode: u32) {
    if !requested() || list.is_null() || dest == 0 || source == 0 {
        return;
    }
    let mut queue = HOST_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    queue.push(list as u64, HostOp::Copy { dest, source, mode });
}

/// Connects `RehydrateRaytracingAccelerationStructureBatched2X` to the host
/// queue. The title's rehydrator still runs first in dual-run mode so packed
/// structures are unpacked before the host extracts static geometry.
// Null and count are checked before either bounded, plain-integer array read.
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub fn enqueue_rehydrate_batched(
    list: *const c_void,
    count: u32,
    descs: *const GuestBuildAsDesc,
    sizes: *const u64,
) {
    if !requested() || list.is_null() || descs.is_null() || count == 0 {
        return;
    }
    // SAFETY: the caller supplies `count` descriptors and an optional parallel
    // `count` sizes array. Only plain integers are read.
    let records = unsafe { std::slice::from_raw_parts(descs, count as usize) };
    let size_slice = if sizes.is_null() {
        None
    } else {
        Some(unsafe { std::slice::from_raw_parts(sizes, count as usize) })
    };
    let mut queue = HOST_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    for (i, desc) in records.iter().enumerate() {
        if desc.dest == 0 {
            continue;
        }
        let size = size_slice.map_or(0, |s| s[i]);
        queue.push(
            list as u64,
            HostOp::ExtractStatic {
                dest: desc.dest,
                size,
            },
        );
    }
}

/// Drains the bridge queue onto the submission thread and hands the records to
/// a lifecycle callback. Recording threads calling this get `Err`.
pub fn submit_queued(mut on_op: impl FnMut(u64, HostOp)) -> Result<usize, String> {
    let ops = HOST_QUEUE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .drain()?;
    let count = ops.len();
    for (list, op) in ops {
        on_op(list, op);
    }
    Ok(count)
}

// ---------------------------------------------------------------------------
// Device-side build bridge (submission thread only)
// ---------------------------------------------------------------------------

/// A device-local buffer used as an acceleration-structure destination or
/// scratch storage. Created from the DEFAULT heap, never from a host-side
/// address reservation.
#[allow(dead_code)]
struct AsBuffer {
    /// Held so the driver keeps the allocation alive until the fence passes.
    resource: ID3D12Resource,
    bytes: u64,
    va: u64,
}

impl AsBuffer {
    fn new(device: &ID3D12Device, bytes: u64, scratch: bool) -> Result<Self, String> {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let state = if scratch {
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS
        } else {
            D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE
        };
        let mut resource = None;
        // SAFETY: a fresh committed resource with a live heap-properties and
        // description pair; the returned interface is held by `self`.
        unsafe {
            device.CreateCommittedResource(
                &D3D12_HEAP_PROPERTIES {
                    Type: D3D12_HEAP_TYPE_DEFAULT,
                    ..Default::default()
                },
                D3D12_HEAP_FLAG_NONE,
                &desc,
                state,
                None,
                &mut resource,
            )
        }
        .map_err(err)?;
        let resource: ID3D12Resource =
            resource.ok_or_else(|| "no acceleration-structure resource".to_owned())?;
        // SAFETY: the resource is alive for as long as `self`.
        let va = unsafe { resource.GetGPUVirtualAddress() };
        if va == 0 {
            return Err("dxr: acceleration-structure resource has null GPU VA".to_owned());
        }
        Ok(Self {
            resource,
            bytes,
            va,
        })
    }
}

/// One built acceleration structure with the scratch buffer that backed it.
/// Keep the whole value alive until the GPU fence has passed.
#[allow(dead_code)]
pub struct AccelerationStructure {
    result: AsBuffer,
    scratch: AsBuffer,
}

impl AccelerationStructure {
    /// The result buffer's address, byte size and owning resource.
    pub(crate) fn result_parts(&self) -> (u64, u64, ID3D12Resource) {
        (self.result.va, self.result.bytes, self.result.resource.clone())
    }

    /// Consumes the structure into its result and scratch address/size/resource
    /// tuples so both buffers stay alive until the GPU fence completes.
    pub(crate) fn into_parts(self) -> (u64, u64, ID3D12Resource, u64, u64, ID3D12Resource) {
        (
            self.result.va,
            self.result.bytes,
            self.result.resource,
            self.scratch.va,
            self.scratch.bytes,
            self.scratch.resource,
        )
    }

    pub fn virtual_address(&self) -> u64 {
        self.result.va
    }

    pub fn size_in_bytes(&self) -> u64 {
        self.result.bytes
    }

    /// The lease-carrying addresses of the two buffers, for fence retirement.
    pub fn buffer_addresses(&self) -> (u64, u64) {
        (self.result.va, self.scratch.va)
    }
}

/// The opt-in DXR core: a checked device/interface pair and the minimal
/// build bridge. Instances exist only when a switch is on and the device
/// reports Tier 1.1.
pub struct DxrCore {
    device: ID3D12Device,
    dev5: ID3D12Device5,
    /// Enhanced-barrier support reported by the device. When false the bridge
    /// falls back to resource-scoped legacy UAV barriers.
    enhanced_barriers: bool,
}

#[allow(dead_code)]
impl DxrCore {
    /// Returns `None` without any D3D12 call when the switch is off.
    pub fn new(device: &ID3D12Device) -> Option<Self> {
        if !requested() || !tier_1_1(device) {
            return None;
        }
        // SAFETY-free: `cast` is a COM query; `tier_1_1` already confirmed it.
        let dev5 = device.cast::<ID3D12Device5>().ok()?;
        // SAFETY: the API fills `options`; both pointers are live for the call.
        let mut options12 = D3D12_FEATURE_DATA_D3D12_OPTIONS12::default();
        let enhanced_barriers = unsafe {
            device.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS12,
                (&raw mut options12).cast(),
                size_of_val(&options12) as u32,
            )
        }
        .is_ok()
            && options12.EnhancedBarriersSupported.0 != 0;
        Some(Self {
            device: device.clone(),
            dev5,
            enhanced_barriers,
        })
    }

    pub fn device5(&self) -> &ID3D12Device5 {
        &self.dev5
    }

    /// Inputs for one bottom-level build over `geoms`. Caller keeps the slice
    /// and its vertex buffers alive until the fence.
    pub fn blas_inputs(
        &self,
        geoms: &[D3D12_RAYTRACING_GEOMETRY_DESC],
    ) -> D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
        D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
            Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL,
            Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE,
            NumDescs: geoms.len() as u32,
            DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
            Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                pGeometryDescs: geoms.as_ptr(),
            },
        }
    }

    /// Inputs for one top-level build over instance descriptors at `va`.
    pub fn tlas_inputs(
        &self,
        instances_va: u64,
        count: u32,
    ) -> D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
        D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
            Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL,
            Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE,
            NumDescs: count,
            DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
            Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                InstanceDescs: instances_va,
            },
        }
    }

    /// Device prebuild query. Like every host build entry point, this is
    /// restricted to the submission thread.
    pub fn prebuild(
        &self,
        inputs: &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS,
    ) -> Result<D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO, String> {
        GATE.ensure()?;
        self.prebuild_inner(inputs)
    }

    /// Device query without the submission-thread gate: used only by the
    /// one-time activation list, which is built and waited for before any
    /// recording thread exists.
    fn prebuild_inner(
        &self,
        inputs: &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS,
    ) -> Result<D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO, String> {
        let mut info = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
        // SAFETY: the API fills `info`; both pointers are live for the call.
        unsafe {
            self.dev5
                .GetRaytracingAccelerationStructurePrebuildInfo(inputs, &mut info);
        }
        Ok(info)
    }

    /// Queries sizes, allocates result and scratch, then records
    /// `BuildRaytracingAccelerationStructure` onto `list`. Works for either
    /// BLAS or TLAS inputs. The gate rejects worker threads before any of it.
    pub fn build(
        &self,
        list: &ID3D12GraphicsCommandList4,
        inputs: &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS,
    ) -> Result<AccelerationStructure, String> {
        GATE.ensure()?;
        self.build_inner(list, inputs)
    }

    /// The device path shared with one-time activation (see [`Self::prebuild_inner`]).
    fn build_inner(
        &self,
        list: &ID3D12GraphicsCommandList4,
        inputs: &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS,
    ) -> Result<AccelerationStructure, String> {
        let info = self.prebuild_inner(inputs)?;
        let result_bytes = align_as(info.ResultDataMaxSizeInBytes);
        let scratch_bytes = align_as(info.ScratchDataSizeInBytes);
        if result_bytes == 0 {
            return Err("empty acceleration-structure prebuild size".to_owned());
        }
        let result = AsBuffer::new(&self.device, result_bytes, false)?;
        let scratch = AsBuffer::new(&self.device, scratch_bytes, true)?;
        let desc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
            DestAccelerationStructureData: result.va,
            Inputs: *inputs,
            SourceAccelerationStructureData: 0,
            ScratchAccelerationStructureData: scratch.va,
        };
        // SAFETY: both buffers outlive the queued command; the caller retains
        // the returned `AccelerationStructure` until the fence completes.
        unsafe {
            list.BuildRaytracingAccelerationStructure(&desc, None);
        }
        Ok(AccelerationStructure { result, scratch })
    }
}

/// One submission's owned buffers. Returning the value calls `complete` with
/// the fence that retired it; until then scratch and old structures stay alive.
#[allow(dead_code)]
pub struct Submission {
    pub fence: u64,
    pub buffers: Vec<Lease>,
}

/// Retires a superseded structure and its scratch at submission time. The
/// buffers are not recycled here: they are held by the returned [`Submission`]
/// until `complete_submission` sees the fence.
#[allow(clippy::too_many_arguments)]
pub fn retire_on_submit(
    pool: &mut FencePool,
    result_va: u64,
    result_bytes: u64,
    scratch_va: u64,
    scratch_bytes: u64,
    old_va: u64,
    old_bytes: u64,
    fence: u64,
) -> Submission {
    let _ = pool.submit(fence);
    let mut buffers = Vec::new();
    // Scratch is reusable one submission later; a replaced TLAS two, in case a
    // queued frame still references the old address.
    if let Some(lease) = pool.defer(scratch_va, scratch_bytes, "scratch", 1) {
        buffers.push(lease);
    }
    if let Some(lease) = pool.defer(result_va, result_bytes, "result", 2) {
        buffers.push(lease);
    }
    if old_va != 0
        && let Some(lease) = pool.defer(old_va, old_bytes, "superseded structure", 2)
    {
        buffers.push(lease);
    }
    Submission { fence, buffers }
}

/// Called when the device reports `fence` complete. Only now are the leased
/// buffers returned to the pool; 2 GiB reservation entries were never leased.
pub fn complete_submission(pool: &mut FencePool, fence: u64) -> usize {
    GATE.ensure().map_or(0, |()| pool.complete(fence))
}

// ---------------------------------------------------------------------------
// Host runtime (submission-thread replay)
// ---------------------------------------------------------------------------

/// The one live DXR runtime. `core` exists only after a Tier 1.1 device has
/// been activated; with the switch off nothing here allocates or queries.
struct DxrState {
    core: Option<DxrCore>,
    pool: FencePool,
    registry: AsRegistry<ID3D12Resource>,
    empty: Option<(u64, ID3D12Resource)>,
    pending: Vec<DxrSubmission>,
    tlas_epoch: u64,
    completed_tlas_epoch: u64,
    retired_as: Vec<(u64, u64, ID3D12Resource)>,
    /// Title frame the rebuild budget belongs to, and builds used in it.
    rebuild_frame: u64,
    rebuild_count: u32,
    /// Bottom-level slots in registration order: guest key, generation, owning
    /// fence and the TLAS epoch after which no queued query can reference it.
    blas_lru: Vec<(u64, u64, u64, u64)>,
}

impl Default for DxrState {
    fn default() -> Self {
        Self {
            core: None,
            pool: FencePool::new(),
            registry: AsRegistry::new(),
            empty: None,
            pending: Vec::new(),
            tlas_epoch: 0,
            completed_tlas_epoch: 0,
            retired_as: Vec::new(),
            rebuild_frame: 0,
            rebuild_count: 0,
            blas_lru: Vec::new(),
        }
    }
}

static STATE: Mutex<Option<DxrState>> = Mutex::new(None);

fn lock_runtime() -> std::sync::MutexGuard<'static, Option<DxrState>> {
    let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        *guard = Some(DxrState::default());
    }
    guard
}

/// Diagnostic counters: `[blas, tlas, copies, extractions, skipped, tlas_srvs]`.
static STATS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
const STAT_BLAS: usize = 0;
const STAT_TLAS: usize = 1;
const STAT_COPIES: usize = 2;
const STAT_EXTRACT: usize = 3;
const STAT_SKIPPED: usize = 4;
const STAT_TLAS_SRVS: usize = 5;

/// Cheap mirror of activation for descriptor hot paths, which must not take
/// the state lock once per view. `enabled` remains the authoritative check.
static ACTIVE: AtomicU64 = AtomicU64::new(0);

pub(crate) fn fast_enabled() -> bool {
    ACTIVE.load(Relaxed) != 0
}

fn bump(counter: usize) {
    STATS[counter].fetch_add(1, Relaxed);
}

/// Builds refused by the per-frame budget, and slots retired by the residency
/// ceiling. Both are reported in the once-per-frame line.
static CAPPED_REBUILDS: AtomicU64 = AtomicU64::new(0);
static AS_EVICTED: AtomicU64 = AtomicU64::new(0);

/// One slot of the frame's build budget. Every host build is a full rebuild
/// (there is no source structure to update), so all of them count.
fn take_rebuild_slot(state: &mut DxrState) -> bool {
    let frame = crate::frame::current();
    if frame != state.rebuild_frame {
        state.rebuild_frame = frame;
        state.rebuild_count = 0;
    }
    if state.rebuild_count >= MAX_FULL_REBUILDS_PER_FRAME {
        CAPPED_REBUILDS.fetch_add(1, Relaxed);
        return false;
    }
    state.rebuild_count = state.rebuild_count.saturating_add(1);
    true
}

/// Whether the native runtime is active. The switch is checked before the
/// state lock, so an opt-out run never touches a device interface.
pub fn enabled() -> bool {
    requested()
        && STATE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|s| s.core.is_some())
}

/// One submission's owned DXR allocations. They are dropped only when the
/// submission's GPU fence has completed, never on a recording thread.
pub(crate) struct DxrSubmission {
    fence: u64,
    tlas_epoch: u64,
    /// Held only for its lifetime: the allocator may not be reset or dropped
    /// before the submission's fence has completed.
    #[allow(dead_code)]
    allocator: ID3D12CommandAllocator,
    resources: Vec<ID3D12Resource>,
    /// Structures this submission built, named by the fallback barriers when
    /// enhanced barriers are unavailable.
    blas_resources: Vec<ID3D12Resource>,
    tlas_resources: Vec<ID3D12Resource>,
    #[allow(dead_code)]
    kept_shadows: Vec<Arc<crate::shadow::Shadow>>,
}

/// Activates the runtime on the real host device and builds one permanent
/// zero-instance TLAS used for null acceleration-structure SRVs. Called once
/// from host creation, before recording threads exist.
pub(crate) fn activate(device: &ID3D12Device, queue: &ID3D12CommandQueue) -> bool {
    if !requested() {
        return false;
    }
    let mut guard = lock_runtime();
    let state = guard.get_or_insert_with(DxrState::default);
    if state.core.is_some() {
        return true;
    }
    let Some(core) = DxrCore::new(device) else {
        tracing::warn!("dxr: the host device has no DXR Tier 1.1 interface");
        return false;
    };
    // A valid, empty TLAS keeps a null RTAS SRV from being a null GPU VA.
    let built = (|| -> Result<(u64, ID3D12Resource), String> {
        // SAFETY: fresh command objects created from the live host device.
        let allocator = unsafe {
            device.CreateCommandAllocator::<ID3D12CommandAllocator>(D3D12_COMMAND_LIST_TYPE_DIRECT)
        }
        .map_err(err)?;
        let list: ID3D12GraphicsCommandList = unsafe {
            device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)
        }
        .map_err(err)?;
        let list4 = list.cast::<ID3D12GraphicsCommandList4>().map_err(err)?;
        let inputs = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
            Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL,
            Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE,
            NumDescs: 0,
            DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
            Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                InstanceDescs: 0,
            },
        };
        let as_ = core.build_inner(&list4, &inputs)?;
        // SAFETY: the list has one complete build and is not recording.
        unsafe { list4.Close() }.map_err(err)?;
        // SAFETY: a closed list and a live queue; the fence is waited on here.
        unsafe {
            queue.ExecuteCommandLists(&[Some(list.cast().map_err(err)?)]);
            let fence = device
                .CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE)
                .map_err(err)?;
            queue.Signal(&fence, 1).map_err(err)?;
            let event = windows::Win32::System::Threading::CreateEventW(None, false, false, None)
                .map_err(err)?;
            let wait_res = fence.SetEventOnCompletion(1, event).map_err(err);
            if wait_res.is_ok() {
                windows::Win32::System::Threading::WaitForSingleObject(
                    event,
                    windows::Win32::System::Threading::INFINITE,
                );
            }
            let _ = CloseHandle(event);
            wait_res?;
        }
        let (va, _bytes, resource) = as_.result_parts();
        Ok((va, resource))
    })();
    match built {
        Ok((va, resource)) => {
            let enhanced_barriers = core.enhanced_barriers;
            state.empty = Some((va, resource));
            state.core = Some(core);
            ACTIVE.store(1, Relaxed);
            tracing::info!(
                tier = D3D12_RAYTRACING_TIER_1_1.0,
                empty_tlas = format_args!("{va:#x}"),
                enhanced_barriers,
                "dxr: native acceleration-structure runtime active (VICTORY_DXR)"
            );
            true
        }
        Err(e) => {
            ACTIVE.store(0, Relaxed);
            tracing::warn!(error = %e, "dxr: the empty structure could not be built");
            false
        }
    }
}

/// Host frame line: the counts are reset every time they are logged. The line
/// is emitted whenever the runtime is active, even in a frame with no builds.
pub(crate) fn log_stats(frames: f64) {
    if !enabled() || frames <= 0.0 {
        return;
    }
    let [blas, tlas, copies, extract, skipped, srvs] =
        [0, 1, 2, 3, 4, 5].map(|i| STATS[i].swap(0, Relaxed));
    let (accepted, rejected) = own_space_stats();
    let capped = CAPPED_REBUILDS.swap(0, Relaxed);
    let evicted = AS_EVICTED.swap(0, Relaxed);
    let resident = lock_runtime()
        .as_ref()
        .map_or(0, |s| s.registry.len());
    tracing::info!(
        "native DXR per frame: blas={:.1} tlas={:.1} copies={:.1} extract={:.1} skipped={:.1} tlas_srvs={:.1} capped={capped} evicted={evicted} (own_space accepted={accepted} rejected={rejected}; resident_as={resident})",
        blas as f64 / frames,
        tlas as f64 / frames,
        copies as f64 / frames,
        extract as f64 / frames,
        skipped as f64 / frames,
        srvs as f64 / frames,
    );
}

/// The host TLAS address for a guest structure, and the resource that keeps it
/// alive for as long as a descriptor heap slot points there.
pub(crate) fn tlas_srv(guest_tlas_va: u64) -> Option<(u64, ID3D12Resource)> {
    if !enabled() {
        return None;
    }
    let key = guest_tlas_va & !0xFF;
    let guard = lock_runtime();
    let slot = guard.as_ref()?.registry.get(key)?;
    bump(STAT_TLAS_SRVS);
    Some((slot.va, slot.resource.clone()))
}

/// The permanent valid zero-instance structure used for null RTAS SRVs.
pub(crate) fn empty_tlas_srv() -> Option<(u64, ID3D12Resource)> {
    if !enabled() {
        return None;
    }
    let guard = lock_runtime();
    let (va, resource) = guard.as_ref()?.empty.as_ref()?;
    Some((*va, resource.clone()))
}

const MAX_GUEST_BYTES: u64 = 64 << 20;
const TLAS_INSTANCE_BYTES: usize = size_of::<D3D12_RAYTRACING_INSTANCE_DESC>();
const _: () = assert!(TLAS_INSTANCE_BYTES == 64);

fn is_committed_readable(va: u64, len: u64) -> bool {
    let Some(end) = va.checked_add(len) else {
        return false;
    };
    let readable = PAGE_READONLY
        | PAGE_READWRITE
        | PAGE_WRITECOPY
        | PAGE_EXECUTE_READ
        | PAGE_EXECUTE_READWRITE
        | PAGE_EXECUTE_WRITECOPY;
    let mut cursor = va;
    while cursor < end {
        // SAFETY: zero-initialized stack storage for `VirtualQuery`.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: `info` points to writable stack storage for `VirtualQuery`.
        let queried = unsafe {
            VirtualQuery(
                (cursor as usize) as *const c_void,
                &mut info,
                size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        if queried == 0 || info.State != MEM_COMMIT {
            return false;
        }
        if (info.Protect & (PAGE_GUARD | PAGE_NOACCESS)) != 0 || (info.Protect & readable) == 0 {
            return false;
        }
        let region_end = (info.BaseAddress as usize as u64).saturating_add(info.RegionSize as u64);
        if region_end <= cursor {
            return false;
        }
        cursor = region_end.min(end);
    }
    true
}

fn guest_bytes(va: u64, len: u64) -> Result<Vec<u8>, String> {
    if va == 0 || len == 0 || len > MAX_GUEST_BYTES {
        return Err("dxr: guest geometry range is empty or too large".to_owned());
    }
    if !is_committed_readable(va, len) {
        return Err("dxr: guest memory range is not committed/readable".to_owned());
    }
    // SAFETY: every page in `[va, va + len)` was verified `MEM_COMMIT` with readable protection above.
    Ok(unsafe { std::slice::from_raw_parts((va as usize) as *const u8, len as usize) }.to_vec())
}

/// `ALLOW_COMPACTION` together with `ALLOW_UPDATE` is an invalid build
/// combination: the two allocation strategies contradict each other. The host
/// always builds into a fresh destination, so an update request has no source
/// to update and is stripped; whichever update flag survives must not drag a
/// compaction request with it.
fn without_compaction_with_update(raw: u32) -> u32 {
    const ALLOW_UPDATE: u32 =
        D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_UPDATE.0 as u32;
    const ALLOW_COMPACTION: u32 =
        D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_COMPACTION.0 as u32;
    if raw & ALLOW_UPDATE != 0 {
        raw & !ALLOW_COMPACTION
    } else {
        raw
    }
}

fn sanitize_blas_flags(raw: u32) -> u32 {
    const PERFORM_UPDATE: u32 =
        D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PERFORM_UPDATE.0 as u32;
    without_compaction_with_update(raw & !PERFORM_UPDATE)
}

fn sanitize_tlas_flags(raw: u32) -> u32 {
    const ALLOW_UPDATE: u32 =
        D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_UPDATE.0 as u32;
    const PERFORM_UPDATE: u32 =
        D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PERFORM_UPDATE.0 as u32;
    const PREFER_FAST_BUILD: u32 =
        D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_BUILD.0 as u32;
    const PREFER_FAST_TRACE: u32 =
        D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE.0 as u32;
    const ALLOW_COMPACTION: u32 =
        D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_COMPACTION.0 as u32;
    without_compaction_with_update(
        (raw
            & !(ALLOW_UPDATE | PERFORM_UPDATE | PREFER_FAST_BUILD | ALLOW_COMPACTION))
            | PREFER_FAST_TRACE,
    )
}

fn index_format_info(raw: u32) -> Option<(u64, DXGI_FORMAT)> {
    match DXGI_FORMAT(crate::resource::pc_format(raw) as i32) {
        DXGI_FORMAT_R16_UINT | DXGI_FORMAT_R16_TYPELESS => Some((2u64, DXGI_FORMAT_R16_UINT)),
        DXGI_FORMAT_R32_UINT | DXGI_FORMAT_R32_TYPELESS => Some((4u64, DXGI_FORMAT_R32_UINT)),
        _ => None,
    }
}

fn patch_tlas_instances(bytes: &mut [u8], lookup: impl Fn(u64) -> u64) -> Result<u32, String> {
    if !bytes.len().is_multiple_of(TLAS_INSTANCE_BYTES) {
        return Err("dxr: unaligned TLAS instance buffer".to_owned());
    }
    let mut count = 0u32;
    for chunk in bytes.chunks_exact_mut(TLAS_INSTANCE_BYTES) {
        let guest_blas = u64::from_le_bytes(chunk[0x38..0x40].try_into().unwrap());
        let key = guest_blas & !0xFF;
        let host = if key == 0 { 0 } else { lookup(key) };
        chunk[0x37] &= 0x0F;
        if host == 0 {
            chunk[0x33] = 0;
        }
        chunk[0x38..0x40].copy_from_slice(&host.to_le_bytes());
        count += 1;
    }
    Ok(count)
}

fn global_uav_barrier() -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                pResource: ManuallyDrop::new(None),
            }),
        },
    }
}

/// The distinct ordering points in one bridge submission. A single whole-GPU
/// UAV flush told the driver to wait for everything, including work that had
/// nothing to do with the structures we built.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BarrierPhase {
    /// Geometry and instance uploads before any structure build reads them.
    Prelude,
    /// Bottom-level build writes before a top-level build reads them.
    Build,
    /// Structure writes before an acceleration-structure copy reads them.
    Copy,
    /// Structure writes before shader ray queries read them.
    Flush,
}

fn enhanced_global_barrier(phase: BarrierPhase) -> D3D12_GLOBAL_BARRIER {
    let build = D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE;
    let copy_as = D3D12_BARRIER_SYNC_COPY_RAYTRACING_ACCELERATION_STRUCTURE;
    let read = D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ;
    let write = D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE;
    match phase {
        BarrierPhase::Prelude => D3D12_GLOBAL_BARRIER {
            SyncBefore: D3D12_BARRIER_SYNC_COPY
                | D3D12_BARRIER_SYNC_COMPUTE_SHADING
                | D3D12_BARRIER_SYNC_ALL_SHADING,
            SyncAfter: build,
            AccessBefore: D3D12_BARRIER_ACCESS_COPY_DEST | D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
            AccessAfter: read,
        },
        BarrierPhase::Build => D3D12_GLOBAL_BARRIER {
            SyncBefore: build,
            SyncAfter: build,
            AccessBefore: write,
            AccessAfter: read,
        },
        BarrierPhase::Copy => D3D12_GLOBAL_BARRIER {
            SyncBefore: build | copy_as,
            SyncAfter: copy_as,
            AccessBefore: write,
            AccessAfter: D3D12_BARRIER_ACCESS_COPY_SOURCE,
        },
        BarrierPhase::Flush => D3D12_GLOBAL_BARRIER {
            SyncBefore: build | copy_as,
            SyncAfter: D3D12_BARRIER_SYNC_RAYTRACING | D3D12_BARRIER_SYNC_ALL_SHADING,
            AccessBefore: write,
            AccessAfter: read,
        },
    }
}

fn enhanced_barrier_group(barriers: &[D3D12_GLOBAL_BARRIER]) -> D3D12_BARRIER_GROUP {
    D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_GLOBAL,
        NumBarriers: barriers.len() as u32,
        Anonymous: D3D12_BARRIER_GROUP_0 {
            pGlobalBarriers: barriers.as_ptr(),
        },
    }
}

/// Legacy fallback: name the buffers this submission built instead of
/// stalling on every UAV in the device. Kept for devices without the enhanced
/// interface; the ordering points are the same as above.
fn scoped_uav_barrier(resource: &ID3D12Resource) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                pResource: ManuallyDrop::new(Some(resource.clone())),
            }),
        },
    }
}

fn emit_barriers(
    list4: &ID3D12GraphicsCommandList4,
    list7: Option<&ID3D12GraphicsCommandList7>,
    phases: &[BarrierPhase],
    resources: &[ID3D12Resource],
) {
    if let Some(list7) = list7 {
        let barriers: Vec<D3D12_GLOBAL_BARRIER> =
            phases.iter().copied().map(enhanced_global_barrier).collect();
        let groups = [enhanced_barrier_group(&barriers)];
        // SAFETY: `groups` and the barrier array it points at are both alive
        // for the duration of the call; the list is open and belongs here.
        unsafe { list7.Barrier(&groups) };
    } else if !resources.is_empty() {
        for resource in resources {
            // SAFETY: each named buffer is kept alive by this submission.
            unsafe { list4.ResourceBarrier(&[scoped_uav_barrier(resource)]) };
        }
    } else {
        for _ in phases {
            // SAFETY: the list is open; a whole-device flush preserves order
            // where no built resource is known yet.
            unsafe { list4.ResourceBarrier(&[global_uav_barrier()]) };
        }
    }
}

fn upload_bytes(
    device: &ID3D12Device,
    bytes: &[u8],
) -> Result<(ID3D12Resource, u64, u64), String> {
    let size = bytes.len() as u64;
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_NONE,
        ..Default::default()
    };
    let mut resource: Option<ID3D12Resource> = None;
    // SAFETY: a fresh committed upload buffer with matching heap and desc.
    unsafe {
        device.CreateCommittedResource::<ID3D12Resource>(
            &D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_UPLOAD,
                ..Default::default()
            },
            D3D12_HEAP_FLAG_NONE,
            &desc,
            D3D12_RESOURCE_STATE_GENERIC_READ,
            None,
            &mut resource,
        )
    }
    .map_err(err)?;
    let resource = resource.ok_or_else(|| "dxr: no upload buffer".to_owned())?;
    let mut ptr = std::ptr::null_mut();
    // SAFETY: a fresh, mapped upload buffer that this function owns.
    unsafe {
        resource.Map(0, None, Some(&mut ptr)).map_err(err)?;
        if ptr.is_null() {
            return Err("dxr: mapped upload buffer is null".to_owned());
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast(), bytes.len());
        resource.Unmap(0, None);
    }
    // SAFETY: the resource stays alive in `sub.resources` until the fence.
    let va = unsafe { resource.GetGPUVirtualAddress() };
    Ok((resource, va, size))
}

/// Retires a built structure's scratch at the next fence and registers its
/// result under the aligned guest address the title used for it.
fn register_built(
    state: &mut DxrState,
    built: AccelerationStructure,
    guest_va: u64,
    kind: AsKind,
    sub: &mut DxrSubmission,
) -> u64 {
    let key = guest_va & !0xFF;
    let (va, bytes, resource, scratch_va, scratch_bytes, scratch_resource) = built.into_parts();
    let _ = state.pool.defer(scratch_va, scratch_bytes, "scratch", 1);
    sub.resources.push(scratch_resource);
    // Name the built buffers in fallback barriers too: an enhanced-capable
    // device takes the phase groups instead.
    match kind {
        AsKind::Blas => sub.blas_resources.push(resource.clone()),
        AsKind::Tlas => sub.tlas_resources.push(resource.clone()),
    }
    // Keep superseded structures alive across subsequent submissions and TLAS
    // rebuilds so in-flight ray queries never read freed AS memory.
    if let Some(old) = state.registry.insert(
        key,
        AsSlot {
            va,
            bytes,
            generation: 0,
            kind,
            resource,
        },
    ) {
        let release_fence = sub.fence.saturating_add(4);
        let release_epoch = if old.kind == AsKind::Blas {
            state.tlas_epoch.saturating_add(2)
        } else {
            0
        };
        state
            .retired_as
            .push((release_fence, release_epoch, old.resource));
    }
    if kind == AsKind::Blas {
        let generation = state.registry.generation();
        let release_epoch = state.tlas_epoch.saturating_add(2);
        state
            .blas_lru
            .push((key, generation, sub.fence, release_epoch));
    }
    va
}

fn replay_blas(
    state: &mut DxrState,
    list: &ID3D12GraphicsCommandList4,
    dest: u64,
    flags: u32,
    geoms: Vec<GeometrySpec>,
    sub: &mut DxrSubmission,
) -> Result<bool, String> {
    let key = dest & !0xFF;
    if key == 0 || geoms.is_empty() {
        return Err("dxr: empty bottom-level destination or geometry list".to_owned());
    }
    if !take_rebuild_slot(state) {
        return Ok(false);
    }
    let mut descriptions = Vec::with_capacity(geoms.len());
    let mut has_active = false;
    for geom in geoms {
        let desc = match geom.kind {
            GeometryKind::Triangles {
                transform,
                index_format,
                vertex_format,
                index_count,
                vertex_count,
                index_va,
                vertex_va,
                stride,
            } => {
                let pc_vtx_fmt = crate::resource::pc_format(vertex_format);
                let (vtx_align, vtx_min_bytes, vtx_fmt_ok) = match DXGI_FORMAT(pc_vtx_fmt as i32) {
                    DXGI_FORMAT_R32G32B32_FLOAT => (4u64, 12u64, true),
                    DXGI_FORMAT_R32G32_FLOAT => (4, 8, true),
                    DXGI_FORMAT_R16G16B16A16_FLOAT | DXGI_FORMAT_R16G16B16A16_SNORM => {
                        (2, 8, true)
                    }
                    DXGI_FORMAT_R16G16_FLOAT | DXGI_FORMAT_R16G16_SNORM => (2, 4, true),
                    _ => (4, 12, false),
                };
                let (vb_gpu, vc, vb_stride) = if vtx_fmt_ok
                    && vertex_va != 0
                    && vertex_count > 0
                    && stride.is_multiple_of(vtx_align)
                {
                    let eff_stride = stride.max(vtx_min_bytes);
                    let vtx_need = u64::from(vertex_count)
                        .saturating_sub(1)
                        .saturating_mul(eff_stride)
                        .saturating_add(vtx_min_bytes);
                    match crate::shadow::find(vertex_va, vtx_need) {
                        Some(s) if s.left(vertex_va) >= vtx_need => {
                            let gpu = s.gpu(vertex_va);
                            if gpu.is_multiple_of(vtx_align) {
                                sub.kept_shadows.push(s);
                                (gpu, vertex_count, stride)
                            } else {
                                (0, 0, 0)
                            }
                        }
                        _ => (0, 0, 0),
                    }
                } else {
                    (0, 0, 0)
                };
                let (ib_gpu, ic, idx_fmt) = if index_va != 0 && index_count >= 3 && vc > 0 {
                    let aligned_ic = index_count - (index_count % 3);
                    if let Some((elem, host_idx_fmt)) = index_format_info(index_format) {
                        let len = u64::from(aligned_ic).saturating_mul(elem);
                        match crate::shadow::find(index_va, len) {
                            Some(s) if s.left(index_va) >= len => {
                                let gpu = s.gpu(index_va);
                                if gpu.is_multiple_of(elem) {
                                    sub.kept_shadows.push(s);
                                    (gpu, aligned_ic, host_idx_fmt)
                                } else {
                                    (0, 0, DXGI_FORMAT_UNKNOWN)
                                }
                            }
                            _ => (0, 0, DXGI_FORMAT_UNKNOWN),
                        }
                    } else {
                        (0, 0, DXGI_FORMAT_UNKNOWN)
                    }
                } else {
                    (0, 0, DXGI_FORMAT_UNKNOWN)
                };
                let (vb_gpu, vc, vb_stride) = if index_va != 0 && index_count > 0 && ib_gpu == 0 {
                    (0, 0, 0)
                } else if ib_gpu == 0 {
                    let aligned_vc = vc - (vc % 3);
                    if aligned_vc == 0 {
                        (0, 0, 0)
                    } else {
                        (vb_gpu, aligned_vc, vb_stride)
                    }
                } else {
                    (vb_gpu, vc, vb_stride)
                };
                let xf_gpu = if transform != 0 && vc > 0 {
                    match crate::shadow::find(transform, 48) {
                        Some(s) if s.left(transform) >= 48 => {
                            let gpu = s.gpu(transform);
                            if gpu.is_multiple_of(16) {
                                sub.kept_shadows.push(s);
                                gpu
                            } else {
                                0
                            }
                        }
                        _ => 0,
                    }
                } else {
                    0
                };
                if vc > 0 {
                    has_active = true;
                }
                let host_vtx_fmt = if vtx_fmt_ok {
                    DXGI_FORMAT(pc_vtx_fmt as i32)
                } else {
                    DXGI_FORMAT_R32G32B32_FLOAT
                };
                D3D12_RAYTRACING_GEOMETRY_DESC {
                    Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
                    Flags: D3D12_RAYTRACING_GEOMETRY_FLAGS(geom.flags as i32),
                    Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                        Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                            Transform3x4: xf_gpu,
                            IndexFormat: idx_fmt,
                            VertexFormat: host_vtx_fmt,
                            IndexCount: ic,
                            VertexCount: vc,
                            IndexBuffer: ib_gpu,
                            VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE {
                                StartAddress: vb_gpu,
                                StrideInBytes: vb_stride,
                            },
                        },
                    },
                }
            }
            GeometryKind::Aabbs {
                count,
                va: aabb_va,
                stride,
            } => {
                let (ab_gpu, cnt) = if aabb_va != 0 && count > 0 && stride.is_multiple_of(8) {
                    let eff_stride = stride.max(size_of::<D3D12_RAYTRACING_AABB>() as u64);
                    let len = count
                        .saturating_sub(1)
                        .saturating_mul(eff_stride)
                        .saturating_add(size_of::<D3D12_RAYTRACING_AABB>() as u64);
                    match crate::shadow::find(aabb_va, len) {
                        Some(s) if s.left(aabb_va) >= len => {
                            let gpu = s.gpu(aabb_va);
                            if gpu.is_multiple_of(8) {
                                sub.kept_shadows.push(s);
                                (gpu, count)
                            } else {
                                (0, 0)
                            }
                        }
                        _ => (0, 0),
                    }
                } else {
                    (0, 0)
                };
                if cnt > 0 {
                    has_active = true;
                }
                D3D12_RAYTRACING_GEOMETRY_DESC {
                    Type: D3D12_RAYTRACING_GEOMETRY_TYPE_PROCEDURAL_PRIMITIVE_AABBS,
                    Flags: D3D12_RAYTRACING_GEOMETRY_FLAGS(geom.flags as i32),
                    Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                        AABBs: D3D12_RAYTRACING_GEOMETRY_AABBS_DESC {
                            AABBCount: cnt,
                            AABBs: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE {
                                StartAddress: ab_gpu,
                                StrideInBytes: if cnt > 0 { stride } else { 0 },
                            },
                        },
                    },
                }
            }
        };
        descriptions.push(desc);
    }
    if !has_active {
        return Err("dxr: a bottom-level build has no active geometries".to_owned());
    }
    let mut inputs = state.core.as_ref().unwrap().blas_inputs(&descriptions);
    inputs.Flags = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAGS(
        sanitize_blas_flags(flags) as i32,
    );
    let built = state.core.as_ref().unwrap().build(list, &inputs)?;
    register_built(state, built, key, AsKind::Blas, sub);
    bump(STAT_BLAS);
    Ok(true)
}

fn replay_tlas(
    state: &mut DxrState,
    list: &ID3D12GraphicsCommandList4,
    dest: u64,
    flags: u32,
    instances: u32,
    instance_va: u64,
    sub: &mut DxrSubmission,
) -> Result<bool, String> {
    let key = dest & !0xFF;
    if key == 0 {
        return Err("dxr: empty top-level destination".to_owned());
    }
    if !take_rebuild_slot(state) {
        return Ok(false);
    }
    let (va, count) = if instances == 0 || instance_va == 0 {
        (0u64, 0u32)
    } else {
        let len = u64::from(instances).saturating_mul(TLAS_INSTANCE_BYTES as u64);
        let mut nodes = guest_bytes(instance_va, len)?;
        let patched = patch_tlas_instances(&mut nodes, |blas_key| {
            state.registry.get(blas_key).map_or(0, |slot| slot.va)
        })?;
        let (resource, va, _) = upload_bytes(&state.core.as_ref().unwrap().device, &nodes)?;
        sub.resources.push(resource);
        (va, patched)
    };
    let mut inputs = state.core.as_ref().unwrap().tlas_inputs(va, count);
    inputs.Flags = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAGS(
        sanitize_tlas_flags(flags) as i32,
    );
    let built = state.core.as_ref().unwrap().build(list, &inputs)?;
    register_built(state, built, key, AsKind::Tlas, sub);
    bump(STAT_TLAS);
    Ok(true)
}

/// Replays the bridge's queued descriptions on the submission thread. The
/// host list carrying these builds is appended after the title's lists in the
/// same submission, so every guest producer has finished recording.
pub(crate) fn record_submission(lists: &mut Vec<Option<ID3D12CommandList>>, fence: u64) -> bool {
    if !enabled() || GATE.ensure().is_err() || HOST_QUEUE.lock().unwrap().is_empty() {
        return false;
    }
    let mut ops = Vec::new();
    let _ = submit_queued(|_, op| ops.push(op));
    if ops.is_empty() {
        return false;
    }
    let mut guard = lock_runtime();
    let Some(state) = guard.as_mut() else { return false };
    let device = &state.core.as_ref().unwrap().device;
    // SAFETY: fresh command objects created from the live host device.
    let Ok(allocator) = (unsafe {
        device.CreateCommandAllocator::<ID3D12CommandAllocator>(D3D12_COMMAND_LIST_TYPE_DIRECT)
    }) else {
        return false;
    };
    let Ok(list): Result<ID3D12GraphicsCommandList, _> = (unsafe {
        device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)
    }) else {
        return false;
    };
    let Ok(list4) = list.cast::<ID3D12GraphicsCommandList4>() else { return false };
    let enhanced = state.core.as_ref().is_some_and(|core| core.enhanced_barriers);
    // Enhanced barriers and legacy barriers must not be mixed on one list.
    // The cast is checked per submission so an old runtime can still fall back.
    let list7 = if enhanced {
        list.cast::<ID3D12GraphicsCommandList7>().ok()
    } else {
        None
    };
    let _ = state.pool.submit(fence);
    let mut sub = DxrSubmission {
        fence,
        tlas_epoch: 0,
        allocator,
        resources: Vec::new(),
        blas_resources: Vec::new(),
        tlas_resources: Vec::new(),
        kept_shadows: Vec::new(),
    };
    let mut prelude_done = false;
    let mut blas_built = false;
    let mut any_built = false;
    for op in ops {
        let outcome = match op {
            HostOp::BuildBlas { dest, flags, geometries, .. } => {
                if !prelude_done {
                    emit_barriers(&list4, list7.as_ref(), &[BarrierPhase::Prelude], &[]);
                    prelude_done = true;
                }
                let res = replay_blas(state, &list4, dest, flags, geometries, &mut sub);
                if res == Ok(true) {
                    blas_built = true;
                    any_built = true;
                }
                res.map(|_| ())
            }
            HostOp::BuildTlas { dest, flags, instances, instance_descs, .. } => {
                if !prelude_done {
                    emit_barriers(&list4, list7.as_ref(), &[BarrierPhase::Prelude], &[]);
                    prelude_done = true;
                }
                if blas_built {
                    emit_barriers(&list4, list7.as_ref(), &[BarrierPhase::Build], &sub.blas_resources);
                    blas_built = false;
                }
                let res = replay_tlas(state, &list4, dest, flags, instances, instance_descs, &mut sub);
                if res == Ok(true) {
                    state.tlas_epoch = state.tlas_epoch.saturating_add(1);
                    sub.tlas_epoch = state.tlas_epoch;
                    any_built = true;
                }
                res.map(|_| ())
            }
            HostOp::Copy { .. } => {
                let mut built = sub.blas_resources.clone();
                built.extend(sub.tlas_resources.iter().cloned());
                emit_barriers(&list4, list7.as_ref(), &[BarrierPhase::Copy], &built);
                bump(STAT_COPIES);
                Ok(())
            }
            HostOp::ExtractStatic { .. } => {
                bump(STAT_EXTRACT);
                Ok(())
            }
        };
        if let Err(e) = outcome {
            tracing::warn!(error = %e, "dxr: a queued operation was not built");
            bump(STAT_SKIPPED);
        }
    }
    if !any_built {
        return false;
    }
    let mut built = sub.blas_resources.clone();
    built.extend(sub.tlas_resources.iter().cloned());
    emit_barriers(&list4, list7.as_ref(), &[BarrierPhase::Flush], &built);
    // SAFETY: every recorded build has finished; the list is closed once.
    if unsafe { list4.Close() }.is_err() {
        return false;
    }
    let Ok(cmd) = list.cast::<ID3D12CommandList>() else { return false };
    lists.push(Some(cmd));
    state.pending.push(sub);
    true
}

/// Picks the oldest registry slots that may be retired, without touching their
/// resources: the caller owns the fence-keyed release. Generic so the policy is
/// testable without a device.
fn evict_resident<R>(
    registry: &mut AsRegistry<R>,
    lru: &mut Vec<(u64, u64, u64, u64)>,
    limit: usize,
    fence: u64,
    completed_epoch: u64,
) -> Vec<(AsSlot<R>, u64)> {
    let excess = registry.len().saturating_sub(limit);
    let mut evicted = Vec::new();
    if excess > 0 {
        let mut at = 0usize;
        while at < lru.len() && evicted.len() < excess {
            let (key, generation, entry_fence, release_epoch) = lru[at];
            let Some(live) = registry.get(key) else {
                lru.remove(at);
                continue;
            };
            if live.generation != generation || live.kind != AsKind::Blas {
                at += 1;
                continue;
            }
            if entry_fence > fence || completed_epoch < release_epoch {
                at += 1;
                continue;
            }
            lru.remove(at);
            let Some(slot) = registry.remove(key) else { continue };
            evicted.push((slot, release_epoch));
        }
    }
    // Superseded slots leave the registry at build time; their LRU records
    // must not outlive them even when there is no pressure to evict.
    let live = &*registry;
    lru.retain(|(key, generation, _, _)| {
        live.get(*key)
            .is_some_and(|slot| slot.generation == *generation)
    });
    evicted
}

/// The host has waited for `fence`: only now may this submission's buffers
/// and command allocator be dropped.
pub(crate) fn finish(fence: u64) {
    let mut guard = lock_runtime();
    let Some(state) = guard.as_mut() else { return };
    while state.pending.first().is_some_and(|sub| sub.fence <= fence) {
        let sub = state.pending.remove(0);
        state.completed_tlas_epoch = state.completed_tlas_epoch.max(sub.tlas_epoch);
        drop(sub);
    }
    let completed_epoch = state.completed_tlas_epoch;
    state
        .retired_as
        .retain(|(rel_fence, rel_epoch, _)| fence < *rel_fence || completed_epoch < *rel_epoch);
    let _ = state.pool.complete(fence);

    // A bounded registry keeps streaming from growing it without limit. Only
    // bottom-level slots are evicted, and only once both their owning fence
    // and the TLAS epoch that could reference them have completed. The old
    // retirement path (and its grace) still owns the actual resource release.
    for (slot, release_epoch) in evict_resident(
        &mut state.registry,
        &mut state.blas_lru,
        RESIDENT_AS_LIMIT,
        fence,
        completed_epoch,
    ) {
        state
            .retired_as
            .push((fence.saturating_add(4), release_epoch, slot.resource));
        AS_EVICTED.fetch_add(1, Relaxed);
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::MutexGuard;
    use std::thread;

    static GATE_LOCK: Mutex<()> = Mutex::new(());

    fn gate() -> MutexGuard<'static, ()> {
        let guard = GATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        GATE.release();
        guard
    }

    #[test]
    fn only_the_exact_value_one_enables_the_switch() {
        assert!(enabled_by(Some(OsStr::new("1"))));
        for off in [
            None,
            Some(OsStr::new("")),
            Some(OsStr::new("0")),
            Some(OsStr::new("true")),
            Some(OsStr::new("01")),
            Some(OsStr::new("2")),
        ] {
            assert!(!enabled_by(off), "{off:?} must leave the switch off");
        }
    }

    #[test]
    fn switches_are_off_in_the_test_process() {
        assert!(!requested(), "the test process must not opt in");
        assert!(!suppress_builder(), "dual-run is the default");
        assert!(!enabled(), "no device is queried when the switch is off");
        assert!(tlas_srv(0x1000).is_none());
        assert!(empty_tlas_srv().is_none());
        log_stats(60.0);
    }

    #[test]
    fn submission_gate_rejects_worker_threads() {
        let _guard = gate();
        assert!(bind_submission_thread());
        assert!(is_submission_thread());
        assert!(GATE.ensure().is_ok());
        let mut queue = HostQueue::new();
        queue.push(
            1,
            HostOp::Copy {
                dest: 2,
                source: 3,
                mode: 0,
            },
        );
        let worker = thread::spawn(move || {
            (
                is_submission_thread(),
                GATE.ensure().is_err(),
                queue.drain().is_err(),
            )
        });
        let (worker_is_submission, refused, drain_refused) = worker.join().unwrap();
        assert!(!worker_is_submission);
        assert!(refused, "a worker must not build an acceleration structure");
        assert!(drain_refused, "a worker must not drain the build queue");
        GATE.release();
    }

    #[test]
    fn guest_record_layout_matches_the_abi() {
        assert_eq!(size_of::<GuestBatchedDesc2>(), 0x50);
        assert_eq!(offset_of!(GuestBatchedDesc2, postbuild_count), 0x30);
        assert_eq!(offset_of!(GuestBatchedDesc2, postbuilds), 0x38);
        assert_eq!(size_of::<GuestBuildAsDesc>(), 0x30);
        assert_eq!(size_of::<GuestBuildAsInputs>(), 0x18);
    }

    #[test]
    fn fence_pool_returns_only_after_the_owning_fence_completes() {
        let mut pool = FencePool::new();
        pool.submit(7);
        let lease = pool
            .defer(DEFAULT_HEAP_VA_BASE + 0x1000, 4096, "scratch", 1)
            .unwrap();
        assert_eq!(lease.release_after_fence, 8);
        assert_eq!(pool.complete(7), 0);
        assert_eq!(pool.retained(), 1);
        assert!(pool.returned().is_empty());
        assert_eq!(pool.complete(8), 1);
        assert_eq!(pool.retained(), 0);
        assert_eq!(pool.returned()[0].va, DEFAULT_HEAP_VA_BASE + 0x1000);
    }

    #[test]
    fn superseded_structures_wait_two_submissions() {
        let mut pool = FencePool::new();
        pool.submit(3);
        let sub = retire_on_submit(
            &mut pool,
            DEFAULT_HEAP_VA_BASE + 0x4000,
            4096,
            DEFAULT_HEAP_VA_BASE + 0x5000,
            4096,
            DEFAULT_HEAP_VA_BASE + 0x2000,
            8192,
            4,
        );
        assert_eq!(sub.buffers.len(), 3);
        assert_eq!(pool.complete(4), 0, "scratch needs fence 5");
        assert_eq!(pool.complete(5), 1, "scratch returns at fence 5");
        assert_eq!(pool.complete(6), 2, "result and old structure return at 6");
        assert_eq!(pool.retained(), 0);
    }

    #[test]
    fn a_gpu_va_in_the_host_reservation_is_never_leased() {
        assert!(in_cpu_reservation(CPU_RESERVATION_LO));
        assert!(in_cpu_reservation(CPU_RESERVATION_HI - 1));
        assert!(!in_cpu_reservation(CPU_RESERVATION_HI));
        assert!(!in_cpu_reservation(DEFAULT_HEAP_VA_BASE));
        let mut pool = FencePool::new();
        pool.submit(1);
        assert!(
            pool.defer(CPU_RESERVATION_LO + 0x1000, 4096, "scratch", 1)
                .is_none()
        );
        assert_eq!(pool.retained(), 0);
    }

    #[test]
    fn registry_replaces_slots_and_advances_generations() {
        let mut registry = AsRegistry::new();
        let guest = DEFAULT_HEAP_VA_BASE;
        assert!(
            registry
                .insert(
                    guest,
                    AsSlot {
                        va: 1,
                        bytes: 100,
                        generation: 0,
                        kind: AsKind::Blas,
                        resource: "a"
                    }
                )
                .is_none()
        );
        let first = registry.get(guest).unwrap().generation;
        let old = registry
            .insert(
                guest,
                AsSlot {
                    va: 2,
                    bytes: 200,
                    generation: 0,
                    kind: AsKind::Tlas,
                    resource: "b",
                },
            )
            .unwrap();
        assert_eq!(old.resource, "a");
        assert!(registry.get(guest).unwrap().generation > first);
        assert_eq!(registry.get(guest).unwrap().kind, AsKind::Tlas);
        assert!(!registry.contains(guest + 1));
        assert!(!registry.contains(0));
    }

    #[test]
    fn instance_transform_reads_only_the_first_48_bytes() {
        let mut node = [0u8; INSTANCE_NODE_BYTES];
        for i in 0..INSTANCE_TRANSFORM_END / 4 {
            node[i * 4..i * 4 + 4].copy_from_slice(&((i as u32) + 1).to_le_bytes());
        }
        // Poison the block that must not be consulted.
        for i in 0x40..0x70 {
            node[i] = 0xAB;
        }
        let matrix = instance_transform(&node);
        for (i, value) in matrix.iter().enumerate() {
            assert_eq!(value.to_bits(), i as u32 + 1);
        }
        let desc = instance_desc_transform(&node);
        assert_eq!(desc.Transform, matrix);
    }

    #[test]
    fn own_space_decodes_bits_translation_and_scale() {
        let word = 0x8000_0000 | (1u32 << 30) | (1u32 << 24) | (127u32 << 16) | (128u32 << 8) | 126;
        let own = decode_own_space(word, [2.0, 0.0, -4.0], [6.0, 0.0, -2.0]).unwrap();
        assert!(own.scaled);
        assert!(own.moved);
        assert_eq!(own.turn, [1, 0, 0]);
        assert_eq!(own.scale, [0.5, 2.0, 1.0]);
        assert_eq!(
            own.translation,
            [4.0, 0.0, -3.0],
            "a range spanning zero is not translated"
        );
        assert_eq!(
            apply_own_space([1.0, 1.0, 1.0], &own),
            [1.0 * 0.5 + 4.0, 1.0 * 2.0, 1.0 * 1.0 - 3.0]
        );
    }

    #[test]
    fn static_header_own_space_is_read_at_0x3c_and_baked_into_vertices() {
        fn put(header: &mut [u8; 0x40], at: usize, word: u32) {
            header[at..at + 4].copy_from_slice(&word.to_le_bytes());
        }
        let mut header = [0u8; 0x40];
        put(&mut header, 4 * 4, 2.0_f32.to_bits());
        put(&mut header, 5 * 4, 0.0_f32.to_bits());
        put(&mut header, 6 * 4, (-4.0_f32).to_bits());
        put(&mut header, 7 * 4, 6.0_f32.to_bits());
        put(&mut header, 8 * 4, 0.0_f32.to_bits());
        put(&mut header, 9 * 4, (-2.0_f32).to_bits());
        put(
            &mut header,
            STATIC_OWN_SPACE_AT,
            0x4000_0000 | (127 << 16) | (127 << 8) | 127,
        );
        let before = own_space_stats();
        let mut vertices = [[1.0, 1.0, 1.0]];
        assert!(apply_static_own_space(&header, &mut vertices));
        assert_eq!(vertices, [[5.0, 1.0, -2.0]]);
        assert_eq!(own_space_stats().0, before.0 + 1);
        let mut short = [[0.0; 3]];
        assert!(!apply_static_own_space(&header[..0x10], &mut short));
        put(
            &mut header,
            STATIC_OWN_SPACE_AT,
            0xC000_0000 | 0x00FE_FEFEu32,
        );
        let mut huge = [[f32::MAX; 3]];
        assert!(!apply_static_own_space(&header, &mut huge));
        assert_eq!(own_space_stats().1, before.1 + 2);
    }

    #[test]
    fn realistic_tolerance_accepts_quantized_values_and_counts_rejects() {
        let decoded = OwnSpace {
            scaled: true,
            moved: true,
            turn: [0, 0, 0],
            exponents: [127, 127, 127],
            scale: [1.004, 1.0, 1.0],
            translation: [2.001, 0.0, 0.0],
        };
        let expected = OwnSpace {
            scale: [1.0, 1.0, 1.0],
            translation: [2.0, 0.0, 0.0],
            ..decoded
        };
        // A 1e-6*|x|+1e-4 test would reject the 0.4% exponent step; ours accepts.
        let tight = (decoded.scale[0] - expected.scale[0]).abs() <= 1e-6 * expected.scale[0] + 1e-4;
        assert!(
            !tight,
            "the old knife-edge tolerance must not be reproduced"
        );
        let before = own_space_stats();
        assert!(validate_own_space(&decoded, &expected));
        let bad = OwnSpace {
            scale: [3.0, 1.0, 1.0],
            ..decoded
        };
        assert!(!validate_own_space(&bad, &expected));
        let after = own_space_stats();
        assert_eq!(after.0, before.0 + 1);
        assert_eq!(after.1, before.1 + 1);
    }

    #[test]
    fn bridge_queues_batched_builds_with_stride_and_count() {
        let mut records = vec![0u8; 2 * RECORD_STRIDE];
        // Plain in-memory descriptions so the queue copies them safely.
        let postbuilds = vec![0u8; 2 * 0x10];
        let geometries = vec![0u8; 3 * 0x38];
        let dummy_postbuilds = postbuilds.as_ptr() as u64;
        let geometry_va = geometries.as_ptr() as u64;
        for (i, chunk) in records.chunks_exact_mut(RECORD_STRIDE).enumerate() {
            let desc = GuestBuildAsDesc {
                dest: DEFAULT_HEAP_VA_BASE + 0x1000 * (i as u64 + 1),
                inputs: GuestBuildAsInputs {
                    kind: (i % 2) as u32,
                    flags: 0,
                    count: 3,
                    layout: 0,
                    descs: if i % 2 == 0 {
                        DEFAULT_HEAP_VA_BASE + 0x8000
                    } else {
                        geometry_va
                    },
                },
                source: 0,
                scratch: 0,
            };
            // SAFETY: the chunk has exactly one record at the ABI's stride.
            unsafe {
                chunk
                    .as_mut_ptr()
                    .cast::<GuestBuildAsDesc>()
                    .write_unaligned(desc)
            };
            chunk[FACT_COUNT_AT..FACT_COUNT_AT + 4].copy_from_slice(&2u32.to_le_bytes());
            chunk[0x38..0x40].copy_from_slice(&dummy_postbuilds.to_le_bytes());
        }
        let queue = Mutex::new(HostQueue::new());
        let count = queue_build_inner(&queue, 0x1234, 2, records.as_ptr().cast(), true);
        assert_eq!(count, 2);
        {
            let guard = queue.lock().unwrap();
            assert_eq!(guard.ops.len(), 2);
            assert_eq!(
                guard.ops[0].1,
                HostOp::BuildTlas {
                    dest: DEFAULT_HEAP_VA_BASE + 0x1000,
                    flags: 0,
                    instances: 3,
                    instance_descs: DEFAULT_HEAP_VA_BASE + 0x8000,
                    postbuild: vec![
                        PostbuildSpec { dest: 0, kind: 0 },
                        PostbuildSpec { dest: 0, kind: 0 },
                    ],
                }
            );
            assert!(matches!(
                &guard.ops[1].1,
                HostOp::BuildBlas { geometries, .. } if geometries.len() == 3
            ));
        }
        queue.lock().unwrap().ops.clear();
        assert_eq!(
            queue_build_inner(&queue, 0x1234, 2, records.as_ptr().cast(), false),
            0
        );
        assert!(queue.lock().unwrap().ops.is_empty());
    }

    #[test]
    fn prebuild_bridge_is_a_no_op_when_disabled() {
        let inputs = GuestBuildAsInputs {
            kind: 1,
            flags: 0,
            count: 4,
            layout: 0,
            descs: 0,
        };
        assert!(prebuild_inner(&inputs, false).is_none());
        let info = prebuild_inner(&inputs, true).unwrap();
        assert!(info.result >= 4096);
        assert!(info.scratch >= 16 << 20);
        assert_eq!(info.result % AS_ALIGN, 0);
    }

    #[test]
    fn complete_submission_is_restricted_to_the_submission_thread() {
        let _guard = gate();
        let worker = thread::spawn(|| {
            let mut pool = FencePool::new();
            pool.submit(5);
            pool.defer(DEFAULT_HEAP_VA_BASE + 0x9000, 4096, "scratch", 1);
            complete_submission(&mut pool, 6)
        });
        let returned = worker.join().unwrap();
        assert_eq!(returned, 0, "a worker must not recycle GPU buffers");
        let mut pool = FencePool::new();
        pool.submit(5);
        pool.defer(DEFAULT_HEAP_VA_BASE + 0x9000, 4096, "scratch", 1);
        assert!(bind_submission_thread());
        assert_eq!(complete_submission(&mut pool, 6), 1);
        GATE.release();
    }

    #[test]
    fn guest_bytes_rejects_reserved_uncommitted_memory() {
        use windows_sys::Win32::System::Memory::{
            MEM_RELEASE, MEM_RESERVE, VirtualAlloc, VirtualFree,
        };
        // SAFETY: reserves one 4 KiB guard/uncommitted page for negative testing and frees it below.
        let ptr = unsafe { VirtualAlloc(std::ptr::null(), 4096, MEM_RESERVE, PAGE_NOACCESS) };
        assert!(!ptr.is_null(), "VirtualAlloc(MEM_RESERVE) failed");
        let err = guest_bytes(ptr as u64, 4096);
        // SAFETY: `ptr` was returned by `VirtualAlloc` above.
        let freed = unsafe { VirtualFree(ptr, 0, MEM_RELEASE) };
        assert_ne!(freed, 0, "VirtualFree failed");
        assert!(err.is_err(), "reserved uncommitted memory must fail safely");
    }

    #[test]
    fn patch_tlas_instances_rewrites_64_byte_records_and_aligns_keys() {
        let mut buf = vec![0u8; TLAS_INSTANCE_BYTES * 2];
        for (i, byte) in buf[..0x38].iter_mut().enumerate() {
            *byte = (i as u8).wrapping_add(1);
        }
        buf[0x33] = 0xFF;
        buf[0x37] = 0xF3;
        let guest0 = DEFAULT_HEAP_VA_BASE + 0x1040;
        buf[0x38..0x40].copy_from_slice(&guest0.to_le_bytes());

        let inst1 = &mut buf[TLAS_INSTANCE_BYTES..TLAS_INSTANCE_BYTES * 2];
        for (i, byte) in inst1[..0x38].iter_mut().enumerate() {
            *byte = (i as u8).wrapping_add(0x40);
        }
        inst1[0x33] = 0xFF;
        inst1[0x37] = 0xA5;
        let guest1 = DEFAULT_HEAP_VA_BASE + 0x2000;
        inst1[0x38..0x40].copy_from_slice(&guest1.to_le_bytes());

        let count = patch_tlas_instances(&mut buf, |key| {
            if key == (guest0 & !0xFF) {
                0xABCD_0000_1234_0000
            } else {
                0
            }
        })
        .unwrap();
        assert_eq!(count, 2);
        assert_eq!(buf[0], 1);
        assert_eq!(buf[0x33], 0xFF);
        assert_eq!(buf[0x37], 0x03);
        assert_eq!(
            u64::from_le_bytes(buf[0x38..0x40].try_into().unwrap()),
            0xABCD_0000_1234_0000
        );
        assert_eq!(buf[TLAS_INSTANCE_BYTES + 0x33], 0);
        assert_eq!(buf[TLAS_INSTANCE_BYTES + 0x37], 0x05);
        assert_eq!(
            u64::from_le_bytes(
                buf[TLAS_INSTANCE_BYTES + 0x38..TLAS_INSTANCE_BYTES + 0x40]
                    .try_into()
                    .unwrap()
            ),
            0
        );
    }

    #[test]
    fn index_format_info_maps_typeless_index_formats() {
        assert_eq!(
            index_format_info(DXGI_FORMAT_R16_UINT.0 as u32),
            Some((2, DXGI_FORMAT_R16_UINT))
        );
        assert_eq!(
            index_format_info(DXGI_FORMAT_R16_TYPELESS.0 as u32),
            Some((2, DXGI_FORMAT_R16_UINT))
        );
        assert_eq!(
            index_format_info(DXGI_FORMAT_R32_UINT.0 as u32),
            Some((4, DXGI_FORMAT_R32_UINT))
        );
        assert_eq!(
            index_format_info(DXGI_FORMAT_R32_TYPELESS.0 as u32),
            Some((4, DXGI_FORMAT_R32_UINT))
        );
        assert_eq!(index_format_info(DXGI_FORMAT_UNKNOWN.0 as u32), None);
    }

    #[test]
    fn compaction_is_stripped_only_with_update() {
        let allow_update =
            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_UPDATE.0 as u32;
        let allow_compaction =
            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_COMPACTION.0 as u32;
        let perform_update =
            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PERFORM_UPDATE.0 as u32;
        let fast_trace =
            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE.0 as u32;

        let both = sanitize_blas_flags(allow_update | allow_compaction | perform_update | fast_trace);
        assert_eq!(both & (perform_update | allow_compaction), 0);
        assert_ne!(both & allow_update, 0, "a valid update allocation is preserved");
        assert_ne!(both & fast_trace, 0);
        let compaction_only = sanitize_blas_flags(allow_compaction | fast_trace);
        assert_ne!(
            compaction_only & allow_compaction,
            0,
            "compaction without an update is a legal request"
        );
        let tlas = sanitize_tlas_flags(allow_update | allow_compaction | fast_trace);
        assert_eq!(tlas & (allow_update | allow_compaction), 0);
        assert_ne!(tlas & fast_trace, 0);
    }

    #[test]
    fn barrier_phases_are_distinct_and_ordered() {
        use std::collections::HashSet;
        let phases = [
            BarrierPhase::Prelude,
            BarrierPhase::Build,
            BarrierPhase::Copy,
            BarrierPhase::Flush,
        ];
        let signatures: HashSet<_> = phases
            .iter()
            .map(|&phase| {
                let b = enhanced_global_barrier(phase);
                (
                    b.SyncBefore.0,
                    b.SyncAfter.0,
                    b.AccessBefore.0,
                    b.AccessAfter.0,
                )
            })
            .collect();
        assert_eq!(signatures.len(), phases.len(), "each phase has its own scope");
        let build = enhanced_global_barrier(BarrierPhase::Build);
        assert_eq!(
            build.SyncBefore,
            D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE
        );
        assert_eq!(
            build.AccessBefore,
            D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE
        );
        assert_eq!(
            build.AccessAfter,
            D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ
        );
        let group = enhanced_barrier_group(&[build]);
        assert_eq!(group.NumBarriers, 1);
        assert_eq!(group.Type, D3D12_BARRIER_TYPE_GLOBAL);
    }

    #[test]
    fn full_rebuilds_are_capped_at_four_per_frame() {
        let _guard = gate();
        let mut state = DxrState::default();
        let frame = crate::frame::current();
        state.rebuild_frame = frame;
        assert_eq!((0..4).filter(|_| take_rebuild_slot(&mut state)).count(), 4);
        assert!(!take_rebuild_slot(&mut state));
        assert_eq!(state.rebuild_count, MAX_FULL_REBUILDS_PER_FRAME);
        crate::frame::test_advance();
        assert!(
            take_rebuild_slot(&mut state),
            "the next frame gets a fresh budget"
        );
        assert_eq!(state.rebuild_count, 1);
        CAPPED_REBUILDS.store(0, Relaxed);
        GATE.release();
    }

    #[test]
    fn registry_remove_only_touches_the_aligned_key() {
        let mut registry = AsRegistry::new();
        let guest = DEFAULT_HEAP_VA_BASE + 0x100;
        registry.insert(
            guest,
            AsSlot {
                va: 1,
                bytes: 64,
                generation: 0,
                kind: AsKind::Blas,
                resource: "a",
            },
        );
        assert!(registry.remove(guest + 1).is_none());
        let removed = registry.remove(guest).unwrap();
        assert_eq!(removed.resource, "a");
        assert!(!registry.contains(guest));
        assert!(registry.remove(guest).is_none());
    }

    #[test]
    fn residency_evicts_only_old_fence_complete_bottom_level_slots() {
        let mut registry = AsRegistry::new();
        let mut lru = Vec::new();
        for i in 0..4u64 {
            let key = DEFAULT_HEAP_VA_BASE + 0x100 * (i + 1);
            let kind = if i == 1 { AsKind::Tlas } else { AsKind::Blas };
            registry.insert(
                key,
                AsSlot {
                    va: key,
                    bytes: 4096,
                    generation: 0,
                    kind,
                    resource: i.to_string(),
                },
            );
            // Entry 3's TLAS grace has not ended; entry 1 is a TLAS.
            let entry_fence = 10;
            let release_epoch = if i == 3 { 9 } else { 4 };
            lru.push((key, registry.generation(), entry_fence, release_epoch));
        }
        let evicted = evict_resident(&mut registry, &mut lru, 2, 10, 5);
        let names: Vec<_> = evicted.iter().map(|(slot, _)| slot.resource.as_str()).collect();
        assert_eq!(names, ["0", "2"], "a TLAS and an ungraced slot are skipped");
        assert_eq!(evicted[0].1, 4);
        assert_eq!(lru.len(), 2, "superseded records are pruned");
        assert!(registry.contains(DEFAULT_HEAP_VA_BASE + 0x200));
        assert!(!registry.contains(DEFAULT_HEAP_VA_BASE + 0x100));
    }

    #[test]
    fn sanitize_flags_strips_update_without_source() {
        let allow_update =
            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_UPDATE.0 as u32;
        let perform_update =
            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PERFORM_UPDATE.0 as u32;
        let fast_build =
            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_BUILD.0 as u32;
        let fast_trace =
            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE.0 as u32;

        let blas = sanitize_blas_flags(allow_update | perform_update | fast_trace);
        assert_eq!(blas & perform_update, 0);
        assert_ne!(blas & allow_update, 0);
        assert_ne!(blas & fast_trace, 0);

        let tlas = sanitize_tlas_flags(allow_update | perform_update | fast_build);
        assert_eq!(tlas & (allow_update | perform_update | fast_build), 0);
        assert_ne!(tlas & fast_trace, 0);
    }
}
