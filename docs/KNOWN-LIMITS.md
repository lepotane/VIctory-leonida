# Known limits and NO-GO decisions

This document lists measured or recorded shortcomings without exaggeration. "NO-GO" means the feature is not enabled by default and current evidence does not make it safe to enable. Sources: wave reports and gate logs.

## 1. Default DXR — NO-GO

| Session | Result |
|---|---|
| Wave 10, `VICTORY_DXR=1` | `host GPU device removed` within `57.2 s`, `0x887A0006=1`, `ERROR=1` → the ≥120 s gate failed |
| Wave 10, `DXR + NO_SLAB` | `211.9 s` uninterrupted, `19.4 FPS / 53.1 ms`, `p99 178.4 ms`, 0 errors |
| Wave 11S.5, `LAND_ASIDE + NO_SLAB` | Same failure at `59.3 s`; the ~`57 s` signature repeated in three runs |
| Wave 12, `DXR + NO_SLAB` | `0x887A0006=1` at `56.7 s`, breadcrumb `0x887A0004` |
| Waves 11S.2b / 11S.3 / 11S.4 | Ported and unported binaries produced the same error class → not attributable to those ports |

`NO_SLAB` stabilized a long run in some sessions; its failure to do so in 11S.5 shows the issue is scenario/slab-lifecycle dependent. Until the root cause is established and the full switch matrix has been run, default DXR stays off. `NO_SLAB` is not a default either.

## 2. Shader validation counters

- Standalone `translate --validate` output stays at **MS `8694/8765`**. 71 oversized mesh shaders exceed the 32768-byte limit on their own.
- Those 71 programs pass `translate --linked <matched pixel shader> --validate` with **71/71** valid (`0 unmatched inputs`, 28672/21504/20480 bytes).
- W64 CS is `2761/2763`: 2 programs exceed TGSM `32772 > 32768`. This is a known open item, not a regression.
- Changing the counters with arbitrary pairings would be speculative and was not done.

## 3. Visual and scene gaps

- **Dark / low-light scenes:** night driving, dim interiors and dark corridors can still crush shadows and hide faces and geometry silhouettes. `VICTORY_AMBIENT_FLOOR=0.42`, `VICTORY_SHADOW_LIFT=0.20` and ambient passes give partial relief; tonemapping/auto-exposure curves and luminance-aware SSAO floors remain open research.
- **Distant shimmer and texture streaming:** foliage/building shimmer and brief texture lag on fast camera pans can occur.
- **Evidence limit:** three 1920×1080 screenshots were inspected manually in Wave 12; single-frame flicker cannot be proven from static frames. In-engine `VICTORY_CAPTURE` requires the `diagnostics` feature and was unavailable in the clean release build.

## 4. Performance and memory

- **Loading spikes:** p99 frame time is sensitive to loading moments. Wave 12 soak recorded `745.8 ms`, Wave 13B baseline `1316.0 ms`, Wave 13B.2 baseline A `1318.6 ms`, Wave 6 `6658.6 ms`. Median FPS is unaffected, but fluidity suffers. In the same 13B.2 scene window p99 fell to `279.0 ms` with `VICTORY_ALIAS_RT` and `381.2 ms` with alias plus `VICTORY_READBACK_POOL` + `BURY_ASIDE` + `LAND_ASIDE`; all four switches are opt-in.
- **Scene-window differences:** Wave 13A's `18.2 FPS` did not repeat in Wave 13B (`13.0 FPS` corrected baseline). This is attributed to scene/cache/thermal windows; no improvement is claimed.
- **VRAM measurement:** large MB values are cumulative upload counters, not instantaneous usage. The reliable instantaneous peak is `15280 MB` against a `15339 MB` budget on the 16 GB card. The VRAM saving from the texture cap was not directly proven. Wave 13B.2's `87059 → 80570 MB` counter drop is likewise not instantaneous VRAM; the alias path's `388 MB` is a virtual-address saving measured by its own statistics, not a peak-usage claim.
- **RAM:** 64 GB system RAM is recommended. Wave 12 recorded a `32.64 GB` working-set peak and `41.46 GB` commit; no leak sign.
- **13B-3 opt-ins:** `VICTORY_BAR_SMART_MB=512` was neutral (`20.1 → 20.0 FPS`) and its log showed `0 moved in, 0 out`; `VICTORY_PORT_CBV=1` measured `19.3 FPS` against a `20.1 FPS` baseline and its log showed `0 tables' constant buffers read by the card in place`. The A2 baseline repeat (`18.5 FPS`) puts both inside the run-to-run spread; no gain is claimed and neither switch is a default.
- **CPU bound:** submission preparation and copies dominate most sessions; `victory-submit` stays pinned to a physical core, and no new helper threads were added by default.
- **13B-4 Port RT:** `VICTORY_PORT_RT=1` printed its activation line in the B and D runs but all counters were `0.00`, so the `BEHIND_PLACED` path was never exercised in this scene. The switch stays opt-in and off by default; no default performance claim is made.
- **13B-4 CBV with port 1:** with `PORT_CONSTANTS=1` renderer port 1 placed one 185 MB region in place, but port 5 still logged `0 tables' constant buffers read by the card in place` (`1-2 not on 16 bytes`). The in-place CBV gain remains unproven on this hardware.
- **Cross-vendor coverage:** the typed-UAV format check (`B5G5R5A1_UNORM` on NVIDIA), the RDNA2 PCI-id relay default and the RDNA4 `getDimensions` reuse crash were verified by unit tests and gate counts, not by A/B on the affected cards; the A/B hardware was an RTX 4060 Ti.

## 5. Hardware coverage

- 8 GB VRAM and AMD were not broadly A/B validated in this session. `VICTORY_TEXTURE_MAX_SIZE`, `VICTORY_PORT_CONSTANTS`, `VICTORY_LIBRARY_*` and other memory switches therefore stay off or at their existing values. The 13B.2 alias-RT and readback-pool packages are **GO but opt-in** for the same reason: clean gates and a clean A/B on the 16 GB card are not evidence for another class. The 13B-3 ReBAR and port-5 packages are also opt-in and off by default; port 5 is additionally **NO-GO for a default** because its expected fill elimination did not trigger and a small median cost was recorded. The 13B-4 Port RT package is opt-in and off by default for the same reason plus its zero counters; the cross-vendor shields are default-active safety guards, not performance claims.
- The Wave64 `CS 2761/2763` gap concerns a 32-lane decal collector; related ports were reverted twice.
- Upscaler/frame-generation paths for other GPUs (e.g. RTX 20/30 series, RDNA) were inactive in this SDR environment and could not be measured. This is recorded as lack of evidence, not as a licensing or interest reason.

## 6. Stability and tooling

- The first launch can occasionally exit before D3D12 initialization; relaunching normally succeeds.
- `clippy --workspace --all-targets` exits 0 but reports **63 source warning locations** (dead-code, `dropping_copy_types`, `manual_is_multiple_of`). No new warnings were added in 13B.2 or 13B-3; a separate cleanup round is needed.
- Two timing-sensitive `watch.rs` tests can stall under parallel load; Wave 13B obtained `492/0` on the third full run and Wave 13B.2 obtained `498/0` after a repeat, neither round touching that file.
- PowerShell 5.1 case-insensitive `-match` could not catch the `I` in `VICTORY_*`, so the first four Wave 13A runs did not apply the switches; the harness was fixed to `-cmatch` and the runs repeated. A similar trap remains in `w6-live-test.ps1`.
- `Select-String -InputObject` does not count lines in an array, so older harnesses could report a misleading `ERROR=0`; the new harness counts line by line.

## 6.1 Wave 13C-1 measurement limits

- The 10x figure is the per-shader lowering work on the upstream `39f0` case; a whole `translate --validate` run is dominated by container walking and only improved from `68.12/67.66 s` to `62.95/63.58 s` here. The isolated shader with an empty cache went from `14.97 s` to `12.33 s`, about 12 s of which is the container walk.
- Wave64 `VICTORY_WAVE_FOLDED` folding does not exist in this tree, so the upstream empty-cache foliage fold-order fix (`05d1c564`) was not applicable. Static cold-cache captures showed no visible foliage artifact, but a single frame cannot prove the absence of one-frame flicker.
- The stacked opt-in run measured `19.7 FPS / 50.8 ms` with zero errors, but the same set measured `19.7 FPS` in Wave 13B-4 and `PORT_RT` (counters `0.00`) and smart ReBAR (`0 moved`) did not trigger in this scene. None of those switches was promoted to a default.
- `VICTORY_ALIAS_RT` stays off by default; the depth-twin fix only applies when it is enabled. `VICTORY_WAVE_WIDE=last` covers a single console wave per group; the upstream multi-wave half-meet form is not present here.

## 7. Out of scope

- No launcher, downloadable package, executable or proprietary asset exists in this repository. The user supplies their own files and working environment.
- This is source code and documentation only; a release tag is a source snapshot, not a binary distribution.

README translations: [Türkçe](README.tr.md) · [中文](README.zh.md) · [Русский](README.ru.md).
