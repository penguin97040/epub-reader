//! Local persistence: recent books and reading positions.
//! Plain JSON in the platform config directory. No cloud, no analytics.

use serde::{Deserialize, Deserializer, Serialize};
use std::collections::HashMap;
use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};

/// Folder to use for `state.json` instead of the platform config directory.
const CONFIG_DIR_VAR: &str = "EPUB_READER_CONFIG_DIR";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Recent {
    pub path: String,
    pub title: String,
    /// Monotonic open counter, newest first when sorted descending.
    pub opened: u64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default)]
pub struct Position {
    pub chapter: usize,
    /// Vertical scroll fraction within the chapter, 0.0 to 1.0.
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
    #[serde(default)]
    pub recents: Vec<Recent>,
    #[serde(default)]
    pub positions: HashMap<String, Position>,
    #[serde(default = "default_font_size")]
    pub font_size: f32,
    #[serde(default = "default_line_height")]
    pub line_height: f32,
    #[serde(default = "default_ui_scale")]
    pub ui_scale: f32,
    #[serde(default = "default_column_width")]
    pub column_width: f32,
    #[serde(default, deserialize_with = "lenient_typeface")]
    pub typeface: Typeface,
    #[serde(default)]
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

/// An unknown value means the default, rather than an error that would discard
/// the whole file.
fn lenient_typeface<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Typeface, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).unwrap_or_default())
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
        self.next_seq += 1;
        let seq = self.next_seq;
        self.recents.retain(|r| r.path != path);
        self.recents.push(Recent {
            path: path.to_owned(),
            title: title.to_owned(),
            opened: seq,
        });
        self.recents.sort_by_key(|r| std::cmp::Reverse(r.opened));
        self.recents.truncate(10);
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
}
