//! Keeps what is typed into text tools for a week after they were last open.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use gpui::{App, Global};

use crate::store::Store;

const KEEP: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const MAX: usize = 2_000_000;

#[derive(Default)]
pub struct Drafts {
    /// Texts not written yet.
    pending: HashMap<&'static str, String>,
    /// Tools opened in this run. Their week starts when Toolshed closes.
    opened: HashSet<&'static str>,
    scheduled: bool,
}

impl Global for Drafts {}

fn folder() -> Option<PathBuf> {
    Some(dirs::state_dir()?.join("toolshed/text"))
}

fn write(id: &str, text: &str) -> std::io::Result<()> {
    let Some(folder) = folder() else { return Ok(()) };
    let path = folder.join(format!("{id}.txt"));
    if text.trim().is_empty() || text.len() > MAX {
        return match std::fs::remove_file(path) {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => Err(err),
            _ => Ok(()),
        };
    }
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&folder)?;
    let staged = folder.join(format!(".{id}.new"));
    let _ = std::fs::remove_file(&staged);
    std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&staged)?.write_all(text.as_bytes())?;
    std::fs::rename(staged, path)
}

/// Removes texts that are a week old. Runs once at start.
pub fn start(cx: &mut App) {
    cx.set_global(Drafts::default());
    cx.background_executor().spawn(async {
        for entry in folder().and_then(|folder| std::fs::read_dir(folder).ok()).into_iter().flatten().flatten() {
            let old = entry.metadata().and_then(|meta| meta.modified()).is_ok_and(|when| when + KEEP < SystemTime::now());
            if old {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    })
    .detach();
}

/// The text a tool had last time.
pub fn load(id: &'static str, cx: &mut App) -> Option<String> {
    if Store::get(cx).forget_text {
        return None;
    }
    let drafts = cx.global_mut::<Drafts>();
    drafts.opened.insert(id);
    if let Some(text) = drafts.pending.get(id) {
        return Some(text.clone());
    }
    let path = folder()?.join(format!("{id}.txt"));
    let fresh = path.metadata().ok()?.modified().ok()? + KEEP > SystemTime::now();
    if fresh { std::fs::read_to_string(path).ok() } else { None }
}

/// Remembers a tool's text. Writes a moment later, so typing doesn't write on every key.
pub fn note(id: &'static str, text: &str, cx: &mut App) {
    if Store::get(cx).forget_text {
        return;
    }
    let drafts = cx.global_mut::<Drafts>();
    drafts.opened.insert(id);
    drafts.pending.insert(id, text.to_string());
    if std::mem::replace(&mut drafts.scheduled, true) {
        return;
    }
    cx.spawn(async move |cx| {
        cx.background_executor().timer(Duration::from_millis(700)).await;
        cx.update(|cx| {
            cx.global_mut::<Drafts>().scheduled = false;
            flush(cx);
        });
    })
    .detach();
}

fn flush(cx: &mut App) {
    for (id, text) in std::mem::take(&mut cx.global_mut::<Drafts>().pending) {
        if let Err(err) = write(id, &text) {
            eprintln!("toolshed: could not keep the text of {id}: {err}");
        }
    }
}

/// Writes what is left when Toolshed quits and starts the week of the tools that were open.
pub fn finish(cx: &mut App) {
    flush(cx);
    let Some(folder) = folder() else { return };
    for id in &cx.global::<Drafts>().opened {
        if let Ok(file) = std::fs::File::options().append(true).open(folder.join(format!("{id}.txt"))) {
            let _ = file.set_modified(SystemTime::now());
        }
    }
}

pub fn clear(cx: &mut App) -> std::io::Result<()> {
    cx.global_mut::<Drafts>().pending.clear();
    match folder().map(std::fs::remove_dir_all) {
        Some(Err(err)) if err.kind() != std::io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
}
