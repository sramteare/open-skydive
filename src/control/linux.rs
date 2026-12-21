//! The Linux uinput backend: a virtual kernel mouse and keyboard.
//!
//! Pure geometry/keyboard helpers (`Rect`, `parse_hyprctl_monitors`, `to_abs`,
//! `clamp_point`, `char_key`, `enigo_key`, `unicode_press_allowed`,
//! `combo_safe_layout`, `typed_shift`) plus [`Uinput`], which drives them
//! through `/dev/uinput` so input also reaches native Wayland windows.

use anyhow::{anyhow, bail};
use enigo::{Button, Key};
use evdev::uinput::VirtualDevice;
use evdev::{
    AbsoluteAxisCode, AbsInfo, AttributeSet, EventType, InputEvent, KeyCode, RelativeAxisCode,
    UinputAbsSetup,
};
use std::io::Read;
use std::time::{Duration, Instant};

/// A rectangle in logical (scaled) screen points: `x`, `y` are the top-left,
/// `w`, `h` the size. Hyprland reports monitor positions in logical points and
/// physical pixel sizes; everything here works in logical points.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// One entry of `hyprctl monitors -j`. `width`/`height` are physical pixels,
/// `x`/`y` are already logical, `scale` the fractional scale factor,
/// `transform` the rotation (1/3/5/7 are 90/270-degree rotations).
#[derive(serde::Deserialize)]
struct HyprMonitor {
    name: String,
    width: f64,
    height: f64,
    scale: f64,
    x: f64,
    y: f64,
    transform: i32,
    focused: bool,
}

/// Logical (scaled) size for a physical size at the scale Hyprland prints.
///
/// `hyprctl monitors -j` prints the scale with two decimals, so several of the
/// 1/120 steps Wayland uses (wp-fractional-scale-v1) can print as the value we
/// are given (1.125 prints as 1.12 or 1.13, and snapping to the nearest step
/// would pick the wrong one). Prefer the steps whose logical size comes out as
/// whole pixels, then the one closest to the printed scale; if no step fits,
/// divide by the nearest 1/120 step.
pub(crate) fn logical_size(w_px: f64, h_px: f64, scale: f64) -> (f64, f64) {
    // Best candidate so far: (k, whole, distance to the printed scale).
    let mut best: Option<(i64, bool, f64)> = None;
    let base = (scale * 120.0).round() as i64;
    for k in (base - 2)..=(base + 2) {
        if k <= 0 {
            continue;
        }
        let kf = k as f64;
        let dist = (kf / 120.0 - scale).abs();
        if dist > 0.0051 {
            continue;
        }
        let wl = w_px * 120.0 / kf;
        let hl = h_px * 120.0 / kf;
        let whole = (wl - wl.round()).abs() < 1e-6 && (hl - hl.round()).abs() < 1e-6;
        // A whole candidate always beats a non-whole one; within the same
        // class, the closer to the printed scale wins.
        let take = match best {
            Some((_, best_whole, best_dist)) => {
                if whole != best_whole {
                    whole
                } else {
                    dist < best_dist
                }
            }
            None => true,
        };
        if take {
            best = Some((k, whole, dist));
        }
    }
    let k = match best {
        Some((k, _, _)) => k as f64,
        None => (scale * 120.0).round(),
    };
    ((w_px * 120.0 / k).round(), (h_px * 120.0 / k).round())
}

/// Parse the JSON output of `hyprctl monitors -j` into the target monitor's
/// name, its rect, and the layout bounding box of all monitors.
///
/// A monitor's logical rect is `x, y` plus the logical size from
/// [`logical_size`]; when `transform` is 1, 3, 5 or 7 (rotated 90/270 degrees)
/// width and height are swapped first. The target is the monitor named `name`
/// if given, else the focused one, else the first; `layout` is the bounding
/// box of all monitors' logical rects.
///
/// # Errors
///
/// Returns an error if the input is not valid JSON, the array is empty, the
/// named monitor does not exist, or any monitor has a non-positive scale.
pub fn parse_hyprctl_monitors(
    json: &str,
    name: Option<&str>,
) -> anyhow::Result<(String, Rect, Rect)> {
    let monitors: Vec<HyprMonitor> = serde_json::from_str(json)
        .map_err(|e| anyhow::anyhow!("could not parse hyprctl monitors JSON: {e}"))?;
    if monitors.is_empty() {
        bail!("hyprctl reported no monitors");
    }

    let mut rects = Vec::with_capacity(monitors.len());
    for m in &monitors {
        if m.scale <= 0.0 {
            bail!("monitor {} has non-positive scale {}", m.name, m.scale);
        }
        let (phys_w, phys_h) = if matches!(m.transform, 1 | 3 | 5 | 7) {
            (m.height, m.width)
        } else {
            (m.width, m.height)
        };
        let (w, h) = logical_size(phys_w, phys_h, m.scale);
        rects.push(Rect {
            x: m.x,
            y: m.y,
            w,
            h,
        });
    }

    let target_idx = match name {
        Some(n) => {
            let Some(idx) = monitors.iter().position(|m| m.name == n) else {
                bail!("no monitor named {n}");
            };
            idx
        }
        None => monitors.iter().position(|m| m.focused).unwrap_or(0),
    };

    let min_x = rects.iter().fold(f64::INFINITY, |acc, r| acc.min(r.x));
    let min_y = rects.iter().fold(f64::INFINITY, |acc, r| acc.min(r.y));
    let max_x = rects
        .iter()
        .fold(f64::NEG_INFINITY, |acc, r| acc.max(r.x + r.w));
    let max_y = rects
        .iter()
        .fold(f64::NEG_INFINITY, |acc, r| acc.max(r.y + r.h));
    let layout = Rect {
        x: min_x,
        y: min_y,
        w: max_x - min_x,
        h: max_y - min_y,
    };

    Ok((
        monitors[target_idx].name.clone(),
        rects[target_idx],
        layout,
    ))
}

/// Convert a point relative to `target`'s top-left into absolute uinput axis
/// values scaled to `0..=max` over the whole `layout` box.
///
/// `(x, y)` are relative to the target monitor's top-left. They are shifted
/// into layout coordinates (`gx = target.x + x`), aimed at the centre of the
/// pixel (`+ 0.5`), then mapped onto `0..=max + 1` per axis — libinput scales
/// by `max + 1` and floors, so aiming at a pixel's left edge can land one
/// pixel short — and clamped.
pub fn to_abs(x: f64, y: f64, target: Rect, layout: Rect, max: i32) -> (i32, i32) {
    let gx = target.x + x + 0.5;
    let gy = target.y + y + 0.5;
    let span = (max + 1) as f64;
    let ax = ((gx - layout.x) / layout.w * span).floor() as i32;
    let ay = ((gy - layout.y) / layout.h * span).floor() as i32;
    (ax.clamp(0, max), ay.clamp(0, max))
}

/// Clamp a point relative to a monitor's top-left into that monitor: the
/// pointer may sit on another monitor, and an unclamped point would make a
/// move ease in from off-screen. `size` is the monitor's logical size.
fn clamp_point(pos: (i32, i32), size: (i32, i32)) -> (i32, i32) {
    let (w, h) = size;
    (
        pos.0.clamp(0, (w - 1).max(0)),
        pos.1.clamp(0, (h - 1).max(0)),
    )
}

/// Map a character to its US-layout key and whether Shift is required.
///
/// Covers a-z, A-Z (Shift), 0-9, space, the punctuation row and its shifted
/// forms, plus `'\n'` (Enter) and `'\t'` (Tab). Anything else (accented
/// letters, emoji, ...) returns `None`; there is no fallback key.
pub fn char_key(c: char) -> Option<(KeyCode, bool)> {
    let (key, shift) = match c {
        'a' => (KeyCode::KEY_A, false),
        'b' => (KeyCode::KEY_B, false),
        'c' => (KeyCode::KEY_C, false),
        'd' => (KeyCode::KEY_D, false),
        'e' => (KeyCode::KEY_E, false),
        'f' => (KeyCode::KEY_F, false),
        'g' => (KeyCode::KEY_G, false),
        'h' => (KeyCode::KEY_H, false),
        'i' => (KeyCode::KEY_I, false),
        'j' => (KeyCode::KEY_J, false),
        'k' => (KeyCode::KEY_K, false),
        'l' => (KeyCode::KEY_L, false),
        'm' => (KeyCode::KEY_M, false),
        'n' => (KeyCode::KEY_N, false),
        'o' => (KeyCode::KEY_O, false),
        'p' => (KeyCode::KEY_P, false),
        'q' => (KeyCode::KEY_Q, false),
        'r' => (KeyCode::KEY_R, false),
        's' => (KeyCode::KEY_S, false),
        't' => (KeyCode::KEY_T, false),
        'u' => (KeyCode::KEY_U, false),
        'v' => (KeyCode::KEY_V, false),
        'w' => (KeyCode::KEY_W, false),
        'x' => (KeyCode::KEY_X, false),
        'y' => (KeyCode::KEY_Y, false),
        'z' => (KeyCode::KEY_Z, false),
        'A' => (KeyCode::KEY_A, true),
        'B' => (KeyCode::KEY_B, true),
        'C' => (KeyCode::KEY_C, true),
        'D' => (KeyCode::KEY_D, true),
        'E' => (KeyCode::KEY_E, true),
        'F' => (KeyCode::KEY_F, true),
        'G' => (KeyCode::KEY_G, true),
        'H' => (KeyCode::KEY_H, true),
        'I' => (KeyCode::KEY_I, true),
        'J' => (KeyCode::KEY_J, true),
        'K' => (KeyCode::KEY_K, true),
        'L' => (KeyCode::KEY_L, true),
        'M' => (KeyCode::KEY_M, true),
        'N' => (KeyCode::KEY_N, true),
        'O' => (KeyCode::KEY_O, true),
        'P' => (KeyCode::KEY_P, true),
        'Q' => (KeyCode::KEY_Q, true),
        'R' => (KeyCode::KEY_R, true),
        'S' => (KeyCode::KEY_S, true),
        'T' => (KeyCode::KEY_T, true),
        'U' => (KeyCode::KEY_U, true),
        'V' => (KeyCode::KEY_V, true),
        'W' => (KeyCode::KEY_W, true),
        'X' => (KeyCode::KEY_X, true),
        'Y' => (KeyCode::KEY_Y, true),
        'Z' => (KeyCode::KEY_Z, true),
        '0' => (KeyCode::KEY_0, false),
        '1' => (KeyCode::KEY_1, false),
        '2' => (KeyCode::KEY_2, false),
        '3' => (KeyCode::KEY_3, false),
        '4' => (KeyCode::KEY_4, false),
        '5' => (KeyCode::KEY_5, false),
        '6' => (KeyCode::KEY_6, false),
        '7' => (KeyCode::KEY_7, false),
        '8' => (KeyCode::KEY_8, false),
        '9' => (KeyCode::KEY_9, false),
        ' ' => (KeyCode::KEY_SPACE, false),
        '\n' => (KeyCode::KEY_ENTER, false),
        '\r' => (KeyCode::KEY_ENTER, false),
        '\t' => (KeyCode::KEY_TAB, false),
        '`' => (KeyCode::KEY_GRAVE, false),
        '-' => (KeyCode::KEY_MINUS, false),
        '=' => (KeyCode::KEY_EQUAL, false),
        '[' => (KeyCode::KEY_LEFTBRACE, false),
        ']' => (KeyCode::KEY_RIGHTBRACE, false),
        '\\' => (KeyCode::KEY_BACKSLASH, false),
        ';' => (KeyCode::KEY_SEMICOLON, false),
        '\'' => (KeyCode::KEY_APOSTROPHE, false),
        ',' => (KeyCode::KEY_COMMA, false),
        '.' => (KeyCode::KEY_DOT, false),
        '/' => (KeyCode::KEY_SLASH, false),
        '~' => (KeyCode::KEY_GRAVE, true),
        '_' => (KeyCode::KEY_MINUS, true),
        '+' => (KeyCode::KEY_EQUAL, true),
        '{' => (KeyCode::KEY_LEFTBRACE, true),
        '}' => (KeyCode::KEY_RIGHTBRACE, true),
        '|' => (KeyCode::KEY_BACKSLASH, true),
        ':' => (KeyCode::KEY_SEMICOLON, true),
        '"' => (KeyCode::KEY_APOSTROPHE, true),
        '<' => (KeyCode::KEY_COMMA, true),
        '>' => (KeyCode::KEY_DOT, true),
        '?' => (KeyCode::KEY_SLASH, true),
        '!' => (KeyCode::KEY_1, true),
        '@' => (KeyCode::KEY_2, true),
        '#' => (KeyCode::KEY_3, true),
        '$' => (KeyCode::KEY_4, true),
        '%' => (KeyCode::KEY_5, true),
        '^' => (KeyCode::KEY_6, true),
        '&' => (KeyCode::KEY_7, true),
        '*' => (KeyCode::KEY_8, true),
        '(' => (KeyCode::KEY_9, true),
        ')' => (KeyCode::KEY_0, true),
        _ => return None,
    };
    Some((key, shift))
}

/// The Shift flag a typed character needs with CapsLock taken into account:
/// CapsLock inverts the case of letters, so the flag flips for letters and
/// stays as it is for everything else (digits and punctuation have no case).
fn typed_shift(c: char, shift: bool, capslock_on: bool) -> bool {
    if capslock_on && c.is_ascii_alphabetic() {
        !shift
    } else {
        shift
    }
}

/// Map an enigo key to its keycode and whether it needs Shift.
///
/// Covers exactly the keys `name_to_key` in the controller can produce.
/// Anything else (Numlock, ... or characters off the US layout) is `None`;
/// callers report that rather than guessing a key.
pub fn enigo_key(k: Key) -> Option<(KeyCode, bool)> {
    match k {
        Key::Meta => Some((KeyCode::KEY_LEFTMETA, false)),
        Key::Control => Some((KeyCode::KEY_LEFTCTRL, false)),
        Key::Alt => Some((KeyCode::KEY_LEFTALT, false)),
        Key::Shift => Some((KeyCode::KEY_LEFTSHIFT, false)),
        Key::Return => Some((KeyCode::KEY_ENTER, false)),
        Key::Escape => Some((KeyCode::KEY_ESC, false)),
        Key::Tab => Some((KeyCode::KEY_TAB, false)),
        Key::Space => Some((KeyCode::KEY_SPACE, false)),
        Key::Backspace => Some((KeyCode::KEY_BACKSPACE, false)),
        Key::Delete => Some((KeyCode::KEY_DELETE, false)),
        Key::UpArrow => Some((KeyCode::KEY_UP, false)),
        Key::DownArrow => Some((KeyCode::KEY_DOWN, false)),
        Key::LeftArrow => Some((KeyCode::KEY_LEFT, false)),
        Key::RightArrow => Some((KeyCode::KEY_RIGHT, false)),
        Key::Home => Some((KeyCode::KEY_HOME, false)),
        Key::End => Some((KeyCode::KEY_END, false)),
        Key::PageUp => Some((KeyCode::KEY_PAGEUP, false)),
        Key::PageDown => Some((KeyCode::KEY_PAGEDOWN, false)),
        Key::CapsLock => Some((KeyCode::KEY_CAPSLOCK, false)),
        Key::F1 => Some((KeyCode::KEY_F1, false)),
        Key::F2 => Some((KeyCode::KEY_F2, false)),
        Key::F3 => Some((KeyCode::KEY_F3, false)),
        Key::F4 => Some((KeyCode::KEY_F4, false)),
        Key::F5 => Some((KeyCode::KEY_F5, false)),
        Key::F6 => Some((KeyCode::KEY_F6, false)),
        Key::F7 => Some((KeyCode::KEY_F7, false)),
        Key::F8 => Some((KeyCode::KEY_F8, false)),
        Key::F9 => Some((KeyCode::KEY_F9, false)),
        Key::F10 => Some((KeyCode::KEY_F10, false)),
        Key::F11 => Some((KeyCode::KEY_F11, false)),
        Key::F12 => Some((KeyCode::KEY_F12, false)),
        Key::Unicode(c) => char_key(c),
        _ => None,
    }
}

/// The modifiers a combo can hold down: the device advertises only the left
/// ones ([`setup_keys`]), and [`enigo_key`] produces only those. A character
/// press with one of them held is a shortcut, not typed text.
const MODIFIER_CODES: [KeyCode; 4] = [
    KeyCode::KEY_LEFTCTRL,
    KeyCode::KEY_LEFTSHIFT,
    KeyCode::KEY_LEFTALT,
    KeyCode::KEY_LEFTMETA,
];

/// Whether a `Key::Unicode` press may go out on the active layout: a combo
/// (a modifier held down) only goes on a layout whose letters are in the US
/// positions — evdev codes are US key positions, and Hyprland applies the
/// active layout on top, so on a Latin layout with the letters elsewhere
/// (French AZERTY, German QWERTZ) the app sees a different shortcut; a
/// layout without Latin letters is fine, apps fall back to the Latin keysym
/// (see [`combo_safe_layout`]). A lone character is typed text and only goes
/// on a confirmed US layout.
fn unicode_press_allowed(modified: bool, layout_us: bool, combo_safe: bool) -> bool {
    if modified {
        combo_safe
    } else {
        layout_us
    }
}

/// Name advertised for the virtual device (visible in input device lists).
pub const DEVICE_NAME: &str = "open-skydive virtual input";

/// The name Hyprland gives the virtual keyboard: [`DEVICE_NAME`] lowercased
/// with spaces replaced by '-'.
const KEYBOARD_NAME: &str = "open-skydive-virtual-input";

/// Absolute axis range: every position maps onto `0..=ABS_MAX` per axis.
const ABS_MAX: i32 = 65535;

/// Every key the virtual device advertises: the mouse buttons, Shift (shifted
/// characters and Shift combos press it), and everything `char_key` and
/// `enigo_key` can return.
fn setup_keys() -> AttributeSet<KeyCode> {
    const CODES: &[KeyCode] = &[
        KeyCode::BTN_LEFT,
        KeyCode::BTN_RIGHT,
        KeyCode::BTN_MIDDLE,
        KeyCode::KEY_LEFTCTRL,
        KeyCode::KEY_LEFTSHIFT,
        KeyCode::KEY_LEFTALT,
        KeyCode::KEY_LEFTMETA,
        KeyCode::KEY_ESC,
        KeyCode::KEY_1,
        KeyCode::KEY_2,
        KeyCode::KEY_3,
        KeyCode::KEY_4,
        KeyCode::KEY_5,
        KeyCode::KEY_6,
        KeyCode::KEY_7,
        KeyCode::KEY_8,
        KeyCode::KEY_9,
        KeyCode::KEY_0,
        KeyCode::KEY_MINUS,
        KeyCode::KEY_EQUAL,
        KeyCode::KEY_BACKSPACE,
        KeyCode::KEY_TAB,
        KeyCode::KEY_Q,
        KeyCode::KEY_W,
        KeyCode::KEY_E,
        KeyCode::KEY_R,
        KeyCode::KEY_T,
        KeyCode::KEY_Y,
        KeyCode::KEY_U,
        KeyCode::KEY_I,
        KeyCode::KEY_O,
        KeyCode::KEY_P,
        KeyCode::KEY_LEFTBRACE,
        KeyCode::KEY_RIGHTBRACE,
        KeyCode::KEY_ENTER,
        KeyCode::KEY_A,
        KeyCode::KEY_S,
        KeyCode::KEY_D,
        KeyCode::KEY_F,
        KeyCode::KEY_G,
        KeyCode::KEY_H,
        KeyCode::KEY_J,
        KeyCode::KEY_K,
        KeyCode::KEY_L,
        KeyCode::KEY_SEMICOLON,
        KeyCode::KEY_APOSTROPHE,
        KeyCode::KEY_GRAVE,
        KeyCode::KEY_BACKSLASH,
        KeyCode::KEY_Z,
        KeyCode::KEY_X,
        KeyCode::KEY_C,
        KeyCode::KEY_V,
        KeyCode::KEY_B,
        KeyCode::KEY_N,
        KeyCode::KEY_M,
        KeyCode::KEY_COMMA,
        KeyCode::KEY_DOT,
        KeyCode::KEY_SLASH,
        KeyCode::KEY_SPACE,
        KeyCode::KEY_CAPSLOCK,
        KeyCode::KEY_F1,
        KeyCode::KEY_F2,
        KeyCode::KEY_F3,
        KeyCode::KEY_F4,
        KeyCode::KEY_F5,
        KeyCode::KEY_F6,
        KeyCode::KEY_F7,
        KeyCode::KEY_F8,
        KeyCode::KEY_F9,
        KeyCode::KEY_F10,
        KeyCode::KEY_F11,
        KeyCode::KEY_F12,
        KeyCode::KEY_HOME,
        KeyCode::KEY_UP,
        KeyCode::KEY_PAGEUP,
        KeyCode::KEY_LEFT,
        KeyCode::KEY_RIGHT,
        KeyCode::KEY_END,
        KeyCode::KEY_DOWN,
        KeyCode::KEY_PAGEDOWN,
        KeyCode::KEY_DELETE,
    ];
    let mut keys = AttributeSet::new();
    for &code in CODES {
        keys.insert(code);
    }
    keys
}

/// A virtual kernel mouse and keyboard driven through `/dev/uinput`.
///
/// Moves are reported as absolute positions across the whole monitor layout,
/// so they reach native Wayland windows (which enigo cannot drive); buttons
/// and keys are kernel key events.
pub struct Uinput {
    dev: VirtualDevice,
    /// The target monitor's name: actions are relative to it, and layout
    /// refreshes re-find it by this name.
    name: String,
    /// The monitor actions are relative to (the focused one).
    target: Rect,
    /// Bounding box of all monitors, in the same logical points.
    layout: Rect,
    /// Last known cursor position, in `target`-relative points; refreshed on
    /// every successful `hyprctl cursorpos` read and the fallback when a read
    /// fails.
    last: std::cell::Cell<(i32, i32)>,
    /// Keys and buttons held down on the device, so an error cannot leave
    /// them stuck.
    held: HeldKeys,
    /// When the monitor layout was last read; [`Uinput::refresh`] re-reads it
    /// at most every 2 s.
    fresh_at: Instant,
    /// When the US keyboard layout was last confirmed; only a confirmed
    /// layout is cached, for 2 s.
    layout_checked_at: Option<Instant>,
    /// When a combo-safe layout was last confirmed; only a confirmed layout
    /// is cached, for 2 s (see [`Uinput::ensure_combo_layout`]).
    combo_checked_at: Option<Instant>,
}

/// Run `hyprctl` with stdout piped and stderr nulled, waiting at most 1 s: a
/// hung hyprctl must not stall input forever. `None` if it cannot be spawned,
/// exits non-zero, or times out (the child is killed); `Some(stdout)` on
/// success. Screen capture uses it too (see `crate::capture::linux`).
pub(crate) fn hyprctl(args: &[&str]) -> Option<String> {
    let mut cmd = std::process::Command::new("hyprctl");
    cmd.args(args);
    run_capped(cmd, Duration::from_secs(1))
}

/// Run `cmd` with stdout piped and stderr nulled, waiting at most `timeout`:
/// a hung child must not stall the caller forever. `None` if it cannot be
/// spawned, exits non-zero, or times out (the child is killed); `Some(stdout)`
/// on success.
///
/// stdout is read on its own thread while the child runs: output larger than
/// the pipe buffer (~64 KB) would otherwise block the child on the full pipe
/// until the timeout kills it, and the output would be lost with it.
fn run_capped(mut cmd: std::process::Command, timeout: Duration) -> Option<String> {
    let mut child = cmd
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    // Read stdout while waiting for the child, so a full pipe cannot block
    // it. The reader ends when the child closes stdout, which happens on
    // exit, on the kill below, and on the wait's error path alike.
    let reader = std::thread::spawn(move || {
        let mut out = String::new();
        let ok = stdout.read_to_string(&mut out).is_ok();
        (ok, out)
    });
    let deadline = Instant::now() + timeout;
    let mut status = None;
    loop {
        match child.try_wait() {
            Ok(Some(s)) => {
                status = Some(s);
                break;
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => break,
        }
    }
    let Some(status) = status else {
        // Timed out (or the wait failed): kill it so nothing is left behind;
        // the reader sees the closed pipe and finishes.
        let _ = child.kill();
        let _ = child.wait();
        let _ = reader.join();
        return None;
    };
    if !status.success() {
        let _ = reader.join();
        return None;
    }
    let (ok, out) = reader.join().ok()?;
    if !ok {
        return None;
    }
    Some(out)
}

/// The cursor position from `hyprctl cursorpos`, in global logical points;
/// `None` if the command cannot be run or its output parsed. The output looks
/// like "3416, 799".
fn cursorpos() -> Option<(f64, f64)> {
    let text = hyprctl(&["cursorpos"])?;
    let mut parts = text.split(',');
    let (Some(xs), Some(ys)) = (parts.next(), parts.next()) else {
        return None;
    };
    let (Ok(x), Ok(y)) = (xs.trim().parse::<f64>(), ys.trim().parse::<f64>()) else {
        return None;
    };
    Some((x, y))
}

/// The `active_keymap` Hyprland reports for the keyboard named `device` in
/// `hyprctl devices -j` output; `None` if it is not listed or the JSON cannot
/// be parsed.
fn active_keymap(devices_json: &str, device: &str) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct Devices {
        keyboards: Vec<Keyboard>,
    }
    #[derive(serde::Deserialize)]
    struct Keyboard {
        name: String,
        active_keymap: String,
    }
    let devices: Devices = serde_json::from_str(devices_json).ok()?;
    devices
        .keyboards
        .iter()
        .find(|k| k.name == device)
        .map(|k| k.active_keymap.clone())
}

/// Whether the keyboard named `device` uses the US layout, per
/// `hyprctl devices -j` output; `None` if it cannot be told.
fn layout_is_us(devices_json: &str, device: &str) -> Option<bool> {
    active_keymap(devices_json, device).map(|k| k == "English (US)")
}

/// Whether combos (a modifier held plus a character) may go out on the
/// layout `keymap` describes — Hyprland's `active_keymap`, e.g. "English
/// (US)", "French (AZERTY)", "German (no dead keys)". The codes sent are US
/// key positions and Hyprland applies the layout on top, so combos are right
/// on layouts whose letters sit in the US positions, and on layouts without
/// Latin letters (apps fall back to the Latin keysym), but wrong on other
/// Latin layouts, where the app sees a different shortcut. The keymap is
/// split into the base name (before " (") and the variant (inside the
/// parentheses, possibly absent); anything unknown fails closed, including an
/// unknown variant of a known layout: "Polish" is fine, "Polish (Germany, no
/// dead keys)" is QWERTZ. Checked against the key positions in
/// xkeyboard-config's symbols files.
fn combo_safe_layout(keymap: &str) -> bool {
    // Non-Latin scripts: no Latin letters to move, so combos fall back to
    // the Latin keysym in apps and are safe.
    const NON_LATIN: [&str; 36] = [
        "Russian",
        "Ukrainian",
        "Belarusian",
        "Bulgarian",
        "Macedonian",
        "Greek",
        "Hebrew",
        "Arabic",
        "Persian",
        "Georgian",
        "Armenian",
        "Thai",
        "Kazakh",
        "Kyrgyz",
        "Mongolian",
        "Tajik",
        "Hindi",
        "Bengali",
        "Tamil",
        "Telugu",
        "Kannada",
        "Malayalam",
        "Gujarati",
        "Punjabi",
        "Nepali",
        "Sinhala",
        "Khmer",
        "Lao",
        "Burmese",
        "Amharic",
        "Tibetan",
        "Uyghur",
        "Urdu",
        "Pashto",
        "Dhivehi",
        "Korean",
    ];
    // Bases whose letters sit in the US positions, on their own or with a
    // variant made only of `KEEPS_POSITIONS` parts.
    const US_POSITIONS: [&str; 31] = [
        "English",
        "Spanish",
        "Portuguese",
        "Italian",
        "Swedish",
        "Norwegian",
        "Danish",
        "Finnish",
        "Dutch",
        "Polish",
        "Latvian",
        "Lithuanian",
        "Estonian",
        "Romanian",
        "Icelandic",
        "Irish",
        "Maltese",
        "Indonesian",
        "Vietnamese",
        "Filipino",
        "Esperanto",
        "Turkish",
        "Chinese",
        "Japanese",
        "Faroese",
        "Catalan",
        "Galician",
        "Basque",
        "Welsh",
        "Afrikaans",
        "Swahili",
    ];
    // The comma-separated parts of variants that leave the letters alone.
    const KEEPS_POSITIONS: [&str; 67] = [
        // Countries and languages.
        "us",
        "uk",
        "australia",
        "brazil",
        "cameroon",
        "canada",
        "ghana",
        "gillbt",
        "india",
        "kenya",
        "latin",
        "latin american",
        "mali",
        "multilingual",
        "new zealand",
        "nigeria",
        "south africa",
        "spain",
        "tanzania",
        // Keyboards and systems.
        "abc",
        "ansi",
        "ibm",
        "ibm 142",
        "ibm/lenovo thinkpad",
        "iso",
        "macbook pro",
        "macintosh",
        "oadg 109a",
        "sun type 6",
        "sun type 6/7",
        "us map",
        "windows",
        // Dead keys, symbols and digits.
        "alt.",
        "alt. intl.",
        "altgr unicode combining",
        "apostrophe",
        "dead quotes",
        "dead tilde",
        "euro on 5",
        "extended",
        "intl.",
        "no dead keys",
        "sun dead keys",
        "symbolic",
        "the divide/multiply toggle the layout",
        "tilde",
        "western european altgr dead keys",
        "with altgr dead keys",
        "with altgr overrides",
        "with dead keys",
        "with middle-dot l",
        "with rupee",
        // Editions.
        "adapted",
        "alt-q",
        "british keyboard",
        "classic",
        "legacy",
        "standard",
        "unicodeexpert",
        // Another script: no Latin letters to move.
        "arab melayu",
        "arab pegon",
        "baybayin",
        "extended phonetic",
        "kana",
        "modern cyrillic",
        "phonetic",
        "qwerty",
    ];
    // Variants that would pass by their parts but do move letters.
    const EXCEPTIONS: [&str; 3] = [
        "Italian (Macintosh)", // W and Z swapped
        "Romanian (Windows)",  // QWERTZ
        "Sinhala (US)",        // D on Q
    ];
    // Variants that move the letters whatever the base, and the Turkish F
    // variant: never safe.
    const MOVED: [&str; 10] = [
        "dvorak",
        "colemak",
        "workman",
        "norman",
        "bepo",
        "bépo",
        "azerty",
        "qwertz",
        "capewell",
        "germany", // "Russian (Germany, phonetic)": QWERTZ underneath
    ];
    if EXCEPTIONS.contains(&keymap) {
        return false;
    }
    let (base, variant) = match keymap.split_once(" (") {
        Some((base, rest)) => (base, rest.strip_suffix(')').unwrap_or(rest)),
        None => (keymap, ""),
    };
    let variant = variant.to_lowercase();
    if MOVED.iter().any(|v| variant.contains(v)) || variant.eq_ignore_ascii_case("f") {
        return false;
    }
    // Malay is excluded from the US-position bases: its Jawi form is Arabic
    // script, so it counts as non-Latin.
    if NON_LATIN.contains(&base) || base == "Malay" {
        return true;
    }
    // Serbian is only safe in its Cyrillic form; "(Latin)" moves the letters.
    if base == "Serbian" && !variant.contains("latin") {
        return true;
    }
    // A variant that says QWERTY keeps the US positions.
    if variant.contains("qwerty") {
        return true;
    }
    US_POSITIONS.contains(&base)
        && (variant.is_empty() || variant.split(", ").all(|part| KEEPS_POSITIONS.contains(&part)))
}

/// A fresh `hyprctl devices -j` read: the virtual keyboard's active keymap,
/// whether it is the US layout, and whether combos are safe on it (see
/// [`combo_safe_layout`]); `None` if that cannot be told (the command failed,
/// the JSON is bad, or the keyboard is not listed).
fn read_layout() -> Option<(String, bool, bool)> {
    let json = hyprctl(&["devices", "-j"])?;
    let keymap = active_keymap(&json, KEYBOARD_NAME)?;
    let us = layout_is_us(&json, KEYBOARD_NAME) == Some(true);
    let combo_safe = combo_safe_layout(&keymap);
    Some((keymap, us, combo_safe))
}

/// Whether CapsLock is on, read from the sysfs LED: any `/sys/class/leds`
/// entry named `*::capslock` whose `brightness` holds a non-zero value means
/// on. The virtual device's own LED state cannot be read — evdev's
/// `VirtualDeviceBuilder` has no LED setup, so the device is created without
/// LEDs — so the system LED is the source.
///
/// `None` when no such LED exists or the directory cannot be read; callers
/// then treat CapsLock as off.
fn capslock_led_on() -> Option<bool> {
    let entries = std::fs::read_dir("/sys/class/leds").ok()?;
    let mut seen = false;
    let mut on = false;
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().ends_with("::capslock") {
            continue;
        }
        seen = true;
        // Any non-zero brightness means on; a file that cannot be read or
        // parsed counts as off for that entry.
        if let Ok(value) = std::fs::read_to_string(entry.path().join("brightness"))
            && value.trim().parse::<u32>().is_ok_and(|v| v != 0)
        {
            on = true;
        }
    }
    seen.then_some(on)
}

/// The key and button codes currently held down on the device, so a failed
/// action cannot leave them stuck. Pure bookkeeping; the emitting happens in
/// [`Uinput::emit_key`].
#[derive(Default)]
struct HeldKeys {
    /// Pressed codes in press order; a code appears at most once.
    codes: Vec<u16>,
}

impl HeldKeys {
    fn press(&mut self, code: u16) {
        if !self.codes.contains(&code) {
            self.codes.push(code);
        }
    }

    fn release(&mut self, code: u16) {
        self.codes.retain(|&c| c != code);
    }

    /// Everything still held, most recently pressed first; empties the set.
    fn drain(&mut self) -> Vec<u16> {
        let mut out = std::mem::take(&mut self.codes);
        out.reverse();
        out
    }

    /// A copy of the codes held now, to compare against later.
    fn snapshot(&self) -> Vec<u16> {
        self.codes.clone()
    }

    /// The codes held now that were not in `snapshot`, in held order: what
    /// changed since the snapshot was taken.
    fn pressed_since(&self, snapshot: &[u16]) -> Vec<u16> {
        self.codes
            .iter()
            .copied()
            .filter(|code| !snapshot.contains(code))
            .collect()
    }
}

impl Uinput {
    /// Ask Hyprland for the monitor layout, then create the virtual device on
    /// the focused monitor.
    ///
    /// # Errors
    ///
    /// Fails if `hyprctl` cannot be run or reports no monitors, or if
    /// `/dev/uinput` cannot be opened or set up; callers are expected to fall
    /// back to enigo in that case.
    pub fn new() -> anyhow::Result<Self> {
        Self::on_monitor(None)
    }

    /// Like [`Uinput::new`], but on the monitor named `name` (the focused one
    /// when `None`).
    pub fn on_monitor(name: Option<&str>) -> anyhow::Result<Self> {
        let stdout = hyprctl(&["monitors", "-j"])
            .ok_or_else(|| anyhow!("hyprctl monitors failed or timed out"))?;
        let (name, target, layout) = parse_hyprctl_monitors(&stdout, name)?;

        let keys = setup_keys();
        let mut rels: AttributeSet<RelativeAxisCode> = AttributeSet::new();
        for code in [RelativeAxisCode::REL_WHEEL, RelativeAxisCode::REL_HWHEEL] {
            rels.insert(code);
        }
        let dev = VirtualDevice::builder()
            .map_err(|e| anyhow!("cannot open /dev/uinput: {e}"))?
            .name(DEVICE_NAME)
            .with_keys(&keys)
            .map_err(|e| anyhow!("cannot register keys on the virtual device: {e}"))?
            .with_absolute_axis(&UinputAbsSetup::new(
                AbsoluteAxisCode::ABS_X,
                AbsInfo::new(0, 0, ABS_MAX, 0, 0, 1),
            ))
            .map_err(|e| anyhow!("cannot register the ABS_X axis: {e}"))?
            .with_absolute_axis(&UinputAbsSetup::new(
                AbsoluteAxisCode::ABS_Y,
                AbsInfo::new(0, 0, ABS_MAX, 0, 0, 1),
            ))
            .map_err(|e| anyhow!("cannot register the ABS_Y axis: {e}"))?
            .with_relative_axes(&rels)
            .map_err(|e| anyhow!("cannot register the scroll axes: {e}"))?
            .build()
            .map_err(|e| anyhow!("cannot create the virtual device: {e}"))?;
        // Compositors need a moment to notice a new device before its first
        // events reach them.
        std::thread::sleep(Duration::from_millis(250));
        // Seed the fallback from the real cursor position; the target's centre
        // if that read fails. Clamped into the target: the pointer may start
        // on another monitor.
        let size = (target.w.round() as i32, target.h.round() as i32);
        let last = match cursorpos() {
            Some((x, y)) => clamp_point(
                ((x - target.x).round() as i32, (y - target.y).round() as i32),
                size,
            ),
            None => clamp_point(
                ((target.w / 2.0).round() as i32, (target.h / 2.0).round() as i32),
                size,
            ),
        };
        // Screen capture aims at this monitor too (see `target_output`).
        set_target(&name);
        Ok(Self {
            dev,
            name,
            target,
            layout,
            last: std::cell::Cell::new(last),
            held: HeldKeys::default(),
            fresh_at: Instant::now(),
            layout_checked_at: None,
            combo_checked_at: None,
        })
    }

    /// Target monitor size in logical points (the coordinate space of actions).
    pub fn screen_size(&self) -> (i32, i32) {
        (self.target.w.round() as i32, self.target.h.round() as i32)
    }

    /// Current cursor position relative to the target monitor's top-left,
    /// clamped into it: the pointer may sit on another monitor, and an
    /// unclamped start would make a move ease in from off-screen.
    ///
    /// Reads `hyprctl cursorpos` (global logical points) and remembers the
    /// result; on any failure returns the last position seen, clamped too.
    pub fn cursor(&self) -> (i32, i32) {
        let size = self.screen_size();
        if let Some((x, y)) = cursorpos() {
            let pos = clamp_point(
                ((x - self.target.x).round() as i32, (y - self.target.y).round() as i32),
                size,
            );
            self.last.set(pos);
            return pos;
        }
        clamp_point(self.last.get(), size)
    }

    /// Re-read the monitor layout at most every 2 s, so a scale change,
    /// rotation, rearrange or unplug is picked up mid-session. The target
    /// monitor may be gone by then; fall back to the focused one.
    fn refresh(&mut self) {
        if self.fresh_at.elapsed() < Duration::from_secs(2) {
            return;
        }
        // Set even when the read fails, so a broken hyprctl is not retried on
        // every move.
        self.fresh_at = Instant::now();
        let Some(json) = hyprctl(&["monitors", "-j"]) else {
            return;
        };
        match parse_hyprctl_monitors(&json, Some(&self.name)) {
            Ok((_name, target, layout)) => {
                self.target = target;
                self.layout = layout;
                // Screen capture aims at this monitor too (see
                // `target_output`).
                set_target(&self.name);
            }
            // The named monitor is gone (or the data is unusable): try the
            // focused one; if that fails too, keep the old values.
            Err(_) => {
                if let Ok((name, target, layout)) = parse_hyprctl_monitors(&json, None) {
                    log::warn!(
                        "target monitor {} is gone; using {name} instead",
                        self.name
                    );
                    self.name = name;
                    self.target = target;
                    self.layout = layout;
                    // The old `last` is relative to the old monitor.
                    self.last.set((
                        (target.w / 2.0).round() as i32,
                        (target.h / 2.0).round() as i32,
                    ));
                    set_target(&self.name);
                }
            }
        }
    }

    /// Whether a modifier is held down on the device: a character press with
    /// one held is a combo, not typed text (see [`unicode_press_allowed`]).
    fn holds_modifier(&self) -> bool {
        self.held
            .codes
            .iter()
            .any(|code| MODIFIER_CODES.contains(&KeyCode(*code)))
    }

    /// Whether a layout read within the 2 s cache confirmed the US layout;
    /// only a confirmed layout is cached (see [`Uinput::ensure_us_layout`]).
    fn layout_us_confirmed(&self) -> bool {
        self.layout_checked_at
            .is_some_and(|at| at.elapsed() < Duration::from_secs(2))
    }

    /// Whether a layout read within the 2 s cache confirmed a layout whose
    /// letters are in the US positions (see [`combo_safe_layout`]); a
    /// confirmed US layout counts as combo-safe too.
    fn combo_safe_confirmed(&self) -> bool {
        self.layout_us_confirmed()
            || self.combo_checked_at.is_some_and(|at| at.elapsed() < Duration::from_secs(2))
    }

    /// Refuse typed text unless the virtual keyboard is confirmed on a US
    /// layout: the codes sent are US-layout codes, and Hyprland applies the
    /// user's layout on top (on German QWERTZ, "yes" would come out "zes").
    /// Character presses that are combos go through
    /// [`Uinput::ensure_combo_layout`] instead. Only a confirmed US layout is
    /// cached, for 2 s; a verdict that cannot be told is re-read once after
    /// 200 ms, then refused — the check fails closed.
    fn ensure_us_layout(&mut self) -> anyhow::Result<()> {
        if self
            .layout_checked_at
            .is_some_and(|at| at.elapsed() < Duration::from_secs(2))
        {
            return Ok(());
        }
        match read_layout() {
            Some((_, true, _)) => {
                self.layout_checked_at = Some(Instant::now());
                Ok(())
            }
            Some((keymap, _, _)) => bail!(
                "typing text needs the English (US) keyboard layout (active: {keymap}); \
                 switch layout or use enigo"
            ),
            None => {
                // Cannot tell yet (hyprctl failed, bad JSON, or the keyboard
                // is not listed yet): give it a moment and re-read once,
                // ignoring the cache.
                std::thread::sleep(Duration::from_millis(200));
                if read_layout().is_some_and(|(_, us, _)| us) {
                    self.layout_checked_at = Some(Instant::now());
                    return Ok(());
                }
                bail!(
                    "typing text needs the English (US) keyboard layout (active: could not \
                     be read); switch layout or use enigo"
                )
            }
        }
    }

    /// Refuse combos (a modifier held plus a character) unless the active
    /// layout keeps its letters in the US positions: the codes sent are US
    /// positions, and Hyprland applies the user's layout on top, so on a
    /// Latin layout with the letters elsewhere (French AZERTY, German QWERTZ)
    /// the app sees a different shortcut. Layouts without Latin letters are
    /// fine — apps fall back to the Latin keysym (see [`combo_safe_layout`]).
    /// Only a confirmed combo-safe layout is cached, for 2 s; a verdict that
    /// cannot be told is re-read once after 200 ms, then refused — the check
    /// fails closed.
    fn ensure_combo_layout(&mut self, combo: char) -> anyhow::Result<()> {
        if self
            .combo_checked_at
            .is_some_and(|at| at.elapsed() < Duration::from_secs(2))
        {
            return Ok(());
        }
        match read_layout() {
            Some((_, _, true)) => {
                self.combo_checked_at = Some(Instant::now());
                Ok(())
            }
            Some((keymap, _, _)) => bail!(
                "keyboard shortcuts need a layout with letters in the US positions \
                 (active: {keymap}): on it the shortcut with {combo:?} would press a \
                 different key; switch layout or use enigo"
            ),
            None => {
                // Cannot tell yet (hyprctl failed, bad JSON, or the keyboard
                // is not listed yet): give it a moment and re-read once,
                // ignoring the cache.
                std::thread::sleep(Duration::from_millis(200));
                if read_layout().is_some_and(|(_, _, safe)| safe) {
                    self.combo_checked_at = Some(Instant::now());
                    return Ok(());
                }
                bail!(
                    "keyboard shortcuts need a layout with letters in the US positions \
                     (active: could not be read): on it the shortcut with {combo:?} \
                     would press a different key; switch layout or use enigo"
                )
            }
        }
    }

    /// Move the cursor to (`x`, `y`) relative to the target monitor's
    /// top-left, as one absolute-position report.
    pub fn move_to(&mut self, x: i32, y: i32) -> anyhow::Result<()> {
        self.refresh();
        let (ax, ay) = to_abs(x as f64, y as f64, self.target, self.layout, ABS_MAX);
        self.dev
            .emit(&[
                InputEvent::new(EventType::ABSOLUTE.0, AbsoluteAxisCode::ABS_X.0, ax),
                InputEvent::new(EventType::ABSOLUTE.0, AbsoluteAxisCode::ABS_Y.0, ay),
            ])
            .map_err(|e| anyhow!("uinput move: {e}"))?;
        self.last.set((x, y));
        Ok(())
    }

    /// Press (`down = true`) or release a mouse button.
    ///
    /// On error, only what this call started to press is released: another
    /// Controller may be holding something else on the shared device.
    pub fn button(&mut self, b: Button, down: bool) -> anyhow::Result<()> {
        let snapshot = self.held.snapshot();
        self.button_inner(b, down)
            .inspect_err(|_| self.release_pressed_since(&snapshot))
    }

    fn button_inner(&mut self, b: Button, down: bool) -> anyhow::Result<()> {
        let code = match b {
            Button::Left => KeyCode::BTN_LEFT,
            Button::Right => KeyCode::BTN_RIGHT,
            Button::Middle => KeyCode::BTN_MIDDLE,
            other => bail!("unsupported mouse button: {other:?}"),
        };
        self.emit_key(code, down)
    }

    /// Move to (`x`, `y`) and click `count` times.
    ///
    /// On error, only what this call started to press is released.
    pub fn click(&mut self, x: i32, y: i32, b: Button, count: u32) -> anyhow::Result<()> {
        let snapshot = self.held.snapshot();
        self.click_inner(x, y, b, count)
            .inspect_err(|_| self.release_pressed_since(&snapshot))
    }

    fn click_inner(&mut self, x: i32, y: i32, b: Button, count: u32) -> anyhow::Result<()> {
        self.refresh();
        self.move_to(x, y)?;
        std::thread::sleep(Duration::from_millis(15));
        for i in 0..count {
            self.button(b, true)?;
            std::thread::sleep(Duration::from_millis(15));
            self.button(b, false)?;
            // A gap between clicks only; nothing follows the last release.
            if i + 1 < count {
                std::thread::sleep(Duration::from_millis(40));
            }
        }
        Ok(())
    }

    /// Scroll, in enigo's convention: positive `dy` scrolls down, positive
    /// `dx` scrolls right.
    ///
    /// The kernel wheel axes run the other way for the vertical wheel
    /// (positive = up), so REL_WHEEL gets `-dy`; zero axes are skipped.
    pub fn scroll(&mut self, dx: i32, dy: i32) -> anyhow::Result<()> {
        let mut events = Vec::new();
        if dy != 0 {
            events.push(InputEvent::new(
                EventType::RELATIVE.0,
                RelativeAxisCode::REL_WHEEL.0,
                dy.wrapping_neg(),
            ));
        }
        if dx != 0 {
            events.push(InputEvent::new(
                EventType::RELATIVE.0,
                RelativeAxisCode::REL_HWHEEL.0,
                dx,
            ));
        }
        if events.is_empty() {
            return Ok(());
        }
        self.dev
            .emit(&events)
            .map_err(|e| anyhow!("uinput scroll: {e}"))?;
        Ok(())
    }

    /// Press or release a key. Keys that need Shift (shifted characters) get
    /// KEY_LEFTSHIFT pressed before them on down, released after on up. A
    /// lone character press accounts for CapsLock, as [`Uinput::text`] does.
    ///
    /// On error, only what this call started to press is released.
    pub fn key(&mut self, k: Key, down: bool) -> anyhow::Result<()> {
        let snapshot = self.held.snapshot();
        self.key_inner(k, down)
            .inspect_err(|_| self.release_pressed_since(&snapshot))
    }

    fn key_inner(&mut self, k: Key, down: bool) -> anyhow::Result<()> {
        let Some((code, mut shift)) = enigo_key(k) else {
            bail!("unsupported key: {k:?}");
        };
        // Named keys are layout-independent. A character press is typed text
        // unless a modifier is held, making it a combo: typed text needs a
        // confirmed US layout, and a combo needs a layout whose letters are in
        // the US positions (see [`combo_safe_layout`]); a confirmed US layout
        // counts as combo-safe, so a shortcut is not stalled by a second read.
        if let Key::Unicode(c) = k {
            if down
                && !unicode_press_allowed(
                    self.holds_modifier(),
                    self.layout_us_confirmed(),
                    self.combo_safe_confirmed(),
                )
            {
                if self.holds_modifier() {
                    self.ensure_combo_layout(c)?;
                } else {
                    self.ensure_us_layout()?;
                }
            }
            if !self.holds_modifier() {
                // A lone character is typed text, so CapsLock inverts the
                // case of letters exactly as it does in [`Uinput::text_inner`].
                // The state is re-read on the release too; a toggle between
                // press and release is a race no bookkeeping can catch.
                let capslock_on = capslock_led_on().unwrap_or(false);
                shift = typed_shift(c, shift, capslock_on);
            }
        }
        if shift && down {
            self.emit_key(KeyCode::KEY_LEFTSHIFT, true)?;
        }
        let result = self.emit_key(code, down);
        if shift && !down {
            // The Shift release must run even when the key's own release
            // failed: Shift was already held when this call started, so the
            // caller's cleanup cannot retry it.
            let shift_result = self.emit_key(KeyCode::KEY_LEFTSHIFT, false);
            result.and(shift_result)
        } else {
            result
        }
    }

    /// Type a string. Every character is checked first: if one is not on the
    /// US layout, nothing is sent and an error naming it is returned.
    ///
    /// On error, only what this call started to press is released.
    pub fn text(&mut self, s: &str) -> anyhow::Result<()> {
        let snapshot = self.held.snapshot();
        self.text_inner(s)
            .inspect_err(|_| self.release_pressed_since(&snapshot))
    }

    fn text_inner(&mut self, s: &str) -> anyhow::Result<()> {
        let mut mapped = Vec::with_capacity(s.chars().count());
        for c in s.chars() {
            match char_key(c) {
                Some(pair) => mapped.push((c, pair)),
                None => bail!("cannot type {c:?}: not on a US keyboard layout"),
            }
        }
        self.ensure_us_layout()?;
        // CapsLock inverts the case of typed letters: when it is on, the
        // shift flag of every letter flips ([`typed_shift`]). When the state
        // cannot be read — no capslock LED found — it is treated as off, and
        // the text keeps the case it was given.
        let capslock_on = capslock_led_on().unwrap_or(false);
        for (c, (code, shift)) in mapped {
            let shift = typed_shift(c, shift, capslock_on);
            if shift {
                self.emit_key(KeyCode::KEY_LEFTSHIFT, true)?;
            }
            self.emit_key(code, true)?;
            self.emit_key(code, false)?;
            if shift {
                self.emit_key(KeyCode::KEY_LEFTSHIFT, false)?;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        Ok(())
    }

    /// Emit a release for every key or button still held, ignoring individual
    /// errors. Used when the device is dropped, so nothing stays stuck down.
    pub fn release_all(&mut self) {
        for code in self.held.drain() {
            let event = InputEvent::new(EventType::KEY.0, code, 0);
            let _ = self.dev.emit(&[event]);
        }
    }

    /// Release what a failed call started to press: the codes held now but
    /// not in `snapshot` (taken before the call). Codes from the snapshot
    /// stay held — another Controller may still be holding them.
    fn release_pressed_since(&mut self, snapshot: &[u16]) {
        for code in self.held.pressed_since(snapshot) {
            // Cleanup errors are ignored, but the bookkeeping is
            // [`Uinput::emit_key`]'s: a failed release still forgets the
            // code, or it would sit in every later snapshot and no cleanup
            // would ever retry it.
            let _ = self.emit_key(KeyCode(code), false);
        }
    }

    fn emit_key(&mut self, code: KeyCode, down: bool) -> anyhow::Result<()> {
        let event = InputEvent::new(EventType::KEY.0, code.0, i32::from(down));
        let result = self.dev.emit(&[event]);
        match (down, &result) {
            // Record a press only once the kernel accepted it. A release is
            // forgotten whether it succeeded or not: the device lives as long
            // as the process, and a code stuck in `held` would sit in every
            // later snapshot, so no cleanup would ever retry it.
            (true, Ok(())) => self.held.press(code.0),
            (true, Err(_)) => {}
            (false, _) => self.held.release(code.0),
        }
        result.map_err(|e| anyhow!("uinput: {e}"))
    }
}

impl Drop for Uinput {
    fn drop(&mut self) {
        // Never leave the compositor with a key or button stuck down.
        self.release_all();
    }
}

static DEVICE: std::sync::Mutex<Option<std::sync::Arc<std::sync::Mutex<Uinput>>>> =
    std::sync::Mutex::new(None);

/// The process-wide virtual device: the first successful call creates it, and
/// every later call shares the same one, so all Controllers aim at the same
/// monitor. A failed creation is not stored; a later call retries.
pub fn shared() -> anyhow::Result<std::sync::Arc<std::sync::Mutex<Uinput>>> {
    // Check under the lock, but do not hold it while creating: the creation
    // sleeps and runs hyprctl. If another thread stored a device meanwhile,
    // that one wins and the new one is dropped.
    if let Some(dev) = DEVICE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
    {
        return Ok(std::sync::Arc::clone(dev));
    }
    let dev = std::sync::Arc::new(std::sync::Mutex::new(Uinput::new()?));
    let mut guard = DEVICE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = guard.as_ref() {
        return Ok(std::sync::Arc::clone(existing));
    }
    *guard = Some(std::sync::Arc::clone(&dev));
    Ok(dev)
}

/// The target monitor cache: the name [`Uinput`] last aimed at and when.
/// [`Uinput`] writes it when it is created and whenever [`Uinput::refresh`]
/// sets or changes its target; [`target_output`] reads it instead of the
/// device, which input actions hold across sleeps.
static TARGET: std::sync::Mutex<Option<(String, std::time::Instant)>> =
    std::sync::Mutex::new(None);

/// Record `name` as the current target monitor, now.
fn set_target(name: &str) {
    *TARGET.lock().unwrap_or_else(|e| e.into_inner()) =
        Some((name.to_string(), Instant::now()));
}

/// The monitor to aim at, from a `hyprctl monitors -j` read: `cached` while
/// it is still one of the monitors (it may have been unplugged), else the
/// focused one. `None` if the JSON cannot be parsed.
fn pick_target(cached: Option<&str>, json: &str) -> Option<String> {
    if let Some(name) = cached
        && parse_hyprctl_monitors(json, Some(name)).is_ok()
    {
        return Some(name.to_string());
    }
    let (name, _, _) = parse_hyprctl_monitors(json, None).ok()?;
    Some(name)
}

/// The monitor screen capture should use: the input backend's target monitor,
/// so capture and input aim at the same one. The name [`Uinput`] last aimed
/// at, kept for 2 s and re-read from `hyprctl monitors -j` at most every 2 s:
/// while the cached name is still a monitor it is kept (even when another is
/// focused), else the focused monitor is taken. The shared device and its
/// lock are never touched here: input actions hold that lock across sleeps.
/// `None` if no target can be read at all.
pub fn target_output() -> Option<String> {
    if let Some((name, at)) = TARGET
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        && at.elapsed() < Duration::from_secs(2)
    {
        return Some(name.clone());
    }
    // Stale or missing: re-read the layout once, outside the lock.
    let json = hyprctl(&["monitors", "-j"]);
    let cached = TARGET
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|(name, _)| name.clone());
    let Some(json) = json else {
        // hyprctl failed: keep whatever was known, if anything.
        return cached;
    };
    let name = pick_target(cached.as_deref(), &json)?;
    set_target(&name);
    Some(name)
}

/// The logical width and height of the monitor [`target_output`] names, from
/// a `hyprctl monitors -j` read; `None` if the target, the read, or the parse
/// fails.
pub fn target_size() -> Option<(f64, f64)> {
    let name = target_output()?;
    let json = hyprctl(&["monitors", "-j"])?;
    let (_, target, _) = parse_hyprctl_monitors(&json, Some(&name)).ok()?;
    Some((target.w, target.h))
}

/// The top-left of the monitor [`target_output`] names, in the global logical
/// layout coordinates `hyprctl dispatch movewindowpixel` uses, from a
/// `hyprctl monitors -j` read; `None` if the target, the read, or the parse
/// fails.
pub fn target_origin() -> Option<(f64, f64)> {
    let name = target_output()?;
    let json = hyprctl(&["monitors", "-j"])?;
    let (_, target, _) = parse_hyprctl_monitors(&json, Some(&name)).ok()?;
    Some((target.x, target.y))
}

/// The name of every monitor `hyprctl monitors -j` reports (test-only).
#[cfg(test)]
fn hypr_monitor_names() -> Vec<String> {
    let out = std::process::Command::new("hyprctl")
        .args(["monitors", "-j"])
        .output()
        .expect("could not run hyprctl");
    assert!(out.status.success(), "hyprctl monitors failed");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let monitors: Vec<HyprMonitor> = serde_json::from_str(&stdout).expect("invalid hyprctl JSON");
    monitors.into_iter().map(|m| m.name).collect()
}

// The hardware tests move the real pointer and keyboard; parallel runs would interfere.
#[cfg(test)]
pub(crate) static HARDWARE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    /// Real `hyprctl monitors -j` output: two 4K monitors at fractional scale.
    const MONITORS_JSON: &str = r#"[{"id":0,"name":"DP-6","width":3840,"height":2160,"scale":1.33,"x":2560,"y":0,"transform":0,"focused":false},{"id":1,"name":"DP-10","width":3840,"height":2160,"scale":1.50,"x":0,"y":184,"transform":0,"focused":true}]"#;

    /// DP-10 is focused (scale 1.5): 3840/1.5 = 2560, 2160/1.5 = 1440.
    const DP10: Rect = Rect {
        x: 0.0,
        y: 184.0,
        w: 2560.0,
        h: 1440.0,
    };

    /// DP-6: hyprctl prints the scale as 1.33, but Hyprland uses 4/3, whose
    /// logical size is whole: 3840 / (4/3) = 2880, 2160 / (4/3) = 1620.
    const DP6: Rect = Rect {
        x: 2560.0,
        y: 0.0,
        w: 2880.0,
        h: 1620.0,
    };

    /// Bounding box of DP-10 (0,0 .. 2560,1624) and DP-6 (2560,0 .. 5440,1620):
    /// x from 0 to 5440, y from 0 to 1624 — DP-10's bottom (184 + 1440) is
    /// taller than DP-6's 1620.
    const LAYOUT: Rect = Rect {
        x: 0.0,
        y: 0.0,
        w: 5440.0,
        h: 1624.0,
    };

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 0.01
    }

    fn rect_close(a: Rect, b: Rect) -> bool {
        close(a.x, b.x) && close(a.y, b.y) && close(a.w, b.w) && close(a.h, b.h)
    }

    #[test]
    fn parses_focused_monitor_and_layout() {
        let (name, target, layout) = parse_hyprctl_monitors(MONITORS_JSON, None).unwrap();
        // No name given -> the focused monitor, DP-10.
        assert_eq!(name, "DP-10");
        assert!(rect_close(target, DP10), "target {target:?} != {DP10:?}");
        assert!(
            rect_close(layout, LAYOUT),
            "layout {layout:?} != {LAYOUT:?}"
        );
    }

    #[test]
    fn parses_named_monitor() {
        let (name, target, _) = parse_hyprctl_monitors(MONITORS_JSON, Some("DP-6")).unwrap();
        assert_eq!(name, "DP-6");
        assert!(rect_close(target, DP6), "target {target:?} != {DP6:?}");
    }

    #[test]
    fn errors_on_unknown_name_empty_and_bad_json() {
        assert!(parse_hyprctl_monitors(MONITORS_JSON, Some("HDMI-9")).is_err());
        assert!(parse_hyprctl_monitors("[]", None).is_err());
        assert!(parse_hyprctl_monitors("nope", None).is_err());
    }

    #[test]
    fn pick_target_keeps_the_cached_name_while_it_exists() {
        // DP-6 is not focused (DP-10 is), but it is still plugged in.
        assert_eq!(pick_target(Some("DP-6"), MONITORS_JSON).as_deref(), Some("DP-6"));
    }

    #[test]
    fn pick_target_falls_back_to_the_focused_monitor() {
        // The cached name is gone (unplugged): the focused one takes over.
        assert_eq!(pick_target(Some("HDMI-9"), MONITORS_JSON).as_deref(), Some("DP-10"));
        // No cache at all: the focused one.
        assert_eq!(pick_target(None, MONITORS_JSON).as_deref(), Some("DP-10"));
    }

    #[test]
    fn pick_target_needs_a_readable_layout() {
        assert_eq!(pick_target(Some("DP-10"), "nope"), None);
        assert_eq!(pick_target(None, "nope"), None);
        assert_eq!(pick_target(None, "[]"), None);
    }

    #[test]
    fn errors_on_non_positive_scale() {
        let json = r#"[{"id":0,"name":"DP-1","width":1920,"height":1080,"scale":0,"x":0,"y":0,"transform":0,"focused":true}]"#;
        assert!(parse_hyprctl_monitors(json, None).is_err());
    }

    #[test]
    fn rotated_monitor_swaps_width_and_height() {
        // transform 1 = 90-degree rotation: 1920x1080 physical becomes
        // 1080 wide, 1920 tall (scale 1, so no division effect).
        let json = r#"[{"id":0,"name":"DP-2","width":1920,"height":1080,"scale":1,"x":0,"y":0,"transform":1,"focused":true}]"#;
        let (_name, target, layout) = parse_hyprctl_monitors(json, None).unwrap();
        assert_eq!(
            target,
            Rect {
                x: 0.0,
                y: 0.0,
                w: 1080.0,
                h: 1920.0
            }
        );
        assert_eq!(layout.w, 1080.0);
        assert_eq!(layout.h, 1920.0);
    }

    #[test]
    fn logical_size_snaps_to_whole_logical_sizes() {
        // hyprctl prints DP-6's scale as 1.33, but Hyprland uses 4/3:
        // 3840 / (4/3) = 2880, 2160 / (4/3) = 1620.
        assert_eq!(logical_size(3840.0, 2160.0, 1.33), (2880.0, 1620.0));
        // 1.5 is exact: 3840 / 1.5 = 2560, 2160 / 1.5 = 1440.
        assert_eq!(logical_size(3840.0, 2160.0, 1.5), (2560.0, 1440.0));
        // Scale 1: unchanged.
        assert_eq!(logical_size(1920.0, 1080.0, 1.0), (1920.0, 1080.0));
    }

    #[test]
    fn logical_size_snaps_the_printed_scale_to_120ths() {
        // hyprctl prints 1.33 for 4/3: 1.33 * 120 = 159.6 -> 160 -> s = 4/3.
        // 3840 / (4/3) = 2880, 2400 / (4/3) = 1800.
        assert_eq!(logical_size(3840.0, 2400.0, 1.33), (2880.0, 1800.0));
        // 5120 / (4/3) = 3840, 2880 / (4/3) = 2160.
        assert_eq!(logical_size(5120.0, 2880.0, 1.33), (3840.0, 2160.0));
        // 1.25 is exact (150/120): 2560 / 1.25 = 2048, 1600 / 1.25 = 1280.
        assert_eq!(logical_size(2560.0, 1600.0, 1.25), (2048.0, 1280.0));
    }

    #[test]
    fn logical_size_handles_two_decimal_printing() {
        // Hyprland prints two decimals: 1.125 (= 135/120) prints as 1.12 or
        // 1.13, and round(1.12 * 120) = 134 would be the wrong step.
        // Candidates for 1.12: k = 134 (1.1167), 135 (1.125); 2880*120/135 =
        // 2560 and 1800*120/135 = 1600 are whole, 134 gives 2579.1, so k =
        // 135. For 1.13 the candidates are 135 (whole) and 136 (2541.2, not
        // whole), so again k = 135.
        assert_eq!(logical_size(2880.0, 1800.0, 1.12), (2560.0, 1600.0));
        assert_eq!(logical_size(2880.0, 1800.0, 1.13), (2560.0, 1600.0));
        // 1.33 prints for 4/3 = 160/120: k = 159 gives 2898.1 (not whole),
        // k = 160 gives 2880 x 1800.
        assert_eq!(logical_size(3840.0, 2400.0, 1.33), (2880.0, 1800.0));
    }

    #[test]
    fn maps_target_top_left_to_layout_point() {
        // (0, 0) relative to DP-10's top-left, aimed at the pixel centre:
        // gx = 0 + 0 + 0.5 = 0.5, gy = 184 + 0 + 0.5 = 184.5.
        // ax = floor(0.5 / 5440 * 65536) = floor(6.02...) = 6.
        // ay = floor(184.5 / 1624 * 65536) = floor(7445.44...) = 7445.
        let (ax, ay) = to_abs(0.0, 0.0, DP10, LAYOUT, 65535);
        assert_eq!((ax, ay), (6, 7445));
    }

    #[test]
    fn maps_target_bottom_right_to_max() {
        // DP-6's bottom-right corner (w, h) relative to its top-left, pixel
        // centres: gx = 2560 + 2880 + 0.5 = 5440.5, past the layout's right
        // edge: floor(5440.5 / 5440 * 65536) = 65542 -> clamps to 65535.
        // gy = 0 + 1620 + 0.5 = 1620.5: floor(1620.5 / 1624 * 65536)
        // = floor(65394.76...) = 65394.
        let (ax, ay) = to_abs(DP6.w, DP6.h, DP6, LAYOUT, 65535);
        assert_eq!((ax, ay), (65535, 65394));
    }

    #[test]
    fn clamps_points_outside_layout() {
        // x = -5000 relative to DP-10 -> gx = -4999.5 < layout.x -> negative,
        // clamps to 0. y = 50000 -> gy = 50184.5, far past the layout bottom
        // (1624) -> fraction ~30.9 -> clamps to 65535.
        let (ax, ay) = to_abs(-5000.0, 50000.0, DP10, LAYOUT, 65535);
        assert_eq!((ax, ay), (0, 65535));
    }

    #[test]
    fn to_abs_round_trips_through_libinput_scaling() {
        // libinput maps an absolute value a to a * W / (max + 1) and floors;
        // every whole pixel of the layout must survive that round trip.
        for w in [5440.0, 1624.0, 2560.0] {
            let square = Rect {
                x: 0.0,
                y: 0.0,
                w,
                h: w,
            };
            for g in 0..(w as i32) {
                let a = to_abs(g as f64, 0.0, square, square, 65535).0;
                assert_eq!(
                    ((a as f64) * w / 65536.0).floor() as i32,
                    g,
                    "layout width {w}: pixel {g} -> abs {a} -> maps back wrong"
                );
            }
        }
    }

    #[test]
    fn char_key_basics() {
        assert_eq!(char_key('a'), Some((KeyCode::KEY_A, false)));
        assert_eq!(char_key('A'), Some((KeyCode::KEY_A, true)));
        assert_eq!(char_key('+'), Some((KeyCode::KEY_EQUAL, true)));
        assert_eq!(char_key('\n'), Some((KeyCode::KEY_ENTER, false)));
        assert_eq!(char_key('\r'), Some((KeyCode::KEY_ENTER, false)));
        assert_eq!(char_key('\t'), Some((KeyCode::KEY_TAB, false)));
        assert_eq!(char_key(' '), Some((KeyCode::KEY_SPACE, false)));
        // Not representable on a US layout: no fallback key.
        assert_eq!(char_key('é'), None);
        assert_eq!(char_key('😀'), None);
    }

    #[test]
    fn char_key_full_table() {
        // Hand-checked against the US layout and linux/input-event-codes.h.
        let table: &[(char, KeyCode, bool)] = &[
            ('a', KeyCode::KEY_A, false),
            ('z', KeyCode::KEY_Z, false),
            ('A', KeyCode::KEY_A, true),
            ('Z', KeyCode::KEY_Z, true),
            ('0', KeyCode::KEY_0, false),
            ('9', KeyCode::KEY_9, false),
            ('`', KeyCode::KEY_GRAVE, false),
            ('~', KeyCode::KEY_GRAVE, true),
            ('-', KeyCode::KEY_MINUS, false),
            ('_', KeyCode::KEY_MINUS, true),
            ('=', KeyCode::KEY_EQUAL, false),
            ('+', KeyCode::KEY_EQUAL, true),
            ('[', KeyCode::KEY_LEFTBRACE, false),
            ('{', KeyCode::KEY_LEFTBRACE, true),
            (']', KeyCode::KEY_RIGHTBRACE, false),
            ('}', KeyCode::KEY_RIGHTBRACE, true),
            ('\\', KeyCode::KEY_BACKSLASH, false),
            ('|', KeyCode::KEY_BACKSLASH, true),
            (';', KeyCode::KEY_SEMICOLON, false),
            (':', KeyCode::KEY_SEMICOLON, true),
            ('\'', KeyCode::KEY_APOSTROPHE, false),
            ('"', KeyCode::KEY_APOSTROPHE, true),
            (',', KeyCode::KEY_COMMA, false),
            ('<', KeyCode::KEY_COMMA, true),
            ('.', KeyCode::KEY_DOT, false),
            ('>', KeyCode::KEY_DOT, true),
            ('/', KeyCode::KEY_SLASH, false),
            ('?', KeyCode::KEY_SLASH, true),
            ('!', KeyCode::KEY_1, true),
            ('@', KeyCode::KEY_2, true),
            ('#', KeyCode::KEY_3, true),
            ('$', KeyCode::KEY_4, true),
            ('%', KeyCode::KEY_5, true),
            ('^', KeyCode::KEY_6, true),
            ('&', KeyCode::KEY_7, true),
            ('*', KeyCode::KEY_8, true),
            ('(', KeyCode::KEY_9, true),
            (')', KeyCode::KEY_0, true),
        ];
        for (c, key, shift) in table {
            assert_eq!(char_key(*c), Some((*key, *shift)), "char {c:?}");
        }
    }

    #[test]
    fn enigo_key_maps_every_supported_key() {
        // Exactly the keys name_to_key can produce; none of them needs Shift.
        let cases: &[(Key, KeyCode)] = &[
            (Key::Meta, KeyCode::KEY_LEFTMETA),
            (Key::Control, KeyCode::KEY_LEFTCTRL),
            (Key::Alt, KeyCode::KEY_LEFTALT),
            (Key::Shift, KeyCode::KEY_LEFTSHIFT),
            (Key::Return, KeyCode::KEY_ENTER),
            (Key::Escape, KeyCode::KEY_ESC),
            (Key::Tab, KeyCode::KEY_TAB),
            (Key::Space, KeyCode::KEY_SPACE),
            (Key::Backspace, KeyCode::KEY_BACKSPACE),
            (Key::Delete, KeyCode::KEY_DELETE),
            (Key::UpArrow, KeyCode::KEY_UP),
            (Key::DownArrow, KeyCode::KEY_DOWN),
            (Key::LeftArrow, KeyCode::KEY_LEFT),
            (Key::RightArrow, KeyCode::KEY_RIGHT),
            (Key::Home, KeyCode::KEY_HOME),
            (Key::End, KeyCode::KEY_END),
            (Key::PageUp, KeyCode::KEY_PAGEUP),
            (Key::PageDown, KeyCode::KEY_PAGEDOWN),
            (Key::CapsLock, KeyCode::KEY_CAPSLOCK),
            (Key::F1, KeyCode::KEY_F1),
            (Key::F2, KeyCode::KEY_F2),
            (Key::F3, KeyCode::KEY_F3),
            (Key::F4, KeyCode::KEY_F4),
            (Key::F5, KeyCode::KEY_F5),
            (Key::F6, KeyCode::KEY_F6),
            (Key::F7, KeyCode::KEY_F7),
            (Key::F8, KeyCode::KEY_F8),
            (Key::F9, KeyCode::KEY_F9),
            (Key::F10, KeyCode::KEY_F10),
            (Key::F11, KeyCode::KEY_F11),
            (Key::F12, KeyCode::KEY_F12),
        ];
        for (k, code) in cases {
            assert_eq!(enigo_key(*k), Some((*code, false)), "key {k:?}");
        }
    }

    #[test]
    fn enigo_key_unicode_and_unmapped() {
        assert_eq!(enigo_key(Key::Unicode('A')), Some((KeyCode::KEY_A, true)));
        assert_eq!(enigo_key(Key::Unicode('7')), Some((KeyCode::KEY_7, false)));
        // Not on the US layout, or a key name_to_key never produces: no
        // silent fallback.
        assert_eq!(enigo_key(Key::Unicode('é')), None);
        assert_eq!(enigo_key(Key::Numlock), None);
        assert_eq!(enigo_key(Key::Other(99)), None);
    }

    #[test]
    fn held_keys_tracks_what_is_still_down() {
        let mut held = HeldKeys::default();
        held.press(KeyCode::KEY_A.0);
        held.press(KeyCode::KEY_LEFTSHIFT.0);
        held.release(KeyCode::KEY_A.0);
        // What is left, most recently pressed first.
        assert_eq!(held.drain(), vec![KeyCode::KEY_LEFTSHIFT.0]);
        // Draining again is empty.
        assert_eq!(held.drain(), Vec::<u16>::new());
        // Releasing an unheld code is a no-op.
        held.release(KeyCode::KEY_Z.0);
        assert_eq!(held.drain(), Vec::<u16>::new());
        // Pressing the same code twice holds it once.
        held.press(KeyCode::KEY_A.0);
        held.press(KeyCode::KEY_A.0);
        assert_eq!(held.drain(), vec![KeyCode::KEY_A.0]);
    }

    #[test]
    fn held_keys_pressed_since_is_the_difference_from_a_snapshot() {
        let mut held = HeldKeys::default();
        held.press(KeyCode::KEY_LEFTCTRL.0);
        let snapshot = held.snapshot();
        // Another call presses these; the pre-existing Ctrl is released.
        held.press(KeyCode::KEY_A.0);
        held.press(KeyCode::KEY_LEFTSHIFT.0);
        held.release(KeyCode::KEY_LEFTCTRL.0);
        // Held now minus the snapshot: what changed since it was taken.
        assert_eq!(
            held.pressed_since(&snapshot),
            vec![KeyCode::KEY_A.0, KeyCode::KEY_LEFTSHIFT.0]
        );
        // Against the current set, nothing is new.
        let now = held.snapshot();
        assert_eq!(held.pressed_since(&now), Vec::<u16>::new());
    }

    #[test]
    fn layout_is_us_reads_the_active_keymap() {
        // `hyprctl devices -j`, trimmed to the fields that matter.
        const US: &str = r#"{"keyboards":[{"name":"open-skydive-virtual-input","active_keymap":"English (US)","model":"virtual"},{"name":"at-keyboard","active_keymap":"German"}]}"#;
        assert_eq!(layout_is_us(US, "open-skydive-virtual-input"), Some(true));
        const GERMAN: &str =
            r#"{"keyboards":[{"name":"open-skydive-virtual-input","active_keymap":"German"}]}"#;
        assert_eq!(layout_is_us(GERMAN, "open-skydive-virtual-input"), Some(false));
        // Not listed, or not parseable: cannot tell.
        assert_eq!(layout_is_us(US, "some-other-keyboard"), None);
        assert_eq!(layout_is_us("not json", "open-skydive-virtual-input"), None);
    }

    #[test]
    fn combo_safe_layout_keeps_us_positions_and_drops_moved_letters() {
        // US letter positions: combos are safe.
        assert!(combo_safe_layout("English (US)"));
        assert!(combo_safe_layout("English (UK)"));
        assert!(combo_safe_layout("Portuguese (Brazil)"));
        // Non-Latin scripts: apps fall back to the Latin keysym, safe.
        assert!(combo_safe_layout("Russian"));
        assert!(combo_safe_layout("Russian (phonetic)"));
        assert!(combo_safe_layout("Greek"));
        // Variants that move the letters: unsafe.
        assert!(!combo_safe_layout("French (AZERTY)"));
        assert!(!combo_safe_layout("English (Dvorak)"));
        assert!(!combo_safe_layout("English (Colemak)"));
        assert!(!combo_safe_layout("Turkish (F)"));
        // Latin layouts with the letters elsewhere, and unknown ones: unsafe,
        // failing closed.
        assert!(!combo_safe_layout("French"));
        assert!(!combo_safe_layout("German (no dead keys)"));
        assert!(!combo_safe_layout("Czech"));
        assert!(!combo_safe_layout("Serbian (Latin)"));
        // Variants of US-position layouts that move the letters anyway.
        for moved in [
            "English (Carpalx)",
            "English (3l)",
            "Esperanto (Portugal, Nativo)",
            "Filipino (Capewell-QWERF 2006, Latin)",
            "Finnish (DAS)",
            "Italian (Macintosh)",
            "Latvian (Modern Latin)",
            "Latvian (ergonomic, ŪGJRMV)",
            "Lithuanian (LEKP)",
            "Lithuanian (Ratise)",
            "Polish (Germany, no dead keys)",
            "Portuguese (Brazil, Nativo)",
            "Romanian (Germany)",
            "Romanian (Windows)",
            "Russian (Germany, phonetic)",
            "Turkish (E)",
            "Turkish (Germany)",
            "Vietnamese (AÐERTY)",
            "Vietnamese (France)",
            "English (some new variant)",
        ] {
            assert!(!combo_safe_layout(moved), "{moved}");
        }
        // Variants that only change symbols or dead keys.
        for kept in [
            "English (US, intl., with dead keys)",
            "English (UK, extended, Windows)",
            "Italian (Windows)",
            "Polish (legacy)",
            "Portuguese (Brazil, IBM/Lenovo ThinkPad, no dead keys)",
            "Spanish (Latin American)",
            "Turkish (Alt-Q)",
            "Vietnamese (US)",
        ] {
            assert!(combo_safe_layout(kept), "{kept}");
        }
        // A variant that says QWERTY keeps the US positions.
        assert!(combo_safe_layout("Czech (QWERTY)"));
        assert!(combo_safe_layout("Hungarian (QWERTY)"));
    }

    #[test]
    fn unicode_press_gate_needs_combo_safe_for_combos_and_us_for_text() {
        // A combo only goes on a layout whose letters are in the US positions.
        assert!(unicode_press_allowed(true, true, true));
        assert!(unicode_press_allowed(true, false, true));
        assert!(!unicode_press_allowed(true, true, false));
        assert!(!unicode_press_allowed(true, false, false));
        // Typed text only on a confirmed US layout.
        assert!(unicode_press_allowed(false, true, true));
        assert!(unicode_press_allowed(false, true, false));
        assert!(!unicode_press_allowed(false, false, true));
        assert!(!unicode_press_allowed(false, false, false));
    }

    #[test]
    fn typed_shift_inverts_letters_under_capslock() {
        // CapsLock off: the shift flag stands.
        assert!(!typed_shift('a', false, false));
        assert!(typed_shift('A', true, false));
        // CapsLock on: the case of letters flips.
        assert!(typed_shift('a', false, true));
        assert!(!typed_shift('A', true, true));
        // Everything else stands: digits and punctuation have no case.
        assert!(!typed_shift('1', false, true));
        assert!(typed_shift('!', true, true));
        assert!(!typed_shift(' ', false, true));
    }

    #[test]
    fn clamp_point_clamps_into_the_target() {
        // Inside stays.
        assert_eq!(clamp_point((3, 4), (10, 10)), (3, 4));
        // Outside is pulled to the edges: a pointer on another monitor.
        assert_eq!(clamp_point((-5, 12), (10, 10)), (0, 9));
        // A degenerate size cannot panic.
        assert_eq!(clamp_point((3, 4), (0, 0)), (0, 0));
    }

    /// Hardware test: on every monitor, the real pointer must land where it
    /// was told to. Moves only — never clicks, scrolls or types.
    #[test]
    #[ignore = "moves the real pointer; needs Hyprland and write access to /dev/uinput"]
    fn hardware_pointer_lands_where_asked() {
        let _serial = HARDWARE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // (monitor, asked point, cursor read back), monitor-relative points.
        type Record = (String, (i32, i32), (i32, i32));
        let mut records: Vec<Record> = Vec::new();
        let mut failures: Vec<String> = Vec::new();
        for name in hypr_monitor_names() {
            let mut dev = match Uinput::on_monitor(Some(&name)) {
                Ok(dev) => dev,
                Err(e) => {
                    failures.push(format!("{name}: cannot create the device: {e}"));
                    continue;
                }
            };
            let (w, h) = dev.screen_size();
            for (fx, fy) in [(0.5, 0.5), (0.1, 0.1), (0.9, 0.1), (0.1, 0.9), (0.9, 0.9)] {
                let asked = ((fx * (w as f64)).round() as i32, (fy * (h as f64)).round() as i32);
                dev.move_to(asked.0, asked.1).unwrap();
                std::thread::sleep(Duration::from_millis(80));
                let got = dev.cursor();
                records.push((name.clone(), asked, got));
                if (got.0 - asked.0).abs() > 2 || (got.1 - asked.1).abs() > 2 {
                    failures.push(format!("{name}: asked {asked:?}, got {got:?}"));
                }
            }
        }
        for (name, asked, got) in &records {
            eprintln!("{name}: asked {asked:?}, got {got:?}");
        }
        assert!(
            failures.is_empty(),
            "pointer landed off target:\n{}",
            failures.join("\n")
        );
    }

    /// Hardware test: click a real kitty window and type into it. `cat > file`
    /// in the window records the keystrokes, and the test checks the file.
    /// The window is cleaned up on every path, failures included.
    #[test]
    #[ignore = "opens a kitty window, clicks and types into it; needs Hyprland, kitty and /dev/uinput"]
    fn hardware_click_and_type_into_a_terminal() {
        let _serial = HARDWARE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        #[derive(serde::Deserialize)]
        struct ProbeClient {
            class: String,
            address: String,
            at: [f64; 2],
            size: [f64; 2],
            monitor: i32,
        }

        #[derive(serde::Deserialize)]
        struct ProbeMonitor {
            id: i32,
            name: String,
        }

        // A scratch file for cat to fill; removed up front so a previous
        // failed run cannot leave stale content behind.
        let path = std::env::temp_dir().join(format!("osd-probe-{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&path);

        // A kitty window running `cat > path`.
        let sh = format!("cat > {}", path.display());
        let mut child = std::process::Command::new("kitty")
            .args(["--class", "osd-probe", "sh", "-c", sh.as_str()])
            .spawn()
            .expect("could not spawn kitty (is kitty installed?)");

        // The probe itself, as a fallible unit: it must not panic, so the
        // window can always be cleaned up below before any assert runs.
        let probe = (|| -> anyhow::Result<()> {
            // Wait up to 5 s for the window to show up in Hyprland.
            let find_client = || -> Option<ProbeClient> {
                let out = std::process::Command::new("hyprctl")
                    .args(["clients", "-j"])
                    .output()
                    .ok()?;
                if !out.status.success() {
                    return None;
                }
                let text = String::from_utf8_lossy(&out.stdout);
                serde_json::from_str::<Vec<ProbeClient>>(&text)
                    .ok()?
                    .into_iter()
                    .find(|c| c.class == "osd-probe")
            };
            let mut client_entry = None;
            for _ in 0..50 {
                if let Some(entry) = find_client() {
                    client_entry = Some(entry);
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            let Some(client) = client_entry else {
                bail!("osd-probe window never appeared: is kitty installed? is this Hyprland?");
            };

            // The probe must not depend on window stacking: float and pin
            // it, so whatever else is on the screen cannot cover it.
            let addr = format!("address:{}", client.address);
            let _ = hyprctl(&["dispatch", "setfloating", &addr]);
            let _ = hyprctl(&["dispatch", "pin", &addr]);
            std::thread::sleep(Duration::from_millis(200));
            // Floating moves and resizes the window: read its place again.
            let client = find_client().unwrap_or(client);

            // The monitor the window sits on, the device for it, and the
            // window's centre in monitor-relative points.
            let monitors_out = std::process::Command::new("hyprctl")
                .args(["monitors", "-j"])
                .output()
                .map_err(|e| anyhow!("could not run hyprctl: {e}"))?;
            if !monitors_out.status.success() {
                bail!("hyprctl monitors failed");
            }
            let monitors_json = String::from_utf8_lossy(&monitors_out.stdout);
            let monitors: Vec<ProbeMonitor> = serde_json::from_str(&monitors_json)?;
            let name = monitors
                .iter()
                .find(|m| m.id == client.monitor)
                .map(|m| m.name.clone())
                .ok_or_else(|| anyhow!("no monitor with id {}", client.monitor))?;
            let (_name, target, _) = parse_hyprctl_monitors(&monitors_json, Some(&name))?;
            let mut dev = Uinput::on_monitor(Some(&name))?;
            let cx = (client.at[0] + client.size[0] / 2.0 - target.x).round() as i32;
            let cy = (client.at[1] + client.size[1] / 2.0 - target.y).round() as i32;

            // Click the centre so the window is focused, then type.
            dev.click(cx, cy, Button::Left, 1)?;
            std::thread::sleep(Duration::from_millis(300));
            dev.text("Hello, World! 123 _+{}")?;
            dev.key(Key::Return, true)?;
            dev.key(Key::Return, false)?;
            // Ctrl+D: cat sees EOF, exits, and kitty closes the window.
            dev.key(Key::Control, true)?;
            dev.key(Key::Unicode('d'), true)?;
            dev.key(Key::Unicode('d'), false)?;
            dev.key(Key::Control, false)?;
            Ok(())
        })();

        // Cleanup on every path: give cat/kitty up to 3 s to exit on their
        // own, then kill whatever is left so no window survives.
        for _ in 0..30 {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) => std::thread::sleep(Duration::from_millis(100)),
                Err(_) => break,
            }
        }
        let _ = child.kill();

        // Only now may asserts run. The file is read, then removed, so it
        // is gone even when the assert fails.
        if let Err(e) = probe {
            let _ = std::fs::remove_file(&path);
            panic!("the hardware probe failed: {e:#}");
        }
        let content = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("could not read {}: {e}", path.display()));
        let _ = std::fs::remove_file(&path);
        assert_eq!(content, "Hello, World! 123 _+{}\n");
    }

    /// A child that outlives the timeout is killed: `run_capped` returns
    /// `None` promptly instead of waiting the child out.
    #[test]
    fn run_capped_kills_a_child_that_outruns_its_timeout() {
        let start = Instant::now();
        let mut cmd = std::process::Command::new("sleep");
        cmd.args(["5"]);
        let out = run_capped(cmd, Duration::from_millis(300));
        assert!(out.is_none());
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "run_capped waited {:?} instead of ~300 ms",
            start.elapsed()
        );
    }

    /// Output larger than a pipe buffer (~64 KB) is captured in full: the
    /// reader drains stdout while the child runs, so a full pipe cannot
    /// block the child into the timeout and lose the output with it.
    #[test]
    fn run_capped_captures_output_larger_than_a_pipe_buffer() {
        let mut cmd = std::process::Command::new("sh");
        cmd.args(["-c", "head -c 300000 /dev/zero | tr '\\0' a"]);
        let out = run_capped(cmd, Duration::from_secs(10));
        assert_eq!(out.as_deref().map(str::len), Some(300000));
    }

    /// A child that exits non-zero is `None`, however generous the timeout.
    #[test]
    fn run_capped_returns_none_when_the_child_fails() {
        assert!(
            run_capped(std::process::Command::new("false"), Duration::from_secs(10))
                .is_none()
        );
    }
}