//! Mouse and keyboard control.
//!
//! Movement is animated with an ease-in-out curve at the configured speed so
//! you can follow what Open Skydive is doing; every intermediate step checks for
//! a stop or a takeover, so it yields to you within one frame.

use crate::config::MouseSpeed;
use crate::shared::Shared;
use anyhow::{anyhow, bail, Result};
use enigo::{Axis, Button, Coordinate, Direction, Enigo, Key, Keyboard, Mouse, Settings};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
pub(crate) mod linux;

pub struct Controller {
    backend: Backend,
    shared: Arc<Shared>,
    /// Screen size and when it was read: asked for on every action, so
    /// cached (displays rarely change mid-task).
    screen: std::cell::Cell<Option<((i32, i32), Instant)>>,
}

/// The input backend: enigo everywhere, plus a uinput virtual device on Linux
/// Wayland, where enigo cannot drive native windows. The uinput variant is a
/// handle to the process-wide device shared by every Controller; Enigo is the
/// large variant, hence the allow.
#[allow(clippy::large_enum_variant)]
enum Backend {
    Enigo(Enigo),
    #[cfg(target_os = "linux")]
    Uinput(std::sync::Arc<std::sync::Mutex<linux::Uinput>>),
}

/// Raised when the user stops or takes over mid-action.
#[derive(Debug)]
pub struct Interrupted;

impl std::fmt::Display for Interrupted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "interrupted by the user")
    }
}
impl std::error::Error for Interrupted {}

struct BusyGuard<'a>(&'a Shared);
impl<'a> BusyGuard<'a> {
    fn new(s: &'a Shared) -> Self {
        s.agent_busy.store(true, Ordering::SeqCst);
        s.agent_acted.store(true, Ordering::SeqCst);
        s.agent_input_seq.fetch_add(1, Ordering::SeqCst);
        Self(s)
    }
}
impl Drop for BusyGuard<'_> {
    fn drop(&mut self) {
        // The watcher allows a settling window after this (see watch.rs),
        // so the tail of our own motion isn't mistaken for the user's.
        self.0.agent_busy.store(false, Ordering::SeqCst);
    }
}

impl Controller {
    pub fn new(shared: Arc<Shared>) -> Result<Self> {
        let backend = Self::make_backend()?;
        Ok(Self {
            backend,
            shared,
            screen: std::cell::Cell::new(None),
        })
    }

    /// On Linux Wayland, prefer the uinput virtual device (enigo cannot drive
    /// native Wayland windows there); `OPEN_SKYDIVE_INPUT=enigo` forces enigo.
    #[cfg(target_os = "linux")]
    fn make_backend() -> Result<Backend> {
        let wayland = std::env::var("WAYLAND_DISPLAY").unwrap_or_default();
        let force_enigo = std::env::var("OPEN_SKYDIVE_INPUT").is_ok_and(|v| v == "enigo");
        if !wayland.is_empty() && !force_enigo {
            match linux::shared() {
                Ok(dev) => {
                    log::info!("input backend: uinput virtual device");
                    return Ok(Backend::Uinput(dev));
                }
                Err(e) => {
                    log::warn!("uinput backend unavailable ({e}); falling back to enigo");
                }
            }
        }
        Ok(Backend::Enigo(Self::new_enigo()?))
    }

    #[cfg(not(target_os = "linux"))]
    fn make_backend() -> Result<Backend> {
        Ok(Backend::Enigo(Self::new_enigo()?))
    }

    fn new_enigo() -> Result<Enigo> {
        let settings = Settings {
            release_keys_when_dropped: true,
            open_prompt_to_get_permissions: true,
            ..Settings::default()
        };
        Enigo::new(&settings).map_err(|e| anyhow!("input control unavailable: {e}"))
    }

    /// Main display size in points (the coordinate space of all actions).
    pub fn screen_size(&self) -> (i32, i32) {
        if let Some((size, at)) = self.screen.get()
            && at.elapsed() < Duration::from_secs(2)
        {
            return size;
        }
        let size = match &self.backend {
            Backend::Enigo(enigo) => enigo.main_display().unwrap_or((1440, 900)),
            #[cfg(target_os = "linux")]
            Backend::Uinput(u) => u
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .screen_size(),
        };
        self.screen.set(Some((size, Instant::now())));
        size
    }

    pub fn cursor(&self) -> (i32, i32) {
        match &self.backend {
            Backend::Enigo(enigo) => enigo.location().unwrap_or((0, 0)),
            #[cfg(target_os = "linux")]
            Backend::Uinput(u) => u.lock().unwrap_or_else(|e| e.into_inner()).cursor(),
        }
    }

    fn check(&self) -> Result<()> {
        if self.shared.stop_requested() || self.shared.takeover.load(Ordering::SeqCst) {
            return Err(Interrupted.into());
        }
        Ok(())
    }

    fn speed(&self) -> MouseSpeed {
        self.shared.config.read().behavior.mouse_speed
    }

    fn clamp(&self, x: i32, y: i32) -> (i32, i32) {
        let (w, h) = self.screen_size();
        (x.clamp(0, (w - 1).max(0)), y.clamp(0, (h - 1).max(0)))
    }

    // Backend dispatch: every direct call into the input backend goes through
    // one of these, so the public API above does not change with the backend.
    // They take the `backend` field by reference rather than `&mut self`,
    // because the callers hold a BusyGuard, which borrows `self.shared`.

    fn raw_move(backend: &mut Backend, x: i32, y: i32) -> Result<()> {
        match backend {
            Backend::Enigo(enigo) => enigo
                .move_mouse(x, y, Coordinate::Abs)
                .map_err(|e| anyhow!("move: {e}")),
            #[cfg(target_os = "linux")]
            Backend::Uinput(u) => u
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .move_to(x, y),
        }
    }

    fn raw_button(backend: &mut Backend, button: Button, direction: Direction) -> Result<()> {
        match backend {
            Backend::Enigo(enigo) => enigo
                .button(button, direction)
                .map_err(|e| anyhow!("button: {e}")),
            #[cfg(target_os = "linux")]
            Backend::Uinput(u) => {
                let mut dev = u.lock().unwrap_or_else(|e| e.into_inner());
                match direction {
                    Direction::Press => dev.button(button, true),
                    Direction::Release => dev.button(button, false),
                    Direction::Click => {
                        dev.button(button, true)?;
                        dev.button(button, false)
                    }
                }
            }
        }
    }

    fn raw_click(
        backend: &mut Backend,
        x: i32,
        y: i32,
        button: Button,
        count: u32,
    ) -> Result<()> {
        match backend {
            Backend::Enigo(enigo) => fast::click(enigo, x, y, button, count),
            #[cfg(target_os = "linux")]
            Backend::Uinput(u) => u
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .click(x, y, button, count),
        }
    }

    fn raw_scroll(backend: &mut Backend, dx: i32, dy: i32) -> Result<()> {
        match backend {
            Backend::Enigo(enigo) => {
                if dy != 0 {
                    enigo
                        .scroll(dy, Axis::Vertical)
                        .map_err(|e| anyhow!("scroll: {e}"))?;
                }
                if dx != 0 {
                    enigo
                        .scroll(dx, Axis::Horizontal)
                        .map_err(|e| anyhow!("scroll: {e}"))?;
                }
                Ok(())
            }
            #[cfg(target_os = "linux")]
            Backend::Uinput(u) => u
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .scroll(dx, dy),
        }
    }

    fn raw_key(backend: &mut Backend, key: Key, direction: Direction) -> Result<()> {
        match backend {
            Backend::Enigo(enigo) => enigo
                .key(key, direction)
                .map_err(|e| anyhow!("key: {e}")),
            #[cfg(target_os = "linux")]
            Backend::Uinput(u) => {
                let mut dev = u.lock().unwrap_or_else(|e| e.into_inner());
                match direction {
                    Direction::Press => dev.key(key, true),
                    Direction::Release => dev.key(key, false),
                    Direction::Click => {
                        dev.key(key, true)?;
                        dev.key(key, false)
                    }
                }
            }
        }
    }

    fn raw_text(backend: &mut Backend, text: &str) -> Result<()> {
        match backend {
            Backend::Enigo(enigo) => enigo.text(text).map_err(|e| anyhow!("type: {e}")),
            #[cfg(target_os = "linux")]
            Backend::Uinput(u) => u
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .text(text),
        }
    }

    pub fn move_to(&mut self, x: i32, y: i32) -> Result<()> {
        self.check()?;
        let (x, y) = self.clamp(x, y);
        let _busy = BusyGuard::new(&self.shared);
        let (sx, sy) = self.cursor();
        let dist = (((x - sx) as f32).powi(2) + ((y - sy) as f32).powi(2)).sqrt();
        let base = self.speed().move_millis() as f32;
        // Short hops are quicker than long sweeps.
        let millis = if base == 0.0 {
            0.0
        } else {
            (base * (0.35 + 0.65 * (dist / 900.0).min(1.0))).max(16.0)
        };
        if millis > 0.0 && dist > 2.0 {
            let start = Instant::now();
            let total = Duration::from_secs_f32(millis / 1000.0);
            loop {
                let t = (start.elapsed().as_secs_f32() / total.as_secs_f32()).min(1.0);
                let e = ease_in_out(t);
                let cx = sx as f32 + (x - sx) as f32 * e;
                let cy = sy as f32 + (y - sy) as f32 * e;
                Self::raw_move(&mut self.backend, cx.round() as i32, cy.round() as i32)?;
                self.shared.set_agent_pos(cx.round() as i32, cy.round() as i32);
                if t >= 1.0 {
                    break;
                }
                if self.shared.stop_requested() {
                    return Err(Interrupted.into());
                }
                std::thread::sleep(Duration::from_millis(8));
            }
        }
        Self::raw_move(&mut self.backend, x, y)?;
        self.shared.set_agent_pos(x, y);
        self.shared.repaint();
        Ok(())
    }

    pub fn click(&mut self, x: i32, y: i32, button: Button, count: u32) -> Result<()> {
        self.move_to(x, y)?;
        self.check()?;
        let (x, y) = self.clamp(x, y);
        let _busy = BusyGuard::new(&self.shared);
        // Events that carry their own position and click count: a plain
        // button press goes where the OS thinks the cursor is (it can lag
        // the move) and is counted as a double-click when it follows the
        // previous click within the double-click time, wherever that was.
        Self::raw_click(&mut self.backend, x, y, button, count.clamp(1, 3))
    }

    /// Reflex-speed click: jump straight to (x, y) and click there, with no
    /// easing and no reliance on the OS having caught up with the cursor
    /// move (on macOS the button events carry the position themselves and a
    /// fresh click count, so rapid clicks on different targets never turn
    /// into double-clicks). Still yields to a stop or takeover.
    pub fn click_at(&mut self, x: i32, y: i32, button: Button, count: u32) -> Result<()> {
        self.check()?;
        let (x, y) = self.clamp(x, y);
        let _busy = BusyGuard::new(&self.shared);
        self.shared.set_agent_pos(x, y);
        Self::raw_click(&mut self.backend, x, y, button, count.clamp(1, 3))
    }

    /// Reflex-speed hover: jump straight to (x, y).
    pub fn move_instant(&mut self, x: i32, y: i32) -> Result<()> {
        self.check()?;
        let (x, y) = self.clamp(x, y);
        let _busy = BusyGuard::new(&self.shared);
        self.shared.set_agent_pos(x, y);
        Self::raw_move(&mut self.backend, x, y)
    }

    pub fn drag(&mut self, from: (i32, i32), to: (i32, i32)) -> Result<()> {
        self.move_to(from.0, from.1)?;
        self.check()?;
        {
            let _busy = BusyGuard::new(&self.shared);
            Self::raw_button(&mut self.backend, Button::Left, Direction::Press)?;
        }
        std::thread::sleep(Duration::from_millis(60));
        let r = self.move_to(to.0, to.1);
        std::thread::sleep(Duration::from_millis(60));
        let _busy = BusyGuard::new(&self.shared);
        Self::raw_button(&mut self.backend, Button::Left, Direction::Release)?;
        r
    }

    pub fn scroll(&mut self, x: i32, y: i32, dx: i32, dy: i32) -> Result<()> {
        self.move_to(x, y)?;
        self.check()?;
        let _busy = BusyGuard::new(&self.shared);
        Self::raw_scroll(&mut self.backend, dx, dy)
    }

    /// Type text, in chunks so a stop takes effect quickly.
    pub fn type_text(&mut self, text: &str) -> Result<()> {
        let chars: Vec<char> = text.chars().collect();
        let chunk = match self.speed() {
            MouseSpeed::Slow => 4,
            MouseSpeed::Normal => 24,
            MouseSpeed::Fast | MouseSpeed::Instant => 200,
        };
        for piece in chars.chunks(chunk) {
            self.check()?;
            let s: String = piece.iter().collect();
            let _busy = BusyGuard::new(&self.shared);
            // Newlines go through as Return so they work in every app.
            for (i, line) in s.split('\n').enumerate() {
                if i > 0 {
                    Self::raw_key(&mut self.backend, Key::Return, Direction::Click)?;
                }
                if !line.is_empty() {
                    Self::raw_text(&mut self.backend, line)?;
                }
            }
        }
        Ok(())
    }

    /// Press a key combination such as `cmd+shift+t`, `enter`, `ctrl+c`.
    pub fn key_combo(&mut self, combo: &str) -> Result<()> {
        self.check()?;
        let keys = layout_free(parse_combo(combo)?);
        let _busy = BusyGuard::new(&self.shared);
        if cfg!(target_os = "macos")
            && let Some(Key::Unicode(c)) = keys.iter().find(|k| matches!(k, Key::Unicode(_)))
        {
            // Not on the ANSI table: a lone character is typed as text (no
            // layout lookup); with modifiers it cannot be pressed safely.
            if keys.len() == 1 {
                return Self::raw_text(&mut self.backend, &c.to_string());
            }
            bail!("cannot press {combo:?}: {c:?} is not on a US keyboard");
        }
        let (mods, main) = keys.split_at(keys.len() - 1);
        for (i, m) in mods.iter().enumerate() {
            if let Err(e) = Self::raw_key(&mut self.backend, *m, Direction::Press) {
                // Release the modifiers pressed so far, in reverse order,
                // ignoring release errors, then report the failure.
                for held in mods[..i].iter().rev() {
                    let _ = Self::raw_key(&mut self.backend, *held, Direction::Release);
                }
                return Err(e);
            }
        }
        let r = Self::raw_key(&mut self.backend, main[0], Direction::Click);
        for m in mods.iter().rev() {
            let _ = Self::raw_key(&mut self.backend, *m, Direction::Release);
        }
        r?;
        Ok(())
    }
}

/// Direct, unanimated clicks for the reflex engine.
pub(crate) mod fast {
    use anyhow::{anyhow, Result};
    use enigo::{Button, Enigo};

    #[cfg(target_os = "macos")]
    pub fn click(_enigo: &mut Enigo, x: i32, y: i32, button: Button, count: u32) -> Result<()> {
        use std::ffi::c_void;
        #[repr(C)]
        #[derive(Clone, Copy)]
        struct CGPoint {
            x: f64,
            y: f64,
        }
        #[link(name = "CoreGraphics", kind = "framework")]
        unsafe extern "C" {
            fn CGEventCreateMouseEvent(source: *const c_void, kind: u32, at: CGPoint, button: u32) -> *mut c_void;
            fn CGEventSetIntegerValueField(event: *mut c_void, field: u32, value: i64);
            fn CGEventPost(tap: u32, event: *mut c_void);
        }
        #[link(name = "CoreFoundation", kind = "framework")]
        unsafe extern "C" {
            fn CFRelease(cf: *const c_void);
        }
        const MOUSE_MOVED: u32 = 5;
        const CLICK_STATE: u32 = 1; // kCGMouseEventClickState
        const HID_TAP: u32 = 0; // kCGHIDEventTap
        let (down, up, cg_button) = match button {
            Button::Right => (3, 4, 1),
            Button::Middle => (25, 26, 2),
            _ => (1, 2, 0),
        };
        let at = CGPoint { x: x as f64, y: y as f64 };
        let post = |kind: u32, state: i64| -> Result<()> {
            // SAFETY: plain CoreGraphics C calls; a null source is allowed,
            // the event is checked for null and released after posting.
            unsafe {
                let ev = CGEventCreateMouseEvent(std::ptr::null(), kind, at, cg_button);
                if ev.is_null() {
                    return Err(anyhow!("click: could not create a mouse event"));
                }
                if state > 0 {
                    CGEventSetIntegerValueField(ev, CLICK_STATE, state);
                }
                CGEventPost(HID_TAP, ev);
                CFRelease(ev);
            }
            Ok(())
        };
        post(MOUSE_MOVED, 0)?;
        for n in 1..=count as i64 {
            post(down, n)?;
            post(up, n)?;
        }
        Ok(())
    }

    #[cfg(not(target_os = "macos"))]
    pub fn click(enigo: &mut Enigo, x: i32, y: i32, button: Button, count: u32) -> Result<()> {
        use enigo::{Coordinate, Direction, Mouse};
        enigo
            .move_mouse(x, y, Coordinate::Abs)
            .map_err(|e| anyhow!("move: {e}"))?;
        for _ in 0..count {
            enigo
                .button(button, Direction::Click)
                .map_err(|e| anyhow!("click: {e}"))?;
        }
        Ok(())
    }
}

fn ease_in_out(t: f32) -> f32 {
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
    }
}

/// Parse `cmd+shift+t` style combos. The last key is the one pressed; the
/// others are held.
pub fn parse_combo(combo: &str) -> Result<Vec<Key>> {
    let parts: Vec<String> = combo
        .split(['+', '-'])
        .map(|p| p.trim().to_lowercase())
        .filter(|p| !p.is_empty())
        .collect();
    // "cmd+-" / "ctrl++" style combos lose the key in the split above.
    let parts = if parts.is_empty() || combo.ends_with("++") || combo.ends_with("+-") {
        let mut p = parts;
        p.push(combo.chars().last().unwrap_or('+').to_string());
        p
    } else {
        parts
    };
    if parts.is_empty() {
        bail!("empty key combo");
    }
    parts.iter().map(|p| name_to_key(p)).collect()
}

/// enigo turns `Key::Unicode` into a key code by asking the keyboard layout
/// (TSMGetInputSourceProperty), which macOS only allows on the main thread:
/// from the agent thread it aborts the app. Use fixed ANSI key codes instead,
/// adding Shift for shifted characters.
#[cfg(target_os = "macos")]
fn layout_free(keys: Vec<Key>) -> Vec<Key> {
    let mut out: Vec<Key> = Vec::with_capacity(keys.len() + 1);
    let n = keys.len();
    for (i, k) in keys.into_iter().enumerate() {
        match k {
            Key::Unicode(c) => match ansi_keycode(c) {
                Some((code, shift)) => {
                    if shift && i + 1 == n && !out.contains(&Key::Shift) {
                        out.push(Key::Shift);
                    }
                    out.push(Key::Other(code as u32));
                }
                None => out.push(Key::Unicode(c)),
            },
            other => out.push(other),
        }
    }
    out
}

#[cfg(not(target_os = "macos"))]
fn layout_free(keys: Vec<Key>) -> Vec<Key> {
    keys
}

/// US ANSI virtual key code for a character, and whether it needs Shift.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn ansi_keycode(c: char) -> Option<(u16, bool)> {
    const PLAIN: &[(char, u16)] = &[
        ('a', 0x00), ('s', 0x01), ('d', 0x02), ('f', 0x03), ('h', 0x04), ('g', 0x05),
        ('z', 0x06), ('x', 0x07), ('c', 0x08), ('v', 0x09), ('b', 0x0B), ('q', 0x0C),
        ('w', 0x0D), ('e', 0x0E), ('r', 0x0F), ('y', 0x10), ('t', 0x11), ('1', 0x12),
        ('2', 0x13), ('3', 0x14), ('4', 0x15), ('6', 0x16), ('5', 0x17), ('=', 0x18),
        ('9', 0x19), ('7', 0x1A), ('-', 0x1B), ('8', 0x1C), ('0', 0x1D), (']', 0x1E),
        ('o', 0x1F), ('u', 0x20), ('[', 0x21), ('i', 0x22), ('p', 0x23), ('l', 0x25),
        ('j', 0x26), ('\'', 0x27), ('k', 0x28), (';', 0x29), ('\\', 0x2A), (',', 0x2B),
        ('/', 0x2C), ('n', 0x2D), ('m', 0x2E), ('.', 0x2F), ('`', 0x32), (' ', 0x31),
    ];
    const SHIFTED: &[(char, char)] = &[
        ('!', '1'), ('@', '2'), ('#', '3'), ('$', '4'), ('%', '5'), ('^', '6'),
        ('&', '7'), ('*', '8'), ('(', '9'), (')', '0'), ('_', '-'), ('+', '='),
        ('{', '['), ('}', ']'), ('|', '\\'), (':', ';'), ('"', '\''), ('<', ','),
        ('>', '.'), ('?', '/'), ('~', '`'),
    ];
    let find = |ch: char| PLAIN.iter().find(|(k, _)| *k == ch).map(|(_, v)| *v);
    if let Some(code) = find(c) {
        return Some((code, false));
    }
    if c.is_ascii_uppercase() {
        return find(c.to_ascii_lowercase()).map(|code| (code, true));
    }
    SHIFTED
        .iter()
        .find(|(k, _)| *k == c)
        .and_then(|(_, base)| find(*base))
        .map(|code| (code, true))
}

fn name_to_key(name: &str) -> Result<Key> {
    let k = match name {
        "cmd" | "command" | "meta" | "super" | "win" | "windows" => Key::Meta,
        "ctrl" | "control" => Key::Control,
        "alt" | "option" | "opt" => Key::Alt,
        "shift" => Key::Shift,
        "enter" | "return" => Key::Return,
        "esc" | "escape" => Key::Escape,
        "tab" => Key::Tab,
        "space" | "spacebar" => Key::Space,
        "backspace" => Key::Backspace,
        "delete" | "del" | "forwarddelete" => Key::Delete,
        "up" | "uparrow" | "arrowup" => Key::UpArrow,
        "down" | "downarrow" | "arrowdown" => Key::DownArrow,
        "left" | "leftarrow" | "arrowleft" => Key::LeftArrow,
        "right" | "rightarrow" | "arrowright" => Key::RightArrow,
        "home" => Key::Home,
        "end" => Key::End,
        "pageup" | "pgup" => Key::PageUp,
        "pagedown" | "pgdn" => Key::PageDown,
        "capslock" => Key::CapsLock,
        "f1" => Key::F1,
        "f2" => Key::F2,
        "f3" => Key::F3,
        "f4" => Key::F4,
        "f5" => Key::F5,
        "f6" => Key::F6,
        "f7" => Key::F7,
        "f8" => Key::F8,
        "f9" => Key::F9,
        "f10" => Key::F10,
        "f11" => Key::F11,
        "f12" => Key::F12,
        "plus" => Key::Unicode('+'),
        "minus" => Key::Unicode('-'),
        s if s.chars().count() == 1 => Key::Unicode(s.chars().next().unwrap_or(' ')),
        other => bail!("unknown key {other:?}"),
    };
    Ok(k)
}

pub fn button_from(name: &str) -> Button {
    match name.to_lowercase().as_str() {
        "right" => Button::Right,
        "middle" => Button::Middle,
        _ => Button::Left,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_common_combos() {
        assert_eq!(parse_combo("cmd+c").unwrap(), vec![Key::Meta, Key::Unicode('c')]);
        assert_eq!(
            parse_combo("Ctrl+Shift+T").unwrap(),
            vec![Key::Control, Key::Shift, Key::Unicode('t')]
        );
        assert_eq!(parse_combo("enter").unwrap(), vec![Key::Return]);
        assert_eq!(ansi_keycode('c'), Some((0x08, false)));
        assert_eq!(ansi_keycode('T'), Some((0x11, true)));
        assert_eq!(ansi_keycode('+'), Some((0x18, true)));
        assert_eq!(ansi_keycode('é'), None);
        assert_eq!(parse_combo("cmd+plus").unwrap(), vec![Key::Meta, Key::Unicode('+')]);
        assert!(parse_combo("cmd+nonsense").is_err());
    }

    #[test]
    fn easing_is_monotonic_and_bounded() {
        let mut prev = 0.0;
        for i in 0..=100 {
            let v = ease_in_out(i as f32 / 100.0);
            assert!(v >= prev - 1e-6 && (0.0..=1.0).contains(&v));
            prev = v;
        }
    }
}
