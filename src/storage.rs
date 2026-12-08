//! Note files on disk: listing, naming, ordering and the direction sidecar.
//!
//! A note is one `.txt` file and, next to it, a `.dir` sidecar holding `ltr` or
//! `rtl`. Its identity is its absolute path: unique across every folder the
//! library reads, and a rename is then one `fs::rename` instead of a change of
//! identity that every other structure has to be told about.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::config::{Config, Root};
use crate::model::{self, Direction, Note};

/// One folder's ordering, kept inside that folder so it syncs and backs up
/// together with the notes it orders.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderManifest {
    pub version: u32,
    /// File names without `.txt`. Names rather than paths, so a folder can be
    /// moved or synced to another machine and keep its order.
    pub order: Vec<String>,
}

impl Default for OrderManifest {
    fn default() -> Self {
        OrderManifest { version: 1, order: vec![] }
    }
}

pub struct Storage {
    /// Every configured folder, shown or hidden. Hiding narrows the library;
    /// it never stops a folder being listed here.
    pub roots: Vec<Root>,
    fsync: bool,
}

impl Storage {
    pub fn new(config: &Config) -> Storage {
        Storage { roots: config.roots.clone(), fsync: config.fsync }
    }

    pub fn ensure_dirs(&self) -> Result<()> {
        for r in &self.roots {
            fs::create_dir_all(&r.path)?;
        }
        Ok(())
    }

    /// The folder a new note goes into: the first one the library shows.
    pub fn primary_root(&self) -> Option<&Path> {
        self.roots
            .iter()
            .find(|r| r.shown)
            .or_else(|| self.roots.first())
            .map(|r| r.path.as_path())
    }

    /// The configured folder a file belongs to, if any.
    pub fn root_of(&self, path: &Path) -> Option<&Path> {
        path.parent()
            .and_then(|parent| self.roots.iter().find(|r| r.path == parent))
            .map(|r| r.path.as_path())
    }

    // ---- listing -------------------------------------------------------

    /// Every note in every configured folder, shown or not. Filtering by the
    /// per-folder `shown` flag is the caller's job, because Settings shows
    /// counts for folders the library is currently hiding.
    pub fn list_notes(&self) -> Result<Vec<Note>> {
        self.ensure_dirs()?;
        let mut out = Vec::new();
        for root in &self.roots {
            for entry in fs::read_dir(&root.path)? {
                let entry = entry?;
                let path = entry.path();
                if path.extension().and_then(|s| s.to_str()) != Some("txt") {
                    continue;
                }
                let Ok(meta) = entry.metadata() else { continue };
                if !meta.is_file() {
                    continue;
                }
                let direction = self.read_direction(&path);
                out.push(Note {
                    path,
                    direction,
                    modified_at: meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH),
                    size: meta.len(),
                });
            }
        }
        // Two folders, two files: the merged list must still be deterministic.
        out.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(out)
    }

    /// Merge the folders into one list: each folder in the order it was
    /// configured, and inside a folder the order its own manifest asks for,
    /// with anything unlisted appended by name.
    pub fn ordered(&self, notes: Vec<Note>) -> Result<Vec<Note>> {
        let mut by_root: BTreeMap<PathBuf, BTreeMap<String, Note>> = BTreeMap::new();
        for n in notes {
            let Some(parent) = n.path.parent() else { continue };
            by_root
                .entry(parent.to_path_buf())
                .or_default()
                .insert(n.name(), n);
        }
        let mut out = Vec::new();
        for root in &self.roots {
            let Some(mut left) = by_root.remove(&root.path) else { continue };
            for name in self.load_manifest(&root.path)?.order {
                if let Some(n) = left.remove(&name) {
                    out.push(n);
                }
            }
            out.extend(left.into_values());
        }
        Ok(out)
    }

    // ---- direction sidecar --------------------------------------------

    /// Stored next to the note as `<name>.dir` so the note file itself stays
    /// exactly the bytes the user typed. Deleting the sidecar costs you the
    /// direction, never the text.
    fn sidecar_path(&self, note_path: &Path) -> PathBuf {
        note_path.with_extension("dir")
    }

    fn read_direction(&self, note_path: &Path) -> Direction {
        if let Some(d) = fs::read_to_string(self.sidecar_path(note_path))
            .ok()
            .and_then(|s| match s.trim() {
                "ltr" => Some(Direction::Ltr),
                "rtl" => Some(Direction::Rtl),
                _ => None,
            })
        {
            return d;
        }
        // No sidecar: an import, or a file someone dropped in. Read the text
        // and let it say which direction it runs in.
        fs::read_to_string(note_path)
            .map(|c| crate::model::infer_direction(&c))
            .unwrap_or_default()
    }

    fn write_direction(&self, note_path: &Path, d: Direction) -> Result<()> {
        atomic_write(
            &self.sidecar_path(note_path),
            match d {
                Direction::Ltr => b"ltr",
                Direction::Rtl => b"rtl",
            },
            self.fsync,
        )
    }

    // ---- reading / writing --------------------------------------------

    pub fn read_note(&self, path: &Path) -> Result<String> {
        Ok(fs::read_to_string(path)?)
    }

    /// Write the body of a note that already exists. The file keeps its name:
    /// renaming is a separate, deliberate act (see [`Storage::rename`]).
    pub fn save(&self, path: &Path, content: &str, direction: Direction) -> Result<Note> {
        atomic_write(path, content.as_bytes(), self.fsync)?;
        self.write_direction(path, direction)?;
        note_at(path, direction)
    }

    /// Create a note whose file name comes from `name`, adding `-2`, `-3` when
    /// that name is taken.
    pub fn create(
        &self,
        root: &Path,
        name: &str,
        content: &str,
        direction: Direction,
    ) -> Result<Note> {
        fs::create_dir_all(root)?;
        let path = root.join(format!("{}.txt", self.unique_name(root, name, None)));
        atomic_write(&path, content.as_bytes(), self.fsync)?;
        self.write_direction(&path, direction)?;
        note_at(&path, direction)
    }

    /// Rename a note's file (and its sidecar). A rename to the name it already
    /// has is a no-op rather than an error.
    pub fn rename(&self, note: &Note, name: &str) -> Result<Note> {
        let Some(root) = note.path.parent() else {
            anyhow::bail!("note has no folder: {}", note.path.display());
        };
        let target = root.join(format!("{}.txt", self.unique_name(root, name, Some(&note.path))));
        if target == note.path {
            return Ok(note.clone());
        }
        fs::rename(&note.path, &target).with_context(|| {
            format!("renaming {} to {}", note.path.display(), target.display())
        })?;
        let side = self.sidecar_path(&note.path);
        if side.exists() {
            let _ = fs::rename(side, self.sidecar_path(&target));
        }
        note_at(&target, note.direction)
    }

    pub fn delete(&self, note: &Note) -> Result<()> {
        if note.path.exists() {
            fs::remove_file(&note.path)?;
        }
        let side = self.sidecar_path(&note.path);
        if side.exists() {
            let _ = fs::remove_file(side);
        }
        Ok(())
    }

    /// The first name in `root` that is free, slugged, with `-2`, `-3` …
    /// appended until it is. `except` is the file being renamed, which does not
    /// count as taken when it is the same file.
    pub fn unique_name(&self, root: &Path, name: &str, except: Option<&Path>) -> String {
        let slug = model::slug(name);
        for n in 1u32.. {
            let candidate = if n == 1 { slug.clone() } else { format!("{slug}-{n}") };
            let txt = root.join(format!("{candidate}.txt"));
            if Some(txt.as_path()) == except {
                return candidate;
            }
            if !txt.exists() && !root.join(format!("{candidate}.dir")).exists() {
                return candidate;
            }
        }
        unreachable!("the loop only ends when it finds a free name")
    }

    /// Copy an external `.txt` into the library, naming it after its own title.
    pub fn import_file(&self, src: &Path) -> Result<Note> {
        let content = fs::read_to_string(src).context("reading imported file")?;
        let root = self
            .primary_root()
            .ok_or_else(|| anyhow::anyhow!("no notes folder is configured"))?
            .to_path_buf();
        let name = model::slug_of_content(&content);
        self.create(&root, &name, &content, self.read_direction(src))
    }

    /// Plain-text export target.
    pub fn export_path(&self, content: &str) -> PathBuf {
        dirs::download_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join(format!("{}.txt", model::filename_of(content)))
    }

    // ---- order manifest -------------------------------------------------

    pub fn manifest_path(&self, root: &Path) -> PathBuf {
        root.join(".order.toml")
    }

    pub fn load_manifest(&self, root: &Path) -> Result<OrderManifest> {
        let path = self.manifest_path(root);
        if !path.exists() {
            return Ok(OrderManifest::default());
        }
        match fs::read_to_string(&path) {
            Ok(text) => Ok(toml::from_str::<OrderManifest>(&text)
                .map(|m| OrderManifest {
                    version: m.version,
                    order: m.order.into_iter().map(|e| clean_manifest_entry(&e)).collect(),
                })
                .unwrap_or_default()),
            Err(_) => Ok(OrderManifest::default()),
        }
    }

    pub fn save_manifest(&self, root: &Path, manifest: &OrderManifest) -> Result<()> {
        atomic_write(
            &self.manifest_path(root),
            toml::to_string_pretty(manifest)?.as_bytes(),
            self.fsync,
        )
    }

    /// Persist a display order that spans several folders.
    ///
    /// Each folder keeps its own manifest, so the list is split by folder and
    /// written back per folder. Folders that end up with no notes are written
    /// too, which is what clears the entries of notes that were deleted.
    pub fn write_order(&self, ids: &[String]) -> Result<()> {
        let mut per_root: BTreeMap<PathBuf, Vec<String>> = BTreeMap::new();
        for id in ids {
            let path = PathBuf::from(id);
            let Some(parent) = path.parent() else { continue };
            per_root
                .entry(parent.to_path_buf())
                .or_default()
                .push(model::note_name(&path));
        }
        for root in &self.roots {
            let order = per_root.remove(&root.path).unwrap_or_default();
            if order.is_empty() && !self.manifest_path(&root.path).exists() {
                continue;
            }
            self.save_manifest(&root.path, &OrderManifest { version: 1, order })?;
        }
        Ok(())
    }
}

/// Manifests were once a list of hex ids rather than names, and briefly of
/// file names with the extension. Accept all three.
fn clean_manifest_entry(entry: &str) -> String {
    entry.strip_suffix(".txt").unwrap_or(entry).to_string()
}

fn note_at(path: &Path, direction: Direction) -> Result<Note> {
    let meta = fs::metadata(path)?;
    Ok(Note {
        path: path.to_path_buf(),
        direction,
        modified_at: meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH),
        size: meta.len(),
    })
}

/// Write to a sibling temp file, fsync it, then rename over the target.
/// Rename within a directory is atomic, so a reader either sees the whole old
/// file or the whole new one.
pub fn atomic_write(path: &Path, bytes: &[u8], fsync: bool) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let stem = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "out".into());
    let tmp = path.with_file_name(format!(".{stem}.tmp"));
    {
        let mut f = File::create(&tmp)?;
        f.write_all(bytes)?;
        f.flush()?;
        if fsync {
            // Without this the rename can be durable while the contents are
            // not, which is exactly the "no data loss on crash" requirement.
            f.sync_all()?;
        }
    }
    fs::rename(&tmp, path)?;
    if let Some(parent) = path.parent() {
        if fsync {
            if let Ok(d) = File::open(parent) {
                let _ = d.sync_all();
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn storage(dir: &Path) -> Storage {
        let mut cfg = Config::default();
        cfg.roots = vec![Root { path: dir.join("notes"), shown: true }];
        let s = Storage::new(&cfg);
        s.ensure_dirs().unwrap();
        s
    }

    fn root(s: &Storage) -> PathBuf {
        s.roots[0].path.clone()
    }

    #[test]
    fn create_names_the_file_after_the_title() {
        let d = tempfile::tempdir().unwrap();
        let s = storage(d.path());
        let n = s.create(&root(&s), "Grocery list for Friday", "Grocery list for Friday\n- bread", Direction::Ltr).unwrap();
        assert_eq!(n.path.file_name().unwrap(), "grocery-list-for-friday.txt");
        assert_eq!(n.id(), model::path_id(&n.path));
        assert_eq!(n.name(), "grocery-list-for-friday");
    }

    #[test]
    fn a_taken_name_gets_a_number() {
        let d = tempfile::tempdir().unwrap();
        let s = storage(d.path());
        let a = s.create(&root(&s), "shopping", "one", Direction::Ltr).unwrap();
        let b = s.create(&root(&s), "shopping", "two", Direction::Ltr).unwrap();
        let c = s.create(&root(&s), "shopping", "three", Direction::Ltr).unwrap();
        assert_eq!(a.name(), "shopping");
        assert_eq!(b.name(), "shopping-2");
        assert_eq!(c.name(), "shopping-3");
        assert_eq!(s.read_note(&b.path).unwrap(), "two");
    }

    #[test]
    fn rename_moves_the_body_and_the_sidecar() {
        let d = tempfile::tempdir().unwrap();
        let s = storage(d.path());
        let n = s.create(&root(&s), "draft", "שלום", Direction::Rtl).unwrap();
        let r = s.rename(&n, "final name").unwrap();
        assert_eq!(r.name(), "final-name");
        assert!(!n.path.exists(), "the old file is gone, not copied");
        assert_eq!(s.read_note(&r.path).unwrap(), "שלום");
        // The direction travels with the file.
        assert_eq!(
            fs::read_to_string(r.path.with_extension("dir")).unwrap().trim(),
            "rtl"
        );
        assert_eq!(s.list_notes().unwrap()[0].direction, Direction::Rtl);
    }

    #[test]
    fn renaming_to_the_same_name_is_not_an_error() {
        let d = tempfile::tempdir().unwrap();
        let s = storage(d.path());
        let n = s.create(&root(&s), "same", "x", Direction::Ltr).unwrap();
        let again = s.rename(&n, "same").unwrap();
        assert_eq!(again.path, n.path);
        assert_eq!(s.list_notes().unwrap().len(), 1);
    }

    #[test]
    fn sidecar_is_written_but_is_not_listed_as_a_note() {
        let d = tempfile::tempdir().unwrap();
        let s = storage(d.path());
        s.create(&root(&s), "a", "x", Direction::Ltr).unwrap();
        let files: Vec<_> = fs::read_dir(&root(&s))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(files.iter().any(|f| f == "a.txt"));
        assert!(files.iter().any(|f| f == "a.dir"), "the sidecar exists on disk");
        assert_eq!(s.list_notes().unwrap().len(), 1);
    }

    #[test]
    fn manifest_order_wins_and_unlisted_notes_are_appended() {
        let d = tempfile::tempdir().unwrap();
        let s = storage(d.path());
        s.create(&root(&s), "one", "a", Direction::Ltr).unwrap();
        s.create(&root(&s), "two", "b", Direction::Ltr).unwrap();
        s.save_manifest(&root(&s), &OrderManifest { version: 1, order: vec!["two".into()] }).unwrap();
        let ordered = s.ordered(s.list_notes().unwrap()).unwrap();
        assert_eq!(ordered[0].name(), "two");
        assert_eq!(ordered[1].name(), "one");
        assert_eq!(ordered.len(), 2);
    }

    #[test]
    fn two_folders_merge_into_one_list_in_the_configured_order() {
        let d = tempfile::tempdir().unwrap();
        let mut cfg = Config::default();
        cfg.roots = vec![
            Root { path: d.path().join("work"), shown: true },
            Root { path: d.path().join("home"), shown: true },
        ];
        let s = Storage::new(&cfg);
        s.ensure_dirs().unwrap();
        let work = d.path().join("work");
        let home = d.path().join("home");
        s.create(&home, "home note", "h", Direction::Ltr).unwrap();
        s.create(&work, "work note", "w", Direction::Ltr).unwrap();
        let ordered = s.ordered(s.list_notes().unwrap()).unwrap();
        assert_eq!(ordered[0].name(), "work-note", "the first configured folder comes first");
        assert_eq!(ordered[1].name(), "home-note");
    }

    #[test]
    fn the_order_is_written_per_folder() {
        let d = tempfile::tempdir().unwrap();
        let mut cfg = Config::default();
        cfg.roots = vec![
            Root { path: d.path().join("work"), shown: true },
            Root { path: d.path().join("home"), shown: true },
        ];
        let s = Storage::new(&cfg);
        s.ensure_dirs().unwrap();
        let work = d.path().join("work");
        let home = d.path().join("home");
        let a = s.create(&work, "a", "a", Direction::Ltr).unwrap();
        let b = s.create(&home, "b", "b", Direction::Ltr).unwrap();
        s.write_order(&[b.id(), a.id()]).unwrap();
        let wm = s.load_manifest(&work).unwrap();
        let hm = s.load_manifest(&home).unwrap();
        assert_eq!(wm.order, vec!["a".to_string()], "the work folder only lists its own note");
        assert_eq!(hm.order, vec!["b".to_string()]);
    }

    #[test]
    fn delete_removes_both_files() {
        let d = tempfile::tempdir().unwrap();
        let s = storage(d.path());
        let n = s.create(&root(&s), "gone", "x", Direction::Ltr).unwrap();
        s.delete(&n).unwrap();
        assert!(!n.path.exists());
        assert!(!n.path.with_extension("dir").exists());
    }

    #[test]
    fn atomic_write_leaves_no_temp_behind() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("x.txt");
        atomic_write(&p, b"hello", true).unwrap();
        let strays: Vec<_> = fs::read_dir(d.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains("tmp"))
            .collect();
        assert!(strays.is_empty(), "left temp files: {strays:?}");
    }

    #[test]
    fn a_note_without_a_sidecar_keeps_its_direction_by_inference() {
        let d = tempfile::tempdir().unwrap();
        let s = storage(d.path());
        fs::write(root(&s).join("imported.txt"), "שלום עולם").unwrap();
        assert_eq!(s.list_notes().unwrap()[0].direction, Direction::Rtl);
    }
}
