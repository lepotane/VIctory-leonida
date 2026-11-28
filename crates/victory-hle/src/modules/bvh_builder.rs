//! The console's acceleration-structure builder: one object the title makes
//! at start, and seven member calls that take the host's own descriptions of
//! what to build, copy, size or unpack.
//!
//! With `VICTORY_RT_NATIVE=1` (only an exact `"1"` turns it on, off by
//! default) the title's imports of those seven are bound to the functions
//! here ([`Interpose`]), which keep what the title's own module binds them to
//! so the calls still run there. Counts are kept for each of the seven; with
//! `VICTORY_RT_TRACE=1` the first calls of each kind, and the descriptions of
//! the batched ones, are logged as dwords.
//!
//! Without the switch imports bind exactly as before and none of this code
//! runs: no originals are kept, no module is identified, no bytes are read.
//!
//! Host bridge: with `VICTORY_DXR=1` (or `VICTORY_RT_NATIVE=1`) the four build,
//! copy, prebuild and rehydrate entry points feed plain descriptions into
//! `victory_gpu::dxr`'s host queue. The title's builder dispatch still runs in
//! dual-run mode; `VICTORY_DXR_SUPPRESS_BUILDER=1` is the opt-in to skip it.
//! Only the submission thread turns those records into device builds.
//!
//! The descriptions below are the console builder's own ABI. Their layout
//! was established from traced calls, not from public headers: one build of
//! a batch is 0x50 bytes, with a count at +0x30 and a pointer at +0x38 to
//! 16-byte facts the title wants back. Only the method tokens of the ABI are
//! used to recognise imports here; the module and its class are named by
//! their purpose, not by the title's file or type names.
//!
//! Title code calls these through its import table.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::{OsString, c_void};
use std::fmt::Write as _;
use std::mem::offset_of;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

use victory_gpu::dxr;
use victory_loader::{ImportResolver, Provenance, Resolution};
use victory_pe::ImportSymbol;

const CONSTRUCT: usize = 0;
const DESTROY: usize = 1;
const BUILD: usize = 2;
const COPY: usize = 3;
const PREBUILD: usize = 4;
const REHYDRATE: usize = 5;
const MORTON: usize = 6;

const KINDS: [&str; 7] = ["construct", "destroy", "build", "copy", "prebuild", "rehydrate", "morton"];

/// The ABI's member-function tokens, without the class's mangled name. The
/// constructor and destructor are recognised by their mangling instead: the
/// constructor takes the host's D3D12 device, which names it plainly.
const TOKENS: [&str; 5] = [
    "BuildRaytracingAccelerationStructureBatched2X",
    "CopyRaytracingAccelerationStructure",
    "GetRaytracingAccelerationStructurePrebuildInfo",
    "RehydrateRaytracingAccelerationStructureBatched2X",
    "Set64BitMortonCodes",
];

/// Stride of one build in a batch, and the fields at +0x30 and +0x38.
const RECORD_STRIDE: usize = 0x50;
const FACT_COUNT_AT: usize = 0x30;
const FACTS_AT: usize = 0x38;
/// Size of one fact record, and the stream description's smallest size.
const FACT_STRIDE: usize = 0x10;
const STREAM_MIN: usize = 0x18;
/// How many records of a batch, of its facts, or of a build list are looked at.
const TRACE_RECORDS: usize = 8;
/// Calls of one kind logged in full, at most, so a trace cannot flood.
const TRACE_CALLS: u64 = 16;
/// How often the seven counters are reported together.
const REPORT: Duration = Duration::from_secs(10);

/// What is to be built, as the host's D3D 12 describes it: level, flags,
/// count, layout, and the title address of the instances or descriptions.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct Inputs {
    kind: u32,
    flags: u32,
    count: u32,
    layout: u32,
    descs: u64,
}

/// One build or unpacking: destination, inputs, source and scratch, all
/// addresses in the title's memory.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct BuildDesc {
    dest: u64,
    inputs: Inputs,
    source: u64,
    scratch: u64,
}

/// A fact asked for about a built structure: where the builder is to store
/// it, and which fact it is.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct Fact {
    dest: u64,
    kind: u32,
    unused: u32,
}

/// One build of a batch: the build itself, then the facts the title wants
/// back about the structure once it is built.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct BatchedDesc {
    build: BuildDesc,
    fact_count: u32,
    unused: u32,
    facts: u64,
    rest: [u64; 2],
}

/// What a build needs at most: bytes of the result, of scratch, and of
/// scratch for an update. The title's own sizer writes this on the CPU.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct PrebuildInfo {
    result: u64,
    scratch: u64,
    update_scratch: u64,
}

const _: () = assert!(size_of::<Inputs>() == 0x18);
const _: () = assert!(size_of::<BuildDesc>() == 0x30);
const _: () = assert!(size_of::<Fact>() == 0x10);
const _: () = assert!(size_of::<BatchedDesc>() == RECORD_STRIDE);
const _: () = assert!(size_of::<PrebuildInfo>() == 0x18);
const _: () = assert!(offset_of!(BatchedDesc, fact_count) == FACT_COUNT_AT);
const _: () = assert!(offset_of!(BatchedDesc, facts) == FACTS_AT);
const _: () = assert!(offset_of!(BuildDesc, inputs) == 0x08);
const _: () = assert!(offset_of!(Inputs, descs) == 0x10);
const _: () = assert!(FACT_STRIDE == size_of::<Fact>());
const _: () = assert!(STREAM_MIN >= 0x18);

type Construct = unsafe extern "system" fn(*mut c_void, *mut c_void, u8) -> *mut c_void;
type Destroy = unsafe extern "system" fn(*mut c_void);
type Build = unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *const c_void);
type CopyAs = unsafe extern "system" fn(*mut c_void, *mut c_void, u64, u64, i32);
type Prebuild = unsafe extern "system" fn(*mut c_void, *const Inputs, *const c_void, *mut PrebuildInfo);
type Rehydrate = unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *const BuildDesc, *const u64) -> i32;
type Morton = unsafe extern "system" fn(*mut c_void, u8);

/// The title's own functions, by kind.
static ORIGINALS: [AtomicUsize; 7] = [const { AtomicUsize::new(0) }; 7];

fn original(i: usize) -> Option<*const ()> {
    let address = ORIGINALS.get(i)?.load(Relaxed);
    (address != 0).then_some(address as *const ())
}

/// The module whose calls are wrapped. Learned from its constructor or one
/// of its method tokens, so its file name never has to be written here. A
/// destructor is only taken from a module identified this way: other title
/// modules have destructors of their own. Bound once, before title code runs.
static MODULE: Mutex<Option<String>> = Mutex::new(None);

fn remember(dll: &str) {
    let mut known = MODULE.lock().unwrap_or_else(|e| e.into_inner());
    if known.is_none() {
        *known = Some(dll.to_owned());
    }
}

fn is_builder(dll: &str) -> bool {
    MODULE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_deref()
        .is_some_and(|known| known.eq_ignore_ascii_case(dll))
}

/// Which of the seven an import is, or `None` for everything else.
fn classify(dll: &str, symbol: &ImportSymbol) -> Option<usize> {
    let ImportSymbol::Name { name, .. } = symbol else { return None };
    if name.starts_with("??0") && name.contains("D3D12Device") {
        remember(dll);
        return Some(CONSTRUCT);
    }
    if name.starts_with("??1") {
        return is_builder(dll).then_some(DESTROY);
    }
    let i = TOKENS.iter().position(|token| name.contains(token))?;
    remember(dll);
    Some(i + 2)
}

/// `VICTORY_RT_NATIVE=1`: the title's builder calls go through here. An
/// exact `1` only; unset and every other value leave the old binding.
fn enabled(v: Option<OsString>) -> bool {
    v.is_some_and(|v| v == "1")
}

/// The interposer is also bound by `VICTORY_DXR=1`, so the host bridge is
/// reachable from the title's builder imports under either switch.
pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| enabled(std::env::var_os("VICTORY_RT_NATIVE")) || dxr::requested())
}

/// Whether the host bridge is active. Tested separately from `on` so the
/// wrappers stay inert when neither switch is set, even if called directly.
fn bridged() -> bool {
    dxr::requested()
}

/// `VICTORY_RT_TRACE=1`: descriptions and counters are logged.
fn traced() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| enabled(std::env::var_os("VICTORY_RT_TRACE")))
}

/// Binds the title's imports of its builder module to the functions here
/// when `VICTORY_RT_NATIVE=1`, keeping what `inner` bound them to (the title's
/// own module) for them to call; otherwise binds as `inner` does.
pub struct Interpose<'a> {
    pub inner: &'a dyn ImportResolver,
}

impl ImportResolver for Interpose<'_> {
    fn resolve(&self, dll: &str, symbol: &ImportSymbol) -> Resolution {
        let found = self.inner.resolve(dll, symbol);
        if !on() {
            return found;
        }
        let Resolution::Found {
            address,
            provenance: Provenance::Title,
        } = found
        else {
            return found;
        };
        let ImportSymbol::Name { .. } = symbol else {
            return found;
        };
        if address == 0 {
            return found;
        }
        let Some(i) = classify(dll, symbol) else {
            return found;
        };
        ORIGINALS[i].store(address, Relaxed);
        tracing::info!(
            kind = KINDS[i],
            original = format_args!("{address:#x}"),
            "ray tracing interposer: the title's import goes through ours"
        );
        Resolution::Found {
            address: ours(i),
            provenance: Provenance::Hle,
        }
    }
}

fn ours(i: usize) -> usize {
    [
        construct as *const () as usize,
        destroy as *const () as usize,
        build_batched as *const () as usize,
        copy_structure as *const () as usize,
        prebuild_info as *const () as usize,
        rehydrate_batched as *const () as usize,
        set_morton as *const () as usize,
    ][i]
}

/// Calls and structures of each kind since the last report.
struct Counts {
    calls: [AtomicU64; 7],
    structures: [AtomicU64; 7],
    nanos: [AtomicU64; 7],
    /// Calls of each kind logged in full, at most.
    ever: [AtomicU64; 7],
}

static COUNTS: Counts = Counts {
    calls: [const { AtomicU64::new(0) }; 7],
    structures: [const { AtomicU64::new(0) }; 7],
    nanos: [const { AtomicU64::new(0) }; 7],
    ever: [const { AtomicU64::new(0) }; 7],
};

static REPORTED: Mutex<Option<Instant>> = Mutex::new(None);

#[cfg(test)]
static PEEKS: AtomicUsize = AtomicUsize::new(0);

fn note(i: usize, structures: u64, took: Duration) {
    if i >= KINDS.len() {
        return;
    }
    COUNTS.calls[i].fetch_add(1, Relaxed);
    COUNTS.structures[i].fetch_add(structures, Relaxed);
    COUNTS.nanos[i].fetch_add(u64::try_from(took.as_nanos()).unwrap_or(u64::MAX), Relaxed);
    if traced() {
        let calls = COUNTS.calls[i].load(Relaxed);
        if calls <= TRACE_CALLS {
            tracing::info!(kind = KINDS[i], calls, "ray tracing interposer: native call");
        }
        report();
    }
}

/// Every ten seconds under a trace: the seven counters together, so a kind
/// that has not been called still has a line to grep for.
fn report() {
    let Ok(mut last) = REPORTED.try_lock() else { return };
    let now = Instant::now();
    let since = match *last {
        Some(at) => now.duration_since(at),
        None => {
            *last = Some(now);
            return;
        }
    };
    if since < REPORT {
        return;
    }
    *last = Some(now);
    drop(last);
    let at = |i: usize| COUNTS.calls[i].load(Relaxed);
    tracing::info!(
        construct = at(CONSTRUCT),
        destroy = at(DESTROY),
        build = at(BUILD),
        copy = at(COPY),
        prebuild = at(PREBUILD),
        rehydrate = at(REHYDRATE),
        morton = at(MORTON),
        "ray tracing interposer: counters"
    );
}

/// Whether this call is one of the first to be described in full. Only
/// called under a trace, so a trace being off leaves `ever` alone too.
fn first(i: usize) -> bool {
    let Some(ever) = COUNTS.ever.get(i) else { return false };
    ever.fetch_add(1, Relaxed) < TRACE_CALLS
}

/// Bytes of a description that can be read here: at most `most`, never past
/// the caller's page, and only in committed memory that allows reads. The
/// title's count is not trusted; a query keeps a wild pointer from faulting.
fn peek<'a>(at: *const u8, most: usize) -> &'a [u8] {
    #[cfg(test)]
    PEEKS.fetch_add(1, Relaxed);
    if at.is_null() || most == 0 {
        return &[];
    }
    const PAGE: usize = 4096;
    let address = at as usize;
    let mut len = (PAGE - (address & (PAGE - 1))).min(most);
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
            PAGE_EXECUTE_WRITECOPY, PAGE_GUARD, PAGE_NOACCESS, PAGE_READONLY, PAGE_READWRITE,
            PAGE_WRITECOPY, VirtualQuery,
        };
        // SAFETY: a zeroed information block, and a query of the address
        // space's bookkeeping rather than of the bytes themselves.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: `info` has room for the query's output.
        if unsafe { VirtualQuery(at.cast(), &mut info, size_of_val(&info)) } == 0 {
            return &[];
        }
        let base = info.BaseAddress as usize;
        if info.State != MEM_COMMIT || info.Protect & (PAGE_NOACCESS | PAGE_GUARD) != 0 || address < base {
            return &[];
        }
        match info.Protect & 0xff {
            PAGE_READONLY | PAGE_READWRITE | PAGE_WRITECOPY | PAGE_EXECUTE_READ
            | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY => {}
            _ => return &[],
        }
        len = len.min(info.RegionSize.saturating_sub(address - base));
    }
    if len == 0 {
        return &[];
    }
    // SAFETY: the range was checked against the page end and the committed
    // region above; the bytes are plain integers, read without alignment.
    unsafe { std::slice::from_raw_parts(at, len) }
}

/// `bytes` as dwords, eight to a line, each line with its byte offset.
fn dwords(bytes: &[u8]) -> String {
    let mut text = String::new();
    for (line, row) in bytes.chunks(32).enumerate() {
        let _ = write!(text, "\n    +{:#05x}:", line * 32);
        for word in row.chunks_exact(4) {
            let word = u32::from_le_bytes([word[0], word[1], word[2], word[3]]);
            let _ = write!(text, " {word:08x}");
        }
    }
    text
}

/// Reads at most `count` (and [`TRACE_RECORDS`]) records from a title array,
/// only the bytes a bounded, fault-safe peek could see.
fn records<T: Copy>(at: *const c_void, stride: usize, count: usize) -> Vec<T> {
    let bytes = peek(at.cast(), count.min(TRACE_RECORDS) * stride);
    bytes
        .chunks_exact(stride)
        // SAFETY: a whole record is inside the bounded slice; plain integers.
        .map(|r| unsafe { r.as_ptr().cast::<T>().read_unaligned() })
        .collect()
}

/// The object is made: `flag` is the constructor's second argument.
extern "system" fn construct(this: *mut c_void, device: *mut c_void, flag: u8) -> *mut c_void {
    let Some(f) = original(CONSTRUCT) else { return this };
    if traced() && first(CONSTRUCT) {
        tracing::info!(
            object = format_args!("{:#x}", this as usize),
            device = format_args!("{:#x}", device as usize),
            flag,
            "ray tracing interposer trace: construct"
        );
    }
    let started = Instant::now();
    // SAFETY: the title's own constructor, with the title's arguments.
    let made = unsafe { std::mem::transmute::<*const (), Construct>(f)(this, device, flag) };
    note(CONSTRUCT, 0, started.elapsed());
    made
}

extern "system" fn destroy(this: *mut c_void) {
    let Some(f) = original(DESTROY) else { return };
    let started = Instant::now();
    // SAFETY: the title's own destructor, on the title's object.
    unsafe { std::mem::transmute::<*const (), Destroy>(f)(this) };
    note(DESTROY, 0, started.elapsed());
}

/// `count` builds recorded on `list`, described by the batch's 0x50-byte
/// records at `descs`. Under a trace the first few records and the facts
/// they point at are logged as dwords, bounded by [`TRACE_RECORDS`].
extern "system" fn build_batched(this: *mut c_void, list: *mut c_void, count: u32, descs: *const c_void) {
    // Dual-run keeps the title's dispatch by default; suppression is opt-in.
    if !dxr::suppress_builder()
        && let Some(f) = original(BUILD)
    {
        if traced() && first(BUILD) {
            let shown = (count as usize).min(TRACE_RECORDS);
            let batch: Vec<BatchedDesc> = records(descs, RECORD_STRIDE, count as usize);
            let facts: Vec<Vec<Fact>> = batch
                .iter()
                .take(shown)
                .map(|d| records(d.facts as *const c_void, FACT_STRIDE, d.fact_count as usize))
                .collect();
            tracing::info!(
                list = format_args!("{:#x}", list as usize),
                descs = format_args!("{:#x}", descs as usize),
                count,
                stride = RECORD_STRIDE,
                records = batch.len(),
                ?batch,
                ?facts,
                "ray tracing interposer trace: batched build{}\n  first record's facts:{}",
                dwords(peek(descs.cast(), shown * RECORD_STRIDE)),
                dwords(peek(batch.first().map_or(std::ptr::null(), |d| d.facts as *const u8), TRACE_RECORDS * FACT_STRIDE))
            );
        }
        let started = Instant::now();
        // SAFETY: the title's own function, with the title's arguments.
        unsafe { std::mem::transmute::<*const (), Build>(f)(this, list, count, descs) };
        note(BUILD, u64::from(count), started.elapsed());
    }
    // Plain descriptions only: the host queue is drained on the submission
    // thread, never here on a VICTORY_THIN recording thread.
    if bridged() {
        dxr::enqueue_build_batched(list, count, descs.cast());
    }
}

/// A structure copied from `source` to `dest`, recorded on `list`.
extern "system" fn copy_structure(this: *mut c_void, list: *mut c_void, dest: u64, source: u64, mode: i32) {
    // Dual-run keeps the title's dispatch by default; suppression is opt-in.
    if !dxr::suppress_builder()
        && let Some(f) = original(COPY)
    {
        if traced() && first(COPY) {
            tracing::info!(
                list = format_args!("{:#x}", list as usize),
                dest = format_args!("{dest:#x}"),
                source = format_args!("{source:#x}"),
                mode,
                "ray tracing interposer trace: copy"
            );
        }
        let started = Instant::now();
        // SAFETY: the title's own function, with the title's arguments.
        unsafe { std::mem::transmute::<*const (), CopyAs>(f)(this, list, dest, source, mode) };
        note(COPY, 1, started.elapsed());
    }
    if bridged() {
        dxr::enqueue_copy(list, dest, source, mode as u32);
    }
}

/// The sizes a build of `inputs` needs at most, stored at `info`. The stream
/// description has no public layout here: only its first [`STREAM_MIN`]
/// bytes are looked at, when traced.
extern "system" fn prebuild_info(
    this: *mut c_void,
    inputs: *const Inputs,
    stream: *const c_void,
    info: *mut PrebuildInfo,
) {
    if bridged() && dxr::suppress_builder() && !inputs.is_null() && !info.is_null() {
        // SAFETY: the caller supplies one live inputs description and one
        // result slot; both are plain integer structs with matching layouts.
        if let Some(sizes) = dxr::prebuild_info(inputs.cast()) {
            unsafe {
                info.write(PrebuildInfo {
                    result: sizes.result,
                    scratch: sizes.scratch,
                    update_scratch: sizes.update_scratch,
                });
            }
            return;
        }
    }
    if let Some(f) = original(PREBUILD) {
        let started = Instant::now();
        // SAFETY: the title's own function, with the title's arguments.
        unsafe { std::mem::transmute::<*const (), Prebuild>(f)(this, inputs, stream, info) };
        note(PREBUILD, 1, started.elapsed());
    } else if bridged() && !inputs.is_null() && !info.is_null() {
        // SAFETY: matching plain-integer layouts, one description and one slot.
        if let Some(sizes) = dxr::prebuild_info(inputs.cast()) {
            unsafe {
                info.write(PrebuildInfo {
                    result: sizes.result,
                    scratch: sizes.scratch,
                    update_scratch: sizes.update_scratch,
                });
            }
        }
    }
    if traced() && first(PREBUILD) {
        let asked = peek(inputs.cast(), size_of::<Inputs>())
            .chunks_exact(size_of::<Inputs>())
            .next()
            // SAFETY: a whole description is inside the bounded slice.
            .map(|c| unsafe { c.as_ptr().cast::<Inputs>().read_unaligned() });
        let needs = peek(info.cast(), size_of::<PrebuildInfo>())
            .chunks_exact(size_of::<PrebuildInfo>())
            .next()
            // SAFETY: a whole result is inside the bounded slice.
            .map(|c| unsafe { c.as_ptr().cast::<PrebuildInfo>().read_unaligned() });
        tracing::info!(
            ?asked,
            ?needs,
            stream = format_args!("{:#x}", stream as usize),
            "ray tracing interposer trace: prebuild info{}",
            dwords(peek(stream.cast(), STREAM_MIN))
        );
    }
}

/// `count` packed structures unpacked on `list`; `more` is a second array of
/// one value a structure.
extern "system" fn rehydrate_batched(
    this: *mut c_void,
    list: *mut c_void,
    count: u32,
    descs: *const BuildDesc,
    more: *const u64,
) -> i32 {
    // E_NOTIMPL: without the title's function, say it was not done. The host
    // bridge still records the extraction; the title's rehydrator normally
    // runs first so packed structures are unpacked before we read them.
    let Some(f) = original(REHYDRATE) else {
        if bridged() {
            dxr::enqueue_rehydrate_batched(list, count, descs.cast(), more);
        }
        return 0x8000_4001_u32 as i32;
    };
    if traced() && first(REHYDRATE) {
        let builds: Vec<BuildDesc> = records(descs.cast(), size_of::<BuildDesc>(), count as usize);
        let extra = peek(more.cast(), TRACE_RECORDS * size_of::<u64>());
        let extras: Vec<u64> = extra
            .chunks_exact(size_of::<u64>())
            .map(|c| u64::from_le_bytes(c.try_into().unwrap()))
            .collect();
        tracing::info!(
            list = format_args!("{:#x}", list as usize),
            count,
            ?builds,
            ?extras,
            "ray tracing interposer trace: rehydrate batched{}",
            dwords(peek(descs.cast(), TRACE_RECORDS * size_of::<BuildDesc>()))
        );
    }
    let started = Instant::now();
    // SAFETY: the title's own function, with the title's arguments.
    let result = unsafe { std::mem::transmute::<*const (), Rehydrate>(f)(this, list, count, descs, more) };
    note(REHYDRATE, u64::from(count), started.elapsed());
    if bridged() {
        dxr::enqueue_rehydrate_batched(list, count, descs.cast(), more);
    }
    if result < 0 {
        tracing::warn!(
            result = format_args!("{result:#x}"),
            count,
            "ray tracing interposer: the title's builder refused to unpack"
        );
    }
    result
}

extern "system" fn set_morton(this: *mut c_void, wide: u8) {
    let Some(f) = original(MORTON) else { return };
    if traced() && first(MORTON) {
        tracing::info!(wide, "ray tracing interposer trace: morton code width");
    }
    let started = Instant::now();
    // SAFETY: the title's own function, with the title's arguments.
    unsafe { std::mem::transmute::<*const (), Morton>(f)(this, wide) };
    note(MORTON, 0, started.elapsed());
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixed;
    impl ImportResolver for Fixed {
        fn resolve(&self, dll: &str, _: &ImportSymbol) -> Resolution {
            if dll.eq_ignore_ascii_case("builder-module.dll") {
                Resolution::Found {
                    address: 0x1234,
                    provenance: Provenance::Title,
                }
            } else {
                Resolution::Missing
            }
        }
    }

    // The counters and learned module are shared statics: the tests below
    // touch them, so one at a time.
    static LOCK: Mutex<()> = Mutex::new(());

    fn locked() -> std::sync::MutexGuard<'static, ()> {
        LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn name(n: &str) -> ImportSymbol {
        ImportSymbol::Name {
            hint: 0,
            name: n.into(),
        }
    }

    fn clear() {
        *MODULE.lock().unwrap() = None;
        for i in 0..KINDS.len() {
            ORIGINALS[i].store(0, Relaxed);
        }
        for a in [&COUNTS.calls, &COUNTS.structures, &COUNTS.nanos, &COUNTS.ever] {
            for c in a {
                c.store(0, Relaxed);
            }
        }
        PEEKS.store(0, Relaxed);
    }

    #[test]
    fn descriptor_sizes_and_offsets_match_the_abi() {
        let _guard = locked();
        assert_eq!(size_of::<Inputs>(), 0x18);
        assert_eq!(size_of::<BuildDesc>(), 0x30);
        assert_eq!(size_of::<Fact>(), FACT_STRIDE);
        assert_eq!(size_of::<BatchedDesc>(), RECORD_STRIDE);
        assert_eq!(size_of::<PrebuildInfo>(), 0x18);
        assert_eq!(offset_of!(BatchedDesc, fact_count), FACT_COUNT_AT);
        assert_eq!(offset_of!(BatchedDesc, facts), FACTS_AT);
        assert_eq!(offset_of!(BuildDesc, inputs), 0x08);
        assert_eq!(offset_of!(Inputs, descs), 0x10);
    }

    #[test]
    fn only_an_exact_one_turns_the_switch_on() {
        let _guard = locked();
        assert!(enabled(Some("1".into())));
        for other in [None, Some("0".into()), Some("".into()), Some("01".into()), Some("true".into()), Some("2".into())] {
            assert!(!enabled(other.clone()), "{other:?} must leave the old binding");
        }
        // The test process sets neither variable.
        assert!(!on());
        assert!(!traced());
    }

    #[test]
    fn bad_arguments_are_not_bound_and_do_not_call() {
        let _guard = locked();
        clear();
        let interposed = Interpose { inner: &Fixed };
        // An unknown symbol from the builder module binds as before.
        assert_eq!(
            interposed.resolve("builder-module.dll", &name("?Unknown@@QEAA@XZ")),
            Resolution::Found {
                address: 0x1234,
                provenance: Provenance::Title
            }
        );
        assert_eq!(interposed.resolve("other.dll", &name("?Unknown@@QEAA@XZ")), Resolution::Missing);
        assert_eq!(interpose_address("?Unknown@@QEAA@XZ", 0x1234), None);
        assert_eq!(interpose_address("?CopyRaytracingAccelerationStructure@", 0), None);
        assert!(interpose_address("?CopyRaytracingAccelerationStructure@", 0x1234).is_some());
        assert_eq!(original(COPY), Some(0x1234 as *const ()));
        clear();
        assert_eq!(original(COPY), None);
    }

    /// The binding step, without going through a resolver's found result.
    #[cfg(test)]
    fn interpose_address(symbol: &str, address: usize) -> Option<()> {
        let i = TOKENS.iter().position(|token| symbol.contains(token)).map(|i| i + 2)?;
        if address == 0 {
            return None;
        }
        ORIGINALS[i].store(address, Relaxed);
        Some(())
    }

    #[test]
    fn null_arguments_fall_back_without_faulting() {
        let _guard = locked();
        clear();
        assert!(construct(std::ptr::null_mut(), std::ptr::null_mut(), 0).is_null());
        destroy(std::ptr::null_mut());
        build_batched(std::ptr::null_mut(), std::ptr::null_mut(), 8, std::ptr::null());
        copy_structure(std::ptr::null_mut(), std::ptr::null_mut(), 0, 0, 0);
        prebuild_info(std::ptr::null_mut(), std::ptr::null(), std::ptr::null(), std::ptr::null_mut());
        assert_eq!(
            rehydrate_batched(std::ptr::null_mut(), std::ptr::null_mut(), 8, std::ptr::null(), std::ptr::null()),
            0x8000_4001_u32 as i32
        );
        set_morton(std::ptr::null_mut(), 0);
        assert_eq!(COUNTS.calls.iter().map(|c| c.load(Relaxed)).sum::<u64>(), 0);
    }

    #[test]
    fn counters_can_be_reset() {
        let _guard = locked();
        clear();
        note(BUILD, 3, Duration::from_nanos(10));
        note(BUILD, 1, Duration::from_nanos(10));
        assert_eq!(COUNTS.calls[BUILD].load(Relaxed), 2);
        assert_eq!(COUNTS.structures[BUILD].load(Relaxed), 4);
        assert_eq!(COUNTS.ever[BUILD].load(Relaxed), 0);
        clear();
        assert_eq!(COUNTS.calls[BUILD].load(Relaxed), 0);
        assert_eq!(COUNTS.structures[BUILD].load(Relaxed), 0);
        assert_eq!(COUNTS.ever[BUILD].load(Relaxed), 0);
    }

    #[test]
    fn trace_off_reads_no_descriptions() {
        let _guard = locked();
        clear();
        extern "system" fn build(_: *mut c_void, _: *mut c_void, _: u32, _: *const c_void) {}
        extern "system" fn copy(_: *mut c_void, _: *mut c_void, _: u64, _: u64, _: i32) {}
        extern "system" fn size(_: *mut c_void, _: *const Inputs, _: *const c_void, _: *mut PrebuildInfo) {}
        extern "system" fn unpack(
            _: *mut c_void,
            _: *mut c_void,
            _: u32,
            _: *const BuildDesc,
            _: *const u64,
        ) -> i32 {
            0
        }
        ORIGINALS[BUILD].store(build as *const () as usize, Relaxed);
        ORIGINALS[COPY].store(copy as *const () as usize, Relaxed);
        ORIGINALS[PREBUILD].store(size as *const () as usize, Relaxed);
        ORIGINALS[REHYDRATE].store(unpack as *const () as usize, Relaxed);
        let batch = vec![0u8; TRACE_RECORDS * RECORD_STRIDE];
        let one = [0u8; RECORD_STRIDE];
        build_batched(std::ptr::null_mut(), std::ptr::null_mut(), TRACE_RECORDS as u32, batch.as_ptr().cast());
        copy_structure(std::ptr::null_mut(), std::ptr::null_mut(), 0, 0, 0);
        prebuild_info(std::ptr::null_mut(), one.as_ptr().cast(), batch.as_ptr().cast(), std::ptr::null_mut());
        rehydrate_batched(
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            TRACE_RECORDS as u32,
            batch.as_ptr().cast(),
            batch.as_ptr().cast(),
        );
        assert_eq!(PEEKS.load(Relaxed), 0, "a trace off must not read title memory");
        clear();
    }

    #[test]
    fn a_peek_stops_at_the_page_end_and_at_the_limit() {
        let _guard = locked();
        clear();
        let page = vec![0u8; 8192];
        let start = page.as_ptr() as usize;
        let edge = ((start + 4095) & !4095) + 4096 - 8;
        assert!(edge + 8 <= start + page.len());
        assert_eq!(peek(edge as *const u8, 4096).len(), 8);
        assert_eq!(peek(page.as_ptr(), 0).len(), 0);
        assert_eq!(peek(std::ptr::null(), 4096).len(), 0);
        assert!(PEEKS.load(Relaxed) > 0);
        assert_eq!(dwords(&[1, 0, 0, 0, 0xff, 0xff, 0, 0x80]), "\n    +0x000: 00000001 8000ffff");
    }

    #[test]
    fn the_seven_are_recognised_without_naming_the_class() {
        let _guard = locked();
        clear();
        let dll = "builder-module.dll";
        assert_eq!(classify(dll, &name("??0Builder@@QEAA@PEAUID3D12Device11@@_N@Z")), Some(CONSTRUCT));
        assert_eq!(classify(dll, &name("?BuildRaytracingAccelerationStructureBatched2X@Builder@@QEAAX@Z")), Some(BUILD));
        assert_eq!(classify(dll, &name("?CopyRaytracingAccelerationStructure@Builder@@QEAAX@Z")), Some(COPY));
        assert_eq!(
            classify(dll, &name("?GetRaytracingAccelerationStructurePrebuildInfo@Builder@@QEAAX@Z")),
            Some(PREBUILD)
        );
        assert_eq!(
            classify(dll, &name("?RehydrateRaytracingAccelerationStructureBatched2X@Builder@@QEAAJ@Z")),
            Some(REHYDRATE)
        );
        assert_eq!(classify(dll, &name("?Set64BitMortonCodes@Builder@@QEAAX@Z")), Some(MORTON));
        // The destructor is only taken once the module has been identified.
        let dtor = name("??1Builder@@QEAA@XZ");
        assert_eq!(classify("other.dll", &dtor), None);
        assert_eq!(classify(dll, &dtor), Some(DESTROY));
        assert_eq!(classify(dll, &name("?Unrelated@Other@@QEAA@XZ")), None);
        clear();
    }

    #[test]
    fn host_bridge_layouts_match_the_dxr_descriptions() {
        let _guard = locked();
        assert_eq!(size_of::<Inputs>(), 0x18);
        assert_eq!(size_of::<Inputs>(), size_of::<dxr::GuestBuildAsInputs>());
        assert_eq!(size_of::<PrebuildInfo>(), size_of::<dxr::GuestPrebuildInfo>());
        assert_eq!(offset_of!(Inputs, descs), offset_of!(dxr::GuestBuildAsInputs, descs));
        assert_eq!(size_of::<BatchedDesc>(), RECORD_STRIDE);
        assert_eq!(offset_of!(BatchedDesc, fact_count), FACT_COUNT_AT);
        // The test process sets neither switch: dual-run binding and bridge are
        // both off, so no title bytes can be read by the host path.
        assert!(!on());
        assert!(!bridged());
        assert!(!dxr::requested());
    }

    #[test]
    fn wrappers_stay_inert_when_the_bridge_is_off() {
        let _guard = locked();
        clear();
        extern "system" fn build(_: *mut c_void, _: *mut c_void, _: u32, _: *const c_void) {}
        extern "system" fn copy(_: *mut c_void, _: *mut c_void, _: u64, _: u64, _: i32) {}
        extern "system" fn size(_: *mut c_void, _: *const Inputs, _: *const c_void, _: *mut PrebuildInfo) {}
        extern "system" fn unpack(
            _: *mut c_void,
            _: *mut c_void,
            _: u32,
            _: *const BuildDesc,
            _: *const u64,
        ) -> i32 {
            0
        }
        ORIGINALS[BUILD].store(build as *const () as usize, Relaxed);
        ORIGINALS[COPY].store(copy as *const () as usize, Relaxed);
        ORIGINALS[PREBUILD].store(size as *const () as usize, Relaxed);
        ORIGINALS[REHYDRATE].store(unpack as *const () as usize, Relaxed);
        let batch = vec![0u8; TRACE_RECORDS * RECORD_STRIDE];
        build_batched(std::ptr::null_mut(), std::ptr::null_mut(), 8, batch.as_ptr().cast());
        copy_structure(std::ptr::null_mut(), std::ptr::null_mut(), 0, 0, 0);
        let inputs = Inputs { kind: 1, flags: 0, count: 1, layout: 0, descs: 0 };
        let mut info = PrebuildInfo::default();
        prebuild_info(std::ptr::null_mut(), &inputs, batch.as_ptr().cast(), &mut info);
        assert_eq!(
            rehydrate_batched(
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                8,
                batch.as_ptr().cast(),
                batch.as_ptr().cast()
            ),
            0
        );
        assert_eq!(COUNTS.calls.iter().map(|c| c.load(Relaxed)).sum::<u64>(), 4);
        assert_eq!(PEEKS.load(Relaxed), 0, "bridge off must not read title descriptions");
        clear();
    }
}
