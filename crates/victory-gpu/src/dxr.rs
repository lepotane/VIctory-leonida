//! Optional native DXR 1.1 core skeleton (neutral D3D12 terms).
//!
//! Opt-in with `VICTORY_DXR=1` only; the default is OFF. While the switch is
//! off there is no device query, no COM call and no allocation: [`DxrCore::new`]
//! returns `None` before it touches the device. This module does not intercept
//! or rewrite any command-stream calls; it is a standalone building block for
//! a later stage to hook into submission.
//!
//! Memory: the host reserves 2 GiB of *CPU* address space in [4 GiB, 2^37) at
//! startup for shaders that read memory by address (`upload::reserve_space`).
//! Every buffer here is instead a D3D12 committed resource in the DEFAULT
//! heap; its GPU virtual address is assigned by the driver, so it cannot
//! collide with that CPU reservation. Nothing in this module calls
//! `VirtualAlloc`/`reserve`, and no title memory is read.
//!
//! Lifetime: an [`AccelerationStructure`] owns both its result buffer and its
//! scratch buffer. The caller must keep it (and the geometry/instance upload
//! buffers behind the build) alive until the submission's fence has completed;
//! freeing it earlier is a use-after-free on the GPU. Wave 3B will wire this
//! into the submission's owned-resource list.

use std::ffi::OsStr;
use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::Interface;

/// Required acceleration-structure and scratch alignment.
const AS_ALIGN: u64 = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BYTE_ALIGNMENT as u64;

/// Read `VICTORY_DXR` from a supplied environment value. Only the exact
/// string `"1"` turns the switch on; anything else (including a bare presence
/// such as `"true"` or `"0"`) leaves it off.
fn enabled_by(value: Option<&OsStr>) -> bool {
    value.is_some_and(|v| v == "1")
}

/// Whether `VICTORY_DXR=1` was requested. Cached for the process lifetime.
pub fn requested() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| enabled_by(std::env::var_os("VICTORY_DXR").as_deref()))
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

/// A device-local buffer used as an acceleration-structure destination or as
/// scratch storage. Created from the DEFAULT heap, never from a host-side
/// address reservation.
struct AsBuffer {
    resource: ID3D12Resource,
    bytes: u64,
}

impl AsBuffer {
    fn new(device: &ID3D12Device, bytes: u64, scratch: bool) -> Result<Self, String> {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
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
        Ok(Self {
            resource: resource.ok_or_else(|| "no acceleration-structure resource".to_owned())?,
            bytes,
        })
    }

    fn va(&self) -> u64 {
        // SAFETY: the resource is alive for as long as `self`.
        unsafe { self.resource.GetGPUVirtualAddress() }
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
        self.result.va()
    }

    pub fn size_in_bytes(&self) -> u64 {
        self.result.bytes
    }
}

/// The opt-in DXR core: a checked device/interface pair and the minimal
/// build bridge. Instances of this type exist only when `VICTORY_DXR=1` and
/// the device reports Tier 1.1.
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

    /// Inputs for one bottom-level build over `geoms`. The caller keeps the
    /// slice (and the vertex buffers it points at) alive until the fence.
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
    /// Wave 3B will patch guest instance BLAS addresses before this call.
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

    /// Minimal build bridge: query prebuild sizes, allocate the result and
    /// scratch buffers, then record `BuildRaytracingAccelerationStructure`
    /// onto `list`. Works for either BLAS or TLAS inputs.
    pub fn build(
        &self,
        list: &ID3D12GraphicsCommandList4,
        inputs: &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS,
    ) -> Result<AccelerationStructure, String> {
        let mut info = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
        // SAFETY: the API fills `info`; both pointers are live for the call.
        unsafe {
            self.dev5
                .GetRaytracingAccelerationStructurePrebuildInfo(inputs, &mut info)
        };
        let result_bytes = align_as(info.ResultDataMaxSizeInBytes);
        let scratch_bytes = align_as(info.ScratchDataSizeInBytes);
        if result_bytes == 0 {
            return Err("empty acceleration-structure prebuild size".to_owned());
        }
        let result = AsBuffer::new(&self.device, result_bytes, false)?;
        let scratch = AsBuffer::new(&self.device, scratch_bytes, true)?;
        let desc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
            DestAccelerationStructureData: result.va(),
            Inputs: *inputs,
            SourceAccelerationStructureData: 0,
            ScratchAccelerationStructureData: scratch.va(),
        };
        // SAFETY: both buffers outlive the queued command (the caller retains
        // the returned `AccelerationStructure` until the fence completes).
        unsafe {
            list.BuildRaytracingAccelerationStructure(&desc, None);
        }
        Ok(AccelerationStructure { result, scratch })
    }
}

#[cfg(test)]
mod tests {
    use super::enabled_by;
    use std::ffi::OsStr;

    #[test]
    fn only_the_exact_value_one_enables_the_switch() {
        assert!(enabled_by(Some(OsStr::new("1"))));
        for off in [None, Some(OsStr::new("")), Some(OsStr::new("0")), Some(OsStr::new("true")), Some(OsStr::new("01"))] {
            assert!(!enabled_by(off), "{off:?} must leave the switch off");
        }
    }
}
