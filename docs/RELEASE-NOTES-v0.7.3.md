# v0.7.3 - Snapshot release

Two focused packages close the Wave 13B series on top of v0.7.2: the opt-in
renderer port RT submit path and universal cross-vendor crash and memory
shields. No binary assets are attached; the source tag is the release.

## Packages

| Package | Switch / area | Attribution | Commit |
|---|---|---|---|
| Renderer port RT submit path | `VICTORY_PORT_RT=1` (default off) | `avatarmanz-VIctory-7900XTX@84917c34`, `@014d52de`, `DoubleGhosty-cool_fox@f2e5852` | `afd4fed` |
| Universal cross-vendor crash and memory shields | always-on safety checks | `VIctory-upstream@ea488a9f`, `@e815cef2`, `@842b0cb7`, `Belobug-VIctory-AMD@4eb6cfdf`, `DoubleGhosty-cool_fox@a8850a8`, `@79b07f21`, `@d07db0f`, `ruff-lab@d23d4dca`, `mavis140-mavis-9070xt@2cb49bc9` | `09135ed` |

## What changed

- `VICTORY_PORT_RT=1` lets a copy at its place block a submission only when
  it stands ahead of a card step that reads or writes its bytes. A blocking
  copy in a later list cuts the submission behind that list; a fill behind a
  copy in its own list takes its bytes from the copy's upload source, so it
  waits for no flight. A per-frame line logs the counts. The switch is
  **off by default** and the old `BEHIND_PLACED` rule is unchanged when unset.
  `VICTORY_RT_STAMPS=1` (diagnostics builds) times compute dispatches by
  builder / structure walkers / other and by pipeline.
- Safety shields, active by default: every typed unordered view is checked
  against host format support before creation (`B5G5R5A1_UNORM` on NVIDIA can
  no longer remove the device); multi-byte title-memory writes resolve the
  last byte in 64 bits so straddling 256 MiB / 4 GiB writes mark the right
  fault page; `dx.op.getDimensions` is excluded from REUSE so AMD's RDNA4
  compiler can build all the title's compute pipelines; the relay defaults
  off only on AMD RDNA2 and older cards by PCI device id (an explicit
  `VICTORY_RELAY` is never overridden); block-compressed 1D layouts are
  rejected; the submit thread is drained before `UpdateTileMappings`; and
  forgotten renderer-port regions unmap their view once nothing is placed in
  the heap. The depth-bounds transfer was already present in this tree and
  verified by its unit test.

## Validation

All ten gates finished with `EXITCODE=0`: clippy with **0 new warnings**; shader `356/0`, gpu `511/0`, hle `183/0`; W32, W64, W32+DXR, W32+`VICTORY_PORT_CBV=1` and W32+`VICTORY_PORT_RT=1` translate with zero counter regression; `translate --linked` **71/71**; release build (`diagnostics` off) with `victory_rtx.exe` SHA-256 `FD5AFB8BDB75EEFD49A5F16D3DE8D27C5108E7D7CC377831C9056BBA1C5155B5`; `cargo xtask policy` **308 files ok, 0 violations**.

Live A/B ran the same scene window, keys and final binary for about 187 s per run (127-137 s gameplay), with HWND-only `PrintWindow(PW_RENDERFULLCONTENT)` captures at 120 s and 150 s and zero error counters in every run.

| Run | Switches | Median FPS | 1% low | Median ms | p99 ms | CBV in-place |
|---|---|---:|---:|---:|---:|---:|
| A baseline | shields active, Port RT off | `15.2` | `1.0` | `71.8` | `1020.2` | - |
| B `VICTORY_PORT_RT=1` | Port RT only | `17.1` | `3.4` | `58.6` | `291.3` | - |
| C `VICTORY_PORT_CONSTANTS=1` + `VICTORY_PORT_CBV=1` | port 1 in place plus port 5 | `16.7` | `5.7` | `61.0` | `176.6` | `0` |
| D stacked | Port RT + 13B-2 set + smart ReBAR | `19.7` | `5.9` | `50.7` | `169.8` | - |

The Port RT activation line was present in B and D, but every counter was `0.00`: the `BEHIND_PLACED` path did not occur in this scene, so the median difference is not attributed to the switch. Run C logged one 185 MB port-1 region placed in place, but port 5 still reported `0 tables' constant buffers read by the card in place` with `1-2 not on 16 bytes`. No crash, surface drop or visual degradation appeared in any capture; the game was closed after the final run.

## Defaults and scope

- `VICTORY_PORT_RT` - **off** by default; `=1` enables the port RT submit path.
- `VICTORY_RT_STAMPS` - off; diagnostics builds only.
- All earlier switches (`VICTORY_SUBMIT_CORE`, `SHADER_OPT=447`, 11S, 13A,
  13B, 13B-2, 13B-3 and the `dxr.rs` switches) are preserved.
- Default DXR remains **NO-GO**: the device-removal failure was not addressed
  in this round and the DXR code was not touched.
