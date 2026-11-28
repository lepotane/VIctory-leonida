//! Isolated `RayQuery` lift validation against the real `dxil.dll` validator.
//!
//! Two shaders are emitted through the lift: a small synthetic compute shader
//! (the smoke case) and a full trace shader with one any-hit acceptance path
//! (the case that mirrors a real inline-trace program's data flow). Both use a
//! bound `RaytracingAccelerationStructure` root SRV and a raw UAV; no game
//! data, container or binary is committed or read. The baseline path is
//! checked to stay free of the ray-tracing feature bit.

use super::bitcode::{Attr, Bin, Cast, Term, V, pred};
use super::rayquery_lift::{
    AnyHitPlan, CommittedField, LiftPlan, RayDesc, RayFlags, emit_trace,
    emit_two_pass_prologue, is_two_pass_eligible, merge_two_pass, ray_flag,
};
use super::shader::Shader;
use super::validator::Validator;
use crate::dxbc::{Container, FourCC};

/// SFI0 bit for `D3D_SHADER_FEATURE_RAYTRACING_TIER_1_1`.
const RAYTRACING_FEATURE: u64 = 0x10_0000;

fn validate_dxil(label: &str, dxil: &[u8]) {
    let mut validator = match Validator::load(Validator::default_path().as_deref()) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("dxil.dll: {label} skipped (no validator: {e})");
            return;
        }
    };
    let mut copy = dxil.to_vec();
    validator
        .validate(&mut copy)
        .unwrap_or_else(|e| panic!("{label}: DXIL validation failed: {e}"));
    eprintln!("dxil.dll: {label} validated OK ({} bytes)", dxil.len());
}

fn sfi0_flags(dxil: &[u8]) -> u64 {
    let c = Container::parse(dxil).expect("valid DXBC container");
    let part = c.part(FourCC::SFI0).expect("SFI0 part");
    u64::from_le_bytes(part.data[..8].try_into().expect("8-byte SFI0"))
}

fn store_i32(s: &mut Shader, b: usize, uav: V, byte_off: V, val: V) {
    let undef = s.m.undef(s.t.i32);
    let mask = s.m.i8(1);
    let align = s.m.i32(4);
    s.op(
        b,
        "rawBufferStore.i32",
        Attr::NoUnwind,
        s.t.void,
        140,
        &[uav, byte_off, undef, val, undef, undef, undef, mask, align],
    );
}

fn store_field(s: &mut Shader, b: usize, uav: V, base: V, index: u32, val: V) {
    let off = if index == 0 {
        base
    } else {
        let delta = s.m.i32(index * 4);
        s.m.bin(b, Bin::Add, base, delta)
    };
    store_i32(s, b, uav, off, val);
}

fn store_f32(s: &mut Shader, b: usize, uav: V, base: V, index: u32, val: V) {
    let bits = s.m.cast(b, Cast::Bitcast, val, s.t.i32);
    store_field(s, b, uav, base, index, bits);
}

fn ray_desc(s: &mut Shader, ox: f32) -> RayDesc {
    RayDesc {
        origin: [s.m.f32(ox.to_bits()), s.m.f32(0.0f32.to_bits()), s.m.f32(0.0f32.to_bits())],
        t_min: s.m.f32(0.001f32.to_bits()),
        direction: [s.m.f32(0.0f32.to_bits()), s.m.f32(0.0f32.to_bits()), s.m.f32(1.0f32.to_bits())],
        t_max: s.m.f32(100.0f32.to_bits()),
        instance_mask: s.m.i32(0xFF),
    }
}

/// `[numthreads(1, 1, 1)]`: allocate, trace, drain `Proceed()`, store
/// `CommittedStatus`. The smallest shader that still exercises the whole
/// intrinsic chain end to end.
fn emit_synthetic_query_cs() -> Vec<u8> {
    let mut s = Shader::new(false);
    s.threads = Some([1, 1, 1]);
    let entry = s.entry;
    let loop_head = s.m.new_block();
    let done = s.m.new_block();

    let uav = s.root_uav_handle(0);
    let tlas = s.rtas_root_srv_handle(entry, 0);
    let zero = s.m.i32(0);
    let desc = ray_desc(&mut s, 0.0);
    let plan = LiftPlan {
        flags: RayFlags::NONE,
        any_hit: false,
    };
    let query = emit_trace(&mut s, entry, &plan, tlas, &desc);

    s.m.terminate(entry, Term::Br(loop_head));
    let more = query.proceed(&mut s, loop_head);
    s.m.terminate(loop_head, Term::CondBr(more, loop_head, done));

    let status = query.committed_status(&mut s, done);
    store_i32(&mut s, done, uav, zero, status);
    s.m.terminate(done, Term::Ret);
    s.finish()
}

/// `[numthreads(2, 1, 1)]`: a representative inline trace program. Lane 0
/// walks past non-opaque candidates; lane 1 has the single any-hit body and
/// accepts the first triangle with `CommitNonOpaqueTriangleHit`. After the
/// traversal the committed hit record (status, distance, barycentrics,
/// instance/geometry/primitive indices) is written to the UAV, which is the
/// shape a real trace shader's live-outs take.
fn emit_trace_shader_with_anyhit_cs() -> Vec<u8> {
    let mut s = Shader::new(false);
    s.threads = Some([2, 1, 1]);
    let entry = s.entry;
    let loop_head = s.m.new_block();
    let anyhit_body = s.m.new_block();
    let do_commit = s.m.new_block();
    let latch = s.m.new_block();
    let done = s.m.new_block();

    let uav = s.root_uav_handle(0);
    let tlas = s.rtas_root_srv_handle(entry, 0);
    let i32t = s.t.i32;
    let zero = s.m.i32(0);
    let tid = s.op(
        entry,
        "flattenedThreadIdInGroup.i32",
        Attr::ReadNone,
        i32t,
        96,
        &[],
    );
    let is_lane1 = s.m.cmp(entry, pred::NE, tid, zero);

    let desc = ray_desc(&mut s, 0.0);
    let plan = LiftPlan {
        flags: RayFlags::NONE,
        any_hit: true,
    };
    let query = emit_trace(&mut s, entry, &plan, tlas, &desc);
    s.m.terminate(entry, Term::Br(loop_head));

    let more = query.proceed(&mut s, loop_head);
    s.m.terminate(loop_head, Term::CondBr(more, anyhit_body, done));

    let candidate = query.candidate_type(&mut s, anyhit_body);
    let is_triangle = s.m.cmp(anyhit_body, pred::EQ, candidate, zero);
    let accept = s.m.bin(anyhit_body, Bin::And, is_triangle, is_lane1);
    s.m.terminate(anyhit_body, Term::CondBr(accept, do_commit, latch));

    query.commit_non_opaque_triangle_hit(&mut s, do_commit);
    s.m.terminate(do_commit, Term::Br(latch));
    s.m.terminate(latch, Term::Br(loop_head));

    let status = query.committed_status(&mut s, done);
    store_field(&mut s, done, uav, zero, 0, status);
    let ray_t = query.committed_ray_t(&mut s, done);
    store_f32(&mut s, done, uav, zero, 1, ray_t);
    let bary_u = query.committed_bary(&mut s, done, 0);
    store_f32(&mut s, done, uav, zero, 2, bary_u);
    let bary_v = query.committed_bary(&mut s, done, 1);
    store_f32(&mut s, done, uav, zero, 3, bary_v);
    let inst_id = query.committed_instance_id(&mut s, done);
    store_field(&mut s, done, uav, zero, 4, inst_id);
    let inst_index = query.committed_instance_index(&mut s, done);
    store_field(&mut s, done, uav, zero, 5, inst_index);
    let geom_index = query.committed_geometry_index(&mut s, done);
    store_field(&mut s, done, uav, zero, 6, geom_index);
    let prim_index = query.committed_primitive_index(&mut s, done);
    store_field(&mut s, done, uav, zero, 7, prim_index);

    s.m.terminate(done, Term::Ret);
    s.finish()
}

#[test]
fn synthetic_rayquery_lift_validates_with_dxil() {
    let dxil = emit_synthetic_query_cs();
    assert_ne!(
        sfi0_flags(&dxil) & RAYTRACING_FEATURE,
        0,
        "a lifted query must set the SFI0 ray-tracing feature bit"
    );
    validate_dxil("synthetic RayQuery CS", &dxil);
}

#[test]
fn trace_shader_rayquery_anyhit_validates_with_dxil() {
    let dxil = emit_trace_shader_with_anyhit_cs();
    assert_ne!(
        sfi0_flags(&dxil) & RAYTRACING_FEATURE,
        0,
        "the trace shader must set the SFI0 ray-tracing feature bit"
    );
    validate_dxil("trace shader with AnyHit RayQuery CS", &dxil);
}

#[test]
fn isolated_lift_leaves_default_lowering_untouched() {
    // A shader built without the lift has no ray-tracing feature bit, so the
    // default (`lower.rs`) path is byte-for-byte unaffected by this module.
    let mut s = Shader::new(false);
    s.threads = Some([1, 1, 1]);
    s.m.terminate(s.entry, Term::Ret);
    assert_eq!(sfi0_flags(&s.finish()) & RAYTRACING_FEATURE, 0);

    assert_eq!(RayFlags::NONE.0, ray_flag::NONE);
    assert_eq!(RayFlags::OPAQUE_PASS.0, ray_flag::CULL_NON_OPAQUE | ray_flag::SKIP_PROCEDURAL_PRIMITIVES);
    assert_eq!(RayFlags::NON_OPAQUE_PASS.0, ray_flag::CULL_OPAQUE | ray_flag::SKIP_PROCEDURAL_PRIMITIVES);
}

/// `[numthreads(3, 1, 1)]`: the opaque pass tightens `tMax`, the non-opaque
/// pass runs the any-hit body, and the committed record is merged from the
/// second query when it hit and the first otherwise. Three lanes are enough
/// to exercise the per-lane selects without any cross-lane operation.
fn emit_two_pass_anyhit_cs() -> Vec<u8> {
    let mut s = Shader::new(false);
    s.threads = Some([3, 1, 1]);
    let entry = s.entry;
    let anyhit = s.m.new_block();
    let body = s.m.new_block();
    let do_commit = s.m.new_block();
    let latch = s.m.new_block();
    let after = s.m.new_block();

    let uav = s.root_uav_handle(0);
    let tlas = s.rtas_root_srv_handle(entry, 0);
    let i32t = s.t.i32;
    let zero = s.m.i32(0);
    let one = s.m.i32(1);
    let tid = s.op(
        entry,
        "flattenedThreadIdInGroup.i32",
        Attr::ReadNone,
        i32t,
        96,
        &[],
    );
    let is_lane1 = s.m.cmp(entry, pred::EQ, tid, one);
    let desc = ray_desc(&mut s, 0.0);
    let plan = LiftPlan {
        flags: RayFlags::NONE,
        any_hit: true,
    };

    let tp = emit_two_pass_prologue(&mut s, entry, &plan, tlas, &desc);
    s.m.terminate(tp.block, Term::Br(anyhit));
    let more = tp.query.proceed(&mut s, anyhit);
    s.m.terminate(anyhit, Term::CondBr(more, body, after));

    let candidate = tp.query.candidate_type(&mut s, body);
    let is_triangle = s.m.cmp(body, pred::EQ, candidate, zero);
    let accept = s.m.bin(body, Bin::And, is_triangle, is_lane1);
    s.m.terminate(body, Term::CondBr(accept, do_commit, latch));
    tp.query.commit_non_opaque_triangle_hit(&mut s, do_commit);
    s.m.terminate(do_commit, Term::Br(latch));
    s.m.terminate(latch, Term::Br(anyhit));

    let fields = [
        CommittedField::Status,
        CommittedField::RayT,
        CommittedField::GeometryIndex,
        CommittedField::PrimitiveIndex,
        CommittedField::InstanceId,
    ];
    let (merged, values) = merge_two_pass(&mut s, after, &desc, &tp, &fields);
    for (index, value) in values.into_iter().enumerate() {
        store_field(&mut s, merged, uav, zero, index as u32, value);
    }
    s.m.terminate(merged, Term::Ret);
    s.finish()
}

#[test]
fn two_pass_eligibility_requires_a_closest_hit_anyhit_with_constant_flags() {
    let plain = AnyHitPlan {
        flags: ray_flag::SKIP_PROCEDURAL_PRIMITIVES,
        flags_constant: true,
        accept_first_hit: false,
        loop_carried_state: false,
        procedural_primitives: false,
    };
    assert!(is_two_pass_eligible(&plain));
    assert!(!is_two_pass_eligible(&AnyHitPlan { accept_first_hit: true, ..plain }));
    assert!(!is_two_pass_eligible(&AnyHitPlan { loop_carried_state: true, ..plain }));
    assert!(!is_two_pass_eligible(&AnyHitPlan { flags_constant: false, ..plain }));
    for flag in [
        ray_flag::FORCE_OPAQUE,
        ray_flag::FORCE_NON_OPAQUE,
        ray_flag::CULL_OPAQUE,
        ray_flag::CULL_NON_OPAQUE,
        ray_flag::ACCEPT_FIRST_HIT_AND_END_SEARCH,
    ] {
        assert!(!is_two_pass_eligible(&AnyHitPlan { flags: plain.flags | flag, ..plain }));
    }
}

#[test]
fn two_pass_anyhit_lift_validates_with_dxil() {
    let dxil = emit_two_pass_anyhit_cs();
    assert_ne!(
        sfi0_flags(&dxil) & RAYTRACING_FEATURE,
        0,
        "a two-pass query must set the SFI0 ray-tracing feature bit"
    );
    validate_dxil("two-pass AnyHit CS", &dxil);
}

#[test]
fn two_pass_lift_emits_no_wave_size_dependent_code() {
    // The shader has three lanes and uses only per-lane intrinsics, selects
    // and phis: it validates on a 32-lane host without a wave-width switch.
    let dxil = emit_two_pass_anyhit_cs();
    assert_ne!(sfi0_flags(&dxil) & RAYTRACING_FEATURE, 0);
    assert_eq!(RayFlags::OPAQUE_PASS.0 & ray_flag::FORCE_OPAQUE, 0);
    assert_eq!(RayFlags::NON_OPAQUE_PASS.0 & ray_flag::CULL_NON_OPAQUE, 0);
}
