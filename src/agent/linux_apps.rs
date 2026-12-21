//! Linux app launching: desktop-entry lookup, then launching through
//! gtk-launch while waiting for its exit, so a launch that fails is an
//! error the model sees instead of a silent "ok".

use anyhow::Result;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// How long to wait for gtk-launch to exit before killing it.
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(5);

/// One scanned `.desktop` entry.
#[derive(Clone)]
struct DesktopEntry {
    /// File name without `.desktop`; for a file in a subdirectory, the
    /// relative path with `/` replaced by `-`, per the desktop entry spec.
    id: String,
    /// The unlocalized `Name=` value.
    name: String,
    /// The `Exec=` value, verbatim.
    exec: String,
    /// Where the file was found.
    path: PathBuf,
    /// `NoDisplay=true`: launchable, but matched by id only, never by Name
    /// or Exec (the spec only hides it from menus).
    nodisplay: bool,
    /// The raw `Categories=` value, `;`-separated.
    categories: String,
}

/// What a `.desktop` file declares, before the lookup filters are applied.
struct Parsed {
    id: String,
    name: String,
    exec: String,
    path: PathBuf,
    ty: Option<String>,
    nodisplay: bool,
    hidden: bool,
    tryexec: Option<String>,
    only_show_in: Option<String>,
    not_show_in: Option<String>,
    categories: String,
}

/// The directories to search for desktop entries, in priority order:
/// `$XDG_DATA_HOME/applications` (default `~/.local/share/applications`),
/// then each `$XDG_DATA_DIRS` entry + `/applications` (default
/// `/usr/local/share:/usr/share`), then the snap and flatpak export
/// directories. No duplicates; earlier dirs win.
fn application_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    match std::env::var_os("XDG_DATA_HOME").filter(|s| !s.is_empty()) {
        Some(h) => push_unique(&mut dirs, PathBuf::from(h).join("applications")),
        None => {
            if let Some(h) = dirs::home_dir() {
                push_unique(&mut dirs, h.join(".local/share/applications"));
            }
        }
    }
    let data_dirs: Vec<PathBuf> = match std::env::var_os("XDG_DATA_DIRS").filter(|s| !s.is_empty()) {
        Some(s) => std::env::split_paths(&s).collect(),
        None => vec![PathBuf::from("/usr/local/share"), PathBuf::from("/usr/share")],
    };
    for d in data_dirs {
        push_unique(&mut dirs, d.join("applications"));
    }
    let mut extras = vec![
        PathBuf::from("/var/lib/snapd/desktop/applications"),
        PathBuf::from("/var/lib/flatpak/exports/share/applications"),
    ];
    if let Some(h) = dirs::home_dir() {
        extras.push(h.join(".local/share/flatpak/exports/share/applications"));
    }
    for p in extras {
        push_unique(&mut dirs, p);
    }
    dirs
}

fn push_unique(dirs: &mut Vec<PathBuf>, p: PathBuf) {
    if !dirs.contains(&p) {
        dirs.push(p);
    }
}

/// The id of a desktop entry file: its name without `.desktop`; for a file
/// in a subdirectory, the relative path with `/` replaced by `-`.
fn entry_id(rel: &Path) -> String {
    let s = rel.to_string_lossy();
    let s = s.strip_suffix(".desktop").unwrap_or(&s);
    s.replace('/', "-")
}

/// Parse one `.desktop` file. Only the `[Desktop Entry]` group counts;
/// localized keys like `Name[de]=` are ignored; only the plain `Name=` is
/// kept. `None` when the file cannot be read, has no `[Desktop Entry]`
/// group, or has no `Exec=`.
fn parse_file(path: &Path, id: String) -> Option<Parsed> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut in_entry = false;
    let mut saw_group = false;
    let mut name: Option<String> = None;
    let mut exec: Option<String> = None;
    let mut ty: Option<String> = None;
    let mut nodisplay = false;
    let mut hidden = false;
    let mut tryexec: Option<String> = None;
    let mut only: Option<String> = None;
    let mut not: Option<String> = None;
    let mut categories: Option<String> = None;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
            saw_group |= in_entry;
            continue;
        }
        if !in_entry {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        let value = value.trim();
        match key.trim() {
            "Name" if name.is_none() => name = Some(value.to_string()),
            "Exec" if exec.is_none() => exec = Some(value.to_string()),
            "Type" => ty = Some(value.to_string()),
            "NoDisplay" => nodisplay = value.eq_ignore_ascii_case("true"),
            "Hidden" => hidden = value.eq_ignore_ascii_case("true"),
            "TryExec" if tryexec.is_none() => tryexec = Some(value.to_string()),
            "OnlyShowIn" if only.is_none() => only = Some(value.to_string()),
            "NotShowIn" if not.is_none() => not = Some(value.to_string()),
            "Categories" if categories.is_none() => categories = Some(value.to_string()),
            _ => {}
        }
    }
    if !saw_group {
        return None;
    }
    Some(Parsed {
        id,
        name: name.unwrap_or_default(),
        exec: exec?,
        path: path.to_path_buf(),
        ty,
        nodisplay,
        hidden,
        tryexec,
        only_show_in: only,
        not_show_in: not,
        categories: categories.unwrap_or_default(),
    })
}

/// Collect `.desktop` files under `dir` (subdirectories included), sorted
/// by name so the order is stable. Only files ending in a lowercase
/// `.desktop` count (gtk-launch will not find `Foo.DESKTOP`).
fn collect_desktop_files(dir: &Path, rel: &Path, out: &mut Vec<(PathBuf, PathBuf)>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut children: Vec<_> = rd.filter_map(|e| e.ok()).collect();
    children.sort_by_key(|e| e.file_name());
    for e in children {
        let path = e.path();
        let child_rel = rel.join(e.file_name());
        if path.is_dir() {
            collect_desktop_files(&path, &child_rel, out);
        } else if path.extension().and_then(|x| x.to_str()) == Some("desktop") {
            out.push((child_rel, path));
        }
    }
}

/// The `.desktop` files under `dir`, in a stable order.
fn desktop_files(dir: &Path) -> Vec<(PathBuf, PathBuf)> {
    let mut out = Vec::new();
    collect_desktop_files(dir, Path::new(""), &mut out);
    out
}

/// The lowercased, colon-split `$XDG_CURRENT_DESKTOP`; empty when unset.
fn current_desktops() -> Vec<String> {
    std::env::var_os("XDG_CURRENT_DESKTOP")
        .map(|v| {
            v.to_string_lossy()
                .split(':')
                .map(|s| s.trim().to_lowercase())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// OnlyShowIn/NotShowIn against the current desktops (lowercased names).
/// An empty desktop list (`$XDG_CURRENT_DESKTOP` unset) ignores both keys.
fn show_in_ok(only: Option<&str>, not: Option<&str>, desktops: &[String]) -> bool {
    if desktops.is_empty() {
        return true;
    }
    let listed = |v: &str| v.split(':').map(|s| s.trim().to_lowercase()).collect::<Vec<String>>();
    if let Some(only) = only {
        let names = listed(only);
        if !names.iter().any(|n| desktops.iter().any(|d| d == n)) {
            return false;
        }
    }
    if let Some(not) = not {
        let names = listed(not);
        if names.iter().any(|n| desktops.iter().any(|d| d == n)) {
            return false;
        }
    }
    true
}

fn is_executable_file(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// TryExec: an absolute path must be an executable file; a bare name must
/// be an executable file in a `$PATH` dir. Unset (or empty): kept.
fn tryexec_ok(tryexec: Option<&str>) -> bool {
    let Some(t) = tryexec.map(str::trim).filter(|t| !t.is_empty()) else {
        return true;
    };
    let p = Path::new(t);
    if p.is_absolute() {
        is_executable_file(p)
    } else {
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .any(|d| is_executable_file(&d.join(t)))
    }
}

/// The desktop entries in `dirs`, scanned once, in dir priority order.
///
/// An id claimed by a higher-priority dir masks the same id in lower dirs,
/// even when the claiming entry is Hidden (removed) or NoDisplay (kept, but
/// matched by id only). Entries that are not `Type=Application`, fail
/// TryExec, or are ruled out by OnlyShowIn/NotShowIn for `desktops` are
/// left out. `desktops` is the lowercased, colon-split `$XDG_CURRENT_DESKTOP`;
/// empty (unset) ignores OnlyShowIn/NotShowIn.
fn scan_with(dirs: &[PathBuf], desktops: &[String]) -> Vec<DesktopEntry> {
    let mut out: Vec<DesktopEntry> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for dir in dirs {
        for (rel, path) in desktop_files(dir) {
            let id = entry_id(&rel);
            let Some(p) = parse_file(&path, id) else { continue };
            if !seen.insert(p.id.clone()) {
                continue;
            }
            if p.ty.as_deref() != Some("Application") || p.hidden {
                continue;
            }
            if !show_in_ok(p.only_show_in.as_deref(), p.not_show_in.as_deref(), desktops) {
                continue;
            }
            if !tryexec_ok(p.tryexec.as_deref()) {
                continue;
            }
            out.push(DesktopEntry {
                id: p.id,
                name: p.name,
                exec: p.exec,
                path: p.path,
                nodisplay: p.nodisplay,
                categories: p.categories,
            });
        }
    }
    out
}

fn scan(dirs: &[PathBuf]) -> Vec<DesktopEntry> {
    scan_with(dirs, &current_desktops())
}

/// The last dot- or underscore-separated part of an id:
/// `org.gnome.Nautilus` → `Nautilus`, `firefox_firefox` → `firefox`.
fn id_tail(id: &str) -> &str {
    id.rsplit(['.', '_']).next().unwrap_or(id)
}

/// Split an `Exec=` value into tokens, respecting double quotes and
/// backslash escapes per the desktop entry spec:
/// `"/opt/My App/run" %u` → ["/opt/My App/run", "%u"].
fn exec_tokens(exec: &str) -> Vec<String> {
    let mut tokens: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut has = false;
    let mut chars = exec.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                    has = true;
                }
            }
            '"' => {
                in_quotes = !in_quotes;
                has = true;
            }
            c if c.is_whitespace() && !in_quotes => {
                if has {
                    tokens.push(std::mem::take(&mut cur));
                    has = false;
                }
            }
            c => {
                cur.push(c);
                has = true;
            }
        }
    }
    if has {
        tokens.push(cur);
    }
    tokens
}

/// The program an `Exec=` line runs, as a file name: the first token that
/// is not `env`, not a `-...` option, and not a `KEY=VALUE` assignment.
/// `/snap/bin/firefox %u` → `firefox`; `env FOO=1 prog` → `prog`;
/// `"/opt/My App/run" %u` → `run`.
fn exec_program(exec: &str) -> Option<String> {
    for tok in exec_tokens(exec) {
        if tok.is_empty() || tok == "env" || tok.starts_with('-') || tok.contains('=') {
            continue;
        }
        if let Some(name) = Path::new(&tok).file_name() {
            return Some(name.to_string_lossy().into_owned());
        }
    }
    None
}

/// The words of a requested name: split on whitespace and `-`, lowercased,
/// with the word "browser" ignored.
fn wanted_words(name: &str) -> Vec<String> {
    name.split_whitespace()
        .flat_map(|w| w.split('-'))
        .map(|w| w.to_lowercase())
        .filter(|w| !w.is_empty() && w != "browser")
        .collect()
}

/// The match passes over one scanned Vec, in rule order: (a) exact Name;
/// (b) id, or the id's last dot/underscore part (NoDisplay entries match
/// here too); (c) the program the Exec line runs; (d) every wanted word
/// being a whole word of the entry's Name, or of its id split on . _ -;
/// among (d) matches the one with the fewest extra words wins, then
/// dir/file order.
fn find_in(entries: &[DesktopEntry], name: &str) -> Option<DesktopEntry> {
    let wanted = name.trim();
    let lower = wanted.to_lowercase();
    let dashed = lower.replace(' ', "-");
    // (a) exact Name.
    for e in entries {
        if !e.nodisplay && e.name.eq_ignore_ascii_case(wanted) {
            return Some(e.clone());
        }
    }
    // (b) id, or the id's last dot/underscore part; NoDisplay entries too.
    for e in entries {
        for cand in [lower.as_str(), dashed.as_str()] {
            if e.id.eq_ignore_ascii_case(cand) || id_tail(&e.id).eq_ignore_ascii_case(cand) {
                return Some(e.clone());
            }
        }
    }
    // (c) the program the Exec line runs.
    for e in entries {
        if e.nodisplay {
            continue;
        }
        if let Some(prog) = exec_program(&e.exec) {
            for cand in [lower.as_str(), dashed.as_str()] {
                if prog.eq_ignore_ascii_case(cand) {
                    return Some(e.clone());
                }
            }
        }
    }
    // (d) every wanted word is a whole word of the Name or of the id.
    let words = wanted_words(wanted);
    if words.is_empty() {
        return None;
    }
    let mut best: Option<(usize, DesktopEntry)> = None;
    for e in entries {
        if e.nodisplay {
            continue;
        }
        let mut extra: Option<usize> = None;
        for side in [
            e.name.split_whitespace().map(|w| w.to_lowercase()).collect::<Vec<String>>(),
            e.id.split(['.', '_', '-']).map(|w| w.to_lowercase()).collect::<Vec<String>>(),
        ] {
            if words.iter().all(|w| side.iter().any(|x| x == w)) {
                let n = side.len() - words.len();
                extra = Some(extra.map_or(n, |b| b.min(n)));
            }
        }
        if let Some(n) = extra && best.as_ref().is_none_or(|(b, _)| n < *b) {
            best = Some((n, e.clone()));
        }
    }
    best.map(|(_, e)| e)
}

/// Look up an app, case-insensitive and trimmed, in this order: (a) the
/// entry's Name; (b) its id, or the last dot/underscore part of the id;
/// (c) the program its Exec line runs; (d) every wanted word being a whole
/// word of the Name or of the id. Within a rule, dir/file order wins.
/// NoDisplay entries match by id only (rule b).
fn find_app(name: &str, dirs: &[PathBuf]) -> Option<DesktopEntry> {
    find_in(&scan(dirs), name)
}

/// The installed browsers to suggest when the asked-for one is missing:
/// entries whose Categories contain WebBrowser, by Name, at most 6.
fn browser_hints(entries: &[DesktopEntry]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for e in entries {
        if !e.categories.split(';').any(|c| c.trim() == "WebBrowser") {
            continue;
        }
        let name = e.name.trim();
        if name.is_empty() || out.iter().any(|x| x == name) {
            continue;
        }
        if out.len() == 6 {
            break;
        }
        out.push(name.to_string());
    }
    out
}

/// Removes its file when dropped, so a launcher's stderr file is removed on
/// every exit path.
struct TempFileErr(PathBuf);

impl Drop for TempFileErr {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Process-wide counter so consecutive launcher stderr file names are
/// unique even when the nanos repeat.
static STDERR_SEQ: AtomicU64 = AtomicU64::new(0);

/// Where a launcher stderr file goes: `$XDG_RUNTIME_DIR` (per-user, 0700)
/// when set, else the temp dir.
fn stderr_base_dir() -> PathBuf {
    match std::env::var_os("XDG_RUNTIME_DIR").filter(|s| !s.is_empty()) {
        Some(d) => PathBuf::from(d),
        None => std::env::temp_dir(),
    }
}

/// Create a new 0600 file at `path`. create_new refuses an existing path
/// or symlink, so a predictable name in a shared dir cannot be hijacked.
fn create_new_0600(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)
}

/// A fresh 0600 stderr file for a launcher run, named with pid, nanos and
/// the process-wide counter. On AlreadyExists, retries with the next
/// counter value, up to 5 times. The launched app may keep the handle
/// open; that is harmless (the guard removes the file by name).
fn open_stderr_file() -> std::io::Result<(std::fs::File, PathBuf)> {
    let base = stderr_base_dir();
    let pid = std::process::id();
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    for _ in 0..5 {
        let seq = STDERR_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = base.join(format!("osk-launch-{pid}-{nanos}-{seq}.err"));
        match create_new_0600(&path) {
            Ok(f) => return Ok((f, path)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not create a unique launcher stderr file",
    ))
}

/// Why a launcher program could not be run.
enum SpawnFail {
    /// The program is not installed (spawn said NotFound).
    Missing,
    Other(anyhow::Error),
}

/// The `XDG_DATA_DIRS` value to run gtk-launch with: the current value's
/// entries first, then the parent `share`-level dir of every application
/// dir find_app searched (an application dir minus its trailing
/// `/applications`), no duplicates. gtk-launch only searches
/// `$XDG_DATA_HOME/applications` and `$XDG_DATA_DIRS/*/applications`, so
/// without this it would miss the snap and flatpak dirs.
fn gtk_data_dirs(current: Option<&str>, app_dirs: &[PathBuf]) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut push = |p: &str| {
        if !p.is_empty() && !parts.iter().any(|x| x == p) {
            parts.push(p.to_string());
        }
    };
    match current {
        Some(c) => {
            for p in c.split(':') {
                push(p.trim());
            }
        }
        None => {
            push("/usr/local/share");
            push("/usr/share");
        }
    }
    for d in app_dirs {
        if d.file_name().is_some_and(|n| n == "applications") && let Some(parent) = d.parent() {
            push(&parent.to_string_lossy());
        }
    }
    parts.join(":")
}

/// Run `program args` and wait for it: the launcher exits once the app has
/// started; wait at most 5 s, then kill. A non-zero exit is an error
/// carrying the launcher's stderr.
///
/// The launcher's stderr goes to a fresh 0600 temp file, not a pipe: the
/// app the launcher starts inherits the descriptor, so a pipe would only
/// reach EOF when that app exits, and reading it would block for the app's
/// whole lifetime (the agent hangs).
fn run_waited(program: &str, args: &[&str], data_dirs: Option<&str>) -> Result<(), SpawnFail> {
    let (err_file, err_path) = open_stderr_file()
        .map_err(|e| SpawnFail::Other(anyhow::anyhow!("could not create launcher stderr file: {e}")))?;
    let _cleanup = TempFileErr(err_path.clone());
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(err_file));
    if let Some(dirs) = data_dirs {
        cmd.env("XDG_DATA_DIRS", dirs);
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(SpawnFail::Missing),
        Err(e) => return Err(SpawnFail::Other(anyhow::anyhow!("could not run {program}: {e}"))),
    };
    let deadline = Instant::now() + LAUNCH_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(SpawnFail::Other(anyhow::anyhow!(
                        "{program} {} did not exit within 5 s; killed",
                        args.join(" ")
                    )));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => return Err(SpawnFail::Other(anyhow::anyhow!("{program}: {e}"))),
        }
    };
    if !status.success() {
        let detail = std::fs::read_to_string(&err_path).unwrap_or_default();
        let detail = detail.trim();
        if detail.is_empty() {
            return Err(SpawnFail::Other(anyhow::anyhow!(
                "{program} {} failed: {status}",
                args.join(" ")
            )));
        }
        return Err(SpawnFail::Other(anyhow::anyhow!(
            "{program} {} failed: {detail}",
            args.join(" ")
        )));
    }
    Ok(())
}

/// An id starting with `-` would be parsed as an option by gtk-launch (and
/// exit 0 without launching); refuse it instead.
fn refuse_dashed_id(id: &str) -> Result<()> {
    if id.starts_with('-') {
        anyhow::bail!("cannot launch desktop entry {id:?}: the id starts with \"-\"");
    }
    Ok(())
}

/// The launcher programs that can start a desktop entry.
enum Launcher {
    GtkLaunch,
    Gio,
}

/// The arguments for a launcher: gtk-launch takes the desktop entry id;
/// gio takes the `launch` subcommand and the desktop file path. Both take
/// an optional URL after that.
fn launcher_args(launcher: Launcher, entry_id: &str, entry_path: &str, url: Option<&str>) -> Vec<String> {
    let mut args: Vec<String> = match launcher {
        Launcher::GtkLaunch => vec![entry_id.to_owned()],
        Launcher::Gio => vec!["launch".to_owned(), entry_path.to_owned()],
    };
    if let Some(u) = url {
        args.push(u.to_owned());
    }
    args
}

/// Launch a desktop entry (and optionally a URL) with gtk-launch, falling
/// back to `gio launch <desktop file path>` when gtk-launch (libgtk-3-bin)
/// is not installed, and erroring when neither is.
fn launch_entry(entry: &DesktopEntry, url: Option<&str>, app_dirs: &[PathBuf]) -> Result<()> {
    refuse_dashed_id(&entry.id)?;
    let current = std::env::var_os("XDG_DATA_DIRS").map(|v| v.to_string_lossy().into_owned());
    let data_dirs = gtk_data_dirs(current.as_deref(), app_dirs);
    let entry_path = entry.path.to_string_lossy().into_owned();
    let la_args = launcher_args(Launcher::GtkLaunch, &entry.id, &entry_path, url);
    let la_refs: Vec<&str> = la_args.iter().map(|s| s.as_str()).collect();
    match run_waited("gtk-launch", &la_refs, Some(&data_dirs)) {
        Ok(()) => Ok(()),
        Err(SpawnFail::Missing) => {
            let gio_args = launcher_args(Launcher::Gio, &entry.id, &entry_path, url);
            let gio_refs: Vec<&str> = gio_args.iter().map(|s| s.as_str()).collect();
            match run_waited("gio", &gio_refs, Some(&data_dirs)) {
                Ok(()) => Ok(()),
                Err(SpawnFail::Missing) => anyhow::bail!(
                    "cannot launch apps: neither gtk-launch (libgtk-3-bin) nor gio (libglib2.0-bin) is installed"
                ),
                Err(SpawnFail::Other(e)) => Err(e),
            }
        }
        Err(SpawnFail::Other(e)) => Err(e),
    }
}

/// Whether a program called `bin` is an executable regular file in one of
/// the dirs of the given `$PATH` value.
fn on_path_in(bin: &str, path_value: &std::ffi::OsStr) -> bool {
    std::env::split_paths(path_value).any(|p| is_executable_file(&p.join(bin)))
}

fn on_path(bin: &str) -> bool {
    match std::env::var_os("PATH") {
        Some(paths) => on_path_in(bin, &paths),
        None => false,
    }
}

/// Open an app by name: desktop-entry lookup first, then a program called
/// the same name on `$PATH`. A "not installed" error is returned to the
/// caller, which passes it to the model.
pub(super) fn open_app(name: &str) -> Result<()> {
    let dirs = application_dirs();
    if let Some(entry) = find_app(name, &dirs) {
        log::debug!("open_app {name:?}: desktop entry {} at {}", entry.id, entry.path.display());
        return launch_entry(&entry, None, &dirs);
    }
    let bin = name.to_lowercase().replace(' ', "-");
    if on_path(&bin) {
        spawn_path_program(&bin)?;
        return Ok(());
    }
    anyhow::bail!("no application named {name:?} is installed");
}

/// Spawn a `$PATH` program detached (stdout/stderr null) and give it 500 ms
/// to fail fast: a non-zero exit within that window is an error carrying
/// the status; still running (or exited 0) is a launch.
fn spawn_path_program(bin: &str) -> Result<()> {
    let mut child = Command::new(bin)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| anyhow::anyhow!("could not run {bin}: {e}"))?;
    let deadline = Instant::now() + Duration::from_millis(500);
    loop {
        match child.try_wait() {
            Ok(Some(st)) => {
                if st.success() {
                    return Ok(());
                }
                anyhow::bail!("{bin} exited immediately: {st}");
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(e) => return Err(e.into()),
        }
    }
}

/// Whether a URL is a web page (http or https scheme).
fn is_web_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

/// Open a URL in a named browser through its desktop entry. No silent
/// fallback to the default browser: the model asked for this one. When the
/// browser is not installed, the error lists the installed ones.
pub(super) fn open_url_in(url: &str, browser: &str) -> Result<()> {
    if !is_web_url(url) {
        // mailto: and other non-web schemes have no browser desktop entry
        // (the caller passes "Mail", which is not an app on Linux);
        // xdg-open picks the right handler for the scheme instead.
        return super::open_target(url);
    }
    let dirs = application_dirs();
    let entries = scan(&dirs);
    match find_in(&entries, browser) {
        Some(entry) => launch_entry(&entry, Some(url), &dirs),
        None => {
            let hints = browser_hints(&entries);
            if hints.is_empty() {
                anyhow::bail!("no browser named {browser:?} is installed");
            }
            anyhow::bail!(
                "no browser named {browser:?} is installed; installed browsers: {}",
                hints.join(", ")
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A temp dir, removed when dropped.
    struct TmpDir(PathBuf);

    impl Drop for TmpDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn temp_root(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "osk-linux-apps-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A temp root with two application dirs (`a`, `b`) holding desktop
    /// files, removed when the fixture is dropped.
    struct Fixture {
        _tmp: TmpDir,
        a: PathBuf,
        b: PathBuf,
    }

    fn write(dir: &Path, name: &str, text: &str) {
        std::fs::write(dir.join(name), text).unwrap();
    }

    fn fixture() -> Fixture {
        let tmp = TmpDir(temp_root("f1"));
        let a = tmp.0.join("a");
        let b = tmp.0.join("b");
        std::fs::create_dir_all(a.join("kde")).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        // Snap-style id, matched by name and by the id's last part.
        write(&a, "firefox_firefox.desktop",
            "[Desktop Entry]\nType=Application\nName=Firefox\nExec=/snap/bin/firefox %u\n");
        // Id and display name differ.
        write(&a, "org.gnome.Nautilus.desktop",
            "[Desktop Entry]\nType=Application\nName=Files\nExec=nautilus --new-window %U\n");
        write(&a, "hiddenapp.desktop",
            "[Desktop Entry]\nType=Application\nName=HiddenApp\nExec=hiddenapp\nNoDisplay=true\n");
        write(&a, "linkapp.desktop",
            "[Desktop Entry]\nType=Link\nName=LinkApp\nURL=https://example.com\n");
        // A localized Name before the plain one.
        write(&a, "localized.desktop",
            "[Desktop Entry]\nType=Application\nName[de]=Datei\nName=Localized\nExec=localizedapp\n");
        // Subdirectory entry: id is the relative path with / as -.
        write(&a, "kde/okular.desktop",
            "[Desktop Entry]\nType=Application\nName=Okular\nExec=okular %U\n");
        // Id unrelated to the program it runs.
        write(&a, "mystery.desktop",
            "[Desktop Entry]\nType=Application\nName=Mystery\nExec=/opt/thing/bin/thing %U\n");
        write(&a, "envapp.desktop",
            "[Desktop Entry]\nType=Application\nName=Envprog\nExec=env FOO=1 prog\n");
        write(&a, "dashapp.desktop",
            "[Desktop Entry]\nType=Application\nName=Dashapp\nExec=/usr/bin/dash-app\n");
        // The same id in a second dir: the first dir must win.
        write(&b, "firefox_firefox.desktop",
            "[Desktop Entry]\nType=Application\nName=Firefox\nExec=/usr/bin/firefox\n");
        Fixture { _tmp: tmp, a, b }
    }

    fn fixture2() -> Fixture {
        let tmp = TmpDir(temp_root("f2"));
        let a = tmp.0.join("a");
        let b = tmp.0.join("b");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        // Hidden in the higher dir: masks the same id in the lower dir,
        // and is itself removed.
        write(&a, "blocked.desktop",
            "[Desktop Entry]\nType=Application\nName=BlockedApp\nExec=blockedapp\nHidden=true\n");
        write(&b, "blocked.desktop",
            "[Desktop Entry]\nType=Application\nName=BlockedApp2\nExec=blockedapp2\n");
        // NoDisplay: launchable, matched by id only.
        write(&a, "stealth.desktop",
            "[Desktop Entry]\nType=Application\nName=StealthApp\nExec=/usr/bin/stealthprog\nNoDisplay=true\n");
        // TryExec missing / present (absolute path and bare name).
        write(&a, "term1.desktop",
            "[Desktop Entry]\nType=Application\nName=Terminal\nExec=term-one\nTryExec=/nonexistent/osk-no-such-prog\n");
        write(&a, "term2.desktop",
            "[Desktop Entry]\nType=Application\nName=Terminal\nExec=term-two\n");
        write(&a, "trygone.desktop",
            "[Desktop Entry]\nType=Application\nName=TryGone\nExec=trygone\nTryExec=/nonexistent/osk-no-such-prog2\n");
        write(&a, "tryhere.desktop",
            "[Desktop Entry]\nType=Application\nName=TryHere\nExec=tryhere\nTryExec=/bin/sh\n");
        write(&a, "tryname.desktop",
            "[Desktop Entry]\nType=Application\nName=TryName\nExec=tryname\nTryExec=sh\n");
        // OnlyShowIn / NotShowIn.
        write(&a, "kdeonly.desktop",
            "[Desktop Entry]\nType=Application\nName=KdeOnly\nExec=kdeonly\nOnlyShowIn=KDE\n");
        write(&a, "hyprland-not.desktop",
            "[Desktop Entry]\nType=Application\nName=HyprNo\nExec=hyprno\nNotShowIn=Hyprland\n");
        // Word matching: the model says "Chrome" for "Google Chrome".
        write(&a, "google-chrome.desktop",
            "[Desktop Entry]\nType=Application\nName=Google Chrome\nExec=/usr/bin/google-chrome-stable\nCategories=Network;WebBrowser\n");
        // Only a lowercase `.desktop` extension counts.
        write(&a, "upper.DESKTOP",
            "[Desktop Entry]\nType=Application\nName=UpperApp\nExec=upperapp\n");
        Fixture { _tmp: tmp, a, b }
    }

    #[test]
    fn finds_apps_by_name_id_and_program() {
        let f = fixture();
        let dirs = vec![f.a.clone(), f.b.clone()];
        // (a) by display name, case-insensitive and trimmed; first dir wins.
        let e = find_app("Firefox", &dirs).unwrap();
        assert_eq!(e.id, "firefox_firefox");
        assert_eq!(e.name, "Firefox");
        assert_eq!(e.exec, "/snap/bin/firefox %u");
        assert_eq!(e.path, f.a.join("firefox_firefox.desktop"));
        assert!(find_app("firefox", &dirs).is_some());
        assert!(find_app("  FILES  ", &dirs).is_some());
        assert_eq!(find_app("Files", &dirs).unwrap().id, "org.gnome.Nautilus");
        // (b) by id, or the last dot/underscore part of the id.
        assert_eq!(find_app("nautilus", &dirs).unwrap().id, "org.gnome.Nautilus");
        assert_eq!(find_app("org.gnome.Nautilus", &dirs).unwrap().id, "org.gnome.Nautilus");
        assert_eq!(find_app("firefox_firefox", &dirs).unwrap().id, "firefox_firefox");
        // A NoDisplay entry stays launchable and is found by its id (here
        // the wanted name equals the id, case-insensitively); non-Application
        // entries are not offered at all.
        assert_eq!(find_app("HiddenApp", &dirs).unwrap().id, "hiddenapp");
        assert!(find_app("LinkApp", &dirs).is_none());
        // Only the unlocalized Name= is used.
        assert!(find_app("Datei", &dirs).is_none());
        assert_eq!(find_app("Localized", &dirs).unwrap().name, "Localized");
        // Subdirectory entry.
        assert_eq!(find_app("kde-okular", &dirs).unwrap().id, "kde-okular");
        assert_eq!(find_app("Okular", &dirs).unwrap().id, "kde-okular");
        // Unknown.
        assert!(find_app("Nope", &dirs).is_none());
    }

    #[test]
    fn hidden_in_higher_dir_masks_and_is_removed() {
        let f = fixture2();
        let entries = scan_with(&[f.a.clone(), f.b.clone()], &[]);
        assert!(entries.iter().all(|e| e.id != "blocked"));
        assert!(find_in(&entries, "BlockedApp").is_none());
        assert!(find_in(&entries, "BlockedApp2").is_none());
        assert!(find_in(&entries, "blocked").is_none());
    }

    #[test]
    fn nodisplay_matches_by_id_only() {
        let f = fixture2();
        let entries = scan_with(std::slice::from_ref(&f.a), &[]);
        assert!(find_in(&entries, "StealthApp").is_none());
        assert!(find_in(&entries, "stealthprog").is_none());
        assert_eq!(find_in(&entries, "stealth").unwrap().id, "stealth");
    }

    #[test]
    fn tryexec_filters() {
        let f = fixture2();
        let entries = scan_with(std::slice::from_ref(&f.a), &[]);
        assert!(find_in(&entries, "TryGone").is_none());
        assert_eq!(find_in(&entries, "TryHere").unwrap().id, "tryhere");
        assert_eq!(find_in(&entries, "TryName").unwrap().id, "tryname");
        // Two entries named Terminal: the one with the missing TryExec is
        // out, so the other wins.
        assert_eq!(find_in(&entries, "Terminal").unwrap().id, "term2");
    }

    #[test]
    fn show_in_filters() {
        let f = fixture2();
        let dirs = [f.a.clone()];
        // XDG_CURRENT_DESKTOP=Hyprland: OnlyShowIn=KDE and NotShowIn=Hyprland
        // are both out.
        let entries = scan_with(&dirs, &["hyprland".to_string()]);
        assert!(find_in(&entries, "KdeOnly").is_none());
        assert!(find_in(&entries, "HyprNo").is_none());
        // A KDE session: both stay.
        let entries = scan_with(&dirs, &["kde".to_string()]);
        assert_eq!(find_in(&entries, "KdeOnly").unwrap().id, "kdeonly");
        assert_eq!(find_in(&entries, "HyprNo").unwrap().id, "hyprland-not");
        // XDG_CURRENT_DESKTOP unset: both keys are ignored.
        let entries = scan_with(&dirs, &[]);
        assert_eq!(find_in(&entries, "KdeOnly").unwrap().id, "kdeonly");
        assert_eq!(find_in(&entries, "HyprNo").unwrap().id, "hyprland-not");
    }

    #[test]
    fn word_matching() {
        let f = fixture2();
        let entries = scan_with(&[f.a.clone(), f.b.clone()], &[]);
        // (d): "Chrome" is a whole word of "Google Chrome" / google-chrome.
        assert_eq!(find_in(&entries, "Chrome").unwrap().id, "google-chrome");
        assert_eq!(find_in(&entries, "google chrome").unwrap().id, "google-chrome");
        // A file that is not lowercase `.desktop` is not a desktop entry.
        assert!(find_in(&entries, "UpperApp").is_none());
    }

    #[test]
    fn word_matching_prefers_fewest_extra_words() {
        let tmp = TmpDir(temp_root("words"));
        // Sorts first, but has two extra words.
        write(&tmp.0, "a-goog.desktop",
            "[Desktop Entry]\nType=Application\nName=Google Chrome Browser\nExec=googchrome\n");
        // Sorts last, but only one extra word.
        write(&tmp.0, "z-chrome.desktop",
            "[Desktop Entry]\nType=Application\nName=Chrome Beta\nExec=chromebeta\n");
        let entries = scan_with(std::slice::from_ref(&tmp.0), &[]);
        assert_eq!(find_in(&entries, "Chrome").unwrap().id, "z-chrome");
    }

    #[test]
    fn exec_program_parsing() {
        assert_eq!(exec_program("/snap/bin/firefox %u").as_deref(), Some("firefox"));
        assert_eq!(exec_program("nautilus --new-window %U").as_deref(), Some("nautilus"));
        assert_eq!(exec_program("env FOO=1 prog").as_deref(), Some("prog"));
        assert_eq!(exec_program("env -i FOO=1 prog").as_deref(), Some("prog"));
        // Quoted and backslash-escaped paths with spaces.
        assert_eq!(exec_program("\"/opt/My App/run\" %u").as_deref(), Some("run"));
        assert_eq!(exec_program("/opt/My\\ App/run %u").as_deref(), Some("run"));
        assert!(exec_program("").is_none());
        assert!(exec_program("env FOO=1").is_none());
    }

    #[test]
    fn finds_by_exec_program_name() {
        let f = fixture();
        let dirs = vec![f.a.clone(), f.b.clone()];
        // (c) the program the Exec line runs, by file name.
        assert_eq!(find_app("thing", &dirs).unwrap().id, "mystery");
        assert_eq!(find_app("prog", &dirs).unwrap().id, "envapp");
        // A name with spaces also matches a dashed program name.
        assert_eq!(find_app("dash app", &dirs).unwrap().id, "dashapp");
    }

    #[test]
    fn browser_hints_list_webbrowser_entries_only() {
        let tmp = TmpDir(temp_root("hints"));
        for i in 0..7 {
            write(&tmp.0, &format!("b{i}.desktop"),
                &format!("[Desktop Entry]\nType=Application\nName=Brow {i}\nExec=brow{i}\nCategories=Network;WebBrowser\n"));
        }
        write(&tmp.0, "util.desktop",
            "[Desktop Entry]\nType=Application\nName=Util One\nExec=util\nCategories=Utility\n");
        let entries = scan_with(std::slice::from_ref(&tmp.0), &[]);
        // WebBrowser only, at most 6, in file order.
        assert_eq!(browser_hints(&entries), ["Brow 0", "Brow 1", "Brow 2", "Brow 3", "Brow 4", "Brow 5"]);
    }

    #[test]
    fn is_web_url_check() {
        assert!(is_web_url("https://example.com"));
        assert!(is_web_url("http://example.com/x"));
        assert!(is_web_url("HTTPS://Example.COM"));
        assert!(!is_web_url("mailto:a@b.com?subject=hi"));
        assert!(!is_web_url("file:///tmp/x"));
        assert!(!is_web_url("example.com"));
        assert!(!is_web_url(""));
    }

    #[test]
    fn gtk_data_dirs_building() {
        let app_dirs = vec![
            PathBuf::from("/home/u/.local/share/applications"),
            PathBuf::from("/usr/local/share/applications"),
            PathBuf::from("/usr/share/applications"),
            PathBuf::from("/var/lib/snapd/desktop/applications"),
            PathBuf::from("/var/lib/flatpak/exports/share/applications"),
        ];
        // Current entries first, then the parents of the application dirs,
        // no duplicates (/usr/share is already in the current value).
        assert_eq!(
            gtk_data_dirs(Some("/opt/extra:/usr/share"), &app_dirs),
            "/opt/extra:/usr/share:/home/u/.local/share:/usr/local/share:\
             /var/lib/snapd/desktop:/var/lib/flatpak/exports/share"
        );
        // Unset current value: the defaults stand in for it.
        assert_eq!(
            gtk_data_dirs(None, &[PathBuf::from("/snap/applications")]),
            "/usr/local/share:/usr/share:/snap"
        );
    }

    #[test]
    fn stderr_file_is_0600_and_create_new_refuses_existing() {
        let tmp = TmpDir(temp_root("stderr"));
        use std::os::unix::fs::PermissionsExt;
        let path = tmp.0.join("launch.err");
        drop(create_new_0600(&path).unwrap());
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        // create_new refuses an existing path ...
        assert_eq!(create_new_0600(&path).unwrap_err().kind(), std::io::ErrorKind::AlreadyExists);
        // ... and a dangling symlink.
        let link = tmp.0.join("link.err");
        std::os::unix::fs::symlink("/nonexistent/osk-target", &link).unwrap();
        assert_eq!(create_new_0600(&link).unwrap_err().kind(), std::io::ErrorKind::AlreadyExists);
    }

    #[test]
    fn on_path_requires_executable() {
        let tmp = TmpDir(temp_root("path"));
        use std::os::unix::fs::PermissionsExt;
        let prog = tmp.0.join("osk-prog");
        std::fs::write(&prog, "#!/bin/sh\n").unwrap();
        // A regular file that is not executable: not on the path.
        assert!(!on_path_in("osk-prog", tmp.0.as_os_str()));
        std::fs::set_permissions(&prog, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(on_path_in("osk-prog", tmp.0.as_os_str()));
        assert!(!on_path_in("osk-missing", tmp.0.as_os_str()));
    }

    #[test]
    fn dashed_id_is_refused() {
        assert!(refuse_dashed_id("-firefox").is_err());
        assert!(refuse_dashed_id("firefox").is_ok());
        assert!(refuse_dashed_id("").is_ok());
    }

    #[test]
    fn launcher_args_building() {
        // gtk-launch: the id, then the url.
        assert_eq!(
            launcher_args(Launcher::GtkLaunch, "firefox_firefox", "/a/firefox_firefox.desktop", None),
            ["firefox_firefox"]
        );
        assert_eq!(
            launcher_args(Launcher::GtkLaunch, "firefox_firefox", "/a/firefox_firefox.desktop", Some("https://x.dev")),
            ["firefox_firefox", "https://x.dev"]
        );
        // gio: the launch subcommand and the file path, then the url.
        assert_eq!(
            launcher_args(Launcher::Gio, "firefox_firefox", "/a/firefox_firefox.desktop", None),
            ["launch", "/a/firefox_firefox.desktop"]
        );
        assert_eq!(
            launcher_args(Launcher::Gio, "firefox_firefox", "/a/firefox_firefox.desktop", Some("https://x.dev")),
            ["launch", "/a/firefox_firefox.desktop", "https://x.dev"]
        );
    }

    /// Hardware test: resolves real apps and actually launches Calculator
    /// on Hyprland, then closes it. Only run on a real Hyprland session:
    /// `cargo test hardware_resolves_and_launches_real_apps -- --ignored`.
    #[test]
    #[ignore]
    fn hardware_resolves_and_launches_real_apps() {
        if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_none() {
            eprintln!("skipping: HYPRLAND_INSTANCE_SIGNATURE is unset, not a Hyprland session");
            return;
        }
        let dirs = application_dirs();
        let firefox = find_app("Firefox", &dirs).expect("Firefox should resolve");
        assert!(firefox.id.to_lowercase().contains("firefox"), "got id {}", firefox.id);
        let files = find_app("Files", &dirs).expect("Files should resolve");
        assert!(files.id.to_lowercase().contains("nautilus"), "got id {}", files.id);
        let calc = find_app("Calculator", &dirs).expect("Calculator should resolve");
        assert!(calc.id.to_lowercase().contains("calculator"), "got id {}", calc.id);
        open_app("Calculator").expect("open_app(Calculator) should succeed");
        // Wait up to 5 s for a Hyprland client whose class contains
        // "calculator", then close it by its exact class.
        let mut class: Option<String> = None;
        let deadline = Instant::now() + Duration::from_secs(5);
        while class.is_none() && Instant::now() < deadline {
            let clients: Vec<serde_json::Value> = Command::new("hyprctl")
                .args(["clients", "-j"])
                .output()
                .ok()
                .and_then(|o| serde_json::from_slice::<serde_json::Value>(&o.stdout).ok())
                .and_then(|v| v.as_array().cloned())
                .unwrap_or_default();
            for c in &clients {
                let cls = c.get("class").and_then(|v| v.as_str()).unwrap_or("");
                if cls.to_lowercase().contains("calculator") {
                    class = Some(cls.to_string());
                    break;
                }
            }
            if class.is_none() {
                std::thread::sleep(Duration::from_millis(250));
            }
        }
        let class = class.expect("no Hyprland client with 'calculator' in its class within 5 s");
        let st = Command::new("hyprctl")
            .args(["dispatch", &format!("closewindow class:{class}")])
            .status()
            .expect("hyprctl dispatch closewindow should run");
        assert!(st.success(), "hyprctl closewindow class:{class} failed");
    }
}