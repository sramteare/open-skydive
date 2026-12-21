//! Linux accessibility backend over AT-SPI2: the same lookups as the macOS
//! backend, read from the accessibility bus. On Wayland, `Component.GetExtents`
//! with the SCREEN coordinate type reports nothing but zeroes, so positions
//! come from `hyprctl` (the focused window's global position) plus the
//! element's WINDOW-relative extents, minus the target monitor's origin.

use std::collections::HashSet;
use std::sync::{
    Mutex, OnceLock,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

/// The accessibility bus connection, created on first use. A failed attempt
/// is not cached, so the next call retries (but not for 2 s: see
/// `A11Y_FAILED`).
static A11Y: OnceLock<zbus::Connection> = OnceLock::new();
/// When the last connection attempt failed, to fail fast for 2 s after.
static A11Y_FAILED: Mutex<Option<Instant>> = Mutex::new(None);
/// Whether the connection has been announced in the log already.
static ANNOUNCED: AtomicBool = AtomicBool::new(false);

/// The accessibility bus connection, created lazily: asks the session bus
/// where the AT-SPI bus lives (`org.a11y.Bus.GetAddress`) and connects to
/// that address; once, sets `IsEnabled` on `org.a11y.Status` so Chromium,
/// Firefox and Qt build their trees. `None` until the connection succeeds; a
/// failed attempt is retried on the next call.
fn a11y() -> Option<&'static zbus::Connection> {
    if let Some(c) = A11Y.get() {
        return Some(c);
    }
    if let Ok(guard) = A11Y_FAILED.lock()
        && guard.as_ref().is_some_and(|at| at.elapsed() < Duration::from_secs(2))
    {
        return None;
    }
    let c = connect_a11y()?;
    let _ = A11Y.set(c);
    A11Y.get()
}

/// Ask the session bus for the accessibility bus address and connect to it,
/// with a 250 ms method timeout so an unresponsive app cannot hang the agent;
/// also, once, switch accessibility on.
fn connect_a11y() -> Option<zbus::Connection> {
    let connection = zbus::block_on(async {
        let session = zbus::connection::Builder::session()
            .method_timeout(Duration::from_millis(250))
            .build()
            .await?;
        let reply = session
            .call_method(
                Some("org.a11y.Bus"),
                "/org/a11y/bus",
                Some("org.a11y.Bus"),
                "GetAddress",
                &(),
            )
            .await?;
        let address: String = reply.body().deserialize()?;
        let a11y = zbus::connection::Builder::address(address.as_str())
            .method_timeout(Duration::from_millis(250))
            .build()
            .await?;
        // Once: tell the a11y bus that accessibility is on, so Chromium,
        // Firefox and Qt build their trees. Best-effort: some buses refuse.
        let status =
            zbus::Proxy::new(&session, "org.a11y.Bus", "/org/a11y/bus", "org.a11y.Status").await?;
        if let Err(e) = status.set_property("IsEnabled", true).await {
            log::warn!("could not set org.a11y.Status.IsEnabled: {e}");
        }
        Ok::<_, zbus::Error>(a11y)
    });
    match connection {
        Ok(c) => {
            if !ANNOUNCED.swap(true, Ordering::Relaxed) {
                log::info!("connected to the AT-SPI accessibility bus");
            }
            Some(c)
        }
        Err(e) => {
            log::debug!("accessibility bus not available: {e}");
            if let Ok(mut failed) = A11Y_FAILED.lock() {
                *failed = Some(Instant::now());
            }
            None
        }
    }
}

/// Whether the accessibility backend can see and act: the AT-SPI bus is
/// connected and the session runs Hyprland, whose `hyprctl` reports window
/// positions (other compositors are a follow-up).
pub fn trusted() -> bool {
    let hyprland = std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some_and(|s| !s.is_empty());
    hyprland && a11y().is_some()
}

/// One accessible in the tree: the bus name of the app that owns it and its
/// object path — the D-Bus type `(so)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Obj {
    bus: String,
    path: zbus::OwnedObjectPath,
}

/// Bit numbers in AT-SPI's 64-bit state set (`GetState`'s two u32 words).
const EDITABLE: u32 = 7;
const FOCUSED: u32 = 12;
const MULTI_LINE: u32 = 17;
const SHOWING: u32 = 25;

/// Decode `GetState`'s array — two u32 words, bit n of the 64 in word
/// `n / 32`, bit `n % 32` of that word — into one u64.
fn state_bits(words: &[u32]) -> u64 {
    let mut out = 0u64;
    for (i, word) in words.iter().take(2).enumerate() {
        out |= (*word as u64) << (32 * i);
    }
    out
}

/// One method call on the a11y connection, against the accessible `obj`;
/// `None` on any failure. The connection's 250 ms method timeout bounds it.
fn call<B, R>(obj: &Obj, iface: &str, method: &str, args: &B) -> Option<R>
where
    B: serde::ser::Serialize + zbus::DynamicType,
    R: zbus::Type + serde::de::DeserializeOwned,
{
    let conn = a11y()?;
    zbus::block_on(async {
        let reply = conn
            .call_method(Some(obj.bus.as_str()), obj.path.as_str(), Some(iface), method, args)
            .await
            .ok()?;
        reply.body().deserialize().ok()
    })
}

/// Read a D-Bus property of the accessible; `None` when it is missing or of
/// another type.
fn prop<R>(obj: &Obj, iface: &str, name: &str) -> Option<R>
where
    R: TryFrom<zbus::OwnedVariant, Error = zbus::Error>,
{
    let value = call(
        obj,
        "org.freedesktop.DBus.Properties",
        "Get",
        &(iface.to_string(), name.to_string()),
    )?;
    R::try_from(value).ok()
}

/// The root of the whole accessibility tree, on the Registry.
fn root() -> Option<Obj> {
    Some(Obj {
        bus: "org.a11y.atspi.Registry".into(),
        path: zbus::OwnedObjectPath::try_from("/org/a11y/atspi/accessible/root").ok()?,
    })
}

/// The children of an accessible, in tree order.
fn children(obj: &Obj) -> Vec<Obj> {
    match call::<(), Vec<(String, zbus::OwnedObjectPath)>>(
        obj,
        "org.a11y.atspi.Accessible",
        "GetChildren",
        &(),
    ) {
        Some(kids) => kids
            .into_iter()
            .map(|(bus, path)| Obj { bus, path })
            .collect(),
        None => Vec::new(),
    }
}

/// The role name of an accessible ("push button", "text", ...).
fn role_name(obj: &Obj) -> Option<String> {
    call(obj, "org.a11y.atspi.Accessible", "GetRoleName", &())
}

/// The visible name of an accessible.
fn name(obj: &Obj) -> Option<String> {
    prop(obj, "org.a11y.atspi.Accessible", "Name")
}

/// The 64-bit state set of an accessible; 0 when it cannot be read.
fn states(obj: &Obj) -> u64 {
    call::<(), Vec<u32>>(obj, "org.a11y.atspi.Accessible", "GetState", &())
        .map(|words| state_bits(&words))
        .unwrap_or(0)
}

/// The parent of an accessible; `None` for the root, a null path, or when
/// unreadable.
fn parent(obj: &Obj) -> Option<Obj> {
    let (bus, path) =
        prop::<(String, zbus::ObjectPath<'static>)>(obj, "org.a11y.atspi.Accessible", "Parent")?;
    if path.as_str() == "/org/a11y/atspi/null" {
        return None;
    }
    Some(Obj {
        bus,
        path: zbus::OwnedObjectPath::from(path),
    })
}

/// The extents of an accessible in WINDOW coordinates (coord type 1; on
/// Wayland the SCREEN type reports zeroes), `None` when unreadable.
fn extents_window(obj: &Obj) -> Option<(i32, i32, i32, i32)> {
    call(obj, "org.a11y.atspi.Component", "GetExtents", &1u32)
}

/// The child of `obj` at the window point (x, y), one level down; `None`
/// when there is none — a null path, `obj` itself, or a failed read.
fn child_at_point(obj: &Obj, x: f64, y: f64) -> Option<Obj> {
    let (bus, path): (String, zbus::OwnedObjectPath) = call(
        obj,
        "org.a11y.atspi.Component",
        "GetAccessibleAtPoint",
        &(x as i32, y as i32, 1u32),
    )?;
    if path.as_str() == "/org/a11y/atspi/null"
        || (path.as_str() == obj.path.as_str() && bus == obj.bus)
    {
        return None;
    }
    Some(Obj { bus, path })
}

/// The action names of an accessible, in index order, from one GetActions
/// call (a(sss): name, description, keybinding), so an index into the
/// result is the original DoAction index.
fn action_names(obj: &Obj) -> Vec<String> {
    match call::<(), Vec<(String, String, String)>>(
        obj,
        "org.a11y.atspi.Action",
        "GetActions",
        &(),
    ) {
        Some(actions) => actions.into_iter().map(|(name, _, _)| name).collect(),
        None => Vec::new(),
    }
}

/// Do the accessible's action `i`; `None` when it cannot be done.
fn do_action(obj: &Obj, i: i32) -> Option<bool> {
    call(obj, "org.a11y.atspi.Action", "DoAction", &i)
}

/// The last 4000 characters of an accessible, via the Text interface;
/// `None` when it is not a text object or the read fails.
fn text(obj: &Obj) -> Option<String> {
    let count = prop::<i32>(obj, "org.a11y.atspi.Text", "CharacterCount")?;
    if count < 0 {
        return None;
    }
    let (start, end) = text_range(count);
    call(obj, "org.a11y.atspi.Text", "GetText", &(start, end))
}

/// The (start, end) range of the last 4000 characters of a text of `count`
/// characters.
fn text_range(count: i32) -> (i32, i32) {
    ((count - 4000).max(0), count)
}

/// The pid of the app behind an accessible's bus name, as the a11y bus sees
/// it; `None` when it cannot be read.
fn app_pid(app: &Obj) -> Option<i64> {
    let conn = a11y()?;
    zbus::block_on(async {
        let reply = conn
            .call_method(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                Some("org.freedesktop.DBus"),
                "GetConnectionUnixProcessID",
                &app.bus,
            )
            .await
            .ok()?;
        reply.body().deserialize::<u32>().ok().map(i64::from)
    })
}

/// The index of the first action a click would do: its name, lowercase, is
/// one of click, press, activate, toggle, jump (toolkits name them
/// differently).
fn press_index(names: &[String]) -> Option<usize> {
    names.iter().position(|a| {
        matches!(
            a.to_lowercase().as_str(),
            "click" | "press" | "activate" | "toggle" | "jump"
        )
    })
}

/// The label for `role`/`name`: the node's own name, else — only for
/// actionable roles — the first non-empty child name. Trimmed and ellipsized.
fn pick_label(role: &str, name: &str, child_names: &[String]) -> String {
    let own = name.trim();
    if !own.is_empty() {
        return crate::tools::ellipsize(own, 80);
    }
    if super::actionable(role) {
        for child in child_names {
            let child = child.trim();
            if !child.is_empty() {
                return crate::tools::ellipsize(child, 80);
            }
        }
    }
    String::new()
}

/// The focused window (from `hyprctl`), the target monitor's global origin,
/// and the focused window's frame in the accessibility tree: among the
/// apps, the one whose pid matches the window's (Electron apps may expose
/// several apps for one pid tree; the exact pid is enough for now), and
/// among its children, the frame whose window extents and name fit.
fn focused_window() -> Option<(HyprWindow, (f64, f64), Obj)> {
    let win = parse_active_window(&crate::control::linux::hyprctl(&["activewindow", "-j"])?)?;
    let monitor = crate::control::linux::target_output()?;
    let json = crate::control::linux::hyprctl(&["monitors", "-j"])?;
    let (_, target, _) = crate::control::linux::parse_hyprctl_monitors(&json, Some(&monitor)).ok()?;
    if !centre_on_monitor(&win, &target) {
        return None;
    }
    let origin = (target.x, target.y);
    let apps = children(&root()?);
    let app = apps.iter().find(|app| app_pid(app) == Some(win.pid))?;
    let frames = children(app);
    let mut candidates = Vec::new();
    for (index, frame) in frames.iter().enumerate() {
        if let Some(ext) = extents_window(frame) {
            candidates.push((index, (ext.2, ext.3), name(frame).unwrap_or_default()));
        }
    }
    let index = pick_frame(&candidates, &win)?;
    Some((win, origin, frames[index].clone()))
}

/// Whether the centre of `win` lies inside the target monitor `rect`
/// (global `x`/`y`/`w`/`h`), edges included. A focused window centred on
/// another monitor must not be converted with the target origin.
fn centre_on_monitor(win: &HyprWindow, rect: &crate::control::linux::Rect) -> bool {
    let centre = (win.at.0 + win.size.0 / 2.0, win.at.1 + win.size.1 / 2.0);
    centre.0 >= rect.x && centre.0 <= rect.x + rect.w && centre.1 >= rect.y && centre.1 <= rect.y + rect.h
}

/// Whether the monitor-relative point `p` lies inside window `win`
/// (global `at`/`size`) on the monitor with global `origin`.
fn in_window(p: (f64, f64), win: &HyprWindow, origin: (f64, f64)) -> bool {
    let global = (p.0 + origin.0, p.1 + origin.1);
    global.0 >= win.at.0
        && global.0 <= win.at.0 + win.size.0
        && global.1 >= win.at.1
        && global.1 <= win.at.1 + win.size.1
}

/// The index of the smallest non-empty rect containing `p`, or `None`
/// when none does. A 0x0 child at the point is skipped.
#[allow(clippy::type_complexity)]
fn smallest_containing(children: &[(usize, (i32, i32, i32, i32))], p: (f64, f64)) -> Option<usize> {
    children
        .iter()
        .filter(|(_, (x, y, w, h))| {
            *w > 0 && *h > 0 && p.0 >= *x as f64 && p.0 <= (*x + *w) as f64 && p.1 >= *y as f64 && p.1 <= (*y + *h) as f64
        })
        .min_by_key(|(_, (_, _, w, h))| (*w as i64) * (*h as i64))
        .map(|(index, _)| *index)
}

/// Whether the children-only second descent should replace the first
/// descent's end: only when the first end is a childless AXGroup and the
/// second end has a frame smaller than the first's (or the first has none).
fn use_second_descent(
    first_has_children: bool,
    first_role: &str,
    first_area: Option<f64>,
    second_area: Option<f64>,
) -> bool {
    !first_has_children
        && first_role == "AXGroup"
        && match (first_area, second_area) {
            (Some(first), Some(second)) => second < first,
            (None, Some(_)) => true,
            _ => false,
        }
}

/// The deepest FOCUSED node in the first FOCUSED node's subtree: the
/// first FOCUSED node in depth-first order anchors the search (the rest
/// of the stack is dropped), and the deepest FOCUSED node inside that
/// subtree wins. Stops when `keep_going` is false or `max_nodes` have
/// been visited. The one implementation behind `Linux::focused` and its
/// index-tree test.
fn deepest_focused<N: Clone>(
    root: N,
    mut is_focused: impl FnMut(&N) -> bool,
    mut children: impl FnMut(&N) -> Vec<N>,
    mut keep_going: impl FnMut() -> bool,
    max_nodes: usize,
) -> Option<N> {
    let mut visited = 0;
    let mut stack = vec![root];
    let mut anchor = None;
    while let Some(n) = stack.pop() {
        if visited >= max_nodes || !keep_going() {
            break;
        }
        visited += 1;
        if is_focused(&n) {
            anchor = Some(n);
            break;
        }
        if !keep_going() {
            break;
        }
        stack.extend(children(&n).into_iter().rev());
    }
    let anchor = anchor?;
    let mut best = anchor.clone();
    let mut best_depth = 0;
    let mut stack: Vec<(N, usize)> = children(&anchor).into_iter().rev().map(|c| (c, 1)).collect();
    while let Some((n, depth)) = stack.pop() {
        if visited >= max_nodes || !keep_going() {
            break;
        }
        visited += 1;
        if is_focused(&n) && depth > best_depth {
            best = n.clone();
            best_depth = depth;
        }
        if !keep_going() {
            break;
        }
        stack.extend(children(&n).into_iter().rev().map(|c| (c, depth + 1)));
    }
    Some(best)
}

/// The Linux (AT-SPI2) adapter: the focused window, its monitor origin,
/// and its accessibility frame, built once per lookup with a 1500 ms
/// budget so one slow app cannot make one lookup take many seconds.
pub struct Linux {
    win: HyprWindow,
    origin: (f64, f64),
    frame: Obj,
    deadline: Instant,
}

impl Linux {
    pub fn new() -> Option<Linux> {
        let deadline = Instant::now() + Duration::from_millis(1500);
        let (win, origin, frame) = focused_window()?;
        if Instant::now() > deadline {
            return None;
        }
        Some(Linux { win, origin, frame, deadline })
    }

    fn expired(&self) -> bool {
        Instant::now() > self.deadline
    }

    /// The smallest non-empty child of `cur` whose window extents contain
    /// `local`, by scanning the children. `None` (outer) when the deadline
    /// expired; `Some(None)` when no child contains the point.
    fn child_by_scan(&self, cur: &Obj, local: (f64, f64)) -> Option<Option<Obj>> {
        if self.expired() {
            return None;
        }
        let kids = <Self as super::tree::Tree>::children(self, cur);
        let mut candidates = Vec::new();
        for (index, kid) in kids.iter().enumerate() {
            if self.expired() {
                return None;
            }
            if let Some(ext) = extents_window(kid)
                && ext.2 > 0
                && ext.3 > 0
                && local.0 >= ext.0 as f64
                && local.0 <= (ext.0 + ext.2) as f64
                && local.1 >= ext.1 as f64
                && local.1 <= (ext.1 + ext.3) as f64
                && states(kid) & (1u64 << SHOWING) != 0
            {
                candidates.push((index, ext));
            }
        }
        Some(smallest_containing(&candidates, local).and_then(|i| kids.get(i).cloned()))
    }

    /// Descent from the frame using only the children scan, with the same
    /// visited, depth and deadline rules as `hit`'s first descent.
    /// `None` when the deadline expired.
    fn descent_by_scan(&self, local: (f64, f64)) -> Option<Obj> {
        let mut cur = self.frame.clone();
        let mut visited: HashSet<(String, String)> =
            HashSet::from([(cur.bus.clone(), cur.path.as_str().to_string())]);
        for _ in 0..40 {
            if self.expired() {
                return None;
            }
            match self.child_by_scan(&cur, local)? {
                Some(next) if visited.insert((next.bus.clone(), next.path.as_str().to_string())) => {
                    cur = next;
                }
                _ => break,
            }
        }
        Some(cur)
    }
}

impl super::tree::Tree for Linux {
    type Node = Obj;

    fn hit(&self, x: f64, y: f64) -> Option<Obj> {
        if self.expired() || !in_window((x, y), &self.win, self.origin) {
            return None;
        }
        let local = (x + self.origin.0 - self.win.at.0, y + self.origin.1 - self.win.at.1);
        let mut cur = self.frame.clone();
        let mut visited: HashSet<(String, String)> =
            HashSet::from([(cur.bus.clone(), cur.path.as_str().to_string())]);
        for _ in 0..40 {
            if self.expired() {
                return None;
            }
            match child_at_point(&cur, local.0, local.1) {
                Some(next) => {
                    if !visited.insert((next.bus.clone(), next.path.as_str().to_string())) {
                        break;
                    }
                    cur = next;
                }
                None => match self.child_by_scan(&cur, local)? {
                    Some(next) if visited.insert((next.bus.clone(), next.path.as_str().to_string())) => {
                        cur = next;
                    }
                    _ => break,
                },
            }
        }
        let has_children = !self.children(&cur).is_empty();
        let role = self.role(&cur);
        if !has_children && role == "AXGroup" {
            let Some(second) = self.descent_by_scan(local) else {
                return Some(cur);
            };
            let area = |n: &Obj| self.frame(n).map(|f| f.2 * f.3);
            if use_second_descent(has_children, &role, area(&cur), area(&second)) {
                return Some(second);
            }
        }
        Some(cur)
    }

    fn parent(&self, n: &Obj) -> Option<Obj> {
        if self.expired() {
            return None;
        }
        parent(n)
    }

    fn children(&self, n: &Obj) -> Vec<Obj> {
        if self.expired() {
            return Vec::new();
        }
        children(n).into_iter().take(500).collect()
    }

    fn role(&self, n: &Obj) -> String {
        if self.expired() {
            return String::new();
        }
        let role_name = role_name(n).unwrap_or_default();
        let states = states(n);
        ax_role(&role_name, states & (1u64 << EDITABLE) != 0, states & (1u64 << MULTI_LINE) != 0).to_string()
    }

    fn frame(&self, n: &Obj) -> Option<(f64, f64, f64, f64)> {
        if self.expired() {
            return None;
        }
        extents_window(n)
            .filter(|ext| !(ext.2 == 0 && ext.3 == 0))
            .map(|ext| to_monitor_frame(self.win.at, self.origin, ext))
    }

    fn label(&self, n: &Obj, role: &str) -> String {
        if self.expired() {
            return String::new();
        }
        let own = name(n).unwrap_or_default();
        let child_names = if own.trim().is_empty() && super::actionable(role) {
            self.children(n)
                .iter()
                .take(4)
                .map(|c| name(c).unwrap_or_default())
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        pick_label(role, &own, &child_names)
    }

    fn press(&self, n: &Obj) -> Result<(), &'static str> {
        if self.expired() {
            return Err("the press was refused");
        }
        let Some(index) = press_index(&action_names(n)) else {
            return Err("it has no press action");
        };
        if self.expired() {
            return Err("the press was refused");
        }
        match do_action(n, index as i32) {
            Some(true) => Ok(()),
            _ => Err("the press was refused"),
        }
    }

    fn window_at(&self, p: (f64, f64)) -> Option<Obj> {
        if self.expired() || !in_window(p, &self.win, self.origin) {
            return None;
        }
        Some(self.frame.clone())
    }

    fn front_window(&self) -> Option<Obj> {
        if self.expired() {
            return None;
        }
        Some(self.frame.clone())
    }

    fn focused(&self) -> Option<Obj> {
        if self.expired() {
            return None;
        }
        // The scan itself gets 300 ms (as before), within the overall
        // lookup deadline: leaving the rest of the budget for the
        // role/label/value reads on the node found.
        let scan_deadline = Instant::now() + Duration::from_millis(300);
        deepest_focused(
            self.frame.clone(),
            |n| states(n) & (1u64 << FOCUSED) != 0,
            |n| self.children(n),
            || !self.expired() && Instant::now() <= scan_deadline,
            2000,
        )
    }

    fn value(&self, n: &Obj) -> Option<String> {
        if self.expired() {
            return None;
        }
        let role_name = role_name(n)?;
        if role_name == "password text" {
            return None;
        }
        let states = states(n);
        let role = ax_role(&role_name, states & (1u64 << EDITABLE) != 0, states & (1u64 << MULTI_LINE) != 0);
        if matches!(role, "AXTextField" | "AXTextArea" | "AXSearchField" | "AXComboBox") {
            text(n)
        } else {
            None
        }
    }

    fn secure(&self, n: &Obj) -> bool {
        !self.expired() && role_name(n).as_deref() == Some("password text")
    }
}

/// "class | title" of the focused window, from `hyprctl activewindow`.
pub fn screen_key(_: Option<(f64, f64)>) -> Option<String> {
    let json = crate::control::linux::hyprctl(&["activewindow", "-j"])?;
    let win = parse_active_window(&json)?;
    Some(format!("{} | {}", win.class, win.title))
}


/// The macOS role name `ax.rs` uses for an AT-SPI role: `GetRoleName`
/// returns lowercase names with spaces; `editable` and `multi_line` come from
/// the element's text attributes and tell a field from a label.
fn ax_role(role_name: &str, editable: bool, multi_line: bool) -> &'static str {
    match role_name {
        "push button" | "button" => "AXButton",
        "toggle button" => "AXToggle",
        "check box" | "check menu item" => "AXCheckBox",
        "radio button" | "radio menu item" => "AXRadioButton",
        "switch" => "AXSwitch",
        "link" => "AXLink",
        "menu item" => "AXMenuItem",
        "menu" => "AXMenuButton",
        "combo box" => "AXComboBox",
        "entry" | "password text" | "spin button" => "AXTextField",
        "text" => {
            if editable && multi_line {
                "AXTextArea"
            } else if editable {
                "AXTextField"
            } else {
                "AXStaticText"
            }
        }
        "label" | "static" | "heading" | "paragraph" => "AXStaticText",
        "page tab" => "AXTab",
        "table cell" | "tree item" => "AXCell",
        "list item" | "table row" => "AXRow",
        "slider" => "AXSlider",
        "image" | "icon" => "AXImage",
        "frame" | "window" | "dialog" => "AXWindow",
        "document web" | "document frame" => "AXWebArea",
        "search bar" => "AXSearchField",
        _ => "AXGroup",
    }
}

/// Monitor-relative frame of an element: the window's global position (from
/// `hyprctl`) plus the element's WINDOW-relative extents, minus the target
/// monitor's global origin.
fn to_monitor_frame(
    window_at: (f64, f64),
    monitor_origin: (f64, f64),
    ext: (i32, i32, i32, i32),
) -> (f64, f64, f64, f64) {
    (
        window_at.0 + ext.0 as f64 - monitor_origin.0,
        window_at.1 + ext.1 as f64 - monitor_origin.1,
        ext.2 as f64,
        ext.3 as f64,
    )
}

/// The focused window, from `hyprctl activewindow -j`.
#[derive(serde::Deserialize)]
struct HyprWindow {
    pid: i64,
    at: (f64, f64),
    size: (f64, f64),
    title: String,
    #[serde(default)]
    class: String,
}

/// The focused window from `hyprctl activewindow -j`. Hyprland prints `{}`
/// when nothing is focused, and any missing field fails the parse, so both
/// are `None`.
fn parse_active_window(json: &str) -> Option<HyprWindow> {
    serde_json::from_str(json).ok()
}

/// The index of the frame whose window-extents size matches the focused
/// window's within 2 points, preferring an exact title match; `None` when
/// none fits.
fn pick_frame(candidates: &[(usize, (i32, i32), String)], win: &HyprWindow) -> Option<usize> {
    let fits = |size: (i32, i32)| {
        (size.0 as f64 - win.size.0).abs() <= 2.0 && (size.1 as f64 - win.size.1).abs() <= 2.0
    };
    let mut first = None;
    for (index, size, title) in candidates {
        if !fits(*size) {
            continue;
        }
        if title == &win.title {
            return Some(*index);
        }
        first.get_or_insert(*index);
    }
    first
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles_map_to_the_mac_names() {
        assert_eq!(ax_role("push button", false, false), "AXButton");
        assert_eq!(ax_role("button", false, false), "AXButton");
        assert_eq!(ax_role("toggle button", false, false), "AXToggle");
        assert_eq!(ax_role("check box", false, false), "AXCheckBox");
        assert_eq!(ax_role("check menu item", false, false), "AXCheckBox");
        assert_eq!(ax_role("radio button", false, false), "AXRadioButton");
        assert_eq!(ax_role("radio menu item", false, false), "AXRadioButton");
        assert_eq!(ax_role("switch", false, false), "AXSwitch");
        assert_eq!(ax_role("link", false, false), "AXLink");
        assert_eq!(ax_role("menu item", false, false), "AXMenuItem");
        assert_eq!(ax_role("menu", false, false), "AXMenuButton");
        assert_eq!(ax_role("combo box", false, false), "AXComboBox");
        assert_eq!(ax_role("entry", true, false), "AXTextField");
        assert_eq!(ax_role("password text", true, false), "AXTextField");
        assert_eq!(ax_role("spin button", true, false), "AXTextField");
        assert_eq!(ax_role("text", true, true), "AXTextArea");
        assert_eq!(ax_role("text", true, false), "AXTextField");
        assert_eq!(ax_role("text", false, true), "AXStaticText");
        assert_eq!(ax_role("label", false, false), "AXStaticText");
        assert_eq!(ax_role("static", false, false), "AXStaticText");
        assert_eq!(ax_role("heading", false, false), "AXStaticText");
        assert_eq!(ax_role("paragraph", false, false), "AXStaticText");
        assert_eq!(ax_role("page tab", false, false), "AXTab");
        assert_eq!(ax_role("table cell", false, false), "AXCell");
        assert_eq!(ax_role("tree item", false, false), "AXCell");
        assert_eq!(ax_role("list item", false, false), "AXRow");
        assert_eq!(ax_role("table row", false, false), "AXRow");
        assert_eq!(ax_role("slider", false, false), "AXSlider");
        assert_eq!(ax_role("image", false, false), "AXImage");
        assert_eq!(ax_role("icon", false, false), "AXImage");
        assert_eq!(ax_role("frame", false, false), "AXWindow");
        assert_eq!(ax_role("window", false, false), "AXWindow");
        assert_eq!(ax_role("dialog", false, false), "AXWindow");
        assert_eq!(ax_role("document web", false, false), "AXWebArea");
        assert_eq!(ax_role("document frame", false, false), "AXWebArea");
        assert_eq!(ax_role("search bar", false, false), "AXSearchField");
        assert_eq!(ax_role("section", false, false), "AXGroup");
        assert_eq!(ax_role("", false, false), "AXGroup");
    }

    #[test]
    fn window_extents_become_monitor_relative_frames() {
        // Nautilus at [2618, 44] on Hyprland, monitor DP-6 with origin
        // (2560, 0): a table cell at window (240, 76) 2307x44 sits at
        // (298, 120) on the monitor.
        let frame = to_monitor_frame((2618.0, 44.0), (2560.0, 0.0), (240, 76, 2307, 44));
        assert_eq!(frame, (298.0, 120.0, 2307.0, 44.0));
    }

    #[test]
    fn the_active_window_is_read_from_hyprctl_json() {
        let json = r#"{"index":6,"mapped":true,"pid":12345,"at":[2618,44],"size":[2806,1560],"output":"DP-6","workspace":{"id":2,"name":"2"},"title":"invoice-7731.txt — Nautilus","class":"org.gnome.Nautilus"}"#;
        let w = parse_active_window(json).unwrap();
        assert_eq!(w.pid, 12345);
        assert_eq!(w.at, (2618.0, 44.0));
        assert_eq!(w.size, (2806.0, 1560.0));
        assert_eq!(w.title, "invoice-7731.txt — Nautilus");
    }

    #[test]
    fn no_focused_window_is_none() {
        // Hyprland prints {} when nothing is focused.
        assert!(parse_active_window("{}").is_none());
        assert!(parse_active_window("not json").is_none());
    }

    #[test]
    fn the_focused_window_picks_its_frame() {
        let win = HyprWindow {
            pid: 1,
            at: (2618.0, 44.0),
            size: (2806.0, 1560.0),
            title: "Nautilus".into(),
            class: "org.gnome.Nautilus".into(),
        };
        // Only the second candidate's size matches the focused window.
        let candidates = [
            (0usize, (800, 600), "Other".to_string()),
            (1, (2806, 1560), "Nautilus".to_string()),
        ];
        assert_eq!(pick_frame(&candidates, &win), Some(1));
        // With two frames of the same size, the exact title wins.
        let candidates = [
            (0usize, (2806, 1560), "Files".to_string()),
            (1, (2806, 1560), "Nautilus".to_string()),
        ];
        assert_eq!(pick_frame(&candidates, &win), Some(1));
        // No title matches: the first size match still fits.
        let win2 = HyprWindow {
            pid: 1,
            at: (0.0, 0.0),
            size: (2806.0, 1560.0),
            title: "Unknown".into(),
            class: String::new(),
        };
        assert_eq!(pick_frame(&candidates, &win2), Some(0));
        // Nothing fits.
        assert_eq!(pick_frame(&[], &win), None);
        let candidates = [(0usize, (800, 600), "Nautilus".to_string())];
        assert_eq!(pick_frame(&candidates, &win), None);
    }

    #[test]
    fn state_bits_come_from_both_words() {
        // GetState returns two u32 words: bit n of the 64-bit set sits in
        // word n / 32, bit n % 32 of that word. A decoder that keeps only
        // the first word, or that sign-extends it, gets these wrong.
        assert_eq!(state_bits(&[1u32 << EDITABLE, 0]), 1u64 << EDITABLE);
        assert_eq!(state_bits(&[0, 1]), 1u64 << 32);
        assert_eq!(state_bits(&[1u32 << 31, 0]), 1u64 << 31);
        assert_eq!(state_bits(&[u32::MAX, u32::MAX]), u64::MAX);
        assert_eq!(state_bits(&[1u32 << FOCUSED]), 1u64 << FOCUSED);
        assert_eq!(state_bits(&[]), 0);
        assert_eq!(state_bits(&[1, 2, 3]), 1 | (2u64 << 32));
    }

    #[test]
    fn the_first_click_like_action_is_the_press() {
        let of = |names: &[&str]| -> Vec<String> {
            names.iter().map(|s| (*s).to_string()).collect()
        };
        assert_eq!(press_index(&of(&["QueryValue", "Click"])), Some(1));
        assert_eq!(press_index(&of(&["activate"])), Some(0));
        assert_eq!(press_index(&of(&["TOGGLE"])), Some(0));
        assert_eq!(press_index(&of(&["Jump"])), Some(0));
        assert_eq!(press_index(&of(&["Scroll", "ScrollForward"])), None);
        assert_eq!(press_index(&[]), None);
    }

    #[test]
    fn focused_narrows_to_the_first_focused_subtree() {
        // root 0 -> [1, 2]; 1 (FOCUSED) -> [3]; 3 FOCUSED; 2 (FOCUSED) -> [4]; 4 FOCUSED.
        let nodes: Vec<(bool, Vec<usize>)> = vec![
            (false, vec![1, 2]),
            (true, vec![3]),
            (true, vec![4]),
            (true, vec![]),
            (true, vec![]),
        ];
        // The FOCUSED child inside the first FOCUSED branch wins; the
        // later FOCUSED branch (2, 4) does not replace it.
        let find = |nodes: &[(bool, Vec<usize>)]| {
            deepest_focused(
                0,
                |n| nodes[*n].0,
                |n| nodes[*n].1.clone(),
                || true,
                usize::MAX,
            )
        };
        assert_eq!(find(&nodes), Some(3));
        // A FOCUSED container with a FOCUSED child yields the child.
        let nodes = vec![(false, vec![1]), (true, vec![2]), (true, vec![])];
        assert_eq!(find(&nodes), Some(2));
        // A lone FOCUSED node yields itself; no FOCUSED node yields None.
        assert_eq!(find(&[(true, vec![])]), Some(0));
        assert_eq!(find(&[(false, vec![1]), (false, vec![])]), None);
    }

    #[test]
    fn use_second_descent_only_for_childless_group_with_smaller_frame() {
        assert!(use_second_descent(false, "AXGroup", Some(1000.0), Some(100.0)));
        assert!(use_second_descent(false, "AXGroup", None, Some(100.0)));
        // Has children, or not a group: keep the first descent.
        assert!(!use_second_descent(true, "AXGroup", Some(1000.0), Some(100.0)));
        assert!(!use_second_descent(false, "AXCell", Some(1000.0), Some(100.0)));
        // Second frame not smaller, or missing: keep the first descent.
        assert!(!use_second_descent(false, "AXGroup", Some(100.0), Some(100.0)));
        assert!(!use_second_descent(false, "AXGroup", Some(100.0), Some(1000.0)));
        assert!(!use_second_descent(false, "AXGroup", Some(1000.0), None));
        assert!(!use_second_descent(false, "AXGroup", None, None));
    }

    #[test]
    fn smallest_containing_picks_the_smallest_non_empty_rect() {
        let kids = [(0usize, (0, 0, 100, 100)), (1, (10, 10, 20, 20)), (2, (10, 10, 0, 0))];
        assert_eq!(smallest_containing(&kids, (15.0, 15.0)), Some(1));
        // A 0x0 child at the point is skipped, falling back to the big one.
        assert_eq!(smallest_containing(&kids, (10.0, 10.0)), Some(1));
        assert_eq!(smallest_containing(&[(2, (10, 10, 0, 0))], (10.0, 10.0)), None);
        assert_eq!(smallest_containing(&kids, (200.0, 200.0)), None);
        assert_eq!(smallest_containing(&[], (0.0, 0.0)), None);
    }

    #[test]
    fn text_range_keeps_the_last_4000_characters() {
        assert_eq!(text_range(0), (0, 0));
        assert_eq!(text_range(10), (0, 10));
        assert_eq!(text_range(10000), (6000, 10000));
        assert_eq!(text_range(4000), (0, 4000));
    }

    #[test]
    fn points_outside_the_focused_window_are_not_hits() {
        let win = HyprWindow {
            pid: 1,
            at: (2618.0, 44.0),
            size: (2806.0, 1560.0),
            title: "Nautilus".into(),
            class: String::new(),
        };
        let origin = (2560.0, 0.0);
        // Monitor-relative (58, 44) is the window's top-left corner.
        assert!(in_window((58.0, 44.0), &win, origin));
        assert!(in_window((2864.0, 1604.0), &win, origin));
        assert!(!in_window((57.0, 44.0), &win, origin));
        assert!(!in_window((2865.0, 44.0), &win, origin));
        assert!(!in_window((58.0, 1605.0), &win, origin));
    }

    #[test]
    fn pick_label_prefers_own_then_first_named_child_for_actionable() {
        let names = |xs: &[&str]| xs.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
        // Own name wins, trimmed.
        assert_eq!(pick_label("AXButton", "  Send  ", &names(&["Inner"])), "Send");
        // Empty own name: first non-empty child name.
        assert_eq!(pick_label("AXButton", "", &names(&["", "  Polish ", "Other"])), "Polish");
        assert_eq!(pick_label("AXLink", "   ", &names(&["Home"])), "Home");
        // Non-actionable roles do not fall back.
        assert_eq!(pick_label("AXGroup", "", &names(&["Hidden"])), "");
        assert_eq!(pick_label("AXStaticText", "", &names(&["Hidden"])), "");
        // No usable name at all.
        assert_eq!(pick_label("AXButton", "", &names(&["", "  "])), "");
        assert_eq!(pick_label("AXButton", "", &[]), "");
    }

    #[test]
    fn centre_on_monitor_rejects_windows_centred_elsewhere() {
        let monitor = crate::control::linux::Rect { x: 2560.0, y: 0.0, w: 2806.0, h: 1560.0 };
        let win = |at: (f64, f64), size: (f64, f64)| HyprWindow {
            pid: 1,
            at,
            size,
            title: String::new(),
            class: String::new(),
        };
        // Centred on the target monitor.
        assert!(centre_on_monitor(&win((2618.0, 44.0), (2806.0, 1560.0)), &monitor));
        // Centred on the monitor to the left.
        assert!(!centre_on_monitor(&win((100.0, 44.0), (1400.0, 1560.0)), &monitor));
        // Centre exactly on the target monitor's left edge.
        assert!(centre_on_monitor(&win((2560.0 - 700.0, 100.0), (1400.0, 200.0)), &monitor));
        // Centre just past the right edge.
        assert!(!centre_on_monitor(&win((2560.0 + 2806.0 - 699.0, 100.0), (1400.0, 200.0)), &monitor));
    }

    #[test]
    #[ignore = "reads the real desktop's accessibility tree; needs Hyprland and AT-SPI"]
    fn the_real_desktop_can_be_read() {
        eprintln!("trusted: {}", trusted());
        let Some(l) = Linux::new() else {
            eprintln!("Linux::new: none");
            return;
        };
        let centre = (
            l.win.at.0 + l.win.size.0 / 2.0 - l.origin.0,
            l.win.at.1 + l.win.size.1 / 2.0 - l.origin.1,
        );
        eprintln!(
            "focused window: {:?} at {:?} size {:?}, origin {:?}",
            l.win.title, l.win.at, l.win.size, l.origin
        );
        let e = super::super::tree::element_at(&l, centre.0, centre.1);
        eprintln!("element_at({centre:?}): {e:?}");
        if let Some(e) = &e {
            eprintln!("on_top: {}", super::super::tree::on_top(&l, e));
        }
        // Extra probe points, "x,y;x,y": what a click there would reach.
        for pair in std::env::var("AX_POINTS").unwrap_or_default().split(';') {
            let mut it = pair.split(',');
            let (Some(x), Some(y)) = (it.next(), it.next()) else { continue };
            let (Ok(x), Ok(y)) = (x.trim().parse::<f64>(), y.trim().parse::<f64>()) else {
                continue;
            };
            let Some(l) = Linux::new() else { continue };
            let e = super::super::tree::element_at(&l, x, y);
            eprintln!("element_at(({x}, {y})): {e:?}");
            if let Some(e) = &e {
                eprintln!("on_top: {}", super::super::tree::on_top(&l, e));
            }
        }
        if let Some(l) = Linux::new() {
            eprintln!("focused: {:?}", super::super::tree::focused(&l));
        }
    }
}