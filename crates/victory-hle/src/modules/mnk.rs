//! An optional keyboard-and-mouse profile for the stand-in pad. Nothing here
//! runs unless the start was explicitly opted in; the usual gamepad path is
//! untouched. While the settings menu is shown the cursor is given back and
//! no key or mouse sample reaches the game.

use std::ffi::OsStr;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows_sys::Win32::UI::WindowsAndMessaging as wm;

use super::{
    A, B, DOWN, LEFT, LEFT_SHOULDER, LEFT_STICK, MENU, PadState, RIGHT, RIGHT_SHOULDER,
    RIGHT_STICK, UP, VIEW, X, Y,
};

/// Written beside the settings on the first opted-in start; a profile named
/// by `VICTORY_MNK_BINDINGS` takes its place.
const DEFAULT_PROFILE: &str = include_str!("../../../../bindings.ini");

/// The outputs a line may name, and the pad bit each one drives.
const BUTTONS: &[(&str, u32)] = &[
    ("A", A),
    ("B", B),
    ("X", X),
    ("Y", Y),
    ("LB", LEFT_SHOULDER),
    ("RB", RIGHT_SHOULDER),
    ("LS", LEFT_STICK),
    ("RS", RIGHT_STICK),
    ("Menu", MENU),
    ("View", VIEW),
    ("DpadUp", UP),
    ("DpadDown", DOWN),
    ("DpadLeft", LEFT),
    ("DpadRight", RIGHT),
];
/// Left trigger, right trigger, then the four movement directions.
const AXES: [&str; 6] = ["LT", "RT", "MoveLeft", "MoveRight", "MoveDown", "MoveUp"];

const SENSITIVITY: &str = "Sensitivity";
const DEFAULT_SENSITIVITY: f32 = 0.135;
const POLL: Duration = Duration::from_millis(8);
const QUIET: Duration = Duration::from_millis(40);
const SMOOTHING: f32 = 0.020;

#[derive(Clone, Debug, PartialEq)]
struct Bindings {
    buttons: Vec<(u8, u32)>,
    axes: [Vec<u8>; 6],
    sensitivity: f32,
}

/// Mouse buttons first, then named keys, then a `0x`-prefixed key number.
/// The mouse buttons use their virtual-key numbers (1 left, 2 right, 4 middle,
/// 5 and 6 the two extra ones).
fn key_code(name: &str) -> Option<u8> {
    let name = name.trim().to_ascii_uppercase();
    if name.len() == 1 && name.as_bytes()[0].is_ascii_alphanumeric() {
        return Some(name.as_bytes()[0]);
    }
    if let Some(hex) = name.strip_prefix("0X") {
        return u8::from_str_radix(hex, 16)
            .ok()
            .filter(|v| *v > 0 && *v < 255);
    }
    Some(match name.as_str() {
        "MOUSE1" => 1,
        "MOUSE2" => 2,
        "MOUSE3" => 4,
        "MOUSE4" => 5,
        "MOUSE5" => 6,
        "BACKSPACE" => 8,
        "TAB" => 9,
        "ENTER" => 13,
        "SHIFT" => 16,
        "CTRL" => 17,
        "ALT" => 18,
        "ESC" => 27,
        "SPACE" => 32,
        "LEFT" => 37,
        "UP" => 38,
        "RIGHT" => 39,
        "DOWN" => 40,
        _ => return None,
    })
}

fn parse(text: &str) -> Result<Bindings, String> {
    let mut b = Bindings {
        buttons: Vec::new(),
        axes: Default::default(),
        sensitivity: DEFAULT_SENSITIVITY,
    };
    for (i, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        let bad = || format!("line {}: {}", i + 1, line);
        let (target, sources) = line.split_once('=').ok_or_else(bad)?;
        let target = target.trim();
        if target.eq_ignore_ascii_case(SENSITIVITY) {
            b.sensitivity = sources
                .trim()
                .parse::<f32>()
                .ok()
                .filter(|s| s.is_finite() && *s > 0.0)
                .ok_or_else(bad)?;
            continue;
        }
        let keys = sources
            .split(',')
            .map(|k| key_code(k).ok_or_else(bad))
            .collect::<Result<Vec<_>, _>>()?;
        if let Some((_, bit)) = BUTTONS
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(target))
        {
            b.buttons.extend(keys.into_iter().map(|k| (k, *bit)));
        } else {
            let axis = AXES
                .iter()
                .position(|s| s.eq_ignore_ascii_case(target))
                .ok_or_else(bad)?;
            b.axes[axis].extend(keys);
        }
    }
    Ok(b)
}

/// A profile is read only when a start asked for it. Naming a file is an
/// opt-in on its own (the menu does that); the switch also works with the
/// bundled profile when no file has been written yet.
fn opted_in(switch: Option<&OsStr>, profile: Option<&OsStr>) -> bool {
    profile.is_some() || switch.is_some_and(|v| v == "1")
}

fn load() -> Option<Bindings> {
    let switch = std::env::var_os("VICTORY_MNK");
    let profile = std::env::var_os("VICTORY_MNK_BINDINGS");
    if !opted_in(switch.as_deref(), profile.as_deref()) {
        return None;
    }
    let text = match &profile {
        Some(file) => match std::fs::read_to_string(file) {
            Ok(text) => text,
            Err(e) => {
                eprintln!("keyboard and mouse off: profile cannot be read: {e}");
                return None;
            }
        },
        None => DEFAULT_PROFILE.to_owned(),
    };
    match parse(&text) {
        Ok(b) => Some(b),
        Err(e) => {
            eprintln!("keyboard and mouse off: {e}");
            None
        }
    }
}

/// Keeps the last good profile when the menu writes a broken one, and picks
/// up a corrected file on the next change.
fn bindings() -> Option<Arc<Bindings>> {
    static CACHE: Mutex<(u32, Option<Option<Arc<Bindings>>>)> = Mutex::new((0, None));
    let changed = victory_gpu::MNK_BINDINGS_CHANGED.load(Relaxed);
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    match &cache.1 {
        None => *cache = (changed, Some(load().map(Arc::new))),
        Some(_) if cache.0 != changed => {
            cache.0 = changed;
            cache.1 = Some(load().map(Arc::new));
        }
        _ => {}
    }
    cache.1.clone().flatten()
}

pub(crate) fn enabled() -> bool {
    bindings().is_some()
}

/// The cursor is sampled on the input poll thread, not on frame delivery, so
/// slow frames do not lose movement. It is put back at the window's centre
/// each time; only a poll that really moved it produces a sample.
#[derive(Default)]
struct MouseState {
    window: usize,
    velocity: [f32; 2],
    stick: [f32; 2],
    last: Option<Instant>,
    last_motion: Option<Instant>,
    centered: bool,
}

fn mouse() -> std::sync::MutexGuard<'static, MouseState> {
    static STATE: OnceLock<Mutex<MouseState>> = OnceLock::new();
    STATE.get_or_init(Default::default).lock().unwrap()
}

fn recenter(hwnd: HWND) -> Option<[i32; 2]> {
    let mut rect = RECT::default();
    let mut cursor = POINT::default();
    // SAFETY: plain window and cursor queries on a window we checked is ours.
    unsafe {
        if wm::GetClientRect(hwnd, &mut rect) == 0 || rect.right <= 0 || rect.bottom <= 0 {
            return None;
        }
        let mut centre = POINT {
            x: rect.right / 2,
            y: rect.bottom / 2,
        };
        if ClientToScreen(hwnd, &mut centre) == 0
            || wm::GetCursorPos(&mut cursor) == 0
            || wm::GetForegroundWindow() != hwnd
        {
            return None;
        }
        let delta = [cursor.x - centre.x, cursor.y - centre.y];
        if delta != [0, 0] && wm::SetCursorPos(centre.x, centre.y) == 0 {
            return None;
        }
        Some(delta)
    }
}

impl MouseState {
    /// Filter the displacement and map it into the right stick's dead zone.
    /// Filtering before limiting keeps small, slow movements from being lost.
    fn look(&mut self, delta: [i32; 2], now: Instant, elapsed: Duration, sensitivity: f32) {
        if delta != [0, 0] {
            self.last_motion = Some(now);
        }
        if self
            .last_motion
            .is_none_or(|t| now.duration_since(t) >= QUIET)
        {
            self.velocity = [0.0; 2];
            self.stick = [0.0; 2];
            return;
        }
        let seconds = elapsed.as_secs_f32().max(1e-6);
        let weight = 1.0 - (-seconds / SMOOTHING).exp();
        for (v, pixels) in self
            .velocity
            .iter_mut()
            .zip([delta[0] as f32, -(delta[1] as f32)])
        {
            let target = pixels * sensitivity * 0.008 / seconds;
            *v += weight * (target - *v);
        }
        let speed = self.velocity[0].hypot(self.velocity[1]);
        if speed <= 0.001 {
            self.stick = [0.0; 2];
        } else {
            let gain = (0.24 + 0.76 * speed.min(1.0)) / speed;
            self.stick = self.velocity.map(|v| v * gain);
        }
    }
}

/// One poll of cursor movement. With the menu open the mouse is free: no
/// sample is taken and the filter starts fresh when the menu closes.
fn captured_mouse_delta(
    state: &mut MouseState,
    menu_open: bool,
    hwnd: HWND,
    now: Instant,
    sensitivity: f32,
) -> [i32; 2] {
    if menu_open {
        *state = MouseState::default();
        return [0, 0];
    }
    let elapsed = state
        .last
        .map_or(POLL, |last| now.saturating_duration_since(last));
    if elapsed < POLL {
        return [0, 0];
    }
    let displacement = recenter(hwnd);
    let delta = if state.centered {
        displacement.unwrap_or_default()
    } else {
        [0, 0]
    };
    state.centered = displacement.is_some();
    state.look(delta, now, elapsed, sensitivity);
    state.last = Some(now);
    delta
}

/// The profile as a pad reading, or `None` while the input path is off.
pub(super) fn sample() -> Option<PadState> {
    let b = bindings()?;
    let mut state = mouse();
    let menu_open = super::menu_takes_input();
    if menu_open {
        *state = MouseState::default();
        return Some(PadState::default());
    }
    let hwnd = unsafe { wm::GetForegroundWindow() };
    let mut pid = 0;
    // SAFETY: plain query; a null window reports process 0.
    unsafe { wm::GetWindowThreadProcessId(hwnd, &mut pid) };
    if hwnd.is_null() || pid != std::process::id() {
        *state = MouseState::default();
        return Some(PadState::default());
    }
    if state.window != hwnd as usize {
        *state = MouseState {
            window: hwnd as usize,
            ..Default::default()
        };
    }
    let _ = captured_mouse_delta(&mut state, menu_open, hwnd, Instant::now(), b.sensitivity);

    // SAFETY: a plain query of each configured virtual key or mouse button.
    let held = |vk: u8| unsafe { GetAsyncKeyState(i32::from(vk)) } < 0;
    let axis = |i: usize| u8::from(b.axes[i].iter().copied().any(held)) as f32;
    Some(PadState {
        buttons: b
            .buttons
            .iter()
            .filter(|(vk, _)| held(*vk))
            .fold(0, |all, (_, bit)| all | bit),
        left_trigger: axis(0),
        right_trigger: axis(1),
        left_x: axis(3) - axis(2),
        left_y: axis(5) - axis(4),
        right_x: state.stick[0],
        right_y: state.stick[1],
    })
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use super::*;

    #[test]
    fn profile_lines_parse_into_buttons_axes_and_sensitivity() {
        let b = parse(DEFAULT_PROFILE).expect("the bundled profile parses");
        assert!((b.sensitivity - 0.135).abs() < 1e-6);
        assert_eq!(b.axes[1], [1]); // right trigger: left mouse button
        assert_eq!(b.axes[0], [2]); // left trigger: right mouse button
        assert_eq!(b.axes[5], [b'W']);
        assert!(b.buttons.contains(&(b'F', Y)));
        assert!(b.buttons.contains(&(b'V', VIEW)));
        let custom = parse(
            "# a comment\nSensitivity = 0.5\nA = 0xA2, Mouse4\nRT = Mouse1\nY = F # inline\n",
        )
        .unwrap();
        assert!((custom.sensitivity - 0.5).abs() < 1e-6);
        assert!(custom.buttons.contains(&(0xA2, A)) && custom.buttons.contains(&(5, A)));
        assert!(custom.buttons.contains(&(b'F', Y)));
        assert_eq!(custom.axes[1], [1]);
    }

    #[test]
    fn a_profile_needs_an_explicit_opt_in() {
        assert!(!opted_in(None, None));
        assert!(!opted_in(Some(OsStr::new("0")), None));
        assert!(opted_in(Some(OsStr::new("1")), None));
        assert!(opted_in(None, Some(OsStr::new("profile.ini"))));
    }

    #[test]
    fn bad_profile_lines_are_rejected() {
        for bad in [
            "Sensitivity = 0",
            "Sensitivity = fast",
            "A = NotAKey",
            "Nowhere = W",
            "A",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        assert!(key_code("ESC").is_some());
        assert_eq!(key_code("0xFF"), None);
        assert_eq!(key_code("Nope"), None);
    }

    /// The menu flag must never reach the window functions in this test: the
    /// suppressed path returns before touching them, even with a null window.
    #[test]
    fn settings_menu_suppresses_the_captured_mouse_delta() {
        let _guard = super::super::MENU_FLAG_TEST
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let was = victory_gpu::SETTINGS_MENU_OPEN.swap(true, Ordering::Relaxed);
        let mut state = MouseState {
            velocity: [1.0, 1.0],
            stick: [1.0, 1.0],
            centered: true,
            ..Default::default()
        };
        let delta = captured_mouse_delta(
            &mut state,
            super::super::menu_takes_input(),
            std::ptr::null_mut(),
            Instant::now(),
            0.135,
        );
        assert!(super::super::menu_takes_input());
        assert_eq!(delta, [0, 0]);
        assert_eq!(state.stick, [0.0; 2]);
        assert_eq!(state.velocity, [0.0; 2]);
        assert!(!state.centered);
        victory_gpu::SETTINGS_MENU_OPEN.store(was, Ordering::Relaxed);
    }

    #[test]
    fn continuous_motion_keeps_its_direction_and_then_rests() {
        let mut state = MouseState::default();
        let start = Instant::now();
        let step = Duration::from_millis(8);
        state.look([1, 0], start, step, 0.135);
        assert!(state.stick[0] > 0.24);
        for n in 1..12 {
            state.look([20, -20], start + step * n, step, 0.135);
        }
        assert!((state.stick[0] - state.stick[1]).abs() < 0.001);
        assert!((state.stick[0].hypot(state.stick[1]) - 1.0).abs() < 0.001);
        state.look([0, 0], start + step * 12, step, 0.135);
        assert!(state.stick[0] > 0.0);
        state.look([0, 0], start + step * 17, step, 0.135);
        assert_eq!(state.stick, [0.0; 2]);
    }
}
