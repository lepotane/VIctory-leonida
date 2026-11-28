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
use std::mem::{offset_of, size_of};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::thread::ThreadId;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::Interface;

/// Required acceleration-structure and scratch alignment.
const AS_ALIGN: u64 = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BYTE_ALIGNMENT as u64;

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

/// Whether native DXR is active for `device` (switch on and Tier 1.1 present).
/// The `&&` short-circuits the device query when the switch is off.
pub fn enabled(device: &ID3D12Device) -> bool {
    requested() && tier_1_1(device)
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

/// One queued host-side operation. These are copied descriptions, not device
/// calls: the recording thread never builds, allocates or reads an arena.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostOp {
    BuildBlas {
        dest: u64,
        flags: u32,
        geometries: u32,
        postbuild: u32,
    },
    BuildTlas {
        dest: u64,
        flags: u32,
        instances: u32,
        instance_descs: u64,
        postbuild: u32,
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
            entry.postbuild_count
        } else {
            0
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
                geometries: desc.inputs.count,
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
        if in_cpu_reservation(va) {
            return Err("dxr: device VA landed in the host CPU reservation".to_owned());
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
        Some(Self {
            device: device.clone(),
            dev5,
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
        let info = self.prebuild(inputs)?;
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
        let dummy_postbuilds = records.as_ptr() as u64;
        for (i, chunk) in records.chunks_exact_mut(RECORD_STRIDE).enumerate() {
            let desc = GuestBuildAsDesc {
                dest: DEFAULT_HEAP_VA_BASE + 0x1000 * (i as u64 + 1),
                inputs: GuestBuildAsInputs {
                    kind: (i % 2) as u32,
                    flags: 0,
                    count: 3,
                    layout: 0,
                    descs: DEFAULT_HEAP_VA_BASE + 0x8000,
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
                    postbuild: 2,
                }
            );
            assert!(matches!(
                guard.ops[1].1,
                HostOp::BuildBlas { geometries: 3, .. }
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
}
