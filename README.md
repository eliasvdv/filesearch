# filesearch

A Spotlight-style file search popup for Wayland (Hyprland), written in Rust with GTK4.

It indexes your whole disk in memory (about 1 million files in about a second), so results appear as you type. Each search takes about 10–20 ms. Text and code files open in Neovim; everything else opens with its default app.

## Features

- Searches the whole filesystem, including drives mounted under `/run/media`. Skips `/proc`, `/sys`, `/dev`, `/run` and btrfs `.snapshots`.
- Ranks exact name matches first, then names that start with the search, then other matches. Your own files rank above system files, and hidden or cache folders (`.cache`, `node_modules`, `target`, ...) come last.
- Re-scans in the background when the popup opens and the index is more than 2 minutes old.
- Uses the current [Omarchy](https://omarchy.org) theme colors if one is installed; otherwise falls back to a dark theme.

## Keys

| Key | Action |
|-----|--------|
| Enter / click | Open the file (Neovim for text, default app otherwise) |
| Ctrl+Enter | Open the folder the file is in |
| Tab | Open a terminal in the selected folder (or the folder the selected file is in) |
| ↑ ↓, Ctrl+N / Ctrl+P | Move through results |
| Page Up / Page Down | Move a page |
| Esc | Clear the search, press again to close |

## Requirements

- A Wayland compositor that supports `wlr-layer-shell` (Hyprland, Sway, ...)
- `gtk4` and `gtk4-layer-shell`
- `nvim`, `xdg-terminal-exec` and `xdg-open` for opening files and folders (`uwsm-app` is used when present)

On Arch: `sudo pacman -S gtk4 gtk4-layer-shell`

## Install

```sh
cargo build --release
install -m755 target/release/filesearch ~/.local/bin/
```

Start the background process at login and bind a key to toggle the popup. For Hyprland:

```
exec-once = ~/.local/bin/filesearch daemon
bind = SUPER ALT, S, exec, ~/.local/bin/filesearch
```

## Commands

```
filesearch               show or hide the popup (starts the background process if needed)
filesearch show [text]   open the popup, optionally with a search filled in
filesearch hide          close the popup
filesearch daemon        run the background process
filesearch quit          stop the background process
filesearch bench [text]  build the index once and time a search
```
