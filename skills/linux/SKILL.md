---
name: linux
description: Operate a Linux desktop — launching and switching apps, windows and workspaces, settings, screenshots and keyboard shortcuts. Use on Linux whenever a task involves the desktop itself, or when moving between apps.
---

# Linux

Linux desktops differ a lot (GNOME, KDE, Hyprland, Sway, Xfce…). Work out
which one you are on from the screen before relying on any desktop's
shortcuts, and never assume GNOME: there may be no "Activities" corner, no
dock and no Alt+F2.

## Apps
- Launch or focus: `open_app "Name"` is fastest and works on every desktop.
  Use the name shown in app menus ("Files", "Text Editor", "Firefox"). If it
  says the app is not installed, believe it: try another name it might have
  ("Nautilus" for Files) or tell the user, rather than hunting for icons.
- Web pages: `open_url` with `app` set only when the user named a browser.
- Shortcuts use `ctrl`, not cmd: copy `ctrl+c`, paste `ctrl+v` (in a
  terminal `ctrl+shift+c` / `ctrl+shift+v`), undo `ctrl+z`, find `ctrl+f`,
  save `ctrl+s`, close a tab or document `ctrl+w`, quit many apps `ctrl+q`.
  Preferences are usually in the app's main menu (☰ at the top right in
  GNOME apps) or `ctrl+,`.
- Switch apps: `alt+tab` on most desktops.

## Windows
- On a tiling desktop (Hyprland, Sway, i3) windows fill the screen side by
  side and do not resize by dragging their corners. Leave the layout alone
  unless the user asked; work in the window as it is. If a window is too
  small to use, focus it and look for the desktop's fullscreen or float
  shortcut (often `super+f`) instead of dragging.
- On other desktops, double-click a title bar to maximise.

## When you don't know how
- If you don't know where a setting is or how something works on this
  desktop or in this app, search for it: `open_url
  "https://duckduckgo.com/?q=<desktop or app> <what you need>"` and read the
  answer, then come back. Two minutes of reading beats ten of guessing.

## Settings and the terminal
- Desktop settings: `open_app "Settings"` and use its search field.
- Never type into a terminal unless the user asked you to use one, and
  never run commands that change the system (sudo, package managers,
  deleting files) without asking.
