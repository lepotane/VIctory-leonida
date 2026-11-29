<div align="center">

# 🟦 VIctory-leonida 🟦

### 🧩 Open-source console compatibility layer for Windows · source code + documentation

🟢 `GPL-3.0-or-later` &nbsp; 🟦 `Rust 2024` &nbsp; 🟪 `Windows 11 x64` &nbsp; 🟩 `D3D12 / DXIL` &nbsp; 🟧 `clean-room` &nbsp; ⬜ `no binaries`

**Translations / Diller / 语言 / Языки:**
[🇬🇧 English](README.md) · [🇹🇷 Türkçe](docs/README.tr.md) · [🇨🇳 中文](docs/README.zh.md) · [🇷🇺 Русский](docs/README.ru.md)

</div>

> ### 📌 At a glance
>
> | 🧱 Crates | 🧪 Unit tests | ✅ Live gates | 📐 Translate (W32) | 🔗 Linked shaders | 🛡️ Asset policy |
> |:---:|:---:|:---:|:---:|:---:|:---:|
> | **9 + CLI + xtask** | `354/0` · `505/0` · `183/0` | **10/10** | `26177/26177` | **71/71** | `policy=0` · 305 files |
>
> **312 s uninterrupted gameplay · 15.3 FPS median · 65.5 ms median frame · 745.8 ms p99 · 0 device-removal errors.**

> ⚖️ **Legal notice — [LEGAL.md](LEGAL.md):** source code and documentation only. No title files, executables, keys, textures, shaders, screenshots or binary dumps. `.gitignore` and `cargo xtask policy` enforce this ([docs/asset-policy.md](docs/asset-policy.md)). The user supplies their own legally obtained console build and keeps it outside the repository. Unofficial, fan-made research; no affiliation with the console manufacturer or the title publisher.

---

## 🎯 What it does

It runs a console executable as native x86-64 code on Windows. The runtime implements the console system calls the title uses, translates graphics commands and shaders to host D3D12, decodes compressed texture and audio formats, and writes all derived data to a cache outside the repository.

| 🏷️ Feature | 📝 Description |
|---|---|
| **Zero assets** | No proprietary files in the repository; everything is built from the user's own files |
| **Layered design** | Platform code is separate from title-specific code; most crates can be tested with any console title |
| **Safe defaults** | Experimental improvements are opt-in; nothing changes by default without hardware-class evidence |
| **Verifiable gates** | Build, unit tests, translate counters, asset policy and long live runs are recorded together |
| **Single front end** | The `victory` CLI; no external launcher or installer is required |

---

## 🏗️ Architecture

```text
user files (always outside the repo)      compatibility layer
────────────────────────────────────      ──────────────────────────────────────────
title files ────────────────────────────► victory-pipeline + victory-game
                                          (victory-formats, victory-shader)
                                                     │
                                                     ▼
                                          cache_dir: converted data
                                                     │
title executable ──► victory-loader ────► title code (native x86-64)
                     prepare, map, bind      │ imports
                                             ▼
                                          victory-hle ── host Windows APIs
                                             │ D3D12.X
                                             ▼
                                          victory-gpu ──► host D3D12
                                             │ shaders at pipeline creation
                                             ▼
                                          victory-shader ◄─► cache_dir
```

> 💡 Shaders are translated **when the pipeline is created**, from bytes wherever they came from (executable, archive, memory). Pre-warming only fills the cache; it is not a correctness guarantee.

| 📦 Crate | 🛠️ Role |
|---|---|
| `victory-core` | configuration, outside-repo path enforcement, logging |
| `victory-pe` | read-only PE32+ and import-library analysis |
| `victory-loader` | image preparation, mapping, binding, TLS, crash reporter |
| `victory-hle` | console API implementations, host pass-through policy, virtual drive |
| `victory-gpu` | D3D12.X objects, command lists and GPU memory → host D3D12 |
| `victory-shader` | console shader containers → host shaders; structure and validation |
| `victory-formats` | texture layouts, detiling, BCPack, audio codecs |
| `victory-pipeline` | converter trait, content-addressed cache |
| `victory-game` | title-specific formats, build identities, hooks |
| `apps/victory` | CLI front end (`run`, `census`, `translate`, `replay`, …) |
| `xtask` | asset-policy check, git hook installer |

📄 Details: [docs/architecture.md](docs/architecture.md).

---

## ⚙️ Setup and build

### ✅ Prerequisites

- Windows 10/11 x64, AVX2 CPU, a D3D12 GPU with Shader Model 6.6 and mesh shaders
- Rust toolchain (pinned in `rust-toolchain.toml`) + MSVC C++ Build Tools and Windows SDK
- 64 GB system RAM recommended; a 16 GB VRAM class card is the tested profile

### 🔨 Build

```powershell
git clone https://github.com/lepotane/VIctory-leonida.git
cd VIctory-leonida
cargo build --release --locked -p victory
cargo xtask install-hooks        # pre-commit: cargo xtask policy --staged
```

> ⏳ The first build takes a while, mostly CPU and shader work. `cargo xtask policy` checks repository files against an allowlist: **305 files, 0 violations** at the recorded gate.

### 🚀 Configuration and launch

```powershell
copy victory.example.toml victory.toml   # ignored by git
# set game_dir in victory.toml to YOUR OWN files, outside the repository
$env:VICTORY_GAME_DIR = 'D:\my-own-files\build'
.\scripts\windows\play-rtx-1080p.ps1
```

> 🔒 `victory.toml` and environment variables hold only your own paths; none of them enter the repository. Derived data goes under `cache_dir`, outside the repo. Helper scripts in `scripts/windows/` handle profiles, warm-up and frame generation; no downloadable package or launcher is part of this repository.

---

## 🎮 Controls, menus and frame pacing

| ⌨️ Control | 🧾 What it does |
|---|---|
| **F1** | Settings menu (DLSS, frame generation, caps, HDR, mouse and keyboard) |
| **F3** | Statistics panel: FPS/ms, generated frames, GPU/submit/copy-back time, RAM/VRAM |
| **Alt+R** | NVIDIA overlay, real output FPS |
| **Mouse and keyboard** | Optional profile (`VICTORY_MNK`), off by default |

> 🎛️ The F1 menu saves to `%LOCALAPPDATA%\victory\victory-settings.txt`, applied over the play settings at every start. Defaults: DLSS `quality`, frame generation `0` (OFF); the `auto` frame-gen type picks DLSS FG on RTX 40+ and FSR 3 (2X) otherwise. NVIDIA/AMD runtime files are vendor-supplied, not in this repo (`victory get-dlss`, `victory get-fsr`). Smooth Motion is a driver-level NVIDIA option: keep it off with frame generation and below roughly 18-20 base FPS. Full details: [docs/CONTROLS.md](docs/CONTROLS.md).

---

## ✅ Validation gates

```powershell
cargo clippy --workspace --all-targets
cargo test -p victory-shader --lib
cargo test -p victory-gpu --lib
cargo test -p victory-hle --lib
$env:VICTORY_HOST_WAVE = '32'; cargo run -p victory -- translate --validate
$env:VICTORY_HOST_WAVE = '64'; cargo run -p victory -- translate --validate
cargo build --release --locked
cargo xtask policy
```

| 🔬 Gate | 📈 Last recorded state |
|---|---|
| `translate --validate` (W32) | programs `26177/26177`, VS/PS `14259/14259`, CS `2763/2763`, MS `8694/8765` |
| `translate --validate` (W64) | CS `2761/2763` (two known TGSM limits), MS `8694/8765` |
| `translate --linked` | **71/71** oversized mesh programs valid within 32768 bytes when linked to their pixel shader |
| DXR state | `DXR-STATE 86 trace / 52 lifted / 8 pre-shrink / 34 software`; not enabled by default |
| `translate --validate` with `VICTORY_PORT_CBV=1` | same counters as W32 (`26177/26177`, CS `2763/2763`); no shader regression |
| `translate --validate` with `VICTORY_PORT_RT=1` | old path unchanged with the switch unset; opt-in submit path has no shader-table changes |
| Unit tests (last round) | shader `367/0`, gpu `523/0`, hle `183/0` |
| Asset policy | `313 files ok`, `policy=0` |
| `translate --validate` time (warm, paired) | baseline `67.9 s` -> Wave 13C-1 `63.3 s` (whole run); the indexed lowering removes about 90 % of the per-shader lowering work |
| Live gates | 10/10 with `EXITCODE=0` |

> 📐 **Measurement definition:** the standalone `translate --validate` counter stays at `8694/8765` by design; those 71 programs validate only when linked with a pixel shader. Inventing arbitrary pairings would be speculative. See [docs/VALIDATION.md](docs/VALIDATION.md).

---

## 🎚️ Opt-in switch philosophy

A new optimization becomes a default only when alternating A/B runs on the same hardware and the same scene window show a consistent improvement in median and p99, with no regression elsewhere. Anything without median evidence, with only a p99 gain, or unverified on another hardware class stays behind a `VICTORY_*` switch. When the hardware class cannot be identified, the conservative path is chosen; 8 GB VRAM and AMD paths were not measured in this session, so defaults were not changed.

🟢 `VICTORY_WAVE_STRICT_DIGESTS` · 🟢 `VICTORY_WAVE_NOLOCAL_DIGESTS` · 🟢 `VICTORY_WAVE_IDIOM_FIRST` · 🟢 `VICTORY_WAVE_WIDE=last` · 🟢 `VICTORY_MINMAX_NONZERO` · 🟢 `VICTORY_MED3_CLAMP` · 🟢 `VICTORY_IDLE_RECLAIM` · 🟢 `VICTORY_SCRATCH_AT_LANDING` · 🟢 `VICTORY_LAZY_TWINS` · 🟢 `VICTORY_TEXTURE_MAX_SIZE` · 🟢 `VICTORY_BVH_INPUT_SKIP` · 🟢 `VICTORY_ASK_RESERVATION` · 🟢 `VICTORY_BURY_ASIDE` · 🟢 `VICTORY_LAND_ASIDE` · 🟢 `VICTORY_PORT_GUARD` · 🟢 `VICTORY_PORT_JOURNAL` · 🟢 `VICTORY_TEXTURE_ROOM_EXACT` · 🟢 `VICTORY_ARENA_LINE` · 🟢 `VICTORY_ARENA_BUDGET` · 🟢 `VICTORY_PRESSURE_CARD_PERCENT` · 🟢 `VICTORY_ALIAS_RT` · 🟢 `VICTORY_READBACK_POOL` · 🟢 `VICTORY_BAR_SMART_MB` · 🟢 `VICTORY_PORT_CBV` · 🟢 `VICTORY_PORT_RT` · 🔴 `VICTORY_DXR` (off by default)

📄 Full list, defaults and rationale: [docs/SWITCHES.md](docs/SWITCHES.md).

---

## 📊 Performance: method and real results

**Test machine:** Ryzen 9 9950X3D + GeForce RTX 4060 Ti 16 GB (driver `621.40`) + 64 GB RAM, Windows 11 x64.
**Profile:** Series-S, 1920×1080 SDR, `victory-submit` pinned to a physical core.
**Method:** recorded inputs, ≥120 s per run (300+ s soak), world windows separated by a `draws/frame` threshold; median FPS, median ms, p99 and cumulative counters from the same session.

> ⚠️ Sessions were run on different days in different scene/cache/thermal windows. The rows are **separate observations, not cumulative gains**.

| 🕒 Session | ⏱️ Duration / gameplay | 🎯 Median FPS | ⏱️ Median ms | 📉 p99 ms | 📝 Note |
|---|---|---:|---:|---:|---|
| Baseline 1080p (`v0.1.0`) | 8/15 samples | `16.5 → 19.4` | `65.1 → 58.4` | — | Same-session before/after; GPU `9.1 → 6.4 ms` |
| Wave 6 | `211.9 s` | `15.7` (settled `~20.2`) | `65.3` | `6658.6` | p99 from one loading spike |
| Wave 8 texture cap (opt-in) | `211.8 s` | `11.4 → 12.9` | `88.7 → 77.5` | `1914.2 → 373.4` | VRAM saving not directly proven |
| Wave 9 translator accuracy | `211.3 / 211.4 s` | `16.6 → 14.8` | `60.2 → 67.8` | `677.1 → 644.1` | Warm cache + scene shift; no systematic regression |
| Wave 10 (SDR / DXR+`NO_SLAB`) | `211.9 s` | `11.3` / `19.4` | `88.9` / `53.1` | `731.8` / `178.4` | Default DXR failed at 57.2 s → **NO-GO** |
| Wave 11S.2b (71 linked pairs) | `145.6 s × 2` | `21.0 → 20.9` | `48.1 → 47.8` | `2256.8 → 209.4` | Noise level; p99 depends on loading moment |
| Wave 11S.4 (`BURY_ASIDE`, opt-in) | `~212 s × 4` | `11.4 / 11.8 → 19.4` | — | — | Consistent gain; full DXR matrix not run |
| Wave 11S.5 (`LAND_ASIDE`, opt-in) | `~213 s × 4` | `15.3 → 16.0` | `65.2 → 62.6` | `915.6` (on) | Noise level; not enabled by default |
| **Wave 12 main soak** | `361.8 s` / **312 s gameplay** | **`15.3`** | **`65.5`** | **`745.8`** | RAM WS `32.64 GB`, commit `41.46 GB`; 0 errors |
| Wave 13A repeat baseline (A2) | `180 s` | `18.2` | `55.2` | `392.2` | Library p99 `130.7 ms`; median cost exists |
| Wave 13B corrected baseline | `186.3 s` / `128 s` | `13.0` | `77.8` | `1316.0` | With `BURY_ASIDE`+`LAND_ASIDE`: p99 `276.3 ms` |
| Wave 13B simulated 8 GB | `121.3 s` / `72 s` | `20.5` | `48.9` | `200.5` | **Different task window**, not comparable |
| **Wave 13B-2** (`ALIAS_RT` / `READBACK_POOL`, opt-in) | `~187 s` / `135-141 s` | `19.4 → 19.6 / 19.4` | `51.5 → 51.0 / 51.6` | `1318.6 → 279.0 / 381.2` | A → B (alias) / C (alias+pool+aside); 300 aliased RT / 388 MB saved, 5707 readback reuses; 0 errors |
| **Wave 13B-3** (`BAR_SMART_MB` / `PORT_CBV`, opt-in) | `~187 s` / `135-141 s` | `20.1 → 20.0 / 19.3 / 20.1` | `49.7 → 50.0 / 51.7 / 50.2` | `1523.6 → 318.0 / 338.3 / 477.9` | A → B (ReBAR) / C (port 5) / D (stacked); no heat-driven moves and no in-place CBV in this scene, so no demonstrated gain; 0 errors |
| Wave 13B-3 repeat baseline (A2) | `186.4 s` / `138 s` | `18.5` | `55.7` | `931.0` | Same binary, switches off; baseline spread of `18.5-20.1 FPS` puts the B/C differences inside noise |
| **Wave 13B-4** (`PORT_RT` opt-in, universal shields default) | `~187 s` / `127-137 s` | `15.2 → 17.1 / 16.7 / 19.7` | `71.8 → 58.6 / 61.0 / 50.7` | `1020.2 → 291.3 / 176.6 / 169.8` | A → B (Port RT) / C (`PORT_CONSTANTS`+`PORT_CBV`) / D (stacked); Port RT counters `0.00` and CBV in-place tables `0`, so no demonstrated switch gain; shields clean, 0 errors |
| **Wave 13C-1** (10x lowering, translator v7/v8, memory guards) | `188.8 / 188.6 s` / `132 / 135 s` | `14.2 → 19.7` | `70.4 → 50.8` | `1382.7 → 306.3` | A default → B stacked opt-in; B matches the 13B-4 stacked median and Port RT/ReBAR counters did not trigger, so no attributed gain; 0 errors, clean HWND captures |

> 💾 **VRAM note:** `78,786 MB` and `107,776 MB` in the logs are cumulative upload counters, not instantaneous VRAM usage. Budget `15339 MB`, instantaneous peak `15280 MB` on the 16 GB card. Caveats: [docs/VALIDATION.md](docs/VALIDATION.md).

---

## ⚠️ Known limits

- 🔴 Default DXR is **NO-GO**: with and without `NO_SLAB`, `0x887A0006` recurred at `56.7 s` / `~57 s`; root cause is slab lifecycle.
- 🟠 Dark and low-light scenes still crush shadows; tonemapping/exposure work continues.
- 🟠 Wave64 `CS 2761/2763` (two TGSM limits) and standalone MS `8694/8765` are known counters; 71 programs are valid only when linked.
- 🟠 p99 can stay high during loading (`745.8 ms` soak, `1316 ms` 13B baseline).
- 🟡 8 GB VRAM and AMD paths were not validated; related switches stay off.
- 🟡 13B-3 opt-ins are not defaults: `VICTORY_BAR_SMART_MB=512` was neutral and `VICTORY_PORT_CBV=1` had a small median cost in the measured window; the heat-driven window moves and the in-place constant-buffer path did not trigger there.
- 🟡 13B-4 `VICTORY_PORT_RT=1` logged activation but all counters were `0.00` in this scene; it stays opt-in and off. With `PORT_CONSTANTS=1` port 1 worked in place (185 MB) but `PORT_CBV` still reported `0` in-place tables. Cross-vendor shields are default-active safety guards, not performance claims.
- 🟡 Static gates are clean, but the `clippy` baseline is `63` source warnings (no new ones).
- 🟡 Wave 13C-1: the indexed lowering removes most of the translation work of the slow `39f0` shader, but the whole `translate --validate` run is dominated by container walking, so its warm wall time improves only from `67.9 s` to `63.3 s` here. `VICTORY_WAVE_FOLDED` wave64 folding does not exist in this tree, so the upstream empty-cache foliage fold-order fix is not applicable; the cold-cache smoke run checks foliage visually instead.

📄 Details: [docs/KNOWN-LIMITS.md](docs/KNOWN-LIMITS.md).

---

## 📚 Documentation

| 📄 Document | 🧾 Contents |
|---|---|
| [docs/architecture.md](docs/architecture.md) | Layers, import resolution, shader pipeline, cache |
| [docs/CONTROLS.md](docs/CONTROLS.md) | F1 menu, F3 panel, DLSS/FSR 3, Smooth Motion, mouse and keyboard |
| [docs/VALIDATION.md](docs/VALIDATION.md) | Gates, measurement method, wave-by-wave raw results |
| [docs/SWITCHES.md](docs/SWITCHES.md) | Opt-in switches, defaults, hardware decisions |
| [docs/KNOWN-LIMITS.md](docs/KNOWN-LIMITS.md) | Open risks and NO-GO decisions |
| [docs/asset-policy.md](docs/asset-policy.md) | Zero-asset rule and the single documented exception |
| [LEGAL.md](LEGAL.md) | Interoperability statement, credits, disclaimers |

🔤 Translations of this README: [🇹🇷 Türkçe](docs/README.tr.md) · [🇨🇳 中文](docs/README.zh.md) · [🇷🇺 Русский](docs/README.ru.md).

---

## 🙏 Credits

Code and ideas from other clean-room projects reached this fork. Where code was adapted, the commit carries a `Based-on:` trail and [LEGAL.md](LEGAL.md) section 7 keeps the full record. This list is a short summary, not a licence grant over their work.

**Code adapted into this fork**

- `trustno1-coder/VIctory-NVIDIA` (mirrored at `git.gtahub.st`) - compute pipeline wait ceiling, scalar min/max comparison, texture-room and arena budgets, transient RT aliasing, pipeline library batching.
- `DoubleGhosty/cool_fox` - image query extents, retranslate host wave, renderer ports 6 and 7, readback buffer pool, small-resource probes, renderer port 5 constant-buffer reads.
- `ZigZagBoi1/ScarlettPort` - BVH input skip, write-watch reservation, retire/land asides, over-32 KiB mesh-pixel link.
- `Fayberr/Victory-United` - opt-in texture size cap.
- `Itsbatt-victory-unified` - part of the port 7 journal work.
- `flamingo` - pipeline library batching and non-blocking saves.
- `brothernog-rota` - cost-based smart ReBAR window placement.
- `mavis140-mavis-9070xt` - card-pressure idle gate.

**Reference only (ideas consulted, no code copied)**

`Marvisak/VIctory` · `maren-halv/VIctory-DXR` · `avatarmanz/VIctory-7900XTX` · `Belobug/VIctory-Belobug-AMD` · `realblastex/flamingo` · `LoverCatys/ruff-lab` · `uiliannn/VItoriaBr` · `codec-d/cool_fox` · `voidopcode/vilocity` · `crossducking/RAZDA4A-XEN` · `4lwayz/portwatch-vi` (submission channel) · `proneonn-Vertex` (side-by-side write-watch askings were tried here and reverted; the Zen-op loader emulation was already present).

**Runtime components not bundled**

NVIDIA Streamline / DLSS / frame generation and AMD FSR 3 files are loaded at run time from a folder supplied by the user; they are not part of this repository. The Microsoft D3D12 runtime is obtained separately too, only when needed.

---

## 🧾 License and sources

GNU General Public License v3.0 or later ([LICENSE](LICENSE)); additional information in [LEGAL.md](LEGAL.md). The projects and people behind the code and ideas are listed in the Credits section above; the full per-commit records stay in `LEGAL.md` and in the `Based-on:` lines of commit messages.

> 🚫 Unofficial and fan-made. No affiliation with the console manufacturer or the title publisher. No copyrighted files are hosted, linked or distributed.
