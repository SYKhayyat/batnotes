//! D14: the GNOME shortcut writer, exercised against a real `gsettings`.
//!
//! Ignored by default, because it needs two things this project cannot assume:
//! the `gsettings` tool and GNOME's `media-keys` schema. On a GNOME machine the
//! test just runs; on a build machine:
//!
//! ```text
//! nix shell nixpkgs#glib nixpkgs#gnome-settings-daemon -c \
//!   GSETTINGS_SCHEMA_DIR=… cargo test --release --test gnome_shortcut -- --ignored --nocapture
//! ```
//!
//! It writes into a temporary `$HOME` with GLib's keyfile backend, so it cannot
//! touch the shortcuts of whoever runs it.

// The GNOME writer only exists on Linux; nothing here applies elsewhere.
#![cfg(target_os = "linux")]

use std::process::Command;

use batnotes::hotkey::{self, HotkeySpec};

const KEYS: &str = "org.gnome.settings-daemon.plugins.media-keys";
const SLOT: &str = "org.gnome.settings-daemon.plugins.media-keys.custom-keybinding:/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/custom0/";

fn gs(args: &[&str]) -> String {
    let out = Command::new("gsettings")
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("running gsettings {}: {e}", args.join(" ")));
    assert!(
        out.status.success(),
        "gsettings {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn schema_available() -> bool {
    Command::new("gsettings")
        .arg("list-schemas")
        .output()
        .map(|out| {
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .any(|line| line == KEYS)
        })
        .unwrap_or(false)
}

#[test]
#[ignore]
fn the_gnome_shortcut_is_written_once_and_reads_back() {
    if !schema_available() {
        eprintln!("skipped: gsettings or the media-keys schema is not installed here");
        return;
    }

    let home = tempfile::tempdir().expect("temp dir");
    // GLib's keyfile backend keeps the settings under $HOME, so the test's
    // writes are invisible to the machine it runs on.
    std::env::set_var("HOME", home.path());
    std::env::set_var("XDG_CONFIG_HOME", home.path().join(".config"));
    std::env::set_var("XDG_DATA_HOME", home.path().join(".local/share"));
    std::env::set_var("GSETTINGS_BACKEND", "keyfile");
    std::env::set_var("XDG_CURRENT_DESKTOP", "GNOME");

    assert_eq!(
        hotkey::desktop_shortcuts(),
        hotkey::DesktopShortcuts::Gnome,
        "a GNOME session with gsettings in reach is a GNOME desktop"
    );

    let spec = HotkeySpec::parse("Meta+Shift+Space").expect("a valid binding");
    hotkey::install_desktop_shortcut(&spec).expect("writing the shortcut");

    let paths = gs(&["get", KEYS, "custom-keybindings"]);
    assert!(paths.contains("custom0"), "no slot was registered: {paths}");
    assert_eq!(
        gs(&["get", SLOT, "name"]).trim_matches('\''),
        "Batnotes",
        "the entry is named in the user's keyboard settings"
    );
    assert!(
        gs(&["get", SLOT, "command"]).contains("--show"),
        "the command is what the shortcut runs"
    );
    // GTK's spelling, not ours: this is the string media-keys has to accept.
    assert_eq!(
        gs(&["get", SLOT, "binding"]).trim_matches('\''),
        "<Shift><Super>space"
    );

    // A second press must update the same slot rather than leave two shortcuts
    // behind, which is what makes the button safe to press twice.
    hotkey::install_desktop_shortcut(&spec).expect("pressing it again");
    let paths = gs(&["get", KEYS, "custom-keybindings"]);
    assert_eq!(
        // Count slot paths, not the word "custom": the schema path itself
        // contains it twice.
        paths.matches("custom-keybindings/custom").count(),
        1,
        "one slot after two presses: {paths}"
    );

    // The desktop entry is what identifies the app to the portal, and what puts
    // it in the menu.
    let entry = home
        .path()
        .join(".local/share/applications/io.github.sykhayyat.batnotes.desktop");
    let text = std::fs::read_to_string(&entry).expect("the desktop entry was written");
    assert!(text.contains("NoDisplay=false"), "it must be findable in menus");
    assert!(text.contains("Icon=batnotes"), "and carry the app's icon");
    assert!(text.contains("--show"), "it launches the overlay");
}
