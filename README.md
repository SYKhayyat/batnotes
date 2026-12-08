# batnotes

A keyboard overlay for capturing and finding plain-text notes. Hebrew and
other right-to-left text is first-class. Every note is a `.txt` file in one
folder, so you can grep it, sync it or back it up like any other file.

## Use

Start `batnotes` once; it stays in the background. Then:

| Key | Does |
| --- | --- |
| `Super+Shift+Space` (`Cmd+Shift+Space` on macOS) | show the overlay: `A` new note, `B` your notes |
| `Super+Shift+L` | straight to your notes |
| `Ctrl+S` / `Ctrl+Enter` | save / save and close |
| `Esc` | one step back; closes from the top |
| `/` | search, from the list |
| `Alt+Up` / `Alt+Down` | reorder the selected note |
| `Ctrl+Shift+D` | flip the note between right-to-left and left-to-right |
| `Ctrl+,` | settings, where every key can be rebound |

Closing always saves what you typed. Running `batnotes --show` (or
`--show-notes`) while it is already running brings up the running copy. Bind
that command in your desktop's shortcut settings if the built-in hotkey can't
reach your session (for example Wayland without the portal).

Notes live in `~/.local/share/batnotes/notes` on Linux, in
`~/Library/Application Support/batnotes/notes` on macOS and in
`%APPDATA%\batnotes\notes` on Windows. The folder is configurable in settings.

## Build

You need Rust (stable) and GTK 4.10 or newer.

- **Linux:** install `libgtk-4-dev` (Debian/Ubuntu) or `gtk4-devel` (Fedora),
  then `cargo build --release`. On Nix: `nix develop -c cargo build --release`.
- **macOS:** `brew install gtk4 pkg-config`, then `cargo build --release`.
- **Windows:** in an MSYS2 UCRT64 shell,
  `pacman -S mingw-w64-ucrt-x86_64-{gtk4,pkgconf,rust}`, then
  `cargo build --release`.

CI builds and tests all three platforms (`.github/workflows/ci.yml`).

## Global hotkey, by platform

- **Windows, macOS:** the system hotkey API, which needs no setup.
- **Linux X11:** an X key grab.
- **Linux Wayland:** the XDG GlobalShortcuts portal if you enable it in
  settings. Otherwise, on KDE, batnotes writes its two shortcuts into
  `kglobalshortcutsrc`. Anywhere else, bind `batnotes --show` yourself.

See `SRS.md` for what the app promises, `DESIGN.md` for its structure and
`BUILD-NOTES.md` for the history of how each hard part was solved.
