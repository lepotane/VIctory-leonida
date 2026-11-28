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
//! cross-lane operation is used by the lift.

use super::bitcode::V;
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
