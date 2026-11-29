# Validation and measurement records

This document lists the gates that were run and the **real** results recorded in the wave reports. The goal is an accurate, reproducible snapshot, not promotional numbers. Sources: this project's local wave reports (`reports/wave-logs/dalga-06.md … dalga-13b.md`) and gate logs. FPS or similar claims from other projects' READMEs and commit messages are never used as measurements here.

## 1. Test conditions

| Item | Value |
|---|---|
| CPU | AMD Ryzen 9 9950X3D (16C / 32T) |
| GPU | GeForce RTX 4060 Ti 16 GB, driver `621.40` |
| RAM | 64 GB |
| OS | Windows 11 x64 |
| Profile | Series-S, 1920×1080 SDR |
| Runs | At least 120 s; main soak 361.8 s; world windows separated by `draws/frame ≥ 500/1000` |
| Telemetry | 5-second fps lines; median FPS, 1% low, median ms, p99 ms; cumulative upload counter |
| Submission | `victory-submit` pinned to a physical core (`VICTORY_SUBMIT_CORE`) |

**Warning:** large MB values labelled "VRAM peak" ("uploaded so far") are **cumulative upload counters**, not instantaneous memory usage. Reliable instantaneous records: baseline budget `15339 MB`, diag peak `14920 MB`, release peak `15280 MB` on the 16 GB card. Simultaneous VRAM/RAM peaks were read only in the Wave 12 soak, as RAM working set and commit.

Sessions on different days were not repeated in the same scene window, so FPS series must not be read as a continuous progression. Wave 13A's `18.2 FPS` did not repeat in Wave 13B (corrected baseline `13.0 FPS`); this is documented as a sampling-window difference, not an improvement claim.

## 2. Static gates

Ten gates were run at the end of each wave, with **10/10 `EXITCODE=0`**:

```text
cargo clippy --workspace --all-targets
cargo test -p victory-shader --lib
cargo test -p victory-gpu --lib
cargo test -p victory-hle --lib
VICTORY_HOST_WAVE=32 translate --validate
VICTORY_HOST_WAVE=64 translate --validate
VICTORY_HOST_WAVE=32 VICTORY_DXR=1 translate --validate
VICTORY_HOST_WAVE=32 VICTORY_PORT_CBV=1 translate --validate
VICTORY_HOST_WAVE=32 VICTORY_PORT_RT=1 translate --validate   # opt-in submit path, no shader-table change
translate --linked <71 pairs> --validate
cargo build --release --locked        # diagnostics off
cargo xtask policy
```

In PowerShell, set the environment variable like this:

```powershell
$env:VICTORY_HOST_WAVE = '32'
cargo run -p victory -- translate --validate
```

### Latest unit-test counts

| Wave | shader | gpu | hle | policy | Clippy |
|---|---:|---:|---:|---|---|
| 6 | `349/0` (6 ignored) | `470/0` | `183/0` | 291 files, 0 | 71 warnings (baseline) |
| 8 | `349/0` | `472/0` | `183/0` | 291, 0 | 71 |
| 9 | `350/0` | `472/0` | `183/0` | 291, 0 | 71 |
| 10 | `350/0` | `472/0` | `183/0` | 291, 0 | 71 |
| 11S.2b | `353/0` | `474/0` | `183/0` | — | 71 |
| 12 | `353/0` | `474/0` | `183/0` | 291, 0 | 71 |
| 13A | `353/0` | `488/0` | `183/0` | 292, 0 | 70 |
| 13B | `353/0` | `492/0` | `183/0` | 292, 0 | 63 locations / 71 raw lines |
| 13B.2 | `353/0` | `498/0` (6 new) | `183/0` | 301, 0 | 63 source warnings (0 new) |
| 13B.3 | `354/0` | `505/0` (7 new) | `183/0` | 305, 0 | 63 source warnings (0 new) |

In Wave 13B, two timing-sensitive tests in `watch.rs` stalled once each under parallel load; run individually and in the third full run the result was `492/0`. The file was not touched in that round, so this was not counted as a regression. Wave 13B.2 added 6 gpu tests (2 alias-RT, 4 readback-pool); the same `watch.rs` timing tests flaked twice under parallel load, and the final gate was `498/0`. The clippy set stayed identical to the 13B baseline: **63 source warning locations, 0 new warnings** from the new files. Wave 13B.3 added seven gpu tests (six ReBAR placement tests and one port-5 alignment test) and one shader dispatch test; the same clippy set and counters were preserved.

### Translate counters (preserved in every round)

| Gate | Result |
|---|---|
| W32 programs | `26177/26177`, resources `26177/26177` |
| W32 VS/PS | `14259/14259` |
| W32 CS | `2763/2763` |
| W64 CS | `2761/2763` — 2 × TGSM `32772 > 32768` (known) |
| MS standalone | `8694/8765` — 71 oversized programs |
| `translate --linked` | **71/71 pairs within 32768 bytes and valid**, `0 unmatched inputs` |
| DXR state | `DXR-STATE 86 trace / 52 lifted / 8 pre-shrink / 34 software` |
| W32 with `VICTORY_PORT_CBV=1` | same counters as W32 (`26177/26177`, VS/PS `14259/14259`, CS `2763/2763`, MS `8694/8765`); no regression |

`8694/8765` is not a defect but a measurement definition: those 71 programs validate only when linked. W32/W64/W32+DXR counters showed no regression in 13A, 13B or 13B.2 (in 13B.2 W64 CS was `2763/2763` in this session).

## 3. Live measurements (wave by wave)

Rows below are transcribed from the reports. The 1% low and p99 values are strongly affected by loading spikes.

| Session | Duration / gameplay | Median FPS | 1% low | Median ms | p99 ms | Cumulative upload / VRAM counter | Errors |
|---|---|---:|---:|---:|---:|---|---|
| Wave 6 | `211.9 s` | `15.7` (settled `~20.2`) | `0.2` | `65.3` | `6658.6` | `83558 MB` | 0 |
| Wave 8 A (off) | `211.8 s` | `11.4` | `0.5` | `88.7` | `1914.2` | `77276 MB` | 0 |
| Wave 8 B2 (`cap=2048`) | `211.8 s` | `12.9` | `2.7` | `77.5` | `373.4` | `93058 MB` | 0 |
| Wave 9 A (baseline) | `211.3 s` | `16.6` | `1.5` | `60.2` | `677.1` | `74229 MB` | 0 |
| Wave 9 B (ported) | `211.4 s` | `14.8` | `1.6` | `67.8` | `644.1` | `90117 MB` | 0 |
| Wave 10 SDR | `211.9 s` | `11.3` | `1.4` | `88.9` | `731.8` | `79523 MB` | 0 |
| Wave 10 DXR + `NO_SLAB` | `211.9 s` | `19.4` | `5.6` | `53.1` | `178.4` | `85753 MB` | 0 |
| Wave 10 default DXR | `57.2 s` (early exit) | — | — | — | — | — | `0x887A0006=1` |
| Wave 11 | `211.8 s` | `13.2` | `0.3` | `82.5` | `3801.9` | `76442 MB` | 0 |
| 11S.1 off / on | `~211 s × 2` | `14.6 → 14.9` | — | `68.5 → 67.1` | — | — | 0 |
| 11S.2b A (baseline) | `145.6 s` | `21.0` | `0.4` | `48.1` | `2256.8` | VRAM `30031 MB` | 0 |
| 11S.2b B (warm) | `145.6 s` | `20.9` | `4.8` | `47.8` | `209.4` | VRAM `43014 MB` | 0 |
| 11S.3 off / on | `~212 s × 2` | `14.1 → 14.2` | — | `71.1 → 70.3` | — | — | 0 |
| 11S.4 off / on | `~212 s × 4` | `11.4 / 11.8 → 19.4` | — | — | — | — | 0 |
| 11S.5 off / on | `~213 s × 4` | `15.3 → 16.0` | — | `65.2 → 62.6` | `915.6` (on) | — | 0 (SDR), DXR 3/3 errors |

The 11S.2b cold-cache B run (`20.4 FPS`, `p99 9771.3 ms`) shared CPU load with another concurrent verification process, so it was excluded from comparison and used only as a stability proof.

### Wave 12 — 300 s soak

- Total `361.8 s`, uninterrupted world/gameplay window **312 s**, 69 FPS samples.
- Median **15.3 FPS**, 1% low `1.3`, median **65.5 ms**, p99 **745.8 ms**.
- RAM working-set peak **32.64 GB**, private/commit peak **41.46 GB**; the curve flattened after loading, no leak sign.
- Cumulative upload counter `107776 MB` (not instantaneous VRAM).
- `0x887A0006 / DEVICE_REMOVED / panicked / first-chance / ERROR = 0`; `victory-submit` pinning confirmed in the log.
- Three 1920×1080 screenshots inspected manually: face/skin, leaves, water and sky clean; single-frame flicker cannot be proven from static frames.

Short cross-profile runs: `1440p` `70.8 s / 30.0 FPS`, simulated 8 GB `70.7 s / 29.7 FPS`, HDR `71.3 s / 30.0 FPS` — mostly menu/warm-up windows, not comparable to long gameplay. DXR ended at `56.7 s`.

### Wave 13A / 13B

Wave 13A main runs (180 s, 126–135 s gameplay):

| Run | Median FPS | Median ms | p99 ms | Decision |
|---|---:|---:|---:|---|
| A (13A.4 opt-out) | `19.8` | `52.1` | `1291.6` | reference |
| A2 (repeat, all ports off) | `18.2` | `55.2` | `392.2` | not a regression, window difference |
| B (guard+journal+watch_apart) | `14.2` | `70.5` | `11339.3` | NO-GO |
| C (B + bury + land) | `13.3` | `75.7` | `477.0` | — |
| D (C + port_constants) | `12.7` | `81.2` | `430.3` | — |
| E (ports only) | `12.9` | `77.6` | `492.4` | drop is from ports, not library |
| F (`PORT_GUARD` only) | `12.3` | `81.7` | `265.0` | NO-GO |
| G (`PORT_JOURNAL` only) | `13.0` | `78.2` | `380.5` | NO-GO |
| H (`WATCH_APART` only) | `1.0` | `1024.1` | `1390.1` | disastrous → clean revert |
| I (13A.4 default) | `12.9` | `78.5` | `130.7` | p99 gain, median cost |
| J (`KEEP_MB=0`) | `13.1` | `76.5` | `520.6` | p99 sensitive to compaction |

Wave 13B isolation runs (150 s, 98–101 s gameplay): all off `14.8 FPS / 69.0 ms / p99 340.6`; `BATCH` only `14.9 / 67.5 / 276.3`; `STORE_LATER` only `13.7 / 72.9 / 209.1`; size-based `SAVE_S` only `13.6 / 78.4 / 234.9`. Result: `BATCH` stays on, `STORE_LATER` off by default, `SAVE_S` default `20 s`.

Wave 13B live A/B (185 s):

| Run | Median FPS | 1% low | Median ms | p99 ms | VRAM counter | RAM WS / commit |
|---|---:|---:|---:|---:|---:|---|
| 0 baseline | `13.0` | `0.8` | `77.8` | `1316.0` | `78786 MB` | `27.54 / 37.52 GB` |
| 1 bury+land | `13.0` | `3.6` | `77.1` | `276.3` | `87307 MB` | `26.59 / 36.83 GB` |
| 2 13B.1+pressure | `12.9` | `3.8` | `77.4` | `266.0` | `79219 MB` | `26.85 / 36.46 GB` |
| 4 simulated 8 GB | `20.5` | `5.0` | `48.9` | `200.5` | `40573 MB` | `25.75 / 33.57 GB` |

Run 1 has a neutral median, a clear p99 improvement (`1316 → 276 ms`) and a worse 1% low (`0.8 → 3.6`): mixed result, kept opt-in. Run 4 was measured in a different task window ("Follow the plane"), so `20.5 FPS` is not comparable to the other rows. Error counters were `0/0/0/0/0` in all four runs.

### Wave 13B.2 - transient RT aliasing and readback pool (opt-in)

Two more opt-in packages: `VICTORY_ALIAS_RT` (physical-page transient render-target aliasing with lazy depth-UAV twins, `Based-on: trustno1-VIctory-NVIDIA@6ba7fa8`) and `VICTORY_READBACK_POOL` (D3D12 texture readback buffer pool, `Based-on: DoubleGhosty-cool_fox@67028e2`). Both are off by default; the off path keeps committed resources, eager twins and exact-size readback.

All ten static gates finished with `EXITCODE=0`: clippy with **63 source warning locations and 0 new warnings**; shader `353/0`, gpu `498/0` (6 new tests: 2 alias-RT, 4 readback-pool), hle `183/0`; W32, W64 and W32+DXR translate with zero counter regression; `translate --linked` **71/71**; release build with `diagnostics` off, `victory_rtx.exe` SHA-256 verified as `6E62EF...5909`; `cargo xtask policy` **301 files ok, 0 violations**.

Live A/B used the same `VICTORY_KEYS`, the same scene window and the same final binary for about 187 s (135-141 s gameplay). Frames were captured from the game window with `PrintWindow(PW_RENDERFULLCONTENT)`; error counters were zero and the captures were visually clean.

| Run | Switches | Median FPS | 1% low | Median ms | p99 ms | VRAM counter | RAM WS / commit |
|---|---|---:|---:|---:|---:|---:|---|
| A baseline | both off | `19.4` | `0.8` | `51.5` | `1318.6` | `87,059 MB` | `30.65 / 37.43 GB` |
| B `VICTORY_ALIAS_RT=1` | alias only | `19.6` | `0.3` | `51.0` | `279.0` | `86,684 MB` | `30.86 / 40.22 GB` |
| C alias + `VICTORY_READBACK_POOL=1` + `BURY_ASIDE` + `LAND_ASIDE` | all four on | `19.4` | `2.6` | `51.6` | `381.2` | `80,570 MB` | `31.25 / 39.24 GB` |

The first B run showed `17.8 FPS`; repeating the same binary and scene gave `19.6 FPS`, so that single low reading is noise rather than a systematic aliasing regression. C held the median at the baseline while p99 improved from `1318.6` to `381.2 ms`. Hardware evidence: `alias_rt: ... aliased_rts=300 ... saved_mb=388` (300 real aliased RTs, 388 MB virtual saving on Tier-2/tiled-tier-4), and `created=72 reused=5707` readbacks with allocation time dropping from roughly `2.43 s` to `19.5 ms`. The VRAM column is a cumulative upload counter, not instantaneous usage. Both packages are **GO, opt-in**: no systematic median regression and no visual artifacts, but no default change without evidence on other hardware classes.

### Wave 13B.3 - smart ReBAR placement and renderer port 5 (opt-in)

Two focused packages: `VICTORY_BAR_SMART_MB=<MB>` (cost-based GDDR6 window placement, `Based-on: brothernog-rota@a76bfa5c` and `dd499d65`) and `VICTORY_PORT_CBV=1` (constant buffers read as raw bytes, `Based-on: DoubleGhosty-cool_fox@fad4e53` and `c7fff54`). Both are off by default; with the switch unset the old placement and copy paths run unchanged. The port-5 cache key is added only while the switch is on, so default runs keep their cache key.

All ten gates finished with `EXITCODE=0` (11 logged steps): clippy with **63 source warning locations and 0 new warnings**; shader `354/0`, gpu `505/0` (7 new tests), hle `183/0`; W32, W64, W32+DXR and **W32+`VICTORY_PORT_CBV=1`** translate with zero counter regression; `translate --linked` **71/71**; release build with `diagnostics` off, `victory_rtx.exe` SHA-256 verified as `0F0CDB...4BC51`; `cargo xtask policy` **305 files ok, 0 violations**.

Live A/B used the same `VICTORY_KEYS`, scene window and final binary, about 187 s (135-141 s gameplay), with HWND-only `PrintWindow(PW_RENDERFULLCONTENT)` captures at 120 s and 150 s. Error counters were zero in every run.

| Run | Switches | Median FPS | 1% low | Median ms | p99 ms | VRAM counter | RAM WS / commit |
|---|---|---:|---:|---:|---:|---:|---|
| A baseline | both off | `20.1` | `0.7` | `49.7` | `1523.6` | `67,358 MB` | `27.53 / 36.23 GB` |
| B `VICTORY_BAR_SMART_MB=512` | ReBAR only | `20.0` | `3.1` | `50.0` | `318.0` | `95,409 MB` | `30.77 / 40.52 GB` |
| C `VICTORY_PORT_CBV=1` | port 5 only | `19.3` | `3.0` | `51.7` | `338.3` | `94,841 MB` | `32.85 / 41.02 GB` |
| D stacked | ReBAR + port 5 + alias RT + readback pool + bury/land aside | `20.1` | `2.1` | `50.2` | `477.9` | `80,150 MB` | `30.95 / 39.34 GB` |
| A2 repeat baseline | both off | `18.5` | `1.1` | `55.7` | `931.0` | `92,806 MB` | `29.18 / 37.21 GB` |

The A2 repeat gives a `18.5-20.1 FPS` baseline spread, so the B/C differences are within run-to-run noise. Activation evidence: `windows in card memory the CPU maps (VICTORY_BAR_SMART_MB): 4 of 512 MB in 2 windows; 0 moved in, 0 out ...` and `renderer port 5 (VICTORY_PORT_CBV=1) per frame: 0 tables' constant buffers read by the card in place ... copied as before: 1-2 not in place`. In this scene the heat-driven moves and the in-place CBV path did not trigger; no demonstrated gain can be claimed. The first A 150 s capture was a single black frame during a scene transition; the A2 repeat and all B/C/D captures showed normal geometry (faces, ground, plane, building surfaces), with no drop or black geometry attributable to the switches. Both packages stay **opt-in, off by default**; port 5 is **NO-GO for a default** because of the small median cost and the missing in-place evidence.

### Wave 13B.4 - renderer port RT and universal cross-vendor shields (opt-in / default guards)

Two packages: `VICTORY_PORT_RT=1` (off by default; `Based-on: avatarmanz-VIctory-7900XTX@84917c34`, `@014d52de`, `DoubleGhosty-cool_fox@f2e5852`) and always-on safety shields (`VIctory-upstream@ea488a9f`, `@e815cef2`, `@842b0cb7`, `Belobug-VIctory-AMD@4eb6cfdf`, `DoubleGhosty-cool_fox@a8850a8`, `@79b07f21`, `@d07db0f`, `ruff-lab@d23d4dca`, `mavis140-mavis-9070xt@2cb49bc9`). The depth-bounds transfer was already present and is covered by its existing unit test; `alias_source` (`219878a0`) was not applicable. All earlier switches are preserved.

All ten gates finished with `EXITCODE=0`: clippy with **0 new warnings** (one transient `from_*` warning removed), shader `356/0`, gpu `511/0` (single-thread run after a known `watch.rs` timing flake in the parallel run), hle `183/0`; W32, W64, W32+DXR and W32+`VICTORY_PORT_CBV=1` translate with zero counter regression; `translate --linked` **71/71**; release build with `diagnostics` off and `victory_rtx.exe` SHA-256 `FD5AFB8BDB75EEFD49A5F16D3DE8D27C5108E7D7CC377831C9056BBA1C5155B5`; `cargo xtask policy` **308 files ok, 0 violations**.

Live A/B used the same `VICTORY_KEYS`, scene window and final binary, about 187 s (127-137 s gameplay), with HWND-only `PrintWindow(PW_RENDERFULLCONTENT)` captures at 120 s and 150 s. Error counters were zero in every run.

| Run | Switches | Median FPS | 1% low | Median ms | p99 ms | CBV in-place tables | Visual |
|---|---|---:|---:|---:|---:|---:|---|
| A baseline | shields active, Port RT off | `15.2` | `1.0` | `71.8` | `1020.2` | - | clean face / cabin |
| B `VICTORY_PORT_RT=1` | Port RT only | `17.1` | `3.4` | `58.6` | `291.3` | - | clean face / plane / trees |
| C `VICTORY_PORT_CONSTANTS=1` + `VICTORY_PORT_CBV=1` | port 1 in place, port 5 on | `16.7` | `5.7` | `61.0` | `176.6` | `0` | clean face / plane / cabin, no surface drop |
| D stacked | Port RT + 13B-2 set + smart ReBAR | `19.7` | `5.9` | `50.7` | `169.8` | - | clean face / plane / trees |

Activation evidence: `renderer port RT (VICTORY_PORT_RT=1) per frame: ... 0.00 let through by the order, 0.00 cut behind the copy, 0.00 left to wait ... 0.0 fills ...` in both B and D, so the `BEHIND_PLACED` path never triggered in this scene. Run C logged `renderer port 1 (VICTORY_PORT_CONSTANTS=1): 1 regions ... 185 MB ... 1 title buffers and windows placed in them` and `renderer port 5 (VICTORY_PORT_CBV=1) per frame: 0 tables' constant buffers read by the card in place ... 1-2 not on 16 bytes`, so the in-place CBV counter stayed at zero even with port 1 active. The median difference between A and B is therefore not evidence for the switch. Port RT stays **opt-in and off by default** (NO-GO for a default); the shields are **GO as default safety guards** with no crash, surface drop or visual artifact. Default DXR remains NO-GO and the DXR code was not touched.

### Wave 13C-1 - 10x lowering, translator v7/v8, digest wave controls and memory guards

Two focused packages from `DoubleGhosty-cool_fox@6ec6bb8` and `trustno1-VIctory-NVIDIA@716a0c99`. The lowering index (`6f633e4`) builds `read_as_number` and `computed_with` lookup tables once per program; per-DXBC-digest wave switches (`01dd4837`) and exact float rewrites (`92bbd73`, `059d401`) are opt-in and cache-keyed; relay/OOM/rename guards are default active. On the memory side `1b4b6cd4` restores pressure-only idle trimming, scratch release at landing and fetch peak shrinking, `d7c2d8a7` reserves 393,216 dynamic slots on capped heaps, and `4ffb47bb` creates alias-RT depth twins before the first sync. The upstream `05d1c564` fold-order fix is **not applicable**: this tree has no wave64 folding subsystem. `VICTORY_ALIAS_RT` remains opt-in and off by default.

All ten gates finished with `EXITCODE=0`: clippy with **0 new warnings** (71 warning lines vs 72 before), shader `367/0` (+11), gpu `523/0` (+12), hle `183/0`; W32, W64, W32+DXR and W32+`VICTORY_PORT_CBV=1` translate with zero counter regression (`14259/14259` VS/PS, `2763/2763` CS, `8694/8765` MS; W64 CS `2761/2763` known limits); `translate --linked` **71/71**; release build with diagnostics off and `victory.exe`/`victory_rtx.exe` SHA-256 `365CA3F8F6826CFE3B31C2BB1F945F6C695C459223CD83A773A16E7E7E42AD74`; `cargo xtask policy` **313 files ok, 0 violations**.

Warm paired `translate --validate` timing: baseline `68.12 s / 67.66 s`, Wave 13C-1 `62.95 s / 63.58 s` (about 6-8 % on the whole run, which is dominated by container walking). The isolated `39f0e9ae` shader with an empty cache went from `14.97 s` to `12.33 s`, most of which is the container walk.

Live A/B used the same `VICTORY_KEYS`, scene window and binary, about 187 s (132-135 s gameplay), with HWND-only captures at 120 s and 150 s. Error counters were zero in every run.

| Run | Switches | Median FPS | 1% low | Median ms | p99 ms | RAM WS / commit | Visual |
|---|---|---:|---:|---:|---:|---:|---|
| A default SDR | 13C-1 defaults, alias off | `14.2` | `0.7` | `70.4` | `1382.7` | `33.2 / 41.76 GB` | clean face / cabin |
| B stacked | `ALIAS_RT`, `READBACK_POOL`, `BURY_ASIDE`, `LAND_ASIDE`, `BAR_SMART_MB=512`, `PORT_RT` | `19.7` | `3.3` | `50.8` | `306.3` | `31.98 / 41.35 GB` | clean face / plane / trees / grass, 0 block artifacts |
| C cold-cache smoke | empty `VICTORY_CACHE_DIR`, 80 s | `30` (14 samples) | `0.4` | `152` | `2629.8` | `23.73 / 30.15 GB` | no capture below the 120 s threshold |
| C2 cold-cache shot | same empty cache, 150 s | `20.5` | `0.1` | `48.7` | `6982.3` | `25.09 / 33.06 GB` | clean face / car interior / foliage through window |

Run B shows no regression or visual degradation, but the stacked set already produced `19.7 FPS` in Wave 13B-4, and `PORT_RT` again logged `0.00` counters while smart ReBAR logged `0 moved in, 0 out`; no new default is justified. A single static cold-cache frame cannot prove the absence of one-frame foliage flicker, so the upstream fold-order fix is reported as **not applicable** rather than claimed as verified. `VICTORY_ALIAS_RT` stays opt-in and off by default; default DXR remains NO-GO.

## 4. Measurements not performed

The following were not proven, so they did not change any default:

- The full DXR switch matrix (10 switches) was not run; isolated clean runs did not overturn the NO-GO decision.
- No broad A/B on 8 GB VRAM or AMD hardware was performed.
- Simultaneous VRAM peak reading and in-engine `VICTORY_CAPTURE` are unavailable in a clean release build; screenshots were taken at OS level.
- No source match/evidence was found for the rest of 13B.4; no speculative code was left behind. Waves 13B.2 and 13B.3 are the exceptions: their packages were adapted line by line from named upstream commits and are documented above.
- The heat-driven window migration and the in-place constant-buffer path did not trigger in the measured scene, so their benefit is unproven even though the code and unit tests pass.

This document is not a standalone executable test report; raw log paths are listed in the corresponding wave reports.

README translations: [Türkçe](README.tr.md) · [中文](README.zh.md) · [Русский](README.ru.md).
