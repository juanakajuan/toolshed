//! Everything Toolshed remembers between runs: favorites, recents, savings and settings.

use std::collections::BTreeMap;
use std::path::PathBuf;

use chrono::{Days, Local, NaiveDate};
use gpui::{App, Global};
use serde::{Deserialize, Serialize};

const MAX_RECENT: usize = 4;

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Appearance {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Clone, Copy, Default, Serialize, Deserialize)]
pub struct Saved {
    pub bytes: u64,
    pub files: u64,
}

/// The kind of file a result is, which decides its folder when folders by kind are set.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum OutputKind {
    Video,
    Audio,
    Images,
    Documents,
    #[default]
    Other,
}

impl OutputKind {
    pub const ALL: [Self; 5] = [Self::Video, Self::Audio, Self::Images, Self::Documents, Self::Other];

    pub fn label(self) -> &'static str {
        match self {
            Self::Video => "Videos",
            Self::Audio => "Audio",
            Self::Images => "Images",
            Self::Documents => "Documents",
            Self::Other => "Other files",
        }
    }

    pub fn of(path: &std::path::Path) -> Self {
        match crate::format::extension(path).as_str() {
            "mp4" | "mov" | "m4v" | "mkv" | "webm" | "avi" | "wmv" | "flv" | "mpg" | "mpeg" | "ts" | "m2ts" | "3gp" | "ogv" => Self::Video,
            "mp3" | "wav" | "flac" | "m4a" | "aac" | "ogg" | "oga" | "opus" | "aiff" | "aif" | "wma" => Self::Audio,
            "jpg" | "jpeg" | "png" | "webp" | "avif" | "heic" | "heif" | "tif" | "tiff" | "bmp" | "gif" | "svg" | "jxl" | "ico" => Self::Images,
            "pdf" | "doc" | "docx" | "odt" | "rtf" | "txt" | "md" | "xls" | "xlsx" | "ods" | "csv" | "ppt" | "pptx" | "odp" | "epub" | "srt" | "vtt" => Self::Documents,
            _ => Self::Other,
        }
    }

    /// The folder this desktop uses for the kind, if it has one.
    pub fn system_dir(self) -> Option<PathBuf> {
        let home = dirs::home_dir();
        match self {
            Self::Video => dirs::video_dir().or_else(|| home.map(|home| home.join("Videos"))),
            Self::Audio => dirs::audio_dir().or_else(|| home.map(|home| home.join("Music"))),
            Self::Images => dirs::picture_dir().or_else(|| home.map(|home| home.join("Pictures"))),
            Self::Documents => dirs::document_dir().or_else(|| home.map(|home| home.join("Documents"))),
            Self::Other => None,
        }
    }
}

/// Where results go and how they are grouped, taken from the settings when a run starts.
#[derive(Clone, Debug, Default)]
pub struct Destinations {
    pub base: PathBuf,
    pub nested: bool,
    pub kinds: BTreeMap<OutputKind, PathBuf>,
}

impl Destinations {
    pub fn flat(base: PathBuf) -> Self {
        Self { base, ..Self::default() }
    }

    pub fn folder_for(&self, kind: OutputKind) -> PathBuf {
        self.kinds.get(&kind).cloned().unwrap_or_else(|| self.base.clone())
    }

    /// Every folder a result can go to, without repeats.
    pub fn folders(&self) -> Vec<PathBuf> {
        let mut folders = vec![self.base.clone()];
        for folder in self.kinds.values() {
            if !folders.contains(folder) {
                folders.push(folder.clone());
            }
        }
        folders
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Store {
    pub appearance: Appearance,
    pub output_dir: Option<PathBuf>,
    /// Whether each run gets its own dated folder inside its destination.
    pub nested_results: bool,
    /// Folders for kinds of results. Unset kinds go to the results folder.
    pub kind_dirs: BTreeMap<OutputKind, PathBuf>,
    pub favorites: Vec<String>,
    pub recent: Vec<String>,
    pub saved: BTreeMap<NaiveDate, Saved>,
    /// Turned off by the user: typed text is not kept between runs.
    pub forget_text: bool,
    /// Keeps running with a tray icon after the window closes.
    pub background: bool,
    /// Asks the desktop for a global shortcut for the quick launcher.
    pub shortcut: bool,
    pub language: Language,
    /// The language model picked last.
    pub model: String,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Language {
    #[default]
    System,
    English,
    Spanish,
}

impl Global for Store {}

fn state_file() -> Option<PathBuf> {
    Some(dirs::config_dir()?.join("toolshed/state.json"))
}

impl Store {
    pub fn load() -> Self {
        let Some(path) = state_file() else {
            return Self::default();
        };
        let Ok(bytes) = std::fs::read(&path) else {
            return Self::default();
        };
        serde_json::from_slice(&bytes).unwrap_or_else(|err| {
            // Keep the unreadable file so the next save does not destroy it.
            let backup = path.with_extension("json.bad");
            eprintln!("toolshed: {} is unreadable ({err}), moved to {}", path.display(), backup.display());
            let _ = std::fs::rename(&path, backup);
            Self::default()
        })
    }

    pub fn get(cx: &App) -> &Self {
        cx.global::<Self>()
    }

    pub fn update(cx: &mut App, change: impl FnOnce(&mut Self)) {
        let store = cx.global_mut::<Self>();
        change(store);
        if let Err(err) = store.save() {
            eprintln!("toolshed: could not save settings: {err:#}");
        }
        cx.refresh_windows();
    }

    fn save(&self) -> anyhow::Result<()> {
        let Some(path) = state_file() else {
            return Ok(());
        };
        std::fs::create_dir_all(path.parent().expect("state file has a parent"))?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(tmp, path)?;
        Ok(())
    }

    pub fn toggle_favorite(&mut self, id: &str) {
        match self.favorites.iter().position(|f| f == id) {
            Some(ix) => {
                self.favorites.remove(ix);
            }
            None => self.favorites.push(id.to_string()),
        }
    }

    pub fn push_recent(&mut self, id: &str) {
        self.recent.retain(|r| r != id);
        self.recent.insert(0, id.to_string());
        self.recent.truncate(MAX_RECENT);
    }

    pub fn record_saving(&mut self, bytes: u64) {
        let today = Local::now().date_naive();
        let entry = self.saved.entry(today).or_default();
        entry.bytes += bytes;
        entry.files += 1;
        self.saved.retain(|day, _| *day + Days::new(60) > today);
    }

    /// The last seven days, oldest first.
    pub fn week(&self) -> Vec<(NaiveDate, Saved)> {
        let today = Local::now().date_naive();
        (0..7)
            .rev()
            .map(|back| today - Days::new(back))
            .map(|day| (day, self.saved.get(&day).copied().unwrap_or_default()))
            .collect()
    }

    /// Where results go: the chosen folder, else the Downloads folder.
    pub fn output_root(&self) -> PathBuf {
        self.output_dir
            .clone()
            .or_else(dirs::download_dir)
            .or_else(|| dirs::home_dir().map(|home| home.join("Downloads")))
            .unwrap_or_else(std::env::temp_dir)
    }

    /// Where a single result of this kind goes, without a dated folder.
    pub fn destination_for(&self, kind: OutputKind) -> PathBuf {
        self.kind_dirs.get(&kind).cloned().unwrap_or_else(|| self.output_root())
    }

    /// Where a run's results go, with its dated folder and folders by kind settings.
    pub fn destinations(&self) -> Destinations {
        Destinations { base: self.output_root(), nested: self.nested_results, kinds: self.kind_dirs.clone() }
    }
}
