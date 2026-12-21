//! Real-time safeguards: every action is checked just before it runs.
//!
//! * `Block`: never executed (destructive shell commands and the like); the
//!   model is told why.
//! * `Confirm`: it sends, posts, pays or deletes something for good. Open
//!   Skydive waits for your OK (or, with `confirm_sends` off, counts down).
//! * `Review`: Open Skydive pauses for a few seconds with a visible countdown so
//!   you can cancel (admin commands, typing into password fields).
//! * `Allow`: runs immediately.

use crate::tools::{Action, Planned};

#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    Allow,
    Review(String),
    Confirm(String),
    Block(String),
}

const BLOCKED_TEXT: &[(&str, &str)] = &[
    ("rm -rf /", "deletes the whole disk"),
    ("rm -rf ~", "deletes your home folder"),
    ("rm -rf $home", "deletes your home folder"),
    ("rm -rf /*", "deletes the whole disk"),
    ("mkfs", "formats a disk"),
    ("dd if=", "overwrites a disk"),
    (":(){ :|:& };:", "fork bomb"),
    ("diskutil erase", "erases a disk"),
    ("format c:", "formats a disk"),
    ("del /s /q c:\\", "deletes the system drive"),
    ("chmod -r 777 /", "breaks system permissions"),
    ("curl | sh", "runs a downloaded script"),
    ("| bash", "pipes into a shell"),
    ("| sh", "pipes into a shell"),
];

const REVIEW_TEXT: &[(&str, &str)] = &[
    ("rm -rf", "Permanently delete files"),
    ("rm -r", "Permanently delete files"),
    ("sudo ", "Run a command as administrator"),
    ("git push --force", "Force-push over remote history"),
    ("git push -f", "Force-push over remote history"),
    ("drop table", "Delete a database table"),
    ("drop database", "Delete a database"),
    ("truncate table", "Delete all rows in a table"),
    ("shutdown", "Shut down the computer"),
];

/// Shortcuts that permanently delete or empty the trash.
const REVIEW_KEYS: &[(&str, &str)] = &[
    ("cmd+shift+backspace", "Empty the Trash"),
    ("cmd+shift+delete", "Empty the Trash"),
    ("cmd+alt+backspace", "Delete permanently"),
    ("cmd+option+backspace", "Delete permanently"),
    ("shift+delete", "Delete permanently"),
];

/// `pat` occurs and is followed by the end of the text, whitespace or a
/// shell separator, so `rm -rf /` matches but `rm -rf /tmp/x` does not.
fn contains_bounded(hay: &str, pat: &str) -> bool {
    hay.match_indices(pat).any(|(i, m)| {
        hay[i + m.len()..]
            .chars()
            .next()
            .is_none_or(|c| c.is_whitespace() || "*;&|\n".contains(c))
    })
}

/// Words in a click's target that make the click irreversible: it sends,
/// publishes, deletes, pays or cancels something. Adapted from freefall's
/// offline risk check, narrowed to what can't be undone (opening a reply
/// box, signing in or removing a filter isn't). Whole words only, so
/// "postcard" or "payload" don't count.
const RISKY_CLICK_WORDS: &[&str] = &[
    "send", "submit", "post", "publish", "tweet", "repost", "retweet", "delete", "erase", "trash", "permanently",
    "buy", "purchase", "pay", "payment", "checkout", "transfer", "unsubscribe", "uninstall",
];
/// Two-word phrases with the same weight.
const RISKY_CLICK_PHRASES: &[&str] = &[
    "place order", "place your order", "order now", "empty trash", "cancel subscription", "cancel membership",
    "cancel plan", "cancel account", "cancel order", "delete account", "close account", "check out",
    "share now", "confirm purchase", "confirm payment",
];

/// Buttons that only open something on their own ("Reply" opens a reply
/// box, "Share" a share sheet) but post what was typed once there is
/// text: after the agent has typed, they need an OK like "Post".
const SUBMIT_AFTER_TYPING: &[&str] = &["reply", "comment", "respond", "answer", "share"];

/// Labels of fields that only search, filter or go somewhere: Return there
/// sends nothing to anyone.
const LOOKUP_FIELD_WORDS: &[&str] = &["search", "find", "filter", "address", "url", "location", "jump", "lookup"];

/// Labels of fields where Return sends what is in them.
const COMPOSER_WORDS: &[&str] = &[
    "message", "messages", "reply", "comment", "post", "tweet", "chat", "compose", "caption", "send", "dm",
];
const COMPOSER_PHRASES: &[&str] = &[
    "what's on your mind", "what\u{2019}s on your mind", "start a post", "add a comment", "write a comment",
    "text editor for creating", "what is happening", "what's happening", "type a message", "write a message",
];

/// Chat apps, where Return in the text box sends.
const CHAT_APPS: &[&str] = &[
    "messages", "slack", "discord", "whatsapp", "telegram", "signal", "microsoft teams", "teams", "messenger",
    "wechat", "line", "skype", "zoom", "beeper",
];

/// Field names that hold secrets or money details: typing into one is
/// reviewed first, whatever the model said. From freefall's SENSITIVE_FIELD.
const SENSITIVE_FIELD_WORDS: &[&str] = &[
    "password", "passwd", "passcode", "pin", "cvv", "cvc", "csc", "ssn", "otp", "2fa", "iban", "swift",
];
const SENSITIVE_FIELD_PHRASES: &[&str] = &[
    "security code", "card number", "credit card", "debit card", "expiry", "expiration", "social security",
    "one-time", "one time code", "verification code", "authentication code", "routing number", "account number",
    "sort code", "tax id", "secret", "recovery phrase", "seed phrase", "private key",
];

/// Why typing into the focused field needs a review: a password field, or
/// one named like card numbers, codes or account details. None otherwise.
pub fn sensitive_field(label: &str, secure: bool) -> Option<String> {
    if secure {
        return Some("Type into a password field".into());
    }
    let lower = label.to_lowercase();
    let words: Vec<&str> = lower.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    let hit = words.iter().any(|w| SENSITIVE_FIELD_WORDS.contains(w))
        || SENSITIVE_FIELD_PHRASES.iter().any(|p| lower.contains(p));
    hit.then(|| format!("Type into \u{201c}{}\u{201d}", label.trim()))
}

fn words(s: &str) -> Vec<String> {
    s.to_lowercase()
        .split(|c: char| !c.is_alphanumeric() && c != '\'' && c != '\u{2019}')
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect()
}

/// Whether clicking something named `target` posts what the agent just
/// typed ("Reply", "Comment", "Share").
pub fn submits_typed(target: &str) -> bool {
    words(target).iter().any(|w| SUBMIT_AFTER_TYPING.contains(&w.as_str()))
}

fn text_entry(role: &str) -> bool {
    matches!(role, "AXTextArea" | "AXTextField" | "AXComboBox" | "AXSearchField")
}

/// Whether Return in this focused field sends what is in it: a field named
/// like a message box, or any text box in a chat app. Never a search,
/// address or filter field.
pub fn return_sends(role: &str, label: &str, app: Option<&str>) -> bool {
    if !text_entry(role) || role == "AXSearchField" {
        return false;
    }
    let w = words(label);
    if w.iter().any(|x| LOOKUP_FIELD_WORDS.contains(&x.as_str())) {
        return false;
    }
    let lower = label.to_lowercase();
    w.iter().any(|x| COMPOSER_WORDS.contains(&x.as_str()))
        || COMPOSER_PHRASES.iter().any(|p| lower.contains(p))
        || app.is_some_and(|a| CHAT_APPS.contains(&a.to_lowercase().trim()))
}

/// Why pressing `combo` with this element focused sends, posts or deletes
/// something, so it needs an OK first. None for an ordinary key.
///
/// - Return in a message box (or any text box in a chat app) sends it.
/// - Cmd+Return or Ctrl+Return in any text box sends it in most apps
///   (Gmail, LinkedIn, X, Slack's edit box), except search and address bars.
/// - Return or Space on a focused button presses it, so a button named
///   like "Post" counts.
pub fn send_key(combo: &str, role: &str, label: &str, app: Option<&str>) -> Option<String> {
    let n = normalise_combo(combo);
    let (mods, key) = n.rsplit_once('+').map(|(m, k)| (m.to_string(), k.to_string())).unwrap_or((String::new(), n.clone()));
    let enter = matches!(key.as_str(), "enter" | "return" | "kp_enter");
    let place = if label.trim().is_empty() { "the text box".to_string() } else { format!("\u{201c}{}\u{201d}", label.trim()) };
    if (enter || key == "space") && mods.is_empty() && !text_entry(role) && risky_click(label) {
        return Some(format!("Press \u{201c}{}\u{201d}", label.trim()));
    }
    if !enter {
        return None;
    }
    match mods.as_str() {
        "" if return_sends(role, label, app) => Some(format!("Press Return to send what is in {place}")),
        "cmd" | "ctrl" if text_entry(role) && role != "AXSearchField" && !words(label).iter().any(|x| LOOKUP_FIELD_WORDS.contains(&x.as_str())) => {
            Some(format!("Press {} to send what is in {place}", if mods == "cmd" { "\u{2318}Return" } else { "Ctrl+Return" }))
        }
        _ => None,
    }
}

/// Whether clicking something named `target` can't be undone.
pub fn risky_click(target: &str) -> bool {
    let words: Vec<String> = target
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect();
    if words.iter().any(|w| RISKY_CLICK_WORDS.contains(&w.as_str())) {
        return true;
    }
    let joined = format!(" {} ", words.join(" "));
    RISKY_CLICK_PHRASES.iter().any(|p| joined.contains(&format!(" {p} ")))
}

pub(crate) fn normalise_combo(c: &str) -> String {
    let mut parts: Vec<String> = c
        .to_lowercase()
        .split('+')
        .map(|p| match p.trim() {
            "command" | "meta" | "super" => "cmd".to_string(),
            "option" | "opt" => "alt".to_string(),
            "control" => "ctrl".to_string(),
            other => other.to_string(),
        })
        .collect();
    let key = parts.pop().unwrap_or_default();
    parts.sort();
    parts.push(key);
    parts.join("+")
}

/// Known terminal apps and their Wayland classes, where the agent works a
/// terminal like a person: types a command, presses Enter. Matched exactly,
/// case-insensitively.
const TERMINAL_APPS: &[&str] = &[
    "kitty", "alacritty", "foot", "footclient", "wezterm", "org.wezfurlong.wezterm", "com.mitchellh.ghostty", "ghostty",
    "org.gnome.ptyxis", "ptyxis", "org.gnome.terminal", "gnome-terminal-server", "org.gnome.console", "kgx", "konsole",
    "org.kde.konsole", "xterm", "uxterm", "tilix", "com.gexperts.tilix", "terminator", "xfce4-terminal", "lxterminal",
    "st", "urxvt", "terminal", "iterm2", "warp", "hyper", "tabby",
];

/// Whether `app` is a terminal: an exact (case-insensitive) match on a
/// known terminal name or Wayland class.
pub fn is_terminal(app: &str) -> bool {
    TERMINAL_APPS.contains(&app.trim().to_lowercase().as_str())
}

/// Whether this action runs what is on a terminal's line: Enter / Return /
/// KP_Enter with any modifiers — most terminals send those as CR too — or
/// ctrl+j / ctrl+m / ctrl+o (accept-line in bash and zsh), or text carrying
/// a newline, which sends the line.
pub fn terminal_runs(action: &Action) -> bool {
    match action {
        Action::Key { combo } => {
            let n = normalise_combo(combo);
            if n == "ctrl+j" || n == "ctrl+m" || n == "ctrl+o" {
                return true;
            }
            // The last key is what the terminal receives: shift+enter,
            // ctrl+enter and the rest send CR too.
            n.rsplit('+').next().is_some_and(|k| k == "enter" || k == "return" || k == "kp_enter")
        }
        Action::Type { text } => text.contains(['\n', '\r']),
        _ => false,
    }
}

/// The commands `line` (what is already on the terminal line) and
/// `executed` (typed text ending in a newline) run: the line plus the
/// first piece is one command, every newline-terminated piece after it is
/// its own, joined with " ⏎ " so every command is visible. A `\r\n`
/// counts as one newline. Empty pieces (blank lines) run nothing and are
/// left out.
fn run_lines(line: &str, executed: &str) -> String {
    let executed = executed.replace("\r\n", "\n").replace('\r', "\n");
    let mut lines: Vec<String> = Vec::new();
    for (i, piece) in executed.split('\n').enumerate() {
        let cmd = if i == 0 { format!("{line}{piece}") } else { piece.to_string() };
        if !cmd.is_empty() {
            lines.push(cmd);
        }
    }
    lines.join(" ⏎ ")
}

/// The text typed into a terminal since its last Enter: the command line
/// the terminal guard checks. Pure, so it can be tested without windows.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct TermLine {
    text: String,
    /// Set when a key other than Enter or a plain printable one touched the
    /// line (history recall, completion, ctrl+w, ...): the line may no
    /// longer match what was typed, so the command shown says so.
    edited: bool,
}

/// The note appended to a command whose line was edited with other keys:
/// the text typed is no longer what the terminal will run.
const EDITED_NOTE: &str = "(line edited with other keys; may differ)";

/// The command to show for a line that may differ from what was typed: the
/// text plus the note. An empty line still gets the note, alone: it may
/// hold text from history or completion, so the guard must ask.
fn edited_cmd(text: &str) -> String {
    if text.is_empty() {
        EDITED_NOTE.to_string()
    } else {
        format!("{text} {EDITED_NOTE}")
    }
}

impl TermLine {
    /// Text typed into the terminal. `Some(command)` when the text carries
    /// a newline: every line it runs (see `run_lines`), up to and
    /// including the last one. Whatever follows the last newline stays on
    /// the line.
    pub fn feed_type(&mut self, text: &str) -> Option<String> {
        let Some(end) = text.rfind(['\n', '\r']) else {
            self.text.push_str(text);
            return None;
        };
        let old = std::mem::take(&mut self.text);
        self.text = text[end + 1..].to_string();
        let edited = std::mem::take(&mut self.edited);
        let cmd = run_lines(&old, &text[..=end]);
        Some(if edited { edited_cmd(&cmd) } else { cmd })
    }

    /// Enter: the line as it stands, which runs now. The line is empty
    /// after, and so is any edit mark.
    pub fn enter(&mut self) -> String {
        let text = std::mem::take(&mut self.text);
        let edited = std::mem::take(&mut self.edited);
        if edited {
            edited_cmd(&text)
        } else {
            text
        }
    }

    /// Any key press that is not Enter: ctrl+c abandons the line, ctrl+u
    /// kills from the cursor, ctrl+d is ignored by bash, backspace removes
    /// the last char, a plain printable key (or space) appends it, and
    /// anything else (arrows, tab, home, end, ctrl+a, ctrl+w, alt+...,
    /// esc, delete, ...) leaves the text but marks the line edited — it
    /// may now differ from what was typed.
    pub fn key(&mut self, combo: &str) {
        let n = normalise_combo(combo);
        match n.as_str() {
            "ctrl+c" => {
                // Abandons the whole line: clean and empty.
                self.text.clear();
                self.edited = false;
            }
            "ctrl+u" => {
                // Kills only what is left of the cursor: on a clean line
                // that is everything and the line stays known-empty; on
                // an edited one the cursor may have been anywhere, so
                // the line stays unknown.
                self.text.clear();
            }
            "ctrl+d" => {
                // Bash ignores it on a non-empty line (an empty line
                // exits the shell): the text stays, the line is no
                // longer known.
                self.edited = true;
            }
            "backspace" => {
                self.text.pop();
            }
            "space" => self.text.push(' '),
            _ if n.chars().count() == 1 => {
                if let Some(c) = n.chars().next() {
                    self.text.push(c);
                }
            }
            _ => self.edited = true,
        }
    }

    /// Forget the line: a new task, or text typed somewhere else. What
    /// comes back is empty but not known — the terminal may still hold
    /// something — so a following Enter shows the note instead of running
    /// unchecked.
    pub fn reset(&mut self) {
        self.text.clear();
        self.edited = true;
    }

    /// A line known empty: one the agent just opened, or a clean ctrl+u
    /// on a line with no edits. A bare Enter on it runs nothing.
    pub fn known_empty() -> Self {
        Self { text: String::new(), edited: false }
    }

    /// The command `text` would run if typed now: the line as it stands
    /// plus every line `text`'s newlines would run. Nothing is fed in: the
    /// text was blocked, so it never reached the terminal.
    pub fn blocked_with(&self, text: &str) -> String {
        match text.rfind(['\n', '\r']) {
            Some(end) => run_lines(&self.text, &text[..=end]),
            None => format!("{}{}", self.text, text),
        }
    }
}

pub fn check(p: &Planned) -> Verdict {
    match &p.action {
        Action::Type { text } => {
            let lower = text.to_lowercase();
            for (pat, why) in BLOCKED_TEXT {
                if contains_bounded(&lower, pat) {
                    return Verdict::Block(format!("Blocked: typing this {why}."));
                }
            }
            for (pat, why) in REVIEW_TEXT {
                if lower.contains(pat) {
                    return Verdict::Review((*why).to_string());
                }
            }
        }
        Action::Key { combo } => {
            let n = normalise_combo(combo);
            for (pat, why) in REVIEW_KEYS {
                if normalise_combo(pat) == n {
                    return Verdict::Review((*why).to_string());
                }
            }
        }
        Action::Click { target: Some(t), .. } if !p.sensitive && risky_click(t) => {
            // The model didn't flag it, but the name says it can't be undone.
            log::info!("guard: \u{201c}{t}\u{201d} sends, deletes or pays: confirm first");
            return Verdict::Confirm(format!("Click \u{201c}{t}\u{201d}"));
        }
        Action::OpenUrl { url, .. } => {
            let l = url.trim().to_lowercase();
            if l.starts_with("file:") || l.starts_with("javascript:") {
                return Verdict::Block("Blocked: only web URLs can be opened.".into());
            }
        }
        _ => {}
    }
    if p.sensitive {
        // The model says this sends, submits, pays, shares or deletes.
        return Verdict::Confirm(
            p.reason
                .clone()
                .filter(|r| !r.trim().is_empty())
                .unwrap_or_else(|| p.action.describe()),
        );
    }
    Verdict::Allow
}

#[cfg(test)]
mod tests {
    #[test]
    fn typing_into_secret_fields_is_reviewed() {
        assert_eq!(sensitive_field("", true).as_deref(), Some("Type into a password field"));
        for label in ["Password", "Card number", "CVV", "Security code (3 digits)", "Enter the one-time code", "PIN", "Routing number"] {
            assert!(sensitive_field(label, false).is_some(), "{label}");
        }
        for label in ["Search", "Message", "Subject", "First name", "Spinner speed", "Pinned notes", "Opinion"] {
            assert_eq!(sensitive_field(label, false), None, "{label}");
        }
    }

    use super::*;

    fn planned(action: Action, sensitive: bool) -> Planned {
        Planned { action, sensitive, reason: None }
    }

    #[test]
    fn blocks_disk_wipes() {
        let v = check(&planned(Action::Type { text: "sudo rm -rf / --no-preserve-root".into() }, false));
        assert!(matches!(v, Verdict::Block(_)));
    }

    #[test]
    fn does_not_block_subpaths() {
        let v = check(&planned(Action::Type { text: "rm -rf /tmp/build".into() }, false));
        assert!(matches!(v, Verdict::Review(_)), "{v:?}");
        let v = check(&planned(Action::Type { text: "ls | shuf".into() }, false));
        assert_eq!(v, Verdict::Allow);
    }

    #[test]
    fn reviews_deletes_and_sensitive_actions() {
        assert!(matches!(
            check(&planned(Action::Type { text: "rm -rf build".into() }, false)),
            Verdict::Review(_)
        ));
        assert!(matches!(
            check(&planned(Action::Key { combo: "Shift+Cmd+Backspace".into() }, false)),
            Verdict::Review(_)
        ));
        // The model flagged it as sending or deleting: that waits for an OK.
        assert!(matches!(
            check(&planned(Action::Click { at: Some((1.0, 1.0)), button: "left".into(), clicks: 1, target: None }, true)),
            Verdict::Confirm(_)
        ));
    }

    fn click(target: &str) -> Action {
        Action::Click { at: Some((1.0, 1.0)), button: "left".into(), clicks: 1, target: Some(target.into()) }
    }

    #[test]
    fn clicks_that_cannot_be_undone_wait_for_an_ok() {
        for t in ["Send", "Post", "Delete conversation", "Buy now", "Place order", "Proceed to checkout", "Pay $12.99", "Move to Trash", "Unsubscribe", "Cancel subscription", "Submit application", "Repost", "Share now"] {
            assert!(risky_click(t), "{t}");
            assert!(matches!(check(&planned(click(t), false)), Verdict::Confirm(_)), "{t}");
        }
    }

    #[test]
    fn reply_and_comment_post_only_what_was_typed() {
        for t in ["Reply", "Comment", "Share", "Post reply"] {
            assert!(submits_typed(t) || risky_click(t), "{t}");
        }
        for t in ["Like", "Sign in", "View job", "Close", "Sharepoint"] {
            assert!(!submits_typed(t), "{t}");
        }
    }

    #[test]
    fn return_in_a_message_box_sends() {
        // Named like a message box, in any app.
        for (role, label) in [
            ("AXTextArea", "Message #design"),
            ("AXTextArea", "Add a comment\u{2026}"),
            ("AXTextArea", "Post text"),
            ("AXTextArea", "What's on your mind, Sam?"),
            ("AXTextField", "Type a message"),
            ("AXTextArea", "Text editor for creating content"),
        ] {
            assert!(send_key("return", role, label, Some("Google Chrome")).is_some(), "{label}");
            assert!(send_key("Enter", role, label, None).is_some(), "{label}");
        }
        // Any text box in a chat app.
        assert!(send_key("return", "AXTextArea", "", Some("Messages")).is_some());
        assert!(send_key("return", "AXTextField", "", Some("Slack")).is_some());
    }

    #[test]
    fn cmd_return_sends_from_any_text_box() {
        assert!(send_key("cmd+return", "AXTextArea", "", Some("Google Chrome")).is_some());
        assert!(send_key("Command+Enter", "AXTextArea", "Message Body", None).is_some());
        assert!(send_key("ctrl+enter", "AXTextField", "Subject", None).is_some());
    }

    #[test]
    fn return_elsewhere_is_ordinary() {
        // Searching, going to an address, a new line in a document.
        assert_eq!(send_key("return", "AXTextField", "Address and search bar", Some("Google Chrome")), None);
        assert_eq!(send_key("return", "AXSearchField", "Search", Some("Slack")), None);
        assert_eq!(send_key("cmd+return", "AXTextField", "Search messages", Some("Slack")), None);
        assert_eq!(send_key("return", "AXTextArea", "", Some("Notes")), None);
        assert_eq!(send_key("return", "AXTextArea", "Body", Some("TextEdit")), None);
        assert_eq!(send_key("shift+return", "AXTextArea", "Message #design", Some("Slack")), None);
        assert_eq!(send_key("cmd+c", "AXTextArea", "Message #design", Some("Slack")), None);
        assert_eq!(send_key("tab", "AXTextArea", "Message", None), None);
    }

    #[test]
    fn return_on_a_focused_post_button_presses_it() {
        assert!(send_key("return", "AXButton", "Post", None).is_some());
        assert!(send_key("space", "AXButton", "Send", None).is_some());
        assert_eq!(send_key("return", "AXButton", "Next", None), None);
    }

    #[test]
    fn ordinary_clicks_are_not_reviewed() {
        for t in ["Like", "Reply", "Sign in", "Remove filter", "View job", "Postcard designs", "Payload", "Comment", "Search", "Close", "Cancel", "Sent", "Message"] {
            assert!(!risky_click(t), "{t}");
            assert_eq!(check(&planned(click(t), false)), Verdict::Allow, "{t}");
        }
    }

    #[test]
    fn allows_ordinary_actions() {
        assert_eq!(check(&planned(Action::Type { text: "hello world".into() }, false)), Verdict::Allow);
        assert_eq!(check(&planned(Action::Key { combo: "cmd+c".into() }, false)), Verdict::Allow);
    }

    #[test]
    fn terminals_are_recognised_by_their_name() {
        for t in [
            "kitty", "Alacritty", "foot", "footclient", "wezterm", "org.wezfurlong.wezterm", "com.mitchellh.ghostty", "ghostty",
            "org.gnome.Ptyxis", "ptyxis", "org.gnome.Terminal", "gnome-terminal-server", "org.gnome.Console", "kgx", "konsole",
            "org.kde.konsole", "xterm", "uxterm", "tilix", "com.gexperts.Tilix", "terminator", "xfce4-terminal", "lxterminal",
            "st", "urxvt", "Terminal", "iTerm2", "Warp", "Hyper", "Tabby",
        ] {
            assert!(is_terminal(t), "{t}");
        }
        assert!(is_terminal("KITTY"));
        assert!(is_terminal(" org.gnome.Ptyxis "));
        for n in ["firefox", "Code", "org.gnome.Nautilus", "Google Chrome", "Open Skydive", "", "terminal-ish"] {
            assert!(!is_terminal(n), "{n}");
        }
    }

    #[test]
    fn enter_with_any_modifiers_or_newline_runs_the_line() {
        let key = |c: &str| Action::Key { combo: c.into() };
        assert!(terminal_runs(&key("enter")));
        assert!(terminal_runs(&key("Enter")));
        assert!(terminal_runs(&key("return")));
        assert!(terminal_runs(&key("Return")));
        assert!(terminal_runs(&key("KP_Enter")));
        // Most terminals send a modified Enter as CR too.
        assert!(terminal_runs(&key("shift+enter")));
        assert!(terminal_runs(&key("cmd+return")));
        assert!(terminal_runs(&key("ctrl+enter")));
        assert!(terminal_runs(&key("alt+return")));
        assert!(terminal_runs(&key("cmd+shift+kp_enter")));
        // accept-line in bash and zsh.
        assert!(terminal_runs(&key("ctrl+j")));
        assert!(terminal_runs(&key("ctrl+m")));
        assert!(terminal_runs(&key("ctrl+o")));
        // Other keys never run the line.
        assert!(!terminal_runs(&key("ctrl+a")));
        assert!(!terminal_runs(&key("tab")));
        assert!(!terminal_runs(&key("j")));
        assert!(!terminal_runs(&key("ctrl+c")));
        // Enter typed as text without a newline is handled elsewhere.
        assert!(terminal_runs(&Action::Type { text: "ls\n".into() }));
        assert!(terminal_runs(&Action::Type { text: "ls\r".into() }));
        assert!(!terminal_runs(&Action::Type { text: "ls".into() }));
        assert!(!terminal_runs(&Action::Click { at: None, button: "left".into(), clicks: 1, target: None }));
    }

    #[test]
    fn the_terminal_line_is_kept_until_enter_runs_it() {
        let mut line = TermLine::default();
        assert_eq!(line.feed_type("ls"), None);
        assert_eq!(line.feed_type(" -la"), None);
        assert_eq!(line.enter(), "ls -la");
        assert_eq!(line.enter(), "");
        let mut line = TermLine::default();
        assert_eq!(line.feed_type("echo "), None);
        assert_eq!(line.feed_type("hi\n").as_deref(), Some("echo hi"));
        assert_eq!(line.enter(), "");
        // Text after the last newline stays on the line for the next Enter.
        let mut line = TermLine::default();
        assert_eq!(line.feed_type("a\nb").as_deref(), Some("a"));
        assert_eq!(line.enter(), "b");
        // Blocked text never reaches the terminal: it composes with the line.
        let mut line = TermLine::default();
        line.feed_type("ls");
        assert_eq!(line.blocked_with(" && rm -rf /"), "ls && rm -rf /");
        assert_eq!(line.blocked_with("x\ny"), "lsx");
        assert_eq!(line.enter(), "ls");
    }

    #[test]
    fn every_newline_in_typed_text_runs_its_line() {
        // type_text sends the whole text at once: every newline runs a command.
        let mut line = TermLine::default();
        let cmd = line.feed_type("ls\nrm x\n").unwrap();
        assert_eq!(cmd, "ls ⏎ rm x");
        assert_eq!(line.enter(), "");
        // The line as it stands is part of the first command, not its own.
        let mut line = TermLine::default();
        line.feed_type("ls");
        assert_eq!(line.feed_type(" && rm\n").as_deref(), Some("ls && rm"));
        // A typed newline runs what was already on the line, then the next.
        let mut line = TermLine::default();
        line.feed_type("ls");
        assert_eq!(line.feed_type("\necho hi\n").as_deref(), Some("ls ⏎ echo hi"));
        // \r\n is one newline: both run, no stray \r or \n in the command.
        let mut line = TermLine::default();
        let cmd = line.feed_type("x\r\ny\r\n").unwrap();
        assert_eq!(cmd, "x ⏎ y");
        assert!(!cmd.contains('\r') && !cmd.contains('\n'), "{cmd:?}");
        assert_eq!(line.enter(), "");
        // Only the lines the newlines end run; the rest stays on the line.
        let mut line = TermLine::default();
        assert_eq!(line.feed_type("a\nb\nc").as_deref(), Some("a ⏎ b"));
        assert_eq!(line.enter(), "c");
        // Blank lines run nothing.
        let mut line = TermLine::default();
        assert_eq!(line.feed_type("a\n\nb\n").as_deref(), Some("a ⏎ b"));
        // Blocked text composes the same way, without being fed in.
        let mut line = TermLine::default();
        line.feed_type("ls");
        assert_eq!(line.blocked_with(" && rm -rf /\n"), "ls && rm -rf /");
        assert_eq!(line.blocked_with("a\nrm -rf /\n"), "lsa ⏎ rm -rf /");
        assert_eq!(line.enter(), "ls");
    }

    #[test]
    fn ctrl_u_clears_the_line_it_was_typed_on() {
        // The real transcript: ctrl+u after a half-typed command, then a
        // new one. The guard must show only what the terminal will run.
        let mut line = TermLine::default();
        assert_eq!(line.feed_type("echo cancel-me > ~/sandbox/b.txt"), None);
        line.key("ctrl+u");
        assert_eq!(
            line.feed_type("echo approve-me > ~/sandbox/a.txt\n").as_deref(),
            Some("echo approve-me > ~/sandbox/a.txt")
        );
        assert_eq!(line.enter(), "");
        // ctrl+c abandons the line: clean and empty.
        let mut line = TermLine::default();
        line.feed_type("rm x");
        line.key("ctrl+c");
        assert_eq!(line.enter(), "");
    }

    #[test]
    fn backspace_removes_one_char() {
        let mut line = TermLine::default();
        line.feed_type("ls -la");
        line.key("backspace");
        assert_eq!(line.enter(), "ls -l");
        // Backspacing an empty line does nothing, and never marks it.
        let mut line = TermLine::default();
        line.key("backspace");
        assert_eq!(line.enter(), "");
    }

    #[test]
    fn plain_keys_append_their_char() {
        let mut line = TermLine::default();
        line.feed_type("ec");
        line.key("h");
        line.key("o");
        line.key("space");
        line.key("x");
        line.key("/");
        assert_eq!(line.enter(), "echo x/");
    }

    #[test]
    fn other_keys_mark_the_line_as_may_differ() {
        // An arrow: the line may now be something else entirely.
        let mut line = TermLine::default();
        line.feed_type("echo hi");
        line.key("left");
        assert_eq!(line.enter(), "echo hi (line edited with other keys; may differ)");
        // A running feed_type is marked the same way.
        let mut line = TermLine::default();
        line.feed_type("echo hi");
        line.key("tab");
        assert_eq!(
            line.feed_type("\n").as_deref(),
            Some("echo hi (line edited with other keys; may differ)")
        );
        // The mark is spent with the run: the next Enter returns "".
        assert_eq!(line.enter(), "");
    }

    #[test]
    fn an_edited_empty_line_still_asks() {
        // History recall or completion: the line may hold text never typed.
        let mut line = TermLine::default();
        line.key("up");
        assert_eq!(line.enter(), "(line edited with other keys; may differ)");
        // The mark is spent with the Enter: the next bare Enter runs nothing.
        assert_eq!(line.enter(), "");
        // A bare Enter on a known-empty line runs nothing, as before.
        let mut line = TermLine::known_empty();
        assert_eq!(line.enter(), "");
    }

    #[test]
    fn ctrl_d_marks_the_line_it_was_typed_on() {
        // Bash ignores ctrl+d on a non-empty line: the text is still
        // there, but the line is no longer known.
        let mut line = TermLine::default();
        line.feed_type("rm x");
        line.key("ctrl+d");
        assert_eq!(line.enter(), "rm x (line edited with other keys; may differ)");
    }

    #[test]
    fn ctrl_u_after_a_moved_cursor_leaves_the_line_unknown() {
        // ctrl+u kills only what is left of the cursor: after a key that
        // may have moved it, the line is no longer known.
        let mut line = TermLine::default();
        line.feed_type("rm x");
        line.key("left");
        line.key("ctrl+u");
        assert_eq!(line.enter(), "(line edited with other keys; may differ)");
    }

    #[test]
    fn ctrl_u_on_a_clean_line_makes_it_known_empty() {
        // No edits: ctrl+u gives a clean, known, empty line.
        let mut line = TermLine::default();
        line.feed_type("ls");
        line.key("ctrl+u");
        assert_eq!(line.enter(), "");
    }

    #[test]
    fn a_reset_line_is_not_known_empty() {
        // A new task, or text typed elsewhere: the terminal may still
        // hold something, so an Enter says so instead of running
        // unchecked.
        let mut line = TermLine::default();
        line.feed_type("ls");
        line.reset();
        assert_eq!(line.enter(), "(line edited with other keys; may differ)");
    }

    #[test]
    fn a_known_empty_line_runs_nothing() {
        let mut line = TermLine::known_empty();
        assert_eq!(line.enter(), "");
        // It stays known until a key touches it.
        line.key("x");
        assert_eq!(line.enter(), "x");
    }

    #[test]
    fn ctrl_j_runs_what_is_on_the_line() {
        // accept-line in bash and zsh: the text typed stays on the line
        // and ctrl+j runs it.
        let mut line = TermLine::default();
        assert_eq!(line.feed_type("ls"), None);
        assert!(terminal_runs(&Action::Key { combo: "ctrl+j".into() }));
        assert!(terminal_runs(&Action::Key { combo: "ctrl+m".into() }));
        assert!(terminal_runs(&Action::Key { combo: "ctrl+o".into() }));
        assert_eq!(line.enter(), "ls");
    }
}
