//! Isolated inline `RayQuery` lift (DXIL 1.5 / SM 6.5 intrinsics).
//!
//! Wraps the low-level `dx.op.allocateRayQuery` / `rayQuery_TraceRayInline` /
//! `rayQuery_Proceed` / `rayQuery_State*` / `rayQuery_Commit*` emit calls in
//! `shader.rs` behind a small, typed layer. The layer is deliberately
//! *isolated*: it is not wired into `lower.rs`, so the default software BVH
//! traversal path keeps emitting exactly the bytes it did before. A caller
//! supplies the already-lowered DXIL values and blocks; the lift never
//! guesses at an IR loop and fails closed (no call at all) for a loop it does
//! not recognise.
//!
//! Wave 3B hookup (out of scope here): recognise a traversal loop in
//! `lower.rs`, build a [`LiftPlan`] for it, call [`emit_trace`] with the
//! resolved TLAS handle, then route the loop's live-out values through the
//! `RayQuery::committed_*` accessors. Any ambiguity must leave the loop on
//! the existing software path rather than emitting a partial query.
//!
//! Wave-size note: the intrinsics are per-lane and wave-width agnostic. The
//! reference assumptions of 64 lanes per wave do not apply to a 32-lane host
//! (`VICTORY_HOST_WAVE=32`); no lane-count constant is emitted here, and no
//! cross-lane operation (ballot, exec read, lane mask or `WaveSize`) is used by
//! the lift. The optional two-pass path keeps that property: the opaque
//! pre-shrink and the committed-metadata merge are per-lane selects and phis.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use super::bitcode::{Cast, Term, Ty, V, pred};
use super::shader::{Shader, rq_op};

/// Neutral `D3D12_RAY_FLAGS` values for the constant passed to `AllocateRayQuery`.
#[allow(dead_code)]
pub(crate) mod ray_flag {
    pub const NONE: u32 = 0x00;
    pub const FORCE_OPAQUE: u32 = 0x01;
    pub const FORCE_NON_OPAQUE: u32 = 0x02;
    pub const ACCEPT_FIRST_HIT_AND_END_SEARCH: u32 = 0x04;
    pub const SKIP_CLOSEST_HIT_SHADER: u32 = 0x08;
    pub const CULL_BACK_FACING_TRIANGLES: u32 = 0x10;
    pub const CULL_FRONT_FACING_TRIANGLES: u32 = 0x20;
    pub const CULL_OPAQUE: u32 = 0x40;
    pub const CULL_NON_OPAQUE: u32 = 0x80;
    pub const SKIP_TRIANGLES: u32 = 0x100;
    pub const SKIP_PROCEDURAL_PRIMITIVES: u32 = 0x200;
}

/// Constant ray flags of one lifted query.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RayFlags(pub u32);

#[allow(dead_code)]
impl RayFlags {
    pub const NONE: Self = Self(ray_flag::NONE);
    /// Cull non-opaque triangles in the first pass of a two-pass any-hit query.
    pub const OPAQUE_PASS: Self =
        Self(ray_flag::CULL_NON_OPAQUE | ray_flag::SKIP_PROCEDURAL_PRIMITIVES);
    /// Cull opaque triangles in the non-opaque (any-hit) pass.
    pub const NON_OPAQUE_PASS: Self =
        Self(ray_flag::CULL_OPAQUE | ray_flag::SKIP_PROCEDURAL_PRIMITIVES);
}

/// Already-lowered inputs of one `TraceRayInline` call.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RayDesc {
    pub origin: [V; 3],
    pub t_min: V,
    pub direction: [V; 3],
    pub t_max: V,
    pub instance_mask: V,
}

/// What the future IR recogniser will hand the lift for one traversal loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LiftPlan {
    pub flags: RayFlags,
    /// Whether the loop contains an any-hit body that must accept a candidate
    /// with `CommitNonOpaqueTriangleHit` instead of traversing past it.
    pub any_hit: bool,
}

/// An allocated `RayQuery` object handle. The handle is an opaque DXIL value;
/// the caller owns the blocks that use it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RayQuery {
    handle: V,
}

#[allow(dead_code)]
impl RayQuery {
    /// `AllocateRayQuery(const_ray_flags)`.
    pub(crate) fn allocate(s: &mut Shader, block: usize, flags: RayFlags) -> Self {
        Self {
            handle: s.allocate_ray_query(block, flags.0),
        }
    }

    pub(crate) fn handle(self) -> V {
        self.handle
    }

    /// `TraceRayInline` from `desc`. `ray_flags` must match the flags passed to
    /// [`RayQuery::allocate`]; the lift offers no way to mix them.
    pub(crate) fn trace_inline(
        self,
        s: &mut Shader,
        block: usize,
        tlas: V,
        desc: &RayDesc,
        ray_flags: V,
    ) {
        s.ray_query_trace_inline(
            block,
            self.handle,
            tlas,
            ray_flags,
            desc.instance_mask,
            desc.origin,
            desc.t_min,
            desc.direction,
            desc.t_max,
        );
    }

    /// `Proceed()`: true while another candidate is available.
    pub(crate) fn proceed(self, s: &mut Shader, block: usize) -> V {
        s.ray_query_proceed(block, self.handle)
    }

    /// End traversal early (used when an any-hit body accepts the first hit).
    pub(crate) fn abort(self, s: &mut Shader, block: usize) {
        s.ray_query_abort(block, self.handle);
    }

    /// `RayQuery::CommittedStatus()` (0: not committed, 1: triangle hit,
    /// 2: procedural primitive hit).
    pub(crate) fn committed_status(self, s: &mut Shader, block: usize) -> V {
        s.ray_query_state_i32(block, rq_op::COMMITTED_STATUS, self.handle)
    }

    /// `RayQuery::CandidateType()` (0: triangle, 1: procedural primitive,
    /// 2: none). Read inside `while (Proceed())`.
    pub(crate) fn candidate_type(self, s: &mut Shader, block: usize) -> V {
        s.ray_query_state_i32(block, rq_op::CANDIDATE_TYPE, self.handle)
    }

    /// Accept the current non-opaque triangle candidate.
    pub(crate) fn commit_non_opaque_triangle_hit(self, s: &mut Shader, block: usize) {
        s.ray_query_commit_non_opaque_triangle_hit(block, self.handle);
    }

    pub(crate) fn committed_ray_t(self, s: &mut Shader, block: usize) -> V {
        s.ray_query_state_f32(block, rq_op::COMMITTED_RAY_T, self.handle)
    }

    pub(crate) fn committed_bary(self, s: &mut Shader, block: usize, comp: u8) -> V {
        s.ray_query_state_vec_f32(
            block,
            rq_op::COMMITTED_TRIANGLE_BARYCENTRICS,
            self.handle,
            comp,
        )
    }

    pub(crate) fn committed_instance_id(self, s: &mut Shader, block: usize) -> V {
        s.ray_query_state_i32(block, rq_op::COMMITTED_INSTANCE_ID, self.handle)
    }

    pub(crate) fn committed_instance_index(self, s: &mut Shader, block: usize) -> V {
        s.ray_query_state_i32(block, rq_op::COMMITTED_INSTANCE_INDEX, self.handle)
    }

    pub(crate) fn committed_geometry_index(self, s: &mut Shader, block: usize) -> V {
        s.ray_query_state_i32(block, rq_op::COMMITTED_GEOMETRY_INDEX, self.handle)
    }

    pub(crate) fn committed_primitive_index(self, s: &mut Shader, block: usize) -> V {
        s.ray_query_state_i32(block, rq_op::COMMITTED_PRIMITIVE_INDEX, self.handle)
    }

    pub(crate) fn committed_instance_contribution(self, s: &mut Shader, block: usize) -> V {
        s.ray_query_state_i32(
            block,
            rq_op::COMMITTED_INSTANCE_CONTRIBUTION,
            self.handle,
        )
    }
}

/// Emit the query prologue for a recognised plan: `Allocate` then
/// `TraceRayInline`. Block/control flow is left to the caller so that the
/// `Proceed()` loop and any any-hit body can be shaped by the recogniser.
///
/// `tlas` must be an acceleration-structure handle (a bound root SRV or a
/// `ResourceDescriptorHeap` entry); an ordinary raw-buffer handle is not
/// accepted by the DXIL validator.
#[allow(dead_code)]
pub(crate) fn emit_trace(
    s: &mut Shader,
    block: usize,
    plan: &LiftPlan,
    tlas: V,
    desc: &RayDesc,
) -> RayQuery {
    let query = RayQuery::allocate(s, block, plan.flags);
    let ray_flags = s.m.i32(plan.flags.0);
    query.trace_inline(s, block, tlas, desc, ray_flags);
    query
}

// ---------------------------------------------------------------------------
// Opt-in mode and fail-safe counters
// ---------------------------------------------------------------------------

/// The optional inline-query mode. Both switches are read once, so the
/// default run does no environment work beyond the existing translator's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DxrMode {
    /// `VICTORY_DXR=1` (the only spelling that enables the mode).
    pub enabled: bool,
    /// `VICTORY_DXR_NO_DUP_OPAQUE!=1`: A/B control. When it is `1` the
    /// opaque pre-shrink pass is skipped and a single query is emitted.
    pub two_pass: bool,
}

/// `VICTORY_DXR` and the A/B switch, cached for the process lifetime.
pub(crate) fn dxr_mode() -> DxrMode {
    static MODE: OnceLock<DxrMode> = OnceLock::new();
    *MODE.get_or_init(|| DxrMode {
        enabled: std::env::var_os("VICTORY_DXR").is_some_and(|v| v == "1"),
        two_pass: std::env::var_os("VICTORY_DXR_NO_DUP_OPAQUE").is_none_or(|v| v != "1"),
    })
}

/// Trace programs seen, lifted, emitted with the two-pass pre-shrink, and
/// left on the software path by the fail-safe, in that order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DxrCounts {
    pub trace: u64,
    pub lifted: u64,
    pub two_pass: u64,
    pub fallback: u64,
}

static TRACE_SEEN: AtomicU64 = AtomicU64::new(0);
static LIFTED: AtomicU64 = AtomicU64::new(0);
static TWO_PASS: AtomicU64 = AtomicU64::new(0);
static FALLBACK: AtomicU64 = AtomicU64::new(0);

/// Additive counters for one translation run and its log keys.
pub(crate) fn dxr_counts() -> DxrCounts {
    DxrCounts {
        trace: TRACE_SEEN.load(Ordering::Relaxed),
        lifted: LIFTED.load(Ordering::Relaxed),
        two_pass: TWO_PASS.load(Ordering::Relaxed),
        fallback: FALLBACK.load(Ordering::Relaxed),
    }
}

pub(crate) fn note_trace() {
    TRACE_SEEN.fetch_add(1, Ordering::Relaxed);
}

#[allow(dead_code)] // exercised by the lift tests; Wave 4 calls it from the recogniser
pub(crate) fn note_lift(two_pass: bool) {
    LIFTED.fetch_add(1, Ordering::Relaxed);
    if two_pass {
        TWO_PASS.fetch_add(1, Ordering::Relaxed);
    }
    eprintln!(
        "DXR-LIFT {}: passes={}",
        if two_pass { "two-pass" } else { "single-pass" },
        if two_pass { 2 } else { 1 }
    );
}

pub(crate) fn note_fallback(reason: &'static str) {
    FALLBACK.fetch_add(1, Ordering::Relaxed);
    eprintln!("DXR-FALLBACK {reason}: software traversal kept");
}

// ---------------------------------------------------------------------------
// Two-pass tMax pre-shrink
// ---------------------------------------------------------------------------

/// The description of one closest-hit `AnyHit` loop, as a caller that has
/// already proved its shape hands it to the lift. The flag value must be
/// constant for a two-pass pre-shrink: a dynamic flag cannot be split into an
/// opaque-only and a non-opaque-only query.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AnyHitPlan {
    pub flags: u32,
    pub flags_constant: bool,
    pub accept_first_hit: bool,
    pub loop_carried_state: bool,
    pub procedural_primitives: bool,
}

/// A closest-hit `AnyHit` loop with constant flags that neither force nor
/// cull one opacity class, and no loop-carried state, can run the opaque pass
/// first: its closest hit tightens `tMax` without changing the candidate set.
#[allow(dead_code)] // the recogniser hands plans to this predicate in Wave 4
pub(crate) fn is_two_pass_eligible(plan: &AnyHitPlan) -> bool {
    plan.flags_constant
        && !plan.accept_first_hit
        && !plan.loop_carried_state
        && (!plan.procedural_primitives
            || (plan.flags & ray_flag::SKIP_PROCEDURAL_PRIMITIVES) != 0)
        && (plan.flags
            & (ray_flag::FORCE_OPAQUE
                | ray_flag::FORCE_NON_OPAQUE
                | ray_flag::CULL_OPAQUE
                | ray_flag::CULL_NON_OPAQUE
                | ray_flag::ACCEPT_FIRST_HIT_AND_END_SEARCH))
            == 0
}

/// Whether this loop takes the opaque pre-shrink in the current mode. The
/// A/B switch keeps the rest of the plan identical, so the two forms can be
/// compared without changing eligibility.
#[allow(dead_code)] // the A/B switch is read here when a plan is recognised
pub(crate) fn two_pass_enabled(plan: &AnyHitPlan) -> bool {
    dxr_mode().two_pass && is_two_pass_eligible(plan)
}

/// The handles and per-lane facts a second pass needs. `opaque_hit` and
/// `opaque_t` are read once in the block that follows the first pass's
/// `Proceed()` drain; the merge reuses `opaque_t` rather than reading the same
/// committed field twice.
#[allow(dead_code)] // built by the isolated emitter and validated by the lift tests
pub(crate) struct TwoPassPrologue {
    pub block: usize,
    pub opaque: RayQuery,
    pub query: RayQuery,
    pub opaque_hit: V,
    pub opaque_t: V,
}

#[allow(dead_code)]
fn pass_flags(base: u32, cull: u32, other: u32) -> RayFlags {
    RayFlags((base | cull) & !other)
}

/// Emit pass 1 (`CULL_NON_OPAQUE`, never `FORCE_OPAQUE`), drain it, clamp
/// `tMax` to its committed distance, then trace pass 2 (`CULL_OPAQUE`) with
/// the clamped extent. The returned block is where the caller builds the
/// second pass's `Proceed()` loop; the caller owns that loop's any-hit body.
#[allow(dead_code)] // called by the two-pass validation test and by future recognition
pub(crate) fn emit_two_pass_prologue(
    s: &mut Shader,
    block: usize,
    plan: &LiftPlan,
    tlas: V,
    desc: &RayDesc,
) -> TwoPassPrologue {
    let base = plan.flags.0 | ray_flag::SKIP_PROCEDURAL_PRIMITIVES;
    let p1_flags = pass_flags(base, ray_flag::CULL_NON_OPAQUE, ray_flag::CULL_OPAQUE);
    let p2_flags = pass_flags(base, ray_flag::CULL_OPAQUE, ray_flag::CULL_NON_OPAQUE);
    let opaque = RayQuery::allocate(s, block, p1_flags);
    let query = RayQuery::allocate(s, block, p2_flags);

    let mask = desc.instance_mask;
    let origin = desc.origin;
    let direction = desc.direction;
    let zero = s.m.i32(0);
    opaque.trace_inline(s, block, tlas, desc, zero);

    let p1_proceed = s.m.new_block();
    let p2_start = s.m.new_block();
    s.m.terminate(block, Term::Br(p1_proceed));

    let more = opaque.proceed(s, p1_proceed);
    s.m.terminate(p1_proceed, Term::CondBr(more, p1_proceed, p2_start));

    let status = opaque.committed_status(s, p2_start);
    let one = s.m.i32(1);
    let opaque_hit = s.m.cmp(p2_start, pred::EQ, status, one);
    let opaque_t = opaque.committed_ray_t(s, p2_start);
    let clamped = s.m.select(p2_start, opaque_hit, opaque_t, desc.t_max);

    let clamped_desc = RayDesc {
        origin,
        t_min: desc.t_min,
        direction,
        t_max: clamped,
        instance_mask: mask,
    };
    query.trace_inline(s, p2_start, tlas, &clamped_desc, zero);

    TwoPassPrologue {
        block: p2_start,
        opaque,
        query,
        opaque_hit,
        opaque_t,
    }
}

/// Committed fields a merged two-pass result can expose.
#[allow(dead_code)] // the full field set is the lift's output contract
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CommittedField {
    Status,
    RayT,
    Bary(u8),
    InstanceId,
    InstanceIndex,
    GeometryIndex,
    PrimitiveIndex,
    InstanceContribution,
}

#[allow(dead_code)]
fn read_committed(s: &mut Shader, block: usize, q: RayQuery, field: CommittedField, i32t: Ty) -> V {
    let v = match field {
        CommittedField::Status => q.committed_status(s, block),
        CommittedField::RayT => q.committed_ray_t(s, block),
        CommittedField::Bary(c) => q.committed_bary(s, block, c),
        CommittedField::InstanceId => q.committed_instance_id(s, block),
        CommittedField::InstanceIndex => q.committed_instance_index(s, block),
        CommittedField::GeometryIndex => q.committed_geometry_index(s, block),
        CommittedField::PrimitiveIndex => q.committed_primitive_index(s, block),
        CommittedField::InstanceContribution => q.committed_instance_contribution(s, block),
    };
    match field {
        CommittedField::Status => v,
        _ => s.m.cast(block, Cast::Bitcast, v, i32t),
    }
}

/// Merge the two queries' committed records after the caller's second-pass
/// loop: pass 2 wins when it committed a non-opaque triangle, pass 1 supplies
/// the opaque hit otherwise, and the original `tMax`/zero is used on a miss.
/// Returns the block holding the phis and one value per requested field,
/// in order. The caller terminates the returned block.
#[allow(dead_code)] // called by the two-pass validation test and by future recognition
pub(crate) fn merge_two_pass(
    s: &mut Shader,
    block: usize,
    desc: &RayDesc,
    tp: &TwoPassPrologue,
    fields: &[CommittedField],
) -> (usize, Vec<V>) {
    let i32t = s.t.i32;
    let one = s.m.i32(1);
    let zero = s.m.i32(0);
    let q2_status = tp.query.committed_status(s, block);
    let q2_hit = s.m.cmp(block, pred::EQ, q2_status, one);

    let from_second = s.m.new_block();
    let check_first = s.m.new_block();
    let from_first = s.m.new_block();
    let miss = s.m.new_block();
    let done = s.m.new_block();
    s.m.terminate(block, Term::CondBr(q2_hit, from_second, check_first));
    s.m.terminate(check_first, Term::CondBr(tp.opaque_hit, from_first, miss));

    let values: Vec<V> = fields
        .iter()
        .copied()
        .map(|field| {
            let second = read_committed(s, from_second, tp.query, field, i32t);
            let first = if field == CommittedField::RayT {
                s.m.cast(from_first, Cast::Bitcast, tp.opaque_t, i32t)
            } else {
                read_committed(s, from_first, tp.opaque, field, i32t)
            };
            let miss_value = match field {
                CommittedField::RayT => s.m.cast(miss, Cast::Bitcast, desc.t_max, i32t),
                _ => zero,
            };
            let phi = s.m.phi(done, i32t);
            s.m.set_phi(phi, vec![(second, from_second), (first, from_first), (miss_value, miss)]);
            phi
        })
        .collect();

    s.m.terminate(from_second, Term::Br(done));
    s.m.terminate(from_first, Term::Br(done));
    s.m.terminate(miss, Term::Br(done));
    (done, values)
}
