//! Clipboard History: remembers what is copied while Toolshed runs.

use std::io::{BufRead, BufReader, Read};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use anyhow::{Context, Result};
use chrono::{DateTime, Local};
use gpui::{ClipboardItem, Image, ImageFormat};
use serde::{Deserialize, Serialize};

use super::rows::{Act, Action, Loaded, Outcome, Page, Picture, Row, Source, Tied, Totals, installed};
use crate::format;

const MOST: usize = 200;
const MOST_TEXT: u64 = 2_000_000;
const MOST_IMAGE: u64 = 20_000_000;
/// All images together. Older ones go first.
const MOST_IMAGES: usize = 150_000_000;

/// Password managers mark what they copy with this.
const SECRET: &str = "passwordManagerHint";

#[derive(Clone)]
enum What {
    Text(String),
    Image(Arc<Copied>),
}

struct Copied {
    image: Image,
    /// What the list shows. Drawing the whole image there would keep it decoded, 33 MB for a 4K screenshot.
    small: OnceLock<Arc<Image>>,
}

impl Copied {
    fn what(format: ImageFormat, bytes: Vec<u8>) -> What {
        What::Image(Arc::new(Self { image: Image::from_bytes(format, bytes), small: OnceLock::new() }))
    }

    /// Slow the first time.
    fn small(&self) -> Arc<Image> {
        let draw = || {
            let mut png = std::io::Cursor::new(Vec::new());
            image::load_from_memory(&self.image.bytes).ok()?.thumbnail(96, 96).into_rgba8().write_to(&mut png, image::ImageFormat::Png).ok()?;
            Some(Image::from_bytes(ImageFormat::Png, png.into_inner()))
        };
        self.small.get_or_init(|| Arc::new(draw().unwrap_or_else(|| self.image.clone()))).clone()
    }
}

#[derive(Clone)]
struct Clip {
    id: String,
    what: What,
    at: DateTime<Local>,
    pinned: bool,
}

#[derive(Serialize, Deserialize)]
struct Kept {
    id: String,
    /// Missing for an image, which is in a file named after the id.
    text: Option<String>,
    mime: Option<String>,
    at: DateTime<Local>,
    pinned: bool,
}

#[derive(Default)]
struct State {
    clips: Vec<Clip>,
    keep: bool,
    problem: Option<String>,
}

pub struct Clipboard {
    state: Arc<Mutex<State>>,
    changes: async_channel::Receiver<()>,
}

fn format_of(mime: &str) -> Option<ImageFormat> {
    Some(match mime {
        "image/png" => ImageFormat::Png,
        "image/jpeg" => ImageFormat::Jpeg,
        "image/webp" => ImageFormat::Webp,
        "image/gif" => ImageFormat::Gif,
        "image/bmp" => ImageFormat::Bmp,
        "image/tiff" => ImageFormat::Tiff,
        _ => return None,
    })
}

fn folder() -> Option<PathBuf> {
    Some(dirs::data_dir()?.join("toolshed/clipboard"))
}

/// Writes a file only this user can read, all at once.
fn write_private(path: &PathBuf, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension("tmp");
    let _ = std::fs::remove_file(&tmp);
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
    std::io::Write::write_all(&mut file, bytes)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

impl State {
    fn load() -> Self {
        let mut state = Self::default();
        let Some(folder) = folder() else { return state };
        let Ok(bytes) = std::fs::read(folder.join("history.json")) else { return state };
        state.keep = true;
        match serde_json::from_slice::<Vec<Kept>>(&bytes) {
            Ok(kept) => {
                state.clips = kept
                    .into_iter()
                    .filter_map(|kept| {
                        let what = match (kept.text, kept.mime) {
                            (Some(text), _) => What::Text(text),
                            (None, mime) => Copied::what(format_of(&mime?)?, std::fs::read(folder.join(&kept.id)).ok()?),
                        };
                        Some(Clip { id: kept.id, what, at: kept.at, pinned: kept.pinned })
                    })
                    .collect();
            }
            Err(err) => state.problem = Some(format!("The saved history could not be read: {err}")),
        }
        state
    }

    fn save(&self) -> Result<()> {
        if !self.keep {
            return Ok(());
        }
        let folder = folder().context("no folder for data")?;
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&folder)?;
        let mut kept = Vec::new();
        for clip in &self.clips {
            let (text, mime) = match &clip.what {
                What::Text(text) => (Some(text.clone()), None),
                What::Image(copied) => {
                    let path = folder.join(&clip.id);
                    if !path.exists() {
                        write_private(&path, &copied.image.bytes)?;
                    }
                    (None, Some(copied.image.format.mime_type().to_string()))
                }
            };
            kept.push(Kept { id: clip.id.clone(), text, mime, at: clip.at, pinned: clip.pinned });
        }
        write_private(&folder.join("history.json"), &serde_json::to_vec(&kept)?)?;
        for entry in std::fs::read_dir(&folder)?.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name != "history.json" && !kept.iter().any(|kept| kept.id == name) {
                std::fs::remove_file(entry.path())?;
            }
        }
        Ok(())
    }

    /// Puts something newly copied on top. Copying the same thing again only moves it up.
    fn add(&mut self, what: What) {
        let bytes = match &what {
            What::Text(text) => text.as_bytes(),
            What::Image(copied) => &copied.image.bytes,
        };
        let id = blake3::hash(bytes).to_hex()[..32].to_string();
        let pinned = self.clips.iter().any(|clip| clip.id == id && clip.pinned);
        self.clips.retain(|clip| clip.id != id);
        self.clips.insert(0, Clip { id, what, at: Local::now(), pinned });
        let (mut count, mut images) = (0, 0);
        self.clips.retain(|clip| {
            count += 1;
            if let What::Image(copied) = &clip.what {
                images += copied.image.bytes.len();
            }
            clip.pinned || (count <= MOST && images <= MOST_IMAGES)
        });
        if let Err(err) = self.save() {
            self.problem = Some(format!("The history could not be saved: {err:#}"));
        }
    }
}

/// Runs a clipboard program with limits, since the app that owns the clipboard can hang.
fn fetch(args: &[&str], most: u64) -> Option<Vec<u8>> {
    let mut child = Command::new("timeout").arg("5").args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let mut bytes = Vec::new();
    let read = child.stdout.take()?.take(most + 1).read_to_end(&mut bytes);
    let whole = bytes.len() as u64 <= most;
    if !whole {
        let _ = child.kill();
    }
    let fine = child.wait().is_ok_and(|status| status.success());
    (read.is_ok() && whole && fine).then_some(bytes)
}

/// What is on the clipboard now, unless it is a secret or something else than text or a picture.
fn capture(list: &[&str], get: &[&str]) -> Option<What> {
    let types = String::from_utf8(fetch(list, 100_000)?).ok()?;
    choose(&types, |kind, most| {
        let mut args = get.to_vec();
        args.push(kind);
        fetch(&args, most)
    })
}

fn choose(types: &str, get: impl Fn(&str, u64) -> Option<Vec<u8>>) -> Option<What> {
    let types: Vec<&str> = types.lines().map(str::trim).collect();
    if types.iter().any(|kind| kind.contains(SECRET)) {
        return None;
    }
    let text = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"].into_iter().find(|kind| types.contains(kind));
    if let Some(kind) = text {
        let text = String::from_utf8(get(kind, MOST_TEXT)?).ok()?;
        return (!text.trim().is_empty()).then_some(What::Text(text));
    }
    let (kind, format) = types.iter().find_map(|kind| Some((*kind, format_of(kind)?)))?;
    let bytes = get(kind, MOST_IMAGE)?;
    (!bytes.is_empty()).then(|| Copied::what(format, bytes))
}

fn watch(state: &Mutex<State>, tell: &async_channel::Sender<()>) -> Result<()> {
    let add = |what: Option<What>| {
        if let Some(what) = what {
            state.lock().unwrap().add(what);
            let _ = tell.try_send(());
        }
    };
    if std::env::var_os("WAYLAND_DISPLAY").is_some_and(|name| !name.is_empty()) {
        // One line for each change. Newer versions also say when it is a secret.
        let mut watcher = Tied::start("wl-paste", &["--watch", "sh", "-c", "cat >/dev/null; echo \"$CLIPBOARD_STATE\""])?;
        let lines = BufReader::new(watcher.0.stdout.take().context("no output")?).lines();
        for line in lines {
            if matches!(line?.as_str(), "" | "data") {
                add(capture(&["wl-paste", "--list-types"], &["wl-paste", "--no-newline", "--type"]));
            }
        }
        anyhow::bail!("The desktop stopped sharing the clipboard, or never does. KDE Plasma and most others do, GNOME doesn’t.");
    }
    if !installed("xclip") {
        return Err(crate::jobs::missing_program("xclip", std::io::ErrorKind::NotFound.into()));
    }
    const LIST: [&str; 6] = ["xclip", "-selection", "clipboard", "-o", "-t", "TARGETS"];
    const GET: [&str; 5] = ["xclip", "-selection", "clipboard", "-o", "-t"];
    let mut last = None;
    loop {
        // Changes whenever something is copied. Few apps leave it out.
        let stamp = fetch(&["xclip", "-selection", "clipboard", "-o", "-t", "TIMESTAMP"], 1000);
        if stamp.is_none() || stamp != last {
            let what = capture(&LIST, &GET);
            let same = match (&what, state.lock().unwrap().clips.first()) {
                (Some(What::Text(new)), Some(Clip { what: What::Text(old), .. })) => new == old,
                (Some(What::Image(new)), Some(Clip { what: What::Image(old), .. })) => new.image.id == old.image.id,
                _ => false,
            };
            if !same {
                add(what);
            }
            last = stamp;
        }
        if tell.is_closed() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(800));
    }
}

impl Clipboard {
    /// Starts watching. It goes on until Toolshed closes.
    pub fn start() -> Self {
        let state = Arc::new(Mutex::new(State::load()));
        let (tell, changes) = async_channel::bounded(1);
        let shared = state.clone();
        std::thread::spawn(move || {
            if let Err(err) = watch(&shared, &tell) {
                shared.lock().unwrap().problem = Some(format!("{err:#}"));
                let _ = tell.try_send(());
            }
        });
        Self { state, changes }
    }
}

fn row(clip: &Clip) -> Row {
    let when = if clip.at.date_naive() == Local::now().date_naive() { clip.at.format("%H:%M") } else { clip.at.format("%e %B, %H:%M") };
    let mut row = match &clip.what {
        What::Text(text) => {
            let short: String = text.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(220).collect();
            let kind = if text.trim().starts_with("https://") || text.trim().starts_with("http://") { "link-2" } else { "file-text" };
            Row::new(&clip.id, kind, short, format!("{when} · {}", format::count(text.chars().count(), "character")))
        }
        What::Image(copied) => {
            let mut row = Row::new(&clip.id, "image", "Image", format!("{when} · {}", format::size(copied.image.bytes.len() as u64)));
            row.picture = Some(Picture::Image(copied.small()));
            row
        }
    };
    row.click = true;
    row.section(if clip.pinned { "Pinned" } else { "Recent" })
        .action(Action::new("pin", "").icon(if clip.pinned { "pin-off" } else { "pin" }))
        .action(Action::new("delete", "").icon("trash-2"))
}

impl Source for Clipboard {
    fn page(&self) -> Page {
        Page {
            about_title: "What is kept",
            about: "Text and images you copy while Toolshed is open, newest first. Click one to copy it again. What password managers copy is left out when they mark it as secret, and most do. Nothing leaves this computer. Watching starts when you first open this page and stops when you close Toolshed.",
            empty: ("clipboard-list", "Nothing copied yet", "Copy some text or an image anywhere and it shows up here."),
            busy: "Reading…",
            search: Some("Search what you copied"),
            choose: None,
        }
    }

    fn changes(&self) -> Option<async_channel::Receiver<()>> {
        Some(self.changes.clone())
    }

    fn load(&self) -> Result<Loaded> {
        // Shrinks new images first, so the watcher never waits for that.
        let images: Vec<Arc<Copied>> = self.state.lock().unwrap().clips.iter().filter_map(|clip| if let What::Image(copied) = &clip.what { Some(copied.clone()) } else { None }).collect();
        images.iter().for_each(|copied| drop(copied.small()));
        let state = self.state.lock().unwrap();
        if let Some(problem) = state.problem.as_ref().filter(|_| state.clips.is_empty()) {
            anyhow::bail!("{problem}");
        }
        let mut clips: Vec<&Clip> = state.clips.iter().collect();
        clips.sort_by_key(|clip| !clip.pinned);
        let loose = clips.iter().any(|clip| !clip.pinned);
        let note = state.problem.clone().unwrap_or_else(|| format!("The last {MOST} are kept. Pinned ones always stay."));
        Ok(Loaded {
            rows: clips.iter().map(|clip| row(clip)).collect(),
            totals: Totals {
                title: "Remembered".into(),
                number: clips.len().to_string(),
                unit: if clips.len() == 1 { "item" } else { "items" }.into(),
                note,
                actions: vec![Action::new("clear", "Clear").icon("trash-2").confirm("Forget everything that isn’t pinned?").enabled(loose)],
            },
            options: vec![Row::new("keep", "", "Keep After Closing", "Saves it in a folder only you can read. Off deletes that folder.").switch(state.keep)],
            subject: None,
        })
    }

    fn act(&self, row: &str, act: Act) -> Result<Outcome> {
        let mut state = self.state.lock().unwrap();
        match (row, act) {
            ("keep", Act::Switch(on)) => {
                state.keep = on;
                if !on && let Some(folder) = folder().filter(|folder| folder.exists()) {
                    std::fs::remove_dir_all(folder)?;
                }
            }
            ("", Act::Press("clear")) => state.clips.retain(|clip| clip.pinned),
            (id, Act::Press("delete")) => state.clips.retain(|clip| clip.id != id),
            (id, Act::Press("pin")) => state.clips.iter_mut().filter(|clip| clip.id == id).for_each(|clip| clip.pinned = !clip.pinned),
            (id, Act::Click) => {
                let clip = state.clips.iter().find(|clip| clip.id == id).context("That one is gone")?;
                return Ok(Outcome::Copy(match &clip.what {
                    What::Text(text) => ClipboardItem::new_string(text.clone()),
                    What::Image(copied) => ClipboardItem::new_image(&copied.image),
                }));
            }
            _ => {}
        }
        state.save()?;
        Ok(Outcome::Quiet)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leaves_out_secrets() {
        let get = |_: &str, _: u64| Some(b"hunter2".to_vec());
        assert!(choose("text/plain\nx-kde-passwordManagerHint\n", get).is_none());
        assert!(matches!(choose("text/html\ntext/plain\n", get), Some(What::Text(text)) if text == "hunter2"));
        assert!(matches!(choose("text/html\nimage/png\n", get), Some(What::Image(_))));
        assert!(choose("application/x-thing\n", get).is_none());
    }

    #[test]
    fn copying_again_keeps_one_and_its_pin() {
        let mut state = State::default();
        state.add(What::Text("a".into()));
        state.clips[0].pinned = true;
        for n in 0..MOST + 5 {
            state.add(What::Text(format!("text {n}")));
        }
        assert_eq!(state.clips.len(), MOST + 1);
        state.add(What::Text("a".into()));
        assert_eq!(state.clips.iter().filter(|clip| clip.pinned).count(), 1);
        assert!(state.clips[0].pinned);
    }
}
