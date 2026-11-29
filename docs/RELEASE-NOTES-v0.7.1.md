# v0.7.1 - Snapshot release

This tag is a source snapshot. It contains no executable or downloadable package; only source code and documentation in git history. The user supplies their own legally obtained console build. No title files, keys, textures, shaders or binaries are present in this repository.

## What changed in this snapshot

Two opt-in GPU packages from the Wave 13B-2 round were added on top of v0.7.0. Both are **off by default**; with the switch unset the code keeps the previous behaviour (committed render targets, eager depth-UAV twins, exact-size readback allocations).

| Package | Switch | Source credit | Commit |
|---|---|---|---|
| Physical-page transient render-target aliasing with lazy depth-UAV twins | `VICTORY_ALIAS_RT=1` | `Based-on: trustno1-VIctory-NVIDIA@6ba7fa8` | `9fe65ea` |
| D3D12 texture readback buffer pool | `VICTORY_READBACK_POOL=1` | `Based-on: DoubleGhosty-cool_fox@67028e2` | `e02ad77` |

Both patches were adapted line by line into the existing tree; six new gpu unit tests cover them (two alias-RT, four readback-pool). `LEGAL.md` carries the two new credit entries. The README set (English plus Turkish, Chinese and Russian) and the validation, switches and known-limits documents were updated with the new gate and A/B numbers.

## Validation summary

Hardware: Ryzen 9 9950X3D + GeForce RTX 4060 Ti 16 GB (driver `621.40`) + 64 GB RAM, Windows 11 x64. Profile: Series-S, 1920x1080 SDR. All numbers come from this project's own gate logs and wave reports; claims from other projects are not used as measurements.

| Gate | Result |
|---|---|
| Static gates | **10/10** with `EXITCODE=0` |
| Clippy | `63` source warning locations, **0 new warnings** |
| Unit tests | shader `353/0`, gpu `498/0` (6 new), hle `183/0` |
| Translate (W32) | `26177/26177` programs, VS/PS `14259/14259`, CS `2763/2763`, MS `8694/8765` |
| Translate (W64) | CS `2763/2763` in this session; no regression (two TGSM limits are a known open item) |
| Translate (W32 + `VICTORY_DXR=1`) | CS `2763/2763`, MS `8694/8765`, `DXR-STATE 86 trace / 52 lifted / 8 pre-shrink / 34 software`; no regression |
| `translate --linked` | **71/71** oversized mesh programs valid when linked to their matched pixel shader |
| Release build | `cargo build --release --locked` with `diagnostics` off; `victory_rtx.exe` SHA-256 verified as `6E62EF1B23F54B1B2CAB8D206374E9235EA003FB530559717F8AB5E412865909` |
| Asset policy | **301 files ok**, `policy=0` |

## Live A/B (same scene and recorded inputs)

About 187 s per run, 135-141 s of gameplay, the same `VICTORY_KEYS` and scene window, the same final binary. Frames were captured from the game window with `PrintWindow(PW_RENDERFULLCONTENT)`; error counters were zero and the captures were visually clean.

| Run | Switches | Median FPS | 1% low | Median ms | p99 ms | VRAM counter | RAM WS / commit |
|---|---|---:|---:|---:|---:|---:|---|
| A baseline | both new switches off | `19.4` | `0.8` | `51.5` | `1318.6` | `87,059 MB` | `30.65 / 37.43 GB` |
| B `VICTORY_ALIAS_RT=1` | alias only | `19.6` | `0.3` | `51.0` | `279.0` | `86,684 MB` | `30.86 / 40.22 GB` |
| C alias + `VICTORY_READBACK_POOL=1` + `BURY_ASIDE` + `LAND_ASIDE` | all four on | `19.4` | `2.6` | `51.6` | `381.2` | `80,570 MB` | `31.25 / 39.24 GB` |

The first alias run read `17.8 FPS`; repeating it with the same binary and scene gave `19.6 FPS`, so that single reading is noise, not a systematic regression. Hardware evidence in the logs: `aliased_rts=300 ... saved_mb=388` (300 real aliased render targets, 388 MB virtual-address saving on the Tier-2/tiled-tier-4 path) and `created=72 reused=5707` readbacks, with total allocation time dropping from about `2.43 s` to `19.5 ms`. The VRAM column is a cumulative upload counter, not instantaneous usage.

**Decision:** both packages are **GO but opt-in**. There is no systematic median regression and no visual artifact in the captured frames, but an improvement on one hardware class is not evidence for another one.

## Opt-in switches in this release

- `VICTORY_ALIAS_RT` - **off** by default, GO from 13B-2 A/B.
- `VICTORY_READBACK_POOL` - **off** by default, GO from 13B-2 A/B.
- `BURY_ASIDE` and `LAND_ASIDE` remain opt-in and were used only in run C above.

Enabling a switch changes behaviour only when it is set; the default path is unchanged from v0.7.0. Full rationale: [docs/SWITCHES.md](https://github.com/lepotane/VIctory-leonida/blob/main/docs/SWITCHES.md).

## Known limits and NO-GO

- Default DXR remains **NO-GO**: `0x887A0006` device removal recurred at about `57 s` and `56.7 s`, including with the partial `NO_SLAB` workaround. The 13B-2 work did not touch the DXR code.
- 8 GB VRAM and AMD paths were not A/B validated in this session, so neither new package became a default.
- High p99 during loading is still possible; the baseline A run recorded `1318.6 ms` while the opt-in runs recorded `279.0` and `381.2 ms` in the same window.
- Large VRAM MB values are cumulative upload counters; instantaneous peak on the 16 GB card is `15280 MB` against a `15339 MB` budget. The alias `388 MB` figure is a virtual-address saving, not a peak-usage claim.
- Static frames cannot prove the absence of single-frame flicker; in-engine capture needs the `diagnostics` feature and was left off in the clean build.
- Standalone MS stays at `8694/8765` by design; the 71 oversized programs validate only when linked. W64 CS has two known TGSM limits. `clippy` reports `63` baseline source warnings and no new ones.

## Scope note

This tag marks one verified snapshot. Later changes are added in separate commits to `main`; the tag represents a fixed point in time.

Unofficial and fan-made. No affiliation with the console manufacturer or the title publisher. No copyrighted files are hosted, linked or distributed.

README translations: [Turkish](https://github.com/lepotane/VIctory-leonida/blob/main/docs/README.tr.md) - [Chinese](https://github.com/lepotane/VIctory-leonida/blob/main/docs/README.zh.md) - [Russian](https://github.com/lepotane/VIctory-leonida/blob/main/docs/README.ru.md).

## Credits

Code adapted into this fork came from `trustno1-coder/VIctory-NVIDIA`, `DoubleGhosty/cool_fox`, `ZigZagBoi1/ScarlettPort`, `Fayberr/Victory-United`, `Itsbatt-victory-unified`, `flamingo`, `brothernog-rota` and `mavis140-mavis-9070xt`; further projects were consulted for ideas only. The full per-commit records are in `LEGAL.md` section 7 and the summary is in the README Credits section.
