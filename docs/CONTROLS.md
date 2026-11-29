# Controls, menus and frame pacing

This document describes the controls that are part of the layer itself: the **F1** settings menu, the **F3** statistics panel, the DLSS / FSR 3 frame-generation options, NVIDIA Smooth Motion, and the optional mouse-and-keyboard profile. The title's own gameplay controls are unchanged; a gamepad is the native input device and the keyboard-and-mouse profile below is an optional remap of pad inputs.

No NVIDIA or AMD runtime files are distributed here. DLSS, DLSS Frame Generation and FSR 3 files belong to their respective driver vendors and must be obtained by the user; see [DLSS and FSR 3](#dlss-and-fsr-3-frame-generation).

---

## In-game controls at a glance

| Control | Effect |
|---|---|
| **F1** | Open/close the settings menu while a game window has the focus |
| **F3** | Show/hide the statistics panel while a game window has the focus |
| **Alt+R** | NVIDIA overlay: read the real output FPS (useful with frame generation or Smooth Motion) |
| **Gamepad** | Native input; still works while the F1 menu is open |
| **Mouse and keyboard** | Optional profile, off by default; see [Mouse and keyboard profile](#mouse-and-keyboard-profile-victory_mnk) |

While the F1 menu is open the title receives no keyboard input, and the optional keyboard-and-mouse profile releases the cursor so the menu can be used with the mouse pointer free. A gamepad is not blocked. F1 and F3 only respond when one of our windows is in the foreground.

---

## F1 settings menu

### Navigation

- **Up / Down** select a line, **Left / Right** change its value.
- **Enter** runs the selected line (an action, or opening the key-binding list); **Esc** closes the menu. The header reads `SETTINGS                       F1 OR ESC CLOSES`.
- The title sees no keyboard while the menu is open. On the `KEY BINDINGS` line, Enter opens the binding list; Esc goes back to the settings.

### Settings and defaults

The first value listed is what a start with `victory play` uses. "Live" changes apply at once; every other change is saved and applied at the next start. An unset value means the build's own default is used.

| Menu line | Values (default first) | Applies |
|---|---|---|
| `DLSS` | `quality` / `balanced` / `performance` / `dlaa` / `off` | next start |
| `FRAME GENERATION` | `0` (OFF, default) / `2` (2X) / `3` (3X) / `4` (4X) / `5` (5X) / `6` (6X, MOST) | next start; see note |
| `FRAME GEN TYPE` | `auto` (default) / `dlss` / `fsr` | next start |
| `FRAME RATE CAP` | `1000` (NONE, default) / `120` / `60` / `30` | next start |
| `FPS AT THE TOP` | ON (default) / OFF | live |
| `STATS PANEL (F3)` | OFF (default) / ON | live |
| `FULLSCREEN (NO BORDER)` | OFF (unset, default) / ON | next start |
| `MOUSE CAPTURE` | OFF (unset, default) / ON | next start |
| `MOUSE AND KEYBOARD` | OFF (unset, default) / ON (`VICTORY_MNK`) | next start |
| `KEY BINDINGS` | `ENTER OPENS` | opens the binding list |
| `ENGLISH KEYBOARD` | OFF (unset, default) / ON | next start |
| `CONSOLE` | `series-x` (default) / `series-s` (faster) | next start |
| `SERIES X PICTURE` | `1440` (2560X1440, default) / `1080to1440` (1080P TO 1440P) / `4k` (3840X2160) | next start |
| `HDR10 (WINDOWS HDR ON)` | OFF (unset, default) / ON | next start |
| `HDR PAPER WHITE (NITS)` | `203` (default) / `120` / `160` / `250` / `300` | next start |
| `DLSS MODEL` | `default` (default) / `k` / `j` / `m` / `l` | next start |
| `LIGHT ESTIMATE` | `0.8` (default) / `1` / `0.5` / OFF | next start |
| `REFLECTION ESTIMATE` | ON (default) / OFF | next start |
| `FOG CAP` | `1.5` (default) / `1` / `2` / NONE | next start |
| `RAY TRACING (SLOW, BROKEN)` | OFF (unset, default) / ON | next start |
| `WATER LIGHT` | OFF (default) / ON | next start |
| `HEAT HAZE AND DECAL DEFRAG` | LEFT OUT (default) / RUN (SLOWER, SMEARS) | next start |
| `EARLY DEPTH TEST` | ON (default) / OFF | next start |
| `SKIP BIG COPY-BACKS` | ON (default) / OFF | next start |
| `SOFT VIEWS (NO CUT FREEZES)` | ON (default) / OFF | next start |
| `TEXTURE NO WAIT` | ON (default) / OFF | next start |
| `RELAY (SPEED, TRIANGLES)` | `2` (default) / `1` / `0` (OFF) | next start |
| `CARD STEPS` | `2` (default) / `1` / `0` (OFF) | next start |
| `INDIRECT BATCH` | `2` (default) / `1` / `0` (OFF) | next start |
| `CARD COMPARES FROM (KB)` | `64` (default) / `1024` | next start |
| `CONSTANTS HEAP IN PLACE` | OFF (unset, default) / ON | next start |

HDR items apply at the next start because the title is asked about HDR once, at startup, and the swap-chain format is fixed then. The paper-white value is the level at which the interface, intro videos and the F1/F3 text sit.

**Frame Generation note.** If the current run started without frame generation, turning it on needs a restart: choose `SAVE AND RESTART NOW`. A run that started with frame generation already on can change the multiplier or turn it off live. This avoids the first-run slow path (about 14 FPS) seen with the frame-generation swap chain.

### Actions

| Line | What it does |
|---|---|
| `SAVE AND RESTART NOW` | Save the settings and start the launcher again with them |
| `SAVE FOR NEXT START` | Save the settings; they take effect on the next start |
| `PRELOAD SHADERS (RESTARTS THE GAME)` | Ask for a second Enter, save, close this run and let the launcher preload every shader (`VICTORY_PRELOAD=1` / `victory preload`) before the title starts again; can take a long time |
| `RESET ALL TO PLAY DEFAULTS` | Discard saved menu values and go back to the play defaults |
| `CLOSE` | Close the menu without changing anything else |

### Where the settings are saved

The menu writes to `%LOCALAPPDATA%\victory\victory-settings.txt` (or the folder named by `VICTORY_HOME`, if set). The file begins with:

```text
# Saved by the F1 menu; applied over the play settings at every start (an empty value: unset).
```

It is read at every start and applied over the values that `victory play` would otherwise use. An empty value means "unset": the build's own default is kept. This is a plain text file; no proprietary data is stored in it.

---

## F3 statistics panel

- **Off by default.** Press **F3** to toggle it while one of our windows has the focus. The F1 menu line `STATS PANEL (F3)` toggles it live, and launching with `-Panel` starts with it on.
- It is white text on a black box in the upper-left corner of the picture, refreshed twice a second (every 500 ms). The box is drawn behind the title's own image, so saved frames and the frame recorder do not contain it.

| Row | Meaning |
|---|---|
| `FPS` / `MS` / `MAX` | Frames per second, frame time in milliseconds, worst frame seen |
| generated frames | How many frames the frame-generation path produced for the frame count |
| `SMOOTH MOTION ON` / `SMOOTH MOTION OFF` | Whether the driver's Smooth Motion DLL is loaded; when on, an `OUT ... FPS` figure is shown |
| `DRAWS` / `DROPPED` | Draw calls and dropped presents |
| `GPU` / `SUBMIT` (ms) | GPU busy time and time spent on the submitting thread |
| `COPY BACK` (ms) | Time spent copying results back from the card |
| `MB UP` / `TEXTURES` / `BACK` | Uploaded megabytes, texture bytes and copy-back bytes |
| `RAM` / `IN MEMORY` | Private bytes and working set of the process |
| `VRAM` / `SHARED` | VRAM used / budget and shared memory |
| `F3 HIDE/SHOW  ALT-R NVIDIA OVERLAY` | On-screen hint; use Alt+R for the driver's own FPS readout |

Diagnostics builds add a few extra rows (submit busy / waits for GPU, GPU busy / idle, recording time and the panel's own cost per frame). The panel's `OUT ... FPS` with Smooth Motion is an estimate; the NVIDIA overlay (Alt+R) is the reliable output-FPS readout.

---

## DLSS and FSR 3 frame generation

- **NVIDIA/AMD files are vendor-supplied and are not in this repository.** On the first start, `victory play` asks to fetch them if they are missing: `victory get-dlss` downloads NVIDIA's DLSS and frame-generation files from NVIDIA's GitHub (about 70 MB), `victory get-fsr` downloads AMD's FSR 3 frame-generation files from AMD's GitHub (about 30 MB), and `victory get-d3d12` fetches Microsoft's D3D12 runtime when needed. Declining once is remembered; any of them can be fetched later by running the command.
- **Super resolution and frame generation are separate.** DLSS is the super-resolution path (`off`, `dlaa`, `quality`, `balanced`, `performance`). Frame generation is a separate multiplier (`0`/OFF through `6`/6X).
- **Frame generation type:** `auto` uses DLSS Frame Generation on RTX 40 and later, and AMD FSR 3 (2X) otherwise. `dlss` or `fsr` forces one of the two.
- **Play defaults:** DLSS `quality`, frame generation `0` (OFF). The saved F1 menu file overrides these at every start (see [Where the settings are saved](#where-the-settings-are-saved)).
- Enabling frame generation from a run that started without it requires `SAVE AND RESTART NOW`; see the note in [Settings and defaults](#settings-and-defaults).

---

## NVIDIA Smooth Motion (driver level)

Smooth Motion is a **NVIDIA driver feature**, not a switch inside the layer. It is enabled through NVAPI DRS for our executable and takes effect on the **next process launch**.

| Command | Effect |
|---|---|
| `.\scripts\windows\smooth-motion.ps1 -State on` | Turn Smooth Motion on for the default executable (`target\release\victory_rtx.exe`; override with `-Exe`) |
| `.\scripts\windows\smooth-motion.ps1 -State off` | Turn it off |
| `.\scripts\windows\smooth-motion.ps1 -State query` | Read the current DRS value |
| `.\scripts\windows\play-rtx-1080p.ps1 -SmoothMotion` | Enable it before launching the game |
| `.\scripts\windows\play-nv.ps1` | Also drives the same DRS state |

The NVIDIA App must be closed while the DRS value is being changed. No administrator rights are needed.

> **Do not stack it with frame generation.** Keep Smooth Motion off when DLSS or FSR 3 frame generation is on: they are two different frame-interpolation paths and should not be combined.
>
> **Keep it off when the base FPS is below roughly 18-20.** Driver interpolation at about 5-15 FPS can warp faces and cause glowing-eye artifacts; around 18-24 native FPS it typically doubles smoothness. Smooth Motion is **off by default**.

The F3 panel shows `SMOOTH MOTION ON/OFF` and an `OUT ... FPS` estimate. Use the NVIDIA overlay (**Alt+R**) to check the real output FPS.

---

## Mouse and keyboard profile (`VICTORY_MNK`)

The optional profile is off by default. Turn on `MOUSE AND KEYBOARD` in the F1 menu and **restart**; the first such start writes `%LOCALAPPDATA%\victory\bindings.ini` next to the settings file. The profile maps pad inputs to keys and mouse buttons.

| Pad input | Keyboard / mouse |
|---|---|
| Move (up / down / left / right) | `W` / `S` / `A` / `D` |
| `RT` | `Mouse1` (left button) |
| `LT` | `Mouse2` (right button) |
| `A` | `Shift`, `Enter` |
| `B` | `R`, `Backspace` |
| `X` | `Space` |
| `Y` | `F` |
| `LB` | `Tab` |
| `RB` | `Q` |
| `LS` | `Ctrl` |
| `RS` | `Mouse3` (middle button) |
| `Menu` | `Esc` |
| `View` | `V` |
| D-pad | `Up` / `Down` / `Left` / `Right` |

- `Sensitivity = 0.135` is the stick deflection per cursor pixel over one 8 ms poll.
- A line may list several keys separated by commas. A key may be `A`-`Z`, `0`-`9`, a named key such as `Space` or `Backspace`, or a virtual-key number in hexadecimal (for example `0xA2`). Mouse buttons 3-5 are `Mouse3`-`Mouse5`.
- Edit the file while the game is closed; the edited profile is used at the next start. The F1 `KEY BINDINGS` list rebinds a key in-game and saves it to the profile file immediately; Esc cancels.
- While the F1 menu is open the cursor is released and the title receives no keyboard input, so the menu can be operated without the game grabbing the pointer.

---

Related reading: [dlss.md](dlss.md) for the lower-level DLSS switches and measurements, [SWITCHES.md](SWITCHES.md) for the `VICTORY_*` switches, and [KNOWN-LIMITS.md](KNOWN-LIMITS.md) for what has not been validated.
