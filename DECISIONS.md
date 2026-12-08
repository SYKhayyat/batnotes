# Decisions — 2026-12-08

Every fork that was open on the product, and the way it was called. Written down
so the next session does not re-litigate them, and so the SRS can be amended once
rather than by drift.

Line numbers and file names refer to the tree at `aafa1a0`.

Status: **ruled**. Nothing here is built yet except D19 (the UI rewrite, merged).
Each heading carries what it changes, so implementation can be read off the list.

---

## Product shape

### D1 — The chooser screen: keep it
The hotkey opens a two-door screen ("New note" / "My notes") and capture costs
one extra keystroke. Kept deliberately: it is the first thing a new user sees,
it is where the two entry points and their keys are taught, and it is the only
place that shows the library's size at a glance.

SRS F1–F4 stand unchanged.

### D2 — A note's name: from the title, then changeable
A note has three layers, and they are not the same thing:

| Layer | What it is | Where it shows |
|---|---|---|
| **Name** | the filename on disk | its own field above the text |
| **Title** | first non-blank line of the body | the row's second line |
| **Contents** | the body | the editor, and the row's snippet when searching |

While the title is being typed the name field previews the name the file will
get (`Grocery list for Friday` → `grocery-list-for-friday`). Editing the name
field detaches it from the title permanently. Collisions get `-2`, `-3`.

Readable names replace `model::new_id`'s hex (`18ef486a3262c445-1.txt`). This
also satisfies SRS 5.3 ("locale handling for Hebrew filenames") — `is_alphanumeric`
is true for Hebrew, so the slug keeps the letters.

### D3 — Focus-loss prompt: default to `AutoHide`
`hide()` already saves quietly, so the prompt asks for a decision about work
that is already safe. The mechanism stays; the default stops showing it. SRS 4.1
therefore still passes on request (Settings → "When focus is lost").

### D4 — Default keys: conform to the SRS (`Alt+A` / `Alt+B`)
Bare `A`/`B` with a typing guard is faster, but the spec asks for the Alt pair
and the guard only covers text fields — a bare `A` still fires while the list has
focus. Conforming. Existing configs that saved `A`/`B` need a one-time migration.

### D5 — Drag-and-drop reordering: not built
SRS F15 asks for it; SRS F16 (keyboard) is already met by `Alt+↑`/`Alt+↓`.
F15 is amended. Reordering is rare, and a drop target inside a list rebuilt from
a fingerprint is the most fragile thing the UI could contain.

### D6 — Notes directories: several, not one
SRS F19 says *change* the notes directory. Changed to **add and remove** folders:

- The library shows **all** roots merged, each row labelled with its folder.
- Settings → Storage lists the roots: **Add folder…**, remove (which forgets the
  folder and **never deletes files**), and a per-root **shown** toggle, so you can
  narrow the list to one folder or any subset without removing it.
- Each root keeps its own `.order.toml`. `Alt+↑`/`↓` moves a note within its root
  and stops at the folder's edge, so "order" still means something when the list
  is merged.
- Ids become **absolute paths** (unambiguous across roots, and renames become a
  plain `fs::rename`).
- Config: `roots: Vec<Path>`; the existing `notes_dir` is read as the first root.

This is the largest item in the register and must be built *after* D2/D7/D12,
because all of them change what an id is.

### D7 — Search matches the name, the title and the contents
`search::Hit {Name, Title, Content}` finally earns its place: it was declared and
never constructed, because with hex filenames "search filters filenames"
(SRS F13) was unimplementable. Now it is. Name hits sort first.

### D8 — Performance targets: measured, then amended
SRS 5.1 promises <50 ms open, <150 ms search over 10,000 notes, <80 MB, <16 ms
typing. None of it has ever been measured. A synthetic 10k-note fixture goes in
first; the SRS is then amended to whatever the numbers are.

### D9 — One global hotkey
`Meta+Shift+Space` opens the overlay. `Meta+Shift+L` (and `config.notes_hotkey`
with its Keys-tab row and registration) is removed: two registrations are twice
the chance one silently fails. `--show-notes` stays as a plain CLI entry point,
so anyone who wants a second key can bind it in their desktop.

### D22 — The shipped key set gets audited (open, do not implement yet)
D4 settled only the two chooser keys. The other thirteen shipped bindings have
never been reviewed as a set, and D4 creates a collision on its own: `Alt+B` is
already `ShowLibrary`, so conforming gives two commands one key.
`OpenLibrary` and `ShowLibrary` differ only in which view you are standing in —
one of them should go.

The audit, to be done as part of Phase 1 rather than guessed at now:

- **Collapse** `OpenLibrary`/`ShowLibrary` into one command with one key.
- **Sweep all fifteen** for anything that collides, that cannot fire in the view
  where it is advertised, or that no user would guess.
- **Every command has a key**, and that key is shown on the control that performs
  it and in the hint bar.
- Nothing gets bound to a bare letter where a text field could be focused.

Verdict to be recorded by amending this file, not by silently changing defaults.

### D23 — Keyboard-first is a standing rule
Not a feature, a gate: **a feature without a key binding is not finished.**
Concretely, for everything above and everything after:

- Every action is reachable from the keyboard; the mouse is always an alternative,
  never the only route (SRS 5.3).
- Every button carries its key as a chip, and the hint bar lists only what the
  buttons cannot say.
- Focus lands somewhere usable on every view change — the caret in the editor,
  the list in the library, the query in search — and never on nothing.
- The list is fully drivable: arrows move, `Enter` opens, `Delete` deletes,
  `Alt+↑/↓` reorders, one key jumps to search, one to rename.
- Opening, capturing, saving and closing never require leaving the home row.

---

## Files and storage

### D10 — Existing notes: no migration
The two notes in the author's library were test data and have been deleted.
Nothing renames files behind a user's back; notes created before D2 keep their
hex names until deleted by hand.

### D11 — Where a chosen name lives: in the filename
Collapsed by D2. No sidecar title override is needed — the file stem *is* the
name, which keeps `.dir` sidecars meaning exactly one thing (direction).

### D12 — Rename entry point: the name field plus `Ctrl+R`
The name field above the text is the only rename affordance; `Ctrl+R` focuses it
and is listed in the Keys tab like every other command (SRS 5.3: primary actions
reachable without a mouse). No per-row rename in the list.

---

## Entry points and desktops

### D13 — The XDG GlobalShortcuts portal: kept, to be verified in a VM
`hotkey.rs:326–565` (~240 lines) is the only in-app route to a global key on a
native Wayland session: it asks `xdg-desktop-portal` for the key over D-Bus and
the desktop shows its own confirmation. It is off by default because
`CreateSession` used to segfault `xdg-desktop-portal` on Plasma 6.

Kept, and **verify it in a Wayland VM** (Plasma 6 first): boot the VM, flip
Settings → "Use the XDG GlobalShortcuts portal", press the key, and watch
`journalctl -u xdg-desktop-portal-kde` for a crash. Until that passes, the
setting's tooltip keeps saying it may be unstable.

### D14 — The KDE shortcut writer: kept, and the button made honest
`hotkey.rs:762–873` (~145 lines) appends a `[services]` block to
`kglobalshortcutsrc`, which is the one way a global key survives on Wayland under
Plasma. Kept, with two fixes:

- "Apply desktop shortcut" is only offered where it can work (Plasma). Elsewhere
  it says the truth: bind `batnotes --show` in your own keyboard settings.
- **Research later:** a GNOME equivalent. GNOME 48+ is said to expose
  `GlobalShortcuts` through the portal (with a `BindShortcuts` bug fixed in 49),
  and `org.gnome.settings-daemon.plugins.media-keys` custom keybindings are the
  other candidate. Unverified — confirm in the same VM session as D13.

### D15 — Where the three mechanisms are explained: Settings only
X11 `XGrabKey`, the portal, and "bind `--show` yourself" all exist. The Keys tab
says which one is live and which one would work on this desktop. No README
section.

### D16 — macOS and Windows: say "unverified for now"
Both compile and pass the 70 tests in CI; neither has ever been launched. The
README says so, and the Keys status reads "unverified" on those platforms. Stops
a Mac user concluding the app is broken when it is only untested.

### D17 — Autostart: its own switch
Today `~/.config/autostart/batnotes.desktop` is written as a side effect of
"Apply desktop shortcut" — a button that says "shortcut" also installs a startup
entry, with no way to see or reverse it. It becomes a "Start at login" switch in
Settings → General, and the shortcut button stops writing it.

### D18 — Icon and desktop entry: both (not built yet)
No icon exists; the runtime entry uses a stock GNOME icon and `NoDisplay=true`.
An SVG in the app's palette ships in the repo, the `.desktop` entry becomes
visible in menus (so the app can be found and launched without the command), and
`flake.nix` installs both. Icon to be hand-written in the palette unless a
generated one is asked for.

---

## Release and hygiene

### D19 — PR #2: merged
The persistent-widget rewrite, plus the six bugs that running the window turned
up (nothing focused in the list, a `Ref` outliving an `if let` around `act`, the
confirmation pinned to the top, Escape walking away from the confirmation, the
homogeneous-stack width, panic messages discarded). Merged 2026-12-08 at
`aafa1a0`. `BUILD-NOTES.md` §7.7 records the architecture.

### D20 — A headless UI test: added to CI
There are 70 unit tests and none that touch a widget. Several of the bugs above
would have been caught by building the `Ui`, running a tick and asserting no
panic. The Linux CI job gains `xvfb-run cargo test` with a `gtk4::init`-gated
test that builds the window, ticks, dispatches each widget-bearing action and
ticks again.

### D21 — Debug logging: kept
`BATNOTES_DEBUG_UI=1` (actions, view switches, list rebuilds) and the `keylog`
marker file (raw keycodes and the action they resolved to). Silent by default;
they are what made the last round of bugs findable.

---

## Build order

1. **One note, one name** — D2, D7, D10, D11, D12. Storage gains `create` (name
   from title, collision suffix) and `rename`; the editor gains the name field;
   `Ctrl+R` focuses it; rows show name over title; search gains name hits.
2. **Many folders** — D6. Roots, path ids, per-root order, merged list with
   folder labels, add/remove/show in Settings → Storage.
3. **Keys and desktops** — D4, D9, D14, D15, D16, D17, and the D22 audit (which
   is really part of phase 1, since it changes what the chooser's keys mean).
4. **Ship quality** — D3, D5, D8, D18, D20, plus the SRS amendment section
   (F4, F13, F15, F19, 5.1) and this file's links from `README`.
5. **Verification that needs a desktop I do not have** — D13 and D14 in a
   Wayland VM (Plasma 6, then GNOME for the research item), and a first launch
   on macOS and Windows.

## Consequence for the SRS

Amended when the code lands: **F4** (Alt-A/Alt-B), **F13** (name + title +
contents), **F15** (dropped — keyboard only), **F19** (add/remove folders, not
change one), **5.1** (numbers replace by measurement), **4.2 F1** stays (chooser
kept). Everything else in the SRS stands.
