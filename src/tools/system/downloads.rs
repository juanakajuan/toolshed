//! Organize Downloads: sorts files by the site they came from, which browsers note on the file.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result, bail};
use rustix::fs::{CWD, RenameFlags, renameat_with};
use url::Url;

use super::rows::{Act, Action, Choose, Loaded, Outcome, Page, Picture, Row, Source, Totals};
use crate::format;
use crate::jobs::free_path;

#[derive(Default)]
pub struct Downloads(Mutex<State>);

#[derive(Default)]
struct State {
    folder: Option<PathBuf>,
    everything: bool,
    skipped: HashSet<String>,
    /// Where each file of the last move was, and where it is now.
    moved: Vec<(PathBuf, PathBuf)>,
    made: Vec<PathBuf>,
}

const IMAGES: [&str; 15] = ["jpg", "jpeg", "png", "gif", "webp", "avif", "heic", "heif", "jxl", "bmp", "tif", "tiff", "svg", "ico", "jfif"];

/// Files a browser is still writing.
const PARTIAL: [&str; 4] = ["part", "crdownload", "download", "partial"];

/// Picture servers people know under another name.
const KNOWN: [(&str, &str); 16] = [
    ("twimg.com", "x.com"),
    ("twitter.com", "x.com"),
    ("redd.it", "reddit.com"),
    ("redditmedia.com", "reddit.com"),
    ("pinimg.com", "pinterest.com"),
    ("cdninstagram.com", "instagram.com"),
    ("fbcdn.net", "facebook.com"),
    ("discordapp.net", "discord.com"),
    ("discordapp.com", "discord.com"),
    ("ytimg.com", "youtube.com"),
    ("etsystatic.com", "etsy.com"),
    ("staticflickr.com", "flickr.com"),
    ("wikimedia.org", "wikipedia.org"),
    ("githubusercontent.com", "github.com"),
    ("googleusercontent.com", "google.com"),
    ("ggpht.com", "google.com"),
];

fn attribute(path: &Path, name: &str) -> Option<String> {
    let mut value = vec![0; 16 * 1024];
    let len = rustix::fs::getxattr(path, name, &mut value).ok()?;
    value.truncate(len);
    String::from_utf8(value).ok()
}

/// The site in an address, without parts like `www` or `cdn` in front.
fn site(address: &str) -> Option<String> {
    let url = Url::parse(address.trim().trim_start_matches("blob:")).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let host = url.host_str()?.trim_end_matches('.').to_lowercase();
    if url.host().is_some_and(|host| !matches!(host, url::Host::Domain(_))) {
        return Some(host);
    }
    let parts: Vec<&str> = host.split('.').collect();
    // As in bbc.co.uk, where two parts are not enough.
    let double = parts.len() > 2 && parts[parts.len() - 1].len() == 2 && ["co", "com", "org", "net", "gov", "ac", "edu", "or", "ne", "go"].contains(&parts[parts.len() - 2]);
    let short = parts[parts.len().saturating_sub(if double { 3 } else { 2 })..].join(".");
    Some(KNOWN.iter().find(|(from, _)| *from == short).map_or(short, |(_, to)| to.to_string()))
}

/// Where a file came from. The page it was on says more than the server that sent it.
pub fn source(path: &Path) -> Option<String> {
    ["user.xdg.referrer.url", "user.xdg.origin.url"].iter().find_map(|name| site(&attribute(path, name)?))
}

/// Files by site, and how many carry no address.
fn sort(folder: &Path, everything: bool) -> Result<(BTreeMap<String, Vec<PathBuf>>, usize)> {
    let mut sites: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
    let mut unknown = 0;
    for entry in std::fs::read_dir(folder).with_context(|| format!("could not open {}", format::tilde(folder)))?.flatten() {
        let path = entry.path();
        let ext = format::extension(&path);
        let hidden = entry.file_name().as_encoded_bytes().starts_with(b".");
        if hidden || !entry.file_type().is_ok_and(|kind| kind.is_file()) || PARTIAL.contains(&ext.as_str()) || !(everything || IMAGES.contains(&ext.as_str())) {
            continue;
        }
        match source(&path) {
            Some(site) => sites.entry(site).or_default().push(path),
            None => unknown += 1,
        }
    }
    for files in sites.values_mut() {
        files.sort();
    }
    Ok((sites, unknown))
}

/// Moves a file without ever replacing another one.
fn place(from: &Path, to: &Path) -> std::io::Result<()> {
    match renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE) {
        Ok(()) => Ok(()),
        // Some file systems can't promise that, so look first instead.
        Err(rustix::io::Errno::INVAL | rustix::io::Errno::NOSYS) => {
            if to.symlink_metadata().is_ok() {
                return Err(std::io::ErrorKind::AlreadyExists.into());
            }
            std::fs::rename(from, to)
        }
        Err(err) => Err(err.into()),
    }
}

fn some_names(paths: &[PathBuf]) -> String {
    let shown: Vec<String> = paths.iter().take(3).map(|path| format::file_name(path)).collect();
    match paths.len() {
        0..=3 => shown.join(", "),
        n => format!("{} and {} more", shown.join(", "), n - 3),
    }
}

impl State {
    fn folder(&self) -> Result<PathBuf> {
        self.folder.clone().or_else(dirs::download_dir).context("Choose a folder to sort")
    }

    fn move_all(&mut self) -> Result<Outcome> {
        let folder = self.folder()?;
        let (sites, _) = sort(&folder, self.everything)?;
        let (mut moved, mut made, mut problem) = (Vec::new(), Vec::new(), None);
        for (site, files) in sites.iter().filter(|(site, _)| !self.skipped.contains(*site)) {
            let mut target = folder.join(site);
            if target.exists() && !target.is_dir() {
                target = free_path(&folder, site);
            }
            if !target.is_dir() {
                std::fs::create_dir(&target)?;
                made.push(target.clone());
            }
            for file in files {
                let new = free_path(&target, &format::file_name(file));
                match place(file, &new) {
                    Ok(()) => moved.push((file.clone(), new)),
                    Err(err) => problem = Some(format!("{}: {err}", format::file_name(file))),
                }
            }
        }
        let count = moved.len();
        // Something is only worth undoing if it happened.
        if count > 0 {
            (self.moved, self.made) = (moved, made);
        }
        match problem {
            Some(problem) => bail!("{} moved, but some could not be. {problem}", format::count(count, "file")),
            None => Ok(Outcome::Done(format!("{} sorted into folders", format::count(count, "file")))),
        }
    }

    fn undo(&mut self) -> Result<Outcome> {
        let total = self.moved.len();
        let mut left = Vec::new();
        let mut problem = None;
        for (old, new) in std::mem::take(&mut self.moved) {
            if let Err(err) = place(&new, &old) {
                problem = Some(format!("{}: {err}", format::file_name(&new)));
                left.push((old, new));
            }
        }
        // Only goes when empty.
        self.made.retain(|folder| std::fs::remove_dir(folder).is_err());
        self.moved = left;
        match problem {
            Some(problem) => bail!("{} put back, but some could not be. {problem}", format::count(total - self.moved.len(), "file")),
            None => Ok(Outcome::Done(format!("{} put back", format::count(total, "file")))),
        }
    }
}

impl Source for Downloads {
    fn page(&self) -> Page {
        Page {
            about_title: "How it knows",
            about: "Chrome, Chromium and other browsers note the address on each file they save. Firefox doesn’t, so its files stay where they are. The page a file was on counts first, then the server that sent it. Each site gets its own folder, and nothing is ever replaced. Turn a site off to leave its files alone.",
            empty: ("folder-open", "Nothing to sort", "No file here says which site it came from. Try another folder. All Files looks at more than images."),
            busy: "Reading…",
            search: None,
            choose: Some(Choose { label: "Choose Folder…", folder: true }),
        }
    }

    fn open(&self, paths: Vec<PathBuf>) {
        if let Some(folder) = paths.into_iter().find(|path| path.is_dir()) {
            let mut state = self.0.lock().unwrap();
            state.folder = Some(folder);
            state.skipped.clear();
        }
    }

    fn load(&self) -> Result<Loaded> {
        let state = self.0.lock().unwrap();
        let folder = state.folder()?;
        let (sites, unknown) = sort(&folder, state.everything)?;
        let mut sites: Vec<_> = sites.into_iter().collect();
        sites.sort_by_key(|(site, files)| (std::cmp::Reverse(files.len()), site.clone()));
        let ready: usize = sites.iter().filter(|(site, _)| !state.skipped.contains(site)).map(|(_, files)| files.len()).sum();
        let rows = sites
            .iter()
            .map(|(site, files)| {
                let on = !state.skipped.contains(site);
                let mut row = Row::new(format!("site:{site}"), "globe", site.clone(), some_names(files)).value(format::count(files.len(), "file")).switch(on);
                row.picture = files.iter().find(|path| matches!(format::extension(path).as_str(), "png" | "jpg" | "jpeg" | "webp" | "gif") && path.metadata().is_ok_and(|meta| meta.len() < 20_000_000)).cloned().map(Picture::File);
                row
            })
            .collect();
        let mut note = if ready == 0 { "Nothing to move.".to_string() } else { format!("Into {} here.", format::count(sites.iter().filter(|(site, _)| !state.skipped.contains(site)).count(), "folder")) };
        if unknown > 0 {
            note.push_str(&format!(" {} without an address stay{} put.", format::count(unknown, "file"), if unknown == 1 { "s" } else { "" }));
        }
        let mut actions = Vec::new();
        if !state.moved.is_empty() {
            actions.push(Action::new("undo", "Undo").icon("undo-2"));
        }
        actions.push(Action::new("move", "Sort Files").main().enabled(ready > 0));
        Ok(Loaded {
            rows,
            totals: Totals { title: "Ready to sort".into(), number: format::thousands(ready as u64), unit: if ready == 1 { "file" } else { "files" }.into(), note, actions },
            options: vec![Row::new("everything", "", "All Files", "Not only images.").switch(state.everything)],
            subject: Some(folder),
        })
    }

    fn act(&self, row: &str, act: Act) -> Result<Outcome> {
        let mut state = self.0.lock().unwrap();
        match (row, act) {
            ("everything", Act::Switch(on)) => state.everything = on,
            ("", Act::Press("move")) => return state.move_all(),
            ("", Act::Press("undo")) => return state.undo(),
            (row, Act::Switch(on)) => {
                let site = row.trim_start_matches("site:").to_string();
                if on {
                    state.skipped.remove(&site);
                } else {
                    state.skipped.insert(site);
                }
            }
            _ => {}
        }
        Ok(Outcome::Quiet)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_the_site() {
        assert_eq!(site("https://pbs.twimg.com/media/a.jpg").as_deref(), Some("x.com"));
        assert_eq!(site("blob:https://www.shop.co.uk/1").as_deref(), Some("shop.co.uk"));
        assert_eq!(site("http://192.168.1.4:80/a").as_deref(), Some("192.168.1.4"));
        assert_eq!(site("data:image/png;base64,AAAA"), None);
        assert_eq!(site("file:///home/ana/a.png"), None);
    }

    #[test]
    fn moves_and_puts_back_without_replacing() {
        // The system's temporary folder may not keep attributes.
        let dir = tempfile::tempdir_in(std::env::current_exe().unwrap().parent().unwrap()).unwrap();
        let file = dir.path().join("a.png");
        std::fs::write(&file, "new").unwrap();
        if rustix::fs::setxattr(&file, "user.xdg.origin.url", b"https://i.example.com/a.png", rustix::fs::XattrFlags::empty()).is_err() {
            return;
        }
        std::fs::create_dir(dir.path().join("example.com")).unwrap();
        std::fs::write(dir.path().join("example.com/a.png"), "old").unwrap();
        let mut state = State { folder: Some(dir.path().into()), ..State::default() };
        state.move_all().unwrap();
        let read = |name: &str| std::fs::read_to_string(dir.path().join(name)).unwrap_or_default();
        assert_eq!((read("example.com/a.png").as_str(), read("example.com/a (2).png").as_str()), ("old", "new"));
        std::fs::write(&file, "newer").unwrap();
        assert!(state.undo().is_err());
        assert_eq!((read("a.png").as_str(), read("example.com/a (2).png").as_str()), ("newer", "new"));
        std::fs::remove_file(&file).unwrap();
        state.undo().unwrap();
        assert_eq!((read("a.png").as_str(), read("example.com/a.png").as_str()), ("new", "old"));
    }
}
