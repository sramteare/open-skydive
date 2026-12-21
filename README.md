<div align="center">

<img src="docs/hero.png" alt="Open Skydive: tell your computer what to do, watch it happen. The app's cursor parachutes above the clouds toward its command bar." width="100%">

<br>

**An open-source, real-time computer-use agent for macOS (Linux experimental), written in Rust. Run it from anywhere over Tailscale, even with the lid closed.**<br>
Talk or type. It sees your screen, clicks, types and talks back, and you can run it from your phone.

[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)
[![Rust 1.85+](https://img.shields.io/badge/rust-1.85%2B-orange.svg)](https://www.rust-lang.org)
[![Platform: macOS](https://img.shields.io/badge/platform-macOS%2012.3%2B-lightgrey.svg)](#permissions)
[![Linux: experimental](https://img.shields.io/badge/Linux-experimental%20(Hyprland)-yellow.svg)](docs/linux.md)
[![Website](https://img.shields.io/badge/website-rikinshah787.github.io%2Fopen--skydive-0a2463.svg)](https://rikinshah787.github.io/open-skydive/)
[![MCP](https://img.shields.io/badge/MCP-client%20%26%20server-8A2BE2.svg)](#skills-and-mcp)

[Website](https://rikinshah787.github.io/open-skydive/) · [Quick start](#quick-start) · [Phone](#new-your-mac-on-your-phone) · [Linux](docs/linux.md) · [Decision model](#recommended-the-decision-model-jev) · [Live calls](#live-calls) · [Models](#choose-a-model) · [Benchmarks](#benchmarks) · [Architecture](#under-the-hood) · [Docs](#documentation)

</div>


## New: your Mac on your phone

<img src="docs/phone.png" alt="Three phones showing the Open Skydive phone page: a live voice call while the agent works, an Approve / Cancel card for sending a message, and control mode with tap-to-click and a key row" width="100%">

Open one link on your phone and you have your Mac: the whole screen live, a voice call with the agent, a chat box for tasks, Approve / Cancel for risky steps, taps that click, and the Mac's sound. It runs in the phone's browser with nothing to install, reaches your Mac over your own [Tailscale](https://tailscale.com) network from anywhere, and keeps working with the lid closed.

```sh
tailscale serve --bg 8787     # once; then Settings → Phone → scan the QR code (no key needed on your own Tailscale account)
```

Setup, privacy and troubleshooting: **[docs/phone.md](docs/phone.md)**. How it works: [below](#how-the-phone-works).

## Recommended: the decision model (Jev)

For the best click accuracy, add a [TypeSafe](https://docs.typesafe.ai/introduction) key. Vision models name controls well but point at them badly. Open Skydive checks every click by name, and when those rules are unsure, Jev settles the click in about a tenth of a second: it picks the element meant, finds icons nothing names on the screenshot, and checks the screen before an unconfirmed `done`.

| Measured end to end in the real app | Without Jev | With Jev |
|---|---:|---:|
| Clicks on unnamed icon buttons, aimed off target | 0/3 | **3/3** |
| Clicks that went wrong in real calls, replayed | | 3/4 |

Turn it on in **Settings → Decision model (Jev)**: tick the box, paste the key, *Save key*, *Save*. Without a key, nothing changes and the rules decide. How it decides and how it is tested: [below](#how-the-decision-model-works).

## Quick start

You need macOS 12.3 or later and Rust 1.85 or later ([rustup.rs](https://rustup.rs)). On Linux, follow [docs/linux.md](docs/linux.md) for the extra setup.

**See it first.** The demo needs no model and no API key:

```sh
git clone https://github.com/Rikinshah787/open-skydive.git
cd open-skydive
cargo run --release -- --demo
```

**Run it for real.** The default setup is fully local, using [Ollama](https://ollama.com):

```sh
ollama pull qwen3-vl:8b      # with Ollama installed and running
cargo run --release
```

Press **⌘⇧Space** anywhere to show the bar, then type or click the mic. macOS asks for [permissions](#permissions) the first time each one is needed.

Prefer a hosted model? Open **Settings → Model** in the chat window and enter the server URL, model and API key, or start from an [example config](#choose-a-model).

### Install as a macOS app

Recommended for daily use. The app gets its own entries in System Settings instead of borrowing your terminal's permissions.

```sh
scripts/make-signing-cert.sh    # optional: stable local signature so permissions survive rebuilds
scripts/bundle-macos.sh
cp -R "target/Open Skydive.app" /Applications/
```

## Using it

Things to try:

- *“Open Safari and find the weather in Lisbon.”*
- *“Show me where to add a layer mask.”*
- *“Rename the screenshots on my desktop by date.”*

| To | Do this |
|---|---|
| Show the bar | **⌘⇧Space** |
| Speak | Click the mic and talk; pauses send what you have said so far |
| Steer mid-task | Type or say it; the newest instruction wins |
| Control it instantly | Say “stop”, “wait” or “go ahead” |
| Take over | Move the mouse, then choose **Resume** or **Stop**. In a live call, say “stop” instead |
| Stop | The stop button, **Esc Esc**, or **⌘⇧Space** |
| Start with a task | `cargo run --release -- --task "Open Safari and find the weather in Lisbon"` |
| Use a small floating orb | Set `compact = true` under `[behavior]` |

<table>
<tr>
<td width="62%"><img src="docs/chat.png" alt="The chat window: the conversation with every step the agent takes"></td>
<td width="38%"><img src="docs/review.png" alt="The bar with a review card: Send the photo to #design, Cancel or Continue"></td>
</tr>
<tr>
<td><sub><b>Chat window.</b> Every thought and action appears as it happens. Pick any model at the top, including local ones.</sub></td>
<td><sub><b>Your OK before it posts.</b> Sending, posting, paying and permanent deletes wait for you: <i>Approve</i> goes ahead, <i>Cancel</i> or Esc Esc stops it.</sub></td>
</tr>
</table>

### Safety and privacy

- **Wait for your OK before it sends, posts, pays or deletes.** Clicking Send, Post, Buy, Delete and the like waits until you approve (Approve, say “go ahead”, or tap Approve on your phone). The check reads the button the click really lands on, not only what the model calls it. Pressing Return in a message box, ⌘Return in any text box, and Reply, Comment or Share after it typed something count too; search and address bars don't. Turn it off in **Settings › Behavior** to get the old countdown back.
- **Review before other risky steps.** Typing into a password, card-number, security-code or one-time-code field, judged from the field in focus, not from what the model says, pauses with a countdown. Destructive commands are blocked.
- **What leaves your Mac.** With a local model, your screen stays on your Mac. With a hosted model, screenshots go to that provider, and live calls also send microphone audio. The phone page is off by default; when on, it is reached only through your own Tailscale network, and opens for your own Tailscale account or with a secret key link (see [docs/phone.md](docs/phone.md#who-can-open-it)).
- **What is saved.** Your settings, text transcripts and weekly active time, all on your Mac. Turn transcripts off in **Settings → Usage & privacy**.

These checks are a safety net, not a guarantee. Watch what it does, especially at first.

### Permissions

macOS asks the first time each permission is needed (**System Settings → Privacy & Security**):

| Permission | Why |
|---|---|
| Screen Recording | To see the screen (and, for the phone, to hear the Mac's sound) |
| Accessibility | To move the mouse, click and type |
| Microphone | Voice input |
| Speech Recognition | On-device transcription |

## Choose a model

Most options are in the app's Settings page. They are stored in `~/Library/Application Support/open-skydive/config.toml`, created on first run. `--config-path` prints the location and `--print-config` prints the effective config.

To configure by file, start from an example:

| Example | Setup |
|---|---|
| [`ollama-local.toml`](examples/ollama-local.toml) | Fully local with Ollama. No API keys. |
| [`openai.toml`](examples/openai.toml) | OpenAI |
| [`anthropic.toml`](examples/anthropic.toml) | Anthropic Claude |
| [`openrouter.toml`](examples/openrouter.toml) | Any model on OpenRouter |
| [`lmstudio-vllm.toml`](examples/lmstudio-vllm.toml) | LM Studio, vLLM or llama.cpp server |
| [`hermes-with-eyes.toml`](examples/hermes-with-eyes.toml) | Text-only Hermes model paired with a vision model |
| [`local-whisper.toml`](examples/local-whisper.toml) | Voice through Groq or a local Whisper server |

To try a model without editing files:

```sh
OPEN_SKYDIVE_BASE_URL=https://openrouter.ai/api/v1 \
OPEN_SKYDIVE_MODEL=qwen/qwen3-vl-235b-a22b-instruct \
OPEN_SKYDIVE_API_KEY=$OPENROUTER_API_KEY \
cargo run --release
```

## Live calls

*Experimental.* A live call is like a video call with your computer: you talk, it watches your screen, answers out loud and acts while it talks. It needs a Gemini or OpenAI API key.

Turn it on in **Settings → Live**, or in the config file:

```toml
[realtime]
enabled = true
provider = "gemini"         # gemini | openai
# model = "gemini-4-live"   # defaults per provider
# api_key_env = "GEMINI_API_KEY"   # or api_key_file = "~/.config/open-skydive/gemini.key"
# language = "en-US"
frames_per_second = 1.0
```

Then click the mic, or launch straight into a call with `--listen`. You can talk over it at any time; headphones make interrupting instant.

On each step:

| | |
|---|---|
| **Checked clicks** | Each click names its target, and Accessibility checks the point before the mouse moves; [Jev](#recommended-the-decision-model-jev) settles the unsure ones |
| **Aim check** | On a screen with no names to check against (a chess board), the model's aim is checked once first |
| **Advisor** | A stronger model is asked when the call is stuck |
| **Stays awake** | The Mac doesn't sleep while it works; with the lid-closed switch on, a virtual display keeps a desktop |
| **Private mode** | Models see only the app in front and the menu bar |

It works in silence and says at most one line when it is done. The full guide is [docs/live-calls.md](docs/live-calls.md); everything else it does (instant commands, guide mode, Telegram, the MCP server, link and key safety) is in [docs/features.md](docs/features.md).

## Skills and MCP

**Skills** are folders with a `SKILL.md` (the same format as Claude skills: `name` and `description` frontmatter, then Markdown instructions). Only names and descriptions go into the prompt; the agent loads a skill's full instructions when a task calls for it. Open Skydive ships 12 in [`skills/`](skills/): browser, calendar, email, files, forms, LinkedIn, macOS, messaging, research, shopping and booking, spreadsheets, and writing. They are copied to `<config dir>/skills/` on first start; add your own there.

**MCP servers** add their tools next to the computer-use tools. Local commands (stdio) and remote URLs (streamable HTTP) both work:

```toml
[[mcp.servers]]
name = "filesystem"
command = "npx"
args = ["-y", "@modelcontextprotocol/server-filesystem", "/Users/you/Documents"]

[[mcp.servers]]
name = "remote-tools"
url = "https://example.com/mcp"
```

## Benchmarks

Every number here can be reproduced. Each benchmark's method, the ideas that did not help, and the commands to run them are in **[docs/benchmarks.md](docs/benchmarks.md)**.

**Click accuracy on an unlabelled chess board** ([`bench/chess.html?plain=1`](bench/chess.html), Gemini Live, 8 sessions × 8 squares, alternating runs). The page has no Accessibility names, like lichess, so only the model's aim decides where a click lands:

| | Squares hit | Worst session |
|---|---:|---:|
| Model's aim alone | 32/64 (50%) | 0/8 |
| **With the per-screen aim check** | **58/64 (91%)** | **6/8** |

**Clicks on named controls:** the model named “Polish” correctly 6/6 times but aimed 240–440 pt away. With checked clicks, 6/6 landed on Polish (0/6 before).

**Decision model** ([Jev](#how-the-decision-model-works), measured end to end in the real app on [`bench/clicks.html`](bench/clicks.html), every click aimed off target on purpose, the page's own log as the judge):

| | Without Jev | With Jev |
|---|---:|---:|
| Unnamed icon buttons (like, save, comment) | 0/3 | **3/3**, in 357–434 ms |
| Clicks that went wrong in real calls, replayed | | 3/4, in 57–138 ms |
| A "Close" aimed 60 pt from a tab's × | | no tab closed (the guard holds) |

**Acting without narrating** (`live_probe`): it talked before acting in 0/15 runs (5/6 before), and said more than one line in 0/15 (6/6 before).

The numbers below were measured on an Apple M5 MacBook (macOS 27), release build.

**Reflex engine** on the built-in reaction test (a 16×16 grid, one square lights up at a time; 30 s run, counted by the test window itself):

| | Clicks / min | Avg reaction |
|---|---:|---:|
| Screenshot → model → click loop (published figure) | 12.1 | 4,507 ms |
| Skydive (published figure) | 213 | 271 ms |
| Skydive, fast (published figure) | 322 | 178 ms |
| **Open Skydive reflex** | **1,442** | **42 ms** (median 37, p90 51) |

721 hits, 0 misses. Capture at 60 fps, 0.22 ms detection per frame, 0.07 ms per input.

> **Not apples to apples.** The reflex engine runs entirely on your Mac with **no model in the loop**: the model hands it a goal and it perceives and clicks locally. The other rows are the published figures for model-driven agents. The point is the architecture: anything that needs a reaction should not wait for a model round trip.

**Live mode** against the Gemini Live API (`gemini-4-live`), with all agent tools loaded:

| | |
|---|---:|
| Session accepted | 270–430 ms |
| First spoken audio after a request | 600–700 ms |
| Tool call for *“open chrome and go to my linkedin messages”* | ~500 ms |

```sh
cargo run --release -- --bench-reflex --seconds 30                    # reflex engine (needs Screen Recording + Accessibility)
cargo test --release live_gemini -- --ignored --nocapture             # live mode (needs ~/.config/open-skydive/gemini.key)
```

## Under the hood

Open Skydive is one Rust binary built around a shared screen feed and a single action executor. Three engines sit on top of it, chosen by how fast the task needs to react:

| Engine | Reacts in | Use it for | Model |
|---|---|---|---|
| **Agent loop** | about a second per step | multi-step tasks: “reply to Sam”, “rename these files” | any chat model (vision or text + eyes) |
| **Live** *(experimental)* | conversational, full duplex | talking through a task while it watches and acts | Gemini Live or OpenAI Realtime |
| **Reflex** | milliseconds | anything that needs a reaction: games, “click it when it lights up” | none: runs locally |

Around them:

| Part | What it adds | What it needs |
|---|---|---|
| **[Phone page](#how-the-phone-works)** | your screen live, a voice call, a chat box, taps that click and the Mac's sound, in any phone browser, lid closed too | Settings › Phone and [Tailscale](https://tailscale.com); no app, no relay server |
| **[Decision model](#how-the-decision-model-works)** *(recommended)* | settles clicks the name rules are unsure of, finds icons nothing names, checks the screen before an unconfirmed `done`, ignores talk not meant for it | a TypeSafe key; asked only when the rules are unsure; 57–434 ms measured |
| **Telegram** | text or voice-note tasks from anywhere; steps, replies and a screenshot back | a bot from @BotFather |

### Architecture

```mermaid
flowchart LR
    subgraph Input["On the Mac"]
        MIC[Microphone]
        KB[Bar / chat window]
        SCR[Screen]
    end

    subgraph Away["From anywhere"]
        PHONE["Phone browser<br/>screen · call · chat · taps"]
        TG[Telegram]
    end

    PHONE <-->|"Tailscale HTTPS + WebSocket"| PSRV["phone<br/>page server on 127.0.0.1"]
    TG <--> TGB[telegram bot]

    MIC --> VOICE["voice<br/>on-device STT, phrase cutting"]
    VOICE --> INTENT{"intent<br/>stop · wait · go ahead"}
    INTENT -- instant command --> SHARED[(shared state)]
    INTENT -- new direction --> AGENT
    KB --> AGENT
    PSRV -- typed task --> AGENT
    TGB -- task --> AGENT

    LID["awake + vdisplay<br/>lid closed: virtual display"] --> SCR
    SCR --> CAP["capture<br/>live feed, settle detection"]
    CAP --> AGENT["agent loop<br/>streams replies, runs tools as they arrive"]
    CAP --> LIVE["live session<br/>audio + video over WebSocket"]
    CAP -- sharp frames --> PSRV
    MIC -.-> LIVE
    PSRV <-->|"phone mic · agent voice"| LIVE
    MSND["macsound<br/>ScreenCaptureKit audio"] --> PSRV
    AGENT <--> LLM["llm<br/>OpenAI-compatible · Anthropic"]
    LIVE <--> RT["realtime<br/>Gemini Live · OpenAI Realtime"]

    AGENT -- reflex tool --> REFLEX["reflex<br/>up to 120 fps capture, blob detection, direct clicks"]
    AGENT --> EXEC
    LIVE --> EXEC
    SKILLS[skills · MCP tools] --> AGENT

    EXEC[tools executor] -- click --> CHECK{"click check<br/>Accessibility names"}
    CHECK -- unsure --> JEV["decider<br/>Jev, about 0.1 s"]
    JEV -- "pick · box · aim" --> CHECK
    LIVE -. "done?" .-> JEV
    CHECK --> GUARD
    EXEC --> GUARD{"guard<br/>allow · review · block"}
    GUARD --> CTRL["control<br/>mouse and keyboard"]
    GUARD --> OVL["overlay<br/>marks, captions, cursor"]
    REFLEX --> CTRL
    PSRV -- "tap · scroll · type" --> CTRL

    WATCH["watch<br/>takeover, Esc Esc, hotkey"] --> SHARED
    SHARED --> AGENT
```

### How the phone works

The phone is a second way into the same app, not a separate product: it drives the same agent loop and live call, through the same click checks and safety pauses. Nothing is installed on the phone; it is one web page served by the Mac.

```mermaid
flowchart LR
    subgraph Phone["Phone browser"]
        VIEW["Screen<br/>full screen, pinch, tap"]
        CALL["Call<br/>mic + speaker"]
        CHAT["Chat<br/>task, Approve / Cancel"]
        SND[Mac sound]
    end
    TS{{"tailscale serve<br/>HTTPS, your tailnet only"}}
    subgraph Mac["Mac: phone.rs on 127.0.0.1:8787"]
        WS["WebSocket session<br/>your Tailscale account or key"]
        CAPT["capture<br/>1920 px sharp copy"]
        LV["live call<br/>Gemini Live · OpenAI Realtime"]
        AG[agent loop]
        MS["macsound<br/>48 kHz, app's own sound left out"]
        CT["control<br/>click, scroll, type"]
        VD["awake + vdisplay"]
    end
    VIEW & CALL & CHAT & SND <--> TS <--> WS
    CAPT -- "01 JPEG, at most 6/s, on change" --> WS
    LV -- "02 agent voice" --> WS
    WS -- "02 phone mic, 16 kHz" --> LV
    MS -- "03 Mac sound" --> WS
    WS -- "task · approve · stop" --> AG
    WS -- "tap · scroll · type · key" --> CT
    VD -- "lid closed: desktop on a virtual display" --> CAPT
```

- **Reaching it.** The server listens on 127.0.0.1:8787 only (unless you turn on the plain-Wi-Fi option, which has no calls). `tailscale serve --bg 8787` puts HTTPS in front of it on your own tailnet, so the page works on Wi-Fi, on mobile data and away from home, with no port opened to the internet and no relay of ours in between. A phone signed in to the Mac's own Tailscale account opens the plain link: `tailscale serve` names the visitor's account, and the app believes it only on connections from the Mac itself. Anyone else needs the secret key link. Settings › Phone shows the link as a QR code, can require the key as well, and can make a new key. The link is tailnet only (not Funnel), so it is not on the public internet. One page at a time: the newest page takes over, and the replaced one waits for a tap on **Use here** instead of reconnecting.
- **The screen.** While a phone is connected, each frame of the live feed also gets a sharp copy (1920 px wide), sent only when the screen changed and at most 6 a second. Full screen with pinch, pan and double-tap zoom up to 6×.
- **The call.** The phone's microphone streams 16 kHz audio into the same realtime session as the Mac's microphone, and the agent's voice plays on the phone. The phone's mic is held back while that voice plays and for 600 ms after, so the agent doesn't hear itself and stop mid-sentence; tap the orb to cut in.
- **The chat.** A typed task goes to the agent loop, or into the call when one is on. A step that needs a review waits for Approve / Cancel on the phone instead of counting down. Guide mode is skipped while a phone is connected, since no one is at the Mac.
- **Taps.** A tap clicks that point on the Mac; scroll, typing and keys go through too. They count as your input, so the agent pauses for them as it does when you move the real mouse.
- **The Mac's sound.** ScreenCaptureKit audio at 48 kHz, leaving out the app's own voice, sent only while 🔊 is on.
- **The lid closed.** With *Keep working with the lid closed* on, closing the lid with no monitor attached makes a virtual display at the built-in screen's size and mirrors the built-in screen onto it, so macOS keeps a desktop to draw, click and capture. The live feed follows the new main display. Opening the lid, or quitting, gives the desktop back.

The wire format (binary `01` / `02` / `03`, JSON commands) is in [docs/phone.md](docs/phone.md#how-it-works).

### How the decision model works

Vision models name things well but point at them badly, so every click carries the name of its target and macOS Accessibility checks the point before the mouse moves (see *Checked clicks* below). Those name rules settle most clicks. For the ones they can't, Open Skydive asks TypeSafe's [Jev](https://docs.typesafe.ai/introduction), a decision model that answers typed questions with probabilities in about a tenth of a second. It is used in the agent loop and in live calls.

| Question | Asked when | Its answer is used when |
|---|---|---|
| **Which element does the click mean?** Jev picks from up to 12 named controls near the point, nearest first, or "click where it aimed" | the rules would move the click off the point, the thing under it has another name, or nothing there can be read. A click already on its target is never asked about | confidence ≥ 0.7 |
| **Where is the target on the screen?** The same question, with the newest screenshot | nothing at the point can be read (icons, canvases, unnamed buttons) | Jev is ≥ 0.7 sure the target is on screen and ≥ 0.5 sure of a control-sized box (≤ 40% of the screen). A second look at a 320 px square around the box sharpens it for small icons. Below 0.3 that it is on screen, the click is held once |
| **Does the screen show the task done?** The screenshot after, and the one before | a live call's `done` follows a click that couldn't be confirmed, or one that changed nothing | ≥ 0.8 passes; ≤ 0.3 holds it and tells the model to finish or fix it; in between, the rules decide. Each `done` is checked once |
| **Was that phrase meant for me?** Text only | spoken input between tasks that isn't clearly a request (a call, a TV, someone in the room) | below 0.2 it is ignored |

**It can't make a click riskier.** It never lets a click through that the rules refused. A click on close, delete, remove, discard, trash, quit, unfollow, unsubscribe, leave, log out or sign out is never moved more than 24 pt on its say-so, since such buttons come many to a name.

**It never blocks.** Without a key, after 1.5 s without an answer, or below its thresholds, the rules decide exactly as before. Screenshots are sent to TypeSafe only for the two screen questions above. Every answer is logged with its timing, for example `decider: "Close": Answer { … } -> Some(Pick(Aim)) in 104ms`.

**Turn it on** in **Settings → Decision model (Jev)**, where *Check connection* sends one tiny question and shows how long Jev took. Or in the config file:

```toml
[decider]
api_key_env = "TYPESAFE_API_KEY"      # or api_key_file = "~/.config/open-skydive/typesafe.key"
# min_confidence = 0.7                # below this, the rules decide
# timeout_ms = 1500                   # give up and use the rules after this long
```

**How it is tested.** The offline tests run with `cargo test`; the four probes ask the real model and need a key:

```sh
cargo test decider        # 18 tests: only unsure clicks are asked, sure answers win, a refusal is never undone, risky clicks never move far

export TYPESAFE_API_KEY=…
cargo test --release jev_probe -- --ignored --nocapture                 # replays clicks that went wrong in real calls
PROBE_FRAME=shot.jpg PROBE_TARGET=Like PROBE_SPOT=0.33,0.52 \
  cargo test --release jev_box_probe -- --ignored --nocapture           # boxes a target on a real screenshot and scores the box
PROBE_AFTER=after.jpg PROBE_BEFORE=before.jpg PROBE_REQUEST="…" PROBE_SUMMARY="…" \
  cargo test --release jev_done_probe -- --ignored --nocapture          # is this screen done, with and without the one before?
PROBE_PHRASES="open my mail|no, I already sent it" \
  cargo test --release jev_addressed_probe -- --ignored --nocapture     # which phrases are meant for the agent (uses [decider] from your config)
```

Measured results are in [Benchmarks](#benchmarks); every run, with timings, is in [docs/benchmarks.md](docs/benchmarks.md#the-decision-model-jev).

<details>
<summary><b>The agent loop</b></summary>

Each turn is built from the newest instruction and the newest frames of the live feed (10 fps by default). The model's reply **streams**, and every tool call runs the moment its arguments are complete, while the model is still writing the rest. After each action the agent waits for the screen to settle before looking again. Models with native function calling use it; any other model can use Hermes-style `<tool_call>` tags, and text-only models can pair with a small vision model (“eyes”) that describes the screen.

Tools: `click`, `move_mouse`, `drag`, `scroll`, `type_text`, `key`, `open_app`, `open_url`, `wait`, `annotate`, `clear_overlay`, `set_overlay_style`, `say`, `ask_user`, `list_windows`, `reflex`, `done`, plus `use_skill` and any tools from connected MCP servers.

</details>

<details>
<summary><b>Live mode</b></summary>

A full-duplex session with a speech-to-speech model over a WebSocket, like a video call with your computer. Microphone audio streams straight into the model as audio, and screen frames stream alongside it (1 fps by default). The model answers with spoken audio and calls tools while it talks, through the **same executor and safety checks** as the agent loop.

- **Talk over it.** While the model speaks, its own voice comes back through the speakers. Open Skydive holds the microphone back during playback (so the model never interrupts itself) and listens on the device for *your* words. Say “stop”, “wait” or anything new and its voice is cut and your words go through.
- **Noise-tolerant.** Voice detection is tuned so a fan or typing doesn't cancel what it is doing.
- **Your language.** Set `[realtime] language` (defaults to your voice language, else English) so an accent doesn't make it switch languages.
- **Nothing stored.** Audio and frames pass through memory on their way to the socket.

Supported: **Gemini Live** (`BidiGenerateContent`, default model `gemini-4-live`; tested against the live service) and **OpenAI Realtime** (default model `gpt-realtime-2.1`). Start it by turning on the microphone, or launch straight into a call with `--listen`.

</details>

<details>
<summary><b>Checked clicks</b></summary>

Vision models name things well but point at them badly: in our probes Gemini Live named the right button every time and aimed 240–440 pt away from it. So the model gives each click a `target` (the label it means, such as “Polish” or “Send”), and macOS Accessibility checks the point before the mouse moves:

- **On target:** the element under the point carries that label, so the click goes ahead.
- **A little off:** the best-named element within 160 pt gets the click at its centre. The model is told where the click really went.
- **Far off:** the click moves only to the one element in the front window whose name matches exactly. A control's name is its label up to the first comma.
- **On something else:** the click is refused once and the model is told what is really there. Clicking the same spot again goes ahead.
- **Unknown:** no Accessibility information (canvas, game, unlabelled icon). On a screen that hasn't been checked yet, the live call first runs an aim check: the model points at two named texts on that screen and is told where they really are. Otherwise the click goes where it was aimed, and the result says it couldn't be confirmed.

After a click the live call waits up to 2.5 s for the screen to react. A text box taking focus counts as a reaction. If nothing changed, the model is told so, and its next `done` is held until it has looked again. `type_text` reads the focused field afterwards and reports whether the text landed, went missing, or had no field to go to.

</details>

<details>
<summary><b>Reflexes</b></summary>

A model round trip takes a second or more, which is too slow for anything that needs a reaction. With the `reflex` tool the model hands a perception → action loop to a local engine: a raw capture stream at the display's refresh rate (up to 120 fps, no scaling or JPEG), colour-blob detection (about 1.4 ms for a full frame in a release build), tracking, and a direct click. When the loop ends, the model gets a summary with measured per-stage timings.

Measure it yourself with the built-in reaction benchmark, a 16×16 grid where one square lights up at a time:

```sh
cargo run --release -- --reaction-test --seconds 60   # play it yourself, or let the agent play
cargo run --release -- --bench-reflex --seconds 30    # the reflex engine plays it, no model
```

</details>

<details>
<summary><b>Voice</b></summary>

- **Speech to text:** on-device macOS Speech by default (no key, audio never leaves the Mac), or any OpenAI-compatible `/audio/transcriptions` server (OpenAI, Groq, a local Whisper).
- **Early start:** audio is cut into phrases at natural pauses, and each phrase goes to the agent as soon as it is transcribed, so work starts while you are still talking.
- **Instant intents:** short commands such as “stop”, “wait”, “go ahead” or “yes, send it” are recognised on the device and acted on immediately. Anything longer goes to the model as new direction.
- **Spoken replies:** the system voice (`say`), or any OpenAI-compatible `/audio/speech` server, such as Kokoro-FastAPI or LocalAI (OpenAI shuts down its own speech models on January 6, 2027). If the server fails, the system voice reads the reply. Echo of its own voice is filtered out of the microphone.

</details>

<details>
<summary><b>Source layout</b></summary>

| Path | Role |
|---|---|
| `phone.rs`, `phone.html` | The phone page and its WebSocket: frames, the call's audio, chat, taps |
| `vdisplay.rs`, `awake.rs` | Staying awake; the virtual display that keeps a desktop with the lid closed |
| `macsound.rs` | The Mac's sound for the phone (ScreenCaptureKit audio) |
| `telegram.rs` | The Telegram bot |
| `decider.rs` | The optional decision model (Jev): element picks, boxes on a screenshot, `done` checks, addressed speech |
| `ax.rs`, `page.rs` | What is under a point (Accessibility) and where a control is on a web page |
| `agent.rs`, `agent/live.rs` | Agent loop and live sessions |
| `advisor.rs`, `lessons.rs` | A stronger model to ask when a call is stuck; past mistakes carried into the next call |
| `realtime/` | Gemini Live and OpenAI Realtime clients, low-latency audio playback |
| `reflex.rs` | Local perception → action loops |
| `llm/` | Streaming OpenAI-compatible and Anthropic clients, Hermes tag parser |
| `capture.rs` | Live screen feed, frame history, settle detection, fast raw stream |
| `tools.rs`, `guard.rs`, `redact.rs` | Tool definitions, safety checks on every action, keys kept out of errors and logs |
| `control.rs`, `watch.rs` | Mouse and keyboard output; takeover and hotkey detection |
| `voice.rs`, `intent.rs`, `speech.rs` | Voice input, instant commands, spoken replies |
| `skills.rs`, `mcp.rs`, `bridge.rs` | Skills loader, MCP client, and the MCP server other agents use |
| `bench.rs` | Reaction benchmark |
| `ui/` | Bar, orb, chat window, settings and overlay (`egui`) |

</details>

## Documentation

| Guide | What's in it |
|---|---|
| [Your Mac on your phone](docs/phone.md) | Setup with Tailscale, the call, control, the Mac's sound, the lid closed, privacy, troubleshooting, the protocol |
| [Live calls](docs/live-calls.md) | Checked clicks, finding things by name, the decision model, the aim check, the advisor, lessons |
| [Everything it does](docs/features.md) | Instant commands, guide mode, Telegram, the MCP server, private mode, link and key safety |
| [Benchmarks](docs/benchmarks.md) | Every measurement, what didn't help, and the commands to reproduce them |
| [MCP server](docs/mcp-server.md) | Letting Claude Code, Cursor and other agents drive Open Skydive |
| [Linux (experimental)](docs/linux.md) | Hyprland setup, device access, the overlay window rule, what works and what is missing |

## Limitations

- Built and tested on macOS. Linux is experimental: on Hyprland (Wayland) it clicks, types, captures and notices takeover, but checked clicks, private mode, reflexes and other desktops are not there yet ([details](docs/linux.md)). Windows is untested.
- Live mode is experimental and needs a realtime API key. Gemini Live is tested against the live service; OpenAI Realtime only against its documented message format. There is no acoustic echo cancellation yet, so on laptop speakers interrupting can take a moment; headphones make it instant.
- Reflexes detect coloured targets; they are not general vision.
- Results depend heavily on the model: small local models handle simple tasks, while larger models are far more reliable.

## Contributing

Issues and pull requests are welcome, especially Windows support, more Linux desktops (see [docs/linux.md](docs/linux.md)), acoustic echo cancellation for live mode, new skills, and benchmark results from other machines. Run `cargo test` and `cargo clippy --all-targets` before sending a change.

If Open Skydive is useful to you, a ⭐ helps other people find it.

### Contributors

- **[Satish Ramteare (@sramteare)](https://github.com/sramteare)**: Linux support ([#91–#97](https://github.com/Rikinshah787/open-skydive/pulls?q=is%3Apr+author%3Asramteare)): the uinput mouse and keyboard for Wayland, takeover, Esc Esc and the hotkey through evdev, screen capture with grim on Hyprland, sizing the overlay to the monitor, keeping the app's own windows out of captures, launching apps by their desktop entry, and the `linux` skill.

Thank you! Every merged pull request gets a line here.

```sh
cargo test                              # unit, protocol and streaming tests
cargo clippy --all-targets
RUST_LOG=open_skydive=debug cargo run   # verbose logs
scripts/render-hero.sh                  # re-render docs/hero.png from docs/src/hero.html (needs Chrome)
node scripts/render-phone-shots.mjs     # re-render the phone screenshots from src/phone.html (needs Chrome)
```

<details>
<summary><b>Test aids and model probes</b></summary>

Screen Recording and Accessibility are granted to the app bundle, not to your terminal. So run these through the built app with `open`, which hands the output back:

```sh
APP="target/Open Skydive.app"; OUT=/tmp/aid.out
open -n -g -W -a "$APP" --stdout $OUT --stderr $OUT --args --ax-at 700 500 "Polish"   # what's at a point, and where a click for "Polish" would go (no click)
open -n -g -W -a "$APP" --stdout $OUT --stderr $OUT --args --ax-click - - "Polish"    # click by name, then put the pointer back (clicks for real)
open -n -g -W -a "$APP" --stdout $OUT --stderr $OUT --args --ax-type "hello"          # type into the focused field and report where it went
open -n -g -W -a "$APP" --stdout $OUT --stderr $OUT --args --screenshot shot.jpg      # the main display, scaled like a live frame
cat $OUT
```

The app writes logs only to stderr, so a launch from Finder keeps none. To keep a log of a live call, start it the same way with `--stderr ~/Library/Logs/OpenSkydive/open-skydive.log --args --listen`.

Two ignored tests talk to the real Gemini Live model (they need the realtime key). Run one at a time, because the key's quota refuses parallel sessions:

```sh
PROBE_ROUNDS=5 cargo test --release live_probe -- --ignored --nocapture   # does it act without narrating, and say one line at the end?
PROBE_FRAME=shot.jpg PROBE_ASK="Click the Polish button." \
  cargo test --release click_probe -- --ignored --nocapture               # what it clicks on a given screenshot
```

Set `PROBE_TRACE=1` to print every round of `live_probe`, not just the failures.

`bench/chess.html` is a board for measuring click accuracy: you play white against a simple computer, by clicking a piece and then its square. `?plain=1` gives the squares no Accessibility names, like most chess sites, so only the model's aim decides where a click lands. `aim_probe` renders nothing itself: take a 1280×832 screenshot of the board (for example `chrome --headless --window-size=1280,832 --screenshot`) and run

```sh
PROBE_FRAME=chess.jpg PROBE_SQUARES="e2 e4 g1 f3" cargo test --release aim_probe -- --ignored --nocapture
```

It prints how far each click landed from the square it named, and the hit rate.

</details>

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.

<sub>Open Skydive is an independent open-source project. It is not affiliated with or endorsed by OpenAI or Google and shares no code or assets with their products.</sub>
