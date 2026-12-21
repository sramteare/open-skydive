//! Move the bar window under Hyprland.
//!
//! Wayland does not let an app move its own window, so winit's
//! `ViewportCommand::OuterPosition` does nothing on Hyprland and the
//! compositor centres the floating bar on the monitor. This module runs
//! `hyprctl dispatch movewindowpixel` on a background thread instead, so the
//! UI thread is never blocked. Positions are relative to the target monitor;
//! the worker thread reads the monitor's origin itself, not the caller.

use super::BAR_TITLE;

/// The `hyprctl` arguments moving the bar so its top-left is at the global
/// layout position `x`, `y`: the position is absolute (`exact`), the window
/// matched by its title.
fn move_args(x: i32, y: i32) -> [String; 3] {
    [
        "dispatch".to_string(),
        "movewindowpixel".to_string(),
        format!("exact {x} {y},title:^({BAR_TITLE})$"),
    ]
}

/// Move the bar so its top-left is at (`x`, `y`) relative to the target
/// monitor's top-left.
///
/// Does nothing when `HYPRLAND_INSTANCE_SIGNATURE` is unset or empty (not a
/// Hyprland session). The monitor origin is read on a lazily started
/// background thread, which also runs the `hyprctl` call, so the caller is
/// never blocked: positions sent in quick succession collapse to the newest
/// one, a global position equal to the last applied one is skipped (a monitor
/// change still moves the window), and errors are ignored.
pub fn move_bar(x: f32, y: f32) {
    if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_none_or(|v| v.is_empty()) {
        return;
    }
    static SENDER: std::sync::OnceLock<std::sync::mpsc::Sender<(f32, f32)>> =
        std::sync::OnceLock::new();
    let tx = SENDER.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<(f32, f32)>();
        std::thread::spawn(move || {
            let mut last: Option<(i32, i32)> = None;
            while let Ok(mut newest) = rx.recv() {
                // Keep draining so only the newest position is applied.
                while let Ok(p) = rx.try_recv() {
                    newest = p;
                }
                let Some((ox, oy)) = crate::control::linux::target_origin() else {
                    continue;
                };
                let global = (
                    (ox + newest.0 as f64).round() as i32,
                    (oy + newest.1 as f64).round() as i32,
                );
                if last == Some(global) {
                    continue;
                }
                last = Some(global);
                let (x, y) = global;
                let args = move_args(x, y);
                let _ = crate::control::linux::hyprctl(
                    &args.iter().map(String::as_str).collect::<Vec<_>>(),
                );
            }
        });
        tx
    });
    let _ = tx.send((x, y));
}

/// Whether Hyprland's active window belongs to this process.
///
/// `activewindow_json` is the output of `hyprctl activewindow -j`; Hyprland
/// prints `{}` when nothing is focused. Any parse error means false.
fn ours_has_focus(activewindow_json: &str, our_pid: u32) -> bool {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(activewindow_json) else {
        return false;
    };
    v.get("pid")
        .and_then(serde_json::Value::as_u64)
        .is_some_and(|pid| pid == u64::from(our_pid))
}

/// Give keyboard focus back to the window the bar stole, then run `then`.
///
/// On Hyprland with `follow_mouse = 1`, clicking the bar focuses it, so the
/// agent's next keys would land here instead of the app it is working in.
/// Runs `hyprctl activewindow -j` and, only when this process owns the active
/// window, `hyprctl dispatch focuscurrentorlast` (Hyprland's dispatcher for
/// the previously focused window) on a background thread, so the UI thread is
/// never blocked; each call gives up after 1 s and kills the hung `hyprctl`
/// (see `crate::control::linux::hyprctl`), so `then` runs on that thread once
/// focus is back — on every path, including errors, "not ours" and a timed
/// out `hyprctl`. When `HYPRLAND_INSTANCE_SIGNATURE` is unset or empty (not a
/// Hyprland session) `then` runs directly on the caller's thread. Every error
/// is ignored.
pub fn give_focus_back(then: impl FnOnce() + Send + 'static) {
    if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_none_or(|v| v.is_empty()) {
        then();
        return;
    }
    std::thread::spawn(move || {
        let active = crate::control::linux::hyprctl(&["activewindow", "-j"]);
        if let Some(active) = active
            && ours_has_focus(&active, std::process::id())
        {
            let _ = crate::control::linux::hyprctl(&["dispatch", "focuscurrentorlast"]);
        }
        then();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn move_args_formats_the_dispatch() {
        assert_eq!(
            move_args(3728, 1245),
            [
                "dispatch",
                "movewindowpixel",
                "exact 3728 1245,title:^(Open Skydive Bar)$",
            ]
        );
    }

    #[test]
    fn ours_has_focus_matches_only_our_pid() {
        assert!(ours_has_focus(r#"{"pid": 4242, "class": "open-skydive"}"#, 4242));
        assert!(!ours_has_focus(r#"{"pid": 4242, "class": "open-skydive"}"#, 999));
        assert!(!ours_has_focus("{}", 4242));
        assert!(!ours_has_focus("not json", 4242));
    }
}