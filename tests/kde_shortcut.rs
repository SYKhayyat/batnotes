//! D14 and D17: what the Plasma path writes, and what it must not.
//!
//! No desktop needed: `kglobalshortcutsrc` is a file and the entry is a file,
//! so the writer is checked by reading them back. Everything is written into a
//! temporary `$XDG_CONFIG_HOME`/`$XDG_DATA_HOME`, so the shortcuts of whoever
//! runs this are untouched.

// The Plasma and GNOME shortcut writers only exist on Linux; the native hotkey
// backends cover the other two platforms, so there is nothing here to test
// there.
#![cfg(target_os = "linux")]

use batnotes::hotkey::{self, HotkeySpec};

const UUID: &str = "b4a7notes000000000000000000000001";

fn read(path: &std::path::Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("reading {}: {e}", path.display()))
}

#[test]
fn the_plasma_shortcut_is_written_once_and_nothing_else_is() {
    let home = tempfile::tempdir().expect("temp dir");
    std::env::set_var("HOME", home.path());
    std::env::set_var("XDG_CONFIG_HOME", home.path().join(".config"));
    std::env::set_var("XDG_DATA_HOME", home.path().join(".local/share"));
    std::env::set_var("XDG_CURRENT_DESKTOP", "KDE");

    assert_eq!(
        hotkey::desktop_shortcuts(),
        hotkey::DesktopShortcuts::Kde,
        "a Plasma session takes its shortcuts from kglobalshortcutsrc"
    );

    let spec = HotkeySpec::parse("Meta+Shift+Space").expect("a valid binding");
    hotkey::install_desktop_shortcut(&spec).expect("writing the shortcut");

    // One component, with the binding as an accelerator Plasma understands.
    let rc = read(&home.path().join(".config/kglobalshortcutsrc"));
    assert_eq!(
        rc.matches(&format!("[services][{UUID}]")).count(),
        1,
        "one service block: {rc}"
    );
    assert!(rc.contains("_launch=Meta+Shift+Space"), "the binding is recorded: {rc}");
    assert!(rc.contains("--show"), "and it launches the overlay: {rc}");

    // The entry is what makes the app findable without the command.
    let entry = home
        .path()
        .join(".local/share/applications/io.github.sykhayyat.batnotes.desktop");
    let text = read(&entry);
    assert!(text.contains("NoDisplay=false"), "it must be visible in menus");
    assert!(text.contains("Icon=batnotes"), "and carry the app's icon");

    // D17: writing a shortcut must not quietly install a login entry. That is
    // its own switch, and this was the side effect D17 exists to remove.
    assert!(
        !home.path().join(".config/autostart/batnotes.desktop").exists(),
        "the shortcut button must not write an autostart entry"
    );

    // Pressing it twice rewrites the same single block rather than appending.
    hotkey::install_desktop_shortcut(&spec).expect("pressing it again");
    let rc = read(&home.path().join(".config/kglobalshortcutsrc"));
    assert_eq!(
        rc.matches(&format!("[services][{UUID}]")).count(),
        1,
        "still one service block: {rc}"
    );

    // The old desktop-entry id is retired, so the menu cannot show two.
    std::fs::write(home.path().join(".local/share/applications/batnotes.desktop"), "[Desktop Entry]\n").unwrap();
    hotkey::install_desktop_shortcut(&spec).expect("writing again");
    assert!(
        !home
            .path()
            .join(".local/share/applications/batnotes.desktop")
            .exists(),
        "the entry older builds wrote is removed"
    );
}
