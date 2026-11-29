# v0.7.4 — Wave 13C-1 validation snapshot

Source-only release. No executable, archive or game content is attached (`assets: []`).

## What changed

- **Shader translation:** the lowering's value-to-readers and read-as-number tables are built once per program instead of being rescanned per lookup, removing most of the lowering cost on the slow shaders (the upstream `39f0` case: about 25 s to 2.6 s of translation). Whole `translate --validate` runs here are dominated by container walking and improved from `68.12 s / 67.66 s` (baseline) to `62.95 s / 63.58 s` (warm paired runs).
- **Translator v7/v8:** per-DXBC-digest wave form controls (`VICTORY_WAVE_STRICT_DIGESTS`, `VICTORY_WAVE_NOLOCAL_DIGESTS`, `VICTORY_WAVE_IDIOM_FIRST`, all off by default and cache-keyed while set), digest diagnostics under `VICTORY_WAVE_WHY`, opt-in `VICTORY_WAVE_WIDE=last`, exact float max/min/median rewrites (`VICTORY_MINMAX_NONZERO`, `VICTORY_MED3_CLAMP`) and two-computed-term address lowering. `TRANSLATOR_VERSION` is 8 and is part of the cache key beside the translator source hash.
- **Safety:** an empty relay line no longer waits forever, a small fetch allocation failure no longer ends the process, an out-of-memory pipeline-library save is deferred, and loader/cache publication rename races are handled. Under pressure, idle host lists beyond a warm reserve are trimmed, landed lists release scratch early and oversized fetch buffers shrink after two quiet seconds. Capped hosts reserve 393,216 dynamic descriptor slots. The alias-RT depth twin is created at the first question to avoid stale-sync block artifacts; `VICTORY_ALIAS_RT` stays opt-in and off by default.
- **Not applicable:** the upstream `05d1c564` fold-order foliage fix needs a wave64 folding subsystem that does not exist in this tree; the cold-cache smoke run checks foliage visually instead. The upstream multi-wave half-meet form and the 899-line memory benchmark harness were likewise not ported.

## Validation

| Gate | Result |
|---|---|
| `cargo clippy --workspace --all-targets` | exit 0, **0 new warnings** (71 warning lines vs 72 before) |
| `cargo test -p victory-shader --lib` | **367 passed / 0 failed / 7 ignored** |
| `cargo test -p victory-gpu --lib` | **523 passed / 0 failed / 34 ignored** |
| `cargo test -p victory-hle --lib` | **183 passed / 0 failed / 2 ignored** |
| `VICTORY_HOST_WAVE=32 translate --validate` | VS/PS `14259/14259`, CS `2763/2763`, MS `8694/8765`; 0 regression |
| `VICTORY_HOST_WAVE=64 translate --validate` | CS `2761/2763` (known TGSM limits); 0 new regression |
| `VICTORY_HOST_WAVE=32 VICTORY_DXR=1 translate --validate` | CS `2763/2763`, MS `8694/8765`; DXR code untouched |
| `VICTORY_HOST_WAVE=32 VICTORY_PORT_CBV=1 translate --validate` | 0 regression |
| `translate --linked` (71 pairs) | **71/71 valid**, 0 unmatched inputs |
| Release build + `victory.exe`/`victory_rtx.exe` SHA-256 | `365CA3F8F6826CFE3B31C2BB1F945F6C695C459223CD83A773A16E7E7E42AD74` |
| `cargo xtask policy` | **313 files / 0 violations** |

## Live A/B (same scene window and recorded inputs, HWND-only captures)

| Run | Switches | Duration / gameplay | Median FPS | 1% low | Median ms | p99 ms |
|---|---|---:|---:|---:|---:|---:|
| A default SDR | 13C-1 defaults, alias off | 188.8 s / 132 s | `14.2` | `0.7` | `70.4` | `1382.7` |
| B stacked opt-in | `ALIAS_RT`, `READBACK_POOL`, `BURY_ASIDE`, `LAND_ASIDE`, `BAR_SMART_MB=512`, `PORT_RT` | 188.6 s / 135 s | `19.7` | `3.3` | `50.8` | `306.3` |
| C cold-cache smoke | empty cache, 80 s | 81.6 s / 29 s | `30` (14 samples) | `0.4` | `152` | `2629.8` |
| C2 cold-cache shot | empty cache, 150 s | 150.8 s / 90 s | `20.5` | `0.1` | `48.7` | `6982.3` |

All runs: zero device-removal, panic, first-chance or error lines; `FINAL_GAME_GONE=True`. Captures were taken only with `PrintWindow(PW_RENDERFULLCONTENT=2)` from the game window at 1920×1080; faces, foliage, grass, water and sky showed no block artifacts, surface drops or black geometry.

## Go / No-Go

The lowering index and the default-active safety guards are **GO**. Exact float rewrites, the digest wave switches, `VICTORY_WAVE_WIDE=last`, alias RT and the lazy-twin opt-out are **GO only behind their switches, off by default**. The stacked run showed no regression but no attributable new gain either, so no switch was promoted. The fold-order foliage fix is **N/A** on this tree (no folding subsystem); default DXR remains **NO-GO**.

Default DXR remains **NO-GO** (`0x887A0006` in earlier isolated runs); the DXR code was not changed in this wave. All measurements are self-reported on one RTX 4060 Ti 16 GB machine; 8 GB VRAM and AMD paths were not measured.

Source credits and `Based-on:` trails are in `LEGAL.md` and the individual commit messages.
