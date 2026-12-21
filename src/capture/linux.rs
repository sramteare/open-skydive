//! The Linux capture backend: `grim` grabs on Hyprland.
//!
//! On Hyprland xcap's screenshot-portal capture takes seconds per frame and
//! returns a wrongly cropped, offset image; `grim -o <output> -t ppm -`
//! captures one monitor correctly at its physical size in a fraction of that.
//! [`grab`] runs it and [`parse_ppm`] turns its binary PPM (P6, 8-bit RGB)
//! into an RGBA image.
//!
//! The blanking of Open Skydive's own windows is Hyprland-only; everywhere
//! else the capture excludes them itself (`excludes_own_windows` in
//! [`crate::capture`]). [`own_windows`] finds our windows by this process's
//! pid — all of open-skydive's windows are viewports of one process, so a
//! second instance's windows are not blanked — and [`blank_rects`] paints
//! them over, except the full-screen overlay, which would blank the whole
//! frame.

use crate::control::linux::Rect;
use crate::ui::OVERLAY_TITLE;
use anyhow::{Context, anyhow, bail};
use image::RgbaImage;
use std::io::Read;
use std::time::{Duration, Instant};

/// Whether this is Hyprland: `HYPRLAND_INSTANCE_SIGNATURE` set and non-empty.
/// grim and hyprctl are Hyprland tools here; other Wayland compositors keep
/// xcap's portal path.
pub fn hyprland() -> bool {
    std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some_and(|v| !v.is_empty())
}

/// How long `grim` may take in total before it is killed.
const GRAB_TIMEOUT: Duration = Duration::from_secs(3);

/// Whether `b` separates PPM header tokens (any whitespace).
fn is_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

/// The next header token at `pos`, skipping whitespace and `#` comment lines
/// (a comment runs to the end of its line); `pos` ends past the token.
/// `None` at the end of the input. Tokens are never empty.
fn header_token<'a>(bytes: &'a [u8], pos: &mut usize) -> Option<&'a [u8]> {
    loop {
        while *pos < bytes.len() && is_space(bytes[*pos]) {
            *pos += 1;
        }
        if *pos >= bytes.len() {
            return None;
        }
        if bytes[*pos] == b'#' {
            while *pos < bytes.len() && bytes[*pos] != b'\n' {
                *pos += 1;
            }
            continue;
        }
        break;
    }
    let start = *pos;
    while *pos < bytes.len() && !is_space(bytes[*pos]) {
        *pos += 1;
    }
    Some(&bytes[start..*pos])
}

/// A header token as a number.
fn number(tok: &[u8], what: &str) -> anyhow::Result<u32> {
    let s =
        std::str::from_utf8(tok).map_err(|_| anyhow!("PPM {what} is not valid UTF-8"))?;
    s.parse().map_err(|_| anyhow!("PPM {what} is not a number: {s:?}"))
}

/// Parse a binary PPM (P6, 8-bit RGB) into an RGBA image with alpha 255.
///
/// The header is four tokens — magic, width, height, maxval — separated by any
/// whitespace; `#` lines are comments up to the end of the line. Exactly one
/// whitespace byte follows maxval; then `width * height * 3` bytes of RGB,
/// top row first, each pixel red, green, blue.
///
/// # Errors
///
/// Returns an error if the magic is not `P6`, maxval is not 255, a header
/// token is missing or not a number, or the pixel data is short of
/// `width * height * 3` bytes.
pub fn parse_ppm(bytes: &[u8]) -> anyhow::Result<RgbaImage> {
    let mut pos = 0;
    let magic = header_token(bytes, &mut pos).context("PPM has no header")?;
    if magic != b"P6" {
        bail!(
            "not a binary PPM (P6): found {}",
            String::from_utf8_lossy(magic)
        );
    }
    let width = number(
        header_token(bytes, &mut pos).context("PPM header ends after the magic")?,
        "width",
    )?;
    let height = number(
        header_token(bytes, &mut pos).context("PPM header ends after the width")?,
        "height",
    )?;
    let maxval = number(
        header_token(bytes, &mut pos).context("PPM header ends after the height")?,
        "maxval",
    )?;
    if maxval != 255 {
        bail!("only 8-bit PPMs are supported (maxval {maxval})");
    }
    // Exactly one whitespace byte separates the header from the pixels.
    match bytes.get(pos) {
        None => bail!("PPM header ends at maxval; no pixel data follows"),
        Some(&b) if !is_space(b) => bail!("expected one whitespace byte after maxval"),
        Some(_) => pos += 1,
    }
    let need = (width as usize)
        .checked_mul(height as usize)
        .and_then(|v| v.checked_mul(3))
        .context("PPM dimensions are too large")?;
    if pos.checked_add(need).is_none_or(|end| end > bytes.len()) {
        bail!(
            "PPM pixel data is truncated: need {need} bytes, have {}",
            bytes.len().saturating_sub(pos)
        );
    }
    let mut rgba = Vec::with_capacity(need / 3 * 4);
    for px in bytes[pos..pos + need].as_chunks::<3>().0 {
        rgba.extend_from_slice(px);
        rgba.push(255);
    }
    RgbaImage::from_raw(width, height, rgba).context("PPM pixel data does not match the header")
}

/// Owns the grim child for [`grab`]: dropped before the child was reaped,
/// it kills and reaps it, so no early return leaves a process behind.
/// [`ReapGuard::disarm`] marks a child that was reaped anyway, and drop
/// then leaves it alone.
struct ReapGuard {
    child: std::process::Child,
    /// Set once the child was reaped: drop must not kill or wait again.
    reaped: bool,
}

impl ReapGuard {
    fn new(child: std::process::Child) -> Self {
        Self {
            child,
            reaped: false,
        }
    }

    /// The child was reaped: mark it so drop leaves it alone.
    fn disarm(&mut self) {
        self.reaped = true;
    }
}

impl Drop for ReapGuard {
    fn drop(&mut self) {
        if !self.reaped {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

/// One `grim` grab of the monitor named `output`, as an RGBA image at the
/// monitor's physical size.
///
/// Runs `grim -o <output> -t ppm -` and reads its PPM from stdout while grim
/// runs. No `-s` scale factor is passed: grim scales in software, and that
/// is slow on some scales (measured on a 4K monitor: 0.35 s per frame at
/// scale 1.5, against 0.04 s at full physical resolution). The image is
/// ~25 MB for a 4K monitor, far larger than a pipe buffer, so waiting for
/// the child to exit before reading would deadlock. The frames are scaled
/// down before they are encoded or shown (`encode_frame`), and input works
/// in logical points, not frame pixels.
///
/// # Errors
///
/// Returns an error if grim cannot be spawned, does not finish within
/// [`GRAB_TIMEOUT`] (the child is killed), exits non-zero (the message
/// includes grim's stderr), or writes something [`parse_ppm`] cannot parse.
pub fn grab(output: &str) -> anyhow::Result<RgbaImage> {
    let child = std::process::Command::new("grim")
        .args(["-o", output, "-t", "ppm", "-"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => anyhow!(
                "grim is not installed; it is needed for screen capture on Hyprland"
            ),
            _ => anyhow!("could not run grim: {e}"),
        })?;
    // Owns the child until it is reaped: every early return below kills and
    // reaps it on the way out (see `ReapGuard`).
    let mut guard = ReapGuard::new(child);
    let mut stdout = guard
        .child
        .stdout
        .take()
        .context("grim's stdout is not piped")?;
    let mut stderr = guard
        .child
        .stderr
        .take()
        .context("grim's stderr is not piped")?;
    let deadline = Instant::now() + GRAB_TIMEOUT;
    // Read stdout and stderr on their own threads while grim runs (see
    // above): both fill a pipe buffer at 4K, and a full stderr would block
    // grim just as a full stdout would. The main side waits on each channel
    // for the rest of the limit; a child that runs out of it is killed and
    // reaped by the guard on the way out.
    let (stx, srx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let io = stdout.read_to_end(&mut buf);
        // A failed send means the caller gave up on the grab.
        let _ = stx.send((buf, io));
    });
    let (etx, erx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = String::new();
        let io = stderr.read_to_string(&mut buf);
        let _ = etx.send((buf, io));
    });
    let (bytes, io) =
        match srx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(pair) => pair,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                return Err(GrabTimeout.into());
            }
            // The sender is dropped without sending only if the thread died.
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                bail!("grim's output reader thread panicked")
            }
        };
    io.context("reading grim's output")?;
    //grim has closed its stdout and is on its way out: collect what it wrote
    // to stderr, within the same limit.
    let (stderr_text, _) =
        match erx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(pair) => pair,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                return Err(GrabTimeout.into());
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                bail!("grim's output reader thread panicked")
            }
        };
    // Reap the child, within the same limit: it has closed its stdout, so
    // this is normally instant.
    let status = loop {
        match guard.child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    return Err(GrabTimeout.into());
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(e) => bail!("waiting for grim: {e}"),
        }
    };
    guard.disarm();
    if !status.success() {
        bail!("grim failed: {}", stderr_text.trim());
    }
    parse_ppm(&bytes)
}

/// A grab that ran out of its time limit: `grim` was killed after
/// [`GRAB_TIMEOUT`]. The usual sign that the outputs are powered off, so
/// the failure notice can say the screen is off. Its own type so callers
/// recover it from an `anyhow::Error` with `downcast_ref`.
#[derive(Debug)]
struct GrabTimeout;

impl std::fmt::Display for GrabTimeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "grim timed out after {} s", GRAB_TIMEOUT.as_secs())
    }
}

impl std::error::Error for GrabTimeout {}

/// How often a still-failing capture may log a warning.
const WARN_EVERY: Duration = Duration::from_secs(30);

/// What [`FailureReporter`] says about one capture failure.
#[derive(Debug, PartialEq, Eq)]
pub struct Report {
    /// Post the user notice: the first failure since the last successful
    /// grab (or since the start).
    pub notice: bool,
    /// Log a warning: at most one per [`WARN_EVERY`].
    pub warn: bool,
}

/// Throttles what a failing capture tells anyone: the notice posts once
/// when the failures start and again only after a grab has succeeded in
/// between; the warning logs at most once every [`WARN_EVERY`]. Pure state
/// — the caller passes the time and each grab's outcome.
#[derive(Default)]
pub struct FailureReporter {
    /// A failure has been reported and no grab has succeeded since.
    posted: bool,
    /// When the last warning went out.
    last_warn: Option<Instant>,
}

impl FailureReporter {
    pub fn new() -> Self {
        Self::default()
    }

    /// A grab failed at `now`: what to report about it.
    pub fn fail(&mut self, now: Instant) -> Report {
        let notice = !self.posted;
        self.posted = true;
        let warn = self
            .last_warn
            .is_none_or(|t| now.saturating_duration_since(t) >= WARN_EVERY);
        if warn {
            self.last_warn = Some(now);
        }
        Report { notice, warn }
    }

    /// A grab succeeded: the next failure reports again.
    pub fn succeed(&mut self) {
        self.posted = false;
    }
}

/// Whether `hyprctl monitors -j` output (`json`) reports the monitor named
/// `output` as powered off (`"dpmsStatus": false`). `false` when the JSON
/// cannot be parsed or the monitor is not listed.
fn dpms_off(json: &str, output: &str) -> bool {
    #[derive(serde::Deserialize)]
    struct Monitor {
        name: String,
        #[serde(rename = "dpmsStatus")]
        dpms_status: Option<bool>,
    }
    let monitors: Vec<Monitor> = serde_json::from_str(json).unwrap_or_default();
    monitors
        .iter()
        .find(|m| m.name == output)
        .is_some_and(|m| m.dpms_status == Some(false))
}

/// The stdout of `hyprctl monitors -j`, waited out at most 1 s (a hung
/// hyprctl must not stall the capture loop, as in the input backend): the
/// shared [`crate::control::linux::hyprctl`], which reads stdout on its own
/// thread while the child runs and kills and reaps it if it overruns the
/// cap. `None` if it cannot be run, exits non-zero or times out.
fn monitors_json() -> Option<String> {
    crate::control::linux::hyprctl(&["monitors", "-j"])
}

/// The `fullscreen` field of a client. Hyprland 0.42 and newer report a
/// mode: 0 none, 1 maximized, 2 fullscreen, 3 both; older ones report a
/// bool, where `true` means fullscreen.
#[derive(serde::Deserialize)]
#[serde(untagged)]
enum Fullscreen {
    /// Hyprland before 0.42: a bool.
    Bool(bool),
    /// Hyprland 0.42 and newer: the mode.
    Mode(i64),
}

impl Default for Fullscreen {
    fn default() -> Self {
        Self::Mode(0)
    }
}

impl Fullscreen {
    /// The fullscreen mode: 0 none, 1 maximized, 2 fullscreen, 3 both.
    /// The old bool form maps onto it: `true` is fullscreen (2), `false`
    /// is none (0).
    fn mode(&self) -> i64 {
        match self {
            Self::Bool(true) => 2,
            Self::Bool(false) => 0,
            Self::Mode(mode) => *mode,
        }
    }
}

/// One entry of `hyprctl clients -j`, as far as the blanking cares: which
/// process owns it (Hyprland can report -1 or 0), its title, its place and
/// size in global logical points, whether it is mapped, shown, pinned or
/// fullscreen, and the workspace it is on. Entries missing a required field
/// (`at`, `size` or `workspace`) or with a wrong type are skipped by the
/// caller; unknown fields are ignored.
#[derive(serde::Deserialize)]
struct Client {
    #[serde(default)]
    pid: i64,
    #[serde(default)]
    title: String,
    at: [f64; 2],
    size: [f64; 2],
    #[serde(default)]
    mapped: bool,
    /// A build of Hyprland that does not report it leaves it out; then the
    /// window counts as shown.
    #[serde(default)]
    hidden: bool,
    /// Pinned windows stay on every workspace of their monitor, so they are
    /// visible whatever workspace they belong to.
    #[serde(default)]
    pinned: bool,
    /// The fullscreen mode (see [`Fullscreen`]); a Hyprland older than
    /// 0.42 reports a bool instead. Missing means none.
    #[serde(default)]
    fullscreen: Fullscreen,
    workspace: Workspace,
}

#[derive(serde::Deserialize, Default)]
struct Workspace {
    #[serde(default)]
    id: i64,
}

/// The rects of this process's own windows that must not show up in the
/// frames, relative to `monitor` and clipped to it, as whole pixels.
///
/// A client counts when its `pid` is `pid`, it is mapped and not hidden, its
/// title is not [`OVERLAY_TITLE`], and it is on the workspace
/// `active_workspace_id`, on the open special workspace
/// (`special_workspace_id`; 0 when none is open), or pinned — pinned windows
/// are visible on every workspace of their monitor, so they count wherever
/// they intersect `monitor`.
///
/// Exception: when no special workspace is open and another process has a
/// fullscreen window (fullscreen mode 2 or 3; a maximized window, mode 1,
/// does not count — floating windows such as our bar still draw over it)
/// on the active workspace, only our pinned windows count: the fullscreen
/// app is drawn over our unpinned windows, so blanking them would paint
/// grey over the visible app.
///
/// `at`/`size` are global logical points; the rect is `at` minus the
/// monitor's top-left, clipped to the monitor (the start floored, the end
/// ceiled); rects that end up empty are skipped. Bad JSON gives an empty
/// Vec.
fn own_window_rects(
    clients_json: &str,
    pid: i64,
    monitor: Rect,
    active_workspace_id: i64,
    special_workspace_id: i64,
) -> Vec<(u32, u32, u32, u32)> {
    let values: Vec<serde_json::Value> =
        serde_json::from_str(clients_json).unwrap_or_default();
    // Entries that do not parse are skipped, not fatal for the rest.
    let clients: Vec<Client> = values
        .into_iter()
        .filter_map(|v| serde_json::from_value(v).ok())
        .collect();
    // Another process's fullscreen window (mode 2 or 3; a maximized
    // window, mode 1, does not draw over floating windows such as our
    // bar) on the active workspace is drawn over our unpinned windows
    // (see above); an open special workspace is drawn over everything, so
    // then the exception does not apply.
    let covered = special_workspace_id == 0
        && clients.iter().any(|c| {
            c.pid != pid
                && c.workspace.id == active_workspace_id
                && (c.fullscreen.mode() & 2) != 0
        });
    let mut out = Vec::new();
    for c in clients {
        if c.pid != pid || !c.mapped || c.hidden || c.title == OVERLAY_TITLE {
            continue;
        }
        if covered && !c.pinned {
            continue;
        }
        // Into monitor-relative points, then clipped to the monitor.
        let gx = c.at[0] - monitor.x;
        let gy = c.at[1] - monitor.y;
        let x0 = gx.floor().max(0.0);
        let y0 = gy.floor().max(0.0);
        let x1 = (gx + c.size[0]).ceil().min(monitor.w);
        let y1 = (gy + c.size[1]).ceil().min(monitor.h);
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        let on_workspace = c.workspace.id == active_workspace_id
            || (special_workspace_id != 0 && c.workspace.id == special_workspace_id);
        if on_workspace || c.pinned {
            out.push((x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32));
        }
    }
    out
}

/// Paint each rect of `img` a flat dark grey, so Open Skydive's own windows
/// do not show up in the frames the model sees. A rect is (x, y, w, h) in
/// image pixels and may hang off any edge; the part inside the image is
/// filled.
pub fn blank_rects(img: &mut RgbaImage, rects: &[(u32, u32, u32, u32)]) {
    let blank = image::Rgba([24, 24, 27, 255]);
    for &(x, y, w, h) in rects {
        // Clip to the image first; a rect that misses it entirely is empty.
        let x1 = x.saturating_add(w).min(img.width());
        let y1 = y.saturating_add(h).min(img.height());
        if x1 <= x || y1 <= y {
            continue;
        }
        // Only the rows and columns the rect covers.
        for (_, row) in img.enumerate_rows_mut().skip(y as usize).take((y1 - y) as usize) {
            for (_, _, p) in row.skip(x as usize).take((x1 - x) as usize) {
                *p = blank;
            }
        }
    }
}

/// How long a read of the own-window rects is cached — and how long a failed
/// attempt is left alone: windows move rarely and each read spawns two
/// hyprctl processes, so neither a success nor a failure is retried within
/// this window.
const OWN_WINDOW_REFRESH: Duration = Duration::from_millis(500);

/// A monitor nobody could read: zero-sized, so nothing is scaled or blanked
/// with it.
const NO_MONITOR: Rect = Rect {
    x: 0.0,
    y: 0.0,
    w: 0.0,
    h: 0.0,
};

/// The own-window rects of the last target, the state they were computed
/// for, and when the last read was attempted.
struct OwnWindowCache {
    /// The target name, the monitor rect the rects are relative to, the
    /// active workspace id and the open special workspace id (0 when
    /// none). Only the target name is ever compared, to serve the cached
    /// rects while it still matches the target; the monitor rect and the
    /// workspace ids are recorded, not checked — a refresh happens only
    /// when [`OWN_WINDOW_REFRESH`] has passed.
    key: (String, Rect, i64, i64),
    /// The last read attempt, success or failure.
    last_attempt: Option<Instant>,
    rects: Vec<(u32, u32, u32, u32)>,
}

static OWN_WINDOWS: parking_lot::Mutex<OwnWindowCache> = parking_lot::Mutex::new(OwnWindowCache {
    key: (String::new(), NO_MONITOR, 0, 0),
    last_attempt: None,
    rects: Vec::new(),
});

/// The active and the open special workspace ids of the monitor named
/// `name`, from `hyprctl monitors -j` output; `None` if that monitor is not
/// listed or the JSON cannot be parsed. A missing `specialWorkspace` (or id
/// 0) means none is open, reported as 0.
fn workspaces(monitors_json: &str, name: &str) -> Option<(i64, i64)> {
    #[derive(serde::Deserialize)]
    struct Monitor {
        name: String,
        #[serde(rename = "activeWorkspace", default)]
        active_workspace: Workspace,
        #[serde(rename = "specialWorkspace", default)]
        special_workspace: Workspace,
    }
    let monitors: Vec<Monitor> = serde_json::from_str(monitors_json).ok()?;
    monitors
        .iter()
        .find(|m| m.name == name)
        .map(|m| (m.active_workspace.id, m.special_workspace.id))
}

/// The rects of this process's own windows on the target monitor `target`
/// (relative to it, clipped to it), with the monitor's logical rect.
///
/// Our windows are found by this process's pid: all of open-skydive's
/// windows are viewports of one process (the bar is the main viewport, the
/// chat window and the overlay deferred ones), so a second instance's
/// windows have another pid and are not blanked.
///
/// Reads `hyprctl monitors -j` and `hyprctl clients -j` — two processes per
/// refresh. No read starts within [`OWN_WINDOW_REFRESH`] of the last
/// attempt, success or failure, and that timer is the only trigger for a
/// refresh: the cached rects are served while the target name still
/// matches, however the monitor or the workspaces have changed since. The
/// cache holds the rects with the target monitor's rect (returned with
/// them), its active workspace id and its open special workspace id
/// (recorded, not compared). On failure the last good rects are kept while
/// the target name still matches, else none are returned: the frame then
/// simply still shows our windows, as it does without this.
pub fn own_windows(target: &str) -> (Vec<(u32, u32, u32, u32)>, Rect) {
    {
        let cache = OWN_WINDOWS.lock();
        if cache.last_attempt.is_some_and(|t| t.elapsed() < OWN_WINDOW_REFRESH) {
            // Within the window: no new read, success or failure. Serve the
            // cache while its target still matches.
            if cache.key.0 == target {
                return (cache.rects.clone(), cache.key.1);
            }
            return (Vec::new(), NO_MONITOR);
        }
    }
    // Stamp before the reads, so a hyprctl that fails is not retried on
    // every frame (the choice `Uinput::refresh` makes).
    OWN_WINDOWS.lock().last_attempt = Some(Instant::now());
    let read = (|| {
        let monitors = crate::control::linux::hyprctl(&["monitors", "-j"])?;
        let clients = crate::control::linux::hyprctl(&["clients", "-j"])?;
        let (_, monitor, _) =
            crate::control::linux::parse_hyprctl_monitors(&monitors, Some(target)).ok()?;
        let (active, special) = workspaces(&monitors, target)?;
        let rects =
            own_window_rects(&clients, std::process::id() as i64, monitor, active, special);
        Some((rects, monitor, active, special))
    })();
    match read {
        Some((rects, monitor, active, special)) => {
            let mut cache = OWN_WINDOWS.lock();
            cache.key = (target.to_string(), monitor, active, special);
            cache.rects = rects.clone();
            (rects, monitor)
        }
        // A failed read keeps the last rects for this target, else none.
        None => {
            let cache = OWN_WINDOWS.lock();
            if cache.key.0 == target {
                (cache.rects.clone(), cache.key.1)
            } else {
                (Vec::new(), NO_MONITOR)
            }
        }
    }
}

/// Whether the capture target is powered off right now: a fresh
/// `hyprctl monitors -j` read of the target monitor's `dpmsStatus`. `false`
/// when the layout cannot be read.
fn target_off() -> bool {
    crate::control::linux::target_output().is_some_and(|name| {
        monitors_json().is_some_and(|json| dpms_off(&json, &name))
    })
}

/// The user-facing notice for a failed grab: when `grim` timed out and the
/// target monitor is powered off (DPMS), the screen being off is the likely
/// cause and the notice says so; otherwise the generic error.
pub fn failure_notice(err: &anyhow::Error) -> String {
    if err.downcast_ref::<GrabTimeout>().is_some() && target_off() {
        return "Screen capture paused: the screen is off (power saving); capture resumes when it wakes".into();
    }
    format!("Screen capture failed: {err}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 2x1 binary PPM with a comment line in the header: red, then blue.
    const PPM: &[u8] = b"P6\n# a comment\n2 1\n255\n\xFF\x00\x00\x00\x00\xFF";

    #[test]
    fn parses_a_binary_ppm_with_a_header_comment() {
        let img = parse_ppm(PPM).unwrap();
        assert_eq!(img.dimensions(), (2, 1));
        assert_eq!(img.get_pixel(0, 0), &image::Rgba([255, 0, 0, 255]));
        assert_eq!(img.get_pixel(1, 0), &image::Rgba([0, 0, 255, 255]));
    }

    #[test]
    fn rejects_ascii_p3() {
        assert!(parse_ppm(b"P3\n2 1\n255\n1 2 3 4 5 6").is_err());
    }

    #[test]
    fn rejects_a_16bit_maxval() {
        assert!(parse_ppm(b"P6\n2 1\n65535\n\x00\x00\x00\x00\x00\x00").is_err());
    }

    #[test]
    fn rejects_truncated_pixel_data() {
        // The header says 6 bytes of pixels; only 3 follow.
        assert!(parse_ppm(b"P6\n2 1\n255\n\xFF\x00\x00").is_err());
    }

    /// A `hyprctl clients -j` sample: our bar and our chat on the active
    /// workspace (the chat hangs off the monitor's right edge and its edges
    /// are fractional), our overlay (full screen: must not be blanked),
    /// another app's window, one of ours on another workspace, and one of
    /// ours hidden.
    const CLIENTS_JSON: &str = r#"[
      {"pid":4242,"title":"Open Skydive Bar","at":[2600,40],"size":[800,60],"mapped":true,"hidden":false,"workspace":{"id":2,"name":"2"}},
      {"pid":4242,"title":"Open Skydive","at":[5300.5,100.5],"size":[399.2,199.7],"mapped":true,"hidden":false,"workspace":{"id":2,"name":"2"}},
      {"pid":4242,"title":"Open Skydive Overlay","at":[0,0],"size":[2880,1620],"mapped":true,"hidden":false,"workspace":{"id":2,"name":"2"}},
      {"pid":999,"title":"Firefox","at":[2700,300],"size":[600,400],"mapped":true,"hidden":false,"workspace":{"id":2,"name":"2"}},
      {"pid":4242,"title":"Open Skydive","at":[2600,800],"size":[400,300],"mapped":true,"hidden":false,"workspace":{"id":7,"name":"7"}},
      {"pid":4242,"title":"Open Skydive Bar","at":[3000,900],"size":[400,300],"mapped":true,"hidden":true,"workspace":{"id":2,"name":"2"}}
    ]"#;

    /// The monitor of the sample: DP-6's place in the two-monitor layout of
    /// `control::linux`'s tests (2560, 0, 2880, 1620).
    fn sample_monitor() -> Rect {
        Rect {
            x: 2560.0,
            y: 0.0,
            w: 2880.0,
            h: 1620.0,
        }
    }

    #[test]
    fn own_window_rects_keeps_only_bar_and_chat() {
        // Only the bar and the chat come back: not the overlay, not another
        // app's window, not ours on another workspace, not ours hidden. The
        // bar is monitor-relative (2600 - 2560 = 40); the chat starts
        // fractional (floored) and hangs off the right edge (its end,
        // 2740.5 + 399.2 = 3139.7, ceiled to 3140 and clipped to 2880).
        // No special workspace is open (0).
        assert_eq!(
            own_window_rects(CLIENTS_JSON, 4242, sample_monitor(), 2, 0),
            vec![(40, 40, 800, 60), (2740, 100, 140, 201)]
        );
    }

    #[test]
    fn own_window_rects_on_bad_json_is_empty() {
        assert!(own_window_rects("not json", 4242, sample_monitor(), 2, 0).is_empty());
        assert!(own_window_rects("[]", 4242, sample_monitor(), 2, 0).is_empty());
    }

    #[test]
    fn own_window_rects_include_a_pinned_window_on_another_workspace() {
        // A pinned window stays visible on every workspace of its monitor,
        // so it counts on another workspace too — but only where it
        // intersects the monitor: the one at (0, 0) is left of it.
        let json = r#"[
          {"pid":4242,"title":"Open Skydive Bar","at":[2600,40],"size":[800,60],"mapped":true,"pinned":true,"workspace":{"id":7}},
          {"pid":4242,"title":"Open Skydive","at":[0,0],"size":[100,100],"mapped":true,"pinned":true,"workspace":{"id":7}}
        ]"#;
        assert_eq!(
            own_window_rects(json, 4242, sample_monitor(), 2, 0),
            vec![(40, 40, 800, 60)]
        );
    }

    #[test]
    fn own_window_rects_include_a_window_on_the_open_special_workspace() {
        let json = r#"[
          {"pid":4242,"title":"Open Skydive","at":[2700,200],"size":[300,200],"mapped":true,"workspace":{"id":5}}
        ]"#;
        // The special workspace is open (id 5): the window counts.
        assert_eq!(
            own_window_rects(json, 4242, sample_monitor(), 2, 5),
            vec![(140, 200, 300, 200)]
        );
        // No special workspace open: it does not.
        assert!(own_window_rects(json, 4242, sample_monitor(), 2, 0).is_empty());
    }

    #[test]
    fn own_window_rects_under_a_fullscreen_app_keep_only_pinned_ones() {
        let json = r#"[
          {"pid":4242,"title":"Open Skydive Bar","at":[2600,40],"size":[800,60],"mapped":true,"workspace":{"id":2}},
          {"pid":4242,"title":"Open Skydive Bar","at":[3000,900],"size":[400,300],"mapped":true,"pinned":true,"workspace":{"id":7}},
          {"pid":999,"title":"Firefox","at":[2560,0],"size":[2880,1620],"mapped":true,"fullscreen":2,"workspace":{"id":2}}
        ]"#;
        // No special workspace open and another app fullscreen on the active
        // workspace: only our pinned window is blanked, the fullscreen app
        // is drawn over the unpinned bar.
        assert_eq!(
            own_window_rects(json, 4242, sample_monitor(), 2, 0),
            vec![(440, 900, 400, 300)]
        );
        // With the special workspace open the exception does not apply: the
        // bar counts again.
        assert_eq!(
            own_window_rects(json, 4242, sample_monitor(), 2, 5),
            vec![(40, 40, 800, 60), (440, 900, 400, 300)]
        );
    }

    #[test]
    fn own_window_rects_only_fullscreen_modes_cover() {
        // Hyprland 0.42+ reports `fullscreen` as a mode: 0 none, 1
        // maximized, 2 fullscreen, 3 both. Only modes 2 and 3 draw over
        // our unpinned windows; a maximized (1) window still lets floating
        // windows such as our bar show over it.
        let json = |mode: &str| {
            format!(
                r#"[
                  {{"pid":4242,"title":"Open Skydive Bar","at":[2600,40],"size":[800,60],"mapped":true,"workspace":{{"id":2}}}},
                  {{"pid":4242,"title":"Open Skydive Bar","at":[3000,900],"size":[400,300],"mapped":true,"pinned":true,"workspace":{{"id":7}}}},
                  {{"pid":999,"title":"Firefox","at":[2560,0],"size":[2880,1620],"mapped":true,"fullscreen":{mode},"workspace":{{"id":2}}}}
                ]"#
            )
        };
        // Mode 1 (maximized): nothing covers, all of ours are blanked.
        assert_eq!(
            own_window_rects(&json("1"), 4242, sample_monitor(), 2, 0),
            vec![(40, 40, 800, 60), (440, 900, 400, 300)],
            "mode 1 (maximized) does not cover"
        );
        // Modes 2 and 3: the app covers, only the pinned one is blanked.
        for mode in ["2", "3"] {
            assert_eq!(
                own_window_rects(&json(mode), 4242, sample_monitor(), 2, 0),
                vec![(440, 900, 400, 300)],
                "mode {mode} covers"
            );
        }
    }

    #[test]
    fn own_window_rects_accept_fullscreen_as_a_bool_or_a_number() {
        // Hyprland before 0.42 reports `fullscreen` as a bool: true means
        // fullscreen (mode 2, covers), false means none.
        let covered = r#"[
          {"pid":4242,"title":"Open Skydive Bar","at":[2600,40],"size":[800,60],"mapped":true,"workspace":{"id":2}},
          {"pid":999,"title":"Firefox","at":[2560,0],"size":[2880,1620],"mapped":true,"fullscreen":true,"workspace":{"id":2}}
        ]"#;
        assert!(
            own_window_rects(covered, 4242, sample_monitor(), 2, 0).is_empty(),
            "fullscreen true covers"
        );
        let free = r#"[
          {"pid":4242,"title":"Open Skydive Bar","at":[2600,40],"size":[800,60],"mapped":true,"workspace":{"id":2}},
          {"pid":999,"title":"Firefox","at":[2560,0],"size":[2880,1620],"mapped":true,"fullscreen":false,"workspace":{"id":2}}
        ]"#;
        assert_eq!(
            own_window_rects(free, 4242, sample_monitor(), 2, 0),
            vec![(40, 40, 800, 60)],
            "fullscreen false does not cover"
        );
        // Our own window with a bool `fullscreen` parses like any other:
        // it is blanked like the rest.
        let ours = r#"[
          {"pid":4242,"title":"Open Skydive Bar","at":[2600,40],"size":[800,60],"mapped":true,"fullscreen":true,"workspace":{"id":2}}
        ]"#;
        assert_eq!(
            own_window_rects(ours, 4242, sample_monitor(), 2, 0),
            vec![(40, 40, 800, 60)]
        );
    }

    #[test]
    fn own_window_rects_skip_entries_that_do_not_parse() {
        // pid -1 (Hyprland can report it) and a missing title parse and are
        // handled; an entry with a wrong field type is skipped without
        // stopping the others.
        let json = r#"[
          {"pid":-1,"title":"Open Skydive Bar","at":[2600,40],"size":[800,60],"mapped":true,"workspace":{"id":2}},
          {"pid":4242,"at":[2600,300],"size":[100,50],"mapped":true,"workspace":{"id":2}},
          {"pid":4242,"title":"Open Skydive Bar","at":[2600,700],"size":"big","mapped":true,"workspace":{"id":2}},
          {"pid":4242,"title":"Open Skydive","at":[2600,500],"size":[200,100],"mapped":true,"workspace":{"id":2}}
        ]"#;
        assert_eq!(
            own_window_rects(json, 4242, sample_monitor(), 2, 0),
            vec![(40, 300, 100, 50), (40, 500, 200, 100)]
        );
    }

    #[test]
    fn blank_rects_fills_the_rect_and_leaves_the_rest() {
        let mut img = RgbaImage::from_pixel(10, 10, image::Rgba([200, 100, 50, 255]));
        blank_rects(&mut img, &[(2, 3, 4, 4)]);
        for y in 3..7 {
            for x in 2..6 {
                assert_eq!(
                    img.get_pixel(x, y),
                    &image::Rgba([24, 24, 27, 255]),
                    "pixel {x},{y} inside the rect"
                );
            }
        }
        // Outside: untouched, on every side of the rect.
        for (x, y) in [(0, 0), (1, 3), (6, 3), (2, 2), (2, 7), (9, 9)] {
            assert_eq!(
                img.get_pixel(x, y),
                &image::Rgba([200, 100, 50, 255]),
                "pixel {x},{y} outside the rect"
            );
        }
    }

    #[test]
    fn blank_rects_clip_a_rect_that_hangs_off_the_image() {
        let mut img = RgbaImage::from_pixel(10, 10, image::Rgba([200, 100, 50, 255]));
        // Off the bottom-right corner: no panic, only the part inside is
        // filled; an empty rect changes nothing.
        blank_rects(&mut img, &[(8, 8, 100, 100), (0, 0, 0, 0)]);
        assert_eq!(img.get_pixel(8, 8), &image::Rgba([24, 24, 27, 255]));
        assert_eq!(img.get_pixel(9, 9), &image::Rgba([24, 24, 27, 255]));
        assert_eq!(img.get_pixel(0, 0), &image::Rgba([200, 100, 50, 255]));
    }

    /// Wait (up to 1 s) for the process with `pid` to leave /proc: a reaped
    /// process has no entry there, a zombie still does.
    fn assert_reaped(pid: u32) {
        let path = format!("/proc/{pid}");
        let proc = std::path::Path::new(&path);
        for _ in 0..100 {
            if !proc.exists() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("process {pid} is still around after the guard dropped");
    }

    /// The guard kills and reaps a still-running child on drop, so a `grab`
    /// that fails partway never leaves a grim process behind.
    #[test]
    fn the_guard_kills_and_reaps_a_running_child() {
        let child = std::process::Command::new("sleep")
            .args(["5"])
            .spawn()
            .expect("could not spawn sleep");
        let pid = child.id();
        drop(ReapGuard::new(child));
        assert_reaped(pid);
    }

    /// A child that exited on its own is reaped, not left a zombie, when
    /// the guard drops.
    #[test]
    fn the_guard_reaps_a_child_that_already_exited() {
        let child = std::process::Command::new("true")
            .spawn()
            .expect("could not spawn true");
        let pid = child.id();
        drop(ReapGuard::new(child));
        assert_reaped(pid);
    }

    #[test]
    fn the_timeout_error_is_recoverable_from_an_anyhow_error() {
        let err: anyhow::Error = GrabTimeout.into();
        assert!(err.downcast_ref::<GrabTimeout>().is_some());
        assert_eq!(err.to_string(), "grim timed out after 3 s");
    }

    #[test]
    fn the_failure_reporter_posts_one_notice_per_stretch() {
        let mut r = FailureReporter::new();
        let t0 = Instant::now();
        // First failure: the notice and the first warning.
        assert_eq!(r.fail(t0), Report { notice: true, warn: true });
        // Same stretch: no notice, and warnings at most one per 30 s.
        assert_eq!(r.fail(t0 + Duration::from_secs(1)), Report { notice: false, warn: false });
        assert_eq!(r.fail(t0 + Duration::from_secs(10)), Report { notice: false, warn: false });
        assert_eq!(r.fail(t0 + Duration::from_secs(30)), Report { notice: false, warn: true });
        assert_eq!(r.fail(t0 + Duration::from_secs(59)), Report { notice: false, warn: false });
        // A success in between: the next failure posts the notice again.
        r.succeed();
        assert_eq!(r.fail(t0 + Duration::from_secs(60)), Report { notice: true, warn: true });
    }

    #[test]
    fn a_success_resets_the_notice_but_not_the_warning_throttle() {
        let mut r = FailureReporter::new();
        let t0 = Instant::now();
        assert!(r.fail(t0).warn);
        r.succeed();
        let report = r.fail(t0 + Duration::from_secs(1));
        assert!(report.notice, "a new stretch posts the notice again");
        assert!(!report.warn, "the warning throttle is time-based, not per stretch");
        assert!(r.fail(t0 + Duration::from_secs(31)).warn);
    }

    #[test]
    fn reads_the_dpms_status_from_hyprctl_output() {
        let json = r#"[
            {"name": "DP-1", "dpmsStatus": false, "width": 1920},
            {"name": "DP-2", "dpmsStatus": true, "width": 1920}
        ]"#;
        assert!(dpms_off(json, "DP-1"), "DP-1 is powered off");
        assert!(!dpms_off(json, "DP-2"), "DP-2 is on");
        assert!(!dpms_off(json, "no-such-monitor"), "an unlisted monitor is not off");
        assert!(!dpms_off("not json", "DP-1"), "bad JSON is not off");
        // A monitor without the field cannot be told to be off.
        assert!(!dpms_off(r#"[{"name": "DP-1"}]"#, "DP-1"));
    }

    /// Hardware test: `grab_main` captures the input backend's target
    /// monitor at its physical size, with real (not flat) content, and the
    /// feed's per-frame work stays quick. Only reads the screen; needs
    /// Hyprland and grim.
    #[test]
    #[ignore = "captures the real screen with grim; needs Hyprland"]
    fn hardware_grabs_the_target_monitor() {
        let _serial = crate::control::linux::HARDWARE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let name = crate::control::linux::target_output().expect("no target monitor");
        // The target's physical size, from the same hyprctl output the input
        // backend reads.
        let out = std::process::Command::new("hyprctl")
            .args(["monitors", "-j"])
            .output()
            .expect("could not run hyprctl");
        assert!(out.status.success(), "hyprctl monitors failed");
        let monitors: Vec<serde_json::Value> =
            serde_json::from_slice(&out.stdout).expect("invalid hyprctl JSON");
        let monitor = monitors
            .iter()
            .find(|m| m["name"].as_str() == Some(name.as_str()))
            .unwrap_or_else(|| panic!("hyprctl lists no monitor named {name}"));
        let (width, height) = (
            monitor["width"].as_u64().expect("monitor has no width"),
            monitor["height"].as_u64().expect("monitor has no height"),
        );
        // A 90/270-degree rotation (transform 1/3/5/7) swaps the axes.
        let (w, h) = match monitor["transform"].as_i64().unwrap_or(0) {
            1 | 3 | 5 | 7 => (height as u32, width as u32),
            _ => (width as u32, height as u32),
        };

        for _ in 0..10 {
            let img = crate::capture::grab_main().expect("grab_main failed");
            assert_eq!(img.dimensions(), (w, h), "wrong size for {name}");
            // Not one flat colour: a few hundred samples, at least two
            // distinct pixel values.
            let stride = ((img.width() as usize) * (img.height() as usize) / 300).max(1);
            let mut seen = std::collections::HashSet::new();
            for px in img.pixels().step_by(stride) {
                seen.insert(px.0);
                if seen.len() >= 2 {
                    break;
                }
            }
            assert!(
                seen.len() >= 2,
                "the capture of {name} is one flat colour"
            );
        }

        // Timing only, never asserted: the feed's per-frame work, stage by
        // stage.
        let mut grab_ms = Vec::new();
        let mut encode_ms = Vec::new();
        for _ in 0..10 {
            let t = Instant::now();
            let img = crate::capture::grab_main().expect("grab_main failed");
            grab_ms.push(t.elapsed().as_secs_f64() * 1000.0);
            let t = Instant::now();
            let _frame = crate::capture::encode_frame(&img, 1280, 80);
            encode_ms.push(t.elapsed().as_secs_f64() * 1000.0);
        }
        let median = |mut ms: Vec<f64>| {
            ms.sort_by(f64::total_cmp);
            ms[ms.len() / 2]
        };
        eprintln!(
            "grab_main: median {:.1} ms, encode_frame: median {:.1} ms",
            median(grab_ms),
            median(encode_ms)
        );
    }
}