# v0.7.0 - Snapshot release

This tag is a source snapshot. It contains no executable or downloadable package; only source code and documentation in git history. The user supplies their own legally obtained console build. No title files, keys, textures, shaders or binaries are present in this repository.

## What is in this snapshot

- Windows 11 x64 PE loading, HLE runtime, D3D12 translation and DXIL shader recompilation.
- Nine platform crates plus a CLI and `xtask`, with a mandatory zero-asset check (`cargo xtask policy`).
- English README plus Turkish, Chinese and Russian translations under `docs/`, and architecture/validation/switch/limit documents.
- Every experimental improvement sits behind a `VICTORY_*` switch. Safe defaults are preserved; evidence for each switch is recorded in `docs/VALIDATION.md` and the wave logs.

## Playing, menus and frame pacing

- **F1** opens the settings menu (DLSS, frame generation, frame-rate cap, HDR, mouse and keyboard); **F3** toggles the statistics panel (FPS/ms, generated frames, GPU/submit/copy-back time, RAM/VRAM). The F1 menu saves to `%LOCALAPPDATA%\victory\victory-settings.txt`, applied over the play settings at every start.
- Play defaults are DLSS `quality` and frame generation `0` (OFF). The `auto` frame-gen type uses DLSS FG on RTX 40+ and FSR 3 (2X) otherwise. NVIDIA/AMD runtime files are vendor-supplied and are not in this repository (`victory get-dlss`, `victory get-fsr`).
- NVIDIA Smooth Motion is a driver-level option, off by default. Keep it off together with DLSS/FSR frame generation and below roughly 18-20 base FPS; check the real output FPS with the NVIDIA overlay (Alt+R).
- The optional mouse-and-keyboard profile (`VICTORY_MNK`) is off by default; when enabled it maps pad inputs to `WASD`, mouse buttons and the other keys listed in the controls document.

Full details: [docs/CONTROLS.md](https://github.com/lepotane/VIctory-leonida/blob/main/docs/CONTROLS.md).

## Validation summary

Hardware: Ryzen 9 9950X3D + GeForce RTX 4060 Ti 16 GB (driver `621.40`) + 64 GB RAM, Windows 11 x64. Profile: Series-S, 1920x1080 SDR. All numbers come from this project's own wave logs; claims from other projects are not used as measurements.

| Gate | Result |
|---|---|
| Translate (W32) | `26177/26177` programs, VS/PS `14259/14259`, CS `2763/2763`, MS `8694/8765` |
| Translate (W64) | CS `2761/2763` (two known TGSM limits) |
| `translate --linked` | **71/71** oversized mesh programs valid when linked to their matched pixel shader |
| Unit tests | shader `353/0`, gpu `492/0`, hle `183/0` |
| Live gates | 10/10 with `EXITCODE=0` |
| Asset policy | `300 files ok`, `policy=0` |

Long-run examples (separate sessions, not cumulative gains):

- Wave 12: `361.8 s` total / **312 s uninterrupted gameplay**, median **15.3 FPS**, **65.5 ms/frame**, p99 **745.8 ms**, RAM WS/commit `32.64 / 41.46 GB`, zero device-removal errors.
- Wave 13B corrected baseline: `186.3 s` / `128 s` gameplay, **13.0 FPS**, **77.8 ms**, p99 **1316.0 ms**; with two opt-in switches p99 **276.3 ms** and unchanged median, so they stayed opt-in.
- Wave 13A library p99 improvement: **392.2 -> 130.7 ms**; because the median cost existed, `STORE_LATER` was removed from defaults.
- In Wave 13A, `WATCH_APART` alone produced **1.0 FPS / 1024.1 ms** and was cleanly reverted.

## Known limits

- Default DXR is **NO-GO**: device removal `0x887A0006` recurred at about `57 s` and `56.7 s`, including with the partial `NO_SLAB` workaround.
- Dark and low-light scenes, high p99 during loading, two TGSM limits in W64, and no broad A/B on 8 GB VRAM or AMD remain open.
- `clippy` reports `71` baseline warnings (no new ones); a couple of timing-sensitive gpu tests can flake under parallel load.
- Cumulative upload counters are not instantaneous VRAM usage; the reliable instantaneous peak is `15280 / 15339 MB`.

## Scope note

This tag marks one verified snapshot. Later changes are added in separate commits to `main`; the tag represents a fixed point in time.

Unofficial and fan-made. No affiliation with the console manufacturer or the title publisher. No copyrighted files are hosted, linked or distributed.

README translations: [Turkish](https://github.com/lepotane/VIctory-leonida/blob/main/docs/README.tr.md) - [Chinese](https://github.com/lepotane/VIctory-leonida/blob/main/docs/README.zh.md) - [Russian](https://github.com/lepotane/VIctory-leonida/blob/main/docs/README.ru.md).
