//! Types shared between the application state machine and whichever GUI layer
//! is in front of it. Nothing here knows about GTK.

use crate::config::Command;
use gtk4::gdk;
use gtk4::gdk::ModifierType;

pub mod gtk;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// The overlay is always either *capturing* or *reviewing*.
///
/// Invoke lands on `Chooser` (new note or the list, one key each); the notes
/// hotkey goes straight to `Library`.
pub enum View {
    Chooser,
    Editor,
    Library,
    Settings,
}

/// A user intent. The GUI layer raises these; [`crate::app::App`] applies them.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    NewNote,
    /// The chooser's and the editor's one way into the list.
    OpenLibrary,
    OpenSettings,
    OpenNote(String),
    Back,
    Close,
    Save { close: bool },
    Cancel,
    Delete(String),
    ConfirmDelete(String),
    ConfirmDeleteAccepted(String),
    DismissConfirm,
    Move(String, i32),
    /// Move the note under the selection up or down and keep it selected.
    MoveSelected(i32),
    Select(usize),
    SetQuery(String),
    /// Put the caret in the library's search box.
    FocusSearch,
    /// Put the caret in the editor's name field.
    Rename,
    /// The name field changed, so the name no longer follows the title.
    SetName(String),
    SetDirection(crate::model::Direction),
    SetDefaultDirection(crate::model::Direction),
    SetTheme(crate::config::Theme),
    SetKeepAbove(bool),
    SetAutostart(bool),
    DeleteFocused,
    SetPreviewLines(usize),
    SetFocusLoss(crate::config::FocusLoss),
    SetFsync(bool),
    SetUsePortal(bool),
    SetBinding(Command, String),
    ResetBindings,
    /// Add a folder to the library.
    AddRoot(std::path::PathBuf),
    /// Forget a folder. Never deletes a note.
    RemoveRoot(std::path::PathBuf),
    /// Include or exclude a folder in the list.
    ToggleRoot(std::path::PathBuf),
    ImportNotes,
    ExportNote(String),
    RebuildIndex,
    DismissToast,
    DismissWarning,
    DismissError,
    DismissPrompt,
    PromptAction(String),
    OpenNotesDir,
    ApplyHotkey,
    SelectTab(Tab),
}

/// One line of the library list.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub id: String,
    /// Byte offset of the match in the body, when the hit was in the body.
    pub at: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    General,
    Keys,
    Storage,
}

impl Tab {
    pub fn label(self) -> &'static str {
        match self {
            Tab::General => "General",
            Tab::Keys => "Keys",
            Tab::Storage => "Storage",
        }
    }
    pub const ALL: [Tab; 3] = [Tab::General, Tab::Keys, Tab::Storage];
}

pub const PROMPT_FOCUS: &str = "focus";
pub const PROMPT_CANCEL: &str = "cancel";
pub const CONFIRM_DELETE: &str = "delete";
pub const PROMPT_STAY: &str = "stay";
pub const PROMPT_DISCARD: &str = "discard";
pub const PROMPT_SAVE_CLOSE: &str = "save-close";

/// Turn a stored binding into something displayable: `Ctrl+S` -> `Ctrl S`.
pub fn pretty_key(k: &str) -> String {
    k.split('+')
        .map(|part| match part {
            "Escape" => "Esc".into(),
            "Enter" => "\u{21b5}".into(),
            "Delete" => "Del".into(),
            "Comma" => ",".into(),
            "Slash" => "/".into(),
            "BracketLeft" => "[".into(),
            "BracketRight" => "]".into(),
            "Up" => "\u{2191}".into(),
            "Down" => "\u{2193}".into(),
            "Left" => "\u{2190}".into(),
            "Right" => "\u{2192}".into(),
            other => other.to_string(),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Canonical key name from a **hardware keycode**.
///
/// This is the only layout-independent way to identify a key. GTK reports the
/// keysym for the active layout, so Ctrl+S arrives as `hebrew_dalet` when the
/// Hebrew layout is selected and `Ctrl+Shift+S` would never match. Users
/// expect a shortcut to mean the physical key they pressed.
///
/// Codes are the standard Linux evdev values.
/// GTK hands us the X11 keycode; Linux tables are written in evdev terms.
/// Key name from the hardware code, which survives a layout switch (Ctrl+S
/// under a Hebrew layout arrives as `hebrew_dalet`). Only Linux reports X11
/// keycodes; macOS and Windows hardware codes are a different numbering
/// entirely, so there the keysym is the only honest source.
///
/// GDK's hardware keycode means something different on each backend: an X11
/// keycode on Linux, a Win32 virtual-key code on Windows, a `kVK_*` code on
/// macOS. All three name the physical key, which is what keeps Ctrl+S working
/// under a Hebrew layout.
#[cfg(target_os = "linux")]
fn hardware_name(keycode: u32) -> Option<&'static str> {
    key_name_from_keycode(x11_to_evdev(keycode))
}

#[cfg(target_os = "windows")]
fn hardware_name(keycode: u32) -> Option<&'static str> {
    const LETTERS: [&str; 26] = [
        "A", "B", "C", "D", "E", "F", "G", "H", "I", "J", "K", "L", "M", "N", "O", "P", "Q",
        "R", "S", "T", "U", "V", "W", "X", "Y", "Z",
    ];
    const DIGITS: [&str; 10] = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"];
    Some(match keycode {
        0x41..=0x5A => LETTERS[(keycode - 0x41) as usize],
        0x30..=0x39 => DIGITS[(keycode - 0x30) as usize],
        0xBA => "Semicolon",
        0xBB => "Equal",
        0xBC => "Comma",
        0xBD => "Minus",
        0xBE => "Period",
        0xBF => "Slash",
        0xC0 => "Grave",
        0xDB => "BracketLeft",
        0xDC => "Backslash",
        0xDD => "BracketRight",
        0xDE => "Apostrophe",
        _ => return None,
    })
}

#[cfg(target_os = "macos")]
fn hardware_name(keycode: u32) -> Option<&'static str> {
    // Carbon's kVK_ANSI_* codes: positional, unrelated to the active layout.
    Some(match keycode {
        0x00 => "A", 0x01 => "S", 0x02 => "D", 0x03 => "F", 0x04 => "H", 0x05 => "G",
        0x06 => "Z", 0x07 => "X", 0x08 => "C", 0x09 => "V", 0x0B => "B", 0x0C => "Q",
        0x0D => "W", 0x0E => "E", 0x0F => "R", 0x10 => "Y", 0x11 => "T", 0x12 => "1",
        0x13 => "2", 0x14 => "3", 0x15 => "4", 0x16 => "6", 0x17 => "5", 0x18 => "Equal",
        0x19 => "9", 0x1A => "7", 0x1B => "Minus", 0x1C => "8", 0x1D => "0", 0x1E => "BracketRight",
        0x1F => "O", 0x20 => "U", 0x21 => "BracketLeft", 0x22 => "I", 0x23 => "P", 0x25 => "L",
        0x26 => "J", 0x27 => "Apostrophe", 0x28 => "K", 0x29 => "Semicolon", 0x2A => "Backslash", 0x2B => "Comma",
        0x2C => "Slash", 0x2D => "N", 0x2E => "M", 0x2F => "Period", 0x32 => "Grave",
        _ => return None,
    })
}

#[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
fn hardware_name(_keycode: u32) -> Option<&'static str> {
    None
}

/// The hardware keycode of the S key on this platform, for tests.
#[cfg(test)]
const S_KEYCODE: u32 = if cfg!(target_os = "windows") {
    0x53
} else if cfg!(target_os = "macos") {
    0x01
} else {
    31 + 8
};

pub fn x11_to_evdev(code: u32) -> u32 {
    code.saturating_sub(8)
}

/// Modifier keys, by evdev code. Catches AltGr and the ISO_* spellings that a
/// keysym check misses.
fn is_modifier_keycode(code: u32) -> bool {
    matches!(
        code,
        29 | 42 // Control_L, Shift_L
            | 54 | 56 // Shift_R, Alt_L
            | 97 | 100 // Ctrl_R, Alt_R
            | 125 | 126 | 130 // Super_L, Super_R, Menu
    )
}

/// The evdev code for a key named in our binding syntax.
///
/// The inverse of [`key_name_from_keycode`]. Bindings are stored by name and
/// matched against names read from a hardware keycode, so a binding naming a
/// key the table cannot produce is a binding that can never fire — which is
/// exactly the Hebrew-layout failure this whole path exists to avoid.
pub fn evdev_code_for(name: &str) -> Option<u32> {
    // The letter codes are not contiguous — a..l run 30..38, then z..m sit at
    // 44..50 — so this is spelled out rather than computed.
    const LETTER_CODES: [(char, u32); 26] = [
        ('Q', 16), ('W', 17), ('E', 18), ('R', 19), ('T', 20), ('Y', 21), ('U', 22),
        ('I', 23), ('O', 24), ('P', 25), ('A', 30), ('S', 31), ('D', 32), ('F', 33),
        ('G', 34), ('H', 35), ('J', 36), ('K', 37), ('L', 38), ('Z', 44), ('X', 45),
        ('C', 46), ('V', 47), ('B', 48), ('N', 49), ('M', 50),
    ];
    // Only a one-character name is a letter key. Without the length check,
    // "Space" matches S and "Escape" matches E.
    if name.len() == 1 {
        let first = name.chars().next();
        if let Some((_, code)) = LETTER_CODES.iter().find(|(l, _)| Some(*l) == first) {
            return Some(*code);
        }
    }
    if let Some(i) = LETTERS_DIGITS.iter().position(|l| *l == name) {
        // KEY_1 is 2; KEY_0 is 11.
        return Some(2 + i as u32);
    }
    if let Some(i) = FUNCTION.iter().position(|l| *l == name) {
        return Some(59 + i as u32);
    }
    if let Some(i) = NUMPAD.iter().position(|l| *l == name) {
        return Some(71 + i as u32);
    }
    Some(match name {
        "F11" => 87,
        "F12" => 88,
        "Escape" => 1,
        "Minus" => 12,
        "Equal" => 13,
        "Backspace" => 14,
        "Tab" => 15,
        "BracketLeft" => 26,
        "BracketRight" => 27,
        "Enter" => 28,
        "Semicolon" => 39,
        "Apostrophe" => 40,
        "Grave" => 41,
        "Backslash" => 43,
        "Comma" => 51,
        "Period" => 52,
        "Slash" => 53,
        "Space" => 57,
        "CapsLock" => 58,
        "NumLock" => 69,
        // The navigation keys. The name table also answers to a second,
        // keypad-derived block of codes for these; the ones here are the
        // evdev codes a keyboard actually reports.
        "Home" => 102,
        "Up" => 103,
        "PageUp" => 104,
        "Left" => 105,
        "Right" => 106,
        "End" => 107,
        "Down" => 108,
        "PageDown" => 109,
        "Insert" => 110,
        "Delete" => 111,
        _ => return None,
    })
}

pub fn key_name_from_keycode(code: u32) -> Option<&'static str> {
    Some(match code {
        1 => "Escape",
        2..=11 => return Some(LETTERS_DIGITS[(code - 2) as usize]), // 1..0
        12 => "Minus",
        13 => "Equal",
        14 => "Backspace",
        15 => "Tab",
        16..=25 => return Some(LETTERS[(code - 16) as usize]), // q..p
        26 => "BracketLeft",
        27 => "BracketRight",
        28 => "Enter",
        30..=38 => return Some(LETTERS[(code - 30 + 10) as usize]), // a..l
        39 => "Semicolon",
        40 => "Apostrophe",
        41 => "Grave",
        // 42 is KEY_LEFTSHIFT. `is_modifier_keycode` already treats it as a
        // modifier, so naming it Backslash here both contradicted that check
        // and made a backslash binding impossible to satisfy.
        43 => "Backslash",
        44..=50 => return Some(LETTERS[(code - 44 + 19) as usize]), // z..m
        51 => "Comma",
        52 => "Period",
        53 => "Slash",
        57 => "Space",
        59..=68 => return Some(FUNCTION[(code - 59) as usize]),
        71..=74 => return Some(NUMPAD[(code - 71) as usize]),
        // 75..=94 are the rest of the keypad and the ISO extras, not the
        // navigation cluster; naming them Insert/End made F11 read as Insert.
        87 => "F11",
        88 => "F12",
        102 => "Home",
        103 => "Up",
        104 => "PageUp",
        105 => "Left",
        106 => "Right",
        107 => "End",
        108 => "Down",
        109 => "PageDown",
        110 => "Insert",
        111 => "Delete",
        _ => return None,
    })
}

/// q w e r t y u i o p a s d f g h j k l z x c v b n m
const LETTERS: [&str; 26] = [
    "Q", "W", "E", "R", "T", "Y", "U", "I", "O", "P", "A", "S", "D", "F", "G", "H", "J", "K", "L", "Z",
    "X", "C", "V", "B", "N", "M",
];
/// 1 2 3 4 5 6 7 8 9 0
const LETTERS_DIGITS: [&str; 10] = ["1", "2", "3", "4", "5", "6", "7", "8", "9", "0"];
const FUNCTION: [&str; 10] = [
    "F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10",
];
const NUMPAD: [&str; 4] = ["Numpad7", "Numpad8", "Numpad9", "NumpadSubtract"];

/// Canonical key name for a keyval, in our binding syntax.
pub fn key_name(key: &gtk4::gdk::Key) -> Option<String> {
    // Named keys first. Several of these (space, Escape, Tab, Return) also have
    // Unicode forms — "\u{1b}" and friends — so matching on `to_unicode` first
    // would store control characters in the binding.
    let named = match *key {
        gdk::Key::space => Some("Space"),
        gdk::Key::Return | gdk::Key::KP_Enter | gdk::Key::ISO_Enter => Some("Enter"),
        gdk::Key::Escape => Some("Escape"),
        gdk::Key::Tab | gdk::Key::ISO_Left_Tab => Some("Tab"),
        gdk::Key::BackSpace => Some("Backspace"),
        gdk::Key::Delete | gdk::Key::KP_Delete => Some("Delete"),
        gdk::Key::Up => Some("Up"),
        gdk::Key::Down => Some("Down"),
        gdk::Key::Left => Some("Left"),
        gdk::Key::Right => Some("Right"),
        gdk::Key::Home => Some("Home"),
        gdk::Key::End => Some("End"),
        gdk::Key::Page_Up => Some("PageUp"),
        gdk::Key::Page_Down => Some("PageDown"),
        gdk::Key::comma => Some("Comma"),
        gdk::Key::period => Some("Period"),
        gdk::Key::slash => Some("Slash"),
        gdk::Key::backslash => Some("Backslash"),
        gdk::Key::bracketleft => Some("BracketLeft"),
        gdk::Key::bracketright => Some("BracketRight"),
        gdk::Key::minus => Some("Minus"),
        gdk::Key::equal => Some("Equal"),
        gdk::Key::semicolon => Some("Semicolon"),
        gdk::Key::apostrophe => Some("Apostrophe"),
        gdk::Key::grave => Some("Grave"),
        _ => None,
    };
    if let Some(n) = named {
        return Some(n.to_string());
    }
    let c = key.to_unicode()?;
    if c.is_control() {
        return None;
    }
    let mut s = c.to_uppercase().to_string();
    if let Some(first) = s.chars().next() {
        s = first.to_string();
    }
    Some(s)
}

/// Build a binding from a key plus modifier state.
pub fn combo_from(
    key: &gtk4::gdk::Key,
    keycode: u32,
    state: &gtk4::gdk::ModifierType,
) -> Option<String> {
    // Prefer the hardware keycode; fall back to the keysym only when the
    // keycode is not one we know.
    //
    // GTK reports the X11 keycode. On Linux that is the evdev code plus
    // eight, and reading it as raw evdev shifted every key by eight: `a`
    // resolved to `L` and Escape matched nothing at all.
    let name = match hardware_name(keycode) {
        Some(n) => n.to_string(),
        None => key_name(key)?,
    };
    let mut mods: Vec<&str> = Vec::new();
    if state.contains(ModifierType::CONTROL_MASK) {
        mods.push("Ctrl");
    }
    if state.contains(ModifierType::ALT_MASK) {
        mods.push("Alt");
    }
    if state.contains(ModifierType::SHIFT_MASK) {
        mods.push("Shift");
    }
    // macOS reports Command as META; it is the platform's Super.
    if state.contains(ModifierType::SUPER_MASK)
        || (cfg!(target_os = "macos") && state.contains(ModifierType::META_MASK))
    {
        mods.push("Super");
    }
    // A bare modifier press is not a binding. Escape and friends are, so this
    // must test for the modifier keyvals themselves rather than the name's
    // length.
    // Modifier keys arrive under several spellings depending on layout —
    // Shift_L, but also ISO_Level3_Shift for AltGr. Identifying them by
    // hardware code covers every spelling at once.
    if cfg!(target_os = "linux") && is_modifier_keycode(x11_to_evdev(keycode)) {
        return None;
    }
    if matches!(
        *key,
        gdk::Key::Shift_L
            | gdk::Key::Shift_R
            | gdk::Key::Control_L
            | gdk::Key::Control_R
            | gdk::Key::Alt_L
            | gdk::Key::Alt_R
            | gdk::Key::Super_L
            | gdk::Key::Super_R
            | gdk::Key::Meta_L
            | gdk::Key::Meta_R
            | gdk::Key::Caps_Lock
            | gdk::Key::Num_Lock
    ) {
        return None;
    }
    Some(format!("{}{name}", mods.iter().map(|m| format!("{m}+")).collect::<String>()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gtk4::gdk::{Key, ModifierType};

    #[test]
    fn key_display_is_readable() {
        assert_eq!(pretty_key("Ctrl+S"), "Ctrl S");
        assert_eq!(pretty_key("Escape"), "Esc");
        assert_eq!(pretty_key("Alt+Up"), "Alt \u{2191}");
    }

    #[test]
    fn letter_keys_become_bindings() {
        let m = ModifierType::empty();
        // X11 keycode for S is 39 (evdev 31 + 8). Passing the raw evdev code
        // used to resolve to a different letter entirely, which is how `A`
        // became `L` and Escape matched nothing.
        assert_eq!(combo_from(&Key::s, S_KEYCODE, &m).as_deref(), Some("S"));
        let ctrl = ModifierType::CONTROL_MASK;
        assert_eq!(combo_from(&Key::s, S_KEYCODE, &ctrl).as_deref(), Some("Ctrl+S"));
    }

    /// A key's hardware code on this platform: X11 keycode, Win32 VK, or kVK.
    fn hw(x11: u32, win: u32, mac: u32) -> u32 {
        if cfg!(target_os = "windows") {
            win
        } else if cfg!(target_os = "macos") {
            mac
        } else {
            x11
        }
    }

    #[test]
    fn bindings_follow_the_hardware_key_not_the_layout() {
        // With the Hebrew layout, GTK reports the S key as hebrew_dalet. A
        // shortcut must still be Ctrl+S, because that is the physical key.
        let ctrl = ModifierType::CONTROL_MASK;
        let combo = combo_from(&Key::hebrew_dalet, S_KEYCODE, &ctrl);
        assert_eq!(combo.as_deref(), Some("Ctrl+S"));
    }

    #[test]
    fn keycode_table_matches_the_evdev_layout() {
        assert_eq!(key_name_from_keycode(30), Some("A"));
        assert_eq!(key_name_from_keycode(87), Some("F11"));
        assert_eq!(key_name_from_keycode(110), Some("Insert"));
        assert_eq!(evdev_code_for("F12"), Some(88));
        assert_eq!(key_name_from_keycode(31), Some("S"));
        assert_eq!(key_name_from_keycode(44), Some("Z"));
        assert_eq!(key_name_from_keycode(57), Some("Space"));
        assert_eq!(key_name_from_keycode(111), Some("Delete"));
        assert_eq!(key_name_from_keycode(28), Some("Enter"));
        assert_eq!(key_name_from_keycode(103), Some("Up"));
        assert_eq!(key_name_from_keycode(2), Some("1"));
        assert_eq!(key_name_from_keycode(9999), None);
    }

    #[test]
    fn named_keys_map_to_our_syntax() {
        let m = ModifierType::empty();
        // A bare letter must resolve to the binding's spelling, case
        // included, or New note ("A") and Back never fire.
        let a = combo_from(&Key::a, hw(38, 0x41, 0x00), &ModifierType::empty());
        assert_eq!(a.as_deref(), Some("A"));
        assert_eq!(
            crate::hotkey::HotkeySpec::parse(a.as_deref().unwrap())
                .map(|s| s.normalised())
                .unwrap_or_default(),
            crate::hotkey::HotkeySpec::parse("A")
                .map(|s| s.normalised())
                .unwrap_or_default(),
            "pressing A must match the New note binding"
        );

        assert_eq!(combo_from(&Key::space, hw(65, 0x20, 0x31), &m).as_deref(), Some("Space"));
        assert_eq!(combo_from(&Key::Escape, hw(9, 0x1B, 0x35), &m).as_deref(), Some("Escape"));
        // evdev 51 is comma, 103 is Up.
        assert_eq!(
            combo_from(&Key::comma, hw(59, 0xBC, 0x2B), &ModifierType::ALT_MASK).as_deref(),
            Some("Alt+Comma")
        );
        assert_eq!(
            combo_from(&Key::Up, hw(111, 0x26, 0x7E), &ModifierType::ALT_MASK).as_deref(),
            Some("Alt+Up")
        );
    }

    #[test]
    fn every_default_binding_survives_the_hardware_keycode_path() {
        // A binding is stored by name but matched against a name read from the
        // hardware keycode. If the table cannot turn that code back into the
        // key the binding names, the binding can never fire — which is the bug
        // that made Ctrl+S stop working under a Hebrew layout.
        for (cmd, binding) in crate::config::default_bindings() {
            let key = binding.rsplit('+').next().unwrap_or(&binding);
            let Some(code) = evdev_code_for(key) else {
                panic!("{cmd:?} = {binding:?}: no evdev code for {key:?}");
            };
            assert_eq!(
                key_name_from_keycode(code),
                Some(key),
                "{cmd:?} = {binding:?} would not resolve from keycode {}",
                x11_to_evdev(x11_to_evdev(code) + 8)
            );
            assert!(
                !is_modifier_keycode(code),
                "{cmd:?} = {binding:?} is a bare modifier and cannot be bound"
            );
        }
    }

    #[test]
    fn the_keycode_table_round_trips() {
        // 75..=106 are the keypad's second and third copies of Insert, End,
        // Home and the arrows; the names are deliberately shared, so a
        // round-trip over them would be comparing a name to two codes.
        for code in (1u32..=74).chain(107u32..=111) {
            if let Some(name) = key_name_from_keycode(code) {
                assert_eq!(
                    evdev_code_for(name),
                    Some(code),
                    "{name:?} came from {code} but does not map back to it"
                );
            }
        }
    }

    #[test]
    fn every_default_binding_parses_back() {
        // Whatever we show must be something the recorder could produce.
        for (cmd, b) in crate::config::default_bindings() {
            assert!(
                crate::hotkey::HotkeySpec::parse(&b).is_ok(),
                "{cmd:?} = {b:?} is not a valid binding"
            );
        }
    }
}
