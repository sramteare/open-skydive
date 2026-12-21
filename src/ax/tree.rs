use super::{Element, actionable, label_score, pressable, same_frame, target_words};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// What an OS adapter gives the core: primitive questions about the
/// accessibility tree. Points and frames are in the coordinates clicks use
/// (macOS: screen points; Linux: relative to the target monitor).
pub trait Tree {
    type Node;
    /// The deepest node at the point.
    fn hit(&self, x: f64, y: f64) -> Option<Self::Node>;
    fn parent(&self, n: &Self::Node) -> Option<Self::Node>;
    /// The children, in tree order, at most 500.
    fn children(&self, n: &Self::Node) -> Vec<Self::Node>;
    /// The macOS role name ("AXButton"); empty when unknown.
    fn role(&self, n: &Self::Node) -> String;
    fn frame(&self, n: &Self::Node) -> Option<(f64, f64, f64, f64)>;
    /// The visible label, at most 80 characters; empty when none.
    fn label(&self, n: &Self::Node, role: &str) -> String;
    /// Do the node's press action. Err("it has no press action") or Err("the press was refused").
    fn press(&self, n: &Self::Node) -> Result<(), &'static str>;
    /// The window containing the node at `p`.
    fn window_at(&self, p: (f64, f64)) -> Option<Self::Node>;
    /// The focused app's front window.
    fn front_window(&self) -> Option<Self::Node>;
    /// The node with keyboard focus.
    fn focused(&self) -> Option<Self::Node>;
    /// The raw text value of a node (whitespace kept), if it has one.
    fn value(&self, n: &Self::Node) -> Option<String>;
    /// Whether the node is a password field.
    fn secure(&self, n: &Self::Node) -> bool;
}

pub fn element<T: Tree>(t: &T, n: &T::Node) -> Option<Element> {
    let role = t.role(n);
    let frame = t.frame(n)?;
    Some(Element { label: t.label(n, &role), role, frame })
}

/// The clickable thing at (x, y) in screen points: the button, link or
/// field containing the deepest element there, or that element.
pub fn element_at<T: Tree>(t: &T, x: f64, y: f64) -> Option<Element> {
    let h = t.hit(x, y)?;
    let deepest = element(t, &h);
    let mut cur = h;
    for _ in 0..5 {
        let role = t.role(&cur);
        if actionable(&role)
            && let Some(found) = element(t, &cur)
        {
            return Some(found);
        }
        match t.parent(&cur) {
            Some(p) => cur = p,
            None => break,
        }
    }
    deepest
}

/// Whether `target` is what a click at its centre would reach, not
/// covered by an open dialog, menu or popover. True when nothing can be
/// read there (no reason to drop it).
pub fn on_top<T: Tree>(t: &T, target: &Element) -> bool {
    let (cx, cy) = target.center();
    let Some(h) = t.hit(cx, cy) else { return true };
    let mut cur = h;
    for _ in 0..6 {
        if t.role(&cur) == target.role && t.frame(&cur).is_some_and(|f| same_frame(f, target.frame)) {
            return true;
        }
        match t.parent(&cur) {
            Some(p) => cur = p,
            None => break,
        }
    }
    false
}

/// Press `target` (an element a click check confirmed) through
/// Accessibility, without moving the pointer. Looks it up again at its
/// centre and presses only the element with the same role and frame.
pub fn press<T: Tree>(t: &T, target: &Element) -> Result<(), &'static str> {
    if !pressable(&target.role) {
        return Err("not a button or link");
    }
    let (cx, cy) = target.center();
    let h = t.hit(cx, cy).ok_or("nothing there")?;
    let mut cur = h;
    for _ in 0..5 {
        let role = t.role(&cur);
        if role == target.role {
            if !t.frame(&cur).is_some_and(|f| same_frame(f, target.frame)) {
                return Err("a different element is there now");
            }
            return t.press(&cur);
        }
        match t.parent(&cur) {
            Some(p) => cur = p,
            None => break,
        }
    }
    Err("the element wasn't found again")
}

/// Every named control within `radius` of `p` in the window there.
pub fn controls_near<T: Tree>(t: &T, p: (f64, f64), radius: f64) -> Vec<Element> {
    t.window_at(p).map(|w| search(t, w, p, radius, &[], 300)).unwrap_or_default()
}

pub fn labelled_near<T: Tree>(t: &T, p: (f64, f64), radius: f64, target: &str) -> Vec<Element> {
    let tw = target_words(target);
    if tw.is_empty() {
        return Vec::new();
    }
    let mut out = t.window_at(p).map(|w| search(t, w, p, radius, &tw, 400)).unwrap_or_default();
    // Nothing by that name around the aim: look through the whole front
    // window (where the model's point may not even be).
    if out.is_empty()
        && let Some(front) = t.front_window()
    {
        out = search(t, front, p, f64::INFINITY, &tw, 700);
    }
    out
}

/// Labelled texts and controls in the front window (for aim checks).
pub fn named_on_screen<T: Tree>(t: &T, at: Option<(f64, f64)>) -> Vec<Element> {
    scan(t, window_at(t, at), 300, |_| true)
}

/// One-character texts (a-h, 1-8): a board's edge labels, if any.
pub fn board_labels<T: Tree>(t: &T) -> Vec<Element> {
    scan(t, t.front_window(), 120, |l| {
        let mut c = l.chars();
        c.next().is_some_and(|c| "abcdefgh12345678".contains(c.to_ascii_lowercase())) && c.next().is_none()
    })
}

/// Labelled controls and texts in the front window whose label passes
/// `keep`, at most `cap` of them, within 400 ms.
fn scan<T: Tree>(t: &T, win: Option<T::Node>, cap: usize, keep: impl Fn(&str) -> bool) -> Vec<Element> {
    let Some(win) = win else { return Vec::new() };
    let deadline = Instant::now() + Duration::from_millis(400);
    let mut out = Vec::new();
    let mut stack = vec![win];
    let mut seen = 0;
    while let Some(e) = stack.pop() {
        seen += 1;
        if seen > 6000 || Instant::now() > deadline || out.len() > cap {
            break;
        }
        let role = t.role(&e);
        if (actionable(&role) || role == "AXStaticText") && let Some(frame) = t.frame(&e) {
            let l = t.label(&e, &role);
            let l = l.trim();
            if !l.is_empty() && keep(l) {
                out.push(Element { role, label: l.to_string(), frame });
            }
        }
        stack.extend(t.children(&e));
    }
    out
}

/// The window under `at` (screen points), or the front app's.
fn window_at<T: Tree>(t: &T, at: Option<(f64, f64)>) -> Option<T::Node> {
    if let Some(p) = at
        && let Some(w) = t.window_at(p)
    {
        return Some(w);
    }
    t.front_window()
}

/// The frame of the web page in the front window (its AXWebArea), in
/// screen points: where a browser's viewport is.
pub fn web_area<T: Tree>(t: &T) -> Option<(f64, f64, f64, f64)> {
    let win = t.front_window()?;
    let deadline = Instant::now() + Duration::from_millis(250);
    // Breadth first: the page sits a few levels down, under the toolbar.
    let mut queue = VecDeque::from([win]);
    let mut seen = 0;
    while let Some(e) = queue.pop_front() {
        seen += 1;
        if seen > 1500 || Instant::now() > deadline {
            return None;
        }
        if t.role(&e) == "AXWebArea" {
            return t.frame(&e).filter(|f| f.2 > 50.0 && f.3 > 50.0);
        }
        queue.extend(t.children(&e));
    }
    None
}

/// The element with keyboard focus: itself, its text, and whether it
/// is a password field.
pub fn focused<T: Tree>(t: &T) -> Option<(Element, Option<String>, bool)> {
    let node = t.focused()?;
    let e = element(t, &node).or_else(|| {
        let role = t.role(&node);
        Some(Element { label: t.label(&node, &role), role, frame: (0.0, 0.0, 0.0, 0.0) })
    })?;
    let value = t.value(&node);
    let secure = t.secure(&node);
    Some((e, value, secure))
}

fn search<T: Tree>(t: &T, win: T::Node, p: (f64, f64), radius: f64, tw: &[String], ms: u64) -> Vec<Element> {
    let target = tw.join(" ");
    let deadline = Instant::now() + Duration::from_millis(ms);
    let mut out = Vec::new();
    let mut stack = vec![win];
    let mut seen = 0;
    while let Some(e) = stack.pop() {
        seen += 1;
        if seen > 8000 || Instant::now() > deadline {
            log::info!("ax: search for {target:?} cut short after {seen} elements");
            break;
        }
        let fr = t.frame(&e);
        // A branch whose box is far from the point holds nothing near it.
        if let Some((x, y, w, h)) = fr
            && w > 1.0
            && h > 1.0
        {
            let dx = (x - p.0).max(p.0 - (x + w)).max(0.0);
            let dy = (y - p.1).max(p.1 - (y + h)).max(0.0);
            if dx.hypot(dy) > radius {
                continue;
            }
        }
        let role = t.role(&e);
        if (actionable(&role) || role == "AXStaticText" || role == "AXImage") && let Some(frame) = fr {
            let l = t.label(&e, &role);
            // No target words: every named control (for the decider).
            let keep = if tw.is_empty() { actionable(&role) && !l.is_empty() } else { label_score(&role, &l, tw) > 0 };
            if keep {
                out.push(Element { role, label: l, frame });
            }
        }
        stack.extend(t.children(&e));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct FakeNode {
        role: String,
        frame: Option<(f64, f64, f64, f64)>,
        label: String,
        parent: Option<usize>,
        children: Vec<usize>,
        press_result: Result<(), &'static str>,
        value: Option<String>,
        secure: bool,
    }

    struct FakeTree {
        nodes: Vec<FakeNode>,
        window: Option<usize>,
        front: Option<usize>,
        focused: Option<usize>,
        pressed: RefCell<Vec<usize>>,
    }

    fn mk(role: &str, frame: Option<(f64, f64, f64, f64)>, label: &str, parent: Option<usize>) -> FakeNode {
        FakeNode {
            role: role.into(),
            frame,
            label: label.into(),
            parent,
            children: Vec::new(),
            press_result: Ok(()),
            value: None,
            secure: false,
        }
    }

    impl Tree for FakeTree {
        type Node = usize;
        fn hit(&self, x: f64, y: f64) -> Option<usize> {
            // Deepest = last inserted node containing the point.
            self.nodes.iter().rposition(|n| {
                n.frame.is_some_and(|f| x >= f.0 && x <= f.0 + f.2 && y >= f.1 && y <= f.1 + f.3)
            })
        }
        fn parent(&self, n: &usize) -> Option<usize> { self.nodes[*n].parent }
        fn children(&self, n: &usize) -> Vec<usize> { self.nodes[*n].children.clone() }
        fn role(&self, n: &usize) -> String { self.nodes[*n].role.clone() }
        fn frame(&self, n: &usize) -> Option<(f64, f64, f64, f64)> { self.nodes[*n].frame }
        fn label(&self, n: &usize, _role: &str) -> String { self.nodes[*n].label.clone() }
        fn press(&self, n: &usize) -> Result<(), &'static str> {
            self.pressed.borrow_mut().push(*n);
            self.nodes[*n].press_result
        }
        fn window_at(&self, _p: (f64, f64)) -> Option<usize> { self.window }
        fn front_window(&self) -> Option<usize> { self.front }
        fn focused(&self) -> Option<usize> { self.focused }
        fn value(&self, n: &usize) -> Option<String> { self.nodes[*n].value.clone() }
        fn secure(&self, n: &usize) -> bool { self.nodes[*n].secure }
    }

    fn el(role: &str, label: &str, frame: (f64, f64, f64, f64)) -> Element {
        Element { role: role.into(), label: label.into(), frame }
    }

    #[test]
    fn element_at_walks_up_to_button() {
        let mut nodes = vec![
            mk("AXButton", Some((0.0, 0.0, 100.0, 40.0)), "Polish", None),
            mk("AXStaticText", Some((10.0, 10.0, 50.0, 20.0)), "Polish", Some(0)),
        ];
        nodes[0].children.push(1);
        let t = FakeTree { nodes, window: None, front: None, focused: None, pressed: RefCell::new(Vec::new()) };
        let got = element_at(&t, 20.0, 15.0).unwrap();
        assert_eq!(got, el("AXButton", "Polish", (0.0, 0.0, 100.0, 40.0)));
    }

    #[test]
    fn element_at_returns_deepest_when_no_clickable_within_five() {
        // Deepest text (last, so hit finds it), five non-actionable
        // ancestors, actionable sixth above them.
        let mut nodes = vec![mk("AXButton", Some((0.0, 0.0, 100.0, 100.0)), "far up", None)];
        for i in 1..=5 {
            nodes.push(mk("AXGroup", Some((0.0, 0.0, 100.0, 100.0)), "", Some(i - 1)));
            nodes[i - 1].children.push(i);
        }
        nodes.push(mk("AXStaticText", Some((10.0, 10.0, 20.0, 10.0)), "deep", Some(5)));
        nodes[5].children.push(6);
        let t = FakeTree { nodes, window: None, front: None, focused: None, pressed: RefCell::new(Vec::new()) };
        let got = element_at(&t, 15.0, 15.0).unwrap();
        assert_eq!(got.role, "AXStaticText");
        assert_eq!(got.label, "deep");
    }

    #[test]
    fn element_at_skips_frameless_cell_and_row_for_deepest_label() {
        // Label with a frame inside a frameless cell inside a frameless
        // row: neither actionable ancestor has a frame, so the deepest
        // element (the label) is returned.
        let mut nodes = vec![
            mk("AXRow", None, "row", None),
            mk("AXCell", None, "cell", Some(0)),
            mk("AXStaticText", Some((10.0, 10.0, 106.0, 18.0)), "invoice-7731.txt", Some(1)),
        ];
        nodes[0].children.push(1);
        nodes[1].children.push(2);
        let t = FakeTree { nodes, window: None, front: None, focused: None, pressed: RefCell::new(Vec::new()) };
        let got = element_at(&t, 20.0, 15.0).unwrap();
        assert_eq!(got, el("AXStaticText", "invoice-7731.txt", (10.0, 10.0, 106.0, 18.0)));
    }

    #[test]
    fn element_at_skips_frameless_cell_for_row_with_frame() {
        // Same shape, but the row has a frame: climbing past the frameless
        // cell reaches the row.
        let mut nodes = vec![
            mk("AXRow", Some((0.0, 0.0, 200.0, 40.0)), "row", None),
            mk("AXCell", None, "cell", Some(0)),
            mk("AXStaticText", Some((10.0, 10.0, 106.0, 18.0)), "invoice-7731.txt", Some(1)),
        ];
        nodes[0].children.push(1);
        nodes[1].children.push(2);
        let t = FakeTree { nodes, window: None, front: None, focused: None, pressed: RefCell::new(Vec::new()) };
        let got = element_at(&t, 20.0, 15.0).unwrap();
        assert_eq!(got, el("AXRow", "row", (0.0, 0.0, 200.0, 40.0)));
    }

    #[test]
    fn on_top_self_dialog_and_nothing() {
        let target = el("AXButton", "Go", (0.0, 0.0, 100.0, 40.0));
        let self_tree = FakeTree {
            nodes: vec![mk("AXButton", Some((0.0, 0.0, 100.0, 40.0)), "Go", None)],
            window: None, front: None, focused: None, pressed: RefCell::new(Vec::new()),
        };
        assert!(on_top(&self_tree, &target));
        let dialog_tree = FakeTree {
            nodes: vec![mk("AXDialog", Some((0.0, 0.0, 100.0, 40.0)), "", None)],
            window: None, front: None, focused: None, pressed: RefCell::new(Vec::new()),
        };
        assert!(!on_top(&dialog_tree, &target));
        let empty = FakeTree {
            nodes: Vec::new(), window: None, front: None, focused: None, pressed: RefCell::new(Vec::new()),
        };
        assert!(on_top(&empty, &target));
    }

    #[test]
    fn press_same_role_and_frame() {
        let mut n = mk("AXButton", Some((0.0, 0.0, 100.0, 40.0)), "Go", None);
        n.press_result = Ok(());
        let t = FakeTree { nodes: vec![n], window: None, front: None, focused: None, pressed: RefCell::new(Vec::new()) };
        assert_eq!(press(&t, &el("AXButton", "Go", (0.0, 0.0, 100.0, 40.0))), Ok(()));
        assert_eq!(*t.pressed.borrow(), vec![0]);
    }

    #[test]
    fn press_moved_frame_is_different_element() {
        let t = FakeTree {
            nodes: vec![mk("AXButton", Some((0.0, 0.0, 100.0, 40.0)), "Go", None)],
            window: None, front: None, focused: None, pressed: RefCell::new(Vec::new()),
        };
        assert_eq!(press(&t, &el("AXButton", "Go", (50.0, 0.0, 100.0, 40.0))), Err("a different element is there now"));
        assert!(t.pressed.borrow().is_empty());
    }

    #[test]
    fn press_rejects_text_field() {
        let t = FakeTree {
            nodes: vec![mk("AXTextField", Some((0.0, 0.0, 100.0, 40.0)), "", None)],
            window: None, front: None, focused: None, pressed: RefCell::new(Vec::new()),
        };
        assert_eq!(press(&t, &el("AXTextField", "", (0.0, 0.0, 100.0, 40.0))), Err("not a button or link"));
    }

    #[test]
    fn press_passes_through_error() {
        let mut n = mk("AXButton", Some((0.0, 0.0, 100.0, 40.0)), "Go", None);
        n.press_result = Err("the press was refused");
        let t = FakeTree { nodes: vec![n], window: None, front: None, focused: None, pressed: RefCell::new(Vec::new()) };
        assert_eq!(press(&t, &el("AXButton", "Go", (0.0, 0.0, 100.0, 40.0))), Err("the press was refused"));
    }

    #[test]
    fn controls_near_keeps_actionable_named_within_radius_and_skips_far() {
        let mut nodes = vec![
            mk("AXWindow", Some((0.0, 0.0, 1000.0, 1000.0)), "", None),
            mk("AXButton", Some((10.0, 10.0, 50.0, 20.0)), "Near", Some(0)),
            mk("AXStaticText", Some((10.0, 50.0, 50.0, 20.0)), "Caption", Some(0)),
            mk("AXButton", Some((900.0, 900.0, 50.0, 20.0)), "Far", Some(0)),
        ];
        for c in [1, 2, 3] { nodes[0].children.push(c); }
        let t = FakeTree { nodes, window: Some(0), front: None, focused: None, pressed: RefCell::new(Vec::new()) };
        let got = controls_near(&t, (20.0, 20.0), 100.0);
        assert_eq!(got, vec![el("AXButton", "Near", (10.0, 10.0, 50.0, 20.0))]);
    }

    #[test]
    fn labelled_near_falls_back_to_front_window() {
        let mut nodes = vec![
            mk("AXWindow", Some((0.0, 0.0, 100.0, 100.0)), "", None),
            mk("AXWindow", Some((0.0, 0.0, 1000.0, 1000.0)), "", None),
            mk("AXButton", Some((500.0, 500.0, 60.0, 20.0)), "Polish", Some(1)),
        ];
        nodes[1].children.push(2);
        let t = FakeTree { nodes, window: Some(0), front: Some(1), focused: None, pressed: RefCell::new(Vec::new()) };
        let got = labelled_near(&t, (20.0, 20.0), 50.0, "Polish");
        assert_eq!(got, vec![el("AXButton", "Polish", (500.0, 500.0, 60.0, 20.0))]);
    }

    #[test]
    fn web_area_finds_big_and_ignores_small() {
        let mut nodes = vec![
            mk("AXWindow", Some((0.0, 0.0, 1000.0, 800.0)), "", None),
            mk("AXWebArea", Some((0.0, 0.0, 800.0, 600.0)), "", Some(0)),
        ];
        nodes[0].children.push(1);
        let t = FakeTree { nodes, window: None, front: Some(0), focused: None, pressed: RefCell::new(Vec::new()) };
        assert_eq!(web_area(&t), Some((0.0, 0.0, 800.0, 600.0)));

        let mut small = vec![
            mk("AXWindow", Some((0.0, 0.0, 1000.0, 800.0)), "", None),
            mk("AXWebArea", Some((0.0, 0.0, 40.0, 600.0)), "", Some(0)),
        ];
        small[0].children.push(1);
        let t = FakeTree { nodes: small, window: None, front: Some(0), focused: None, pressed: RefCell::new(Vec::new()) };
        assert_eq!(web_area(&t), None);
    }

    #[test]
    fn focused_zero_frame_with_value_and_secure() {
        let mut n = mk("AXTextField", None, "Password", None);
        n.value = Some(" s3cret ".into());
        n.secure = true;
        let t = FakeTree { nodes: vec![n], window: None, front: None, focused: Some(0), pressed: RefCell::new(Vec::new()) };
        let (e, value, secure) = focused(&t).unwrap();
        assert_eq!(e, el("AXTextField", "Password", (0.0, 0.0, 0.0, 0.0)));
        assert_eq!(value.as_deref(), Some(" s3cret "));
        assert!(secure);
    }
}
