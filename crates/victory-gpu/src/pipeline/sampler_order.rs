//! Static samplers keep the same places in the driver's table at every
//! start (`VICTORY_SAMPLER_ORDER=0`: as before, no file is read or written).
//!
//! The driver gives a static sampler a place in a table of its own when a
//! root signature holding it is first made, and a compiled pipeline carries
//! those places. Pipeline workers reach their root signatures in a different
//! order at each start, so the driver's cache on disk cannot answer for
//! pipelines with several static samplers: they are compiled again, slowly.
//!
//! Here each static sampler a pipeline has had is written as one line, in
//! the order first met, to a small text file beside the pipeline library.
//! That folder is the cache folder chosen by `VICTORY_HOME` or
//! `%LOCALAPPDATA%` through [`super::library::use_pipeline_cache`]. Before
//! the first root signature with a static sampler, every listed sampler
//! gets a root signature of its own in that order, kept for the run. A
//! sampler met for the first time takes the next place under one lock, then
//! is appended to the file. So its place is its line, in every start.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Instant;

use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;

/// The list in the pipeline cache's folder: one line per sampler, thirteen
/// hexadecimal words ([`Key`]).
const FILE: &str = "static-samplers.txt";

/// How many samplers are listed and made early. A larger table is possible
/// on a card, but its tail takes places as the samplers come.
const MOST: usize = 1024;

/// A static sampler in full: filter, the three address modes, the bias'
/// bits, anisotropy, comparison, border colour, both level bounds, register,
/// space and visibility.
type Key = [u32; 13];

fn key(s: &D3D12_STATIC_SAMPLER_DESC) -> Key {
    [
        s.Filter.0 as u32,
        s.AddressU.0 as u32,
        s.AddressV.0 as u32,
        s.AddressW.0 as u32,
        s.MipLODBias.to_bits(),
        s.MaxAnisotropy,
        s.ComparisonFunc.0 as u32,
        s.BorderColor.0 as u32,
        s.MinLOD.to_bits(),
        s.MaxLOD.to_bits(),
        s.ShaderRegister,
        s.RegisterSpace,
        s.ShaderVisibility.0 as u32,
    ]
}

fn description(k: &Key) -> D3D12_STATIC_SAMPLER_DESC {
    D3D12_STATIC_SAMPLER_DESC {
        Filter: D3D12_FILTER(k[0] as i32),
        AddressU: D3D12_TEXTURE_ADDRESS_MODE(k[1] as i32),
        AddressV: D3D12_TEXTURE_ADDRESS_MODE(k[2] as i32),
        AddressW: D3D12_TEXTURE_ADDRESS_MODE(k[3] as i32),
        MipLODBias: f32::from_bits(k[4]),
        MaxAnisotropy: k[5],
        ComparisonFunc: D3D12_COMPARISON_FUNC(k[6] as i32),
        BorderColor: D3D12_STATIC_BORDER_COLOR(k[7] as i32),
        MinLOD: f32::from_bits(k[8]),
        MaxLOD: f32::from_bits(k[9]),
        ShaderRegister: k[10],
        RegisterSpace: k[11],
        ShaderVisibility: D3D12_SHADER_VISIBILITY(k[12] as i32),
    }
}

fn line(k: &Key) -> String {
    k.iter().map(|w| format!("{w:x}")).collect::<Vec<_>>().join(" ")
}

/// A whole line, or `None` for one cut short or damaged.
fn parse(line: &str) -> Option<Key> {
    let mut k = [0u32; 13];
    let mut words = line.split_ascii_whitespace();
    for w in &mut k {
        *w = u32::from_str_radix(words.next()?, 16).ok()?;
    }
    words.next().is_none().then_some(k)
}

/// The samplers in their kept order.
#[derive(Default)]
struct Listed {
    order: Vec<Key>,
    known: HashSet<Key>,
}

impl Listed {
    /// The file's whole lines, each sampler once, at most [`MOST`].
    fn of(text: &str) -> Listed {
        let mut listed = Listed::default();
        for k in text.lines().filter_map(parse) {
            if listed.order.len() >= MOST {
                break;
            }
            listed.place(k);
        }
        listed
    }

    /// The place `k` takes at the end if it has none yet (and there is room).
    fn place(&mut self, k: Key) -> Option<usize> {
        if self.order.len() >= MOST || !self.known.insert(k) {
            return None;
        }
        self.order.push(k);
        Some(self.order.len() - 1)
    }
}

/// Read the list back from `path` (a missing or unreadable file is empty).
fn read(path: &Path) -> Listed {
    Listed::of(&std::fs::read_to_string(path).unwrap_or_default())
}

/// Add one line at the end of `path`, making its folder if needed. A line
/// cut short by a process that ended mid-write is left alone and ended
/// before the next one, so it cannot swallow the new sampler.
fn append(path: &Path, k: &Key) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
    if std::fs::read(path).is_ok_and(|bytes| bytes.last().is_some_and(|&b| b != b'\n')) {
        file.write_all(b"\n")?;
    }
    writeln!(file, "{}", line(k))
}

/// The list beside the pipeline library, when a cache folder was chosen.
fn file() -> Option<PathBuf> {
    super::library::folder().map(|dir| dir.join(FILE))
}

/// A root signature holding only the one static sampler `k`, whose place is
/// given at its creation.
fn root_of(device: &ID3D12Device, k: &Key) -> windows::core::Result<ID3D12RootSignature> {
    let sampler = description(k);
    let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                NumStaticSamplers: 1,
                pStaticSamplers: &sampler,
                ..Default::default()
            },
        },
    };
    // SAFETY: the description points at `sampler`, alive through the call;
    // the blob's bytes are read before it is released.
    unsafe {
        let mut blob: Option<ID3DBlob> = None;
        D3D12SerializeVersionedRootSignature(&desc, &mut blob, None)?;
        let blob = blob.ok_or_else(windows::core::Error::empty)?;
        let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
        device.CreateRootSignature(0, bytes)
    }
}

/// A root signature kept so that its sampler keeps its place.
struct Kept(#[allow(dead_code)] ID3D12RootSignature);
// SAFETY: D3D12 objects are free-threaded; this one is only held.
unsafe impl Send for Kept {}

struct Order {
    listed: Listed,
    kept: Vec<Kept>,
    file: Option<PathBuf>,
    /// Samplers met with the list full: counted, not made early.
    over: u64,
}

static ORDER: Mutex<Option<Order>> = Mutex::new(None);

/// Only the exact value `0` turns the kept order off.
fn enabled(value: Option<&OsStr>) -> bool {
    value.is_none_or(|v| v != "0")
}

fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| enabled(std::env::var_os("VICTORY_SAMPLER_ORDER").as_deref()))
}

impl Order {
    /// The file's samplers, each made in its turn, before any pipeline's
    /// root signature with a static sampler.
    fn begin(device: &ID3D12Device) -> Order {
        let began = Instant::now();
        let file = file();
        let listed = file.as_deref().map_or_else(Listed::default, read);
        let mut order = Order { listed, kept: Vec::new(), file, over: 0 };
        let mut refused = 0u32;
        for k in &order.listed.order {
            match root_of(device, k) {
                Ok(root) => order.kept.push(Kept(root)),
                Err(_) => refused += 1,
            }
        }
        tracing::info!(
            listed = order.listed.order.len(),
            refused,
            ms = began.elapsed().as_secs_f64() * 1e3,
            "static samplers made in their kept order before the first root signature with one"
        );
        order
    }

    /// `k`, met for the first time: made, kept and written at the file's end.
    fn add(&mut self, device: &ID3D12Device, k: Key) {
        let Some(place) = self.listed.place(k) else {
            if self.listed.order.len() >= MOST && !self.listed.known.contains(&k) {
                self.listed.known.insert(k);
                self.over += 1;
                if self.over == 1 {
                    tracing::warn!(most = MOST, "more static samplers than are listed: the rest take their places as they come");
                }
            }
            return;
        };
        match root_of(device, &k) {
            Ok(root) => self.kept.push(Kept(root)),
            Err(e) => tracing::warn!(error = %e, place, "a static sampler's own root signature was refused"),
        }
        if let Some(file) = &self.file
            && let Err(e) = append(file, &k)
        {
            tracing::warn!(error = %e, "the list of static samplers was not written");
        }
        tracing::info!(place, sampler = %line(&k), "a static sampler met for the first time takes the next place");
    }
}

/// Called before a root signature with the static samplers `samplers` is
/// created: the listed ones have their places by then, and each of these
/// that is new takes the next one.
pub(crate) fn before(device: &ID3D12Device, samplers: &[D3D12_STATIC_SAMPLER_DESC]) {
    if samplers.is_empty() || !on() {
        return;
    }
    let mut order = ORDER.lock().unwrap_or_else(|e| e.into_inner());
    let held = order.get_or_insert_with(|| Order::begin(device));
    for s in samplers {
        let k = key(s);
        if !held.listed.known.contains(&k) {
            held.add(device, k);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sampler(filter: i32, register: u32) -> D3D12_STATIC_SAMPLER_DESC {
        D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER(filter),
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_MIRROR,
            MipLODBias: -0.75,
            MaxAnisotropy: 8,
            ComparisonFunc: D3D12_COMPARISON_FUNC_LESS_EQUAL,
            BorderColor: D3D12_STATIC_BORDER_COLOR_OPAQUE_WHITE,
            MinLOD: 0.5,
            MaxLOD: f32::MAX,
            ShaderRegister: register,
            RegisterSpace: 3,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
        }
    }

    #[test]
    fn a_sampler_comes_back_from_its_line_whole() {
        let k = key(&sampler(0x15, 4));
        assert_eq!(parse(&line(&k)), Some(k));
        let back = description(&k);
        assert_eq!(key(&back), k);
        assert_eq!(back.MipLODBias, -0.75);
        assert_eq!(back.MaxLOD, f32::MAX);
        assert_eq!(back.ShaderVisibility, D3D12_SHADER_VISIBILITY_PIXEL);
    }

    #[test]
    fn cut_or_damaged_lines_are_left_out() {
        let k = key(&sampler(0, 0));
        let whole = line(&k);
        assert!(parse(&whole[..whole.len() - 3]).is_none());
        assert_eq!(parse("1 2 3"), None);
        assert_eq!(parse(&format!("{whole} 7")), None);
        assert_eq!(parse("zz 0 0 0 0 0 0 0 0 0 0 0 0"), None);
        assert_eq!(parse(""), None);
    }

    #[test]
    fn disk_keeps_the_order_and_skips_duplicates() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        let a = key(&sampler(0, 0));
        let b = key(&sampler(0x15, 0));
        let c = key(&sampler(0x15, 1));
        assert!(read(&path).order.is_empty(), "a missing file is an empty list");
        append(&path, &a).unwrap();
        append(&path, &b).unwrap();
        append(&path, &c).unwrap();
        assert_eq!(read(&path).order, [a, b, c]);
        // Another start appends only what is new.
        append(&path, &b).unwrap();
        append(&path, &key(&sampler(1, 2))).unwrap();
        let mut again = read(&path);
        assert_eq!(again.order, [a, b, c, key(&sampler(1, 2))]);
        assert_eq!(again.place(b), None);
    }

    #[test]
    fn a_torn_end_and_junk_do_not_change_the_kept_order() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        let a = key(&sampler(0, 0));
        let b = key(&sampler(0x15, 0));
        std::fs::write(&path, format!("{}\n{}\n1 2\n{}\n", line(&a), line(&b), line(&a))).unwrap();
        assert_eq!(read(&path).order, [a, b]);
        // A whole line cut short by a process that ended mid-write is ignored.
        std::fs::write(&path, format!("{}\n{}", line(&a), &line(&b)[..4])).unwrap();
        assert_eq!(read(&path).order, [a]);
        // Appending after it ends the torn line: the new one survives.
        append(&path, &b).unwrap();
        assert_eq!(read(&path).order, [a, b]);
    }

    #[test]
    fn only_the_exact_zero_turns_the_kept_order_off() {
        assert!(enabled(None));
        assert!(!enabled(Some(OsStr::new("0"))));
        assert!(enabled(Some(OsStr::new("00"))));
        assert!(enabled(Some(OsStr::new("1"))));
        assert!(enabled(Some(OsStr::new(""))));
    }

    #[test]
    fn the_list_takes_no_more_than_its_most() {
        let mut listed = Listed::default();
        for n in 0..MOST as u32 + 5 {
            listed.place(key(&sampler(0, n)));
        }
        assert_eq!(listed.order.len(), MOST);
        let text: String = (0..MOST as u32 + 5).map(|n| line(&key(&sampler(0, n))) + "\n").collect();
        assert_eq!(Listed::of(&text).order.len(), MOST);
    }

    /// On the software adapter: each kind of sampler gets a root signature
    /// of its own (the call at which the driver gives it a place), including
    /// a comparison sampler and one visible to one stage.
    #[test]
    fn each_sampler_gets_a_root_signature_of_its_own() {
        let Some(device) = crate::inplace::tests::warp() else { return };
        let mut compare = sampler(0x95, 2);
        compare.ComparisonFunc = D3D12_COMPARISON_FUNC_GREATER;
        let mut all = sampler(0x55, 7);
        all.ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL;
        for s in [sampler(0, 0), sampler(0x15, 1), compare, all] {
            let k = key(&s);
            assert!(root_of(&device, &k).is_ok(), "{}", line(&k));
        }
    }
}
