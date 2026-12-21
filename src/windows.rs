//! A read-only list of monitors, workspaces and windows, for the model.
//!
//! The core is pure: [`Snapshot`] plus [`describe`] turns a snapshot into
//! text for the model. On Linux the adapter reads `hyprctl -j` (see
//! [`snapshot`]); other platforms have no window list yet.

/// One monitor, in logical points.
#[derive(Debug, Clone, PartialEq)]
pub struct Monitor {
    pub id: i64,
    pub name: String,
    pub description: String,
    /// Physical size in pixels, as hyprctl reports it.
    pub width: f64,
    pub height: f64,
    pub scale: f64,
    pub x: f64,
    pub y: f64,
    /// Rotation: 1, 3, 5 or 7 are 90/270-degree rotations.
    pub transform: i32,
    pub active_workspace: String,
    /// Special workspace shown on this monitor; empty when none is.
    pub special_workspace: String,
}

/// One workspace.
#[derive(Debug, Clone, PartialEq)]
pub struct Workspace {
    pub id: i64,
    pub name: String,
    pub monitor: String,
    pub windows: i64,
    pub has_fullscreen: bool,
}

/// One window (hyprctl client).
#[derive(Debug, Clone, PartialEq)]
pub struct Window {
    pub class: String,
    pub title: String,
    pub workspace: String,
    /// Numeric monitor id, as hyprctl reports it.
    pub monitor_id: i64,
    pub floating: bool,
    pub pinned: bool,
    /// hyprctl `fullscreen`, a bitmask: 1 maximized, 2 full screen (3 is both).
    pub fullscreen: i64,
    pub x: i64,
    pub y: i64,
    pub width: i64,
    pub height: i64,
    pub focus_history_id: i64,
    pub hidden: bool,
}

/// Whether a `fullscreen` bitmask value is full screen (bit 2).
fn is_full_screen(fullscreen: i64) -> bool {
    fullscreen & 2 != 0
}

/// The `fullscreen` bitmask as a word for the model.
fn fullscreen_state(fullscreen: i64) -> &'static str {
    if is_full_screen(fullscreen) {
        "full screen"
    } else if fullscreen & 1 != 0 {
        "maximized"
    } else {
        "none"
    }
}

/// The name of the monitor with `id`, or an unknown marker.
fn monitor_name(s: &Snapshot, id: i64) -> String {
    s.monitors
        .iter()
        .find(|m| m.id == id)
        .map(|m| m.name.clone())
        .unwrap_or_else(|| format!("unknown (id {id})"))
}

/// A special workspace no monitor is showing.
fn is_hidden_special(s: &Snapshot, workspace: &str) -> bool {
    workspace.starts_with("special:") && !s.monitors.iter().any(|m| m.special_workspace == workspace)
}

/// The monitor's logical size, swapping width and height for 90/270-degree
/// rotations. On Linux this reuses the snapping in `control::linux`.
fn monitor_size(m: &Monitor) -> (i64, i64) {
    #[cfg(target_os = "linux")]
    {
        let (w, h) = if matches!(m.transform, 1 | 3 | 5 | 7) {
            crate::control::linux::logical_size(m.height, m.width, m.scale)
        } else {
            crate::control::linux::logical_size(m.width, m.height, m.scale)
        };
        (w.round() as i64, h.round() as i64)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let (w, h) = if m.scale > 0.0 {
            (m.width / m.scale, m.height / m.scale)
        } else {
            (m.width, m.height)
        };
        let (w, h) = if matches!(m.transform, 1 | 3 | 5 | 7) { (h, w) } else { (w, h) };
        (w.round() as i64, h.round() as i64)
    }
}

/// Monitors, workspaces and windows as one read.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Snapshot {
    pub monitors: Vec<Monitor>,
    pub workspaces: Vec<Workspace>,
    pub windows: Vec<Window>,
}

/// Windows listed by [`describe`]; the rest are counted, not listed.
const MAX_LISTED: usize = 60;

/// A snapshot as compact text for the model.
pub fn describe(s: &Snapshot) -> String {
    let mut out = String::from("Monitors:");
    for m in &s.monitors {
        let (w, h) = monitor_size(m);
        let mut line = format!(
            "- {} \"{}\" {w}x{h} @{} at ({}, {}) active workspace \"{}\"",
            m.name, m.description, m.scale, m.x as i64, m.y as i64, m.active_workspace
        );
        if !m.special_workspace.is_empty() {
            line.push_str(&format!(" special workspace \"{}\" shown", m.special_workspace));
        }
        out.push('\n');
        out.push_str(&line);
    }
    // Every full-screen window on a hidden special workspace, over all
    // windows: a warning must not depend on the 60-window listing cap.
    let warnings: Vec<&Window> = s
        .windows
        .iter()
        .filter(|w| is_full_screen(w.fullscreen) && is_hidden_special(s, &w.workspace))
        .collect();
    if !warnings.is_empty() {
        out.push_str("\nWarnings:");
        for w in warnings {
            let monitor = monitor_name(s, w.monitor_id);
            out.push_str(&format!(
                "\n- {} \"{}\" workspace \"{}\" monitor {}: full screen on hidden special workspace {}; Hyprland may still draw it over {}",
                w.class,
                crate::tools::ellipsize(&w.title, 80),
                w.workspace,
                monitor,
                w.workspace,
                monitor
            ));
        }
    }
    out.push_str("\nWorkspaces:");
    for ws in &s.workspaces {
        let mut line = format!(
            "- id {} \"{}\" on {}: {} window{}, full-screen or maximized window: {}",
            ws.id,
            ws.name,
            ws.monitor,
            ws.windows,
            if ws.windows == 1 { "" } else { "s" },
            if ws.has_fullscreen { "yes" } else { "no" }
        );
        if ws.name.starts_with("special:") {
            let shown_on: Vec<&str> = s
                .monitors
                .iter()
                .filter(|m| m.special_workspace == ws.name)
                .map(|m| m.name.as_str())
                .collect();
            if shown_on.is_empty() {
                line.push_str(" hidden (not shown on any monitor)");
            } else {
                line.push_str(&format!(" shown on {}", shown_on.join(", ")));
            }
        }
        out.push('\n');
        out.push_str(&line);
    }
    out.push_str("\nWindows:");
    if s.windows.is_empty() {
        out.push_str("\nno windows");
        return out;
    }
    for w in s.windows.iter().take(MAX_LISTED) {
        let monitor = monitor_name(s, w.monitor_id);
        let state = fullscreen_state(w.fullscreen);
        let mut line = format!(
            "- {} \"{}\" workspace \"{}\" monitor {} floating: {} pinned: {} full-screen: {} at ({}, {}) {}x{}",
            w.class,
            crate::tools::ellipsize(&w.title, 80),
            w.workspace,
            monitor,
            if w.floating { "yes" } else { "no" },
            if w.pinned { "yes" } else { "no" },
            state,
            w.x,
            w.y,
            w.width,
            w.height,
        );
        if w.focus_history_id == 0 {
            line.push_str(" focused");
        }
        if w.hidden {
            line.push_str(" hidden");
        }
        if is_hidden_special(s, &w.workspace) {
            if is_full_screen(w.fullscreen) {
                line.push_str(&format!(
                    " WARNING: full screen on hidden special workspace {}; Hyprland may still draw it over {}",
                    w.workspace, monitor
                ));
            } else {
                line.push_str(&format!(" hidden on special workspace {}", w.workspace));
            }
        }
        out.push('\n');
        out.push_str(&line);
    }
    if s.windows.len() > MAX_LISTED {
        out.push_str(&format!("\n+{} more", s.windows.len() - MAX_LISTED));
    }
    out
}

/// hyprctl's `{id, name}` ref for a workspace.
#[cfg(any(target_os = "linux", test))]
#[derive(Debug, Default, serde::Deserialize)]
#[serde(default)]
struct RawWorkspaceRef {
    id: i64,
    name: String,
}

#[cfg(any(target_os = "linux", test))]
#[derive(Debug, Default, serde::Deserialize)]
#[serde(default)]
struct RawMonitor {
    id: i64,
    name: String,
    description: String,
    width: f64,
    height: f64,
    x: f64,
    y: f64,
    scale: f64,
    transform: i32,
    #[serde(rename = "activeWorkspace")]
    active_workspace: RawWorkspaceRef,
    #[serde(rename = "specialWorkspace")]
    special_workspace: RawWorkspaceRef,
}

#[cfg(any(target_os = "linux", test))]
#[derive(Debug, Default, serde::Deserialize)]
#[serde(default)]
struct RawWorkspace {
    id: i64,
    name: String,
    monitor: String,
    windows: i64,
    #[serde(rename = "hasfullscreen")]
    has_fullscreen: bool,
}

/// A missing `monitor` or `focusHistoryID`: no monitor, and not focused.
#[cfg(any(target_os = "linux", test))]
fn minus_one() -> i64 {
    -1
}

#[cfg(any(target_os = "linux", test))]
#[derive(Debug, Default, serde::Deserialize)]
#[serde(default)]
struct RawClient {
    class: String,
    title: String,
    floating: bool,
    #[serde(default = "minus_one")]
    monitor: i64,
    pinned: bool,
    fullscreen: i64,
    at: Vec<i64>,
    size: Vec<i64>,
    workspace: RawWorkspaceRef,
    #[serde(rename = "focusHistoryID", default = "minus_one")]
    focus_history_id: i64,
    hidden: bool,
}

/// Parse the three `hyprctl -j` outputs into a [`Snapshot`]. Pure, so the
/// parsing is tested without hyprctl.
#[cfg(any(target_os = "linux", test))]
fn parse(monitors: &str, workspaces: &str, clients: &str) -> Result<Snapshot, &'static str> {
    let monitors: Vec<RawMonitor> =
        serde_json::from_str(monitors).map_err(|_| "could not parse hyprctl monitors JSON")?;
    let workspaces: Vec<RawWorkspace> =
        serde_json::from_str(workspaces).map_err(|_| "could not parse hyprctl workspaces JSON")?;
    let clients: Vec<RawClient> =
        serde_json::from_str(clients).map_err(|_| "could not parse hyprctl clients JSON")?;
    let pair = |v: &[i64]| (v.first().copied().unwrap_or(0), v.get(1).copied().unwrap_or(0));
    Ok(Snapshot {
        monitors: monitors
            .into_iter()
            .map(|m| Monitor {
                id: m.id,
                name: m.name,
                description: m.description,
                width: m.width,
                height: m.height,
                scale: m.scale,
                x: m.x,
                y: m.y,
                transform: m.transform,
                active_workspace: m.active_workspace.name,
                special_workspace: m.special_workspace.name,
            })
            .collect(),
        workspaces: workspaces
            .into_iter()
            .map(|w| Workspace {
                id: w.id,
                name: w.name,
                monitor: w.monitor,
                windows: w.windows,
                has_fullscreen: w.has_fullscreen,
            })
            .collect(),
        windows: clients
            .into_iter()
            .map(|c| {
                let (x, y) = pair(&c.at);
                let (width, height) = pair(&c.size);
                Window {
                    class: c.class,
                    title: c.title,
                    workspace: c.workspace.name,
                    monitor_id: c.monitor,
                    floating: c.floating,
                    pinned: c.pinned,
                    fullscreen: c.fullscreen,
                    x,
                    y,
                    width,
                    height,
                    focus_history_id: c.focus_history_id,
                    hidden: c.hidden,
                }
            })
            .collect(),
    })
}

/// Read the current monitors, workspaces and windows.
#[cfg(target_os = "linux")]
fn snapshot() -> Result<Snapshot, &'static str> {
    let read = |args: &[&str]| {
        crate::control::linux::hyprctl(args).filter(|t| !t.trim().is_empty())
    };
    let (Some(monitors), Some(workspaces), Some(clients)) = (
        read(&["monitors", "-j"]),
        read(&["workspaces", "-j"]),
        read(&["clients", "-j"]),
    ) else {
        return Err("could not read windows from hyprctl");
    };
    parse(&monitors, &workspaces, &clients)
}

/// The window list is only available on Linux with Hyprland for now.
#[cfg(not(target_os = "linux"))]
fn snapshot() -> Result<Snapshot, &'static str> {
    Err("the window list is only available on Linux with Hyprland for now")
}

/// Whether `list_windows` can work here: Linux, in a Hyprland session.
pub fn available() -> bool {
    cfg!(target_os = "linux") && available_with(std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").as_deref())
}

/// The check behind [`available`], taking the signature value directly.
fn available_with(signature: Option<&std::ffi::OsStr>) -> bool {
    signature.is_some_and(|v| !v.is_empty())
}

/// The window list as text for the model; an error is reported, never an
/// empty answer that would look like "no windows".
pub fn report() -> String {
    match snapshot() {
        Ok(s) => describe(&s),
        Err(e) => e.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TWO_MONITORS_HIDDEN: &str = r#"[
        {"id": 0, "name": "DP-6", "description": "Monitor Six", "width": 3840, "height": 2160, "x": 2560, "y": 0, "scale": 1.5,
         "activeWorkspace": {"id": 1, "name": "1"}, "specialWorkspace": {"id": 0, "name": ""}},
        {"id": 1, "name": "DP-2", "description": "Monitor Two", "width": 3840, "height": 2160, "x": 0, "y": 0, "scale": 1.5,
         "activeWorkspace": {"id": 2, "name": "2"}, "specialWorkspace": {"id": 0, "name": ""}}
    ]"#;

    const WORKSPACES_PLAIN: &str = r#"[
        {"id": 1, "name": "1", "monitor": "DP-6", "windows": 0, "hasfullscreen": false},
        {"id": 2, "name": "2", "monitor": "DP-2", "windows": 1, "hasfullscreen": false}
    ]"#;

    const WORKSPACES_MINIMIZED: &str = r#"[
        {"id": 1, "name": "1", "monitor": "DP-6", "windows": 0, "hasfullscreen": false},
        {"id": 2, "name": "2", "monitor": "DP-2", "windows": 1, "hasfullscreen": false},
        {"id": -98, "name": "special:minimized", "monitor": "DP-2", "windows": 1, "hasfullscreen": true}
    ]"#;

    fn minimized_client() -> &'static str {
        r#"[
            {"class": "browser", "title": "Video - Browser", "workspace": {"id": -98, "name": "special:minimized"},
             "monitor": 1, "floating": false, "pinned": false, "fullscreen": 2, "at": [0, 0], "size": [2560, 1440], "focusHistoryID": 0}
        ]"#
    }

    fn describe_of(monitors: &str, workspaces: &str, clients: &str) -> String {
        describe(&parse(monitors, workspaces, clients).expect("fixture parses"))
    }

    #[test]
    fn full_screen_on_hidden_special_workspace_is_flagged() {
        let text = describe_of(TWO_MONITORS_HIDDEN, WORKSPACES_MINIMIZED, minimized_client());
        assert!(text.contains("special:minimized"), "{text}");
        assert!(text.contains("DP-2"), "{text}");
        assert!(text.contains("2560x1440"), "{text}");
        assert!(
            text.contains("full screen on hidden special workspace special:minimized")
                && text.contains("Hyprland may still draw it over DP-2"),
            "{text}"
        );
        assert!(text.contains("Video - Browser"), "{text}");
    }

    #[test]
    fn full_screen_on_shown_special_workspace_is_not_flagged() {
        let shown = TWO_MONITORS_HIDDEN.replace(
            r#""activeWorkspace": {"id": 2, "name": "2"}, "specialWorkspace": {"id": 0, "name": ""}"#,
            r#""activeWorkspace": {"id": 2, "name": "2"}, "specialWorkspace": {"id": -98, "name": "special:minimized"}"#,
        );
        assert_ne!(shown, TWO_MONITORS_HIDDEN);
        let text = describe_of(&shown, WORKSPACES_MINIMIZED, minimized_client());
        assert!(!text.contains("hidden special workspace"), "{text}");
        assert!(!text.contains("Hyprland may still draw it over"), "{text}");
        assert!(text.contains("special:minimized"), "{text}");
    }

    #[test]
    fn normal_tiled_window_has_no_flag_and_full_screen_none() {
        let clients = r#"[
            {"class": "editor", "title": "notes.txt", "workspace": {"id": 2, "name": "2"},
             "monitor": 1, "floating": false, "pinned": false, "fullscreen": 0, "at": [10, 20], "size": [800, 600], "focusHistoryID": 1}
        ]"#;
        let text = describe_of(TWO_MONITORS_HIDDEN, WORKSPACES_PLAIN, clients);
        assert!(text.contains("full-screen: none"), "{text}");
        assert!(!text.contains("hidden"), "{text}");
        assert!(text.contains("at (10, 20) 800x600"), "{text}");
    }

    #[test]
    fn maximized_is_shown_as_maximized_not_full_screen() {
        let clients = r#"[
            {"class": "editor", "title": "notes.txt", "workspace": {"id": 2, "name": "2"},
             "monitor": 1, "floating": false, "pinned": false, "fullscreen": 1, "at": [0, 0], "size": [2560, 1440], "focusHistoryID": 1}
        ]"#;
        let text = describe_of(TWO_MONITORS_HIDDEN, WORKSPACES_PLAIN, clients);
        assert!(text.contains("full-screen: maximized"), "{text}");
        assert!(!text.contains("full-screen: full screen"), "{text}");
    }

    #[test]
    fn missing_fields_parse_with_defaults() {
        let snap = parse(r#"[{"name": "DP-2"}]"#, r#"[{"id": 2, "name": "2"}]"#, r#"[{"class": "editor"}]"#)
            .expect("missing fields default");
        assert_eq!(snap.monitors[0].name, "DP-2");
        assert_eq!(snap.windows[0].class, "editor");
        let text = describe(&snap);
        assert!(text.contains("DP-2"), "{text}");
    }

    #[test]
    fn empty_clients_says_no_windows_and_still_lists_monitors() {
        let text = describe_of(TWO_MONITORS_HIDDEN, WORKSPACES_MINIMIZED, "[]");
        assert!(text.contains("no windows"), "{text}");
        assert!(text.contains("DP-2"), "{text}");
        assert!(text.contains("DP-6"), "{text}");
    }

    #[test]
    fn invalid_json_from_any_call_is_an_error_not_an_empty_report() {
        for (monitors, workspaces, clients) in [
            ("not json", "[]", "[]"),
            ("[]", "not json", "[]"),
            ("[]", "[]", "not json"),
        ] {
            let err = parse(monitors, workspaces, clients).expect_err("invalid JSON must fail");
            assert!(!err.is_empty(), "error text must not be empty");
        }
    }

    #[test]
    fn more_than_sixty_windows_lists_sixty_plus_a_more_line() {
        let mut clients = String::from("[");
        for i in 0..65 {
            if i > 0 {
                clients.push(',');
            }
            clients.push_str(&format!(
                r#"{{"class": "app", "title": "Window {i}", "workspace": {{"id": 2, "name": "2"}}, "monitor": 1, "fullscreen": 0, "focusHistoryID": {i}}}"#
            ));
        }
        clients.push(']');
        let text = describe_of(TWO_MONITORS_HIDDEN, WORKSPACES_PLAIN, &clients);
        let windows = text.split("Windows:").nth(1).expect("windows section");
        let listed = windows.lines().filter(|l| l.starts_with("- ")).count();
        assert_eq!(listed, 60, "{text}");
        assert!(text.contains("+5 more"), "{text}");
    }

    #[test]
    fn unknown_monitor_id_is_listed_as_unknown_without_panicking() {
        let clients = r#"[
            {"class": "editor", "title": "notes.txt", "workspace": {"id": 2, "name": "2"},
             "monitor": 99, "fullscreen": 0, "focusHistoryID": 1}
        ]"#;
        let text = describe_of(TWO_MONITORS_HIDDEN, WORKSPACES_PLAIN, clients);
        assert!(text.contains("editor"), "{text}");
        assert!(text.contains("unknown"), "{text}");
    }

    #[test]
    fn long_titles_are_shortened_to_eighty_characters() {
        let clients = format!(
            r#"[{{"class": "editor", "title": "{}", "workspace": {{"id": 2, "name": "2"}}, "monitor": 1, "fullscreen": 0}}]"#,
            "a".repeat(120)
        );
        let text = describe_of(TWO_MONITORS_HIDDEN, WORKSPACES_PLAIN, &clients);
        assert!(text.contains('…'), "{text}");
        assert!(!text.contains(&"a".repeat(81)), "{text}");
    }

    #[test]
    fn fullscreen_3_is_the_full_screen_bit() {
        // 3 = maximized + full screen: the bit, not the exact value, counts.
        let clients = r#"[
            {"class": "browser", "title": "Video - Browser", "workspace": {"id": -98, "name": "special:minimized"},
             "monitor": 1, "fullscreen": 3, "focusHistoryID": 1},
            {"class": "editor", "title": "notes.txt", "workspace": {"id": 2, "name": "2"},
             "monitor": 1, "fullscreen": 3, "focusHistoryID": 2}
        ]"#;
        let text = describe_of(TWO_MONITORS_HIDDEN, WORKSPACES_MINIMIZED, clients);
        assert!(text.contains("full-screen: full screen"), "{text}");
        assert!(
            text.contains("full screen on hidden special workspace special:minimized")
                && text.contains("Hyprland may still draw it over DP-2"),
            "{text}"
        );
    }

    #[test]
    fn missing_focus_history_id_is_not_focused() {
        let clients = r#"[{"class": "editor", "title": "notes.txt", "workspace": {"id": 2, "name": "2"}, "monitor": 1, "fullscreen": 0}]"#;
        let snap = parse(TWO_MONITORS_HIDDEN, WORKSPACES_PLAIN, clients).expect("fixture parses");
        assert_eq!(snap.windows[0].focus_history_id, -1);
        assert!(!describe(&snap).contains("focused"), "{}", describe(&snap));
    }

    #[test]
    fn missing_monitor_is_unknown_not_monitor_zero() {
        let clients = r#"[{"class": "editor", "title": "notes.txt", "workspace": {"id": 2, "name": "2"}, "fullscreen": 0, "focusHistoryID": 1}]"#;
        let snap = parse(TWO_MONITORS_HIDDEN, WORKSPACES_PLAIN, clients).expect("fixture parses");
        assert_eq!(snap.windows[0].monitor_id, -1);
        let text = describe(&snap);
        assert!(text.contains("unknown"), "{text}");
        assert!(!text.contains("monitor DP-6"), "{text}");
    }

    #[test]
    fn hidden_client_is_marked_hidden() {
        let clients = r#"[{"class": "editor", "title": "notes.txt", "workspace": {"id": 2, "name": "2"}, "monitor": 1, "fullscreen": 0, "hidden": true, "focusHistoryID": 1}]"#;
        let text = describe_of(TWO_MONITORS_HIDDEN, WORKSPACES_PLAIN, clients);
        assert!(text.contains("hidden"), "{text}");
        let clients = r#"[{"class": "editor", "title": "notes.txt", "workspace": {"id": 2, "name": "2"}, "monitor": 1, "fullscreen": 0, "focusHistoryID": 1}]"#;
        assert!(!describe_of(TWO_MONITORS_HIDDEN, WORKSPACES_PLAIN, clients).contains("hidden"));
    }

    #[test]
    fn warnings_section_scans_past_the_sixty_window_cap() {
        let mut clients = String::from("[");
        for i in 0..64 {
            if i > 0 {
                clients.push(',');
            }
            clients.push_str(&format!(
                r#"{{"class": "app", "title": "Window {i}", "workspace": {{"id": 2, "name": "2"}}, "monitor": 1, "fullscreen": 0, "focusHistoryID": {i}}}"#
            ));
        }
        clients.push_str(r#",{"class": "stuck-browser", "title": "Video - Browser", "workspace": {"id": -98, "name": "special:minimized"}, "monitor": 1, "fullscreen": 2, "focusHistoryID": 99}]"#);
        let text = describe_of(TWO_MONITORS_HIDDEN, WORKSPACES_MINIMIZED, &clients);
        let (head, rest) = text.split_once("Warnings:").expect("warnings section");
        assert!(head.contains("Monitors:") && !head.contains("Workspaces:"), "{text}");
        let (warnings, _) = rest.split_once("Workspaces:").expect("workspaces after warnings");
        assert!(warnings.contains("stuck-browser"), "{text}");
        assert!(warnings.contains("special:minimized") && warnings.contains("DP-2"), "{text}");
        let windows = text.split("Windows:").nth(1).expect("windows section");
        assert_eq!(windows.lines().filter(|l| l.starts_with("- ")).count(), 60, "{text}");
        assert!(!windows.contains("stuck-browser"), "{text}");
    }

    #[test]
    fn warnings_section_is_omitted_when_nothing_to_warn_about() {
        let text = describe_of(TWO_MONITORS_HIDDEN, WORKSPACES_PLAIN, r#"[{"class": "editor", "workspace": {"id": 2, "name": "2"}, "monitor": 1, "fullscreen": 0}]"#);
        assert!(!text.contains("Warnings:"), "{text}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn monitor_size_snaps_scale_and_swaps_on_rotation() {
        let monitors = r#"[
            {"id": 0, "name": "DP-6", "width": 3840, "height": 2160, "scale": 1.33, "transform": 0,
             "activeWorkspace": {"id": 1, "name": "1"}, "specialWorkspace": {"id": 0, "name": ""}},
            {"id": 1, "name": "DP-2", "width": 3840, "height": 2160, "scale": 1.33, "transform": 1,
             "activeWorkspace": {"id": 2, "name": "2"}, "specialWorkspace": {"id": 0, "name": ""}}
        ]"#;
        let snap = parse(monitors, WORKSPACES_PLAIN, "[]").expect("fixture parses");
        assert_eq!(snap.monitors[0].transform, 0);
        let text = describe(&snap);
        assert!(text.contains("2880x1620"), "{text}");
        assert!(text.contains("1620x2880"), "{text}");
        // Missing transform defaults to 0.
        let snap = parse(r#"[{"name": "DP-2", "width": 3840, "height": 2160, "scale": 1.33}]"#, "[]", "[]").expect("fixture parses");
        assert_eq!(snap.monitors[0].transform, 0);
    }

    #[test]
    fn hasfullscreen_label_covers_maximized_too() {
        let text = describe_of(TWO_MONITORS_HIDDEN, WORKSPACES_MINIMIZED, "[]");
        assert!(text.contains("full-screen or maximized window: yes"), "{text}");
        assert!(text.contains("full-screen or maximized window: no"), "{text}");
    }

    #[test]
    fn available_needs_a_non_empty_hyprland_signature() {
        use std::ffi::OsStr;
        assert!(!available_with(None));
        assert!(!available_with(Some(OsStr::new(""))));
        assert!(available_with(Some(OsStr::new("sig"))));
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore]
    fn the_real_window_list_can_be_read() {
        let text = report();
        assert!(text.starts_with("Monitors:"), "{text}");
        assert!(
            !text.contains("could not read windows from hyprctl")
                && !text.contains("only available on Linux"),
            "{text}"
        );
        println!("{text}");
    }
}
