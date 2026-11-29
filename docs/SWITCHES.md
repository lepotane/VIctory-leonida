# Switches and default policy

## Principle

In this project "default" means proven safety. An optimization becomes a default only when all of the following hold:

1. Alternating A/B runs were made on the same hardware and in the same task window;
2. Median FPS and median frame time improved consistently;
3. p99 and 1% low did not worsen, or the improvement clearly dominated;
4. `translate --validate` counters showed no regression;
5. Error counters (`0x887A0006`, `DEVICE_REMOVED`, `panic`, `first-chance`, `ERROR`) were zero;
6. It was validated on a different class (8 GB VRAM, AMD), or explicitly scoped to that class.

If any condition is missing, the change stays behind a `VICTORY_*` switch with the old behaviour as default. When the hardware class cannot be identified, the conservative path is chosen. If a user sets a switch manually, that value is respected; the decisions below concern defaults only.

## Hardware detection

| Mechanism | Location | Effect |
|---|---|---|
| AVX2 detection | `apps/victory/src/run.rs` | CPU path and safety check |
| Adapter name / VRAM class | `victory-hle::streamline`, `victory-gpu` | Upscaler/frame-generation advice, budget decisions |
| Wave width | `VICTORY_HOST_WAVE` (32/64) | Compute lowering; RDNA also uses `VICTORY_HOST_RDNA` |
| Texture size cap | `VICTORY_TEXTURE_MAX_SIZE` | Opt-in for low-VRAM profiles |
| Budget pressure | `VICTORY_ARENA_LINE`, `VICTORY_ARENA_BUDGET`, `VICTORY_PRESSURE_CARD_PERCENT` | New ports are opt-in; default behaviour unchanged |

Detection alone never changes a default. For example, the low-VRAM suggestion `cap=2048` improved `11.4 → 12.9 FPS` in Wave 8, but because instantaneous VRAM peak was not measured, it stayed opt-in.

## Switch table

| Switch | Default | Decision / evidence |
|---|---|---|
| `VICTORY_DXR` | **off** | Default path hit `0x887A0006` at `57.2 s` / `56.7 s` → **NO-GO** |
| `VICTORY_DXR_NO_SLAB` | off | One clean 211.9 s run with `NO_SLAB`; 11S.5 reproduced the failure in 3/3 runs → workaround, not a default |
| `VICTORY_TEXTURE_MAX_SIZE` | off | Wave 8: `11.4 → 12.9 FPS`, `88.7 → 77.5 ms`; VRAM saving not directly proven → opt-in |
| `VICTORY_BVH_INPUT_SKIP` | off | `14.6 → 14.9 FPS` (noise); the larger upstream claim did not reproduce |
| `VICTORY_ASK_RESERVATION` | off | `14.1 → 14.2 FPS` (noise) |
| `VICTORY_BURY_ASIDE` | off | `11.4 / 11.8 → 19.4 FPS` consistent gain; full DXR matrix not run → opt-in |
| `VICTORY_LAND_ASIDE` | off | `15.3 → 16.0 FPS`, `65.2 → 62.6 ms`; noise level → opt-in |
| `VICTORY_PORT_GUARD` | off | Alone `12.3 FPS` (vs 18.2 baseline) → **NO-GO**, code kept |
| `VICTORY_PORT_JOURNAL` | off | Alone `13.0 FPS` → **NO-GO**, code kept |
| `VICTORY_WATCH_APART` | **absent** | `1.0 FPS / 1024.1 ms` → clean revert, switch removed |
| `VICTORY_PORT_CONSTANTS` | off | D run `12.7 FPS`; 8 GB risk → general default off |
| `VICTORY_LIBRARY_BATCH` | on | Isolation `14.9 vs 14.8 FPS`, p99 `276 vs 341 ms` → kept |
| `VICTORY_LIBRARY_STORE_LATER` | **off** | p99 improved (`209 ms`) but median `14.8 → 13.7 FPS` → opt-in |
| `VICTORY_LIBRARY_SAVE_S` | `20 s` | `=adaptive` dropped median `14.8 → 13.6 FPS` → opt-in |
| `VICTORY_LIBRARY_KEEP_MB` | on | Runs only at the end, no median effect |
| `VICTORY_TEXTURE_ROOM_EXACT` | off | Enabling it by default lowered the median; old block counting restored → opt-in |
| `VICTORY_ARENA_LINE` | off | New port, no median evidence → opt-in |
| `VICTORY_ARENA_BUDGET` | off | New port, no median evidence → opt-in |
| `VICTORY_PRESSURE_CARD_PERCENT` | off | 13B.2 run p99 `266 ms`, median `12.9 FPS` → opt-in |
| `VICTORY_ALIAS_RT` | off | 13B.2: 300 aliased RT / 388 MB virtual saving, no visual artifacts; repeat B median `19.6` vs A `19.4 FPS` (first `17.8` run was noise) → **GO, opt-in** |
| `VICTORY_READBACK_POOL` | off | 13B.2: `5707` reuses / `72` allocations, allocation time about `2.43 s → 19.5 ms`; C kept median `19.4 FPS`, p99 `1318.6 → 381.2 ms` → **GO, opt-in** |
| `VICTORY_BAR_SMART_MB` | `0` (off) | 13B-3.1: `=<MB>` caps smart GDDR6 window placement; access heat halves each second, at most four windows move per sweep under a 97 % budget line, and a window never moves while a descriptor slot holds its copy. Unset or `0` keeps the old first-come `VICTORY_WINDOWS_BAR_MB` path. |
| `VICTORY_PORT_CBV` | off | 13B-3.2: `=1` reads constant buffers as raw bytes through their slots' twins (root ones as root SRVs), removing per-submission fills. Surface-drop risk on 8 GB NVIDIA cards is not measured here; the shader cache gets a separate key only while on, so default caches are unchanged. |
| `VICTORY_PORT_RT` | off | 13B-4.1: `=1` lets a copy at its place block a submission only when it stands ahead of a card step that reads or writes its bytes; a fill behind such a copy in the same list takes its bytes from the copy's upload source. Prints a `renderer port RT (VICTORY_PORT_RT=...) per frame` evidence line. `VICTORY_RT_STAMPS=1` (diagnostics builds) times each compute dispatch. Unset keeps the old behaviour. |
| `VICTORY_RT_STAMPS` | off | 13B-4.1 diagnostics only: `=1` stamps compute dispatches on the card and logs per-frame time by builder / walkers / other and by pipeline. |
| `VICTORY_WAVE_STRICT_DIGESTS` | off | 13C-1.1: comma-separated 32-hex DXBC digests treated as `VICTORY_WAVE_LOCAL=idiom`. In the shader cache key only while set. |
| `VICTORY_WAVE_NOLOCAL_DIGESTS` | off | 13C-1.1: comma-separated digests for which no local-wave form is tried. In the cache key only while set. |
| `VICTORY_WAVE_IDIOM_FIRST` | off | 13C-1.1: `=1` tries the exact allocation idiom before the exchange forms. In the cache key only while set. |
| `VICTORY_WAVE_WHY` | off | 13C-1.1 diagnostics: `WAVE64-DIGEST`, digest-bearing `WAVE64-RETRY`, `WAVE-LDS` and `HASH-DIGEST` lines map pipeline hashes to DXBC digests. |
| `VICTORY_WAVE_WIDE` | unset / `1` | 13C-1.1 adds `=last`: the wave-wide form runs only after every other form refused a compute program. Unset and `=1` are unchanged. |
| `VICTORY_MINMAX_NONZERO` | off | 13C-1.1: exact float max/min with a nonzero-magnitude constant. In the cache key only while set. |
| `VICTORY_MED3_CLAMP` | off | 13C-1.1: med3(x, lo, hi) as min(max(x, lo), hi) for normal or infinite bounds. In the cache key only while set. |
| `VICTORY_FETCH_STEPDOWN` | on | 13C-1.1: step a failed fetch/readback allocation down through smaller sizes and skip instead of ending the process; `=0` restores the single fatal try. |
| `VICTORY_IDLE_RECLAIM` | on | 13C-1.2: pressure-only idle list trimming and fetch peak shrinking; `=0` restores the old retention. |
| `VICTORY_SCRATCH_AT_LANDING` | on | 13C-1.2: a landed list gives its scratch chunks to the next lists; `=0` waits for its reset. |
| `VICTORY_LAZY_TWINS` | off | 13C-1.2: `=1` restores lazy depth-twin creation; by default the twin exists at the first question in the alias-RT path to avoid stale-content block artifacts. `VICTORY_ALIAS_RT` stays opt-in. |
| `VICTORY_SUBMIT_CORE` | on (pinning) | Physical-core pinning confirmed in every clean run |
| `VICTORY_HOST_WAVE` | profile setting | W32/W64 validate gates run every round; 2 known TGSM limits |
| `VICTORY_AMBIENT_FLOOR` | `0.42` (profile) | Partial dark-scene mitigation; issue remains → [KNOWN-LIMITS.md](KNOWN-LIMITS.md) |

`VICTORY_TEXTURE_ROOM_EXACT`, `VICTORY_ARENA_LINE`, `VICTORY_ARENA_BUDGET`, `VICTORY_PRESSURE_CARD_PERCENT`, `VICTORY_BURY_ASIDE` and `VICTORY_LAND_ASIDE` share the same rationale: unit tests and gates are clean, but without median evidence the default does not change. `VICTORY_ALIAS_RT` and `VICTORY_READBACK_POOL` passed their 13B.2 gates and live A/B with no systematic median regression or visual artifacts, so both are **GO but opt-in**: an improvement on one hardware class is not proof for 8 GB VRAM or AMD, which were not measured.

Wave 13B-3 adds two more opt-ins. `VICTORY_BAR_SMART_MB` was neutral (`20.1 → 20.0 FPS`, median `49.7 → 50.0 ms`) and its five-second log showed `4 of 512 MB in 2 windows; 0 moved in, 0 out`, so the heat-driven move never triggered in that scene; it stays off by default. `VICTORY_PORT_CBV=1` measured `19.3 FPS / 51.7 ms` against a `20.1 FPS / 49.7 ms` baseline and its log showed `0 tables' constant buffers read by the card in place ... copied as before: 1-2 not in place`, so the expected fill elimination did not trigger either; it is **NO-GO for a default** while the code remains available behind the switch. The A2 baseline repeat (`18.5 FPS / 55.7 ms`) puts these differences inside the observed run-to-run spread. No crash, surface drop or visual degradation was seen in the B/C/D captures, so neither package was reverted. 8 GB VRAM and AMD remain unmeasured.

Wave 13B-4 adds `VICTORY_PORT_RT` (off by default). Its activation line appeared in the B and D runs, but every counter stayed at `0.00`, so no `BEHIND_PLACED` blockage occurred in this scene and no median gain can be attributed to it (`15.2 FPS` baseline, `17.1 FPS` with the switch). It is **NO-GO for a default** and stays available for Wave 14. `VICTORY_RT_STAMPS=1` is diagnostics-only and off. The cross-vendor shields are not switches: they are default-active safety checks with hardware-dependent activation (typed-UAV format query, PCI device id for the RDNA2 relay default, depth-bounds feature query). Running `PORT_CONSTANTS=1` together with `PORT_CBV=1` did not change the in-place CBV result: port 1 placed one 185 MB region, but port 5 still logged `0 tables' constant buffers read by the card in place`, with `1-2 not on 16 bytes`. No surface drop or visual degradation appeared in any capture, so nothing was reverted.

## The cost of changing a default

The Wave 13A.4 library port improved p99 from `392.2 → 130.7 ms` but lowered median FPS. In Wave 13B, `STORE_LATER` and adaptive `SAVE_S` were removed from defaults for that reason; `BATCH` and `KEEP_MB` stayed. This is the concrete result of the rule: improving one metric is not enough to enable something by default.

## Adding a new switch

1. Keep the change in an atomic commit; if there is a `Based-on:` credit, update `LEGAL.md`.
2. Run all gates; preserve the `translate` counters.
3. Run A/B games in the same task window, at least 120 s, in alternating order.
4. Record median, 1% low, p99 and error counts in the report.
5. Without evidence, keep the switch off by default and record the rationale here.

README translations: [Türkçe](README.tr.md) · [中文](README.zh.md) · [Русский](README.ru.md).
