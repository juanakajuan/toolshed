//! Reads and changes the machine: disks, duplicates, Wi-Fi and sleep. Bigger tools are in `system/`.

pub mod clear;
pub mod clip;
mod desktop;
pub mod downloads;
pub mod eject;
pub mod fix;
pub mod hidden;
pub mod keyboard;
pub mod monitors;
pub mod mouse;
pub mod permissions;
pub mod power;
pub mod present;
pub mod rows;
pub mod speed;
pub mod startup;
pub mod uninstall;

use std::collections::{HashMap, HashSet};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, bail};
use walkdir::WalkDir;

use crate::jobs::missing_program;
use clear::Clear;

fn output(program: &str, args: &[&str]) -> Result<String> {
    let out = Command::new(program).args(args).stdin(Stdio::null()).env("LC_ALL", "C.UTF-8").output().map_err(|err| missing_program(program, err))?;
    if !out.status.success() {
        bail!("{program}: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

// Disk use

pub struct Disk {
    pub total: u64,
    pub free: u64,
}

pub fn disk(path: &Path) -> Result<Disk> {
    let stat = rustix::fs::statvfs(path)?;
    Ok(Disk { total: stat.f_blocks * stat.f_frsize, free: stat.f_bavail * stat.f_frsize })
}

/// Space used on disk below a path, staying on one filesystem and counting hard links once.
/// The flag is false when some folders could not be read.
pub fn usage(path: &Path) -> (u64, bool) {
    let mut seen = HashSet::new();
    let mut total = 0;
    let mut complete = true;
    for entry in WalkDir::new(path).same_file_system(true) {
        let Ok(meta) = entry.and_then(|entry| entry.metadata()) else {
            complete = false;
            continue;
        };
        if meta.nlink() < 2 || meta.is_dir() || seen.insert((meta.dev(), meta.ino())) {
            total += meta.blocks() * 512;
        }
    }
    (total, complete)
}

pub struct Hog {
    pub name: &'static str,
    pub note: &'static str,
    pub icon: &'static str,
    pub path: PathBuf,
    pub size: u64,
    pub complete: bool,
    pub clear: Option<Clear>,
}

/// The usual places that fill a Linux disk. Only the ones that exist are returned, largest first.
pub fn space_hogs() -> Vec<Hog> {
    let home = dirs::home_dir().unwrap_or_default();
    let cache = dirs::cache_dir().unwrap_or_else(|| home.join(".cache"));
    let data = dirs::data_dir().unwrap_or_else(|| home.join(".local/share"));
    let places: [(&str, &str, &str, PathBuf, Option<Clear>); 12] = [
        ("App Caches", "Files apps keep to start faster. Generally safe to remove: apps rebuild them.", "archive", cache, Some(Clear::Caches)),
        ("Package Cache", "Installers pacman keeps after installing. Trim keeps the last three versions of each.", "package", "/var/cache/pacman/pkg".into(), Some(Clear::Packages)),
        ("Trash", "Files you’ve deleted. They still use space until you empty the Trash.", "trash-2", data.join("Trash"), Some(Clear::Trash)),
        ("Flatpak Apps", "Apps and the runtimes they share. Remove apps with Uninstall App.", "box", "/var/lib/flatpak".into(), Some(Clear::Flatpaks)),
        ("Flatpak App Data", "Settings and caches Flatpak apps keep, one folder per app.", "box", home.join(".var/app"), None),
        ("Docker", "Images, containers and volumes. Clean it with: docker system prune", "container", "/var/lib/docker".into(), None),
        ("Podman", "Images, containers and volumes. Clean it with: podman system prune", "container", data.join("containers"), None),
        ("System Logs", "The systemd journal. Trim keeps the newest 200 MB.", "scroll-text", "/var/log/journal".into(), Some(Clear::Journal)),
        ("Steam", "Installed games and shader caches. Remove games from Steam itself.", "gamepad-2", data.join("Steam"), None),
        ("Cargo", "Downloaded Rust crates. Safe to remove: cargo downloads them again.", "package", home.join(".cargo/registry"), Some(Clear::Cargo)),
        ("npm", "Downloaded JavaScript packages. Safe to remove: npm downloads them again.", "package", home.join(".npm"), Some(Clear::Npm)),
        ("pnpm Store", "Downloaded JavaScript packages. Clear removes the ones no project uses.", "package", data.join("pnpm"), Some(Clear::Pnpm)),
    ];
    let mut hogs: Vec<Hog> = std::thread::scope(|scope| {
        let threads: Vec<_> = places
            .into_iter()
            .filter(|(_, _, _, path, _)| path.exists())
            .map(|(name, note, icon, path, clear)| {
                scope.spawn(move || {
                    let (size, complete) = usage(&path);
                    Hog { name, note, icon, path, size, complete, clear }
                })
            })
            .collect();
        threads.into_iter().filter_map(|thread| thread.join().ok()).collect()
    });
    if let Some(downloads) = dirs::download_dir() {
        let old = SystemTime::now() - Duration::from_secs(90 * 86_400);
        let size = std::fs::read_dir(&downloads)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| entry.metadata().and_then(|meta| meta.modified()).is_ok_and(|modified| modified < old))
            .map(|entry| usage(&entry.path()).0)
            .sum();
        hogs.push(Hog {
            name: "Old Downloads",
            note: "Items in Downloads that haven’t changed for more than 90 days.",
            icon: "download",
            path: downloads,
            size,
            complete: true,
            clear: Some(Clear::OldDownloads),
        });
    }
    hogs.sort_by_key(|hog| std::cmp::Reverse(hog.size));
    hogs
}

pub struct Item {
    pub path: PathBuf,
    pub is_dir: bool,
    pub size: u64,
}

/// What is in a folder with the space each item uses, largest first.
pub fn explore(folder: &Path) -> Result<Vec<Item>> {
    let entries: Vec<_> = std::fs::read_dir(folder).with_context(|| format!("could not open {}", folder.display()))?.flatten().collect();
    let next = std::sync::atomic::AtomicUsize::new(0);
    let mut items: Vec<Item> = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..8)
            .map(|_| {
                scope.spawn(|| {
                    let mut items = Vec::new();
                    while let Some(entry) = entries.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
                        let path = entry.path();
                        let is_dir = entry.file_type().is_ok_and(|kind| kind.is_dir());
                        items.push(Item { size: usage(&path).0, is_dir, path });
                    }
                    items
                })
            })
            .collect();
        threads.into_iter().flat_map(|thread| thread.join().unwrap_or_default()).collect()
    });
    items.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.path.cmp(&b.path)));
    Ok(items)
}

// Duplicates

pub struct DuplicateGroup {
    pub size: u64,
    /// Oldest first.
    pub files: Vec<PathBuf>,
}

fn hash(path: &Path, limit: Option<u64>) -> Option<blake3::Hash> {
    use std::io::Read;
    let file = std::fs::File::open(path).ok()?;
    let mut hasher = blake3::Hasher::new();
    hasher.update_reader(file.take(limit.unwrap_or(u64::MAX))).ok()?;
    Some(hasher.finalize())
}

/// Splits candidate groups further by a key, dropping files without a match.
fn regroup<K: std::hash::Hash + Eq>(groups: Vec<(u64, Vec<PathBuf>)>, key: impl Fn(&Path) -> Option<K>) -> Vec<(u64, Vec<PathBuf>)> {
    groups
        .into_iter()
        .flat_map(|(size, files)| {
            let mut split: HashMap<K, Vec<PathBuf>> = HashMap::new();
            for file in files {
                if let Some(key) = key(&file) {
                    split.entry(key).or_default().push(file);
                }
            }
            split.into_values().filter(|files| files.len() > 1).map(move |files| (size, files))
        })
        .collect()
}

/// Finds files with identical contents. Hard links to the same file are not duplicates.
pub fn duplicates(folders: &[PathBuf], min_size: u64, hidden: bool) -> Vec<DuplicateGroup> {
    let mut sizes: HashMap<u64, Vec<PathBuf>> = HashMap::new();
    let mut seen = HashSet::new();
    for folder in folders {
        let walk = WalkDir::new(folder)
            .into_iter()
            .filter_entry(|entry| hidden || entry.depth() == 0 || !entry.file_name().as_encoded_bytes().starts_with(b"."));
        for entry in walk.flatten().filter(|entry| entry.file_type().is_file()) {
            let Ok(meta) = entry.metadata() else { continue };
            if meta.len() >= min_size.max(1) && seen.insert((meta.dev(), meta.ino())) {
                sizes.entry(meta.len()).or_default().push(entry.into_path());
            }
        }
    }
    let same_size = sizes.into_iter().filter(|(_, files)| files.len() > 1).collect();
    let same_start = regroup(same_size, |path| hash(path, Some(64 * 1024)));
    let mut groups: Vec<DuplicateGroup> = regroup(same_start, |path| hash(path, None))
        .into_iter()
        .map(|(size, mut files)| {
            files.sort_by_key(|path| (path.metadata().and_then(|meta| meta.modified()).ok(), path.clone()));
            DuplicateGroup { size, files }
        })
        .collect();
    groups.sort_by_key(|group| std::cmp::Reverse(group.size * (group.files.len() as u64 - 1)));
    groups
}

// Wi-Fi

#[derive(Clone)]
pub struct Network {
    pub ssid: String,
    pub password: String,
    pub active: bool,
}

impl Network {
    /// The text a phone needs in a QR code to join.
    pub fn qr_text(&self) -> String {
        wifi_qr(&self.ssid, &self.password)
    }
}

pub fn wifi_qr(ssid: &str, password: &str) -> String {
    let escape = |text: &str| text.chars().flat_map(|c| if "\\;,:\"".contains(c) { vec!['\\', c] } else { vec![c] }).collect::<String>();
    if password.is_empty() {
        format!("WIFI:T:nopass;S:{};;", escape(ssid))
    } else {
        format!("WIFI:T:WPA;S:{};P:{};;", escape(ssid), escape(password))
    }
}

pub fn networks() -> Result<Vec<Network>> {
    let list = output("nmcli", &["-t", "-e", "no", "-f", "UUID,TYPE,ACTIVE,NAME", "connection", "show"])?;
    let mut networks: Vec<Network> = list
        .lines()
        .filter_map(|line| {
            let mut fields = line.splitn(4, ':');
            let (id, kind, active) = (fields.next()?, fields.next()?, fields.next()?);
            if kind != "802-11-wireless" {
                return None;
            }
            let read = |field: &str| {
                output("nmcli", &["-s", "-e", "no", "-g", field, "connection", "show", id]).map(|text| text.trim_end_matches('\n').to_string())
            };
            Some(Network {
                ssid: read("802-11-wireless.ssid").ok()?,
                password: read("802-11-wireless-security.psk").unwrap_or_default(),
                active: active == "yes",
            })
        })
        .collect();
    networks.sort_by_key(|network| (!network.active, network.ssid.to_lowercase()));
    Ok(networks)
}

// Sleep

/// Holds off sleep until dropped, or until Toolshed exits.
pub struct Awake(Vec<Child>);

impl Awake {
    pub fn start(keep_display: bool) -> Result<Self> {
        let me = std::process::id();
        // `tail --pid` ends when Toolshed does, so a crash can't leave the machine awake.
        let pid = format!("--pid={me}");
        let hold = ["tail", pid.as_str(), "-f", "/dev/null"];
        let what = if keep_display { "--what=sleep:idle" } else { "--what=sleep" };
        let mut inhibit = Command::new("systemd-inhibit");
        inhibit.args([what, "--who=Toolshed", "--why=Keep Awake is on", "--mode=block"]).args(hold);
        let mut children = vec![inhibit.stdin(Stdio::null()).stdout(Stdio::null()).spawn().map_err(|err| missing_program("systemd-inhibit", err))?];
        // KDE has its own list, which also covers the screen locker.
        let kde = std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|desktop| desktop.contains("KDE"));
        if kde {
            let mut inhibit = Command::new("kde-inhibit");
            inhibit.arg("--power");
            if keep_display {
                inhibit.arg("--screenSaver");
            }
            if let Ok(child) = inhibit.args(hold).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
                children.push(child);
            }
        }
        let mut awake = Self(children);
        std::thread::sleep(Duration::from_millis(150));
        if awake.0[0].try_wait()?.is_some() {
            bail!("The system refused to stay awake");
        }
        Ok(awake)
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        for child in &mut self.0 {
            // The holder is a child of the inhibitor, so end that first and the inhibitor follows.
            let pid = child.id().to_string();
            let _ = Command::new("pkill").args(["-TERM", "-P", &pid]).status();
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Whether the machine runs on mains power. Desktops without a battery always do.
pub fn on_mains() -> bool {
    let supplies = std::fs::read_dir("/sys/class/power_supply").into_iter().flatten().flatten();
    let mut has_mains = false;
    for supply in supplies {
        let read = |file: &str| std::fs::read_to_string(supply.path().join(file)).unwrap_or_default();
        if read("type").trim() == "Mains" {
            has_mains = true;
            if read("online").trim() == "1" {
                return true;
            }
        }
    }
    !has_mains
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_only_identical_files() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, text: &str| std::fs::write(dir.path().join(name), text).unwrap();
        write("a", "same");
        write("b", "same");
        write("c", "diff");
        write(".hidden", "same");
        std::fs::hard_link(dir.path().join("a"), dir.path().join("a-link")).unwrap();
        let groups = duplicates(&[dir.path().into(), dir.path().into()], 0, false);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].files.len(), 2);
    }

    #[test]
    fn wifi_codes_escape() {
        assert_eq!(wifi_qr("My;Net", "a:b\\"), r"WIFI:T:WPA;S:My\;Net;P:a\:b\\;;");
    }
}
