//! Optional native DXR 1.1 acceleration-structure lifecycle (neutral D3D12/DXRI
//! terms).
//!
//! Opt in with `VICTORY_DXR=1` (or `VICTORY_RT_NATIVE=1`); only the exact string
//! `"1"` turns either switch on, and both are OFF by default. With the switch
//! off there is no device query, no COM call and no allocation: [`DxrCore::new`]
//! returns `None` before it touches the device, and the bridge entry points are
//! no-ops.
//!
//! A/B isolation switches can disable one path each for fault isolation, all
//! likewise opt-in with the exact string `"1"` and OFF by default:
//! `VICTORY_DXR_NO_HOST` skips host activation entirely,
//! `VICTORY_DXR_NO_CROSS_QUEUE` skips the compute fence path,
//! `VICTORY_DXR_NO_RTAS_SRV` restores the descriptor paths from before native
//! acceleration structures, `VICTORY_DXR_NO_EMPTY_TLAS` skips the one-time
//! empty-structure build, and `VICTORY_DXR_NO_TIER_QUERY` skips the log-only
//! Tier 1.1 feature query. `VICTORY_DXR_NO_CORE` goes further and skips the
//! `ID3D12Device5` cast and all runtime state setup: host creation and the
//! shader-side `VICTORY_DXR` request stay unchanged, but no DXR state is made.
//! `VICTORY_DXR_NO_SLAB` bypasses slab allocation for every bottom-level build
//! and forces the per-structure committed-result fallback path instead.
//! `VICTORY_DXR_NO_CLAIM` is retained as an inert compatibility switch: the
//! submission-thread claim it used to skip has been removed permanently, so
//! setting it changes nothing. None of the switches disables the host's
//! direct-queue flow.
//!
//! Thread isolation is by call path, not by `ThreadId`. Prebuild queries,
//! result/scratch allocation, arena reads and every
//! `BuildRaytracingAccelerationStructure` call happen only inside
//! [`record_submission`], on the host's submit flow. `VICTORY_THIN` recording
//! and worker threads may only append plain description records through
//! `HostList::push_dxr_op` into [`HOST_QUEUE`]; they never build an
//! acceleration structure or read an arena. Because no thread identity is
//! stored or checked, moving the submit flow between threads (for example the
//! 5A submit-core pinning) cannot stall or hang the device.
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

use std::collections::{HashMap, VecDeque};
use std::ffi::{OsStr, c_void};
use std::mem::{ManuallyDrop, offset_of, size_of};
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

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

/// Size of one backing allocation for acceleration structures. Larger requests
/// get their own allocation instead of wasting most of a slab.
const AS_SLAB_SIZE: u64 = 32 << 20;

/// A structure is considered unreachable when the GPU has not referenced it in
/// this many top-level build epochs. A readback supplies the epochs from the
/// device, so retirement follows what the card actually uses, not CPU guesses.
const BLAS_GC_GPU_UNREACHABLE_EPOCHS: u64 = 600;

/// Dense liveness slots in the device-side epoch table. The table also carries
/// a few top-level slots used to confirm cull-disabled instances are live.
const BLAS_EPOCH_SLOTS: usize = 16_384;
const TLAS_CULL_SLOTS: usize = 64;
const BLAS_EPOCH_TOTAL_WORDS: usize = BLAS_EPOCH_SLOTS + TLAS_CULL_SLOTS;
const BLAS_EPOCH_BYTES: u64 = (BLAS_EPOCH_TOTAL_WORDS * 4) as u64;

/// How many top-level build epochs between full epoch-table readbacks. A frame
/// at 60 FPS with a build every frame reads the table about every five seconds.
const BLAS_EPOCH_READBACK_INTERVAL: u64 = 300;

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

/// Parses one A/B isolation switch. The name is part of the signature so the
/// unit test can check both the variable mapping and the rule: only the exact
/// string `"1"` enables a switch, never a bare presence or `"true"`/`"01"`.
fn ab_switch_value(name: &str, value: Option<&OsStr>) -> bool {
    // `VICTORY_DXR_NO_CLAIM` is still recognised for compatibility, but the
    // claim it used to disable no longer exists: both states behave the same.
    match name {
        "VICTORY_DXR_NO_HOST"
        | "VICTORY_DXR_NO_CROSS_QUEUE"
        | "VICTORY_DXR_NO_RTAS_SRV"
        | "VICTORY_DXR_NO_EMPTY_TLAS"
        | "VICTORY_DXR_NO_TIER_QUERY"
        | "VICTORY_DXR_NO_CORE"
        | "VICTORY_DXR_NO_SLAB"
        | "VICTORY_DXR_NO_CLAIM" => enabled_by(value),
        _ => false,
    }
}

/// Reads an A/B isolation switch from the environment, cached for the process
/// lifetime. An unknown name is never enabled.
fn ab_switch(name: &str) -> bool {
    ab_switch_value(name, std::env::var_os(name).as_deref())
}

/// Skips the entire host-side DXR activation. With this switch on no device
/// interface is queried, no `DxrCore` is made, no empty TLAS is built and no
/// cross-queue is created, while the shader-side `VICTORY_DXR` flag stays as
/// requested. This is the A/B split between the host COM path and the shader
/// path; off by default.
pub(crate) fn no_host() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| ab_switch("VICTORY_DXR_NO_HOST"))
}

/// Skips the log-only `CheckFeatureSupport` ray-tracing Tier 1.1 query on both
/// the host and the `DxrCore` path. The `ID3D12Device5` cast is still made, so
/// the native build bridge behaves exactly as before; only the diagnostic
/// feature query disappears. A/B switch for activation-time fault isolation;
/// off by default.
pub(crate) fn no_tier_query() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| ab_switch("VICTORY_DXR_NO_TIER_QUERY"))
}

/// Skips the `DxrCore` construction itself: no `ID3D12Device5` cast, no runtime
/// state lock or `DxrState`, no empty TLAS and no cross-queue. The host device
/// and `requested()` are untouched, so shader-side `VICTORY_DXR` behaviour stays
/// as before; only native runtime activation is suppressed. Off by default.
pub(crate) fn no_core() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| ab_switch("VICTORY_DXR_NO_CORE"))
}

/// Skips creating and using the compute-side cross-queue fence path. The
/// direct queue, its command lists and its fences are untouched.
fn no_cross_queue() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| ab_switch("VICTORY_DXR_NO_CROSS_QUEUE"))
}

/// Skips the host-side RTAS SRV rewrites. The descriptor layer then behaves as
/// it did before native structures were wired in; the guest VA still reaches
/// shaders through the view-address table.
pub(crate) fn no_rtas_srv() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| ab_switch("VICTORY_DXR_NO_RTAS_SRV"))
}

/// Skips the one-time empty-TLAS build at activation. The runtime still
/// activates, but [`empty_tlas_srv`] then reports no permanent structure.
fn no_empty_tlas() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| ab_switch("VICTORY_DXR_NO_EMPTY_TLAS"))
}

/// Skips slab allocation in [`replay_blas`] and forces every bottom-level
/// build through the per-structure committed-result fallback: a dedicated
/// result resource plus its own scratch, registered with no slab slice. This
/// is an A/B probe of the slab/retirement lifecycle, off by default.
pub(crate) fn no_slab() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| ab_switch("VICTORY_DXR_NO_SLAB"))
}

/// Default number of consecutive in-place refits before a clean rebuild.
const DEFAULT_REFIT_PERIOD: u32 = 64;

fn parse_refit_period(raw: Option<&str>) -> u32 {
    raw.and_then(|v| v.trim().parse::<u32>().ok())
        .unwrap_or(DEFAULT_REFIT_PERIOD)
}

fn refit_period() -> u32 {
    static PERIOD: OnceLock<u32> = OnceLock::new();
    *PERIOD.get_or_init(|| {
        parse_refit_period(std::env::var("VICTORY_DXR_REFIT_PERIOD").ok().as_deref())
    })
}

/// Maximum acceleration-structure descriptions replayed in one submission.
/// Hundreds of native builds in a single command list keep the GPU busy past
/// the driver's TDR window (observed as 410 builds, `0x887A0004` -> TDR); the
/// remainder stays in `DxrState::pending_ops` for later submissions.
const DEFAULT_AS_BATCH: usize = 16;

fn parse_as_batch(raw: Option<&str>) -> usize {
    match raw.and_then(|v| v.trim().parse::<usize>().ok()) {
        // 0 opts out of batching for A/B comparisons: the original behaviour
        // replayed every queued description in one submission.
        Some(0) => usize::MAX,
        Some(n) => n,
        None => DEFAULT_AS_BATCH,
    }
}

fn as_batch_limit() -> usize {
    static LIMIT: OnceLock<usize> = OnceLock::new();
    *LIMIT.get_or_init(|| parse_as_batch(std::env::var("VICTORY_DXR_BATCH").ok().as_deref()))
}

/// Whether a topology-matching structure may be refitted in place instead of
/// being rebuilt, and whether an unchanged source is skipped entirely.
fn refit_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_DXR_REFIT").is_none_or(|v| v != "0"))
}

fn skip_noop_refit() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os("VICTORY_DXR_SKIP_NOOP_REFIT").is_none_or(|v| v != "0")
    })
}

/// Whether a cull-cleared mirror of each top-level structure is built beside
/// the primary one. The host descriptor layer picks the twin when needed.
fn mirror_tlas_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_DXR_MIRROR_TLAS").is_none_or(|v| v != "0"))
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

/// Call-path guard for acceleration-structure work. There is deliberately no
/// thread identity here: a `ThreadId` claim could be left owned by a stale
/// thread when the submit flow moved to another core, which hung the device
/// (`0x887A0006`). The only route into a build is [`record_submission`];
/// recording threads append records to [`HOST_QUEUE`] and never call the
/// device or read an arena.
struct SubmissionGate;

impl SubmissionGate {
    const fn new() -> Self {
        Self
    }

    /// Stable hook at the build entry points. It no longer checks call identity:
    /// isolation is structural, enforced by the single submission call path.
    fn ensure(&self) -> Result<(), String> {
        Ok(())
    }
}

static GATE: SubmissionGate = SubmissionGate::new();

/// Compatibility no-op. The host still calls this just before
/// [`record_submission`], but no thread is claimed: any thread may submit, and
/// a second bind from a different thread neither fails nor evicts the first.
pub fn bind_submission_thread() -> bool {
    true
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
    /// Backing slab range, when the structure came from the pooled allocator.
    /// Committed resources are kept as a fallback when a slab cannot be made.
    pub(crate) slice: Option<SlabSlice>,
    /// Dense slot in the device-side liveness table (bottom-level only).
    pub(crate) blas_slot: Option<u32>,
    /// Most recent top-level build epoch that referenced this structure.
    pub(crate) last_seen_epoch: u64,
    /// Cull-cleared mirror of a top-level structure, when one was built.
    pub(crate) mirror_va: Option<u64>,
    pub(crate) mirror_slice: Option<SlabSlice>,
    /// Fingerprint of the structure's topology and of the source buffers it
    /// was built from, used to decide a safe in-place refit.
    pub(crate) topo_hash: u64,
    pub(crate) source_hash: u64,
    pub(crate) consecutive_refits: u32,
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

    fn get_mut(&mut self, guest_va: u64) -> Option<&mut AsSlot<R>> {
        Self::key(guest_va).and_then(|key| self.slots.get_mut(&key))
    }

    pub(crate) fn remove(&mut self, guest_va: u64) -> Option<AsSlot<R>> {
        Self::key(guest_va).and_then(|key| self.slots.remove(&key))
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

/// A host-side description attached to the guest list that recorded it. The
/// alias keeps the list-facing name while the stored value is the plain record
/// copied out of the guest's batch call.
pub(crate) type DxrOp = HostOp;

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

/// Copies bounded batch records into plain host descriptions. No device or
/// arena access happens here: recording threads only read integers.
fn parse_batched(count: u32, descs: *const GuestBatchedDesc2, active: bool) -> Vec<HostOp> {
    if !active || descs.is_null() || count == 0 {
        return Vec::new();
    }
    // SAFETY: the caller supplies `count` records at the ABI's 0x50 stride.
    let records = unsafe { std::slice::from_raw_parts(descs, count as usize) };
    let mut ops = Vec::with_capacity(records.len());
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
        ops.push(op);
    }
    ops
}

/// Attaches an operation to the recording list when possible. Lists that are
/// not ours (or a front end that is not writing down calls) keep the global
/// fallback queue, so no description is lost.
fn attach_or_queue(list: u64, op: HostOp) {
    if !crate::list::queue_dxr_op(list as *const crate::object::Object, op.clone()) {
        HOST_QUEUE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(list, op);
    }
}

/// Internal batch bridge: validates the count/stride and appends records.
#[cfg(test)]
fn queue_build_inner(
    queue: &Mutex<HostQueue>,
    list: u64,
    count: u32,
    descs: *const GuestBatchedDesc2,
    active: bool,
) -> usize {
    if list == 0 {
        return 0;
    }
    let ops = parse_batched(count, descs, active);
    let queued = ops.len();
    let mut guard = queue.lock().unwrap_or_else(|e| e.into_inner());
    for op in ops {
        guard.push(list, op);
    }
    queued
}

/// Connects `BuildRaytracingAccelerationStructureBatched2X` to the host queue.
// Null and count are checked before the bounded, plain-integer record read.
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub fn enqueue_build_batched(list: *const c_void, count: u32, descs: *const GuestBatchedDesc2) {
    for op in parse_batched(count, descs, requested()) {
        attach_or_queue(list as u64, op);
    }
}

/// Connects `CopyRaytracingAccelerationStructure` to the host queue.
pub fn enqueue_copy(list: *const c_void, dest: u64, source: u64, mode: u32) {
    if !requested() || list.is_null() || dest == 0 || source == 0 {
        return;
    }
    attach_or_queue(list as u64, HostOp::Copy { dest, source, mode });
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
    for (i, desc) in records.iter().enumerate() {
        if desc.dest == 0 {
            continue;
        }
        let size = size_slice.map_or(0, |s| s[i]);
        attach_or_queue(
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

/// Which long-lived class a slab belongs to. Compacted static structures share
/// slabs only with other compacted statics; churn from dynamic structures and
/// top-level rebuilds cannot fragment them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SlabTier {
    StaticCompacted,
    TransientDynamicTlas,
}

/// A subrange of one backing slab, recorded so it can be reclaimed later.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SlabSlice {
    tier: SlabTier,
    slab_idx: usize,
    offset: u64,
    size: u64,
}

/// A slice waiting for both the GPU fence and the top-level epoch after which
/// no queued ray query can still name it.
#[derive(Clone, Copy, Debug)]
struct RetiredSlice {
    release_after_epoch: u64,
    release_after_fence: u64,
    slice: SlabSlice,
}

/// One backing buffer and its suballocation state. `free` ranges below `used`
/// are sorted, disjoint and never adjacent.
struct Slab<B = ID3D12Resource> {
    buffer: B,
    gpu_base: u64,
    size: u64,
    used: u64,
    free: Vec<(u64, u64)>,
}

/// Best-fit suballocator with deferred reclaim over a set of backing buffers.
struct SlabAllocator<B = ID3D12Resource> {
    tier: SlabTier,
    slabs: Vec<Option<Slab<B>>>,
    retired: VecDeque<RetiredSlice>,
}

impl<B> Default for SlabAllocator<B> {
    fn default() -> Self {
        Self::new(SlabTier::TransientDynamicTlas)
    }
}

impl<B> SlabAllocator<B> {
    fn new(tier: SlabTier) -> Self {
        Self {
            tier,
            slabs: Vec::new(),
            retired: VecDeque::new(),
        }
    }
}

impl<B: Clone> SlabAllocator<B> {
    /// Finds the smallest free range that fits, then the lowest-index slab with
    /// enough bump space, then asks for a new backing buffer. The callback is
    /// the only place a device is touched, so the pool itself is device-free.
    fn alloc_with<F>(&mut self, size: u64, make_slab: F) -> Option<(B, SlabSlice, u64)>
    where
        F: FnOnce(u64, usize) -> Option<(B, u64)>,
    {
        let need = size.max(AS_ALIGN).next_multiple_of(AS_ALIGN);
        let mut best: Option<(usize, usize, u64)> = None;
        'search: for (slab_idx, slot) in self.slabs.iter().enumerate() {
            let Some(slab) = slot.as_ref() else { continue };
            for (free_idx, &(_, range_size)) in slab.free.iter().enumerate() {
                if range_size >= need
                    && best.is_none_or(|(_, _, best_size)| range_size < best_size)
                {
                    best = Some((slab_idx, free_idx, range_size));
                    if range_size == need {
                        break 'search;
                    }
                }
            }
        }
        if let Some((slab_idx, free_idx, _)) = best {
            let slab = self.slabs[slab_idx].as_mut()?;
            let (offset, range_size) = slab.free[free_idx];
            if range_size == need {
                slab.free.remove(free_idx);
            } else {
                slab.free[free_idx] = (offset + need, range_size - need);
            }
            let slice = SlabSlice {
                tier: self.tier,
                slab_idx,
                offset,
                size: need,
            };
            return Some((slab.buffer.clone(), slice, slab.gpu_base + offset));
        }

        if let Some((slab_idx, slab)) = self
            .slabs
            .iter_mut()
            .enumerate()
            .find_map(|(i, slot)| {
                slot.as_mut()
                    .filter(|s| s.used + need <= s.size)
                    .map(|s| (i, s))
            })
        {
            let offset = slab.used;
            slab.used += need;
            let slice = SlabSlice {
                tier: self.tier,
                slab_idx,
                offset,
                size: need,
            };
            return Some((slab.buffer.clone(), slice, slab.gpu_base + offset));
        }

        let slab_size = need.max(AS_SLAB_SIZE).next_multiple_of(AS_ALIGN);
        let reuse_idx = self.slabs.iter().position(Option::is_none);
        let slab_idx = reuse_idx.unwrap_or(self.slabs.len());
        let (buffer, gpu_base) = make_slab(slab_size, slab_idx)?;
        let new_slab = Slab {
            buffer: buffer.clone(),
            gpu_base,
            size: slab_size,
            used: need,
            free: Vec::new(),
        };
        match reuse_idx.and_then(|i| self.slabs.get_mut(i)) {
            Some(slot) => *slot = Some(new_slab),
            None => self.slabs.push(Some(new_slab)),
        }
        let slice = SlabSlice {
            tier: self.tier,
            slab_idx,
            offset: 0,
            size: need,
        };
        Some((buffer, slice, gpu_base))
    }

    fn retire(&mut self, slice: SlabSlice, release_after_epoch: u64, release_after_fence: u64) {
        if slice.size == 0 {
            return;
        }
        self.retired.push_back(RetiredSlice {
            release_after_epoch,
            release_after_fence,
            slice,
        });
    }

    /// Returns the number of slices that became reusable.
    fn drain_retired(&mut self, completed_epoch: u64, completed_fence: u64) -> usize {
        let slabs = &mut self.slabs;
        let mut freed = 0usize;
        self.retired.retain(|r| {
            if completed_epoch >= r.release_after_epoch
                && completed_fence >= r.release_after_fence
            {
                Self::free_in_slabs(slabs, r.slice);
                freed += 1;
                false
            } else {
                true
            }
        });
        freed
    }

    /// Hands completely empty backing buffers back to the caller for release.
    fn reclaim_empty_slabs(&mut self) -> Vec<(B, u64)> {
        let mut out = Vec::new();
        for (idx, slot) in self.slabs.iter_mut().enumerate() {
            let empty = slot.as_ref().is_some_and(|s| s.used == 0 && s.free.is_empty());
            if empty
                && !self.retired.iter().any(|r| r.slice.slab_idx == idx)
                && let Some(slab) = slot.take()
            {
                out.push((slab.buffer, slab.size));
            }
        }
        out
    }

    #[cfg(test)]
    fn free(&mut self, slice: SlabSlice) {
        Self::free_in_slabs(&mut self.slabs, slice);
    }

    fn free_in_slabs(slabs: &mut [Option<Slab<B>>], slice: SlabSlice) {
        if slice.size == 0 {
            return;
        }
        let Some(slab) = slabs.get_mut(slice.slab_idx).and_then(Option::as_mut) else {
            return;
        };
        let Some(end) = slice.offset.checked_add(slice.size) else {
            return;
        };
        if end > slab.used {
            return;
        }
        let idx = slab.free.partition_point(|&(off, _)| off < slice.offset);
        if idx > 0 && slab.free[idx - 1].0 + slab.free[idx - 1].1 > slice.offset {
            return;
        }
        if idx < slab.free.len() && end > slab.free[idx].0 {
            return;
        }
        let mut start = slice.offset;
        let mut end = end;
        let merge_prev = idx > 0 && slab.free[idx - 1].0 + slab.free[idx - 1].1 == start;
        let merge_next = idx < slab.free.len() && end == slab.free[idx].0;
        if merge_prev {
            start = slab.free[idx - 1].0;
        }
        if merge_next {
            end = slab.free[idx].0 + slab.free[idx].1;
        }
        match (merge_prev, merge_next) {
            (true, true) => {
                slab.free.remove(idx);
                if end == slab.used {
                    slab.free.remove(idx - 1);
                    slab.used = start;
                } else {
                    slab.free[idx - 1] = (start, end - start);
                }
            }
            (true, false) => {
                if end == slab.used {
                    slab.free.remove(idx - 1);
                    slab.used = start;
                } else {
                    slab.free[idx - 1] = (start, end - start);
                }
            }
            (false, true) => {
                if end == slab.used {
                    slab.free.remove(idx);
                    slab.used = start;
                } else {
                    slab.free[idx] = (start, end - start);
                }
            }
            (false, false) => {
                if end == slab.used {
                    slab.used = start;
                } else {
                    slab.free.insert(idx, (start, end - start));
                }
            }
        }
    }

    fn stats(&self) -> (u64, u64) {
        let mut total = 0u64;
        let mut free = 0u64;
        for slab in self.slabs.iter().flatten() {
            total = total.saturating_add(slab.size);
            free = free
                .saturating_add(slab.size.saturating_sub(slab.used))
                .saturating_add(slab.free.iter().map(|&(_, sz)| sz).sum::<u64>());
        }
        (total, free)
    }
}

/// Two pools keep compacted static structures away from transient churn.
struct TieredSlabAllocator<B = ID3D12Resource> {
    static_compacted: SlabAllocator<B>,
    transient_dynamic_tlas: SlabAllocator<B>,
}

impl<B> Default for TieredSlabAllocator<B> {
    fn default() -> Self {
        Self {
            static_compacted: SlabAllocator::new(SlabTier::StaticCompacted),
            transient_dynamic_tlas: SlabAllocator::new(SlabTier::TransientDynamicTlas),
        }
    }
}

impl<B: Clone> TieredSlabAllocator<B> {
    fn tier_mut(&mut self, tier: SlabTier) -> &mut SlabAllocator<B> {
        match tier {
            SlabTier::StaticCompacted => &mut self.static_compacted,
            SlabTier::TransientDynamicTlas => &mut self.transient_dynamic_tlas,
        }
    }

    fn retire(&mut self, slice: SlabSlice, release_after_epoch: u64, release_after_fence: u64) {
        self.tier_mut(slice.tier)
            .retire(slice, release_after_epoch, release_after_fence);
    }

    fn drain_retired(&mut self, completed_epoch: u64, completed_fence: u64) -> usize {
        self.static_compacted
            .drain_retired(completed_epoch, completed_fence)
            + self
                .transient_dynamic_tlas
                .drain_retired(completed_epoch, completed_fence)
    }

    fn reclaim_empty_slabs(&mut self) -> Vec<(B, u64)> {
        self.static_compacted
            .reclaim_empty_slabs()
            .into_iter()
            .chain(self.transient_dynamic_tlas.reclaim_empty_slabs())
            .collect()
    }

    fn stats(&self) -> (u64, u64) {
        let (t0, f0) = self.static_compacted.stats();
        let (t1, f1) = self.transient_dynamic_tlas.stats();
        (t0.saturating_add(t1), f0.saturating_add(f1))
    }
}

impl TieredSlabAllocator<ID3D12Resource> {
    fn alloc(
        &mut self,
        device: &ID3D12Device,
        tier: SlabTier,
        size: u64,
    ) -> Option<(ID3D12Resource, SlabSlice, u64)> {
        self.tier_mut(tier).alloc_with(size, |slab_size, index| {
            let buffer = create_as_slab(device, slab_size)?;
            // SAFETY: a live committed buffer resource.
            let gpu_base = unsafe { buffer.GetGPUVirtualAddress() };
            (gpu_base != 0).then_some((buffer, gpu_base)).or_else(|| {
                // Keep the index in the diagnostic text without leaking it into
                // a resource name; the slot is useful when reading a log.
                tracing::warn!(index, "dxr: a new slab has no GPU address");
                None
            })
        })
    }
}

/// Creates one DEFAULT-heap buffer able to hold acceleration structures.
fn create_as_slab(device: &ID3D12Device, size: u64) -> Option<ID3D12Resource> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let mut resource = None;
    // SAFETY: fresh committed buffer with matching heap properties and desc.
    let made = unsafe {
        device.CreateCommittedResource(
            &D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                ..Default::default()
            },
            D3D12_HEAP_FLAG_NONE,
            &desc,
            D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
            None,
            &mut resource,
        )
    };
    if made.is_err() {
        tracing::warn!(size, "dxr: could not allocate an acceleration-structure slab");
        return None;
    }
    resource
}

/// One dispatch that records the top-level epoch into each referenced BLAS's
/// dense liveness slot. The slot list is uploaded alongside the instance
/// descriptors, so no device-side hash lookup is needed for the GC signal.
const PATCH_HLSL: &str = r#"
#define RS "RootConstants(num32BitConstants=4, b0), SRV(t0), SRV(t1), SRV(t2), UAV(u0), UAV(u1), UAV(u2)"
cbuffer Params : register(b0) {
    uint num_instances;
    uint cur_epoch;
    uint mirror_flag;
    uint pad;
};
ByteAddressBuffer guest_inst : register(t0);
ByteAddressBuffer host_table : register(t1);
ByteAddressBuffer slot_ids : register(t2);
RWByteAddressBuffer host_inst : register(u0);
RWByteAddressBuffer blas_last_epoch : register(u1);
RWByteAddressBuffer mirror_inst : register(u2);

[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint i = id.x;
    if (i >= num_instances) return;
    uint slot = slot_ids.Load(i * 4u);
    uint host_lo = 0u;
    uint host_hi = 0u;
    if (slot < 16384u) {
        uint2 host = host_table.Load2(slot * 8u);
        host_lo = host.x;
        host_hi = host.y;
        if (cur_epoch != 0u) blas_last_epoch.Store(slot * 4u, cur_epoch);
    }
    uint4 r0 = guest_inst.Load4(i * 64u + 0u);
    uint4 r1 = guest_inst.Load4(i * 64u + 16u);
    uint4 r2 = guest_inst.Load4(i * 64u + 32u);
    uint4 r3 = guest_inst.Load4(i * 64u + 48u);
    r3.z = host_lo;
    r3.w = host_hi;
    if ((host_lo | host_hi) == 0u) r3.x &= 0x00FFFFFFu;
    host_inst.Store4(i * 64u + 0u, r0);
    host_inst.Store4(i * 64u + 16u, r1);
    host_inst.Store4(i * 64u + 32u, r2);
    host_inst.Store4(i * 64u + 48u, r3);
    if (mirror_flag != 0u) {
        uint4 r3m = r3;
        r3m.y &= ~0x01000000u;
        mirror_inst.Store4(i * 64u + 0u, r0);
        mirror_inst.Store4(i * 64u + 16u, r1);
        mirror_inst.Store4(i * 64u + 32u, r2);
        mirror_inst.Store4(i * 64u + 48u, r3m);
    }
}
"#;

struct EpochPass {
    root: windows::Win32::Graphics::Direct3D12::ID3D12RootSignature,
    pipeline: windows::Win32::Graphics::Direct3D12::ID3D12PipelineState,
}

fn epoch_pass(device: &ID3D12Device) -> Option<&'static EpochPass> {
    static PASS: OnceLock<Option<EpochPass>> = OnceLock::new();
    PASS.get_or_init(|| {
        let descriptor = |kind, register| D3D12_ROOT_PARAMETER {
            ParameterType: kind,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR {
                    ShaderRegister: register,
                    RegisterSpace: 0,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        };
        let constants = D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                Constants: D3D12_ROOT_CONSTANTS {
                    ShaderRegister: 0,
                    RegisterSpace: 0,
                    Num32BitValues: 4,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        };
        let params = [
            constants,
            descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, 0),
            descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, 1),
            descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, 2),
            descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 0),
            descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 1),
            descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 2),
        ];
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: params.len() as u32,
            pParameters: params.as_ptr(),
            NumStaticSamplers: 0,
            pStaticSamplers: std::ptr::null(),
            Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
        };
        // SAFETY: the description points at live arrays; the blob is read in
        // full before it is released.
        let root = unsafe {
            let mut blob = None;
            let mut error = None;
            D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, Some(&mut error))
                .inspect_err(|_| {
                    if let Some(error) = error {
                        let text = std::slice::from_raw_parts(
                            error.GetBufferPointer().cast::<u8>(),
                            error.GetBufferSize(),
                        );
                        tracing::warn!("epoch signature: {}", String::from_utf8_lossy(text));
                    }
                })
                .ok()?;
            let blob = blob?;
            let bytes =
                std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            device.CreateRootSignature::<ID3D12RootSignature>(0, bytes).ok()?
        };
        let code = crate::host::compile(PATCH_HLSL, windows::core::s!("main"), windows::core::s!("cs_5_1"))
            .inspect_err(|e| tracing::warn!(error = %e, "epoch patch shader did not compile"))
            .ok()?;
        let pipeline = unsafe {
            device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: ManuallyDrop::new(Some(root.clone())),
                CS: D3D12_SHADER_BYTECODE {
                    pShaderBytecode: code.as_ptr().cast(),
                    BytecodeLength: code.len(),
                },
                ..Default::default()
            })
            .inspect_err(|e| tracing::warn!(error = %e, "epoch patch pipeline was not created"))
            .ok()?
        };
        Some(EpochPass { root, pipeline })
    })
    .as_ref()
}

/// Creates the device-side liveness table and an upload buffer used to zero it
/// once. The upload buffer is kept by the caller until its fence completes.
fn make_epoch_table(device: &ID3D12Device) -> Option<(EpochTable, ID3D12Resource, u64)> {
    let bytes = vec![0u8; BLAS_EPOCH_BYTES as usize];
    let (upload, upload_va, _) = upload_bytes(device, &bytes).ok()?;
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: BLAS_EPOCH_BYTES,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let mut gpu: Option<ID3D12Resource> = None;
    // SAFETY: fresh committed buffer with matching heap properties and desc.
    unsafe {
        device.CreateCommittedResource(
            &D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                ..Default::default()
            },
            D3D12_HEAP_FLAG_NONE,
            &desc,
            D3D12_RESOURCE_STATE_COPY_DEST,
            None,
            &mut gpu,
        )
        .ok()?;
    }
    let gpu = gpu?;
    // SAFETY: the buffer is alive and large enough for the copy.
    let gpu_va = unsafe { gpu.GetGPUVirtualAddress() };
    (gpu_va != 0).then_some((
        EpochTable {
            gpu,
            gpu_va,
            copy_source: false,
        },
        upload,
        upload_va,
    ))
}

/// A buffered copy target for the epoch table. It is mapped only after the
/// submission's fence has completed, never while the GPU may write it.
fn make_readback(device: &ID3D12Device, bytes: u64) -> Result<ID3D12Resource, String> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_NONE,
        ..Default::default()
    };
    let mut resource = None;
    // SAFETY: fresh committed readback buffer with matching heap and desc.
    unsafe {
        device.CreateCommittedResource(
            &D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_READBACK,
                ..Default::default()
            },
            D3D12_HEAP_FLAG_NONE,
            &desc,
            D3D12_RESOURCE_STATE_COPY_DEST,
            None,
            &mut resource,
        )
    }
    .map_err(err)?;
    resource.ok_or_else(|| "dxr: no epoch readback buffer".to_owned())
}

fn transition(
    list: &ID3D12GraphicsCommandList4,
    resource: &ID3D12Resource,
    from: D3D12_RESOURCE_STATES,
    to: D3D12_RESOURCE_STATES,
) {
    let barrier = D3D12_RESOURCE_TRANSITION_BARRIER {
        pResource: ManuallyDrop::new(Some(resource.clone())),
        Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
        StateBefore: from,
        StateAfter: to,
    };
    // SAFETY: the resource is alive for the list's lifetime.
    unsafe {
        list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: ManuallyDrop::new(barrier),
            },
        }]);
    }
}

/// Creates a device-local buffer the compute pass can write.
fn make_uav_buffer(device: &ID3D12Device, bytes: u64) -> Result<(ID3D12Resource, u64), String> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes.max(AS_ALIGN),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let mut resource: Option<ID3D12Resource> = None;
    // SAFETY: fresh committed buffer with matching heap properties and desc.
    unsafe {
        device.CreateCommittedResource(
            &D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                ..Default::default()
            },
            D3D12_HEAP_FLAG_NONE,
            &desc,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            None,
            &mut resource,
        )
    }
    .map_err(err)?;
    let resource = resource.ok_or_else(|| "dxr: no instance patch buffer".to_owned())?;
    // SAFETY: the buffer is alive for as long as the submission owns it.
    let va = unsafe { resource.GetGPUVirtualAddress() };
    Ok((resource, va))
}

/// Records the GPU pass that translates guest instance descriptors into host
/// descriptors, writes the dense liveness epochs, and optionally emits a
/// cull-cleared mirror of the instance buffer. The epoch table is zeroed on
/// first use so a DEFAULT-heap allocation cannot carry stale values.
#[allow(clippy::too_many_arguments)]
fn record_patch_pass(
    state: &mut DxrState,
    list: &ID3D12GraphicsCommandList4,
    guest_va: u64,
    host_table_va: u64,
    slots_va: u64,
    patched_va: u64,
    mirror_va: u64,
    count: u32,
    epoch: u64,
    sub: &mut DxrSubmission,
    list7: Option<&ID3D12GraphicsCommandList7>,
) -> Result<(), String> {
    if count == 0 {
        return Ok(());
    }
    let device = state.core.as_ref().unwrap().device.clone();
    if state.epoch_table.is_none() {
        let (table, zero, _) =
            make_epoch_table(&device).ok_or_else(|| "dxr: no epoch table".to_owned())?;
        sub.resources.push(zero.clone());
        // SAFETY: both buffers are alive and BLAS_EPOCH_BYTES long.
        unsafe {
            list.CopyBufferRegion(&table.gpu, 0, &zero, 0, BLAS_EPOCH_BYTES);
        }
        state.epoch_table = Some(table);
    }
    let table = state.epoch_table.as_mut().unwrap();
    if table.copy_source {
        transition(
            list,
            &table.gpu,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        );
        table.copy_source = false;
    }
    let pass = epoch_pass(&device).ok_or_else(|| "dxr: no instance patch pass".to_owned())?;
    // SAFETY: the list is open and all seven root descriptors name live buffers.
    unsafe {
        list.SetPipelineState(&pass.pipeline);
        list.SetComputeRootSignature(&pass.root);
        let mirror = if mirror_va != 0 { 1u32 } else { 0u32 };
        let constants = [
            count,
            epoch.min(u32::MAX as u64) as u32,
            mirror,
            0u32,
        ];
        list.SetComputeRoot32BitConstants(0, 4, constants.as_ptr().cast(), 0);
        list.SetComputeRootShaderResourceView(1, guest_va);
        list.SetComputeRootShaderResourceView(2, host_table_va);
        list.SetComputeRootShaderResourceView(3, slots_va);
        list.SetComputeRootUnorderedAccessView(4, patched_va);
        list.SetComputeRootUnorderedAccessView(5, table.gpu_va);
        list.SetComputeRootUnorderedAccessView(6, if mirror_va != 0 { mirror_va } else { patched_va });
        list.Dispatch(count.div_ceil(64), 1, 1);
    }
    // Flush the patched descriptors and epochs before the top-level build.
    dxr_uav_barrier(list, list7);
    Ok(())
}

/// Schedules a full copy of the epoch table when enough top-level epochs have
/// passed. The readback is merged only after the owning fence completes.
fn schedule_epoch_readback(
    state: &mut DxrState,
    list: &ID3D12GraphicsCommandList4,
    sub: &mut DxrSubmission,
) {
    if state
        .tlas_epoch
        .saturating_sub(state.last_readback_epoch)
        < BLAS_EPOCH_READBACK_INTERVAL
    {
        return;
    }
    let Some(table) = state.epoch_table.as_mut() else {
        return;
    };
    let device = state.core.as_ref().unwrap().device.clone();
    let Ok(readback) = make_readback(&device, BLAS_EPOCH_BYTES) else {
        return;
    };
    transition(
        list,
        &table.gpu,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_COPY_SOURCE,
    );
    // SAFETY: both buffers are alive and large enough for the copy.
    unsafe {
        list.CopyBufferRegion(&readback, 0, &table.gpu, 0, BLAS_EPOCH_BYTES);
    }
    table.copy_source = true;
    sub.readbacks.push(readback);
    state.last_readback_epoch = state.tlas_epoch;
}

/// Copies each postbuild query into its readback buffer after the build. The
/// mapping happens only after the fence, so the GPU can never write a mapped
/// range.
fn schedule_compact_copies(
    list: &ID3D12GraphicsCommandList4,
    sub: &mut DxrSubmission,
) {
    for query in &sub.compact_readbacks {
        transition(
            list,
            &query.info,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        );
        // SAFETY: both buffers are alive and eight bytes long.
        unsafe {
            list.CopyBufferRegion(&query.readback, 0, &query.info, 0, 8);
        }
        transition(
            list,
            &query.info,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        );
    }
}

/// Merges completed GPU epoch readbacks and retires structures the card has
/// not referenced for more than the unreachable epoch window.
fn sweep_unreachable_blases(state: &mut DxrState, fence: u64) {
    let epoch = state.last_gpu_liveness_epoch;
    if epoch <= BLAS_GC_GPU_UNREACHABLE_EPOCHS {
        return;
    }
    let cutoff = epoch - BLAS_GC_GPU_UNREACHABLE_EPOCHS;
    let mut stale = Vec::new();
    for (slot, key) in state.slot_keys.iter().enumerate() {
        if let Some(key) = key {
            let seen = state.gpu_epochs[slot];
            if seen != 0 && u64::from(seen) < cutoff {
                stale.push((slot as u32, *key));
            }
        }
    }
    for (slot, key) in stale {
        state.slot_keys[slot as usize] = None;
        state.retired_slots.push((fence.saturating_add(4), slot));
        let release_fence = fence.saturating_add(4);
        let release_epoch = state.tlas_epoch.saturating_add(2);
        if let Some(old) = state.registry.remove(key) {
            if let Some(slice) = old.slice {
                state.slabs.retire(slice, release_epoch, release_fence);
            }
            if let Some(slice) = old.mirror_slice {
                state.slabs.retire(slice, release_epoch, release_fence);
            }
            state
                .retired_as
                .push((release_fence, release_epoch, old.resource));
        }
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
}

#[allow(dead_code)]
impl DxrCore {
    /// Returns `None` without any D3D12 call when the switch is off.
    pub fn new(device: &ID3D12Device) -> Option<Self> {
        if !requested() {
            return None;
        }
        // VICTORY_DXR_NO_TIER_QUERY=1 skips only the diagnostic feature query;
        // the device5 cast below stays in place either way.
        if !no_tier_query() && !tier_1_1(device) {
            return None;
        }
        // SAFETY-free: `cast` is a COM query; when tier checking is enabled,
        // `tier_1_1` already confirmed it.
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

    /// Records a build into a destination supplied by the slab allocator. Only
    /// scratch is allocated here; the caller keeps the returned resource until
    /// the submission's fence has completed.
    pub fn build_into(
        &self,
        list: &ID3D12GraphicsCommandList4,
        inputs: &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS,
        dest_va: u64,
    ) -> Result<(u64, u64, ID3D12Resource), String> {
        GATE.ensure()?;
        let info = self.prebuild_inner(inputs)?;
        if info.ResultDataMaxSizeInBytes == 0 || dest_va == 0 {
            return Err("dxr: empty acceleration-structure build".to_owned());
        }
        let scratch = AsBuffer::new(
            &self.device,
            align_as(info.ScratchDataSizeInBytes).max(AS_ALIGN),
            true,
        )?;
        let desc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
            DestAccelerationStructureData: dest_va,
            Inputs: *inputs,
            SourceAccelerationStructureData: 0,
            ScratchAccelerationStructureData: scratch.va,
        };
        // SAFETY: the destination slice and scratch buffer both outlive the
        // queued command, and the caller retires them at the fence.
        unsafe {
            list.BuildRaytracingAccelerationStructure(&desc, None);
        }
        Ok((scratch.va, scratch.bytes, scratch.resource))
    }

    /// Records a build that also asks the driver for the compacted size. The
    /// postbuild description names a device buffer the caller owns.
    #[allow(clippy::too_many_arguments)]
    pub fn build_with_postbuild_into(
        &self,
        list: &ID3D12GraphicsCommandList4,
        inputs: &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS,
        dest_va: u64,
        postbuild_va: u64,
    ) -> Result<(u64, u64, ID3D12Resource), String> {
        GATE.ensure()?;
        let info = self.prebuild_inner(inputs)?;
        let scratch = AsBuffer::new(
            &self.device,
            align_as(info.ScratchDataSizeInBytes).max(AS_ALIGN),
            true,
        )?;
        let desc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
            DestAccelerationStructureData: dest_va,
            Inputs: *inputs,
            SourceAccelerationStructureData: 0,
            ScratchAccelerationStructureData: scratch.va,
        };
        let postbuild = [D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC {
            DestBuffer: postbuild_va,
            InfoType: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_COMPACTED_SIZE,
        }];
        // SAFETY: both buffers outlive the queued build; the postbuild array
        // is read synchronously by the API.
        unsafe {
            list.BuildRaytracingAccelerationStructure(&desc, Some(&postbuild));
        }
        Ok((scratch.va, scratch.bytes, scratch.resource))
    }

    /// Records an in-place update of an existing bottom-level structure. The
    /// caller keeps the destination and the returned update scratch alive.
    pub fn build_update_into(
        &self,
        list: &ID3D12GraphicsCommandList4,
        inputs: &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS,
        dest_va: u64,
        source_va: u64,
    ) -> Result<(u64, u64, ID3D12Resource), String> {
        GATE.ensure()?;
        let info = self.prebuild_inner(inputs)?;
        let scratch = AsBuffer::new(
            &self.device,
            align_as(info.UpdateScratchDataSizeInBytes).max(AS_ALIGN),
            true,
        )?;
        let desc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
            DestAccelerationStructureData: dest_va,
            Inputs: *inputs,
            SourceAccelerationStructureData: source_va,
            ScratchAccelerationStructureData: scratch.va,
        };
        // SAFETY: both structures and scratch outlive the queued command.
        unsafe {
            list.BuildRaytracingAccelerationStructure(&desc, None);
        }
        Ok((scratch.va, scratch.bytes, scratch.resource))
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

/// The device-side epoch table and one mapped readback buffer in flight.
struct EpochTable {
    gpu: ID3D12Resource,
    gpu_va: u64,
    /// Current state of `gpu`, needed to alternate compute writes and copies.
    copy_source: bool,
}

/// Serialization path between the host's direct queue and a compute queue on
/// the same device. The compute list is closed and empty: with all host builds
/// recorded on the direct list, its purpose is to carry the fence ordering
/// (Direct.Signal → Compute.Wait → ECL → Compute.Signal → Direct.Wait) so no
/// later direct work can pass a queued structure read.
struct CrossQueue {
    compute: ID3D12CommandQueue,
    list: ID3D12GraphicsCommandList,
    fence: ID3D12Fence,
    value: u64,
}

/// A completed compacted-size query waiting for the next submission to copy
/// the structure into a smaller slab slice.
struct PendingCompact {
    key: u64,
    va: u64,
    resource: ID3D12Resource,
    slice: SlabSlice,
    compacted_size: u64,
}

/// A postbuild query buffered in a submission and read only at fence completion.
struct CompactReadback {
    key: u64,
    info: ID3D12Resource,
    readback: ID3D12Resource,
}

/// The one live DXR runtime. `core` exists only after a Tier 1.1 device has
/// been activated; with the switch off nothing here allocates or queries.
struct DxrState {
    core: Option<DxrCore>,
    pool: FencePool,
    registry: AsRegistry<ID3D12Resource>,
    empty: Option<(u64, ID3D12Resource)>,
    pending: Vec<DxrSubmission>,
    /// Submission shells (with their allocators) retired by a completed fence.
    free_submissions: Vec<DxrSubmission>,
    tlas_epoch: u64,
    completed_tlas_epoch: u64,
    retired_as: Vec<(u64, u64, ID3D12Resource)>,
    /// Pooled subranges used as acceleration-structure destinations.
    slabs: TieredSlabAllocator,
    /// Which guest structure currently owns each dense liveness slot.
    slot_keys: Vec<Option<u64>>,
    free_slots: Vec<u32>,
    next_slot: u32,
    /// Slots released only after the GPU fence that retired their structure.
    retired_slots: Vec<(u64, u32)>,
    epoch_table: Option<EpochTable>,
    /// Epoch values merged from the last completed GPU readback.
    gpu_epochs: Vec<u32>,
    last_gpu_liveness_epoch: u64,
    last_readback_epoch: u64,
    pending_compactions: Vec<PendingCompact>,
    /// Host descriptions not yet replayed. A submission takes only the first
    /// `as_batch_limit()`; the rest survive here in arrival order.
    pending_ops: VecDeque<HostOp>,
    cross_queue: Option<CrossQueue>,
}

impl Default for DxrState {
    fn default() -> Self {
        Self {
            core: None,
            pool: FencePool::new(),
            registry: AsRegistry::new(),
            empty: None,
            pending: Vec::new(),
            free_submissions: Vec::new(),
            tlas_epoch: 0,
            completed_tlas_epoch: 0,
            retired_as: Vec::new(),
            slabs: TieredSlabAllocator::default(),
            slot_keys: vec![None; BLAS_EPOCH_SLOTS],
            free_slots: Vec::new(),
            next_slot: 0,
            retired_slots: Vec::new(),
            epoch_table: None,
            gpu_epochs: vec![0; BLAS_EPOCH_TOTAL_WORDS],
            last_gpu_liveness_epoch: 0,
            last_readback_epoch: 0,
            pending_compactions: Vec::new(),
            pending_ops: VecDeque::new(),
            cross_queue: None,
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

/// Diagnostic counters: blas, tlas, copies, extractions, skipped, views, compacted.
static STATS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];
const STAT_BLAS: usize = 0;
const STAT_TLAS: usize = 1;
const STAT_COPIES: usize = 2;
const STAT_EXTRACT: usize = 3;
const STAT_SKIPPED: usize = 4;
const STAT_TLAS_SRVS: usize = 5;
const STAT_COMPACTED: usize = 6;

fn bump(counter: usize) {
    STATS[counter].fetch_add(1, Relaxed);
}

/// Whether the native runtime is active. The switch is checked before the
/// state lock, so an opt-out run never touches a device interface.
pub fn enabled() -> bool {
    requested()
        && !no_host()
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
    #[allow(dead_code)]
    kept_shadows: Vec<Arc<crate::shadow::Shadow>>,
    /// Readback buffers whose contents are merged only after this fence.
    readbacks: Vec<ID3D12Resource>,
    /// Postbuild queries for static compaction, merged at fence completion.
    compact_readbacks: Vec<CompactReadback>,
}

/// Creates the compute-side fence path once, at activation, before any
/// recording thread exists.
fn make_cross_queue(device: &ID3D12Device) -> Option<CrossQueue> {
    let desc = D3D12_COMMAND_QUEUE_DESC {
        Type: D3D12_COMMAND_LIST_TYPE_COMPUTE,
        ..Default::default()
    };
    // SAFETY: fresh command objects from the live device.
    unsafe {
        let compute = device.CreateCommandQueue(&desc).ok()?;
        let allocator = device
            .CreateCommandAllocator::<ID3D12CommandAllocator>(D3D12_COMMAND_LIST_TYPE_COMPUTE)
            .ok()?;
        let list: ID3D12GraphicsCommandList = device
            .CreateCommandList(
                0,
                D3D12_COMMAND_LIST_TYPE_COMPUTE,
                &allocator,
                None,
            )
            .ok()?;
        list.Close().ok()?;
        let fence = device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE).ok()?;
        Some(CrossQueue {
            compute,
            list,
            fence,
            value: 0,
        })
    }
}

/// Activates the runtime on the real host device and builds one permanent
/// zero-instance TLAS used for null acceleration-structure SRVs. Called once
/// from host creation, before recording threads exist. The A/B switches may
/// skip the empty-structure build and/or the cross-queue creation; the direct
/// queue path is never skipped.
pub(crate) fn activate(device: &ID3D12Device, queue: &ID3D12CommandQueue) -> bool {
    if !requested() {
        return false;
    }
    // VICTORY_DXR_NO_CORE=1 isolates the device5 cast and the runtime state
    // setup itself. Return before the state lock so no `DxrState` is created
    // and no other activation-time path runs; the host is already up.
    if no_core() {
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
    // VICTORY_DXR_NO_EMPTY_TLAS=1 skips only this build: the runtime still
    // activates, and `empty_tlas_srv` then reports no structure.
    let empty = if no_empty_tlas() {
        None
    } else {
        match (|| -> Result<(u64, ID3D12Resource), String> {
            // SAFETY: fresh command objects created from the live host device.
            let allocator = unsafe {
                device.CreateCommandAllocator::<ID3D12CommandAllocator>(
                    D3D12_COMMAND_LIST_TYPE_DIRECT,
                )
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
                let event =
                    windows::Win32::System::Threading::CreateEventW(None, false, false, None)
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
        })() {
            Ok(pair) => Some(pair),
            Err(e) => {
                tracing::warn!(error = %e, "dxr: the empty structure could not be built");
                return false;
            }
        }
    };
    if let Some((va, resource)) = empty {
        state.empty = Some((va, resource));
    }
    state.core = Some(core);
    if !no_cross_queue() {
        state.cross_queue = make_cross_queue(device);
    }
    match state.empty.as_ref() {
        Some((va, _)) => tracing::info!(
            tier = D3D12_RAYTRACING_TIER_1_1.0,
            empty_tlas = format_args!("{va:#x}"),
            "dxr: native acceleration-structure runtime active (VICTORY_DXR)"
        ),
        None => tracing::info!(
            tier = D3D12_RAYTRACING_TIER_1_1.0,
            empty_tlas = "skipped (VICTORY_DXR_NO_EMPTY_TLAS)",
            "dxr: native acceleration-structure runtime active (VICTORY_DXR)"
        ),
    }
    true
}

/// Host frame line: the counts are reset every time they are logged. The line
/// is emitted whenever the runtime is active, even in a frame with no builds.
pub(crate) fn log_stats(frames: f64) {
    if !enabled() || frames <= 0.0 {
        return;
    }
    let [blas, tlas, copies, extract, skipped, srvs, compacted] =
        [0, 1, 2, 3, 4, 5, 6].map(|i| STATS[i].swap(0, Relaxed));
    let (accepted, rejected) = own_space_stats();
    let (resident, slabs, free_slabs, pending_compact) = lock_runtime().as_ref().map_or(
        (0, 0u64, 0u64, 0usize),
        |s| {
            let (total, free) = s.slabs.stats();
            (s.registry.len(), total, free, s.pending_compactions.len())
        },
    );
    tracing::info!(
        "native DXR per frame: blas={:.1} tlas={:.1} copies={:.1} extract={:.1} skipped={:.1} tlas_srvs={:.1} compacted={:.1} (own_space accepted={accepted} rejected={rejected}; resident_as={resident}; slab={slabs} free={free_slabs}; pending_compact={pending_compact})",
        blas as f64 / frames,
        tlas as f64 / frames,
        copies as f64 / frames,
        extract as f64 / frames,
        skipped as f64 / frames,
        srvs as f64 / frames,
        compacted as f64 / frames,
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

/// Bits the PC D3D12 build API accepts. Higher bits belong to the console
/// protocol and must never reach a host command list.
const BLAS_BUILD_FLAG_VALID_MASK: u32 = 0x1F;

fn sanitize_blas_flags(raw: u32) -> u32 {
    let allow_update =
        D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_UPDATE.0 as u32;
    let allow_compaction =
        D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_COMPACTION.0 as u32;
    let flags = raw & BLAS_BUILD_FLAG_VALID_MASK;
    // A structure that can be updated in place must not also request
    // compaction: PC drivers reject that combination.
    if flags & (allow_update | allow_compaction) == (allow_update | allow_compaction) {
        flags & !allow_compaction
    } else {
        flags
    }
}

fn sanitize_geometry_flags(raw: u32) -> u32 {
    let opaque = D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE.0 as u32;
    let no_duplicate =
        D3D12_RAYTRACING_GEOMETRY_FLAG_NO_DUPLICATE_ANYHIT_INVOCATION.0 as u32;
    raw & (opaque | no_duplicate)
}

/// `VICTORY_RT_TRACE=1` logs the first few bottom-level builds with their
/// descriptions and resolved addresses. Off by default; the gate is cached.
fn rt_trace() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| enabled_by(std::env::var_os("VICTORY_RT_TRACE").as_deref()))
}

const RT_TRACE_BLAS_LIMIT: u64 = 8;
static RT_TRACE_BLAS_COUNT: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy)]
struct BlasTraceGeometry {
    kind: &'static str,
    flags: u32,
    vertex_format: u32,
    index_format: u32,
    vertex_count: u32,
    index_count: u32,
    stride: u64,
    vertex_gpu: u64,
    index_gpu: u64,
    transform_gpu: u64,
    aabb_count: u64,
    aabb_gpu: u64,
}

#[allow(clippy::too_many_arguments)]
fn trace_blas(
    dest: u64,
    raw_flags: u32,
    sanitized_flags: u32,
    geometry_count: usize,
    geometry: Option<&BlasTraceGeometry>,
    dest_va: u64,
    scratch_va: u64,
    result_bytes: u64,
    scratch_bytes: u64,
) {
    if !rt_trace() || RT_TRACE_BLAS_COUNT.fetch_add(1, Relaxed) >= RT_TRACE_BLAS_LIMIT {
        return;
    }
    let g = geometry.unwrap_or(&BlasTraceGeometry {
        kind: "none",
        flags: 0,
        vertex_format: 0,
        index_format: 0,
        vertex_count: 0,
        index_count: 0,
        stride: 0,
        vertex_gpu: 0,
        index_gpu: 0,
        transform_gpu: 0,
        aabb_count: 0,
        aabb_gpu: 0,
    });
    tracing::info!(
        target: "victory_gpu::dxr",
        dest = format_args!("{dest:#x}"),
        raw_flags,
        sanitized_flags,
        geometry_count,
        geom_kind = g.kind,
        geom_flags = g.flags,
        vertex_format = g.vertex_format,
        index_format = g.index_format,
        vertex_count = g.vertex_count,
        index_count = g.index_count,
        stride = g.stride,
        vertex_gpu = format_args!("{:#x}", g.vertex_gpu),
        index_gpu = format_args!("{:#x}", g.index_gpu),
        transform_gpu = format_args!("{:#x}", g.transform_gpu),
        aabb_count = g.aabb_count,
        aabb_gpu = format_args!("{:#x}", g.aabb_gpu),
        dest_va = format_args!("{dest_va:#x}"),
        scratch_va = format_args!("{scratch_va:#x}"),
        result_bytes,
        scratch_bytes,
        "dxr: bottom-level build"
    );
}

/// One-shot diagnostics gate: `VICTORY_RT_TRACE=1` already implies it, and
/// `VICTORY_DXR_INFOQUEUE=1` enables it on its own. Cached, so a default run
/// never casts for `ID3D12InfoQueue` or calls COM on this path.
fn infoqueue_probe() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        rt_trace() || enabled_by(std::env::var_os("VICTORY_DXR_INFOQUEUE").as_deref())
    })
}

/// Whether to turn on the D3D12 debug layer *only* so [`infoqueue_probe`] can
/// read validation messages. Unlike `VICTORY_D3D12_DEBUG` (which is much
/// slower), this is off by default and needs either the exact switch
/// `VICTORY_DXR_INFOQUEUE=1`, or native DXR together with `VICTORY_RT_TRACE=1`.
/// Cached: a default run never calls `D3D12GetDebugInterface` for this.
pub(crate) fn infoqueue_debug_layer() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        enabled_by(std::env::var_os("VICTORY_DXR_INFOQUEUE").as_deref())
            || (enabled_by(std::env::var_os("VICTORY_DXR").as_deref())
                && enabled_by(std::env::var_os("VICTORY_RT_TRACE").as_deref()))
    })
}

/// 0 = untouched, 1 = before the first BLAS build, 2 = after it, 3 = at Close.
static PROBE_PHASE: AtomicU8 = AtomicU8::new(0);

fn probe_hr(result: &windows::core::Result<()>) -> String {
    match result {
        Ok(()) => "S_OK".to_owned(),
        Err(e) => format!("{:#010x} ({})", e.code().0 as u32, e.message()),
    }
}

/// Logs the exact device-removed reason around the first native bottom-level
/// build and drains the first eight D3D12 validation messages the debug layer
/// stored up to that point. The InfoQueue cast fails when the device was not
/// created with the debug layer; that is reported instead of being silent.
fn probe_first_build(device: &ID3D12Device, after: bool) {
    if !infoqueue_probe() {
        return;
    }
    if !after {
        if PROBE_PHASE
            .compare_exchange(0, 1, Relaxed, Relaxed)
            .is_err()
        {
            return;
        }
        tracing::warn!(
            target: "victory_gpu::dxr",
            device_removed = %probe_hr(&unsafe { device.GetDeviceRemovedReason() }),
            "dxr: device-removed reason before first BLAS build"
        );
        return;
    }
    if PROBE_PHASE.swap(2, Relaxed) != 1 {
        return;
    }
    tracing::warn!(
        target: "victory_gpu::dxr",
        device_removed = %probe_hr(&unsafe { device.GetDeviceRemovedReason() }),
        "dxr: device-removed reason after first BLAS build"
    );
    let Ok(queue) = device.cast::<ID3D12InfoQueue>() else {
        tracing::warn!(
            target: "victory_gpu::dxr",
            "dxr: InfoQueue unavailable after first BLAS build"
        );
        return;
    };
    let count = unsafe { queue.GetNumStoredMessagesAllowedByRetrievalFilter() };
    tracing::warn!(
        target: "victory_gpu::dxr",
        count,
        "dxr: InfoQueue stored messages after first BLAS build"
    );
    for index in 0..count.min(8) {
        let mut bytes = 0usize;
        if unsafe { queue.GetMessage(index, None, &mut bytes) }.is_err() || bytes == 0 {
            continue;
        }
        // Word alignment satisfies `D3D12_MESSAGE`; round the byte size up.
        let mut storage = vec![0usize; bytes.div_ceil(size_of::<usize>()).max(1)];
        if unsafe { queue.GetMessage(index, Some(storage.as_mut_ptr().cast()), &mut bytes) }
            .is_err()
        {
            continue;
        }
        // SAFETY: `GetMessage` wrote one `D3D12_MESSAGE` into `storage`, whose
        // alignment and rounded-up size are sufficient for that structure.
        let message = unsafe { &*storage.as_ptr().cast::<D3D12_MESSAGE>() };
        // SAFETY: the queue owns the description until `ClearStoredMessages`;
        // it is copied into an owned string before the queue is cleared.
        let description = if message.pDescription.is_null() {
            String::new()
        } else {
            let raw = unsafe {
                std::slice::from_raw_parts(
                    message.pDescription.cast::<u8>(),
                    message.DescriptionByteLength,
                )
            };
            std::str::from_utf8(raw.trim_ascii_end())
                .unwrap_or("<non-utf8 description>")
                .to_owned()
        };
        let category = message.Category.0;
        let severity = message.Severity.0;
        let id = message.ID.0;
        if severity <= D3D12_MESSAGE_SEVERITY_ERROR.0 {
            tracing::error!(
                target: "victory_gpu::dxr",
                index, category, severity, id, description = %description,
                "dxr: InfoQueue error after first BLAS build"
            );
        } else {
            tracing::warn!(
                target: "victory_gpu::dxr",
                index, category, severity, id, description = %description,
                "dxr: InfoQueue message after first BLAS build"
            );
        }
    }
    // `ClearStoredMessages` returns no HRESULT here, so read the queue back
    // to log the result of the clear rather than just the call.
    unsafe { queue.ClearStoredMessages() };
    let remaining = unsafe { queue.GetNumStoredMessagesAllowedByRetrievalFilter() };
    tracing::warn!(
        target: "victory_gpu::dxr",
        remaining,
        "dxr: InfoQueue drained after first BLAS build"
    );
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
    (raw & !(ALLOW_UPDATE | PERFORM_UPDATE | PREFER_FAST_BUILD)) | PREFER_FAST_TRACE
}

fn index_format_info(raw: u32) -> Option<(u64, DXGI_FORMAT)> {
    match DXGI_FORMAT(crate::resource::pc_format(raw) as i32) {
        DXGI_FORMAT_R16_UINT | DXGI_FORMAT_R16_TYPELESS => Some((2u64, DXGI_FORMAT_R16_UINT)),
        DXGI_FORMAT_R32_UINT | DXGI_FORMAT_R32_TYPELESS => Some((4u64, DXGI_FORMAT_R32_UINT)),
        _ => None,
    }
}

/// Reads the dense liveness slot of each referenced bottom-level structure.
/// The host descriptor rewrite itself happens on the GPU; the CPU only supplies
/// the slot index and the table of resolved host addresses.
fn collect_tlas_slots(
    bytes: &[u8],
    mut lookup: impl FnMut(u64) -> Option<u32>,
) -> Vec<u32> {
    if !bytes.len().is_multiple_of(TLAS_INSTANCE_BYTES) {
        return Vec::new();
    }
    bytes
        .chunks_exact(TLAS_INSTANCE_BYTES)
        .map(|chunk| {
            let key = u64::from_le_bytes(chunk[0x38..0x40].try_into().unwrap()) & !0xFF;
            if key == 0 { u32::MAX } else { lookup(key).unwrap_or(u32::MAX) }
        })
        .collect::<Vec<u32>>()
}

/// Bounds for the CPU-side unpacked BVH4 decoder. They keep a malformed dump
/// from turning into an unbounded allocation.
const MAX_UPGRADE_GEOMS: usize = 2048;
const MAX_UPGRADE_TRIS: usize = 524_288;

struct StaticGeom {
    vert_offset: u32,
    vert_count: u32,
    opaque: bool,
}

#[allow(dead_code)]
struct StaticUpgrade {
    guest_key: u64,
    generation: u64,
    geometries: Vec<StaticGeom>,
    vertices: Vec<[f32; 3]>,
}

/// Picks three of a 64-byte node's four vertices using the winding byte.
fn decode_node_triangle(
    verts: &[[f32; 3]; 4],
    map: [usize; 3],
    id_byte: u32,
) -> Option<[[f32; 3]; 3]> {
    let i = (id_byte & 3) as usize;
    let j = ((id_byte >> 2) & 3) as usize;
    if i >= 3 || j >= 3 || i == j {
        return None;
    }
    let first = (3 - i - j) & 3;
    let tri = [verts[map[first]], verts[map[i]], verts[map[j]]];
    tri.iter()
        .all(|v| v.iter().all(|c| c.is_finite()))
        .then_some(tri)
}

/// Decodes an unpacked BVH4 dump into triangles placed at their exact
/// `GeometryIndex`/`PrimitiveIndex` slots. Geometry and primitive identity is
/// preserved; malformed, empty or Frame-0-equivalent dumps are rejected.
fn decode_static_bvh4_nodes(guest_key: u64, generation: u64, data: &[u8]) -> Option<StaticUpgrade> {
    if data.len() < 16 {
        return None;
    }
    let read_u32 = |off: usize| -> Option<u32> {
        Some(u32::from_le_bytes(data.get(off..off + 4)?.try_into().ok()?))
    };
    let num_elements = read_u32(0)? as usize;
    let offset_to_elements = read_u32(4)?;
    let dump_nodes = read_u32(8)? as usize;
    let size_bytes = read_u32(12)?;
    if offset_to_elements < 64
        || num_elements == 0
        || dump_nodes == 0
        || size_bytes < offset_to_elements
    {
        return None;
    }
    let avail_nodes = (data.len() - 16) / 64;
    let max_by_size = ((size_bytes - offset_to_elements) / 64) as usize;
    let node_count = num_elements
        .min(dump_nodes)
        .min(avail_nodes)
        .min(max_by_size);
    if node_count == 0 {
        return None;
    }

    #[derive(Clone, Copy)]
    struct GeomMeta {
        has_tris: bool,
        opaque: bool,
        max_prim: u32,
    }
    let mut geoms: Vec<GeomMeta> = Vec::new();
    let mut any_tri = false;
    let mut needs_upgrade = false;

    let parse_node = |node_idx: usize| -> ([[f32; 3]; 4], u32, u32, u32, u32) {
        let base = 16 + node_idx * 64;
        let dw = |k: usize| {
            u32::from_le_bytes(data[base + k * 4..base + k * 4 + 4].try_into().unwrap())
        };
        let verts = [
            [f32::from_bits(dw(0)), f32::from_bits(dw(1)), f32::from_bits(dw(2))],
            [f32::from_bits(dw(3)), f32::from_bits(dw(4)), f32::from_bits(dw(5))],
            [f32::from_bits(dw(6)), f32::from_bits(dw(7)), f32::from_bits(dw(8))],
            [f32::from_bits(dw(9)), f32::from_bits(dw(10)), f32::from_bits(dw(11))],
        ];
        (verts, dw(12), dw(13), dw(14), dw(15))
    };

    for node_idx in 0..node_count {
        let (verts, dw12, prim0, prim1, dw15) = parse_node(node_idx);
        let geom_idx = (dw12 >> 8) as usize;
        let opaque = (dw12 & 1) != 0;
        let has_tri1 = (dw12 & 0x80) != 0;
        let t0 = decode_node_triangle(&verts, [0, 1, 2], dw15 & 0xFF);
        let t1 = if has_tri1 {
            decode_node_triangle(&verts, [1, 3, 2], (dw15 >> 8) & 0xFF)
        } else {
            None
        };
        if t0.is_none() && t1.is_none() {
            continue;
        }
        if geom_idx >= MAX_UPGRADE_GEOMS {
            return None;
        }
        if geoms.len() <= geom_idx {
            geoms.resize(
                geom_idx + 1,
                GeomMeta {
                    has_tris: false,
                    opaque: true,
                    max_prim: 0,
                },
            );
        }
        let meta = &mut geoms[geom_idx];
        for (sub, tri, prim) in [(0usize, t0, prim0), (1usize, t1, prim1)] {
            if tri.is_none() {
                continue;
            }
            if prim as usize >= MAX_UPGRADE_TRIS {
                return None;
            }
            any_tri = true;
            if !meta.has_tris || prim > meta.max_prim {
                meta.max_prim = prim;
            }
            meta.has_tris = true;
            meta.opaque &= opaque;
            let frame0_prim = (node_idx * 2 + sub) as u32;
            if geom_idx != 0 || !opaque || prim != frame0_prim {
                needs_upgrade = true;
            }
        }
    }
    if !any_tri || !needs_upgrade {
        return None;
    }

    let mut total = 0usize;
    let mut offsets = Vec::with_capacity(geoms.len());
    let mut upgraded = Vec::with_capacity(geoms.len());
    for geom in &geoms {
        let tris = if geom.has_tris {
            geom.max_prim as usize + 1
        } else {
            0
        };
        total = total.checked_add(tris)?;
        if total > MAX_UPGRADE_TRIS {
            return None;
        }
        offsets.push(total - tris);
        upgraded.push(StaticGeom {
            vert_offset: ((total - tris) * 3) as u32,
            vert_count: (tris * 3) as u32,
            opaque: geom.opaque,
        });
    }

    let nan = f32::NAN;
    let mut vertices = vec![[nan; 3]; total * 3];
    for node_idx in 0..node_count {
        let (verts, dw12, prim0, prim1, dw15) = parse_node(node_idx);
        let geom_idx = (dw12 >> 8) as usize;
        let has_tri1 = (dw12 & 0x80) != 0;
        if let Some(tri0) = decode_node_triangle(&verts, [0, 1, 2], dw15 & 0xFF) {
            let at = (offsets[geom_idx] + prim0 as usize) * 3;
            vertices[at..at + 3].copy_from_slice(&tri0);
        }
        if has_tri1
            && let Some(tri1) = decode_node_triangle(&verts, [1, 3, 2], (dw15 >> 8) & 0xFF)
        {
            let at = (offsets[geom_idx] + prim1 as usize) * 3;
            vertices[at..at + 3].copy_from_slice(&tri1);
        }
    }
    Some(StaticUpgrade {
        guest_key,
        generation,
        geometries: upgraded,
        vertices,
    })
}

/// Fingerprints of a structure's shape and of the guest buffers it reads.
/// A shape change forces a rebuild; an unchanged source allows a no-op skip.
fn geometry_hashes(geometries: &[GeometrySpec]) -> (u64, u64) {
    const SEED: u64 = 0xcbf2_9ce4_8422_2325;
    fn mix(hash: u64, word: u64) -> u64 {
        (hash ^ word).wrapping_mul(0x100_0000_01b3)
    }
    let (mut topo, mut source) = (SEED, SEED);
    for geometry in geometries {
        topo = mix(topo, geometry.flags as u64);
        match geometry.kind {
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
                for word in [
                    index_format as u64,
                    vertex_format as u64,
                    index_count as u64,
                    vertex_count as u64,
                    stride,
                ] {
                    topo = mix(topo, word);
                }
                for word in [transform, index_va, vertex_va] {
                    source = mix(source, word);
                }
            }
            GeometryKind::Aabbs { count, va, stride } => {
                topo = mix(topo, count);
                topo = mix(topo, stride);
                source = mix(source, va);
            }
        }
    }
    (topo, source)
}

/// Fallback rewrite for devices where the compute pass cannot be compiled.
#[cfg(test)]
fn patch_tlas_instances_cpu(
    bytes: &mut [u8],
    mut lookup: impl FnMut(u64) -> u64,
) -> Result<u32, String> {
    if !bytes.len().is_multiple_of(TLAS_INSTANCE_BYTES) {
        return Err("dxr: unaligned TLAS instance buffer".to_owned());
    }
    let mut count = 0u32;
    for chunk in bytes.chunks_exact_mut(TLAS_INSTANCE_BYTES) {
        let key = u64::from_le_bytes(chunk[0x38..0x40].try_into().unwrap()) & !0xFF;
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

/// Whether scoped Enhanced Barriers are wanted for DXR lists. An opt-out
/// leaves the legacy global UAV barrier untouched.
fn dxr_enhanced_wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os("VICTORY_DXR_ENHANCED_BARRIERS").is_none_or(|v| v != "0")
    })
}

fn enhanced_supported(device: &ID3D12Device) -> bool {
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS12::default();
    // SAFETY: the API fills `options` using the byte size passed.
    let ok = unsafe {
        device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS12,
            (&raw mut options).cast(),
            size_of_val(&options) as u32,
        )
    }
    .is_ok();
    ok && options.EnhancedBarriersSupported.as_bool()
}

/// Returns the Enhanced Barriers interface when both sides allow it; the
/// caller falls back to a plain UAV barrier otherwise.
fn dxr_list7(device: &ID3D12Device, list: &ID3D12GraphicsCommandList4) -> Option<ID3D12GraphicsCommandList7> {
    if !dxr_enhanced_wanted() || !enhanced_supported(device) {
        return None;
    }
    list.cast::<ID3D12GraphicsCommandList7>().ok()
}

/// Flushes acceleration-structure writes. A scoped Enhanced global barrier is
/// used where the device supports it; otherwise the legacy UAV barrier is
/// emitted on the same list.
fn dxr_uav_barrier(
    list: &ID3D12GraphicsCommandList4,
    list7: Option<&ID3D12GraphicsCommandList7>,
) {
    if let Some(list7) = list7 {
        let all = [D3D12_GLOBAL_BARRIER {
            SyncBefore: D3D12_BARRIER_SYNC_ALL,
            SyncAfter: D3D12_BARRIER_SYNC_ALL,
            AccessBefore: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
            AccessAfter: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
        }];
        // SAFETY: the barrier array lives through the call.
        unsafe {
            list7.Barrier(&[D3D12_BARRIER_GROUP {
                Type: D3D12_BARRIER_TYPE_GLOBAL,
                NumBarriers: 1,
                Anonymous: D3D12_BARRIER_GROUP_0 {
                    pGlobalBarriers: all.as_ptr(),
                },
            }]);
        }
        return;
    }
    // SAFETY: the list is open and the barrier has no resource pointer.
    unsafe { list.ResourceBarrier(&[global_uav_barrier()]) };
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

/// Takes a dense liveness slot for a bottom-level structure. Slots freed by a
/// replaced structure are not handed out again until the GPU fence has passed.
fn take_blas_slot(state: &mut DxrState, key: u64) -> Option<u32> {
    let slot = state
        .free_slots
        .pop()
        .or_else(|| (state.next_slot < BLAS_EPOCH_SLOTS as u32).then(|| {
            let slot = state.next_slot;
            state.next_slot += 1;
            slot
        }))?;
    state.slot_keys[slot as usize] = Some(key);
    Some(slot)
}

/// Registers a completed build under the guest address the title used for it.
/// A superseded structure is retired only after the fence *and* a couple of
/// top-level epochs, so queued ray queries never read reclaimed memory.
#[allow(clippy::too_many_arguments)]
fn register_built(
    state: &mut DxrState,
    va: u64,
    bytes: u64,
    resource: ID3D12Resource,
    slice: Option<SlabSlice>,
    guest_va: u64,
    kind: AsKind,
    mirror_va: Option<u64>,
    mirror_slice: Option<SlabSlice>,
    sub: &mut DxrSubmission,
) -> u64 {
    let key = guest_va & !0xFF;
    let blas_slot = if kind == AsKind::Blas {
        take_blas_slot(state, key)
    } else {
        None
    };
    if let Some(old) = state.registry.insert(
        key,
        AsSlot {
            va,
            bytes,
            generation: 0,
            kind,
            resource,
            slice,
            blas_slot,
            last_seen_epoch: 0,
            mirror_va,
            mirror_slice,
            topo_hash: 0,
            source_hash: 0,
            consecutive_refits: 0,
        },
    ) {
        let release_fence = sub.fence.saturating_add(4);
        let release_epoch = if old.kind == AsKind::Blas {
            state.tlas_epoch.saturating_add(2)
        } else {
            0
        };
        if let Some(slice) = old.slice {
            state.slabs.retire(slice, release_epoch, release_fence);
        }
        if let Some(slice) = old.mirror_slice {
            state.slabs.retire(slice, release_epoch, release_fence);
        }
        if let Some(slot) = old.blas_slot {
            state.retired_slots.push((release_fence, slot));
            state.slot_keys[slot as usize] = None;
        }
        state
            .retired_as
            .push((release_fence, release_epoch, old.resource));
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
) -> Result<(), String> {
    let key = dest & !0xFF;
    if key == 0 || geoms.is_empty() {
        return Err("dxr: empty bottom-level destination or geometry list".to_owned());
    }
    let (topo_hash, source_hash) = geometry_hashes(&geoms);
    let sanitized = sanitize_blas_flags(flags);
    let traced = rt_trace();
    let device = state.core.as_ref().unwrap().device.clone();
    let mut first_geom = None;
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
                if traced && first_geom.is_none() {
                    first_geom = Some(BlasTraceGeometry {
                        kind: "triangles",
                        flags: geom.flags,
                        vertex_format,
                        index_format,
                        vertex_count: vc,
                        index_count: ic,
                        stride,
                        vertex_gpu: vb_gpu,
                        index_gpu: ib_gpu,
                        transform_gpu: xf_gpu,
                        aabb_count: 0,
                        aabb_gpu: 0,
                    });
                }
                D3D12_RAYTRACING_GEOMETRY_DESC {
                    Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
                    Flags: D3D12_RAYTRACING_GEOMETRY_FLAGS(sanitize_geometry_flags(geom.flags) as i32),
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
                if traced && first_geom.is_none() {
                    first_geom = Some(BlasTraceGeometry {
                        kind: "aabbs",
                        flags: geom.flags,
                        vertex_format: 0,
                        index_format: 0,
                        vertex_count: 0,
                        index_count: 0,
                        stride,
                        vertex_gpu: 0,
                        index_gpu: 0,
                        transform_gpu: 0,
                        aabb_count: cnt,
                        aabb_gpu: ab_gpu,
                    });
                }
                D3D12_RAYTRACING_GEOMETRY_DESC {
                    Type: D3D12_RAYTRACING_GEOMETRY_TYPE_PROCEDURAL_PRIMITIVE_AABBS,
                    Flags: D3D12_RAYTRACING_GEOMETRY_FLAGS(sanitize_geometry_flags(geom.flags) as i32),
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
    inputs.Flags = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAGS(sanitized as i32);
    let refit = refit_enabled().then(|| state.registry.get(key).cloned()).flatten().filter(|old| {
        old.kind == AsKind::Blas
            && old.topo_hash == topo_hash
            && old.consecutive_refits < refit_period()
            && (!skip_noop_refit() || old.source_hash != source_hash)
    });
    if let Some(old) = refit {
        let allow = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_UPDATE.0 as u32;
        let perform = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PERFORM_UPDATE.0 as u32;
        let mut update = inputs;
        update.Flags = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAGS(
            (sanitized | allow | perform) as i32,
        );
        probe_first_build(&device, false);
        let (scratch_va, scratch_bytes, scratch_resource) = state
            .core
            .as_ref()
            .unwrap()
            .build_update_into(list, &update, old.va, old.va)?;
        probe_first_build(&device, true);
        if traced {
            trace_blas(
                dest,
                flags,
                sanitized,
                descriptions.len(),
                first_geom.as_ref(),
                old.va,
                scratch_va,
                old.bytes,
                scratch_bytes,
            );
        }
        let _ = state.pool.defer(scratch_va, scratch_bytes, "update scratch", 1);
        sub.resources.push(scratch_resource);
        if let Some(slot) = state.registry.get_mut(key) {
            slot.last_seen_epoch = state.tlas_epoch;
            slot.source_hash = source_hash;
            slot.consecutive_refits = slot.consecutive_refits.saturating_add(1);
        }
        bump(STAT_BLAS);
        return Ok(());
    }
    let info = state.core.as_ref().unwrap().prebuild(&inputs)?;
    let need = align_as(info.ResultDataMaxSizeInBytes);
    // A/B probe: skip slab allocation entirely and take the committed-result
    // fallback below, which owns one result resource per structure.
    let allocated = if no_slab() {
        None
    } else {
        state.slabs.alloc(&device, SlabTier::TransientDynamicTlas, need)
    };
    let (result, slice, dest_va) = match allocated {
        Some(allocated) => allocated,
        None => {
            // A slab could not be made: keep the old committed-resource path
            // rather than dropping the build entirely.
            probe_first_build(&device, false);
            let built = state.core.as_ref().unwrap().build(list, &inputs)?;
            probe_first_build(&device, true);
            let (va, bytes, resource, scratch_va, scratch_bytes, scratch_resource) =
                built.into_parts();
            if traced {
                trace_blas(
                    dest,
                    flags,
                    sanitized,
                    descriptions.len(),
                    first_geom.as_ref(),
                    va,
                    scratch_va,
                    bytes,
                    scratch_bytes,
                );
            }
            let _ = state.pool.defer(scratch_va, scratch_bytes, "scratch", 1);
            sub.resources.push(scratch_resource);
            register_built(state, va, bytes, resource, None, key, AsKind::Blas, None, None, sub);
            note_blas_topology(state, key, topo_hash, source_hash);
            bump(STAT_BLAS);
            return Ok(());
        }
    };
    probe_first_build(&device, false);
    let (scratch_va, scratch_bytes, scratch_resource) = state
        .core
        .as_ref()
        .unwrap()
        .build_into(list, &inputs, dest_va)?;
    probe_first_build(&device, true);
    if traced {
        trace_blas(
            dest,
            flags,
            sanitized,
            descriptions.len(),
            first_geom.as_ref(),
            dest_va,
            scratch_va,
            need,
            scratch_bytes,
        );
    }
    let _ = state.pool.defer(scratch_va, scratch_bytes, "scratch", 1);
    sub.resources.push(scratch_resource);
    register_built(
        state, dest_va, need, result, Some(slice), key, AsKind::Blas, None, None, sub,
    );
    note_blas_topology(state, key, topo_hash, source_hash);
    bump(STAT_BLAS);
    Ok(())
}

/// Records the fingerprints that decide whether the next build may be a refit.
fn note_blas_topology(state: &mut DxrState, key: u64, topo: u64, source: u64) {
    if let Some(slot) = state.registry.get_mut(key) {
        slot.topo_hash = topo;
        slot.source_hash = source;
        slot.consecutive_refits = 0;
    }
}

/// Unpacks the title's static BVH4 dump and builds a host bottom-level
/// structure from its exact triangles, geometry indices and opacity flags.
fn replay_static_extract(
    state: &mut DxrState,
    list: &ID3D12GraphicsCommandList4,
    dest: u64,
    size: u64,
    sub: &mut DxrSubmission,
) -> Result<(), String> {
    let key = dest & !0xFF;
    if key == 0 || size == 0 {
        return Err("dxr: empty static structure dump".to_owned());
    }
    let data = guest_bytes(dest, size)?;
    let upgrade = decode_static_bvh4_nodes(key, state.tlas_epoch, &data)
        .ok_or_else(|| "dxr: no upgradeable static structure in the dump".to_owned())?;
    let mut bytes = Vec::with_capacity(upgrade.vertices.len() * 16);
    for vertex in &upgrade.vertices {
        for component in vertex {
            bytes.extend_from_slice(&component.to_le_bytes());
        }
    }
    let vertex_bytes = bytes.len() as u64;
    let index_count = upgrade.vertices.len() as u32;
    for i in 0..index_count {
        bytes.extend_from_slice(&i.to_le_bytes());
    }
    let device = state.core.as_ref().unwrap().device.clone();
    let (upload, upload_va, _) = upload_bytes(&device, &bytes)?;
    sub.resources.push(upload);
    let mut descriptions = Vec::with_capacity(upgrade.geometries.len());
    for geom in &upgrade.geometries {
        if geom.vert_count == 0 {
            continue;
        }
        descriptions.push(D3D12_RAYTRACING_GEOMETRY_DESC {
            Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
            Flags: if geom.opaque {
                D3D12_RAYTRACING_GEOMETRY_FLAGS(D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE.0)
            } else {
                D3D12_RAYTRACING_GEOMETRY_FLAGS(0)
            },
            Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                    Transform3x4: 0,
                    IndexFormat: DXGI_FORMAT_R32_UINT,
                    VertexFormat: DXGI_FORMAT_R32G32B32_FLOAT,
                    IndexCount: geom.vert_count,
                    VertexCount: geom.vert_count,
                    IndexBuffer: upload_va + vertex_bytes + u64::from(geom.vert_offset) * 4,
                    VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE {
                        StartAddress: upload_va + u64::from(geom.vert_offset) * 12,
                        StrideInBytes: 12,
                    },
                },
            },
        });
    }
    if descriptions.is_empty() {
        return Err("dxr: the static dump has no triangles".to_owned());
    }
    let mut inputs = state.core.as_ref().unwrap().blas_inputs(&descriptions);
    let fast = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE.0 as u32;
    let compact = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_COMPACTION.0 as u32;
    inputs.Flags = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAGS((fast | compact) as i32);
    let info = state.core.as_ref().unwrap().prebuild(&inputs)?;
    let need = align_as(info.ResultDataMaxSizeInBytes);
    let (result, slice, dest_va) = state
        .slabs
        .alloc(&device, SlabTier::StaticCompacted, need)
        .ok_or_else(|| "dxr: no static slab for an upgraded structure".to_owned())?;
    let (info, info_va) = make_uav_buffer(&device, 8)?;
    sub.resources.push(info.clone());
    let readback = make_readback(&device, 8)?;
    sub.compact_readbacks.push(CompactReadback {
        key,
        info,
        readback,
    });
    probe_first_build(&device, false);
    let (scratch_va, scratch_bytes, scratch_resource) = state
        .core
        .as_ref()
        .unwrap()
        .build_with_postbuild_into(list, &inputs, dest_va, info_va)?;
    probe_first_build(&device, true);
    let _ = state.pool.defer(scratch_va, scratch_bytes, "static scratch", 1);
    sub.resources.push(scratch_resource);
    register_built(
        state, dest_va, need, result, Some(slice), key, AsKind::Blas, None, None, sub,
    );
    note_blas_topology(state, key, 0, 0);
    bump(STAT_EXTRACT);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn replay_tlas(
    state: &mut DxrState,
    list: &ID3D12GraphicsCommandList4,
    list7: Option<&ID3D12GraphicsCommandList7>,
    dest: u64,
    flags: u32,
    instances: u32,
    instance_va: u64,
    sub: &mut DxrSubmission,
) -> Result<(), String> {
    let key = dest & !0xFF;
    if key == 0 {
        return Err("dxr: empty top-level destination".to_owned());
    }
    let device = state.core.as_ref().unwrap().device.clone();
    let (va, count, mirror_inst_va) = if instances == 0 || instance_va == 0 {
        (0u64, 0u32, 0u64)
    } else {
        let len = u64::from(instances).saturating_mul(TLAS_INSTANCE_BYTES as u64);
        let nodes = guest_bytes(instance_va, len)?;
        let epoch = state.tlas_epoch.saturating_add(1);
        let mut host_table = vec![0u64; BLAS_EPOCH_SLOTS];
        let slots = collect_tlas_slots(&nodes, |blas_key| {
            state.registry.get_mut(blas_key).and_then(|slot| {
                slot.last_seen_epoch = epoch;
                let slot_id = slot.blas_slot?;
                host_table[slot_id as usize] = slot.va;
                Some(slot_id)
            })
        });
        let (guest, guest_va, _) = upload_bytes(&device, &nodes)?;
        sub.resources.push(guest);
        let slot_bytes: Vec<u8> = slots.iter().flat_map(|s| s.to_le_bytes()).collect();
        let (slot_resource, slot_va, _) = upload_bytes(&device, &slot_bytes)?;
        sub.resources.push(slot_resource);
        let table_bytes: Vec<u8> = host_table.iter().flat_map(|v| v.to_le_bytes()).collect();
        let (table_resource, table_va, _) = upload_bytes(&device, &table_bytes)?;
        sub.resources.push(table_resource);
        let (patched, patched_va) = make_uav_buffer(&device, len)?;
        sub.resources.push(patched.clone());
        let (mirror, mirror_va) = if mirror_tlas_enabled() {
            let (buffer, mirror_va) = make_uav_buffer(&device, len)?;
            sub.resources.push(buffer);
            (true, mirror_va)
        } else {
            (false, 0)
        };
        let _ = mirror;
        record_patch_pass(
            state,
            list,
            guest_va,
            table_va,
            slot_va,
            patched_va,
            if mirror_tlas_enabled() { mirror_va } else { 0 },
            instances,
            epoch,
            sub,
            list7,
        )?;
        (patched_va, instances, mirror_va)
    };
    let mut inputs = state.core.as_ref().unwrap().tlas_inputs(va, count);
    inputs.Flags = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAGS(
        sanitize_tlas_flags(flags) as i32,
    );
    let info = state.core.as_ref().unwrap().prebuild(&inputs)?;
    let need = align_as(info.ResultDataMaxSizeInBytes);
    let allocated = state.slabs.alloc(&device, SlabTier::TransientDynamicTlas, need);
    let (result, slice, dest_va) = match allocated {
        Some(allocated) => allocated,
        None => {
            let built = state.core.as_ref().unwrap().build(list, &inputs)?;
            let (va, bytes, resource, scratch_va, scratch_bytes, scratch_resource) =
                built.into_parts();
            let _ = state.pool.defer(scratch_va, scratch_bytes, "scratch", 1);
            sub.resources.push(scratch_resource);
            register_built(
                state, va, bytes, resource, None, key, AsKind::Tlas, None, None, sub,
            );
            bump(STAT_TLAS);
            return Ok(());
        }
    };
    let (scratch_va, scratch_bytes, scratch_resource) = state
        .core
        .as_ref()
        .unwrap()
        .build_into(list, &inputs, dest_va)?;
    let _ = state.pool.defer(scratch_va, scratch_bytes, "scratch", 1);
    sub.resources.push(scratch_resource);
    // A second top-level structure with TRIANGLE_CULL_DISABLE cleared gives
    // the descriptor layer a twin for culled instances (ARCH-13).
    let (mirror_va, mirror_slice) = if mirror_inst_va != 0 {
        let mut mirror_inputs = state.core.as_ref().unwrap().tlas_inputs(mirror_inst_va, count);
        mirror_inputs.Flags = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAGS(
            sanitize_tlas_flags(flags) as i32,
        );
        let mirror_info = state.core.as_ref().unwrap().prebuild(&mirror_inputs)?;
        let mirror_need = align_as(mirror_info.ResultDataMaxSizeInBytes);
        match state.slabs.alloc(
            &device,
            SlabTier::TransientDynamicTlas,
            mirror_need,
        ) {
            Some((buffer, mirror_slice, mirror_dest)) => {
                let (mv, mb, mr) = state
                    .core
                    .as_ref()
                    .unwrap()
                    .build_into(list, &mirror_inputs, mirror_dest)?;
                let _ = state.pool.defer(mv, mb, "mirror scratch", 1);
                sub.resources.push(mr);
                sub.resources.push(buffer);
                (Some(mirror_dest), Some(mirror_slice))
            }
            None => (None, None),
        }
    } else {
        (None, None)
    };
    register_built(
        state,
        dest_va,
        need,
        result,
        Some(slice),
        key,
        AsKind::Tlas,
        mirror_va,
        mirror_slice,
        sub,
    );
    bump(STAT_TLAS);
    Ok(())
}

/// Schedules refreshes of the guest buffers a list operation will read, so the
/// submission's upload stage makes them current before the host builds. This
/// runs on the recording thread and only touches shadow bookkeeping.
pub(crate) fn prepare_list_op(list: &crate::host::HostList, op: &DxrOp) {
    match op {
        DxrOp::BuildBlas { geometries, .. } => {
            for geometry in geometries {
                match geometry.kind {
                    GeometryKind::Triangles {
                        transform,
                        index_format,
                        index_count,
                        vertex_count,
                        index_va,
                        vertex_va,
                        stride,
                        ..
                    } => {
                        if vertex_va != 0 && vertex_count > 0 {
                            let len = u64::from(vertex_count)
                                .saturating_mul(stride.max(12));
                            if let Some(shadow) = crate::shadow::find(vertex_va, len) {
                                shadow.refresh(list, vertex_va, len);
                            }
                        }
                        if index_va != 0 && index_count > 0 {
                            let elem = index_format_info(index_format).map_or(4, |(e, _)| e);
                            let len = u64::from(index_count).saturating_mul(elem);
                            if let Some(shadow) = crate::shadow::find(index_va, len) {
                                shadow.refresh(list, index_va, len);
                            }
                        }
                        if transform != 0
                            && let Some(shadow) = crate::shadow::find(transform, 48)
                        {
                            shadow.refresh(list, transform, 48);
                        }
                    }
                    GeometryKind::Aabbs { count, va, stride } => {
                        if va != 0 && count > 0 {
                            let len = count.saturating_mul(stride.max(24));
                            if let Some(shadow) = crate::shadow::find(va, len) {
                                shadow.refresh(list, va, len);
                            }
                        }
                    }
                }
            }
        }
        DxrOp::BuildTlas {
            instances,
            instance_descs,
            ..
        } => {
            if *instances > 0 && *instance_descs != 0 {
                let len = u64::from(*instances).saturating_mul(TLAS_INSTANCE_BYTES as u64);
                if let Some(shadow) = crate::shadow::find(*instance_descs, len) {
                    shadow.refresh(list, *instance_descs, len);
                }
            }
        }
        DxrOp::Copy { .. } | DxrOp::ExtractStatic { .. } => {}
    }
}

/// Copies the oldest `limit` descriptions without removing them. The caller
/// commits them only after the list closes, so a failed submission retries the
/// same prefix instead of dropping it.
fn clone_batch(pending: &VecDeque<HostOp>, limit: usize) -> Vec<HostOp> {
    pending.iter().take(limit).cloned().collect()
}

/// Removes the descriptions that have been replayed into a closed list.
fn consume_batch(pending: &mut VecDeque<HostOp>, count: usize) {
    let n = count.min(pending.len());
    let _ = pending.drain(..n);
}

/// Resolves the allocator owner for one submission. A completed submission
/// from the free pool donates its allocator; a fresh owner is created only
/// when the pool is empty. The selected allocator is reset exactly once
/// before the caller records into it: D3D12 forbids reusing an allocator that
/// was not reset after its previous submission completed. `create` and
/// `reset` are injected so the reuse policy and the single-reset rule are
/// testable without a device. A failed reset discards the owner instead of
/// handing it back to the caller's pool.
fn prepare_allocator<A>(
    recycled: Option<A>,
    create: impl FnOnce() -> Option<A>,
    reset: impl FnOnce(&A) -> bool,
) -> Option<A> {
    let owner = match recycled {
        Some(owner) => owner,
        None => create()?,
    };
    if reset(&owner) {
        Some(owner)
    } else {
        None
    }
}

/// Replays the bridge's queued descriptions on the submission thread. The
/// host list carrying these builds is appended after the title's lists in the
/// same submission, so every guest producer has finished recording. Only a
/// bounded prefix is recorded here; the rest stay queued for the next
/// submission, preserving order and never dropping a description.
pub(crate) fn record_submission(
    lists: &mut Vec<Option<ID3D12CommandList>>,
    fence: u64,
    list_ops: Vec<HostOp>,
) -> bool {
    if !enabled() || GATE.ensure().is_err() {
        return false;
    }
    let mut incoming = list_ops;
    let _ = submit_queued(|_, op| incoming.push(op));
    let mut guard = lock_runtime();
    let Some(state) = guard.as_mut() else { return false };
    // One persistent FIFO for both the lists' ops and the bridge queue. The
    // batching limit changes only how much of it reaches the card at once.
    state.pending_ops.extend(incoming);
    let limit = as_batch_limit();
    let batch = clone_batch(&state.pending_ops, limit);
    let batch_len = batch.len();
    let deferred = state.pending_ops.len().saturating_sub(batch_len);
    if batch.is_empty() && state.pending_compactions.is_empty() {
        return false;
    }
    let began = rt_trace().then(std::time::Instant::now);
    let device = state.core.as_ref().unwrap().device.clone();
    // A submission returned by finish() has had its fence completed, so its
    // allocator may be reset and recorded into again. Creating one while the
    // pool is non-empty only leaks allocator objects until the 20-submission
    // device failure. Reset the chosen allocator once, whichever its source.
    let Some(mut sub) = prepare_allocator(
        state.free_submissions.pop(),
        || {
            // SAFETY: fresh allocator from the live host device.
            let Ok(allocator) = (unsafe {
                device.CreateCommandAllocator::<ID3D12CommandAllocator>(
                    D3D12_COMMAND_LIST_TYPE_DIRECT,
                )
            }) else {
                return None;
            };
            Some(DxrSubmission {
                fence: 0,
                tlas_epoch: 0,
                allocator,
                resources: Vec::new(),
                kept_shadows: Vec::new(),
                readbacks: Vec::new(),
                compact_readbacks: Vec::new(),
            })
        },
        // SAFETY: the allocator is idle here, either freshly created or
        // retired by a fence that has already completed.
        |sub| unsafe { sub.allocator.Reset() }.is_ok(),
    ) else {
        // A failed reset discards the submission; it is never returned to
        // the free pool or used to create a command list.
        return false;
    };
    sub.fence = fence;
    sub.tlas_epoch = 0;
    sub.resources.clear();
    sub.kept_shadows.clear();
    sub.readbacks.clear();
    sub.compact_readbacks.clear();
    // SAFETY: command objects are created from the live host device with an
    // allocator that was just reset and whose fence has completed.
    let Ok(list): Result<ID3D12GraphicsCommandList, _> = (unsafe {
        device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &sub.allocator, None)
    }) else {
        state.free_submissions.push(sub);
        return false;
    };
    let Ok(list4) = list.cast::<ID3D12GraphicsCommandList4>() else {
        state.free_submissions.push(sub);
        return false;
    };
    if let Ok(object) = list.cast::<ID3D12Object>() {
        // SAFETY: a plain call on a live command list.
        let _ = unsafe { object.SetName(&windows::core::HSTRING::from("victory dxr")) };
    }
    let list7 = dxr_list7(&device, &list4);
    let _ = state.pool.submit(fence);
    let compactions = std::mem::take(&mut state.pending_compactions);
    let mut any_built = !compactions.is_empty();
    for compact in compactions {
        let Some((buffer, slice, dest_va)) = state.slabs.alloc(
            &device,
            SlabTier::StaticCompacted,
            compact.compacted_size,
        ) else {
            state.pending_compactions.push(compact);
            continue;
        };
        // SAFETY: both structures are alive and the command stays in this
        // submission until its fence completes.
        unsafe {
            list4.CopyRaytracingAccelerationStructure(
                dest_va,
                compact.va,
                D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_COMPACT,
            );
        }
        sub.resources.push(buffer.clone());
        register_built(
            state,
            dest_va,
            compact.compacted_size,
            buffer,
            Some(slice),
            compact.key,
            AsKind::Blas,
            None,
            None,
            &mut sub,
        );
        let release_fence = fence.saturating_add(4);
        let release_epoch = state.tlas_epoch.saturating_add(2);
        state.slabs.retire(compact.slice, release_epoch, release_fence);
        state
            .retired_as
            .push((release_fence, release_epoch, compact.resource));
        note_blas_topology(state, compact.key, 0, 0);
        bump(STAT_COMPACTED);
    }
    let mut blas_built = false;
    for op in batch {
        let outcome = match op {
            HostOp::BuildBlas { dest, flags, geometries, .. } => {
                let res = replay_blas(state, &list4, dest, flags, geometries, &mut sub);
                if res.is_ok() {
                    blas_built = true;
                    any_built = true;
                }
                res
            }
            HostOp::BuildTlas { dest, flags, instances, instance_descs, .. } => {
                if blas_built {
                    dxr_uav_barrier(&list4, list7.as_ref());
                    blas_built = false;
                }
                let res = replay_tlas(
                    state, &list4, list7.as_ref(), dest, flags, instances, instance_descs, &mut sub,
                );
                if res.is_ok() {
                    state.tlas_epoch = state.tlas_epoch.saturating_add(1);
                    sub.tlas_epoch = state.tlas_epoch;
                    any_built = true;
                }
                res
            }
            HostOp::Copy { .. } => {
                // The title already performs this copy in dual-run mode.
                bump(STAT_COPIES);
                Ok(())
            }
            HostOp::ExtractStatic { dest, size } => {
                let res = replay_static_extract(state, &list4, dest, size, &mut sub);
                if res.is_ok() {
                    // This path records a real native build and a compact
                    // query; without this the list would never be submitted.
                    blas_built = true;
                    any_built = true;
                }
                res
            }
        };
        if let Err(e) = outcome {
            tracing::warn!(error = %e, "dxr: a queued operation was not built");
            bump(STAT_SKIPPED);
        }
    }
    if let Some(began) = began {
        tracing::info!(
            target: "victory_gpu::dxr",
            fence,
            ops = batch_len,
            deferred,
            cap = limit,
            elapsed_us = began.elapsed().as_micros(),
            "dxr: acceleration-structure submission batch"
        );
    }
    if !any_built {
        // Nothing was recorded, so these descriptions have been handled on
        // this path and must not be replayed on the next submission.
        consume_batch(&mut state.pending_ops, batch_len);
        return false;
    }
    dxr_uav_barrier(&list4, list7.as_ref());
    schedule_epoch_readback(state, &list4, &mut sub);
    schedule_compact_copies(&list4, &mut sub);
    // SAFETY: every recorded build has finished; the list is closed once.
    let close = unsafe { list4.Close() };
    if infoqueue_probe()
        && PROBE_PHASE.load(Relaxed) == 2
        && PROBE_PHASE.compare_exchange(2, 3, Relaxed, Relaxed).is_ok()
    {
        tracing::warn!(
            target: "victory_gpu::dxr",
            close_hr = %probe_hr(&close),
            device_removed = %probe_hr(&unsafe { device.GetDeviceRemovedReason() }),
            "dxr: Close / device-removed reason after first BLAS submission"
        );
    }
    if close.is_err() {
        return false;
    }
    let Ok(cmd) = list.cast::<ID3D12CommandList>() else { return false };
    // Only now, with the list closed, is the batch committed. Failures above
    // leave the prefix queued so no description is ever silently lost.
    consume_batch(&mut state.pending_ops, batch_len);
    lists.push(Some(cmd));
    state.pending.push(sub);
    true
}

/// Runs the direct → compute → direct fence sequence after a submission. With
/// DXR off, or with `VICTORY_DXR_NO_CROSS_QUEUE=1`, no compute queue, fence or
/// list is touched; the direct queue keeps its own flow either way.
pub(crate) fn cross_queue_sync(direct: &ID3D12CommandQueue) {
    if !enabled() || no_cross_queue() {
        return;
    }
    let mut guard = lock_runtime();
    let Some(state) = guard.as_mut() else { return };
    let Some(cross) = state.cross_queue.as_mut() else { return };
    let value = cross.value.saturating_add(1);
    // SAFETY: all objects were created from the live device at activation and
    // the closed compute list may be executed repeatedly.
    unsafe {
        if direct.Signal(&cross.fence, value).is_err() {
            return;
        }
        if cross.compute.Wait(&cross.fence, value).is_err() {
            return;
        }
        let Ok(list) = cross.list.cast::<ID3D12CommandList>() else {
            return;
        };
        cross.compute.ExecuteCommandLists(&[Some(list)]);
        if cross.compute.Signal(&cross.fence, value.saturating_add(1)).is_err() {
            return;
        }
        if direct.Wait(&cross.fence, value.saturating_add(1)).is_err() {
            return;
        }
    }
    cross.value = value.saturating_add(1);
}

/// The host has waited for `fence`: only now may this submission's buffers
/// and command allocator be dropped.
pub(crate) fn finish(fence: u64) {
    if no_host() {
        return;
    }
    let mut guard = lock_runtime();
    let Some(state) = guard.as_mut() else { return };
    while state.pending.first().is_some_and(|sub| sub.fence <= fence) {
        let mut sub = state.pending.remove(0);
        state.completed_tlas_epoch = state.completed_tlas_epoch.max(sub.tlas_epoch);
        for readback in &sub.readbacks {
            let mut ptr = std::ptr::null_mut();
            // SAFETY: the fence completed, so the GPU no longer writes this
            // mapped range; the mapping covers the whole buffered table.
            let mapped = unsafe { readback.Map(0, None, Some(&mut ptr)) };
            if mapped.is_ok() && !ptr.is_null() {
                let words = unsafe {
                    std::slice::from_raw_parts(ptr.cast::<u32>(), BLAS_EPOCH_TOTAL_WORDS)
                };
                state.gpu_epochs.copy_from_slice(words);
                state.last_gpu_liveness_epoch = state
                    .last_gpu_liveness_epoch
                    .max(sub.tlas_epoch.max(1));
                // SAFETY: the mapping was obtained just above.
                unsafe { readback.Unmap(0, None) };
            }
        }
        for query in &sub.compact_readbacks {
            let mut ptr = std::ptr::null_mut();
            // SAFETY: the fence completed, so the eight-byte readback is no
            // longer written by the device.
            let mapped = unsafe { query.readback.Map(0, None, Some(&mut ptr)) };
            if mapped.is_ok() && !ptr.is_null() {
                let size = unsafe { (ptr.cast::<u64>()).read_unaligned() };
                // SAFETY: the mapping was obtained just above.
                unsafe { query.readback.Unmap(0, None) };
                let old = state.registry.get(query.key).cloned();
                if let Some(old) = old
                    && old.kind == AsKind::Blas
                    && let Some(slice) = old.slice
                {
                    let compacted = align_as(size);
                    if compacted >= AS_ALIGN && compacted * 5 < old.bytes * 4 {
                        state.pending_compactions.push(PendingCompact {
                            key: query.key,
                            va: old.va,
                            resource: old.resource,
                            slice,
                            compacted_size: compacted,
                        });
                    }
                }
            }
        }
        // The allocator may be used again; every buffer it owned is dropped
        // here, after the fence that retired it.
        sub.resources.clear();
        sub.kept_shadows.clear();
        sub.readbacks.clear();
        sub.compact_readbacks.clear();
        if state.free_submissions.len() < 4 {
            state.free_submissions.push(sub);
        }
    }
    sweep_unreachable_blases(state, fence);
    let completed_epoch = state.completed_tlas_epoch;
    state
        .retired_as
        .retain(|(rel_fence, rel_epoch, _)| fence < *rel_fence || completed_epoch < *rel_epoch);
    let _ = state.slabs.drain_retired(completed_epoch, fence);
    // Slots whose fence has completed may be handed to the next structure.
    let mut i = 0;
    while i < state.retired_slots.len() {
        if fence >= state.retired_slots[i].0 {
            let (_, slot) = state.retired_slots.remove(i);
            state.free_slots.push(slot);
        } else {
            i += 1;
        }
    }
    for (buffer, _) in state.slabs.reclaim_empty_slabs() {
        drop(buffer);
    }
    let _ = state.pool.complete(fence);
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;
    use std::thread;

    #[derive(Clone)]
    struct FakeAllocatorOwner {
        resets: Rc<Cell<usize>>,
    }

    #[test]
    fn recycled_allocator_is_reset_once_and_no_fresh_one_is_created() {
        let resets = Rc::new(Cell::new(0));
        let created = Rc::new(Cell::new(0));
        let owner = prepare_allocator(
            Some(FakeAllocatorOwner {
                resets: Rc::clone(&resets),
            }),
            || {
                created.set(created.get() + 1);
                Some(FakeAllocatorOwner {
                    resets: Rc::clone(&resets),
                })
            },
            |owner| {
                owner.resets.set(owner.resets.get() + 1);
                true
            },
        )
        .expect("a completed allocator must be accepted");
        assert_eq!(
            created.get(),
            0,
            "no wasted allocator while the pool is non-empty"
        );
        assert_eq!(
            owner.resets.get(),
            1,
            "reset must run exactly once before recording"
        );
    }

    #[test]
    fn empty_pool_creates_one_allocator_and_resets_it_once() {
        let resets = Rc::new(Cell::new(0));
        let created = Rc::new(Cell::new(0));
        let owner = prepare_allocator(
            None::<FakeAllocatorOwner>,
            || {
                created.set(created.get() + 1);
                Some(FakeAllocatorOwner {
                    resets: Rc::clone(&resets),
                })
            },
            |owner| {
                owner.resets.set(owner.resets.get() + 1);
                true
            },
        )
        .expect("a fresh allocator must be accepted");
        assert_eq!(
            created.get(),
            1,
            "create exactly one allocator for an empty pool"
        );
        assert_eq!(
            owner.resets.get(),
            1,
            "reset must run exactly once before recording"
        );
    }

    #[test]
    fn failed_reset_discards_the_allocator() {
        let resets = Rc::new(Cell::new(0));
        let owner = prepare_allocator(
            Some(FakeAllocatorOwner {
                resets: Rc::clone(&resets),
            }),
            || -> Option<FakeAllocatorOwner> { panic!("must not create while recycling") },
            |owner| {
                owner.resets.set(owner.resets.get() + 1);
                false
            },
        );
        assert!(
            owner.is_none(),
            "a failed reset must not reach recording or the pool"
        );
        assert_eq!(resets.get(), 1);
    }

    #[test]
    fn patch_shader_root_signature_uses_valid_hlsl_tokens() {
        let rs = PATCH_HLSL
            .lines()
            .find_map(|line| {
                line.trim()
                    .strip_prefix("#define RS \"")
                    .and_then(|rest| rest.strip_suffix('"'))
            })
            .expect("patch shader must define a root signature");
        assert_eq!(
            rs,
            "RootConstants(num32BitConstants=4, b0), SRV(t0), SRV(t1), SRV(t2), UAV(u0), UAV(u1), UAV(u2)"
        );
        assert!(!rs.contains("RootSRV"), "{rs}");
        assert!(!rs.contains("RootUAV"), "{rs}");
        for binding in [
            "ByteAddressBuffer guest_inst : register(t0);",
            "ByteAddressBuffer host_table : register(t1);",
            "ByteAddressBuffer slot_ids : register(t2);",
            "RWByteAddressBuffer host_inst : register(u0);",
            "RWByteAddressBuffer blas_last_epoch : register(u1);",
            "RWByteAddressBuffer mirror_inst : register(u2);",
        ] {
            assert!(PATCH_HLSL.contains(binding), "missing {binding}");
        }
    }

    #[test]
    fn slab_allocator_reuses_best_fit_and_reclaims_aligned_ranges() {
        let mut alloc = SlabAllocator::<usize>::new(SlabTier::TransientDynamicTlas);
        let (_, first, base) = alloc
            .alloc_with(0x1000, |size, _| Some((size as usize, 0x1000u64)))
            .unwrap();
        let (_, second, _) = alloc
            .alloc_with(0x2000, |size, _| Some((size as usize, 0x1000u64)))
            .unwrap();
        assert_eq!(second.offset, first.offset + 0x1000);
        assert_eq!(base, 0x1000);
        alloc.retire(first, 10, 20);
        assert_eq!(alloc.drain_retired(9, 20), 0);
        assert_eq!(alloc.drain_retired(10, 20), 1);
        let (_, third, _) = alloc
            .alloc_with(0x800, |size, _| Some((size as usize, 0x1000u64)))
            .unwrap();
        assert_eq!(third.offset, first.offset);
        alloc.free(second);
        let (total, free) = alloc.stats();
        assert!(total >= 0x2000);
        assert!(free > 0);
    }

    #[test]
    fn tiered_slabs_and_epoch_stats_are_available() {
        let alloc = TieredSlabAllocator::<usize>::default();
        let (total, free) = alloc.stats();
        assert_eq!((total, free), (0, 0));
        assert_eq!(BLAS_EPOCH_TOTAL_WORDS, BLAS_EPOCH_SLOTS + TLAS_CULL_SLOTS);
        assert_eq!(BLAS_EPOCH_BYTES, (BLAS_EPOCH_TOTAL_WORDS * 4) as u64);
        assert_eq!(BLAS_GC_GPU_UNREACHABLE_EPOCHS, 600);
    }

    #[test]
    fn static_bvh4_decoder_keeps_geometry_and_primitive_identity() {
        let mut dump = vec![0u8; 16 + 64];
        for (at, word) in [(0u32, 1u32), (4, 64), (8, 1), (12, 128)] {
            dump[at as usize..at as usize + 4].copy_from_slice(&word.to_le_bytes());
        }
        let node = &mut dump[16..80];
        for (i, word) in [
            1.0f32, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 2.0, 2.0, 2.0,
        ]
        .iter()
        .enumerate()
        {
            let at = i * 4;
            node[at..at + 4].copy_from_slice(&word.to_bits().to_le_bytes());
        }
        // Geometry 1, opaque, two triangles, primitive indices 3 and 4.
        for (at, word) in [
            (48usize, (1u32 << 8) | 1 | 0x80),
            (52, 3u32),
            (56, 4u32),
            (60, 0x0000_0101u32),
        ] {
            node[at..at + 4].copy_from_slice(&word.to_le_bytes());
        }
        let upgrade = decode_static_bvh4_nodes(0x1000, 7, &dump).unwrap();
        assert_eq!(upgrade.guest_key, 0x1000);
        assert_eq!(upgrade.generation, 7);
        assert_eq!(upgrade.geometries.len(), 2);
        assert_eq!(upgrade.geometries[1].vert_count, 15);
        assert!(upgrade.geometries[1].opaque);
        assert!(upgrade.vertices[9..15]
            .iter()
            .all(|v| v.iter().all(|c| c.is_finite())));
        assert!(decode_static_bvh4_nodes(0x1000, 7, &[]).is_none());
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
    fn ab_switches_only_open_on_the_exact_value_one() {
        for name in [
            "VICTORY_DXR_NO_HOST",
            "VICTORY_DXR_NO_CROSS_QUEUE",
            "VICTORY_DXR_NO_RTAS_SRV",
            "VICTORY_DXR_NO_EMPTY_TLAS",
            "VICTORY_DXR_NO_TIER_QUERY",
            "VICTORY_DXR_NO_CORE",
            "VICTORY_DXR_NO_SLAB",
            "VICTORY_DXR_NO_CLAIM",
        ] {
            assert!(ab_switch_value(name, Some(OsStr::new("1"))), "{name}");
            for off in [
                None,
                Some(OsStr::new("")),
                Some(OsStr::new("0")),
                Some(OsStr::new("true")),
                Some(OsStr::new("01")),
                Some(OsStr::new("2")),
            ] {
                assert!(!ab_switch_value(name, off), "{name}={off:?} must stay off");
            }
        }
        assert!(!ab_switch_value(
            "VICTORY_DXR_UNKNOWN_SWITCH",
            Some(OsStr::new("1"))
        ));
    }

    #[test]
    fn switches_are_off_in_the_test_process() {
        assert!(!requested(), "the test process must not opt in");
        assert!(!suppress_builder(), "dual-run is the default");
        assert!(!no_cross_queue(), "cross-queue path is on by default");
        assert!(!no_rtas_srv(), "RTAS descriptor paths are on by default");
        assert!(!no_host(), "host activation is on by default");
        assert!(!no_tier_query(), "tier query is on by default");
        assert!(!no_core(), "DXR core creation is on by default");
        assert!(!no_slab(), "slab allocation is on by default");
        // The old claim switch is inert: the default is "no claim", with or
        // without VICTORY_DXR_NO_CLAIM set.
        assert!(bind_submission_thread());
        assert!(!no_empty_tlas(), "empty TLAS build is on by default");
        assert!(!enabled(), "no device is queried when the switch is off");
        assert!(tlas_srv(0x1000).is_none());
        assert!(empty_tlas_srv().is_none());
        log_stats(60.0);
    }

    fn copy_ops(count: usize) -> Vec<HostOp> {
        (0..count)
            .map(|i| HostOp::Copy {
                dest: i as u64,
                source: 0,
                mode: 0,
            })
            .collect()
    }

    #[test]
    fn as_batch_parser_defaults_and_accepts_overrides() {
        assert_eq!(parse_as_batch(None), DEFAULT_AS_BATCH);
        assert_eq!(parse_as_batch(Some("25")), 25);
        assert_eq!(parse_as_batch(Some(" 32 ")), 32);
        assert_eq!(parse_as_batch(Some("0")), usize::MAX);
        assert_eq!(parse_as_batch(Some("-1")), DEFAULT_AS_BATCH);
        assert_eq!(parse_as_batch(Some("nope")), DEFAULT_AS_BATCH);
    }

    #[test]
    fn hundred_ops_replay_in_four_batches_with_no_loss_or_reordering() {
        let expected = copy_ops(100);
        let mut pending: VecDeque<HostOp> = expected.iter().cloned().collect();
        let mut replayed = Vec::new();
        let mut sizes = Vec::new();
        loop {
            let batch = clone_batch(&pending, 25);
            if batch.is_empty() {
                break;
            }
            sizes.push(batch.len());
            replayed.extend(batch.iter().cloned());
            consume_batch(&mut pending, batch.len());
        }
        assert_eq!(sizes, vec![25, 25, 25, 25]);
        assert_eq!(replayed, expected);
        assert!(pending.is_empty());
    }

    #[test]
    fn mixed_build_and_tlas_ops_keep_their_order_across_batches() {
        let expected: Vec<HostOp> = (0..100)
            .map(|i| match i % 4 {
                0 => HostOp::BuildBlas {
                    dest: i,
                    flags: 0,
                    geometries: Vec::new(),
                    postbuild: Vec::new(),
                },
                1 => HostOp::BuildTlas {
                    dest: i,
                    flags: 0,
                    instances: 1,
                    instance_descs: 0x1000,
                    postbuild: Vec::new(),
                },
                2 => HostOp::Copy {
                    dest: i,
                    source: 0,
                    mode: 0,
                },
                _ => HostOp::ExtractStatic {
                    dest: i,
                    size: 0x1000,
                },
            })
            .collect();
        let mut pending: VecDeque<HostOp> = expected.iter().cloned().collect();
        let mut replayed = Vec::new();
        let mut sizes = Vec::new();
        while let Some(batch) = {
            let batch = clone_batch(&pending, 16);
            (!batch.is_empty()).then_some(batch)
        } {
            sizes.push(batch.len());
            replayed.extend(batch.iter().cloned());
            consume_batch(&mut pending, batch.len());
        }
        assert_eq!(
            sizes,
            vec![16; 6].into_iter().chain([4]).collect::<Vec<_>>()
        );
        assert_eq!(replayed, expected);
        assert!(pending.is_empty());
    }

    #[test]
    fn a_failed_submission_retries_the_same_prefix() {
        let mut pending: VecDeque<HostOp> = copy_ops(3).into();
        let attempted = clone_batch(&pending, 16);
        // Close failed: consume_batch is deliberately not called.
        let retry = clone_batch(&pending, 16);
        assert_eq!(attempted, retry);
        assert_eq!(pending.len(), 3);
        consume_batch(&mut pending, attempted.len());
        assert!(pending.is_empty());
    }

    #[test]
    fn submission_gate_does_not_lock_to_a_thread_id() {
        // A first bind succeeds and leaves no thread identity behind.
        assert!(bind_submission_thread());
        assert!(GATE.ensure().is_ok());
        let worker = thread::spawn(|| {
            // A second bind from another thread used to be refused and could
            // pin the gate to a stale ThreadId, which hung the device.
            assert!(bind_submission_thread());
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
            // Draining records is a queue operation, not a device build.
            queue
                .drain()
                .expect("queue drain must not depend on a ThreadId")
        });
        let ops = worker.join().unwrap();
        assert_eq!(ops.len(), 1);
        assert_eq!(ops[0].0, 1);
        // The first thread stays valid after the worker's bind.
        assert!(GATE.ensure().is_ok());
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
                        resource: "a",
                        slice: None,
                        blas_slot: None,
                        last_seen_epoch: 0,
                        mirror_va: None,
                        mirror_slice: None,
                        topo_hash: 0,
                        source_hash: 0,
                        consecutive_refits: 0,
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
                    slice: None,
                    blas_slot: None,
                    last_seen_epoch: 0,
                    mirror_va: None,
                    mirror_slice: None,
                    topo_hash: 0,
                    source_hash: 0,
                    consecutive_refits: 0,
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
    fn complete_submission_recycles_buffers_on_any_thread() {
        // Buffer return is keyed by the GPU fence, not by a ThreadId.
        let worker = thread::spawn(|| {
            let mut pool = FencePool::new();
            pool.submit(5);
            pool.defer(DEFAULT_HEAP_VA_BASE + 0x9000, 4096, "scratch", 1);
            complete_submission(&mut pool, 6)
        });
        assert_eq!(worker.join().unwrap(), 1);
        let mut pool = FencePool::new();
        pool.submit(5);
        pool.defer(DEFAULT_HEAP_VA_BASE + 0x9000, 4096, "scratch", 1);
        assert!(bind_submission_thread());
        assert_eq!(complete_submission(&mut pool, 6), 1);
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

        let slots = collect_tlas_slots(&buf, |key| {
            (key == (guest0 & !0xFF)).then_some(7)
        });
        assert_eq!(slots, vec![7, u32::MAX]);
        let count = patch_tlas_instances_cpu(&mut buf, |key| {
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

    #[test]
    fn sanitize_blas_flags_drops_console_and_invalid_bits() {
        let allow_update =
            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_UPDATE.0 as u32;
        let allow_compaction =
            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_COMPACTION.0 as u32;
        let fast_build =
            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_BUILD.0 as u32;
        let fast_trace =
            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE.0 as u32;
        let minimize =
            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_MINIMIZE_MEMORY.0 as u32;

        let all = sanitize_blas_flags(u32::MAX);
        assert_eq!(all, allow_update | fast_build | fast_trace | minimize);
        assert_eq!(all & BLAS_BUILD_FLAG_VALID_MASK, all);
        assert_eq!(sanitize_blas_flags(allow_update | 0x8000_0000), allow_update);
        assert_eq!(
            sanitize_blas_flags(allow_compaction | 0x7F00_0000),
            allow_compaction
        );
        assert_eq!(sanitize_blas_flags(fast_trace | 0xFFFF_FF00), fast_trace);
    }

    #[test]
    fn sanitize_geometry_flags_keeps_only_pc_bits() {
        let opaque = D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE.0 as u32;
        let no_duplicate =
            D3D12_RAYTRACING_GEOMETRY_FLAG_NO_DUPLICATE_ANYHIT_INVOCATION.0 as u32;
        assert_eq!(sanitize_geometry_flags(0xFFFF_FFFF), 0x3);
        assert_eq!(sanitize_geometry_flags(opaque), 1);
        assert_eq!(sanitize_geometry_flags(no_duplicate), 2);
        assert_eq!(sanitize_geometry_flags(opaque | 0x8000_0000), opaque);
        assert_eq!(sanitize_geometry_flags(0), 0);
    }
}
