//! What is on screen at a point, from the macOS Accessibility API: the
//! button, link or field there, its label and its frame. Used to check a
//! click before and after it happens ("is that really the Polish button?")
//! instead of trusting that any change on screen meant it worked.
//!
//! The matching logic is plain Rust and tested everywhere; the lookups are
//! macOS only and return nothing elsewhere.

/// One element of another app's interface.
#[derive(Debug, Clone, PartialEq)]
pub struct Element {
    /// AXButton, AXLink, AXTextField, ...
    pub role: String,
    /// Its visible name: title, description, or placeholder.
    pub label: String,
    /// Screen points, top-left origin: x, y, width, height.
    pub frame: (f64, f64, f64, f64),
}

impl Element {
    pub fn center(&self) -> (f64, f64) {
        (self.frame.0 + self.frame.2 / 2.0, self.frame.1 + self.frame.3 / 2.0)
    }

    pub fn contains(&self, p: (f64, f64)) -> bool {
        p.0 >= self.frame.0
            && p.0 <= self.frame.0 + self.frame.2
            && p.1 >= self.frame.1
            && p.1 <= self.frame.1 + self.frame.3
    }

    /// "button “Polish”", for the model.
    pub fn describe(&self) -> String {
        if self.role == "AXUnseen" {
            return "nothing that looks like it on the newest frame".into();
        }
        let kind = match self.role.trim_start_matches("AX") {
            "StaticText" => "text",
            "TextField" | "TextArea" => "text box",
            "PopUpButton" => "menu button",
            "MenuItem" => "menu item",
            "CheckBox" => "checkbox",
            "RadioButton" => "option",
            "Button" => "button",
            "Link" => "link",
            "Image" => "image",
            "Tab" => "tab",
            "Cell" | "Row" => "row",
            // Located on the screenshot by the decider model.
            "Found" => "spot found on the screenshot as",
            _ => "element",
        };
        if self.label.is_empty() {
            format!("an unlabelled {kind}")
        } else {
            format!("{kind} \u{201c}{}\u{201d}", self.label)
        }
    }
}

/// Roles a click is meant for. A hit on text inside a button is a hit on
/// the button.
const ACTIONABLE: &[&str] = &[
    "AXButton", "AXLink", "AXMenuItem", "AXMenuBarItem", "AXMenuButton", "AXCheckBox", "AXRadioButton",
    "AXPopUpButton", "AXComboBox", "AXTextField", "AXTextArea", "AXTab", "AXDisclosureTriangle",
    "AXIncrementor", "AXSlider", "AXCell", "AXRow", "AXSearchField", "AXSwitch", "AXToggle",
];

pub fn actionable(role: &str) -> bool {
    ACTIONABLE.contains(&role)
}

/// How long a click that changed nothing marks its spot as dead.
pub const DEAD_FOR: std::time::Duration = std::time::Duration::from_secs(20);

/// Whether two recent clicks that changed nothing landed near `p`.
pub fn dead_spot(spots: &[((i32, i32), std::time::Instant)], p: (i32, i32), now: std::time::Instant) -> bool {
    spots
        .iter()
        .filter(|(q, at)| now.duration_since(*at) < DEAD_FOR && ((q.0 - p.0) as f64).hypot((q.1 - p.1) as f64) <= 24.0)
        .count()
        >= 2
}

/// The card or icon that `caption` is the name under: an actionable
/// element at least 32 pt square, right above it (overlapping or at most
/// 16 pt up), spanning the caption's middle.
pub fn tile_above(caption: &Element, near: &[Element]) -> Option<Element> {
    let (cx, cy) = caption.center();
    let top = caption.frame.1;
    near.iter()
        .filter(|e| actionable(&e.role) && e.frame.2 >= 32.0 && e.frame.3 >= 32.0)
        .filter(|e| cx >= e.frame.0 && cx <= e.frame.0 + e.frame.2 && !e.contains((cx, cy)))
        .map(|e| (top - (e.frame.1 + e.frame.3), e))
        .filter(|(gap, e)| *gap <= 16.0 && *gap >= -e.frame.3 / 2.0)
        .min_by(|a, b| a.0.abs().total_cmp(&b.0.abs()))
        .map(|(_, e)| e.clone())
}

/// Roles whose click is a plain press, safe to do through AXPress. Not
/// fields (they need the caret where the click is), cells, rows, sliders
/// or combo boxes (where the click lands matters).
const PRESSABLE: &[&str] = &[
    "AXButton", "AXLink", "AXMenuItem", "AXMenuBarItem", "AXMenuButton", "AXCheckBox", "AXRadioButton",
    "AXPopUpButton", "AXTab", "AXDisclosureTriangle", "AXSwitch", "AXToggle",
];

pub fn pressable(role: &str) -> bool {
    PRESSABLE.contains(&role)
}

/// Whether two frames are the same element's (a point or two apart).
pub fn same_frame(a: (f64, f64, f64, f64), b: (f64, f64, f64, f64)) -> bool {
    (a.0 - b.0).abs() <= 2.0 && (a.1 - b.1).abs() <= 2.0 && (a.2 - b.2).abs() <= 2.0 && (a.3 - b.3).abs() <= 2.0
}

/// Something a click can be meant for: a control, or a small piece of text
/// or image (a label, an icon). Not a page, window or section, whose name
/// (a page title) says nothing about where the click went.
fn clickable(e: &Element) -> bool {
    actionable(&e.role) || (matches!(e.role.as_str(), "AXStaticText" | "AXImage") && e.frame.2 * e.frame.3 <= 400.0 * 120.0)
}

/// Words that describe the kind of thing, not which one.
const FILLER: &[&str] = &[
    "a", "an", "the", "on", "click", "clicking", "press", "tap", "select", "open", "button", "link", "icon",
    "tab", "menu", "item", "field", "box", "text", "option", "checkbox", "to", "of", "in", "at", "for", "my",
    "it", "this", "that", "and", "then", "into", "inside", "top", "bottom", "left", "right", "new",
];

fn words(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| w.to_lowercase())
        .collect()
}

/// The words that name the target: "Click the Polish button" → ["polish"].
pub fn target_words(target: &str) -> Vec<String> {
    words(target).into_iter().filter(|w| !FILLER.contains(&w.as_str())).collect()
}

/// How well an element's label names the target. A control's label is
/// often a short name and then a description ("see more, visually reveals
/// content which is already detected by screen readers"): its name is the
/// part before the first comma or semicolon.
pub fn label_score(role: &str, label: &str, target: &[String]) -> u32 {
    let s = score(label, target);
    if s > 0 || !actionable(role) {
        return s;
    }
    match label.split([',', ';', '(']).next() {
        Some(name) if name.len() < label.len() => score(name, target),
        _ => 0,
    }
}

/// How well a label names the target: 0 = not at all, higher is better.
pub fn score(label: &str, target: &[String]) -> u32 {
    if target.is_empty() {
        return 0;
    }
    let lw = words(label);
    if lw.is_empty() {
        return 0;
    }
    let has = |t: &String| {
        lw.iter().any(|w| {
            w == t || (t.len() >= 4 && w.starts_with(t.as_str())) || (w.len() >= 4 && t.starts_with(w.as_str()))
        })
    };
    let found = target.iter().filter(|t| has(t)).count();
    if found < target.len() {
        // Most of a long name ("Send email now") is still a match.
        if target.len() >= 3 && found * 3 >= target.len() * 2 {
            return 1;
        }
        return 0;
    }
    // Every target word is there; a label that is just those words wins.
    // A sentence that mentions the word is text, not the control.
    let extra = lw.len().saturating_sub(target.len()) as u32;
    if extra > 4 {
        return 0;
    }
    EXACT - extra
}

/// The score of a label that is exactly the target's words.
const EXACT: u32 = 10;

/// What to do about a click aimed at `p` and meant for `target`, given the
/// element under `p` and labelled elements near it.
#[derive(Debug, Clone, PartialEq)]
pub enum Check {
    /// Nothing to go on (no target named, or no accessibility info here).
    Unknown,
    /// The element under the point is the target.
    Hit(Element),
    /// The point is off; the target is nearby: click its centre instead.
    Moved { to: Element, from: Option<Element> },
    /// Under the point is something else, and nothing near it is named
    /// like the target.
    Wrong { under: Element },
}

/// How far from the aimed point a same-named element may be to move the
/// click there (screen points). Further away is likely a different one.
pub const SNAP: f64 = 160.0;

/// For a click that closes, deletes or leaves something, how far a slip
/// may be fixed. Many such buttons share one name (every tab has a
/// "Close"), and moving onto the wrong one can't be undone.
pub const RISKY_SNAP: f64 = 24.0;

/// Links that only show on keyboard focus ("Skip to main content"): in the
/// accessibility tree, at a place on screen, but not visible there.
pub fn hidden_helper(label: &str) -> bool {
    let l = label.trim().to_lowercase();
    ["skip to ", "skip navigation", "jump to ", "keyboard shortcuts"].iter().any(|p| l.starts_with(p))
}

/// Target words that close, delete or leave something.
pub fn risky(tw: &[String]) -> bool {
    const RISKY: &[&str] =
        &["close", "delete", "remove", "discard", "trash", "quit", "unfollow", "unsubscribe", "leave", "logout", "signout"];
    tw.iter().any(|w| RISKY.contains(&w.as_str())) || (tw.iter().any(|w| w == "sign") && tw.iter().any(|w| w == "out"))
}

/// Target words that only say "the box you type into" ("Search", "search
/// bar"): any text field under the point is that.
fn names_a_field(tw: &[String]) -> bool {
    const FIELD: &[&str] = &["search", "searchbar", "searchbox", "query", "find", "url", "address", "bar", "input", "type", "here"];
    tw.iter().all(|w| FIELD.contains(&w.as_str()))
}

pub fn decide(p: (f64, f64), target: &str, under: Option<Element>, nearby: &[Element]) -> Check {
    let tw = target_words(target);
    if tw.is_empty() {
        return match under {
            Some(e) if !e.label.is_empty() => Check::Hit(e),
            _ => Check::Unknown,
        };
    }
    if let Some(e) = &under
        && clickable(e)
        && label_score(&e.role, &e.label, &tw) > 0
    {
        return Check::Hit(e.clone());
    }
    if let Some(e) = &under
        && takes_text(&e.role)
        && names_a_field(&tw)
    {
        return Check::Hit(e.clone());
    }
    let helpers_ok = hidden_helper(target);
    let snap = if risky(&tw) { RISKY_SNAP } else { SNAP };
    let dist = |e: &Element| {
        if e.contains(p) {
            return 0.0;
        }
        let c = e.center();
        (c.0 - p.0).hypot(c.1 - p.1)
    };
    let scored: Vec<_> = nearby
        .iter()
        .filter(|e| clickable(e) && e.frame.2 >= 4.0 && e.frame.3 >= 4.0)
        // Hidden copies sit off screen (negative or far-out positions).
        .filter(|e| e.frame.0 + e.frame.2 > 0.0 && e.frame.1 + e.frame.3 > 0.0 && e.frame.0 < 20000.0 && e.frame.1 < 20000.0)
        .filter(|e| helpers_ok || !hidden_helper(&e.label))
        .map(|e| (label_score(&e.role, &e.label, &tw), dist(e), e))
        .filter(|(s, _, _)| *s > 0)
        .collect();
    // Close to the aim: the model was a little off. Best name, then nearest.
    let near = scored
        .iter()
        .filter(|(_, d, _)| *d <= snap)
        .max_by(|a, b| a.0.cmp(&b.0).then(b.1.total_cmp(&a.1)));
    // Anywhere in the window: the model's pointing can be hundreds of
    // points off while the name it gives is right. Only to the one element
    // named exactly that: "Show more" far from an aim at "more" is another.
    let anywhere = || {
        if snap < SNAP {
            return None;
        }
        let mut exact = scored.iter().filter(|(s, _, _)| *s == EXACT);
        match (exact.next(), exact.next()) {
            (Some(e), None) => Some(e),
            _ => None,
        }
    };
    if let Some((_, _, e)) = near.or_else(anywhere) {
        return Check::Moved { to: (*e).clone(), from: under };
    }
    match under {
        // An unlabelled or plain-text spot says little: the model may be
        // aiming at an icon the accessibility tree doesn't name.
        Some(e) if actionable(&e.role) && !e.label.is_empty() => Check::Wrong { under: e },
        _ => Check::Unknown,
    }
}

/// Whether an element's centre is on the main display (`size` in points,
/// origin top-left). Only that display is captured and controlled, so an
/// element named like the target but on another display is not the one
/// the model saw.
/// Every control in `elements` whose label matches `target` best, one per
/// control (a link and the text inside it count once), and whether that
/// best match is exact. Several means same-named controls ("View job" on
/// each job card): which one is meant needs the task or the model's aim.
pub fn best_named(target: &str, elements: &[Element]) -> (bool, Vec<Element>) {
    let tw = target_words(target);
    if tw.is_empty() {
        return (false, Vec::new());
    }
    let helpers_ok = hidden_helper(target);
    let scored: Vec<(u32, &Element)> = elements
        .iter()
        .filter(|e| clickable(e) && e.frame.2 >= 4.0 && e.frame.3 >= 4.0)
        .filter(|e| e.frame.0 + e.frame.2 > 0.0 && e.frame.1 + e.frame.3 > 0.0 && e.frame.0 < 20000.0 && e.frame.1 < 20000.0)
        .filter(|e| helpers_ok || !hidden_helper(&e.label))
        .map(|e| (label_score(&e.role, &e.label, &tw), e))
        .filter(|(s, _)| *s > 0)
        .collect();
    let Some(best) = scored.iter().map(|(s, _)| *s).max() else { return (false, Vec::new()) };
    let mut top: Vec<&Element> = scored.into_iter().filter(|(s, _)| *s == best).map(|(_, e)| e).collect();
    // Largest first, so a link is kept and the text inside it dropped.
    top.sort_by(|a, b| (b.frame.2 * b.frame.3).total_cmp(&(a.frame.2 * a.frame.3)));
    let mut kept: Vec<Element> = Vec::new();
    for e in top {
        if !kept.iter().any(|k| k.contains(e.center())) {
            kept.push(e.clone());
        }
    }
    // "the Share button", "the Search field": among same-named controls,
    // the kind the user named, if any is that kind.
    if kept.len() > 1
        && let Some(roles) = role_hint(target)
    {
        let only: Vec<Element> = kept.iter().filter(|e| roles.contains(&e.role.as_str())).cloned().collect();
        if !only.is_empty() {
            kept = only;
        }
    }
    // Reading order: rows (within 8 pt) top to bottom, then left to right.
    kept.sort_by(|a, b| {
        let row = |e: &Element| (e.frame.1 / 8.0).round() as i64;
        row(a).cmp(&row(b)).then(a.frame.0.total_cmp(&b.frame.0))
    });
    (best == EXACT, kept)
}

/// The kinds of control a target's own words name ("button", "link",
/// "field", "tab"…), from freefall's ROLE_WORDS.
pub fn role_hint(target: &str) -> Option<&'static [&'static str]> {
    const TEXT: &[&str] = &["AXTextField", "AXTextArea", "AXSearchField", "AXComboBox"];
    const BUTTON: &[&str] = &["AXButton", "AXMenuButton", "AXPopUpButton"];
    target.split(|c: char| !c.is_alphanumeric()).find_map(|w| match w.to_lowercase().as_str() {
        "field" | "box" | "input" | "textbox" | "searchbox" | "bar" => Some(TEXT),
        "button" => Some(BUTTON),
        "link" => Some(&["AXLink"][..]),
        "checkbox" => Some(&["AXCheckBox"][..]),
        "tab" => Some(&["AXTab", "AXRadioButton"][..]),
        "menu" => Some(&["AXMenuItem", "AXMenuButton", "AXPopUpButton", "AXMenuBarItem"][..]),
        _ => None,
    })
}

/// Same-named controls minus those covered by something else (an open
/// dialog, sheet or menu over the page: "Send" in the dialog, not the one
/// behind it), when at least one is on top; else all of them. From
/// freefall's layers, which put what is on top first.
pub fn uncovered(named: Vec<Element>, on_top: impl Fn(&Element) -> bool) -> Vec<Element> {
    if named.len() < 2 {
        return named;
    }
    let top: Vec<Element> = named.iter().filter(|e| on_top(e)).cloned().collect();
    if top.is_empty() { named } else { top }
}

/// Whether `e`'s label has every word of `target` ("APPLY FOR THIS ROLE"
/// for "Apply"), not just some of them.
pub fn names_all(e: &Element, target: &str) -> bool {
    label_score(&e.role, &e.label, &target_words(target)) > 1
}

/// Whether `label` itself carries the ordinal word in `target` ("Last name
/// (optional)" for "Last name"): then that control is meant, not a position.
pub fn label_says_ordinal(label: &str, target: &str) -> bool {
    let Some(word) = target.split_whitespace().find(|w| ordinal(&format!("{w} zebra")).is_some()) else { return false };
    let word = word.to_lowercase();
    label.to_lowercase().split(|c: char| !c.is_alphanumeric()).any(|w| w == word)
}

/// "second View job", "the 3rd Reply", "last Like": the position asked
/// for (1-based, -1 for last) and the label without it. From freefall's
/// live/resolve.py.
pub fn ordinal(target: &str) -> Option<(i32, String)> {
    const ORDINALS: &[(&str, i32)] = &[
        ("first", 1), ("1st", 1), ("second", 2), ("2nd", 2), ("third", 3), ("3rd", 3), ("fourth", 4), ("4th", 4),
        ("fifth", 5), ("5th", 5), ("sixth", 6), ("6th", 6), ("seventh", 7), ("7th", 7), ("eighth", 8), ("8th", 8),
        ("ninth", 9), ("9th", 9), ("tenth", 10), ("10th", 10), ("last", -1),
    ];
    let words: Vec<&str> = target.split_whitespace().collect();
    let (i, n) = words.iter().enumerate().find_map(|(i, w)| {
        let w = w.to_lowercase();
        ORDINALS.iter().find(|(o, _)| *o == w).map(|(_, n)| (i, *n))
    })?;
    let rest: Vec<&str> = words
        .iter()
        .enumerate()
        .filter(|(j, w)| *j != i && !(*j + 1 == i && w.eq_ignore_ascii_case("the")) && !w.eq_ignore_ascii_case("one"))
        .map(|(_, w)| *w)
        .collect();
    let label = rest.join(" ");
    (!target_words(&label).is_empty()).then_some((n, label))
}

pub fn on_display(e: &Element, size: (f64, f64)) -> bool {
    let (x, y) = e.center();
    (0.0..size.0).contains(&x) && (0.0..size.1).contains(&y)
}

/// Where typed text went, judged from the focused element afterwards.
#[derive(Debug, Clone, PartialEq)]
pub enum Typed {
    /// No way to tell (no accessibility info, or a password field).
    Unknown,
    /// The focused field now holds the text.
    Landed(Element),
    /// A field has focus but doesn't hold the text.
    Missing(Element),
    /// Nothing that takes text had focus: the keys went to the page or app.
    NoField(Option<Element>),
}

/// Roles that take typed text.
fn takes_text(role: &str) -> bool {
    matches!(role, "AXTextField" | "AXTextArea" | "AXComboBox" | "AXSearchField")
}

/// `focused`: the focused element after typing, its text value, and
/// whether it is a password field.
pub fn typed(focused: Option<(Element, Option<String>, bool)>, text: &str) -> Typed {
    let Some((e, value, secure)) = focused else { return Typed::Unknown };
    if !takes_text(&e.role) {
        return Typed::NoField(Some(e));
    }
    if secure {
        return Typed::Unknown;
    }
    let Some(value) = value else { return Typed::Unknown };
    // Compare words, not bytes: fields reflow spaces and line breaks, and
    // some (autocomplete, formatting) change the end. The last few words
    // typed must be there.
    let norm = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let (v, t) = (norm(&value), norm(text));
    if t.is_empty() {
        return Typed::Landed(e);
    }
    let tail: Vec<&str> = t.split(' ').collect();
    let tail = tail[tail.len().saturating_sub(4)..].join(" ");
    if v.contains(&t) || v.contains(&tail) {
        Typed::Landed(e)
    } else {
        Typed::Missing(e)
    }
}

mod tree;

#[cfg(target_os = "macos")]
mod mac;

#[cfg(target_os = "macos")]
pub fn element_at(x: f64, y: f64) -> Option<Element> {
    tree::element_at(&mac::Mac, x, y)
}
#[cfg(target_os = "macos")]
pub fn controls_near(p: (f64, f64), radius: f64) -> Vec<Element> {
    tree::controls_near(&mac::Mac, p, radius)
}
#[cfg(target_os = "macos")]
pub fn labelled_near(p: (f64, f64), radius: f64, target: &str) -> Vec<Element> {
    tree::labelled_near(&mac::Mac, p, radius, target)
}
#[cfg(target_os = "macos")]
pub fn focused() -> Option<(Element, Option<String>, bool)> {
    tree::focused(&mac::Mac)
}
#[cfg(target_os = "macos")]
pub fn press(target: &Element) -> Result<(), &'static str> {
    tree::press(&mac::Mac, target)
}
#[cfg(target_os = "macos")]
pub fn on_top(target: &Element) -> bool {
    tree::on_top(&mac::Mac, target)
}
#[cfg(target_os = "macos")]
pub fn named_on_screen(at: Option<(f64, f64)>) -> Vec<Element> {
    tree::named_on_screen(&mac::Mac, at)
}
#[cfg(target_os = "macos")]
pub fn board_labels() -> Vec<Element> {
    tree::board_labels(&mac::Mac)
}
#[cfg(target_os = "macos")]
pub fn web_area() -> Option<(f64, f64, f64, f64)> {
    tree::web_area(&mac::Mac)
}
#[cfg(target_os = "macos")]
pub use mac::{screen_key, trusted};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub fn element_at(x: f64, y: f64) -> Option<Element> {
    let l = linux::Linux::new()?;
    tree::element_at(&l, x, y)
}
#[cfg(target_os = "linux")]
pub fn controls_near(p: (f64, f64), radius: f64) -> Vec<Element> {
    let Some(l) = linux::Linux::new() else { return Vec::new() };
    tree::controls_near(&l, p, radius)
}
#[cfg(target_os = "linux")]
pub fn labelled_near(p: (f64, f64), radius: f64, target: &str) -> Vec<Element> {
    let Some(l) = linux::Linux::new() else { return Vec::new() };
    tree::labelled_near(&l, p, radius, target)
}
#[cfg(target_os = "linux")]
pub fn focused() -> Option<(Element, Option<String>, bool)> {
    let l = linux::Linux::new()?;
    tree::focused(&l)
}
#[cfg(target_os = "linux")]
pub fn press(target: &Element) -> Result<(), &'static str> {
    if !pressable(&target.role) {
        return Err("not a button or link");
    }
    let Some(l) = linux::Linux::new() else { return Err("accessibility is not available") };
    tree::press(&l, target)
}
#[cfg(target_os = "linux")]
pub fn on_top(target: &Element) -> bool {
    let Some(l) = linux::Linux::new() else { return true };
    tree::on_top(&l, target)
}
#[cfg(target_os = "linux")]
pub fn named_on_screen(at: Option<(f64, f64)>) -> Vec<Element> {
    let Some(l) = linux::Linux::new() else { return Vec::new() };
    tree::named_on_screen(&l, at)
}
#[cfg(target_os = "linux")]
pub fn board_labels() -> Vec<Element> {
    let Some(l) = linux::Linux::new() else { return Vec::new() };
    tree::board_labels(&l)
}
#[cfg(target_os = "linux")]
pub fn web_area() -> Option<(f64, f64, f64, f64)> {
    let l = linux::Linux::new()?;
    tree::web_area(&l)
}
#[cfg(target_os = "linux")]
pub use linux::{screen_key, trusted};


/// Two named things on screen to check the model's aim against: short,
/// unique labels, on the display, not the target itself; the nearest to
/// the aim first, the second at least 150 pt from the first so they pin
/// both axes.
pub fn pick_landmarks(found: &[Element], aim: (f64, f64), target: &str, display: (f64, f64)) -> Vec<Element> {
    let tw = target_words(target);
    let ok = |e: &&Element| {
        let words = words(&e.label);
        !words.is_empty()
            && words.len() <= 4
            && e.label.chars().count() <= 32
            && e.frame.2 >= 8.0
            && e.frame.3 >= 8.0
            && on_display(e, display)
            && !hidden_helper(&e.label)
            && (tw.is_empty() || score(&e.label, &tw) == 0)
            && found.iter().filter(|o| o.label.eq_ignore_ascii_case(&e.label)).count() == 1
    };
    let mut c: Vec<&Element> = found.iter().filter(ok).collect();
    let d = |e: &Element, p: (f64, f64)| {
        let m = e.center();
        (m.0 - p.0).hypot(m.1 - p.1)
    };
    c.sort_by(|a, b| d(a, aim).total_cmp(&d(b, aim)));
    let Some(first) = c.first().copied() else { return Vec::new() };
    let second = c.iter().skip(1).find(|e| d(e, first.center()) >= 150.0).copied();
    std::iter::once(first).chain(second).cloned().collect()
}

/// The chess square a click target names ("c7", "Pawn at e7", "g8
/// knight"): (file, rank), counted from 0.
pub fn square_in(target: &str) -> Option<(usize, usize)> {
    target.split(|c: char| !c.is_alphanumeric()).find_map(|w| {
        let mut c = w.chars();
        let file = "abcdefgh".find(c.next()?.to_ascii_lowercase())?;
        let rank = c.next()?.to_digit(10)? as usize;
        (c.next().is_none() && (1..=8).contains(&rank)).then_some((file, rank - 1))
    })
}

/// Where a square is on a board whose edge labels (files a-h, ranks 1-8)
/// are among `labels`: the file label's x and the rank label's y. Works
/// whichever side the board is seen from. None unless all 16 labels are
/// there, each edge in a line, evenly spaced, and spaced alike both ways.
pub fn board_point(labels: &[Element], (file, rank): (usize, usize)) -> Option<(f64, f64)> {
    let files = board_edge(labels, "abcdefgh", true)?;
    let ranks = board_edge(labels, "12345678", false)?;
    let (a, b) = (((files[7] - files[0]) / 7.0).abs(), ((ranks[7] - ranks[0]) / 7.0).abs());
    if (a - b).abs() > 0.2 * a.max(b) {
        return None;
    }
    Some((*files.get(file)?, *ranks.get(rank)?))
}

/// One edge's label centres in symbol order: positions along the edge (x
/// for files, y for ranks), all on one line, evenly spaced.
fn board_edge(labels: &[Element], symbols: &str, files: bool) -> Option<[f64; 8]> {
    let syms: Vec<char> = symbols.chars().collect();
    let of = |ch: char| {
        labels.iter().filter(move |e| {
            let mut l = e.label.trim().chars();
            l.next().is_some_and(|c| c.to_ascii_lowercase() == ch) && l.next().is_none()
        })
    };
    // (along the edge, across it)
    let pos = |e: &Element| {
        let (x, y) = e.center();
        if files { (x, y) } else { (y, x) }
    };
    'first: for start in of(syms[0]) {
        let line = pos(start).1;
        let mut out = [0.0; 8];
        for (i, &ch) in syms.iter().enumerate() {
            let best = of(ch)
                .map(pos)
                .filter(|p| (p.1 - line).abs() <= 12.0)
                .min_by(|p, q| (p.1 - line).abs().total_cmp(&(q.1 - line).abs()));
            match best {
                Some(p) => out[i] = p.0,
                None => continue 'first,
            }
        }
        let step = (out[7] - out[0]) / 7.0;
        if step.abs() >= 12.0 && out.windows(2).all(|w| (w[1] - w[0] - step).abs() <= 0.2 * step.abs()) {
            return Some(out);
        }
    }
    None
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn element_at(_: f64, _: f64) -> Option<Element> {
    None
}
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn controls_near(_: (f64, f64), _: f64) -> Vec<Element> {
    Vec::new()
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn labelled_near(_: (f64, f64), _: f64, _: &str) -> Vec<Element> {
    Vec::new()
}
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn focused() -> Option<(Element, Option<String>, bool)> {
    None
}
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn trusted() -> bool {
    false
}
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn press(e: &Element) -> Result<(), &'static str> {
    if !pressable(&e.role) {
        return Err("not a button or link");
    }
    Err("not supported on this platform")
}
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn on_top(_: &Element) -> bool {
    true
}
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn named_on_screen(_: Option<(f64, f64)>) -> Vec<Element> {
    Vec::new()
}
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn board_labels() -> Vec<Element> {
    Vec::new()
}
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn screen_key(_: Option<(f64, f64)>) -> Option<String> {
    None
}
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn web_area() -> Option<(f64, f64, f64, f64)> {
    None
}


#[cfg(test)]
mod tests {
    #[test]
    fn same_named_controls_are_all_found_once_each() {
        let el = |role: &str, label: &str, frame| Element { role: role.into(), label: label.into(), frame };
        let cards = [
            el("AXLink", "View job", (860.0, 270.0, 70.0, 24.0)),
            el("AXStaticText", "View job", (866.0, 274.0, 58.0, 17.0)),
            el("AXLink", "View job", (860.0, 520.0, 70.0, 24.0)),
            el("AXButton", "Messaging, 0 new notifications", (878.0, 119.0, 80.0, 52.0)),
            el("AXLink", "View jobs in Phoenix", (40.0, 700.0, 160.0, 20.0)),
        ];
        let (exact, named) = best_named("View job", &cards);
        assert!(exact);
        assert_eq!(named.len(), 2, "{named:?}");
        assert_eq!(named[0].frame.1, 270.0);
        assert_eq!(named[1].frame.1, 520.0);
        let (exact, named) = best_named("Messaging", &cards);
        assert!(named.len() == 1 && named[0].role == "AXButton", "{exact} {named:?}");
        assert!(best_named("Quantum", &cards).1.is_empty());
    }

    #[test]
    fn ordinals_pick_by_reading_order() {
        assert_eq!(ordinal("second View job"), Some((2, "View job".into())));
        assert_eq!(ordinal("the 3rd Reply"), Some((3, "Reply".into())));
        assert_eq!(ordinal("last Like"), Some((-1, "Like".into())));
        assert_eq!(ordinal("Reply on the first one"), Some((1, "Reply on".into())));
        assert_eq!(ordinal("View job"), None);
        assert!(label_says_ordinal("Last name (optional)", "Last name"));
        assert!(label_says_ordinal("First name", "first name"));
        assert!(!label_says_ordinal("View job", "second View job"));
        assert!(!label_says_ordinal("Reply", "Reply"));
        assert_eq!(ordinal("first"), None);
        let el = |x: f64, y: f64| Element { role: "AXButton".into(), label: "Reply".into(), frame: (x, y, 50.0, 20.0) };
        // Same row a few points apart reads left to right.
        let (_, named) = best_named("Reply", &[el(300.0, 403.0), el(100.0, 400.0), el(100.0, 200.0)]);
        let xs: Vec<(f64, f64)> = named.iter().map(|e| (e.frame.0, e.frame.1)).collect();
        assert_eq!(xs, [(100.0, 200.0), (100.0, 400.0), (300.0, 403.0)]);
    }

    #[test]
    fn role_words_tell_same_named_controls_apart() {
        let el = |role: &str, y: f64| Element { role: role.into(), label: "Share".into(), frame: (100.0, y, 60.0, 20.0) };
        let page = [el("AXLink", 100.0), el("AXButton", 300.0)];
        let (_, named) = best_named("the Share button", &page);
        assert_eq!(named.len(), 1);
        assert_eq!(named[0].role, "AXButton");
        let (_, named) = best_named("Share link", &page);
        assert_eq!(named[0].role, "AXLink");
        // No control of the named kind: keep them all.
        assert_eq!(best_named("Share tab", &page).1.len(), 2);
        assert_eq!(best_named("Share", &page).1.len(), 2);
        assert_eq!(role_hint("Inbox"), None);
    }

    #[test]
    fn controls_under_a_dialog_give_way() {
        let apply = Element { role: "AXButton".into(), label: "APPLY FOR THIS ROLE".into(), frame: (0.0, 0.0, 9.0, 9.0) };
        assert!(names_all(&apply, "Apply"));
        assert!(!names_all(&apply, "Apply now please"));
        let el = |y: f64| Element { role: "AXButton".into(), label: "Send".into(), frame: (100.0, y, 60.0, 20.0) };
        let (behind, dialog) = (el(100.0), el(300.0));
        let kept = uncovered(vec![behind.clone(), dialog.clone()], |e| e.frame.1 == 300.0);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0], dialog);
        // Nothing can be told: keep them all.
        assert_eq!(uncovered(vec![behind.clone(), dialog.clone()], |_| false).len(), 2);
        assert_eq!(uncovered(vec![behind.clone()], |_| false), [behind]);
    }

    use super::*;

    #[test]
    fn a_caption_under_a_card_clicks_the_card() {
        // From a live call: "Work" found on the screenshot under Chrome's
        // profile card (an AXButton "Google Chrome", 128 pt square); six
        // clicks on the text changed nothing.
        let card = Element { role: "AXButton".into(), label: "Google Chrome".into(), frame: (403.0, 414.0, 128.0, 128.0) };
        let caption = Element { role: "AXFound".into(), label: "Work".into(), frame: (402.0, 533.0, 142.0, 65.0) };
        assert_eq!(tile_above(&caption, std::slice::from_ref(&card)), Some(card.clone()));
        // A button far above, or beside, isn't its card.
        let high = Element { frame: (403.0, 300.0, 128.0, 128.0), ..card.clone() };
        assert_eq!(tile_above(&caption, &[high]), None);
        let beside = Element { frame: (600.0, 414.0, 128.0, 128.0), ..card.clone() };
        assert_eq!(tile_above(&caption, &[beside]), None);
        // Small things (a checkbox) aren't cards.
        let small = Element { frame: (460.0, 510.0, 20.0, 20.0), ..card };
        assert_eq!(tile_above(&caption, &[small]), None);
    }

    #[test]
    fn a_third_click_on_a_dead_spot_is_held() {
        let t = std::time::Instant::now();
        let mut spots = vec![((473, 566), t)];
        assert!(!dead_spot(&spots, (473, 566), t));
        spots.push(((480, 553), t));
        assert!(dead_spot(&spots, (471, 561), t), "same spot, aimed differently");
        assert!(!dead_spot(&spots, (470, 406), t), "somewhere else");
        assert!(!dead_spot(&spots, (473, 566), t + DEAD_FOR), "forgotten after a while");
    }


    #[test]
    fn only_plain_presses_go_through_accessibility() {
        for r in ["AXButton", "AXLink", "AXCheckBox", "AXTab", "AXMenuItem"] {
            assert!(pressable(r), "{r}");
        }
        // Where the click lands matters for these: keep the pointer.
        for r in ["AXTextField", "AXTextArea", "AXSearchField", "AXCell", "AXRow", "AXSlider", "AXComboBox", "AXFound", ""] {
            assert!(!pressable(r), "{r}");
        }
        assert!(same_frame((10.0, 10.0, 80.0, 24.0), (11.0, 9.0, 80.0, 25.0)));
        assert!(!same_frame((10.0, 10.0, 80.0, 24.0), (10.0, 40.0, 80.0, 24.0)));
    }

    fn el(role: &str, label: &str, x: f64, y: f64, w: f64, h: f64) -> Element {
        Element { role: role.into(), label: label.into(), frame: (x, y, w, h) }
    }

    #[test]
    fn target_names() {
        assert_eq!(target_words("Click the Polish button"), vec!["polish"]);
        assert_eq!(target_words("Compose"), vec!["compose"]);
        assert!(score("Polish", &target_words("Polish button")) > score("Polish and refine draft", &target_words("Polish")));
        assert!(score("Polish", &target_words("Click on Polish button")) > 0);
        assert_eq!(score("Describe your changes", &target_words("Polish button")), 0);
        // Found on the real screen: a sentence that mentions it.
        assert_eq!(score("If so, the new build will open Compose and click Polish without looping.", &target_words("Polish")), 0);
        assert!(score("Send (⌘Enter)", &target_words("Send button")) > 0);
    }

    /// The miss from the log: aimed at Polish, landed in the "Describe
    /// your changes" box beside it, reported "ok", and the model moved on.
    #[test]
    fn a_near_miss_moves_onto_the_named_button() {
        let polish = el("AXButton", "Polish", 455.0, 873.0, 60.0, 26.0);
        let field = el("AXTextField", "Describe your changes", 200.0, 873.0, 250.0, 26.0);
        let c = decide((448.0, 885.0), "Click on Polish button", Some(field.clone()), std::slice::from_ref(&polish));
        assert_eq!(c, Check::Moved { to: polish.clone(), from: Some(field) });
        let c = decide((480.0, 885.0), "Polish", Some(polish.clone()), std::slice::from_ref(&polish));
        assert_eq!(c, Check::Hit(polish));
    }

    /// From the 19:21 call: aimed at LinkedIn's search box ("I'm looking
    /// for…") for "Search", and the click was moved onto the hidden
    /// "Skip to search" link beside it.
    #[test]
    fn a_search_box_under_the_point_is_the_search() {
        let field = el("AXTextField", "I'm looking for…", 213.0, 128.0, 280.0, 34.0);
        let skip = el("AXButton", "Skip to search", 164.0, 127.0, 140.0, 32.0);
        let c = decide((373.0, 143.0), "Search", Some(field.clone()), &[skip.clone(), field.clone()]);
        assert_eq!(c, Check::Hit(field.clone()));
        assert_eq!(decide((373.0, 143.0), "search box", Some(field.clone()), std::slice::from_ref(&skip)), Check::Hit(field));
        // A skip link only shows on keyboard focus: never a place to move to.
        let blank = el("AXGroup", "", 0.0, 100.0, 1400.0, 80.0);
        assert_eq!(decide((373.0, 143.0), "Search", Some(blank), std::slice::from_ref(&skip)), Check::Unknown);
        // Unless that is what was asked for.
        assert!(matches!(decide((373.0, 143.0), "Skip to search", None, std::slice::from_ref(&skip)), Check::Moved { .. }));
    }

    /// From the 19:21 call: "Close" aimed 60 pt right of a Chrome tab's
    /// close button was moved onto it, twice, closing tabs. A small slip
    /// is still fixed; a big one isn't, for a click that closes or deletes.
    #[test]
    fn a_close_far_from_the_aim_is_not_taken() {
        let strip = el("AXGroup", "", 86.0, 32.0, 1384.0, 41.0);
        let close = el("AXButton", "Close", 1354.0, 39.0, 26.0, 26.0);
        assert_eq!(decide((1427.0, 72.0), "Close", Some(strip.clone()), std::slice::from_ref(&close)), Check::Unknown);
        assert_eq!(decide((1427.0, 72.0), "Delete", Some(strip.clone()), &[el("AXButton", "Delete", 1354.0, 39.0, 26.0, 26.0)]), Check::Unknown);
        let c = decide((1384.0, 56.0), "Close", Some(strip.clone()), std::slice::from_ref(&close));
        assert_eq!(c, Check::Moved { to: close, from: Some(strip) });
    }

    /// From the 19:22 aim check: hidden skip links were the landmarks, the
    /// model couldn't see them, and the next click went 250 pt off.
    #[test]
    fn hidden_links_are_not_landmarks() {
        let found = [
            el("AXLink", "Skip to main content", 211.0, 134.0, 140.0, 32.0),
            el("AXButton", "Keyboard shortcuts", 348.0, 134.0, 140.0, 32.0),
            el("AXLink", "Home", 600.0, 130.0, 40.0, 40.0),
            el("AXLink", "Jobs", 900.0, 130.0, 40.0, 40.0),
        ];
        let marks = pick_landmarks(&found, (447.0, 443.0), "Like", (1470.0, 956.0));
        let names: Vec<_> = marks.iter().map(|e| e.label.as_str()).collect();
        assert_eq!(names, ["Home", "Jobs"]);
    }

    #[test]
    fn a_different_button_is_wrong() {
        let discard = el("AXButton", "Discard draft", 900.0, 880.0, 30.0, 30.0);
        let c = decide((910.0, 890.0), "Send", Some(discard.clone()), &[]);
        assert_eq!(c, Check::Wrong { under: discard });
    }

    #[test]
    fn no_information_is_not_a_verdict() {
        assert_eq!(decide((1.0, 1.0), "", None, &[]), Check::Unknown);
        assert_eq!(decide((1.0, 1.0), "Polish", None, &[]), Check::Unknown);
        let blank = el("AXGroup", "", 0.0, 0.0, 900.0, 900.0);
        assert_eq!(decide((1.0, 1.0), "Polish", Some(blank), &[]), Check::Unknown);
        // Found on the real screen: the page title named the target.
        let page = el("AXWebArea", "Polish fixture", 0.0, 119.0, 1470.0, 754.0);
        assert_eq!(decide((720.0, 450.0), "Polish", Some(page), &[]), Check::Unknown);
    }

    /// From the real model: asked to click Polish at (340, 494), it aimed
    /// at (722, 644), but named it right.
    #[test]
    fn a_far_miss_is_found_by_name() {
        let polish = el("AXButton", "Polish", 314.0, 479.0, 53.0, 30.0);
        let tab = el("AXRadioButton", "Polish fixture", 1268.0, 32.0, 126.0, 41.0);
        let c = decide((722.0, 644.0), "Polish", None, &[tab.clone(), polish.clone()]);
        assert_eq!(c, Check::Moved { to: polish, from: None });
        // A namesake near the aim beats a better name far away.
        let c = decide((1300.0, 50.0), "Polish", None, &[tab.clone(), el("AXButton", "Polish", 314.0, 479.0, 53.0, 30.0)]);
        assert_eq!(c, Check::Moved { to: tab, from: None });
    }

    #[test]
    fn only_the_main_display_counts() {
        let main = (1470.0, 956.0);
        assert!(on_display(&el("AXButton", "Polish", 314.0, 479.0, 53.0, 30.0), main));
        // A window on a second display to the right, and one above.
        assert!(!on_display(&el("AXButton", "Polish", 1800.0, 300.0, 53.0, 30.0), main));
        assert!(!on_display(&el("AXButton", "Polish", 300.0, -700.0, 53.0, 30.0), main));
        // Mostly on the main display, its edge past it: still reachable.
        assert!(on_display(&el("AXButton", "Polish", 1440.0, 300.0, 53.0, 30.0), main));
    }

    #[test]
    fn board_squares_are_found_by_their_name() {
        // bench/chess.html: 72 pt squares named "e2 white pawn", "e4".
        let sq = |name: &str, f: f64, r: f64| el("AXButton", name, 40.0 + 72.0 * f, 80.0 + 72.0 * (8.0 - r), 72.0, 72.0);
        let squares = vec![sq("e1 white king", 4.0, 1.0), sq("e2 white pawn", 4.0, 2.0), sq("e3", 4.0, 3.0), sq("e4", 4.0, 4.0), sq("d2 white pawn", 3.0, 2.0)];
        // Aim two squares off: the named square still wins over the one under the point.
        let under = Some(squares[3].clone());
        assert_eq!(decide((364.0, 404.0), "e2", under.clone(), &squares), Check::Moved { to: squares[1].clone(), from: under });
        assert_eq!(decide((364.0, 404.0), "e4", Some(squares[3].clone()), &squares), Check::Hit(squares[3].clone()));
        assert_eq!(decide((300.0, 300.0), "white pawn on e2", None, &squares), Check::Moved { to: squares[1].clone(), from: None });
    }

    #[test]
    fn a_common_word_far_away_is_another_element() {
        // LinkedIn: aim on the post's "…more"; other "more" buttons far below.
        let text = el("AXStaticText", "Staff Engineer, Payments, Core", 400.0, 560.0, 300.0, 20.0);
        let show = el("AXButton", "Show more", 1000.0, 745.0, 110.0, 28.0);
        let comments = el("AXButton", "See 4 more comments", 450.0, 805.0, 130.0, 24.0);
        let c = decide((561.0, 579.0), "more", Some(text.clone()), &[show.clone(), comments]);
        assert_eq!(c, Check::Unknown, "two far elements named like it: click where aimed, not 500 pt away");
        // One unique name far away is still found (the model's aim can be far off).
        assert_eq!(decide((561.0, 579.0), "Show more", Some(text.clone()), std::slice::from_ref(&show)), Check::Moved { to: show, from: Some(text) });
    }

    #[test]
    fn a_control_is_named_by_the_start_of_a_long_label() {
        let more = el("AXButton", "see more, visually reveals content which is already detected by screen readers", 690.0, 568.0, 40.0, 20.0);
        let text = el("AXStaticText", "Staff Engineer, Payments, Core", 400.0, 560.0, 285.0, 20.0);
        assert_eq!(decide((680.0, 579.0), "more", Some(text.clone()), std::slice::from_ref(&more)), Check::Moved { to: more, from: Some(text) });
        // Plain text with a long sentence still isn't a control.
        let para = el("AXStaticText", "see more, of the best rapid games played this week on the site", 0.0, 0.0, 400.0, 20.0);
        assert_eq!(label_score(&para.role, &para.label, &target_words("more")), 0);
    }

    /// Edge labels as chess.html draws them: files under the board, ranks
    /// to its left, each label spanning its 72 px square.
    fn chess_labels(black: bool) -> Vec<Element> {
        let mut v = Vec::new();
        for i in 0..8 {
            let file = if black { 7 - i } else { i };
            let rank = if black { i } else { 7 - i };
            let col = 40.0 + 72.0 * i as f64;
            let row = 80.0 + 72.0 * i as f64;
            v.push(el("AXStaticText", &"abcdefgh"[file..file + 1], col, 660.0, 72.0, 18.0));
            v.push(el("AXStaticText", &(rank + 1).to_string(), 16.0, row, 10.0, 72.0));
        }
        v
    }

    #[test]
    fn board_squares_come_from_the_edge_labels() {
        // In the probe, Gemini Live put 2 of 15 clicks on the right square of
        // a board seen from black's side, and named the right square in all of
        // them: the labels say where each square is, whichever way it faces.
        assert_eq!(square_in("c7"), Some((2, 6)));
        assert_eq!(square_in("Pawn at e7"), Some((4, 6)));
        assert_eq!(square_in("g8 knight"), Some((6, 7)));
        assert_eq!(square_in("Send"), None);
        assert_eq!(square_in("e10"), None);
        let white = chess_labels(false);
        assert_eq!(board_point(&white, (4, 1)), Some((364.0, 548.0)), "e2 from white's side");
        let black = chess_labels(true);
        assert_eq!(board_point(&black, (2, 6)), Some((436.0, 548.0)), "c7 from black's side");
        assert_eq!(board_point(&black, (0, 0)), Some((580.0, 116.0)), "a1 top right");
        // Labels drawn inside the squares, in a corner (as lichess does):
        // the point is still inside the right square.
        let inside: Vec<Element> = white
            .iter()
            .map(|e| {
                let mut e = e.clone();
                if e.label.chars().all(|c| c.is_ascii_digit()) {
                    e.frame = (600.0, e.frame.1 + 2.0, 12.0, 14.0);
                } else {
                    e.frame = (e.frame.0 + 58.0, 638.0, 10.0, 14.0);
                }
                e
            })
            .collect();
        let (x, y) = board_point(&inside, (4, 1)).unwrap();
        assert!((328.0..400.0).contains(&x) && (512.0..584.0).contains(&y), "inside e2: {x},{y}");
        // Not a board: a few stray letters, or labels out of line.
        let few: Vec<Element> = white.iter().filter(|e| !matches!(e.label.as_str(), "h" | "8")).cloned().collect();
        assert_eq!(board_point(&few, (4, 1)), None);
        let mut crooked = white.clone();
        crooked.iter_mut().find(|e| e.label == "d").unwrap().frame.0 += 50.0;
        assert_eq!(board_point(&crooked, (4, 1)), None);
        // Extra single letters elsewhere on the page don't confuse it.
        let mut noisy = black.clone();
        noisy.push(el("AXStaticText", "c", 900.0, 300.0, 8.0, 14.0));
        noisy.push(el("AXStaticText", "6", 700.0, 40.0, 8.0, 14.0));
        assert_eq!(board_point(&noisy, (2, 5)), Some((436.0, 476.0)), "c6 from black's side");
    }

    #[test]
    fn landmarks_are_short_unique_and_spread() {
        let display = (1470.0, 956.0);
        let found = vec![
            el("AXStaticText", "Chess benchmark", 40.0, 18.0, 230.0, 32.0),
            el("AXStaticText", "Moves", 660.0, 170.0, 60.0, 20.0),
            el("AXStaticText", "Your move (white)", 660.0, 80.0, 190.0, 26.0),
            el("AXStaticText", "clicks: 0  moves: 0  wasted clicks: 0 and a lot more words here", 660.0, 120.0, 400.0, 16.0),
            el("AXButton", "Play", 300.0, 20.0, 50.0, 20.0),
            el("AXButton", "Play", 300.0, 700.0, 50.0, 20.0),
            el("AXButton", "e4", 328.0, 296.0, 72.0, 72.0),
            el("AXStaticText", "Far away", 3000.0, 20.0, 50.0, 20.0),
        ];
        let l = pick_landmarks(&found, (680.0, 100.0), "e4", display);
        assert_eq!(l.len(), 2);
        assert_eq!(l[0].label, "Your move (white)", "nearest first");
        assert!(l[1].label == "Chess benchmark", "far enough from the first to pin both axes: {:?}", l[1]);
        // Not the target, not duplicated names, not long text, not off screen.
        let l = pick_landmarks(&found, (330.0, 300.0), "e4", display);
        assert!(l.iter().all(|e| e.label != "e4" && e.label != "Play" && !e.label.starts_with("clicks") && e.label != "Far away"));
        assert!(pick_landmarks(&[], (0.0, 0.0), "x", display).is_empty());
    }

    #[test]
    fn off_screen_copies_are_ignored() {
        let hidden = el("AXButton", "Polish", -9999.0, -9999.0, 53.0, 30.0);
        assert_eq!(decide((300.0, 300.0), "Polish", None, &[hidden]), Check::Unknown);
    }

    #[test]
    fn typing_is_checked_against_the_focused_field() {
        let field = el("AXTextField", "Describe your changes", 40.0, 478.0, 268.0, 32.0);
        let page = el("AXWebArea", "Polish fixture", 0.0, 119.0, 1470.0, 754.0);
        assert_eq!(typed(Some((field.clone(), Some("make it friendlier".into()), false)), "make it friendlier"), Typed::Landed(field.clone()));
        // Typed into the middle of existing text, with a line break.
        assert_eq!(typed(Some((field.clone(), Some("Hi Dana,\nsee you  soon".into()), false)), "see you soon"), Typed::Landed(field.clone()));
        // The field kept its old text: the keys went elsewhere.
        assert_eq!(typed(Some((field.clone(), Some("".into()), false)), "make it friendlier"), Typed::Missing(field.clone()));
        // Nothing that takes text had focus.
        assert_eq!(typed(Some((page.clone(), None, false)), "hello"), Typed::NoField(Some(page)));
        // Passwords can't be read back.
        assert_eq!(typed(Some((field.clone(), Some("••••".into()), true)), "secret"), Typed::Unknown);
        assert_eq!(typed(None, "hello"), Typed::Unknown);
    }

    #[test]
    fn the_closest_of_two_is_chosen() {
        let a = el("AXButton", "Reply", 100.0, 100.0, 40.0, 20.0);
        let b = el("AXButton", "Reply", 200.0, 100.0, 40.0, 20.0);
        let c = decide((205.0, 140.0), "Reply", None, &[a, b.clone()]);
        assert_eq!(c, Check::Moved { to: b, from: None });
    }
}
