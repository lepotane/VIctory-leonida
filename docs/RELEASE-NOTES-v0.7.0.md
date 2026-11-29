# v0.7.0 â€” Snapshot release

This tag is a source snapshot. It contains no executable or downloadable package; only the source code and documentation in git history. The user supplies their own legally obtained console build; no title files, keys, textures or binaries are present in this repository.

## What is in this snapshot

- Windows 11 x64 PE loading, HLE runtime, D3D12 translation and DXIL shader recompilation.
- Nine platform crates plus a CLI and `xtask`, with a mandatory zero-asset check (`cargo xtask policy`).
- English README plus Turkish, Chinese and Russian translations under `docs/`, and architecture/validation/switch/limit documents.
- Every experimental improvement is behind a `VICTORY_*` switch; safe defaults are preserved. The two GPU commits from this round (texture readback buffer pool, transient RT aliasing) are opt-in and have no live A/B evidence yet.

## Validation summary

Hardware: Ryzen 9 9950X3D + RTX 4060 Ti 16 GB (`621.40`) + 64 GB RAM, Windows 11 x64. Profile: Series-S, 1920Ã—1080 SDR. All numbers come from this project's own wave logs; claims from other projects are not used as measurements.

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
- Wave 13B corrected baseline: `186.3 s` / `128 s` gameplay, **13.0 FPS**, **77.8 ms**, p99 **1316.0 ms**; with two opt-in switches p99 **276.3 ms** and unchanged median â†’ kept opt-in.
- Wave 13A library p99 improvement: **392.2 â†’ 130.7 ms**; because the median cost existed, `STORE_LATER` was removed from defaults.
- In Wave 13A, `WATCH_APART` alone produced **1.0 FPS / 1024.1 ms** and was cleanly reverted.

## Known limits

- Default DXR is **NO-GO**: device removal `0x887A0006` recurred at about `57 s` and `56.7 s`, including with the partial `NO_SLAB` workaround.
- Dark and low-light scenes, high p99 during loading, two TGSM limits in W64, and no broad A/B on 8 GB VRAM or AMD remain open.
- `clippy` reports `71` baseline warnings (no new ones); a couple of timing-sensitive gpu tests can flake under parallel load.
- Cumulative upload counters are not instantaneous VRAM usage; the reliable instantaneous peak is `15280 / 15339 MB`.

## Scope note

This tag marks one verified snapshot. If parallel work continues, later changes are added in separate commits to `main` and this note is not revised; the tag therefore represents a single fixed point.

Unofficial and fan-made. No affiliation with the console manufacturer or the title publisher. No copyrighted files are hosted, linked or distributed.

README translations: [TÃ¼rkÃ§e](README.tr.md) Â· [ä¸­æ–‡](README.zh.md) Â· [Ğ ÑƒÑÑĞºĞ¸Ğ¹](README.ru.md).
