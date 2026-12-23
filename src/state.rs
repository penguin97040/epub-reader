//! Local persistence: recent books and reading positions.
//! Plain JSON in the platform config directory. No cloud, no analytics.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::HashMap;
use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};

/// Folder to use for `state.json` instead of the platform config directory.
const CONFIG_DIR_VAR: &str = "EPUB_READER_CONFIG_DIR";
/// Most books in the recent list.
const MAX_RECENTS: usize = 10;
/// Most books whose reading position is remembered.
const MAX_POSITIONS: usize = 1000;
/// Longest title kept in the recent list, in characters.
const MAX_TITLE: usize = 300;
/// Longest path kept in the recent list, in characters.
const MAX_PATH: usize = 4096;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Recent {
    #[serde(default, deserialize_with = "lenient")]
    pub path: String,
    #[serde(default, deserialize_with = "lenient")]
    pub title: String,
    /// Monotonic open counter, newest first when sorted descending.
    #[serde(default, deserialize_with = "lenient")]
    pub opened: u64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default)]
pub struct Position {
    #[serde(default, deserialize_with = "lenient")]
    pub chapter: usize,
    /// Place in the chapter, 0.0 to 1.0: how many of its blocks are above the
    /// top of the view, over how many there are. Up to version 0.1.1 it was the
    /// share of the chapter's height, which is near enough to read as this.
    #[serde(
        default,
        deserialize_with = "read_fraction",
        serialize_with = "write_fraction"
    )]
    pub fraction: f32,
}

/// Typeface for book text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Typeface {
    #[default]
    Sans,
    Serif,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct State {
    #[serde(default, deserialize_with = "lenient_recents")]
    pub recents: Vec<Recent>,
    #[serde(default, deserialize_with = "lenient_positions")]
    pub positions: HashMap<String, Position>,
    #[serde(default = "default_font_size", deserialize_with = "lenient")]
    pub font_size: f32,
    #[serde(default = "default_line_height", deserialize_with = "lenient")]
    pub line_height: f32,
    #[serde(default = "default_ui_scale", deserialize_with = "lenient")]
    pub ui_scale: f32,
    #[serde(default = "default_column_width", deserialize_with = "lenient")]
    pub column_width: f32,
    #[serde(default, deserialize_with = "lenient")]
    pub typeface: Typeface,
    #[serde(default, deserialize_with = "lenient")]
    next_seq: u64,
    /// File to save to instead of the usual one, set by `load_from_folder`.
    #[serde(skip)]
    file: Option<PathBuf>,
}

fn default_font_size() -> f32 {
    crate::theme::BODY_SIZE
}

fn default_line_height() -> f32 {
    1.6
}

fn default_ui_scale() -> f32 {
    1.0
}

fn default_column_width() -> f32 {
    crate::theme::CONTENT_MAX_WIDTH
}

/// A value of the wrong type means the type's default, rather than an error
/// that would discard the whole file. For the sizes that is zero, which
/// `load_from` then replaces because it is out of range.
fn lenient<'de, D: Deserializer<'de>, T: DeserializeOwned + Default>(
    deserializer: D,
) -> Result<T, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).unwrap_or_default())
}

/// Entries that are not recent books at all are skipped.
fn lenient_recents<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<Recent>, D::Error> {
    let entries: Vec<serde_json::Value> = lenient(deserializer)?;
    Ok(entries
        .into_iter()
        .filter_map(|entry| serde_json::from_value(entry).ok())
        .collect())
}

/// Entries that are not positions at all are skipped.
fn lenient_positions<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<HashMap<String, Position>, D::Error> {
    let entries: HashMap<String, serde_json::Value> = lenient(deserializer)?;
    Ok(entries
        .into_iter()
        .filter_map(|(path, entry)| Some((path, serde_json::from_value(entry).ok()?)))
        .collect())
}

/// JSON has no way to write NaN or infinity: they become `null`.
fn safe_fraction(fraction: f32) -> f32 {
    if fraction.is_finite() {
        fraction.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn read_fraction<'de, D: Deserializer<'de>>(deserializer: D) -> Result<f32, D::Error> {
    lenient(deserializer).map(safe_fraction)
}

fn write_fraction<S: Serializer>(fraction: &f32, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_f32(safe_fraction(*fraction))
}

fn usable_path(path: &str) -> bool {
    !path.is_empty() && path.chars().nth(MAX_PATH).is_none()
}

/// Cut a title to `MAX_TITLE` characters.
fn cut_title(title: &mut String) {
    if let Some((end, _)) = title.char_indices().nth(MAX_TITLE) {
        title.truncate(end);
    }
}

impl Default for State {
    fn default() -> Self {
        Self {
            recents: Vec::new(),
            positions: HashMap::new(),
            font_size: default_font_size(),
            line_height: default_line_height(),
            ui_scale: default_ui_scale(),
            column_width: default_column_width(),
            typeface: Typeface::default(),
            next_seq: 0,
            file: None,
        }
    }
}

impl State {
    fn path() -> Option<PathBuf> {
        Self::path_with_override(std::env::var_os(CONFIG_DIR_VAR))
    }

    fn path_with_override(config_dir: Option<OsString>) -> Option<PathBuf> {
        match config_dir.filter(|dir| !dir.is_empty()) {
            Some(dir) => Some(PathBuf::from(dir)),
            None => directories::ProjectDirs::from("", "", "epub-reader")
                .map(|dirs| dirs.config_dir().to_path_buf()),
        }
        .map(|dir| dir.join("state.json"))
    }

    pub fn load() -> State {
        Self::path()
            .map(|path| Self::load_from(&path))
            .unwrap_or_default()
    }

    /// Load the state kept in `dir`, and save it back there, whatever the
    /// environment says. For tests, which must not touch real settings.
    #[doc(hidden)]
    pub fn load_from_folder(dir: &Path) -> State {
        let path = dir.join("state.json");
        let mut state = Self::load_from(&path);
        state.file = Some(path);
        state
    }

    fn load_from(path: &Path) -> State {
        let mut state = match std::fs::read(path) {
            Ok(raw) => serde_json::from_slice::<State>(&raw).unwrap_or_else(|_| {
                // The next save replaces the file, so keep the original.
                let _ = std::fs::copy(path, path.with_extension("json.bad"));
                State::default()
            }),
            Err(_) => State::default(),
        };
        if !(12.0..=40.0).contains(&state.font_size) {
            state.font_size = default_font_size();
        }
        if !(1.2..=2.2).contains(&state.line_height) {
            state.line_height = default_line_height();
        }
        if !(0.8..=2.0).contains(&state.ui_scale) {
            state.ui_scale = default_ui_scale();
        }
        if !(480.0..=900.0).contains(&state.column_width) {
            state.column_width = default_column_width();
        }
        for recent in &mut state.recents {
            cut_title(&mut recent.title);
        }
        state.tidy_recents();
        state.trim_positions(MAX_POSITIONS);
        let newest = state.recents.first().map_or(0, |r| r.opened);
        state.next_seq = state.next_seq.max(newest);
        state
    }

    pub fn reset_reading(&mut self) {
        self.font_size = default_font_size();
        self.line_height = default_line_height();
        self.ui_scale = default_ui_scale();
        self.column_width = default_column_width();
        self.typeface = Typeface::default();
    }

    pub fn save(&self) {
        let Some(path) = self.file.clone().or_else(Self::path) else {
            return;
        };
        let _ = self.save_to(&path);
    }

    /// Writes to a temporary file and renames it into place, so an
    /// interrupted save cannot damage the existing file.
    fn save_to(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let raw = serde_json::to_string_pretty(self)?;
        // The process id keeps two open windows from sharing a temporary file.
        let temp = path.with_extension(format!("json.{}.tmp", std::process::id()));
        let result = std::fs::File::create(&temp)
            .and_then(|mut file| {
                file.write_all(raw.as_bytes())?;
                file.sync_all()
            })
            .and_then(|()| std::fs::rename(&temp, path));
        if result.is_err() {
            let _ = std::fs::remove_file(&temp);
        }
        result
    }

    pub fn note_recent(&mut self, path: &str, title: &str) {
        self.recents.retain(|r| r.path != path);
        if self.next_seq == u64::MAX {
            self.renumber_recents();
        }
        self.next_seq = self.next_seq.saturating_add(1);
        let mut title = title.to_owned();
        cut_title(&mut title);
        self.recents.push(Recent {
            path: path.to_owned(),
            title,
            opened: self.next_seq,
        });
        self.tidy_recents();
        // Leave room for the position of the book being opened.
        let room = usize::from(!self.positions.contains_key(path));
        self.trim_positions(MAX_POSITIONS - room);
    }

    /// Drop unusable entries, put the newest first and limit the length.
    fn tidy_recents(&mut self) {
        self.recents.retain(|r| usable_path(&r.path));
        self.recents.sort_by_key(|r| std::cmp::Reverse(r.opened));
        self.recents.truncate(MAX_RECENTS);
    }

    /// Start the open counter again, keeping the order of the list.
    fn renumber_recents(&mut self) {
        self.tidy_recents();
        for (recent, opened) in self.recents.iter_mut().rev().zip(1..) {
            recent.opened = opened;
        }
        self.next_seq = self.recents.len() as u64;
    }

    /// Forget positions beyond `max`. Books in the recent list are kept, and
    /// books still at their first page go first. No other order is recorded.
    fn trim_positions(&mut self, max: usize) {
        let excess = self.positions.len().saturating_sub(max);
        if excess == 0 {
            return;
        }
        let mut others: Vec<(bool, String)> = self
            .positions
            .iter()
            .filter(|(path, _)| !self.recents.iter().any(|r| r.path == **path))
            .map(|(path, position)| {
                let started = position.chapter > 0 || position.fraction > 0.0;
                (started, path.clone())
            })
            .collect();
        others.sort_unstable();
        for (_, path) in others.into_iter().take(excess) {
            self.positions.remove(&path);
        }
    }

    pub fn forget(&mut self, path: &str) {
        self.recents.retain(|r| r.path != path);
        self.positions.remove(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reading_preferences_have_usable_defaults() {
        let state: State = serde_json::from_str("{}").unwrap();
        assert_eq!(state.font_size, crate::theme::BODY_SIZE);
        assert_eq!(state.line_height, 1.6);
        assert_eq!(state.ui_scale, 1.0);
        assert_eq!(state.column_width, crate::theme::CONTENT_MAX_WIDTH);
        assert_eq!(state.typeface, Typeface::Sans);
    }

    #[test]
    fn reset_restores_the_reading_defaults() {
        let mut state = State {
            font_size: 30.0,
            line_height: 2.0,
            ui_scale: 1.8,
            column_width: 900.0,
            typeface: Typeface::Serif,
            ..State::default()
        };
        state.reset_reading();
        assert_eq!(state.font_size, crate::theme::BODY_SIZE);
        assert_eq!(state.line_height, 1.6);
        assert_eq!(state.ui_scale, 1.0);
        assert_eq!(state.column_width, crate::theme::CONTENT_MAX_WIDTH);
        assert_eq!(state.typeface, Typeface::Sans);
    }

    fn file_names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn typeface_round_trips() {
        for (typeface, name) in [(Typeface::Sans, "sans"), (Typeface::Serif, "serif")] {
            let state = State {
                typeface,
                ..State::default()
            };
            let value = serde_json::to_value(&state).unwrap();
            assert_eq!(value["typeface"], name);
            let back: State = serde_json::from_value(value).unwrap();
            assert_eq!(back.typeface, typeface);
        }
    }

    #[test]
    fn unknown_typeface_keeps_the_other_settings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        for bad in ["\"comic\"", "7", "null", "{\"a\": [1]}"] {
            let raw = format!(
                r#"{{"recents": [{{"path": "/a.epub", "title": "A", "opened": 3}}],
                "positions": {{"/a.epub": {{"chapter": 2, "fraction": 0.5}}}},
                "typeface": {bad}, "font_size": 22.0, "column_width": 700.0}}"#
            );
            std::fs::write(&path, raw).unwrap();
            let state = State::load_from(&path);
            assert_eq!(state.typeface, Typeface::Sans);
            assert_eq!(state.recents[0].path, "/a.epub");
            assert_eq!(state.positions["/a.epub"].chapter, 2);
            assert_eq!(state.font_size, 22.0);
            assert_eq!(state.column_width, 700.0);
        }
        assert_eq!(file_names(dir.path()), ["state.json"]);
    }

    #[test]
    fn save_replaces_the_file_and_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("new folder");
        let path = config.join("state.json");
        let mut state = State::default();
        state.save_to(&path).unwrap();
        state.note_recent("/a.epub", "A");
        state.typeface = Typeface::Serif;
        state.save_to(&path).unwrap();
        assert_eq!(file_names(&config), ["state.json"]);
        let loaded = State::load_from(&path);
        assert_eq!(loaded.recents[0].path, "/a.epub");
        assert_eq!(loaded.typeface, Typeface::Serif);
    }

    #[test]
    fn failed_save_leaves_no_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        // A folder in the way makes the rename fail on every platform.
        let path = dir.path().join("state.json");
        std::fs::create_dir_all(path.join("inside")).unwrap();
        assert!(State::default().save_to(&path).is_err());
        assert_eq!(file_names(dir.path()), ["state.json"]);
    }

    #[test]
    fn unparseable_file_is_kept_beside_the_new_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        for broken in [&b"{\"recents\": ["[..], &b"\xff\xfe"[..]] {
            std::fs::write(&path, broken).unwrap();
            assert!(State::load_from(&path).recents.is_empty());
            let kept = std::fs::read(dir.path().join("state.json.bad")).unwrap();
            assert_eq!(kept, broken);
        }
    }

    #[test]
    fn missing_file_loads_defaults_and_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let state = State::load_from(&dir.path().join("state.json"));
        assert!(state.recents.is_empty());
        assert!(file_names(dir.path()).is_empty());
    }

    #[test]
    fn config_folder_can_be_overridden() {
        let default = State::path_with_override(None);
        let overridden = State::path_with_override(Some("elsewhere".into()));
        assert_eq!(overridden, Some(Path::new("elsewhere").join("state.json")));
        assert_ne!(overridden, default);
        assert_eq!(State::path_with_override(Some("".into())), default);
    }

    #[test]
    fn recent_list_stays_ordered_and_bounded() {
        let mut state = State::default();
        for i in 0..15 {
            state.note_recent(&format!("/books/{i}.epub"), &format!("Book {i}"));
        }
        assert_eq!(state.recents.len(), 10);
        assert_eq!(state.recents[0].path, "/books/14.epub");
        state.note_recent("/books/5.epub", "Book 5");
        assert_eq!(state.recents[0].path, "/books/5.epub");
        assert_eq!(state.recents.len(), 10);
    }

    #[test]
    fn forget_removes_position_too() {
        let mut state = State::default();
        state.note_recent("/a.epub", "A");
        state.positions.insert(
            "/a.epub".to_owned(),
            Position {
                chapter: 2,
                fraction: 0.5,
            },
        );
        state.forget("/a.epub");
        assert!(state.recents.is_empty());
        assert!(!state.positions.contains_key("/a.epub"));
    }

    /// Load a settings file with this text, checking that it was not set aside
    /// as unreadable.
    fn load_text(raw: &str) -> State {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        std::fs::write(&path, raw).unwrap();
        let state = State::load_from(&path);
        assert_eq!(file_names(dir.path()), ["state.json"]);
        state
    }

    #[test]
    fn unsafe_fractions_are_never_written() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        for (fraction, expected) in [
            (f32::NAN, 0.0),
            (f32::INFINITY, 0.0),
            (f32::NEG_INFINITY, 0.0),
            (-2.0, 0.0),
            (3.0, 1.0),
            (0.25, 0.25),
        ] {
            let mut state = State::default();
            let position = Position {
                chapter: 4,
                fraction,
            };
            state.positions.insert("/a.epub".to_owned(), position);
            state.save_to(&path).unwrap();
            assert!(!std::fs::read_to_string(&path).unwrap().contains("null"));
            let loaded = State::load_from(&path).positions["/a.epub"];
            assert_eq!((loaded.chapter, loaded.fraction), (4, expected));
        }
    }

    #[test]
    fn bad_fractions_are_read_as_the_top() {
        for bad in ["null", "\"x\"", "[]", "1e300", "-4"] {
            let state = load_text(&format!(
                r#"{{"positions": {{"/a.epub": {{"chapter": 2, "fraction": {bad}}}}},
                "font_size": 22.0}}"#
            ));
            assert_eq!(state.positions["/a.epub"].chapter, 2);
            assert_eq!(state.positions["/a.epub"].fraction, 0.0, "{bad}");
            assert_eq!(state.font_size, 22.0);
        }
    }

    #[test]
    fn a_bad_value_spoils_only_itself() {
        let state = load_text(
            r#"{"recents": [7, {"path": "/a.epub", "title": 5, "opened": -1},
                {"title": "no path"}, {"path": "/b.epub", "title": "B", "opened": 2}],
            "positions": {"/a.epub": "x", "/b.epub": {"chapter": -3, "fraction": 0.5}},
            "font_size": "big", "line_height": null, "ui_scale": [], "column_width": 1e99,
            "typeface": "serif", "next_seq": 1.5}"#,
        );
        let paths: Vec<&str> = state.recents.iter().map(|r| r.path.as_str()).collect();
        assert_eq!(paths, ["/b.epub", "/a.epub"]);
        assert_eq!(state.recents[1].title, "");
        assert_eq!(state.positions.len(), 1);
        assert_eq!(state.positions["/b.epub"].chapter, 0);
        assert_eq!(state.positions["/b.epub"].fraction, 0.5);
        assert_eq!(state.font_size, default_font_size());
        assert_eq!(state.line_height, default_line_height());
        assert_eq!(state.ui_scale, default_ui_scale());
        assert_eq!(state.column_width, default_column_width());
        assert_eq!(state.typeface, Typeface::Serif);
        assert_eq!(state.next_seq, 2);

        let state = load_text(r#"{"recents": 1, "positions": [2], "font_size": 22.0}"#);
        assert!(state.recents.is_empty() && state.positions.is_empty());
        assert_eq!(state.font_size, 22.0);
    }

    #[test]
    fn positions_are_capped_and_recent_books_are_kept() {
        let mut state = State::default();
        for i in 0..MAX_POSITIONS + 50 {
            let position = Position {
                chapter: usize::from(i >= 100),
                fraction: 0.0,
            };
            state.positions.insert(format!("/{i}.epub"), position);
        }
        state.note_recent("/3.epub", "Kept");
        assert_eq!(state.positions.len(), MAX_POSITIONS);
        assert!(state.positions.contains_key("/3.epub"));
        // Only books still at the start were dropped.
        assert!((100..MAX_POSITIONS + 50).all(|i| {
            let path = format!("/{i}.epub");
            state.positions.contains_key(&path)
        }));

        // A book without a position yet gets room for one.
        state.note_recent("/new.epub", "New");
        assert_eq!(state.positions.len(), MAX_POSITIONS - 1);

        state.positions.extend((0..200).map(|i| {
            let path = format!("/more/{i}.epub");
            (path, Position::default())
        }));
        let loaded = load_text(&serde_json::to_string(&state).unwrap());
        assert_eq!(loaded.positions.len(), MAX_POSITIONS);
        assert!(loaded.positions.contains_key("/3.epub"));
    }

    #[test]
    fn a_huge_open_counter_is_renumbered() {
        let mut state = load_text(&format!(
            r#"{{"recents": [{{"path": "/old", "title": "", "opened": 1}},
            {{"path": "/new", "title": "", "opened": {max}}}], "next_seq": 5}}"#,
            max = u64::MAX
        ));
        for path in ["/x", "/y"] {
            state.note_recent(path, "");
        }
        let order: Vec<(&str, u64)> = state
            .recents
            .iter()
            .map(|r| (r.path.as_str(), r.opened))
            .collect();
        assert_eq!(order, [("/y", 4), ("/x", 3), ("/new", 2), ("/old", 1)]);
    }

    #[test]
    fn recent_titles_and_paths_are_limited() {
        let title = "é".repeat(MAX_TITLE + 5);
        let longest = "é".repeat(MAX_PATH);
        let too_long = "p".repeat(MAX_PATH + 1);
        let mut state = State::default();
        state.note_recent("", "no path");
        state.note_recent(&too_long, "long path");
        state.note_recent(&longest, &title);
        assert_eq!(state.recents.len(), 1);
        assert_eq!(state.recents[0].title, "é".repeat(MAX_TITLE));

        let entry = |path: &str, opened: usize| serde_json::json!({"path": path, "title": title, "opened": opened});
        let mut recents: Vec<_> = (1..=30).map(|i| entry(&format!("/{i}"), i)).collect();
        recents.push(entry("", 40));
        recents.push(entry(&too_long, 41));
        let state = load_text(&serde_json::json!({ "recents": recents }).to_string());
        assert_eq!(state.recents.len(), MAX_RECENTS);
        assert_eq!(state.recents[0].path, "/30");
        assert!(
            state
                .recents
                .iter()
                .all(|r| r.title.chars().count() == MAX_TITLE)
        );
    }
}
