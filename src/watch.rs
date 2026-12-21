//! Watches the real mouse and keyboard.
//!
//! * Your input always wins: if the cursor moves while the agent is not
//!   moving it, the agent pauses ("You're in control").
//! * Pressing Escape twice stops the session.
//! * The global hotkey opens the bar, or stops a running session.

use crate::shared::{Shared, Status};
use device_query::{DeviceQuery, DeviceState, Keycode};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
mod linux;

const POLL: Duration = Duration::from_millis(12);
const DOUBLE_ESC: Duration = Duration::from_millis(600);
/// Movement beyond this many points from where the agent left the cursor
/// counts as the user taking over; on the Linux evdev path it is also the
/// total distance the user's motion must add up to within the motion window.
pub(crate) const TAKEOVER_DISTANCE: i32 = 8;
/// After our own input, how long the pointer may still be moving because of it.
const SETTLE: Duration = Duration::from_millis(120);
/// Shown when no input device could be read at startup; withdrawn again as
/// soon as a reader is running, so it does not outlive the problem.
#[cfg(target_os = "linux")]
const NO_INPUT_NOTICE: &str = "Cannot read the input devices, so takeover detection, double-Esc and the hotkey are off. Add your user to the `input` group, log out and back in, then restart.";

#[derive(Debug, Clone, PartialEq)]
pub struct Hotkey {
    pub cmd: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub key: Keycode,
}

impl Hotkey {
    pub fn parse(s: &str) -> Option<Hotkey> {
        let mut hk = Hotkey {
            cmd: false,
            ctrl: false,
            alt: false,
            shift: false,
            key: Keycode::Space,
        };
        let mut key = None;
        for part in s.split('+').map(|p| p.trim().to_lowercase()) {
            match part.as_str() {
                "cmd" | "command" | "meta" | "super" | "win" => hk.cmd = true,
                "ctrl" | "control" => hk.ctrl = true,
                "alt" | "option" | "opt" => hk.alt = true,
                "shift" => hk.shift = true,
                other => key = keycode_from(other),
            }
        }
        hk.key = key?;
        Some(hk)
    }

    fn pressed(&self, keys: &[Keycode]) -> bool {
        let has = |k: &[Keycode]| k.iter().any(|x| keys.contains(x));
        let cmd = has(&[Keycode::Command, Keycode::RCommand, Keycode::LMeta, Keycode::RMeta]);
        let ctrl = has(&[Keycode::LControl, Keycode::RControl]);
        let alt = has(&[Keycode::LAlt, Keycode::RAlt, Keycode::LOption, Keycode::ROption]);
        let shift = has(&[Keycode::LShift, Keycode::RShift]);
        cmd == self.cmd
            && ctrl == self.ctrl
            && alt == self.alt
            && shift == self.shift
            && keys.contains(&self.key)
    }
}

fn keycode_from(name: &str) -> Option<Keycode> {
    let k = match name {
        "space" => Keycode::Space,
        "enter" | "return" => Keycode::Enter,
        "esc" | "escape" => Keycode::Escape,
        "tab" => Keycode::Tab,
        "f1" => Keycode::F1,
        "f2" => Keycode::F2,
        "f3" => Keycode::F3,
        "f4" => Keycode::F4,
        "f5" => Keycode::F5,
        "f6" => Keycode::F6,
        "f7" => Keycode::F7,
        "f8" => Keycode::F8,
        "f9" => Keycode::F9,
        "f10" => Keycode::F10,
        "f11" => Keycode::F11,
        "f12" => Keycode::F12,
        s if s.len() == 1 => {
            let c = s.chars().next()?.to_ascii_uppercase();
            if c.is_ascii_digit() {
                format!("Key{c}").parse().ok()?
            } else {
                c.to_string().parse().ok()?
            }
        }
        _ => return None,
    };
    Some(k)
}

/// The double-Escape and hotkey part of watching the keys: which keys were
/// down last, when the first Escape of a possible pair was seen, and whether
/// the hotkey is down.
#[derive(Default)]
struct KeyWatch {
    last_keys: Vec<Keycode>,
    last_esc: Option<Instant>,
    hotkey_down: bool,
}

impl KeyWatch {
    /// One poll of the held keys. `own_esc_possible`: true when an Escape
    /// press may be the agent's own (the device_query path passes `busy`);
    /// the evdev path passes false, because it never sees the agent's device.
    fn step(
        &mut self,
        shared: &Shared,
        keys: Vec<Keycode>,
        own_esc_possible: bool,
        running: bool,
    ) {
        let hotkey = Hotkey::parse(&shared.config.read().behavior.hotkey);
        // --- Escape twice → stop -------------------------------------
        let esc_now =
            keys.contains(&Keycode::Escape) && !self.last_keys.contains(&Keycode::Escape);
        if esc_now && !own_esc_possible {
            match self.last_esc {
                Some(t) if t.elapsed() < DOUBLE_ESC => {
                    if running {
                        log::info!("double Escape: stopping");
                        shared.request_stop();
                    }
                    self.last_esc = None;
                }
                _ => self.last_esc = Some(Instant::now()),
            }
        }
        // --- Hotkey --------------------------------------------------
        if let Some(hk) = &hotkey {
            let down = hk.pressed(&keys);
            if down && !self.hotkey_down {
                if running {
                    shared.request_stop();
                } else {
                    shared.ui.lock().hotkey_fired = true;
                    shared.repaint();
                }
            }
            self.hotkey_down = down;
        }
        self.last_keys = keys;
    }
}

pub fn start(shared: Arc<Shared>) {
    std::thread::Builder::new()
        .name("input-watch".into())
        .spawn(move || run(shared))
        .expect("spawn input watcher");
}

fn run(shared: Arc<Shared>) {
    #[cfg(target_os = "linux")]
    if std::env::var("WAYLAND_DISPLAY").is_ok_and(|v| !v.is_empty()) {
        let input = linux::EvdevInput::start();
        if !input.has_readers() {
            shared.notice(NO_INPUT_NOTICE);
        }
        return run_evdev(shared, input);
    }
    let Some(dev) = DeviceState::checked_new() else {
        shared.notice(
            "Accessibility permission is missing: takeover detection, double-Esc and the hotkey \
             are off. Enable it in System Settings → Privacy & Security → Accessibility, then restart.",
        );
        return;
    };
    let mut keywatch = KeyWatch::default();
    let mut last_mouse = dev.get_mouse().coords;

    let mut last_busy: Option<Instant> = None;
    let mut last_seq = shared.agent_input_seq.load(Ordering::SeqCst);
    loop {
        std::thread::sleep(POLL);
        let keys = dev.get_keys();
        let mouse = dev.get_mouse();
        let busy = shared.agent_busy.load(Ordering::SeqCst);
        let running = shared.running.load(Ordering::SeqCst);
        keywatch.step(&shared, keys, busy, running);

        // --- Takeover ------------------------------------------------
        let moved = mouse.coords != last_mouse;
        let user_click = mouse.button_pressed.iter().skip(1).any(|b| *b);
        let demo = shared.demo.load(Ordering::SeqCst);
        if !running {
            shared.agent_acted.store(false, Ordering::SeqCst);
        }
        let acted = running && shared.agent_acted.load(Ordering::SeqCst);
        // Our own input lands a little after it is posted (a fast click is
        // posted at once and the cursor arrives a few ms later): until it
        // has settled, wherever the pointer goes is ours.
        let seq = shared.agent_input_seq.load(Ordering::SeqCst);
        if busy || seq != last_seq {
            last_busy = Some(Instant::now());
            last_seq = seq;
        }
        let settling = last_busy.is_some_and(|t| t.elapsed() < SETTLE);
        // Until the agent has used the mouse/keyboard in this task, the
        // pointer is the user's (they just clicked Send): not a takeover.
        // (The demo moves its own cursor: leave it alone.)
        if running && !acted && !demo {
            shared.set_agent_pos(mouse.coords.0, mouse.coords.1);
        }
        // In a live call the user is at the computer and talking to the
        // model: their mouse is theirs to use between its actions (they say
        // "stop" to stop it), so moving it is not a takeover.
        let live = shared.live.load(Ordering::SeqCst);
        if running && acted && !busy && !settling && !demo && !live && !shared.takeover.load(Ordering::SeqCst) {
            let status = shared.status();
            let yielding = matches!(status, Status::Paused | Status::Review(_));
            let (ax, ay) = shared.agent_pos();
            let far = (mouse.coords.0 - ax).abs() > TAKEOVER_DISTANCE
                || (mouse.coords.1 - ay).abs() > TAKEOVER_DISTANCE;
            if !yielding && ((moved && far) || (user_click && far)) {
                log::info!("user took over at {:?}", mouse.coords);
                shared.takeover.store(true, Ordering::SeqCst);
                shared.set_status(Status::Paused);
            }
        }
        if settling {
            // Our own motion: keep the reference point in sync.
            shared.set_agent_pos(mouse.coords.0, mouse.coords.1);
        }
        last_mouse = mouse.coords;
    }
}

/// After a review is approved, a pause is resumed or the agent first acts,
/// input that was meant for that (moving to the button, the click) must not
/// count as taking over again.
#[cfg(target_os = "linux")]
const REARM_GRACE: Duration = Duration::from_millis(250);

/// Whether input may count as a takeover: only once [`REARM_GRACE`] has
/// passed since the last moment takeover was not eligible, so input meant
/// for approving a review, resuming, or the agent's first action is not
/// mistaken for taking over.
#[cfg(target_os = "linux")]
struct Rearm {
    armed_at: Instant,
}

#[cfg(target_os = "linux")]
impl Rearm {
    /// Records this poll's eligibility and says whether input may count.
    fn update(&mut self, eligible: bool, now: Instant) -> bool {
        if !eligible {
            self.armed_at = now + REARM_GRACE;
            false
        } else {
            now >= self.armed_at
        }
    }
}

/// The Wayland path: the user's input comes from the kernel devices through
/// [`linux::EvdevInput`], which skips the agent's own virtual device, so any
/// motion it sees is the user's. The takeover decision itself — the motion
/// threshold, the tap window, the button presses — is made in [`linux`]'s
/// state machine; this loop only gates its signals on the session state.
#[cfg(target_os = "linux")]
fn run_evdev(shared: Arc<Shared>, input: linux::EvdevInput) {
    let mut keywatch = KeyWatch::default();
    let mut rearm = Rearm {
        armed_at: Instant::now(),
    };
    let mut last_takeovers = input.takeovers();
    // If startup said the input devices could not be read, withdraw that
    // notice as soon as a reader is actually running, so it does not claim
    // the features are off once they work.
    let mut notice_live = shared
        .ui
        .lock()
        .notices
        .iter()
        .any(|n| n == NO_INPUT_NOTICE);
    loop {
        std::thread::sleep(POLL);
        if notice_live && input.has_readers() {
            shared.ui.lock().notices.retain(|n| n != NO_INPUT_NOTICE);
            notice_live = false;
        }
        let running = shared.running.load(Ordering::SeqCst);
        keywatch.step(&shared, input.keys(), false, running);

        // --- Takeover ------------------------------------------------
        // No busy/settling gate: evdev never sees the agent's own device,
        // so any motion here is the user's, even during the agent's move.
        let demo = shared.demo.load(Ordering::SeqCst);
        if !running {
            shared.agent_acted.store(false, Ordering::SeqCst);
        }
        let acted = running && shared.agent_acted.load(Ordering::SeqCst);
        // In a live call the user is at the computer and talking to the
        // model: their mouse is theirs to use between its actions (they say
        // "stop" to stop it), so moving it is not a takeover.
        let live = shared.live.load(Ordering::SeqCst);
        let status = shared.status();
        let yielding = matches!(status, Status::Paused | Status::Review(_));
        let eligible = running
            && acted
            && !demo
            && !live
            && !shared.takeover.load(Ordering::SeqCst)
            && !yielding;
        let takeovers = input.takeovers();
        if rearm.update(eligible, Instant::now()) && takeovers > last_takeovers {
            log::info!("user took over");
            shared.takeover.store(true, Ordering::SeqCst);
            shared.set_status(Status::Paused);
        }
        last_takeovers = takeovers;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    #[test]
    fn parses_hotkeys() {
        let hk = Hotkey::parse("cmd+shift+space").unwrap();
        assert!(hk.cmd && hk.shift && !hk.ctrl && !hk.alt);
        assert_eq!(hk.key, Keycode::Space);
        let hk = Hotkey::parse("ctrl+alt+k").unwrap();
        assert_eq!(hk.key, Keycode::K);
        assert!(Hotkey::parse("cmd+shift").is_none());
    }

    #[test]
    fn hotkey_requires_exact_modifiers() {
        let hk = Hotkey::parse("cmd+shift+space").unwrap();
        assert!(hk.pressed(&[Keycode::Command, Keycode::LShift, Keycode::Space]));
        assert!(!hk.pressed(&[Keycode::Command, Keycode::Space]));
        assert!(!hk.pressed(&[
            Keycode::Command,
            Keycode::LShift,
            Keycode::LControl,
            Keycode::Space
        ]));
    }

    #[test]
    fn double_escape_stops_a_running_session() {
        let shared = Shared::new(Config::default());
        shared.running.store(true, Ordering::SeqCst);
        let mut keywatch = KeyWatch::default();
        // The first Escape arms the pair; the second within the window stops.
        keywatch.step(&shared, vec![Keycode::Escape], false, true);
        assert!(!shared.stop_requested());
        keywatch.step(&shared, vec![], false, true);
        keywatch.step(&shared, vec![Keycode::Escape], false, true);
        assert!(shared.stop_requested());
    }

    #[test]
    fn own_escape_never_stops() {
        let shared = Shared::new(Config::default());
        shared.running.store(true, Ordering::SeqCst);
        let mut keywatch = KeyWatch::default();
        // An Escape that may be the agent's own never counts, however fast.
        keywatch.step(&shared, vec![Keycode::Escape], true, true);
        keywatch.step(&shared, vec![], true, true);
        keywatch.step(&shared, vec![Keycode::Escape], true, true);
        assert!(!shared.stop_requested());
    }

    #[test]
    fn hotkey_fires_when_not_running() {
        let shared = Shared::new(Config::default());
        let mut keywatch = KeyWatch::default();
        // The default hotkey is "cmd+shift+space" (config.rs).
        keywatch.step(
            &shared,
            vec![Keycode::Command, Keycode::LShift, Keycode::Space],
            false,
            false,
        );
        assert!(shared.ui.lock().hotkey_fired);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn rearm_waits_out_the_grace_period() {
        let now = Instant::now();
        let grace_end = now + REARM_GRACE;
        let mut rearm = Rearm { armed_at: now };

        // Not eligible: cannot count, and arming moves to now + the grace.
        assert!(!rearm.update(false, now));
        assert_eq!(rearm.armed_at, grace_end);

        // Eligible but within the grace: cannot count.
        assert!(!rearm.update(true, now + REARM_GRACE / 2));

        // Eligible after the grace: can count.
        assert!(rearm.update(true, grace_end));

        // Ineligible again re-arms: cannot count until the new grace ends.
        let later = grace_end + Duration::from_millis(100);
        assert!(!rearm.update(false, later));
        assert!(!rearm.update(true, later + REARM_GRACE / 2));
        assert!(rearm.update(true, later + REARM_GRACE));
    }
}
