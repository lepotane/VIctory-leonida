# Legal Notice, Interoperability Statement & DMCA Policy

## 1. Project Scope & Interoperability Purpose

**VIctory-leonida** is an independent, open-source Xbox Series runtime and Direct3D 12 / DXIL compatibility layer for Windows 11 x64. The project exists strictly for software preservation, research, debugging, and cross-platform interoperability under applicable laws (including interoperability and reverse-engineering exceptions such as 17 U.S.C. § 1201(f) and equivalent statutory provisions in other jurisdictions).

This repository does **not** promote, facilitate, or endorse software piracy or unauthorized distribution of copyrighted works.

## 2. Strict Zero-Asset Policy

This repository contains **only** original and GNU GPL v3.0-or-later source code, build configuration, documentation, and local helper scripts:

- **No** proprietary executables, DLLs, firmware images, OS kernels, or system files.
- **No** cryptographic keys, retail certificates, or circumvention secrets.
- **No** game assets, textures, audio, models, shaders, captures, screenshots, or binary dumps.

Compliance is enforced locally and before commits via `.gitignore` and `cargo xtask policy` (see [docs/asset-policy.md](docs/asset-policy.md)).

## 3. User Responsibility

Running any software with this compatibility layer requires the user to supply their own legally obtained title files dumped from hardware and software copies they legitimately own (`VICTORY_GAME_DIR`). Maintainers do not host, distribute, link to, or provide assistance with acquiring any copyrighted software or proprietary assets.

You are solely responsible for complying with all applicable copyright, export, and licensing laws in your jurisdiction.

## 4. No Affiliation & Trademarks

VIctory-leonida is an independent community project. It is **not** affiliated with, endorsed by, sponsored by, or associated with Microsoft Corporation, Xbox, NVIDIA Corporation, AMD, or any third-party software publisher, developer, or rights holder.

All product names, trademarks, and registered trademarks mentioned solely in technical compatibility contexts are the property of their respective owners.

## 5. DMCA & Copyright Takedown Procedure

If you are a copyright owner, authorized agent, or rights holder and believe in good faith that any material hosted in this repository infringes your copyright or contains proprietary content that should not be present, please submit a written notice to the maintainer (**`lepotane`**) via GitHub repository contact/Issues containing:

1. Identification of the copyrighted work claimed to have been infringed.
2. Identification of the specific material claimed to be infringing (exact file path, commit hash, or URL within `lepotane/VIctory-leonida`) so it can be located immediately.
3. Sufficient contact information (name, organization if applicable, email address, or GitHub handle).
4. A statement that you have a good-faith belief that the disputed use is not authorized by the copyright owner, its agent, or the law, and that the information in the notification is accurate.

Upon receipt of a valid notice, the maintainer will promptly investigate and remove or disable access to the identified material.

## 6. License, No Warranty & Limitation of Liability

This project is licensed under the **GNU General Public License v3.0 or later** (see [LICENSE](LICENSE)).

BECAUSE THE PROGRAM IS LICENSED FREE OF CHARGE, THERE IS NO WARRANTY FOR THE PROGRAM, TO THE EXTENT PERMITTED BY APPLICABLE LAW. EXCEPT WHEN OTHERWISE STATED IN WRITING THE COPYRIGHT HOLDERS AND/OR OTHER PARTIES PROVIDE THE PROGRAM **"AS IS"** WITHOUT WARRANTY OF ANY KIND, EITHER EXPRESSED OR IMPLIED, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE. THE ENTIRE RISK AS TO THE QUALITY AND PERFORMANCE OF THE PROGRAM IS WITH YOU.

IN NO EVENT SHALL ANY COPYRIGHT HOLDER, AUTHOR, OR MAINTAINER BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES ARISING IN ANY WAY OUT OF THE USE OR INABILITY TO USE THIS SOFTWARE.

## 7. Upstream Code Attribution (port credits)

Ported code keeps its `Based-on: <repo>@<sha>` trail in the commit message. Credits to date:

| Port | Upstream (GPL-3.0 unless noted) | Commit | What was taken |
|---|---|---|---|
| Dalga 6 — compute pipeline wait ceiling | `trustno1-coder/VIctory-NVIDIA` (mirror `git.gtahub.st/github/trustno1-coder--VIctory-NVIDIA`) | `88244e8` | Per-frame 3 s total compute-pipeline wait budget (`VICTORY_PIPELINE_COMPUTE_WAIT_MS`) in `crates/victory-gpu/src/pipeline/make.rs`, adapted to this tree's `wait`/`compute_waits` structure. |
| Dalga 8 — texture size cap | `Fayberr/Victory-United` (mirror `git.gtahub.st/github/Fayberr--Victory-United`) | `b9476571` | `VICTORY_TEXTURE_MAX_SIZE=<texels>`: levels over the cap are never held (`texture.rs` `held_levels`), oversized level-0 textures go level by level (`resource.rs` `hosted`), views start at the first level within the cap (`tiles.rs` `max_size`/`parse_max_size`/`first_within`/`over_cap`). Includes both upstream unit tests. Unset = unchanged; intended for low-VRAM cards. |
| Dalga 9 — scalar min/max SCC | `trustno1-coder/VIctory-NVIDIA` | `532127a` | `s_min`/`s_max` set SCC to the comparison of their operands, not to whether the result is zero; includes the upstream unit test `scalar_min_max_pass_the_comparison_to_conditional_select`. |
| Dalga 9 — image query extents | `DoubleGhosty/cool_fox` | `0e525f1` | Non-cube image queries return zero for unused extents while a UAV still reports one level (`emit/lower.rs`). |
| Dalga 9 — retranslate host wave | `DoubleGhosty/cool_fox` | `53070ae4` | `replay --retranslate` reads `VICTORY_HOST_WAVE`/`VICTORY_HOST_RDNA` instead of assuming a 64-lane RDNA host. |
| Dalga 11S — BVH input dispatch skip | `ZigZagBoi1/ScarlettPort` (engine = GPL-3.0-or-later fork of `fxceless/victory-fork@4e17478b`) | `1cb880bc131562e8ce2888e8cd3192c27f9f27f3` | Clean-room port of the `VICTORY_BVH_INPUT_SKIP` census: compute programs whose output only feeds the structure builder are dropped while `VICTORY_BVH_BUILDER` is off. Opt-in (`=0` restores the old path); diagnostics report added. Switch names follow the `SCARLETT_*` → `VICTORY_*` fallback documented in `engine/crates/scarlett-core/src/env.rs`. |
| Dalga 11S.3 — per-reservation write-watch asking | `ZigZagBoi1/ScarlettPort` | `c74db404455acef555256726653ed4fe7f5b0e59` | Clean-room port of the opt-in `VICTORY_ASK_RESERVATION` path in `watch.rs`: one kernel question per reservation group, deduplicated page ranges, no call crossing a reservation, view blocks left to the guards. Default **off** (`=1` enables) because write-watch semantics are delicate. Includes two upstream-style tests for a write after an asking and a write in a gap between askings. Adapted to this tree's `Journal::ahead` and guard model. |
| Dalga 11S.4 — retired-object release thread | `ZigZagBoi1/ScarlettPort` | `5328982ae6264afe0e80c108102b53eddd696be0` | Clean-room port of `BURY_ASIDE` in `host.rs`: the batch drained from `RETIRED` is sent over an mpsc channel to a helper thread that drops it, with the relay dropping it inline if the thread cannot start or is gone. Default **off** (`VICTORY_BURY_ASIDE=1` enables); no core affinity is set, so `VICTORY_SUBMIT_CORE` pinning is untouched; `record_submission` and all DXR A/B switches are unchanged. |
| Dalga 11S.2 — over-32 KiB mesh↔pixel output link | `ZigZagBoi1/ScarlettPort` | `968e169bea091a9cbab3ceec0d65ed3419fdb358` | Clean-room port of the paired translation (`emit::translate_for_pixel`): a mesh program past the host's 32 KiB output cap declares and writes only the components its pixel shader reads, and the pixel shader keeps the matching inputs. The pair is cached under its own key and selected by `Shader::linked_dxil` when the title links the two; unpaired translations are byte-for-byte unchanged. Adds `translate --linked` for offline pair validation. Three upstream-style unit tests. The translator fingerprint changes, so shader caches re-translate once. |
| Dalga 11S.5 — landed-list reset aside | `ZigZagBoi1/ScarlettPort` | `7d912aa313e03dc898ebd38d9660d844061ccd04` | Clean-room port of `LAND_ASIDE` in `host.rs`: with the relay, a sent-ahead submission pokes the helper thread to reset and recycle landed lists instead of doing it inline after every submission. Default **off** (`VICTORY_LAND_ASIDE=1` enables); no new thread and no core affinity, so `VICTORY_SUBMIT_CORE` pinning is untouched; `record_submission`, `land()`/`bury_lag()` and all DXR A/B switches are unchanged. |
| Dalga 13A.1 — renderer port 6 (shared guard lock, claims, parallel refresh plan) | `DoubleGhosty/cool_fox` | `c781843`, `4802054`, `78b09e5`, `9f83fe9`, `bf1fb82` | Clean-room port of `VICTORY_PORT_GUARD` and `VICTORY_PORT_GUARD_PLAN` in `watch.rs`/`host.rs`: `GUARDS` becomes a reader-writer lock shared by write faults and refreshes, guarded blocks carry single-owner claims (`BUSY`) held while their state changes, view memory (`VIEWS`) is no longer asked of the kernel, hot blocks rest longer with `VICTORY_GUARD_HOT`, and a submission's refresh planning is folded per list on the threads beside the submitting one and joined in list order from 4,096 steps. Default **off** (`VICTORY_PORT_GUARD=1` enables; `VICTORY_PORT_GUARD_PLAN=0` disables the beside-thread planning); adapted to this tree's `VICTORY_ASK_RESERVATION`, unlocked-fault settle and timeline spans. Adds four upstream-style stress tests. |
| Dalga 13A.2 — renderer port 7 (64-part journal, sharded locks) | `DoubleGhosty/cool_fox` (`8a31b96`), `Itsbatt-victory-unified` (`34061929`, `c9c932cb`) | `8a31b96`, `34061929`, `c9c932cb` | Clean-room port of the journal half of `VICTORY_PORT_JOURNAL` in `watch.rs`: page notes are kept in 64 shards of `1 << SHARD_SHIFT` pages, each behind its own `RwLock`, with ordered holds (`Notes::hold`), shared-lock notings when nothing changes and a single hold across the ahead/rest asking of a submission. The heaps'-records half stays in this tree's existing `heap_marks.rs` (`VICTORY_HEAP_SYNC_AT_SUBMIT`, on by default) so no user switch is overridden; `port_journal.rs` only reports the combined frame line. Default **off** (`VICTORY_PORT_JOURNAL=1` enables). Adds the upstream `port7_tests` (64-part ranges, ordered holds, no deadlocks, no lost writes). |
| Dalga 13B.1 — texture budget credits only usable free ranges; arenas get their own line and budget | `trustno1-VIctory-NVIDIA` (`7fb6676`, `43a998a`, `bc34ae7`) | `7fb6676`, `43a998a`, `bc34ae7` | Clean-room adaptation in `pool.rs`, `resource.rs` and `shadow.rs`: `VICTORY_TEXTURE_ROOM_EXACT=1` makes `texture_room()` sum the free ranges of the texture blocks as they are now, excluding pieces still resting and space too fragmented to use (opt-in, default off: the clean-base A/B did not prove a neutral-or-better median FPS); `VICTORY_ARENA_LINE=1` holds title-memory arenas to the texture queue's line instead of 97 % of the budget; `VICTORY_ARENA_BUDGET=1` counts arena card sides in their own counter instead of the windows' (both opt-in, default off). Adds upstream-style unit tests. The physical-page RT aliasing (`6ba7fa8`) was ported in Dalga 13B-2: see its own credit row below. |
| Dalga 13B-2.1 — physical-page transient RT aliasing and lazy depth-UAV twins | `trustno1-VIctory-NVIDIA` | `6ba7fa8` | Clean-room adaptation in the new `alias_rt.rs` plus `host.rs`, `resource.rs`, `inplace.rs`, `lib.rs`: reserved D3D12 textures mapped 1:1 onto shared 16 MiB Tier-2 heap tiles by the title's physical `(section, page_index)`, with aliasing barriers on write transitions, lazily allocated depth-UAV colour twins, unmapped-idle RT reclamation and separate virtual/physical/overflow/fallback statistics. Default **off** (`VICTORY_ALIAS_RT=1` enables; activation and statistics are logged), so with the switch unset the committed-resource and eager-twin paths are unchanged. Two upstream-style unit tests. |
| Dalga 13B.4 — small-resource alignment probes and card-pressure idle gate | `DoubleGhosty/cool_fox` (`0289d1f`, merged as `0cf771c`), `mavis140-mavis-9070xt` (`08452833`) | `0289d1f`, `08452833` | Clean-room adaptation in `pool.rs` and `resource.rs`: descriptions that cannot use 4 KiB alignment skip the failed driver `GetResourceAllocationInfo` probe (the driver still decides in the remaining cases), with an upstream-style test; `VICTORY_PRESSURE_CARD_PERCENT=<percent>` keeps idle texture copies when PC memory is pressured but the card is not full enough to be spilling them (opt-in, default 0 preserves the old behaviour), adapted to this tree's `vram_idle_ms`/`let_go_idle` structure, with an upstream-style test. |
| Dalga 13B.0 — median-FPS default correction and library switch activation logs | local measurement (no upstream code) | — | Clean-base isolation (`w13b-iso1..4`) measured median 14.8 FPS with all four flags off, 14.9 with batching on, 13.7 with store-later on and 13.6 with size-based save spacing on. `VICTORY_LIBRARY_STORE_LATER` now defaults off (`=1` opts in) and `VICTORY_LIBRARY_SAVE_S` defaults to a fixed 20 s (`=adaptive` opts in); batching and the end-of-run rebuild keep their defaults. The four `VICTORY_LIBRARY_*` values are logged once per run so an A/B can prove which were active. |
| Dalga 13A.4 — pipeline library batching / non-blocking saves / rebuild | `flamingo` (`2925971c`), `trustno1-VIctory-NVIDIA` (`5d25d67`, `34ebdca`) | `2925971c`, `5d25d67`, `34ebdca` | Clean-room port in `pipeline/library.rs` and `pipeline.rs`: the whole library is rewritten only when 64 pipelines were added or 10 minutes passed (plus at the end of a run); a pipeline made during a save is stored afterwards instead of waiting (`VICTORY_LIBRARY_STORE_LATER=0` restores the wait); save spacing grows with library size (`VICTORY_LIBRARY_SAVE_S` overrides); and at the end of a run a library over `VICTORY_LIBRARY_KEEP_MB=1024` is rebuilt from the pipelines that run used (`=0` never). Adds the upstream batching, save-spacing and compaction tests. The shared shadow-copy state lock is already present in this tree as `shadow::CopiedState` behind one `RwLock` (verified, no duplicate port). |

Reference-only forks consulted during Dalga 6 (no code copied): `Marvisak/VIctory`, `realblastex/flamingo`, `LoverCatys/ruff-lab`, `uiliannn/VItoriaBr`, `DoubleGhosty/cool_fox`, `Belobug/VIctory-Belobug-AMD`, `maren-halv/VIctory-DXR`, `XaviFortes/VIctory-RDNA` (all GPL-3.0).

**Policy update (user decision, 2026-11-29):** `voidopcode/vilocity` and `crossducking/RAZDA4A-XEN` are no longer excluded on licence grounds. Source code and settings ideas from any repo under `kaynak\` may be ported with a `Based-on: <repo>@<sha>` commit trail and a credit here. Prebuilt `.exe`/`.dll` files and copyrighted game content are still never copied into this repository — that is a project policy rule (`cargo xtask policy` must report 0 violations), not a licence decision. Clean-room commit messages and source-text credits from upstream forks are preserved.
