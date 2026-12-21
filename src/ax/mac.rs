use super::actionable;
use super::tree::Tree;
use std::ffi::{CStr, CString, c_char, c_void};
use std::time::Duration;

type CFTypeRef = *const c_void;

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct CGPoint {
    x: f64,
    y: f64,
}
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct CGSize {
    w: f64,
    h: f64,
}

const UTF8: u32 = 0x0800_0100;
const AX_POINT: u32 = 1;
const AX_SIZE: u32 = 2;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn AXUIElementCreateSystemWide() -> CFTypeRef;
    fn AXUIElementCreateApplication(pid: i32) -> CFTypeRef;
    fn AXUIElementCopyElementAtPosition(e: CFTypeRef, x: f32, y: f32, out: *mut CFTypeRef) -> i32;
    fn AXUIElementCopyAttributeValue(e: CFTypeRef, attr: CFTypeRef, out: *mut CFTypeRef) -> i32;
    fn AXUIElementSetAttributeValue(e: CFTypeRef, attr: CFTypeRef, v: CFTypeRef) -> i32;
    fn AXUIElementGetPid(e: CFTypeRef, pid: *mut i32) -> i32;
    fn AXUIElementSetMessagingTimeout(e: CFTypeRef, secs: f32) -> i32;
    fn AXUIElementPerformAction(e: CFTypeRef, action: CFTypeRef) -> i32;
    fn AXUIElementCopyActionNames(e: CFTypeRef, out: *mut CFTypeRef) -> i32;
    fn AXValueGetValue(v: CFTypeRef, kind: u32, out: *mut c_void) -> bool;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFBooleanTrue: CFTypeRef;
    fn CFRelease(r: CFTypeRef);
    fn CFRetain(r: CFTypeRef) -> CFTypeRef;
    fn CFGetTypeID(r: CFTypeRef) -> usize;
    fn CFStringGetTypeID() -> usize;
    fn CFArrayGetTypeID() -> usize;
    fn CFStringCreateWithCString(alloc: CFTypeRef, s: *const c_char, enc: u32) -> CFTypeRef;
    fn CFStringGetCString(s: CFTypeRef, buf: *mut c_char, len: isize, enc: u32) -> bool;
    fn CFArrayGetCount(a: CFTypeRef) -> isize;
    fn CFArrayGetValueAtIndex(a: CFTypeRef, i: isize) -> CFTypeRef;
}

/// An owned Core Foundation reference, released on drop.
pub struct Owned(CFTypeRef);
impl Drop for Owned {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) }
        }
    }
}

fn retained(r: CFTypeRef) -> Owned {
    Owned(unsafe { CFRetain(r) })
}

fn cfstr(s: &str) -> Owned {
    let c = CString::new(s).unwrap_or_default();
    Owned(unsafe { CFStringCreateWithCString(std::ptr::null(), c.as_ptr(), UTF8) })
}

fn string_of(r: CFTypeRef) -> Option<String> {
    if r.is_null() || unsafe { CFGetTypeID(r) != CFStringGetTypeID() } {
        return None;
    }
    let mut buf = vec![0 as c_char; 2048];
    if !unsafe { CFStringGetCString(r, buf.as_mut_ptr(), buf.len() as isize, UTF8) } {
        return None;
    }
    Some(unsafe { CStr::from_ptr(buf.as_ptr()) }.to_string_lossy().into_owned())
}

fn attr(e: CFTypeRef, name: &str) -> Option<Owned> {
    let key = cfstr(name);
    let mut out: CFTypeRef = std::ptr::null();
    let err = unsafe { AXUIElementCopyAttributeValue(e, key.0, &mut out) };
    (err == 0 && !out.is_null()).then_some(Owned(out))
}

fn attr_string(e: CFTypeRef, name: &str) -> Option<String> {
    attr(e, name)
        .and_then(|v| string_of(v.0))
        .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|s| !s.is_empty())
}

fn children(e: CFTypeRef) -> Vec<Owned> {
    let Some(kids) = attr(e, "AXChildren") else { return Vec::new() };
    if unsafe { CFGetTypeID(kids.0) != CFArrayGetTypeID() } {
        return Vec::new();
    }
    let n = unsafe { CFArrayGetCount(kids.0) }.min(500);
    (0..n)
        .map(|i| unsafe { CFArrayGetValueAtIndex(kids.0, i) })
        .filter(|k| !k.is_null())
        .map(retained)
        .collect()
}

fn frame(e: CFTypeRef) -> Option<(f64, f64, f64, f64)> {
    let pos = attr(e, "AXPosition")?;
    let size = attr(e, "AXSize")?;
    let mut p = CGPoint::default();
    let mut s = CGSize::default();
    let ok = unsafe {
        AXValueGetValue(pos.0, AX_POINT, &mut p as *mut CGPoint as *mut c_void)
            && AXValueGetValue(size.0, AX_SIZE, &mut s as *mut CGSize as *mut c_void)
    };
    ok.then_some((p.x, p.y, s.w, s.h))
}

fn label(e: CFTypeRef, role: &str) -> String {
    // A field's value is what was typed, not its name.
    let value = if matches!(role, "AXTextField" | "AXTextArea" | "AXComboBox" | "AXSearchField") {
        "AXPlaceholderValue"
    } else {
        "AXValue"
    };
    for n in ["AXTitle", "AXDescription", value, "AXHelp"] {
        if let Some(s) = attr_string(e, n) {
            return crate::tools::ellipsize(&s, 80);
        }
    }
    // A web button often names itself only through its text inside.
    if actionable(role) {
        for k in children(e).iter().take(4) {
            for a in ["AXValue", "AXTitle", "AXDescription"] {
                if let Some(s) = attr_string(k.0, a) {
                    return crate::tools::ellipsize(&s, 80);
                }
            }
        }
    }
    String::new()
}

/// Chromium browsers (Chrome, Brave, Arc, Comet, Edge) build the tree
/// of a web page only when an assistive app asks for it. Returns
/// whether this is the first time we asked this app.
fn wake(pid: i32) -> bool {
    use std::collections::HashSet;
    use std::sync::Mutex;
    static WOKEN: Mutex<Option<HashSet<i32>>> = Mutex::new(None);
    let mut w = WOKEN.lock().unwrap_or_else(|e| e.into_inner());
    if !w.get_or_insert_with(HashSet::new).insert(pid) {
        return false;
    }
    let app = Owned(unsafe { AXUIElementCreateApplication(pid) });
    let key = cfstr("AXManualAccessibility");
    unsafe { AXUIElementSetAttributeValue(app.0, key.0, kCFBooleanTrue) };
    true
}

pub fn trusted() -> bool {
    unsafe { AXIsProcessTrusted() }
}

fn raw_at(x: f64, y: f64) -> Option<Owned> {
    let sys = Owned(unsafe { AXUIElementCreateSystemWide() });
    unsafe { AXUIElementSetMessagingTimeout(sys.0, 0.25) };
    let mut out: CFTypeRef = std::ptr::null();
    let err = unsafe { AXUIElementCopyElementAtPosition(sys.0, x as f32, y as f32, &mut out) };
    (err == 0 && !out.is_null()).then_some(Owned(out))
}

/// The deepest element at the point, waking a browser's page tree the
/// first time.
fn hit(x: f64, y: f64) -> Option<Owned> {
    let h = raw_at(x, y)?;
    let mut pid = 0;
    if unsafe { AXUIElementGetPid(h.0, &mut pid) } == 0 && pid > 0 && wake(pid) {
        // The page's tree is built on request: look again.
        std::thread::sleep(Duration::from_millis(150));
        return raw_at(x, y).or(Some(h));
    }
    Some(h)
}

fn actions(e: CFTypeRef) -> Vec<String> {
    let mut out: CFTypeRef = std::ptr::null();
    if unsafe { AXUIElementCopyActionNames(e, &mut out) } != 0 || out.is_null() {
        return Vec::new();
    }
    let list = Owned(out);
    if unsafe { CFGetTypeID(list.0) != CFArrayGetTypeID() } {
        return Vec::new();
    }
    let n = unsafe { CFArrayGetCount(list.0) }.min(32);
    (0..n).filter_map(|i| string_of(unsafe { CFArrayGetValueAtIndex(list.0, i) })).collect()
}

/// The window under `at` (screen points), or the front app's.
fn window_at(at: Option<(f64, f64)>) -> Option<Owned> {
    if let Some(p) = at
        && let Some(w) = hit(p.0, p.1).and_then(|h| attr(h.0, "AXWindow").or_else(|| attr(h.0, "AXTopLevelUIElement")))
    {
        return Some(w);
    }
    front_window()
}

/// "App | window title" of the window under `at` (a click's point), else
/// the front app's: what was in front (VS Code) is not always what is
/// being clicked (Chrome beside it).
pub fn screen_key(at: Option<(f64, f64)>) -> Option<String> {
    if let Some(w) = at.and_then(|p| window_at(Some(p))) {
        let app = attr(w.0, "AXParent");
        let name = app.and_then(|a| attr_string(a.0, "AXTitle")).unwrap_or_default();
        let title = attr_string(w.0, "AXTitle").unwrap_or_default();
        return Some(format!("{name} | {title}"));
    }
    let sys = Owned(unsafe { AXUIElementCreateSystemWide() });
    let app = attr(sys.0, "AXFocusedApplication")?;
    let name = attr_string(app.0, "AXTitle").unwrap_or_default();
    let win = attr(app.0, "AXFocusedWindow").or_else(|| attr(app.0, "AXMainWindow"));
    let title = win.and_then(|w| attr_string(w.0, "AXTitle")).unwrap_or_default();
    Some(format!("{name} | {title}"))
}

fn front_window() -> Option<Owned> {
    let sys = Owned(unsafe { AXUIElementCreateSystemWide() });
    let app = attr(sys.0, "AXFocusedApplication")?;
    let mut pid = 0;
    if unsafe { AXUIElementGetPid(app.0, &mut pid) } == 0 && pid > 0 && wake(pid) {
        std::thread::sleep(Duration::from_millis(150));
    }
    attr(app.0, "AXFocusedWindow").or_else(|| attr(app.0, "AXMainWindow"))
}

pub struct Mac;

impl Tree for Mac {
    type Node = Owned;

    fn hit(&self, x: f64, y: f64) -> Option<Owned> {
        hit(x, y)
    }

    fn parent(&self, n: &Owned) -> Option<Owned> {
        attr(n.0, "AXParent")
    }

    fn children(&self, n: &Owned) -> Vec<Owned> {
        children(n.0)
    }

    fn role(&self, n: &Owned) -> String {
        attr_string(n.0, "AXRole").unwrap_or_default()
    }

    fn frame(&self, n: &Owned) -> Option<(f64, f64, f64, f64)> {
        frame(n.0)
    }

    fn label(&self, n: &Owned, role: &str) -> String {
        label(n.0, role)
    }

    fn press(&self, n: &Owned) -> Result<(), &'static str> {
        if !actions(n.0).iter().any(|a| a == "AXPress") {
            return Err("it has no press action");
        }
        let name = cfstr("AXPress");
        match unsafe { AXUIElementPerformAction(n.0, name.0) } {
            0 => Ok(()),
            _ => Err("the press was refused"),
        }
    }

    fn window_at(&self, p: (f64, f64)) -> Option<Owned> {
        hit(p.0, p.1).and_then(|h| attr(h.0, "AXWindow").or_else(|| attr(h.0, "AXTopLevelUIElement")))
    }

    fn front_window(&self) -> Option<Owned> {
        front_window()
    }

    fn focused(&self) -> Option<Owned> {
        let sys = Owned(unsafe { AXUIElementCreateSystemWide() });
        unsafe { AXUIElementSetMessagingTimeout(sys.0, 0.25) };
        let app = attr(sys.0, "AXFocusedApplication")?;
        let mut pid = 0;
        if unsafe { AXUIElementGetPid(app.0, &mut pid) } == 0 && pid > 0 && wake(pid) {
            std::thread::sleep(Duration::from_millis(150));
        }
        attr(app.0, "AXFocusedUIElement")
    }

    fn value(&self, n: &Owned) -> Option<String> {
        attr(n.0, "AXValue").and_then(|v| string_of(v.0))
    }

    fn secure(&self, n: &Owned) -> bool {
        attr_string(n.0, "AXSubrole").as_deref() == Some("AXSecureTextField")
    }
}
