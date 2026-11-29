# Architecture

This document explains how the layers feed each other and why the code is split this way. Measurement results are in [VALIDATION.md](VALIDATION.md); switch decisions are in [SWITCHES.md](SWITCHES.md).

## Data flow

```text
user files (always outside the repo)
   │
   ├─ title files ──► victory-pipeline ──► victory-game
   │                   victory-formats   victory-shader
   │                          │
   │                          ▼
   │                   cache_dir (converted data)
   │
   └─ executable ────► victory-loader ──► title code (x86-64)
                       PE prepare, map, bind, TLS, crash report
                              │ imports
                              ▼
                       victory-hle ──► host Windows APIs
                              │ D3D12.X
                              ▼
                       victory-gpu ──► host D3D12
                              │ shaders at pipeline creation
                              ▼
                       victory-shader ◄─► cache_dir
```

Shaders are not pre-converted from files: when the title creates a pipeline, the shader bytes are translated at that moment, wherever they came from (executable, archive, memory). Pre-warming only fills the cache; it is not a correctness guarantee.

## Crates

| Crate | Responsibility | Note |
|---|---|---|
| `victory-core` | configuration, `ensure_outside_repo`, logging | Every write path must stay outside the repository |
| `victory-pe` | read-only PE32+ and import-library parsing | Mapping logic lives elsewhere |
| `victory-loader` | mapping, binding, TLS slots, crash reporter | `victory run --execute` reports module+rva and a stack |
| `victory-hle` | console APIs, host pass-through policy, virtual drive | Online services answer as an offline console |
| `victory-gpu` | D3D12.X objects, command lists, memory | Watch/lock, submission and resource paths live here |
| `victory-shader` | console shader → host shader | SSA, structure, resource tracing, DXIL emission |
| `victory-formats` | texture layouts, detiling, BCPack, audio | BCPack constant tables are the single documented exception |
| `victory-pipeline` | converter trait, content-addressed cache | Cache key follows the full translator settings fingerprint |
| `victory-game` | title-specific formats, build identities, hooks | Platform code is tested independently of this crate |
| `apps/victory` | `run`, `census`, `translate`, `replay` commands | `census` shows classification without running anything |
| `xtask` | asset policy and git hook | Allowlist check is enforced by pre-commit |

## Import resolution

Imports of the form `dll!function` are resolved in this order:

1. Our own implementation in `victory-hle::modules` (always wins);
2. The host's own function, if `HostPolicy` allows that DLL;
3. An export of a DLL shipped beside the title executable and mapped the same way;
4. A generated stub that names the import when called (`--unimplemented trap` breaks into the debugger).

`LoadLibrary*` of a console-only DLL we implement returns a pseudo handle; `GetProcAddress` finds our functions on it. For a title DLL, the mapped image is returned. `QueryApiImpl` hands out runtime objects by provider and interface id; online areas answer as an offline console. Persistent saves are files under `VICTORY_DATA_DIR`.

Title storage is a drive on the console, and titles build paths on it. `victory-hle::modules::files` binds every path-taking title import and rewrites virtual-drive paths to a host folder. Static TLS is reached through slot 0; images mapped as DLLs get another slot, and `victory-loader::tls` redirects those accesses.

## Shader pipeline

1. `victory_shader::ir::build` lowers a native program to SSA, one instruction per machine instruction.
2. `victory_shader::structure` removes EXEC masks: wave-wide mask tests become per-lane branches, and vector instructions keep a guard only where a lane can reach them with its EXEC bit clear.
3. `victory_shader::resource` traces every descriptor and scalar memory address to its root parameter (table, heap, root descriptor or constant).
4. Descriptors read from the first lane in a waterfall loop are traced through the mask selection or if/else arms to each lane's own load, then accessed with a non-uniform heap index in one pass.
5. Emitted DXIL is checked by `translate --validate` and, for matched programs, by `translate --linked --validate`.

The standalone `translate --validate` counter stays at `8694/8765` by design: those 71 programs exceed 32768 bytes on their own and validate only when linked with their pixel shader. The linked gate proves `71/71`. Inventing arbitrary pairings to change the counter would be speculative, so it is not done.

## Cache and derived data

Converted data is kept in a content-addressed cache keyed on the full translator settings fingerprint. A shader-behaviour change therefore requires a cold cache rebuild, which is measured separately. Settings, saves and caches default to `%LOCALAPPDATA%\victory` and can be moved with `VICTORY_HOME`; every path passes through `victory_core::ensure_outside_repo`.

## Testing strategy

Platform code is separated so it can be tested without title files. `tests/fixtures/hle-probe` is our own stand-in "title" used by loader and HLE tests. Tests that need real files take their paths from environment variables and skip when unset; they assert on properties, never on snapshots.

README translations: [Türkçe](README.tr.md) · [中文](README.zh.md) · [Русский](README.ru.md).
