use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    Ltr,
    Rtl,
}

impl Default for Direction {
    fn default() -> Self {
        Direction::Rtl
    }
}

impl Direction {
    pub fn other(self) -> Direction {
        match self {
            Direction::Ltr => Direction::Rtl,
            Direction::Rtl => Direction::Ltr,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Direction::Ltr => "LTR",
            Direction::Rtl => "RTL",
        }
    }

    /// BCP-47 tag handed to the text layer so Hebrew is shaped and
    /// bidirectional correctly instead of being guessed at from codepoints.
    pub fn lang(self) -> &'static str {
        match self {
            Direction::Ltr => "en",
            Direction::Rtl => "he",
        }
    }
}

/// A note as it exists on disk: one `.txt` file plus one `.dir` sidecar.
///
/// `path` is the identity. It is unique across every folder the library reads,
/// and a rename is then a plain `fs::rename` on one file rather than a change
/// of identity that every other structure has to be told about.
#[derive(Debug, Clone)]
pub struct Note {
    pub path: PathBuf,
    pub direction: Direction,
    pub modified_at: std::time::SystemTime,
    pub size: u64,
}

impl Note {
    pub fn read(&self) -> std::io::Result<String> {
        std::fs::read_to_string(&self.path)
    }

    /// The key this note is stored under everywhere above this layer. Absolute
    /// paths are unambiguous across folders, which file stems are not.
    pub fn id(&self) -> String {
        path_id(&self.path)
    }

    /// The filename without `.txt`: what a person calls this note.
    pub fn name(&self) -> String {
        note_name(&self.path)
    }
}

/// The library-wide key for one file.
pub fn path_id(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// `grocery-list.txt` -> `grocery-list`, including notes made before names
/// were readable (their stems were hex).
pub fn note_name(path: &Path) -> String {
    path.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Which way a note reads, decided by its first strongly-directional character.
///
/// Only used when the `.dir` sidecar is missing — an imported file, or one
/// dropped into the folder by hand. Defaulting those to RTL (which is what
/// `Direction::default` does) laid every English note out right-to-left and
/// made the chooser's Hebrew count a lie.
pub fn infer_direction(content: &str) -> Direction {
    for c in content.chars() {
        match c {
            // Hebrew, Arabic and the rest of their ranges.
            '\u{0590}'..='\u{08ff}' | '\u{fb1d}'..='\u{fdff}' | '\u{fe70}'..='\u{feff}' => {
                return Direction::Rtl
            }
            // Latin, and anything else that reads left to right.
            _ if c.is_alphabetic() => return Direction::Ltr,
            // Punctuation, digits and whitespace say nothing.
            _ => continue,
        }
    }
    Direction::Ltr
}

/// The first non-blank line, used as the human title everywhere in the UI.
pub fn title_of(content: &str) -> String {
    content
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("Untitled note")
        .chars()
        .take(64)
        .collect()
}

/// A name a person typed -> a file stem that is safe on every target
/// filesystem: lowercase, hyphenated, nothing a shell or Windows path would
/// object to.
///
/// `is_alphanumeric` is true for Hebrew letters, so a Hebrew title keeps its
/// letters instead of collapsing into underscores (SRS 5.3).
pub fn slug(text: &str) -> String {
    let mut out = String::new();
    let mut last_dash = true;
    for c in text.to_lowercase().chars() {
        if c.is_alphanumeric() {
            out.push(c);
            last_dash = false;
        } else if c.is_whitespace() || c == '-' || c == '_' {
            if !last_dash {
                out.push('-');
                last_dash = true;
            }
        }
        // Everything else is dropped rather than replaced, so punctuation and
        // Hebrew quote marks do not turn into runs of dashes.
    }
    while out.ends_with('-') {
        out.pop();
    }
    // Truncation is by character, not byte: Hebrew letters are two bytes each
    // and cutting mid-character panics.
    let out: String = out.chars().take(48).collect();
    let out = out.trim_end_matches('-').to_string();
    if out.is_empty() {
        "untitled".to_string()
    } else {
        out
    }
}

/// The file stem a note with this body should get.
pub fn slug_of_content(content: &str) -> String {
    if content.trim().is_empty() {
        // An empty draft is called `untitled`, not `untitled-note`: the second
        // is a sentence, and a file name should not read like one.
        return "untitled".to_string();
    }
    slug(&title_of(content))
}

/// Title -> filename, for the export path.
pub fn filename_of(content: &str) -> String {
    slug_of_content(content)
}

pub fn is_hebrew(s: &str) -> bool {
    s.chars().any(|c| ('\u{0590}'..='\u{05FF}').contains(&c))
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direction_is_read_off_the_first_strong_character() {
        assert_eq!(infer_direction("שלום עולם"), Direction::Rtl);
        assert_eq!(infer_direction("hello world"), Direction::Ltr);
        // Leading punctuation, digits and spaces carry no direction.
        assert_eq!(infer_direction("  \n\t-- 14.3.2026: שלום"), Direction::Rtl);
        assert_eq!(infer_direction("2026: hello"), Direction::Ltr);
        // Nothing directional at all: do not claim it is Hebrew.
        assert_eq!(infer_direction("123 -- ..."), Direction::Ltr);
        assert_eq!(infer_direction(""), Direction::Ltr);
    }

    #[test]
    fn title_is_the_first_line() {
        assert_eq!(title_of("first\nsecond"), "first");
        assert_eq!(title_of("\n\n  spaced  \nrest"), "spaced");
        assert_eq!(title_of(""), "Untitled note");
    }

    #[test]
    fn a_title_becomes_a_readable_name() {
        assert_eq!(slug_of_content("Grocery list for Friday\n\n- bread"), "grocery-list-for-friday");
        // Hebrew keeps its letters, because is_alphanumeric is true for them.
        assert_eq!(slug_of_content("רשימת קניות לשבת"), "רשימת-קניות-לשבת");
        // Punctuation is dropped, not turned into a run of dashes.
        assert_eq!(slug("  Hello, world!!  "), "hello-world");
        assert_eq!(slug("a/b\\c:d*e?f\"g<h>i|j"), "abcdefghij");
        // A body with nothing nameable in it still gets a name.
        assert_eq!(slug_of_content(""), "untitled");
        assert_eq!(slug("---"), "untitled");
    }

    #[test]
    fn a_very_long_name_is_cut_on_a_character_boundary() {
        // 200 Hebrew letters: 400 bytes, so a byte-index truncation would panic.
        let long: String = std::iter::repeat('א').take(200).collect();
        let name = slug(&long);
        assert_eq!(name.chars().count(), 48);
        // Truncation must not leave a trailing dash.
        let dashed = format!("{}-{}", "a".repeat(47), "b".repeat(20));
        assert!(!slug(&dashed).ends_with('-'));
    }

    #[test]
    fn ids_are_paths_so_two_folders_cannot_collide() {
        let a = PathBuf::from("/home/x/notes/groceries.txt");
        let b = PathBuf::from("/home/x/other/groceries.txt");
        assert_ne!(path_id(&a), path_id(&b));
        assert_eq!(note_name(&a), "groceries");
    }
}

