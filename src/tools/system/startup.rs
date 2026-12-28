//! Login & Background Items: autostart entries and systemd user services and timers.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use super::desktop;
use super::rows::{Act, Action, Control, Loaded, Outcome, Page, Picture, Row, Source, Tone, Totals, run};
use crate::format;

pub struct Startup;

/// Marks the copies Toolshed makes to turn off an entry that belongs to the system.
const MARK: &str = "X-Toolshed-Override=true";

/// The desktop itself depends on these.
const CORE: [&str; 8] = ["plasma", "kwin", "pam_kwallet", "polkit", "powerdevil", "gnome-keyring", "pipewire", "wireplumber"];

fn is_core(name: &str) -> bool {
    CORE.iter().any(|core| name.contains(core)) || name.starts_with("xdg-desktop-portal") || name.starts_with("dbus")
}

fn user_dir() -> PathBuf {
    dirs::config_dir().unwrap_or_default().join("autostart")
}

fn system_dir() -> PathBuf {
    std::env::var("XDG_CONFIG_DIRS").ok().and_then(|dirs| dirs.split(':').next().map(PathBuf::from)).filter(|dir| dir.is_absolute()).unwrap_or_else(|| "/etc/xdg".into()).join("autostart")
}

fn user_units() -> PathBuf {
    dirs::config_dir().unwrap_or_default().join("systemd/user")
}

/// The entries in both folders by file name. The user's own file wins.
fn entries(user: &Path, system: &Path) -> BTreeMap<String, PathBuf> {
    let mut found = BTreeMap::new();
    for dir in [system, user] {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if format::extension(&path) == "desktop" {
                found.insert(format::file_name(&path), path);
            }
        }
    }
    found
}

/// The text with `Hidden` set or removed, leaving everything else as it was.
fn with_hidden(text: &str, hidden: bool, mark: bool) -> String {
    let mut out = String::new();
    let mut inside = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            inside = trimmed == "[Desktop Entry]";
        }
        let key = trimmed.split('=').next().unwrap_or_default().trim();
        // GNOME writes its own switch, which has to agree.
        if inside && (key == "Hidden" || key == "X-GNOME-Autostart-enabled" || trimmed == MARK) {
            continue;
        }
        out.push_str(line);
        out.push('\n');
        if trimmed == "[Desktop Entry]" && hidden {
            out.push_str("Hidden=true\n");
            if mark {
                out.push_str(MARK);
                out.push('\n');
            }
        }
    }
    out
}

fn write(path: &Path, text: &str) -> Result<()> {
    let dir = path.parent().context("no folder")?;
    std::fs::create_dir_all(dir)?;
    // Replacing instead of writing through keeps links from changing the file they point to.
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    std::io::Write::write_all(&mut file, text.as_bytes())?;
    if let Ok(meta) = path.metadata() {
        file.as_file().set_permissions(meta.permissions())?;
    } else {
        file.as_file().set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o644))?;
    }
    file.persist(path)?;
    Ok(())
}

fn set_entry(user: &Path, system: &Path, name: &str, on: bool) -> Result<()> {
    let mine = user.join(name);
    let theirs = system.join(name);
    if on {
        let text = std::fs::read_to_string(&mine)?;
        if text.lines().any(|line| line.trim() == MARK) && theirs.exists() {
            std::fs::remove_file(&mine)?;
        } else {
            write(&mine, &with_hidden(&text, false, false))?;
        }
    } else {
        let own = mine.exists();
        let text = std::fs::read_to_string(if own { &mine } else { &theirs })?;
        write(&mine, &with_hidden(&text, true, !own))?;
    }
    Ok(())
}

/// Turns a unit on or off. Units the system turns on for everyone can't be disabled by one
/// user, so those are masked instead.
fn set_unit(name: &str, on: bool) -> Result<()> {
    let state = || std::process::Command::new("systemctl").args(["--user", "is-enabled", "--", name]).output().map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string()).unwrap_or_default();
    let own = user_units().join(name);
    if on {
        if state().starts_with("masked") {
            run("systemctl", &["--user", "unmask", "--", name])?;
        }
        if state() != "enabled" {
            run("systemctl", &["--user", "enable", "--", name])?;
        }
        if state() != "enabled" {
            bail!("{name} could not be turned on");
        }
    } else {
        if own.is_symlink() {
            bail!("{name} is a link to a file elsewhere. Turning it off would remove the link, so it was left alone.");
        }
        run("systemctl", &["--user", "disable", "--", name])?;
        if state() == "enabled" {
            run("systemctl", &["--user", "mask", "--", name])?;
        }
        if state() == "enabled" {
            bail!("{name} is still on");
        }
    }
    Ok(())
}

/// Which package each file came from.
fn owners(paths: &[String]) -> HashMap<String, String> {
    if paths.is_empty() || !super::rows::installed("pacman") {
        return HashMap::new();
    }
    // pacman fails when any one file has no owner but still lists the rest.
    let Ok(out) = std::process::Command::new("pacman").arg("-Qo").args(paths).env("LC_ALL", "C").output() else { return HashMap::new() };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| {
            let (path, owner) = line.split_once(" is owned by ")?;
            Some((path.to_string(), owner.split(' ').next()?.to_string()))
        })
        .collect()
}

#[derive(Deserialize)]
struct UnitFile {
    unit_file: String,
    state: String,
}

struct Unit {
    name: String,
    on: bool,
    about: String,
    path: String,
    running: bool,
}

fn units() -> Result<Vec<Unit>> {
    let json = run("systemctl", &["--user", "list-unit-files", "--type=service,timer", "--state=enabled,disabled,masked", "--no-pager", "-o", "json"])?;
    let files: Vec<UnitFile> = serde_json::from_str(&json).context("systemctl gave an unexpected answer")?;
    // Templates need a name filled in before they mean anything.
    let files: Vec<UnitFile> = files.into_iter().filter(|file| !file.unit_file.contains("@.")).collect();
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let mut args = vec!["--user", "show", "-p", "Id,Description,FragmentPath,ActiveState,Names"];
    args.extend(files.iter().map(|file| file.unit_file.as_str()));
    let shown = run("systemctl", &args)?;
    let facts: Vec<HashMap<&str, &str>> = shown.split("\n\n").map(|block| block.lines().filter_map(|line| line.split_once('=')).collect()).collect();
    Ok(files
        .into_iter()
        .map(|file| {
            let facts = facts.iter().find(|facts| facts.get("Names").is_some_and(|names| names.split(' ').any(|name| name == file.unit_file)));
            let get = |key: &str| facts.and_then(|facts| facts.get(key)).map(|value| value.to_string()).unwrap_or_default();
            Unit { on: file.state == "enabled", about: get("Description"), path: get("FragmentPath"), running: get("ActiveState") == "active", name: file.unit_file }
        })
        .collect())
}

fn origin(path: &str, owners: &HashMap<String, String>) -> String {
    match owners.get(path) {
        Some(package) => format!("From the package {package}"),
        None if dirs::home_dir().is_some_and(|home| Path::new(path).starts_with(home)) => "Added by you or an app".into(),
        None => "Part of the system".into(),
    }
}

const TRASH: &str = "It moves to the Trash and no longer starts. The app itself stays.";

impl Source for Startup {
    fn page(&self) -> Page {
        Page {
            about_title: "What the switch does",
            about: "Off means it no longer starts when you log in. Nothing is deleted, and turning it on puts it back as it was. What runs now keeps running until you log out. Entries marked Desktop belong to the desktop itself, so leave them on unless you know better.",
            empty: ("log-in", "Nothing starts at login", "Apps and services that start when you log in show up here."),
            busy: "Looking…",
            search: Some("Search login items"),
            choose: None,
        }
    }

    fn load(&self) -> Result<Loaded> {
        let (user, system) = (user_dir(), system_dir());
        let entries = entries(&user, &system);
        let mut problem = None;
        let units = units().unwrap_or_else(|err| {
            problem = Some(format!("{err:#}"));
            Vec::new()
        });
        let paths: Vec<String> = entries.values().map(|path| path.to_string_lossy().into_owned()).chain(units.iter().map(|unit| unit.path.clone()).filter(|path| !path.is_empty())).collect();
        let owners = owners(&paths);

        let mut rows = Vec::new();
        let mut on_count = 0;
        for (name, path) in &entries {
            let Some(entry) = desktop::read(path) else { continue };
            let text_path = path.to_string_lossy();
            let mine = path.starts_with(&user);
            let theirs = system.join(name);
            // An override says nothing about where the app is from, so ask about the original.
            let from = if mine && theirs.exists() { "Part of the system, changed by you".into() } else { origin(&text_path, &owners) };
            let on = !entry.hidden && entry.autostart;
            let here = entry.for_this_desktop();
            on_count += usize::from(on && here);
            let what = entry.program().map(|program| format::file_name(program.as_ref())).unwrap_or_default();
            let about = [from, entry.comment.clone(), what].into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" · ");
            let mut row = Row::new(format!("entry:{name}"), "app-window", if entry.name.is_empty() { name.clone() } else { entry.name.clone() }, about).section("Apps That Open at Login");
            row.picture = desktop::icon(&entry.icon).map(Picture::File);
            let core = is_core(&name.to_lowercase());
            if !here {
                row = row.badge("Other desktops only", Tone::Quiet);
            } else if core {
                row = row.badge("Desktop", Tone::Warn);
            }
            if mine && !theirs.exists() {
                row = row.action(Action::new("remove", "Remove").confirm(TRASH));
            }
            rows.push(row.control(Control::Switch { on, confirm_off: core.then(|| "Your desktop may not work properly without this.".into()) }));
        }
        for unit in units {
            on_count += usize::from(unit.on);
            let timer = unit.name.ends_with(".timer");
            let about = [origin(&unit.path, &owners), unit.name.clone()].join(" · ");
            let title = if unit.about.is_empty() { unit.name.clone() } else { unit.about.clone() };
            let mut row = Row::new(format!("unit:{}", unit.name), if timer { "timer" } else { "cog" }, title, about).section(if timer { "Timers" } else { "Background Services" });
            let core = is_core(&unit.name);
            if core {
                row = row.badge("Desktop", Tone::Warn);
            } else if unit.running && !timer {
                row = row.badge("Running", Tone::Good);
            }
            if Path::new(&unit.path).starts_with(user_units()) {
                row = row.action(Action::new("remove", "Remove").confirm(TRASH));
            }
            rows.push(row.control(Control::Switch { on: unit.on, confirm_off: core.then(|| "Your desktop may not work properly without this.".into()) }));
        }
        rows.sort_by_key(|row| {
            let order = ["Apps That Open at Login", "Background Services", "Timers"].iter().position(|name| *name == row.section);
            let on = matches!(row.control, Some(Control::Switch { on: true, .. }));
            // What people added comes first, and what the desktop needs last.
            let rank = match &row.badge {
                Some((text, _)) if text == "Desktop" => 2,
                Some((_, Tone::Quiet)) => 3,
                _ if row.actions.is_empty() => 1,
                _ => 0,
            };
            (order, !on, rank, row.title.to_lowercase())
        });
        let note = problem.map_or("Of everything listed here.".into(), |problem| format!("Services could not be read. {problem}"));
        Ok(Loaded { rows, totals: Totals { title: "Start when you log in".into(), number: on_count.to_string(), unit: "on".into(), note, actions: Vec::new() }, ..Loaded::default() })
    }

    fn act(&self, row: &str, act: Act) -> Result<Outcome> {
        let (kind, name) = row.split_once(':').context("unknown item")?;
        match (kind, act) {
            ("entry", Act::Switch(on)) => {
                set_entry(&user_dir(), &system_dir(), name, on)?;
                Ok(Outcome::Done(if on { "It opens the next time you log in" } else { "It no longer opens when you log in" }.into()))
            }
            ("unit", Act::Switch(on)) => {
                set_unit(name, on)?;
                Ok(Outcome::Done(if on { "It starts the next time you log in" } else { "It no longer starts when you log in" }.into()))
            }
            ("entry", Act::Press("remove")) => {
                let path = user_dir().join(name);
                trash::delete(&path)?;
                Ok(Outcome::Done(format!("{name} moved to the Trash")))
            }
            ("unit", Act::Press("remove")) => {
                let path = user_units().join(name);
                if !path.is_file() {
                    bail!("{name} is not one of your own files");
                }
                run("systemctl", &["--user", "disable", "--", name])?;
                trash::delete(&path)?;
                run("systemctl", &["--user", "daemon-reload"])?;
                Ok(Outcome::Done(format!("{name} moved to the Trash")))
            }
            _ => Ok(Outcome::Quiet),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turning_off_and_on_puts_everything_back() {
        let dir = tempfile::tempdir().unwrap();
        let (user, system) = (dir.path().join("user"), dir.path().join("system"));
        std::fs::create_dir_all(&system).unwrap();
        std::fs::create_dir_all(&user).unwrap();
        let text = "# mine\n[Desktop Entry]\nName=A\nExec=a\n\n[Desktop Action x]\nHidden=keep\n";
        std::fs::write(system.join("sys.desktop"), text).unwrap();
        std::fs::write(dir.path().join("target.desktop"), text).unwrap();
        std::os::unix::fs::symlink(dir.path().join("target.desktop"), user.join("own.desktop")).unwrap();

        set_entry(&user, &system, "sys.desktop", false).unwrap();
        assert!(desktop::read(&entries(&user, &system)["sys.desktop"]).unwrap().hidden);
        set_entry(&user, &system, "sys.desktop", true).unwrap();
        assert!(!user.join("sys.desktop").exists());

        set_entry(&user, &system, "own.desktop", false).unwrap();
        assert!(desktop::read(&user.join("own.desktop")).unwrap().hidden);
        assert_eq!(std::fs::read_to_string(dir.path().join("target.desktop")).unwrap(), text);
        set_entry(&user, &system, "own.desktop", true).unwrap();
        assert_eq!(std::fs::read_to_string(user.join("own.desktop")).unwrap(), text);
    }
}
