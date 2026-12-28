//! Uninstall App: pacman and Flatpak apps, with the files they leave in the home folder.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result, anyhow, bail};

use super::desktop;
use super::rows::{Act, Action, Loaded, Outcome, Page, Picture, Plan, PlanItem, Row, Source, Tone, Totals, installed, run, run_admin};
use super::usage;
use crate::format;

#[derive(Default)]
pub struct Uninstall {
    /// Exactly what the last plan said pacman would remove.
    planned: Mutex<Vec<String>>,
}

#[derive(Clone, Default)]
struct Package {
    name: String,
    size: u64,
    needed_by: Vec<String>,
    files: Vec<String>,
}

/// Parts the system can't do without, on top of whatever other packages need.
fn is_core(name: &str) -> bool {
    const EXACT: [&str; 22] = [
        "base", "bash", "glibc", "systemd", "pacman", "sudo", "polkit", "networkmanager", "sddm", "gdm", "plasma-login-manager", "kwin", "konsole", "dolphin", "systemsettings", "mesa", "pipewire", "wireplumber", "flatpak", "grub", "limine", "toolshed",
    ];
    EXACT.contains(&name) || name == "linux" || ["linux-", "plasma-", "gnome-shell", "gnome-session", "nvidia", "xdg-desktop-portal", "qt6-", "kf6"].iter().any(|start| name.starts_with(start))
}

fn size(text: &str) -> u64 {
    let mut parts = text.split_whitespace();
    let number: f64 = parts.next().and_then(|number| number.replace(',', "").parse().ok()).unwrap_or(0.);
    let unit = match parts.next().unwrap_or("B") {
        "KiB" => 1024.,
        "MiB" => 1024. * 1024.,
        "GiB" => 1024. * 1024. * 1024.,
        "kB" | "KB" => 1e3,
        "MB" => 1e6,
        "GB" => 1e9,
        _ => 1.,
    };
    (number * unit) as u64
}

fn packages(info: &str) -> HashMap<String, Package> {
    info.split("\n\n")
        .filter_map(|block| {
            let mut package = Package::default();
            let mut last = "";
            for line in block.lines() {
                let value = match line.split_once(" : ") {
                    Some((key, value)) if !line.starts_with(' ') => {
                        last = key.trim();
                        value
                    }
                    _ => line,
                };
                match last {
                    "Name" => package.name = value.trim().into(),
                    "Installed Size" => package.size = size(value),
                    "Required By" => package.needed_by.extend(value.split_whitespace().filter(|name| *name != "None").map(String::from)),
                    _ => {}
                }
            }
            (!package.name.is_empty()).then(|| (package.name.clone(), package))
        })
        .collect()
}

/// Installed apps by package, with the menu entry that names them.
fn pacman_apps() -> Result<Vec<(Package, desktop::Entry, String)>> {
    // The files of every package, so nothing is run once per app.
    let list = run("pacman", &["-Ql"])?;
    let explicit: HashSet<String> = run("pacman", &["-Qqe"])?.lines().map(String::from).collect();
    let mut files: HashMap<&str, Vec<String>> = HashMap::new();
    for line in list.lines() {
        if let Some((name, path)) = line.split_once(' ')
            && path.starts_with("/usr/share/applications/")
            && path.ends_with(".desktop")
            && explicit.contains(name)
        {
            files.entry(name).or_default().push(path.into());
        }
    }
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let mut args = vec!["-Qi", "--"];
    args.extend(files.keys());
    let mut packages = packages(&run("pacman", &args)?);
    let mut apps = Vec::new();
    for (name, paths) in files {
        let mut shown: Vec<(desktop::Entry, String)> = paths.iter().filter_map(|path| Some((desktop::read(path.as_ref())?, path.clone()))).filter(|(entry, _)| !entry.no_display && !entry.hidden && entry.kind == "Application").collect();
        // The entry named like the package is the app itself. Others are its helpers.
        shown.sort_by_key(|(entry, path)| {
            let stem = Path::new(path).file_stem().unwrap_or_default().to_string_lossy().to_lowercase();
            (!stem.contains(name), entry.name.len())
        });
        if let Some((entry, path)) = shown.into_iter().next() {
            let mut package = packages.remove(name).unwrap_or_default();
            package.name = name.into();
            package.files = paths;
            apps.push((package, entry, path));
        }
    }
    Ok(apps)
}

struct FlatpakApp {
    id: String,
    name: String,
    size: u64,
    user: bool,
}

fn flatpak_apps() -> Result<Vec<FlatpakApp>> {
    let list = run("flatpak", &["list", "--app", "--columns=application,name,size,installation"])?;
    Ok(list
        .lines()
        .filter_map(|line| {
            let mut fields = line.split('\t');
            let id = fields.next()?.trim().to_string();
            Some(FlatpakApp { name: fields.next()?.trim().into(), size: size(&fields.next()?.replace('\u{a0}', " ")), user: fields.next()?.trim() == "user", id })
        })
        .filter(|app| app.id.contains('.'))
        .collect())
}

/// Folders many apps share. A package with one of these names must not claim them.
const SHARED: [&str; 24] = [
    "applications", "autostart", "backgrounds", "cache", "config", "data", "desktop-directories", "fontconfig", "fonts", "gtk-3.0", "gtk-4.0", "icons", "keyrings", "local", "menus", "mime", "plasma", "share", "sounds", "state", "systemd", "themes", "trash", "wallpapers",
];

/// Files named exactly like the app in the places apps keep things.
fn leftovers(home: &Path, places: &[PathBuf], names: &HashSet<String>, others: &HashSet<String>) -> Vec<PathBuf> {
    let usable = |name: &str| name.len() > 2 && !SHARED.contains(&name) && !others.contains(name);
    let mut found = Vec::new();
    for place in places {
        for entry in std::fs::read_dir(place).into_iter().flatten().flatten() {
            let file = entry.file_name().to_string_lossy().to_lowercase();
            let plain = ["rc", ".conf", ".ini", ".json", ".toml", ".yaml"].iter().find_map(|end| file.strip_suffix(end)).unwrap_or(&file);
            let folder = entry.file_type().is_ok_and(|kind| kind.is_dir());
            if (names.contains(&file) && usable(&file)) || (!folder && names.contains(plain) && usable(plain)) {
                found.push(entry.path());
            }
        }
    }
    // Older apps keep a hidden folder right in the home folder.
    for name in names.iter().filter(|name| usable(name)) {
        let path = home.join(format!(".{name}"));
        if !["ssh", "gnupg", "config", "local", "cache", "var", "mozilla", "pki"].contains(&name.as_str()) && path.symlink_metadata().is_ok() {
            found.push(path);
        }
    }
    found.sort();
    found.dedup();
    found
}

fn places() -> Vec<PathBuf> {
    [dirs::config_dir(), dirs::cache_dir(), dirs::data_dir(), dirs::state_dir()].into_iter().flatten().collect()
}

/// The package name without its packaging suffix, such as "claude" for claude-desktop.
fn bare(package: &str) -> Option<String> {
    ["-bin", "-git", "-desktop", "-stable-bin", "-appimage"].iter().find_map(|end| package.strip_suffix(end)).map(str::to_lowercase)
}

/// Whether a leftover could belong to a different program with a similar name, such as the
/// command-line tool next to a desktop app. Those start unchecked.
fn is_doubtful(path: &Path, home: &Path, package: &str) -> bool {
    path.parent() == Some(home) || bare(package).is_some_and(|bare| format::file_name(path).to_lowercase().starts_with(&bare) && !format::file_name(path).to_lowercase().starts_with(&package.to_lowercase()))
}

fn names(package: &str, entry: &desktop::Entry, file: &str) -> HashSet<String> {
    let stem = Path::new(file).file_stem().map(|stem| stem.to_string_lossy().to_lowercase());
    [Some(package.to_lowercase()), bare(package), stem, Some(entry.wm_class.to_lowercase())].into_iter().flatten().filter(|name| !name.is_empty() && !name.contains('/')).collect()
}

fn leftover_items(paths: Vec<PathBuf>, doubtful: impl Fn(&Path) -> bool) -> Vec<PlanItem> {
    paths
        .into_iter()
        .map(|path| {
            let doubt = doubtful(&path);
            let detail = if doubt { "May belong to another program with this name. Check first" } else { "Goes to the Trash" };
            PlanItem { id: format!("file:{}", path.display()), title: format::tilde(&path), detail: detail.into(), size: usage(&path).0, on: !doubt, fixed: false }
        })
        .collect()
}

/// Everything pacman would remove, by its own account.
fn removal(name: &str) -> Result<Vec<String>> {
    let list = run("pacman", &["-Rs", "--print", "--print-format", "%n", "--", name]).map_err(|err| anyhow!("{name} can’t be removed. {err}"))?;
    let mut names: Vec<String> = list.lines().map(str::trim).filter(|line| !line.is_empty()).map(String::from).collect();
    names.sort();
    Ok(names)
}

impl Uninstall {
    fn plan_package(&self, name: &str) -> Result<Plan> {
        let apps = pacman_apps()?;
        let (package, entry, file) = apps.iter().find(|(package, _, _)| package.name == name).context("That app is no longer installed")?;
        if is_core(name) {
            bail!("{name} is part of the system, so it stays");
        }
        if !package.needed_by.is_empty() {
            bail!("{} is needed by {}", package.name, package.needed_by.join(", "));
        }
        let going = removal(name)?;
        if let Some(core) = going.iter().find(|name| is_core(name)) {
            bail!("Removing {name} would take {core} with it, so it stays");
        }
        *self.planned.lock().unwrap() = going.clone();
        let mut args = vec!["-Qi", "--"];
        args.extend(going.iter().map(String::as_str));
        let sizes = packages(&run("pacman", &args)?);
        let mut items: Vec<PlanItem> = going
            .iter()
            .map(|each| PlanItem {
                id: format!("package:{each}"),
                title: each.clone(),
                detail: if each == name { "The app".into() } else { "Only installed for this app, and nothing else needs it".into() },
                size: sizes.get(each).map_or(0, |package| package.size),
                on: true,
                fixed: true,
            })
            .collect();
        items.sort_by_key(|item| item.title != name);
        let others: HashSet<String> = apps.iter().filter(|(other, _, _)| other.name != name).flat_map(|(other, entry, file)| names(&other.name, entry, file)).collect();
        let home = dirs::home_dir().unwrap_or_default();
        items.splice(1..1, leftover_items(leftovers(&home, &places(), &names(name, entry, file), &others), |path| is_doubtful(path, &home, name)));
        Ok(Plan {
            row: format!("package:{name}"),
            title: format!("Uninstall {}?", entry.name),
            note: "Your password is asked for once. Files in your home folder that carry the app’s name are listed too. They go to the Trash, so you can put them back. Uncheck any you want to keep.".into(),
            items,
            confirm: "Uninstall".into(),
        })
    }

    fn plan_flatpak(id: &str) -> Result<Plan> {
        let app = flatpak_apps()?.into_iter().find(|app| app.id == id).context("That app is no longer installed")?;
        let mut items = vec![PlanItem { id: format!("flatpak:{id}"), title: app.name.clone(), detail: "The app".into(), size: app.size, on: true, fixed: true }];
        let data = dirs::home_dir().unwrap_or_default().join(".var/app").join(id);
        let note = if data.is_dir() {
            items.extend(leftover_items(vec![data], |_| false));
            "The app’s own folder holds its settings and data. It goes to the Trash, so you can put it back. Uncheck it to keep it."
        } else {
            "It has no settings or data in your home folder."
        };
        Ok(Plan {
            row: format!("flatpak:{id}"),
            title: format!("Uninstall {}?", app.name),
            note: note.into(),
            items,
            confirm: "Uninstall".into(),
        })
    }

    fn remove(&self, kind: &str, name: &str, chosen: &[String]) -> Result<Outcome> {
        if kind == "package" {
            let going = removal(name)?;
            if going != *self.planned.lock().unwrap() {
                bail!("What would be removed has changed since you looked. Nothing was removed. Try again.");
            }
            run_admin("pacman", &["-Rns", "--noconfirm", "--", name])?;
            if run("pacman", &["-Q", "--", name]).is_ok() {
                bail!("{name} is still installed");
            }
        } else {
            let app = flatpak_apps()?.into_iter().find(|app| app.id == name).context("That app is no longer installed")?;
            run("flatpak", &["uninstall", "--noninteractive", if app.user { "--user" } else { "--system" }, "--app", name])?;
        }
        let home = dirs::home_dir().context("no home folder")?;
        let (mut moved, mut problem) = (0, None);
        for path in chosen.iter().filter_map(|item| item.strip_prefix("file:")).map(PathBuf::from) {
            if !path.starts_with(&home) || path == home {
                continue;
            }
            match trash::delete(&path) {
                Ok(()) => moved += 1,
                Err(err) => problem = Some(format!("{}: {err}", format::tilde(&path))),
            }
        }
        match problem {
            Some(problem) => bail!("The app is gone, but some of its files could not be moved. {problem}"),
            None if moved > 0 => Ok(Outcome::Done(format!("Uninstalled. {} moved to the Trash.", format::count(moved, "leftover")))),
            None => Ok(Outcome::Done("Uninstalled".into())),
        }
    }
}

impl Source for Uninstall {
    fn page(&self) -> Page {
        Page {
            about_title: "What gets removed",
            about: "Pick an app and you see everything that would go before anything happens: the app, packages only it used, and files in your home folder with exactly its name. Files other apps use are never matched on purpose, so a few leftovers can stay. Apps the system needs can’t be picked.",
            empty: ("package-x", "No apps found", "This lists apps installed with pacman and Flatpak."),
            busy: "Looking…",
            search: Some("Search apps"),
            choose: None,
        }
    }

    fn load(&self) -> Result<Loaded> {
        let (packages, flatpaks) = std::thread::scope(|scope| {
            let packages = scope.spawn(|| if installed("pacman") { pacman_apps() } else { Ok(Vec::new()) });
            let flatpaks = scope.spawn(|| if installed("flatpak") { flatpak_apps() } else { Ok(Vec::new()) });
            (packages.join().unwrap_or_else(|_| Err(anyhow!("pacman could not be read"))), flatpaks.join().unwrap_or_else(|_| Err(anyhow!("Flatpak could not be read"))))
        });
        let mut problems = Vec::new();
        let mut apps: Vec<(u64, Row)> = Vec::new();
        match packages {
            Ok(packages) => {
                for (package, entry, _) in packages {
                    let mut row = Row::new(format!("package:{}", package.name), "package", entry.name.clone(), format!("{} · pacman", package.name)).value(format::size(package.size));
                    row.picture = desktop::icon(&entry.icon).map(Picture::File);
                    row = if is_core(&package.name) {
                        row.badge("Part of the system", Tone::Quiet)
                    } else if !package.needed_by.is_empty() {
                        row.detail = format!("{} · needed by {}", package.name, package.needed_by.join(", "));
                        row.badge("Needed", Tone::Quiet)
                    } else {
                        row.action(Action::new("plan", "Uninstall…"))
                    };
                    apps.push((package.size, row));
                }
            }
            Err(err) => problems.push(format!("{err:#}")),
        }
        match flatpaks {
            Ok(flatpaks) => {
                for app in flatpaks {
                    let mut row = Row::new(format!("flatpak:{}", app.id), "box", app.name, format!("{} · Flatpak", app.id)).value(format::size(app.size)).action(Action::new("plan", "Uninstall…"));
                    row.picture = desktop::icon(&app.id).map(Picture::File);
                    apps.push((app.size, row));
                }
            }
            Err(err) => problems.push(format!("{err:#}")),
        }
        if apps.is_empty() && !problems.is_empty() {
            bail!("{}", problems.join(" "));
        }
        apps.sort_by_key(|(size, row)| (std::cmp::Reverse(*size), row.title.to_lowercase()));
        let (number, unit) = format::size_parts(apps.iter().map(|(size, _)| size).sum());
        let note = if problems.is_empty() { format!("Used by {}, without their data.", format::count(apps.len(), "app")) } else { problems.join(" ") };
        Ok(Loaded { rows: apps.into_iter().map(|(_, row)| row).collect(), totals: Totals { title: "Apps".into(), number, unit: unit.into(), note, actions: Vec::new() }, ..Loaded::default() })
    }

    fn act(&self, row: &str, act: Act) -> Result<Outcome> {
        let (kind, name) = row.split_once(':').context("unknown app")?;
        match act {
            Act::Press("plan") => Ok(Outcome::Plan(if kind == "package" { self.plan_package(name)? } else { Self::plan_flatpak(name)? })),
            Act::Confirm(chosen) => self.remove(kind, name, &chosen),
            _ => Ok(Outcome::Quiet),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leftovers_match_whole_names_only() {
        let home = tempfile::tempdir().unwrap();
        let config = home.path().join(".config");
        for name in ["krita", "Krita", "kritadisplay", "fonts", "code", "krita-extra"] {
            std::fs::create_dir_all(config.join(name)).unwrap();
        }
        std::fs::write(config.join("kritarc"), "").unwrap();
        std::fs::create_dir(home.path().join(".krita")).unwrap();
        std::fs::create_dir(home.path().join(".ssh")).unwrap();
        let set = |names: &[&str]| names.iter().map(|name| name.to_string()).collect::<HashSet<_>>();
        let found = leftovers(home.path(), std::slice::from_ref(&config), &set(&["krita", "fonts", "code", "ssh"]), &set(&["code"]));
        let names: Vec<String> = found.iter().map(|path| format::file_name(path)).collect();
        assert_eq!(names, ["Krita", "krita", "kritarc", ".krita"]);
    }

    #[test]
    fn similar_names_start_unchecked() {
        let home = Path::new("/home/me");
        for path in ["/home/me/.claude", "/home/me/.cache/claude", "/home/me/.config/Claude"] {
            assert!(is_doubtful(path.as_ref(), home, "claude-desktop"), "{path}");
        }
        assert!(!is_doubtful("/home/me/.config/claude-desktop".as_ref(), home, "claude-desktop"));
        assert!(!is_doubtful("/home/me/.config/gimp".as_ref(), home, "gimp"));
    }

    #[test]
    fn reads_package_details() {
        let info = "Name            : gimp\nInstalled Size  : 131.50 MiB\nRequired By     : gimp-plugin-gmic  other\n                  third\nOptional For    : None\n\nName            : vlc\nRequired By     : None\nInstalled Size  : 2.00 KiB\n";
        let packages = packages(info);
        assert_eq!(packages["gimp"].needed_by, ["gimp-plugin-gmic", "other", "third"]);
        assert_eq!(packages["gimp"].size, 137_887_744);
        assert!(packages["vlc"].needed_by.is_empty());
        assert_eq!(packages["vlc"].size, 2048);
    }
}
