//! Frees disk space for Storage Explorer. Everything outside the home folder goes through the
//! program that owns it. In the home folder, only caches and the Trash are deleted for good.

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, bail};

use super::rows::{Plan, PlanItem, run, run_admin};
use super::usage;
use crate::format;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Clear {
    Caches,
    Trash,
    Packages,
    Flatpaks,
    Journal,
    OldDownloads,
    Cargo,
    Npm,
    Pnpm,
}

impl Clear {
    pub fn label(self) -> &'static str {
        match self {
            Self::Caches | Self::OldDownloads => "Clear…",
            Self::Trash => "Empty",
            Self::Packages | Self::Journal => "Trim",
            Self::Flatpaks => "Remove Unused",
            Self::Cargo | Self::Npm | Self::Pnpm => "Clear",
        }
    }

    /// Asked before it runs. The others show a list to pick from instead.
    pub fn question(self) -> Option<&'static str> {
        match self {
            Self::Caches | Self::OldDownloads => None,
            Self::Trash => Some("Delete everything in the Trash for good? This can’t be undone."),
            Self::Packages => Some("Keep the last three versions of each package and delete older ones? Asks for your password."),
            Self::Journal => Some("Delete the oldest logs until 200 MB are left? Asks for your password."),
            Self::Flatpaks => Some("Remove runtimes that no installed app uses?"),
            Self::Cargo => Some("Delete downloaded crates? cargo downloads them again when it needs them."),
            Self::Npm => Some("Delete downloaded packages? npm downloads them again when it needs them."),
            Self::Pnpm => Some("Delete packages no project uses any more?"),
        }
    }
}

/// Folders in the cache that apps can rebuild only by downloading a lot again.
const BIG_DOWNLOADS: [&str; 12] = ["huggingface", "whisper", "torch", "ollama", "lm-studio", "gpt4all", "ms-playwright", "puppeteer", "paru", "yay", "electron", "winetricks"];

fn cache_dir() -> Result<PathBuf> {
    dirs::cache_dir().context("no cache folder")
}

fn entries(folder: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(folder).into_iter().flatten().flatten().map(|entry| entry.path()).collect()
}

fn item(path: PathBuf, detail: String, on: bool) -> PlanItem {
    PlanItem { id: path.to_string_lossy().into_owned(), title: format::file_name(&path), detail, size: usage(&path).0, on, fixed: false }
}

fn is_old(path: &Path) -> bool {
    let old = SystemTime::now() - Duration::from_secs(90 * 86_400);
    path.metadata().and_then(|meta| meta.modified()).is_ok_and(|modified| modified < old)
}

/// The list to pick from, for places where not everything should go.
pub fn plan(what: Clear) -> Result<Plan> {
    let (title, note, confirm, mut items): (_, _, _, Vec<PlanItem>) = match what {
        Clear::Caches => {
            let folder = cache_dir()?;
            let disk = folder.metadata()?.dev();
            let items = entries(&folder)
                .into_iter()
                // Something mounted here is not a cache of ours to clear.
                .filter(|path| path.symlink_metadata().is_ok_and(|meta| meta.dev() == disk))
                .map(|path| {
                    let big = BIG_DOWNLOADS.contains(&format::file_name(&path).as_str());
                    item(path, if big { "Large downloads, slow to fetch again".into() } else { String::new() }, !big)
                })
                .collect();
            ("Clear app caches?", "Apps build these again when they need them. Close your apps first, or they may complain. These are deleted for good, not moved to the Trash.", "Delete", items)
        }
        Clear::OldDownloads => {
            let folder = dirs::download_dir().context("no Downloads folder")?;
            let items = entries(&folder)
                .into_iter()
                .filter(|path| is_old(path))
                .map(|path| {
                    let when = path.metadata().and_then(|meta| meta.modified()).map(|time| chrono::DateTime::<chrono::Local>::from(time).format("Last changed %e %B %Y").to_string());
                    item(path, when.unwrap_or_default(), false)
                })
                .collect();
            ("Old downloads", "Pick what can go. It moves to the Trash, so space is freed once you empty the Trash.", "Move to Trash", items)
        }
        _ => bail!("nothing to pick from"),
    };
    items.retain(|item| item.size > 0);
    items.sort_by_key(|item| std::cmp::Reverse(item.size));
    Ok(Plan { row: String::new(), title: title.into(), note: note.into(), items, confirm: confirm.into() })
}

fn delete(path: &Path) -> std::io::Result<()> {
    // A link is removed itself, never what it points to.
    if path.symlink_metadata()?.is_dir() { std::fs::remove_dir_all(path) } else { std::fs::remove_file(path) }
}

/// Deletes for good, going on past what can't be deleted. Returns the first problem.
fn delete_all(paths: impl IntoIterator<Item = PathBuf>) -> Result<()> {
    let mut problems = Vec::new();
    for path in paths {
        if let Err(err) = delete(&path)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            problems.push(format!("{}: {err}", format::file_name(&path)));
        }
    }
    match problems.first() {
        Some(first) => bail!("{} could not be deleted. {first}", format::count(problems.len(), "item")),
        None => Ok(()),
    }
}

/// Clears one place. `chosen` is what was picked from [`plan`].
pub fn clear(what: Clear, chosen: &[String]) -> Result<()> {
    let chosen = |inside: PathBuf| -> Vec<PathBuf> { chosen.iter().map(PathBuf::from).filter(|path| path.parent() == Some(&inside)).collect() };
    match what {
        Clear::Caches => delete_all(chosen(cache_dir()?)),
        Clear::OldDownloads => {
            for path in chosen(dirs::download_dir().context("no Downloads folder")?) {
                to_trash(&path)?;
            }
            Ok(())
        }
        Clear::Trash => {
            let trash = dirs::data_dir().context("no data folder")?.join("Trash");
            // Records go after their files, so a file is never left without one.
            delete_all(["files", "info", "expunged"].iter().flat_map(|part| entries(&trash.join(part))))?;
            let _ = std::fs::remove_file(trash.join("directorysizes"));
            Ok(())
        }
        Clear::Packages => run_admin("paccache", &["-r"]).map(drop),
        Clear::Journal => run_admin("journalctl", &["--vacuum-size=200M"]).map(drop),
        Clear::Flatpaks => run("flatpak", &["uninstall", "--unused", "--noninteractive"]).map(drop),
        Clear::Cargo => {
            let registry = dirs::home_dir().context("no home folder")?.join(".cargo/registry");
            delete_all([registry.join("cache"), registry.join("src")])
        }
        Clear::Npm => run("npm", &["cache", "clean", "--force"]).map(drop),
        Clear::Pnpm => run("pnpm", &["store", "prune"]).map(drop),
    }
}

/// Whether Toolshed offers to move something to the Trash: only things inside the home folder,
/// and not the folders everything else depends on.
pub fn can_trash(path: &Path) -> bool {
    const KEEP: [&str; 14] = ["", ".config", ".local", ".local/share", ".local/state", ".local/bin", ".local/share/Trash", ".cache", ".ssh", ".gnupg", ".var", ".var/app", ".pki", ".local/share/keyrings"];
    let Some(home) = dirs::home_dir().and_then(|home| home.canonicalize().ok()) else { return false };
    // The parent is what counts: a link in the home folder is ours even if it points elsewhere.
    let Some(real) = path.parent().and_then(|parent| parent.canonicalize().ok()).zip(path.file_name()).map(|(parent, name)| parent.join(name)) else { return false };
    let Ok(inside) = real.strip_prefix(&home) else { return false };
    let trash = dirs::data_dir().map(|data| data.join("Trash"));
    !KEEP.iter().any(|keep| Path::new(keep) == inside) && !trash.is_some_and(|trash| path.starts_with(&trash))
}

pub fn to_trash(path: &Path) -> Result<()> {
    if !can_trash(path) {
        bail!("{} has to stay", format::tilde(path));
    }
    trash::delete(path).with_context(|| format!("could not move {} to the Trash", format::file_name(path)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_offers_what_is_safe() {
        let home = dirs::home_dir().unwrap();
        for kept in [home.clone(), home.join(".config"), home.join(".ssh"), "/etc/passwd".into(), "/".into(), home.join("../../etc/passwd"), home.join("missing-folder/x")] {
            assert!(!can_trash(&kept), "{}", kept.display());
        }
        assert!(can_trash(&home.join("some-file")));
    }

    #[test]
    fn deleting_a_link_keeps_its_target() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("file"), "x").unwrap();
        std::os::unix::fs::symlink(&target, dir.path().join("link")).unwrap();
        delete_all([dir.path().join("link"), dir.path().join("gone")]).unwrap();
        assert!(target.join("file").exists() && !dir.path().join("link").exists());
    }
}
