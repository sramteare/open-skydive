# Linux (experimental)

Linux support is new and has been tested on **Hyprland 0.53.3** (Wayland), on Ubuntu, with two 4K monitors at fractional scales. Other Wayland compositors and X11 build and start, but input mapping, capture and the overlay are wired up for Hyprland only. The plan and progress are tracked in [#46](https://github.com/Rikinshah787/open-skydive/issues/46).

Linux support was contributed by **[Satish Ramteare (@sramteare)](https://github.com/sramteare)**.

## What works on Hyprland

| Area | How it works |
|---|---|
| **Mouse and keyboard** | A virtual input device (`open-skydive virtual input`) through `/dev/uinput`. Clicks land on the exact pixel at fractional scales, across monitors. Typing uses a US key map. |
| **Takeover, Esc Esc and the hotkey** | The keyboards and pointers in `/dev/input` are read directly, skipping the app's own virtual device, so any real motion, click or touch is yours. |
| **Screen capture** | `grim` on the monitor that input aims at, at about 7 fps on a 4K monitor. The app's own bar and chat window are greyed out of the frames the model sees. |
| **Overlay** | Sized to that monitor's logical size. |
| **Opening apps and links** | `open_app` finds the app's desktop entry, including snap and Flatpak apps, and reports when nothing launched. "Open this in Firefox" opens Firefox, not the default browser. |
| **Skills** | A bundled `linux` skill: work out which desktop this is, never assume GNOME, leave tiling layouts alone, and search the web when stuck. |
| **Window list** | `list_windows` reads `hyprctl` for monitors, workspaces (special ones included) and windows, and flags a full-screen window on a hidden special workspace. Read-only, so it works in guide mode. |

## Setup

### 1. Build

You need Rust 1.85 or later and these system libraries (Debian and Ubuntu names):

```sh
sudo apt-get install -y --no-install-recommends \
  pkg-config clang libclang-dev \
  libx11-dev libxcb1-dev libxrandr-dev libxkbcommon-dev libxdo-dev libxi-dev libxtst-dev \
  libwayland-dev libegl-dev libgbm-dev libdbus-1-dev libpipewire-0.3-dev \
  libasound2-dev libssl-dev
cargo build --release
```

### 2. Tools on your PATH

- **`hyprctl`** for the monitor layout and window positions. It comes with Hyprland.
- **`grim`** for screen capture. Without it, capture fails with "grim is not installed".
- **`gtk-launch`** or **`gio`** to open apps.

### 3. Device access

The app writes to `/dev/uinput` (its virtual mouse and keyboard) and reads `/dev/input/event*` (your keyboards and pointers, for takeover and the hotkey). Both need the `input` group:

```sh
sudo usermod -aG input "$USER"   # then log out and back in
```

On distributions where `/dev/uinput` isn't group-writable, add a udev rule:

```sh
echo 'KERNEL=="uinput", GROUP="input", MODE="0660"' | sudo tee /etc/udev/rules.d/99-uinput.rules
sudo udevadm control --reload && sudo udevadm trigger
```

Without `/dev/uinput`, the app falls back to `enigo`, which can't reach native Wayland windows. Without `/dev/input`, it shows a notice, and takeover, Esc Esc and the hotkey stay off.

**Privacy:** the input reader keeps only which of a few keys are held at that moment (Escape, the modifiers, letters, digits, F1–F12), plus counts of motion and clicks. Nothing is logged or stored, and no text is reconstructed.

### 4. Hyprland window rule for the overlay

A Wayland app can't place its own window, so the full-screen overlay needs a rule to sit in the monitor's top-left corner without stealing focus. In `hyprland.conf`:

```
windowrule {
    name = open-skydive-overlay
    match:title = ^(Open Skydive Overlay)$
    float = true
    pin = true
    move = 0 0
    no_blur = true
    no_shadow = true
    no_focus = true
    no_anim = true
    border_size = 0
}
```

If you use a title-bar plugin such as hyprbars, also give Open Skydive's windows no bar. Plugin decorations aren't part of the window geometry Hyprland reports, so they wouldn't be greyed out of captures.

### 5. Config

In `~/.config/open-skydive/config.toml`:

```toml
[voice]
engine = "api"                  # on-device speech is macOS only

[behavior]
hotkey = "super+shift+space"    # the default, cmd+shift+space, means Super+Shift+Space here
```

Pick a hotkey that your Hyprland binds don't already use: `Super+Shift+Space` is a common one for toggling floating windows.

To force the old input path, set `OPEN_SKYDIVE_INPUT=enigo`.

## Not yet on Linux

- **Checked clicks:** the accessibility layer (`ax.rs`) is a stub, so clicks aren't checked against the element under the pointer. Planned through AT-SPI2.
- **Front app and private mode:** the front app isn't detected yet, so private mode doesn't work on Linux.
- **Reflexes:** the fast capture stream still uses the screenshot portal on Hyprland, which is slow.
- **Other compositors:** Sway, GNOME, KDE and X11 lack the `hyprctl`-based monitor mapping and `grim` capture.
- **Keyboard layouts:** typing needs a US layout. With another layout the mouse works, but typing is refused rather than typing the wrong characters.
- **Overlay placement** relies on the window rule above until a layer-shell overlay lands.
- The overlay is sized once at launch. Restart the app after changing that monitor's resolution or scale.

## Tests

`cargo test` runs the Linux unit tests anywhere, without devices. The hardware tests drive the real screen and are skipped by default:

```sh
cargo test hardware_ -- --ignored   # needs Hyprland, grim and kitty
```
