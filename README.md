# batnotes

A keyboard overlay for capturing and finding plain-text notes. Hebrew and
other right-to-left text is first-class. Every note is a `.txt` file in one
folder, so you can grep it, sync it or back it up like any other file.

## Use

Start `batnotes` once; it stays in the background. Then:

| Key | Does |
| --- | --- |
| `Super+Shift+Space` (`Cmd+Shift+Space` on macOS) | show the overlay: `Alt+A` new note, `Alt+B` your notes |
| `Alt+A` / `Alt+B` | new note / your notes, from the chooser |
| `Ctrl+S` / `Ctrl+Enter` | save / save and close |
| `Ctrl+E` | export a copy of the note to your downloads folder |
| `Ctrl+R` | put the caret in the note's name field |
| `Esc` | one step back; closes from the top |
| `/` | search, from the list |
| `Alt+Up` / `Alt+Down` | move the selected note within its folder |
| `Ctrl+Shift+D` | flip the note between right-to-left and left-to-right |
| `Ctrl+,` | settings, where every key can be rebound |

Closing always saves what you typed. Running `batnotes --show` (or
`--show-notes`) while it is already running brings up the running copy. If the
built-in global key cannot reach your session, Settings → Keys says which
mechanism would work on your desktop and what to bind.

### Names and folders

A note's **name** is its file name, and it starts out as a slug of the note's
first line: `Grocery list for Friday` becomes `grocery-list-for-friday.txt`
(Hebrew keeps its letters). Typing in the name field detaches the name from the
title, and from then on the file keeps the name you gave it; a name already in
use gets `-2`, `-3`.

Notes live in one or more folders. Settings → Storage adds folders, and any of
them can be hidden from the list without being forgotten. The default is
`~/.local/share/batnotes/notes` on Linux,
`~/Library/Application Support/batnotes/notes` on macOS and
`%APPDATA%\batnotes\notes` on Windows. Each folder keeps its own
`.order.toml`; removing a folder never deletes a file.

## Build

You need Rust (stable) and GTK 4.10 or newer.

- **Linux:** install `libgtk-4-dev` (Debian/Ubuntu) or `gtk4-devel` (Fedora),
  then `cargo build --release`. On Nix: `nix develop -c cargo build --release`.
- **macOS:** `brew install gtk4 pkg-config`, then `cargo build --release`.
- **Windows:** in an MSYS2 UCRT64 shell,
  `pacman -S mingw-w64-ucrt-x86_64-{gtk4,pkgconf,rust}`, then
  `cargo build --release`.

CI builds and tests all three platforms (`.github/workflows/ci.yml`).

## Platforms

Windows, macOS and Linux (X11 and Wayland) all build and pass the same test
suite in CI. The Linux build is the one that has been used; **the macOS and
Windows builds have never been launched**, so treat them as unverified for now.
On that, and on which global-hotkey mechanism is live on your desktop, Settings
→ Keys says what is true rather than what is expected.

See `SRS.md` for what the app promises, `DESIGN.md` for its structure,
`DECISIONS.md` for the calls behind the current shape, and `BUILD-NOTES.md` for
the history of how each hard part was solved.
