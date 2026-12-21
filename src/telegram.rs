//! Telegram: give Open Skydive tasks from your phone, from anywhere.
//!
//! With a bot token from @BotFather in Settings → Phone, the app asks
//! Telegram for new messages (outbound HTTPS only: no open port, no shared
//! Wi-Fi, no VPN) and:
//! - runs a text message as a task, as if it were typed into the chat;
//! - transcribes a voice note with the speech engine from Settings and runs
//!   it (needs `ffmpeg` to decode Telegram's audio);
//! - sends what it is doing (one message, edited as steps go), its answers,
//!   and a screenshot when a task ends;
//! - asks before a sensitive action with Approve / Cancel buttons and, for a
//!   task from the phone, waits for the answer instead of counting down;
//! - `/screen`, `/stop`, `/status`, `/new`.
//!
//! Only one chat is obeyed: the first private chat to send the code shown in
//! Settings. Messages from any other chat get no answer. The pairing is kept
//! in the data folder (readable by this user only) and is tied to the bot:
//! a new token needs a new pairing. Messages and screenshots pass through
//! Telegram's servers; private mode applies to every screenshot sent.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use crossbeam_channel::Sender;
use parking_lot::Mutex;
use serde_json::{Value, json};

use crate::agent::AgentCmd;
use crate::capture::LiveFeed;
use crate::config::Config;
use crate::shared::{FeedKind, Shared, Status};

const API: &str = "https://api.telegram.org";
/// Long-poll wait, seconds.
const POLL: u64 = 20;
/// Pairing codes: no 0/O or 1/I to misread.
const CODE_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
const CODE_LEN: usize = 8;
/// Wrong codes before the code changes.
const WRONG_CODES: u32 = 5;
/// A message older than this (sent while the Mac was off or asleep) is not
/// run: a task from hours ago may no longer be wanted.
const STALE_SECS: i64 = 120;
/// Telegram's limit is 4096 characters.
const MAX_TEXT: usize = 3800;
/// Step lines kept in the progress message.
const PROGRESS_LINES: usize = 12;

const HELP: &str = "Send me a task, typed or as a voice note, and I'll do it on your Mac.\n\n\
/screen  a screenshot now\n/status  what I'm doing\n/stop  stop the task\n/new  start a new conversation";

/// What Settings shows.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum Pairing {
    #[default]
    Off,
    Connecting,
    /// Waiting for the code from a phone.
    Waiting { bot: String, code: String },
    Paired { bot: String, who: String },
    Error(String),
}

static STATE: Mutex<Pairing> = Mutex::new(Pairing::Off);
static UNPAIR: AtomicBool = AtomicBool::new(false);
/// The current task came from the phone.
static FROM_PHONE: AtomicBool = AtomicBool::new(false);
/// The paired chat, for the sender thread.
static LINK: Mutex<Option<Link>> = Mutex::new(None);
/// Texts the phone sent, so they aren't echoed back as "at the Mac".
static PHONE_TEXTS: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());

pub fn pairing() -> Pairing {
    STATE.lock().clone()
}

/// Forget the paired phone (a new code is shown).
pub fn unpair() {
    UNPAIR.store(true, SeqCst);
}

/// A review should wait for the phone instead of counting down.
pub fn hold_reviews() -> bool {
    FROM_PHONE.load(SeqCst) && LINK.lock().is_some()
}

pub fn start(shared: Arc<Shared>, agent: Sender<AgentCmd>, feed: Arc<LiveFeed>) {
    let out = shared.clone();
    let _ = std::thread::Builder::new().name("telegram".into()).spawn(move || receive(shared, agent, feed));
    let _ = std::thread::Builder::new().name("telegram-out".into()).spawn(move || report(out));
}

// ----------------------------------------------------------------------
// The bot API
// ----------------------------------------------------------------------

#[derive(Clone)]
struct Bot {
    http: reqwest::blocking::Client,
    token: String,
}

/// A reqwest error without its URL: the URL holds the bot token.
fn quiet(e: reqwest::Error) -> anyhow::Error {
    anyhow!("{}", e.without_url())
}

fn answer(v: Value) -> Result<Value> {
    if v.get("ok").and_then(Value::as_bool) == Some(true) {
        Ok(v.get("result").cloned().unwrap_or(Value::Null))
    } else {
        bail!("Telegram: {}", v.get("description").and_then(Value::as_str).unwrap_or("request failed"))
    }
}

impl Bot {
    fn new(token: &str) -> Result<Self> {
        let http = reqwest::blocking::Client::builder().timeout(Duration::from_secs(POLL + 15)).build()?;
        Ok(Self { http, token: token.trim().to_string() })
    }

    fn url(&self, method: &str) -> String {
        format!("{API}/bot{}/{method}", self.token)
    }

    fn call(&self, method: &str, body: &Value) -> Result<Value> {
        let resp = self.http.post(self.url(method)).json(body).send().map_err(quiet)?;
        answer(resp.json::<Value>().map_err(quiet)?)
    }

    fn send_text(&self, chat: i64, text: &str) -> Result<i64> {
        let r = self.call("sendMessage", &json!({"chat_id": chat, "text": clip(text)}))?;
        Ok(r["message_id"].as_i64().unwrap_or(0))
    }

    fn edit_text(&self, chat: i64, id: i64, text: &str) -> Result<()> {
        self.call("editMessageText", &json!({"chat_id": chat, "message_id": id, "text": clip(text)}))
            .map(|_| ())
    }

    fn send_photo(&self, chat: i64, jpeg: Vec<u8>, caption: &str, markup: Option<&Value>) -> Result<i64> {
        use reqwest::blocking::multipart::{Form, Part};
        let mut form = Form::new()
            .text("chat_id", chat.to_string())
            .text("caption", crate::tools::ellipsize(caption, 1000))
            .part("photo", Part::bytes(jpeg).file_name("screen.jpg").mime_str("image/jpeg").map_err(quiet)?);
        if let Some(m) = markup {
            form = form.text("reply_markup", m.to_string());
        }
        let resp = self.http.post(self.url("sendPhoto")).multipart(form).send().map_err(quiet)?;
        Ok(answer(resp.json::<Value>().map_err(quiet)?)?["message_id"].as_i64().unwrap_or(0))
    }

    fn drop_buttons(&self, chat: i64, id: i64) {
        let _ = self.call(
            "editMessageReplyMarkup",
            &json!({"chat_id": chat, "message_id": id, "reply_markup": {"inline_keyboard": []}}),
        );
    }

    fn download(&self, file_id: &str) -> Result<Vec<u8>> {
        let f = self.call("getFile", &json!({"file_id": file_id}))?;
        let path = f["file_path"].as_str().ok_or_else(|| anyhow!("Telegram gave no file path"))?;
        let url = format!("{API}/file/bot{}/{path}", self.token);
        let resp = self.http.get(url).send().map_err(quiet)?.error_for_status().map_err(quiet)?;
        Ok(resp.bytes().map_err(quiet)?.to_vec())
    }
}

fn clip(text: &str) -> String {
    let t = text.trim();
    if t.is_empty() { "…".into() } else { crate::tools::ellipsize(t, MAX_TEXT) }
}

/// The numeric bot id at the front of a token ("123456:ABC…").
fn bot_id(token: &str) -> Option<i64> {
    token.trim().split(':').next()?.parse().ok()
}

fn new_code() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut out = String::with_capacity(CODE_LEN);
    // RandomState is seeded from the OS's random source.
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos());
    let mut n = h.finish();
    let mut h2 = std::collections::hash_map::RandomState::new().build_hasher();
    h2.write_u64(n);
    n ^= h2.finish().rotate_left(29);
    for _ in 0..CODE_LEN {
        out.push(CODE_ALPHABET[(n % CODE_ALPHABET.len() as u64) as usize] as char);
        n /= CODE_ALPHABET.len() as u64;
    }
    out
}

/// The code as typed: "/start abcd efgh", "ABCD-EFGH"…
fn typed_code(text: &str) -> String {
    let t = text.trim();
    let t = t.strip_prefix("/start").unwrap_or(t);
    t.chars().filter(char::is_ascii_alphanumeric).collect::<String>().to_ascii_uppercase()
}

// ----------------------------------------------------------------------
// Pairing
// ----------------------------------------------------------------------

fn paired_path() -> PathBuf {
    Config::data_dir().join("telegram.json")
}

fn load_paired(token: &str) -> Option<(i64, String)> {
    let v: Value = serde_json::from_str(&std::fs::read_to_string(paired_path()).ok()?).ok()?;
    if v["bot_id"].as_i64()? != bot_id(token)? {
        return None;
    }
    Some((v["chat_id"].as_i64()?, v["who"].as_str().unwrap_or("your phone").to_string()))
}

fn save_paired(token: &str, chat: i64, who: &str) -> Result<()> {
    let path = paired_path();
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let body = json!({"bot_id": bot_id(token), "chat_id": chat, "who": who}).to_string();
    std::fs::write(&path, body).with_context(|| format!("writing {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

// ----------------------------------------------------------------------
// Receiving
// ----------------------------------------------------------------------

struct Session {
    bot: Bot,
    token: String,
    name: String,
    offset: i64,
    paired: Option<(i64, String)>,
    code: String,
    wrong: u32,
}

fn set_state(shared: &Shared, p: Pairing) {
    let mut s = STATE.lock();
    if *s != p {
        *s = p;
        drop(s);
        shared.repaint();
    }
}

fn connect(token: &str) -> Result<Session> {
    if bot_id(token).is_none() {
        bail!("that doesn't look like a bot token (it starts with numbers and a colon)");
    }
    let bot = Bot::new(token)?;
    let me = bot.call("getMe", &json!({}))?;
    let name = me["username"].as_str().map(|u| format!("@{u}")).unwrap_or_else(|| "your bot".into());
    Ok(Session {
        paired: load_paired(token),
        bot,
        token: token.trim().to_string(),
        name,
        offset: 0,
        code: new_code(),
        wrong: 0,
    })
}

fn publish(shared: &Shared, s: &Session) {
    match &s.paired {
        Some((chat, who)) => {
            *LINK.lock() = Some(Link { bot: s.bot.clone(), chat: *chat });
            set_state(shared, Pairing::Paired { bot: s.name.clone(), who: who.clone() });
        }
        None => {
            *LINK.lock() = None;
            set_state(shared, Pairing::Waiting { bot: s.name.clone(), code: s.code.clone() });
        }
    }
}

fn receive(shared: Arc<Shared>, agent: Sender<AgentCmd>, feed: Arc<LiveFeed>) {
    let mut session: Option<Session> = None;
    loop {
        let (on, token) = {
            let c = shared.config.read();
            (c.telegram.enabled, c.telegram.bot_token.clone().unwrap_or_default().trim().to_string())
        };
        if !on || token.is_empty() {
            session = None;
            *LINK.lock() = None;
            set_state(&shared, Pairing::Off);
            std::thread::sleep(Duration::from_secs(2));
            continue;
        }
        if session.as_ref().is_none_or(|s| s.token != token) {
            *LINK.lock() = None;
            set_state(&shared, Pairing::Connecting);
            match connect(&token) {
                Ok(s) => {
                    log::info!("telegram: connected as {}", s.name);
                    session = Some(s);
                }
                Err(e) => {
                    log::warn!("telegram: {e:#}");
                    set_state(&shared, Pairing::Error(format!("{e:#}")));
                    std::thread::sleep(Duration::from_secs(15));
                    continue;
                }
            }
        }
        let Some(s) = session.as_mut() else { continue };
        if UNPAIR.swap(false, SeqCst) {
            let _ = std::fs::remove_file(paired_path());
            s.paired = None;
            s.code = new_code();
            s.wrong = 0;
            shared.push_feed(FeedKind::System, "Telegram: phone unpaired");
        }
        publish(&shared, s);
        let poll = json!({"offset": s.offset, "timeout": POLL, "allowed_updates": ["message", "callback_query"]});
        match s.bot.call("getUpdates", &poll) {
            Ok(Value::Array(updates)) => {
                for u in updates {
                    s.offset = s.offset.max(u["update_id"].as_i64().unwrap_or(0) + 1);
                    handle(&shared, &agent, &feed, s, &u);
                }
            }
            Ok(_) => {}
            Err(e) => {
                log::warn!("telegram: {e:#}");
                set_state(&shared, Pairing::Error(format!("{e:#}")));
                std::thread::sleep(Duration::from_secs(5));
            }
        }
    }
}

fn now_unix() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn handle(shared: &Shared, agent: &Sender<AgentCmd>, feed: &LiveFeed, s: &mut Session, u: &Value) {
    let paired_chat = s.paired.as_ref().map(|p| p.0);
    if let Some(cb) = u.get("callback_query") {
        let chat = cb["message"]["chat"]["id"].as_i64();
        if chat.is_none() || chat != paired_chat {
            return;
        }
        let reviewing = matches!(shared.status(), Status::Review(_));
        let (cmd, note) = match cb["data"].as_str() {
            Some("approve") => (AgentCmd::ApproveReview, "Approved"),
            Some("cancel") => (AgentCmd::CancelReview, "Cancelled"),
            _ => return,
        };
        log::info!("telegram: review {note}");
        if reviewing {
            let _ = agent.send(cmd);
        }
        let note = if reviewing { note } else { "That step isn't waiting any more" };
        let _ = s.bot.call("answerCallbackQuery", &json!({"callback_query_id": cb["id"], "text": note}));
        return;
    }
    let Some(msg) = u.get("message") else { return };
    if msg["chat"]["type"].as_str() != Some("private") {
        return;
    }
    let Some(chat) = msg["chat"]["id"].as_i64() else { return };
    let text = msg["text"].as_str().unwrap_or("").trim().to_string();
    let Some(paired) = paired_chat else {
        pair(shared, s, chat, msg, &text);
        return;
    };
    if chat != paired {
        log::info!("telegram: ignored a message from an unpaired chat");
        return;
    }
    let reply = |t: &str| {
        if let Err(e) = s.bot.send_text(chat, t) {
            log::warn!("telegram: {e:#}");
        }
    };
    let age = now_unix() - msg["date"].as_i64().unwrap_or(0);
    if age > STALE_SECS {
        reply(&format!(
            "I didn't run a message from {} minutes ago (I was offline). Send it again if you still want it.",
            age / 60
        ));
        return;
    }
    if let Some(cmd) = text.strip_prefix('/') {
        let cmd = cmd.split(['@', ' ']).next().unwrap_or("").to_ascii_lowercase();
        log::info!("telegram: /{cmd}");
        match cmd.as_str() {
            "stop" => {
                shared.request_stop();
                let _ = agent.send(AgentCmd::Stop);
                reply("Stopping.");
            }
            "screen" => match screenshot(shared) {
                Some(jpeg) => {
                    if let Err(e) = s.bot.send_photo(chat, jpeg, "The screen now", None) {
                        log::warn!("telegram: {e:#}");
                    }
                }
                None => reply("I couldn't take a screenshot (is Screen Recording on for Open Skydive?)."),
            },
            "status" => reply(&status_line(shared)),
            "new" => {
                let _ = agent.send(AgentCmd::NewSession);
                reply("Started a new conversation.");
            }
            _ => reply(HELP),
        }
        return;
    }
    let task = if text.is_empty() {
        let audio = msg.get("voice").or_else(|| msg.get("audio")).and_then(|a| a["file_id"].as_str());
        let Some(file_id) = audio else {
            reply("Send me a task as text or a voice note.");
            return;
        };
        match voice_note(shared, &s.bot, file_id) {
            Ok(t) if !t.trim().is_empty() => {
                reply(&format!("🎙 {t}"));
                t
            }
            Ok(_) => {
                reply("I couldn't hear any words in that voice note.");
                return;
            }
            Err(e) => {
                log::warn!("telegram: voice note: {e:#}");
                reply(&format!("I couldn't read that voice note: {e:#}"));
                return;
            }
        }
    } else {
        text
    };
    if shared.live.load(SeqCst) {
        reply("There's a live call going on at the Mac. Try again when it ends.");
        return;
    }
    log::info!("telegram: task from the phone");
    {
        let mut texts = PHONE_TEXTS.lock();
        texts.push_back(task.trim().to_string());
        while texts.len() > 8 {
            texts.pop_front();
        }
    }
    FROM_PHONE.store(true, SeqCst);
    feed.warm(Duration::from_secs(15));
    let _ = agent.send(AgentCmd::Message(task));
}

fn pair(shared: &Shared, s: &mut Session, chat: i64, msg: &Value, text: &str) {
    let reply = |t: &str| {
        let _ = s.bot.send_text(chat, t);
    };
    let given = typed_code(text);
    if given.is_empty() {
        reply("Hi! Type the code shown in Open Skydive → Settings → Phone to connect this chat to your Mac.");
        return;
    }
    if given != s.code {
        s.wrong += 1;
        log::info!("telegram: wrong pairing code ({})", s.wrong);
        if s.wrong >= WRONG_CODES {
            s.code = new_code();
            s.wrong = 0;
            reply("That's not the code. Too many tries: Settings shows a new one now.");
        } else {
            reply("That's not the code. Check Open Skydive → Settings → Phone.");
        }
        return;
    }
    let from = &msg["from"];
    let who = from["username"]
        .as_str()
        .map(|u| format!("@{u}"))
        .or_else(|| from["first_name"].as_str().map(str::to_string))
        .unwrap_or_else(|| "your phone".into());
    match save_paired(&s.token, chat, &who) {
        Ok(()) => {
            log::info!("telegram: paired");
            s.paired = Some((chat, who.clone()));
            shared.push_feed(FeedKind::System, format!("Telegram: paired with {who}"));
            reply(&format!("Connected to your Mac.\n\n{HELP}"));
        }
        Err(e) => reply(&format!("I couldn't save the pairing: {e:#}")),
    }
}

fn status_line(shared: &Shared) -> String {
    let working = shared.running.load(SeqCst);
    let what = match shared.status() {
        Status::Idle | Status::Listening if !working => "Idle: send me a task.".to_string(),
        Status::Idle | Status::Listening => "Working.".to_string(),
        Status::Thinking => "Thinking.".to_string(),
        Status::Acting(a) => format!("{a}."),
        Status::Review(r) => format!("Waiting for your review: {}", r.description),
        Status::Paused => "Paused: someone is using the mouse at the Mac.".to_string(),
    };
    if shared.live.load(SeqCst) { format!("{what} (a live call is on at the Mac)") } else { what }
}

/// Telegram voice notes are Ogg/Opus: decode to 16 kHz mono with ffmpeg.
fn voice_note(shared: &Shared, bot: &Bot, file_id: &str) -> Result<String> {
    let bytes = bot.download(file_id)?;
    let rate = 16_000;
    let samples = decode_audio(&bytes, rate)?;
    let cfg = shared.config.read().voice.clone();
    crate::voice::transcribe_clip(&cfg, &samples, rate)
}

fn ffmpeg() -> Option<PathBuf> {
    // An app opened from Finder doesn't get the shell's PATH.
    let mut dirs: Vec<PathBuf> = ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"].iter().map(PathBuf::from).collect();
    if let Some(p) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&p));
    }
    dirs.into_iter().map(|d| d.join("ffmpeg")).find(|p| p.is_file())
}

fn decode_audio(bytes: &[u8], rate: u32) -> Result<Vec<f32>> {
    let ff = ffmpeg().ok_or_else(|| anyhow!("ffmpeg isn't installed (brew install ffmpeg)"))?;
    let tmp = std::env::temp_dir().join(format!("open-skydive-voice-{}-{}.oga", std::process::id(), now_unix()));
    std::fs::write(&tmp, bytes)?;
    let out = std::process::Command::new(ff)
        .args(["-v", "error", "-i"])
        .arg(&tmp)
        .args(["-f", "f32le", "-ac", "1", "-ar", &rate.to_string(), "pipe:1"])
        .output();
    let _ = std::fs::remove_file(&tmp);
    let out = out.context("running ffmpeg")?;
    if !out.status.success() {
        bail!("ffmpeg: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(out.stdout.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect())
}

fn screenshot(shared: &Shared) -> Option<Vec<u8>> {
    let mut img = crate::capture::grab_main().ok()?;
    if shared.config.read().privacy.private_mode {
        crate::capture::private::mask(&mut img);
    }
    Some(crate::capture::encode_frame(&img, 1280, 80).jpeg.to_vec())
}

// ----------------------------------------------------------------------
// Reporting back
// ----------------------------------------------------------------------

#[derive(Clone)]
struct Link {
    bot: Bot,
    chat: i64,
}

#[derive(Default)]
struct Reporter {
    /// Feed items from after this are new.
    seen: Option<Instant>,
    /// The progress message being edited, and its lines.
    progress: Option<i64>,
    lines: Vec<String>,
    running: bool,
    /// The review asked about, and the message with its buttons.
    review: Option<(crate::shared::Review, i64)>,
}

fn report(shared: Arc<Shared>) {
    let mut r = Reporter::default();
    loop {
        std::thread::sleep(Duration::from_millis(400));
        let link = LINK.lock().clone();
        match link {
            Some(link) => r.tick(&shared, &link),
            // Unpaired: start fresh, from now, when a phone pairs.
            None => r = Reporter { seen: Some(Instant::now()), ..Default::default() },
        }
    }
}

/// Which feed items to forward now: new ones, except the last while it may
/// still be streaming in.
fn ready(items: &[(FeedKind, String, Instant)], seen: Instant, busy: bool) -> Vec<(FeedKind, String, Instant)> {
    let n = items.len();
    items
        .iter()
        .enumerate()
        .filter(|(i, it)| it.2 > seen && (*i + 1 < n || (!busy && it.2.elapsed() > Duration::from_millis(1500))))
        .map(|(_, it)| it.clone())
        .collect()
}

impl Reporter {
    fn tick(&mut self, shared: &Shared, link: &Link) {
        let seen = *self.seen.get_or_insert_with(Instant::now);
        let busy = shared.running.load(SeqCst) || shared.chatting.load(SeqCst);
        let items: Vec<(FeedKind, String, Instant)> =
            shared.ui.lock().feed.iter().map(|f| (f.kind, f.text.clone(), f.at)).collect();
        for (kind, text, at) in ready(&items, seen, busy) {
            self.seen = Some(at);
            match kind {
                FeedKind::User => {
                    let from_phone = {
                        let mut texts = PHONE_TEXTS.lock();
                        let hit = texts.iter().position(|t| *t == text.trim());
                        hit.map(|i| texts.remove(i)).is_some()
                    };
                    if !from_phone {
                        self.step(link, format!("🖥 At the Mac: {text}"));
                    }
                }
                FeedKind::Thought | FeedKind::Action | FeedKind::System => self.step(link, text),
                FeedKind::Assistant => {
                    self.progress = None;
                    self.lines.clear();
                    self.send(link, &text);
                }
                FeedKind::Error => self.send(link, &format!("⚠️ {text}")),
            }
        }

        // A review: ask on the phone, once.
        match shared.status() {
            Status::Review(rv) => {
                if self.review.as_ref().is_none_or(|(r, _)| *r != rv) {
                    let secs = shared.config.read().behavior.review_seconds;
                    let wait = if hold_reviews() && secs > 0.0 {
                        "I'll wait for your answer.".to_string()
                    } else {
                        format!("I'll go ahead in {secs:.0} s unless you cancel.")
                    };
                    let caption = format!("Needs you: {}\n{}\n\n{wait}", rv.description, rv.reason);
                    let buttons = json!({"inline_keyboard": [[
                        {"text": "✅ Approve", "callback_data": "approve"},
                        {"text": "✋ Cancel", "callback_data": "cancel"}
                    ]]});
                    let sent = match screenshot(shared) {
                        Some(jpeg) => link.bot.send_photo(link.chat, jpeg, &caption, Some(&buttons)),
                        None => link
                            .bot
                            .call("sendMessage", &json!({"chat_id": link.chat, "text": clip(&caption), "reply_markup": buttons}))
                            .map(|m| m["message_id"].as_i64().unwrap_or(0)),
                    };
                    match sent {
                        Ok(id) => self.review = Some((rv, id)),
                        Err(e) => {
                            log::warn!("telegram: {e:#}");
                            self.review = Some((rv, 0));
                        }
                    }
                    // Steps after the review go in a new message, below it.
                    self.progress = None;
                    self.lines.clear();
                }
            }
            _ => {
                if let Some((_, id)) = self.review.take()
                    && id != 0
                {
                    link.bot.drop_buttons(link.chat, id);
                }
            }
        }

        // A task ended: show where it left the screen.
        let running = shared.running.load(SeqCst);
        if self.running && !running {
            FROM_PHONE.store(false, SeqCst);
            self.progress = None;
            self.lines.clear();
            if let Some(jpeg) = screenshot(shared)
                && let Err(e) = link.bot.send_photo(link.chat, jpeg, "Finished. This is the screen now.", None)
            {
                log::warn!("telegram: {e:#}");
            }
        }
        self.running = running;
    }

    fn send(&self, link: &Link, text: &str) {
        if let Err(e) = link.bot.send_text(link.chat, text) {
            log::warn!("telegram: {e:#}");
        }
    }

    /// Add a line to the progress message (sent once, then edited).
    fn step(&mut self, link: &Link, line: String) {
        let line = crate::tools::ellipsize(line.trim(), 300);
        if line.is_empty() {
            return;
        }
        self.lines.push(line);
        if self.lines.len() > PROGRESS_LINES {
            self.lines.drain(..self.lines.len() - PROGRESS_LINES);
        }
        let text = self.lines.join("\n");
        match self.progress {
            Some(id) => {
                // "message is not modified" and rate limits: the next edit catches up.
                let _ = link.bot.edit_text(link.chat, id, &text);
            }
            None => match link.bot.send_text(link.chat, &text) {
                Ok(id) => self.progress = Some(id),
                Err(e) => log::warn!("telegram: {e:#}"),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_are_readable_and_vary() {
        let a = new_code();
        assert_eq!(a.len(), CODE_LEN);
        assert!(a.bytes().all(|b| CODE_ALPHABET.contains(&b)));
        assert!((0..5).map(|_| new_code()).any(|b| b != a));
    }

    #[test]
    fn reads_the_code_however_it_is_typed() {
        assert_eq!(typed_code("/start abcd2345"), "ABCD2345");
        assert_eq!(typed_code("ABCD-2345"), "ABCD2345");
        assert_eq!(typed_code(" abcd 2345 "), "ABCD2345");
        assert_eq!(typed_code("/start"), "");
    }

    #[test]
    fn bot_id_from_token() {
        assert_eq!(bot_id("123456:ABC-def"), Some(123456));
        assert_eq!(bot_id("nonsense"), None);
    }

    #[test]
    fn answers_and_errors() {
        assert_eq!(answer(json!({"ok": true, "result": 5})).unwrap(), json!(5));
        let e = answer(json!({"ok": false, "description": "Unauthorized"})).unwrap_err();
        assert!(format!("{e}").contains("Unauthorized"));
    }

    #[test]
    fn holds_back_the_last_item_while_busy() {
        let old = Instant::now() - Duration::from_secs(3);
        let items = vec![(FeedKind::Action, "a".to_string(), old), (FeedKind::Assistant, "b".to_string(), old)];
        let seen = old - Duration::from_secs(1);
        assert_eq!(ready(&items, seen, true).len(), 1, "last item may still be streaming");
        assert_eq!(ready(&items, seen, false).len(), 2, "idle: everything settled goes");
        assert!(ready(&items, Instant::now(), false).is_empty(), "nothing newer than seen");
    }
}
