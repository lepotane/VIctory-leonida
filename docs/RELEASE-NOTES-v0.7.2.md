# v0.7.2 - Snapshot release

This tag is a source snapshot. It contains no executable or downloadable package; only source code and documentation in git history. The user supplies their own legally obtained console build. No title files, keys, textures, shaders or binaries are present in this repository.

## What changed in this snapshot

Two opt-in GPU packages from the Wave 13B-3 round were added on top of v0.7.1. Both are **off by default**; with the switch unset the code keeps the previous behaviour.

| Package | Switch | Source credit | Commit |
|---|---|---|---|
| Cost-based smart ReBAR window placement | `VICTORY_BAR_SMART_MB=<MB>` | `Based-on: brothernog-rota@a76bfa5c` and `brothernog-rota@dd499d65` | `7d9c3e2` |
| Renderer port 5, constant buffers read as raw bytes | `VICTORY_PORT_CBV=1` | `Based-on: DoubleGhosty-cool_fox@fad4e53` and `DoubleGhosty-cool_fox@c7fff54` | `c799a0d` |

The smart placement scores mapped windows by the bytes shaders read, the bytes refreshed and the bytes sent, with a heat that halves each second. At most four windows move per sweep under a 97 % budget line, and a cold window makes way only for one at least twice as hot. A window is never moved while a descriptor slot holds its old copy; a held hot window is learned and placed on its next creation. Six unit tests cover the placement policy, and a five-second log line reports windows, bytes, moves and held candidates.

Port 5 translates a table's constant-buffer reads through the raw twin of its slot and root ones as root SRVs, so a constant buffer in title memory in place can be given to the card without a copy at submission. Twins are made as raw views of the same bytes; buffers that are not 16-byte aligned keep the copy path. The shader cache gains a separate key only while the switch is on, so cached translations from default runs keep their key. Three unit tests cover the alignment rule and the raw-twin dispatch.

Both patches were adapted line by line into the existing tree. `LEGAL.md` carries the four new source credits.

## Validation summary

Hardware: Ryzen 9 9950X3D + GeForce RTX 4060 Ti 16 GB (driver `621.40`) + 64 GB RAM, Windows 11 x64. Profile: Series-S, 1920x1080 SDR. All numbers come from this project's own gate logs and wave reports; claims from other projects are not used as measurements.

| Gate | Result |
|---|---|
| Static gates | **10/10** with `EXITCODE=0` (11 logged steps, all zero) |
| Clippy | `63` source warning locations, **0 new warnings** |
| Unit tests | shader `354/0`, gpu `505/0` (7 new), hle `183/0` |
| Translate (W32) | `26177/26177` programs, VS/PS `14259/14259`, CS `2763/2763`, MS `8694/8765` |
| Translate (W64) | CS `2761/2763` in this session (two TGSM limits are a known open item) |
| Translate (W32 + `VICTORY_DXR=1`) | CS `2763/2763`, MS `8694/8765`, `DXR-STATE 86 trace / 52 lifted / 8 pre-shrink / 34 software`; no regression |
| Translate (W32 + `VICTORY_PORT_CBV=1`) | `26177/26177`, VS/PS `14259/14259`, CS `2763/2763`, MS `8694/8765` - **no shader regression with the switch on** |
| `translate --linked` | **71/71** oversized mesh programs valid when linked to their matched pixel shader |
| Release build | `cargo build --release --locked` with `diagnostics` off; `victory_rtx.exe` SHA-256 verified as `0F0CDB904F177832CD9257941F434B61BCA3736339D0C7775101B04C27D4BC51` |
| Asset policy | `305 files ok`, `policy=0` |

## Live A/B (same scene and recorded inputs)

About 187 s per run, 135-141 s of gameplay, the same `VICTORY_KEYS` and scene window, the same final binary. Frames were captured from the game window with `PrintWindow(PW_RENDERFULLCONTENT)`; error counters were zero in every run.

| Run | Switches | Median FPS | 1% low | Median ms | p99 ms | VRAM counter | RAM WS / commit |
|---|---|---:|---:|---:|---:|---:|---|
| A baseline | both new switches off | `20.1` | `0.7` | `49.7` | `1523.6` | `67,358 MB` | `27.53 / 36.23 GB` |
| B `VICTORY_BAR_SMART_MB=512` | smart ReBAR only | `20.0` | `3.1` | `50.0` | `318.0` | `95,409 MB` | `30.77 / 40.52 GB` |
| C `VICTORY_PORT_CBV=1` | port 5 only | `19.3` | `3.0` | `51.7` | `338.3` | `94,841 MB` | `32.85 / 41.02 GB` |
| D stacked | ReBAR + port 5 + alias RT + readback pool + bury/land aside | `20.1` | `2.1` | `50.2` | `477.9` | `80,150 MB` | `30.95 / 39.34 GB` |
| A2 repeat baseline | both new switches off, same binary | `18.5` | `1.1` | `55.7` | `931.0` | `92,806 MB` | `29.18 / 37.21 GB` |

The A2 repeat shows a `18.5-20.1 FPS` baseline spread in the same scene window, so the B/C differences are inside run-to-run noise. The VRAM column is a cumulative upload counter, not instantaneous usage. The p99 values are dominated by where a loading spike falls in a given run; the A baseline's `1523.6 ms` and the lower values in the other runs are not a systematic improvement claim.

Activation evidence from the logs: `windows in card memory the CPU maps (VICTORY_BAR_SMART_MB): 4 of 512 MB in 2 windows; 0 moved in, 0 out ...` and `renderer port 5 (VICTORY_PORT_CBV=1) per frame: 0 tables' constant buffers read by the card in place ... copied as before: 1-2 not in place`. In this scene window the heat-driven moves and the in-place constant-buffer path did not trigger; the measured values therefore show no demonstrated gain for either switch. The stacked run stayed at the baseline median with no error.

**Decision:** both packages stay **opt-in and off by default**. ReBAR is neutral in the measured window with no visual artifact. Port 5 has a small median cost and its expected fill elimination did not trigger, so it is **not a candidate for a default**; the code is kept behind the switch with this evidence recorded. Neither package is reverted because no crash, surface drop or visual degradation was observed.

## Opt-in switches in this release

- `VICTORY_BAR_SMART_MB` - `0` (off) by default; `<MB>` enables cost-based placement, capped at 8192 MB by the module.
- `VICTORY_PORT_CBV` - **off** by default; `=1` enables the raw-byte constant-buffer path. It changes the shader cache key only while on.
- `VICTORY_ALIAS_RT`, `VICTORY_READBACK_POOL`, `VICTORY_BURY_ASIDE` and `VICTORY_LAND_ASIDE` remain opt-in and were used only in run D above.

Enabling a switch changes behaviour only when it is set; the default path is unchanged from v0.7.1. Full rationale: [docs/SWITCHES.md](https://github.com/lepotane/VIctory-leonida/blob/main/docs/SWITCHES.md).

## Known limits and NO-GO

- Default DXR remains **NO-GO**: `0x887A0006` device removal recurred at about `57 s` and `56.7 s`, including with the partial `NO_SLAB` workaround. The 13B-3 work did not touch the DXR code.
- 8 GB VRAM and AMD paths were not A/B validated in this session, so neither new package became a default.
- The baseline run's 150 s capture was a black frame while its 120 s capture was a normal close-up; the repeat baseline run was used to check that this is a transient scene/capture moment rather than a switch effect. No black geometry or missing surface was seen in the B/C/D captures. Static frames cannot prove the absence of single-frame flicker.
- High p99 during loading is still possible; see the A value above.
- Standalone MS stays at `8694/8765` by design; the 71 oversized programs validate only when linked. W64 CS has two known TGSM limits. `clippy` reports `63` baseline source warnings and no new ones.

## Scope note

This tag marks one verified snapshot. Later changes are added in separate commits to `main`; the tag represents a fixed point in time.

Unofficial and fan-made. No affiliation with the console manufacturer or the title publisher. No copyrighted files are hosted, linked or distributed.

README translations: [Turkish](https://github.com/lepotane/VIctory-leonida/blob/main/docs/README.tr.md) - [Chinese](https://github.com/lepotane/VIctory-leonida/blob/main/docs/README.zh.md) - [Russian](https://github.com/lepotane/VIctory-leonida/blob/main/docs/README.ru.md).
