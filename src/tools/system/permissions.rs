//! Reset Permissions: what Flatpak apps were allowed to do, and how to take it back.

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail};

use super::desktop;
use super::rows::{Act, Action, Loaded, Outcome, Page, Picture, Row, Source, Tone, Totals, run};
use crate::format;

pub struct Permissions;

/// One line of the permission store: table, item, app and answer.
#[derive(Debug, PartialEq)]
struct Grant {
    table: String,
    item: String,
    app: String,
    answer: String,
}

fn grants(list: &str) -> Vec<Grant> {
    list.lines()
        .filter_map(|line| {
            let mut fields = line.split('\t').map(str::trim);
            let grant = Grant { table: fields.next()?.into(), item: fields.next()?.into(), app: fields.next()?.into(), answer: fields.next().unwrap_or_default().into() };
            (!grant.app.is_empty() && grant.table != "desktop-used-apps").then_some(grant)
        })
        .collect()
}

/// The name people know a permission by, and its icon.
fn kind(grant: &Grant) -> (&'static str, &'static str) {
    match (grant.table.as_str(), grant.item.as_str()) {
        ("devices", "camera") => ("Camera", "camera"),
        ("devices", "microphone") => ("Microphone", "mic"),
        ("devices", "speakers") => ("Speakers", "volume-2"),
        ("devices", _) => ("Devices", "usb"),
        ("screenshot", _) => ("Screenshots", "scan"),
        ("screencast", _) => ("Remembered Screen Sharing", "screen-share"),
        ("remote-desktop", _) => ("Remote Control", "mouse"),
        ("background", _) => ("Run in the Background", "moon"),
        ("location", _) => ("Location", "map-pin"),
        ("notifications", _) => ("Notifications", "message-square"),
        ("documents", _) => ("Files You Opened With It", "file-text"),
        ("wallpaper", _) => ("Set the Wallpaper", "image"),
        ("inhibit", _) => ("Keep the Computer Awake", "coffee"),
        _ => ("Other", "shield"),
    }
}

fn answer(raw: &str) -> Option<(&'static str, Tone)> {
    let first = raw.split([',', ' ']).next().unwrap_or_default();
    match first {
        "yes" => Some(("Allowed", Tone::Good)),
        "no" => Some(("Not allowed", Tone::Bad)),
        "ask" => Some(("Asks", Tone::Quiet)),
        _ => None,
    }
}

fn overrides() -> std::path::PathBuf {
    dirs::data_dir().unwrap_or_default().join("flatpak/overrides")
}

impl Source for Permissions {
    fn page(&self) -> Page {
        Page {
            about_title: "What reset does",
            about: "Apps that ask before using the camera, the screen or your location remember your answer. Reset forgets it, so the app asks again. Changed App Limits are set by you or a tool like Flatseal, and reset puts back what the app came with. Close an app and open it again to be sure. Apps from pacman are not limited this way, so most don’t show up here.",
            empty: ("shield", "Nothing to reset", "No app has been given or refused a permission yet."),
            busy: "Reading…",
            search: Some("Search apps"),
            choose: None,
        }
    }

    fn load(&self) -> Result<Loaded> {
        let grants = grants(&run("flatpak", &["permissions"])?);
        let mut apps: BTreeMap<String, Vec<Grant>> = BTreeMap::new();
        for grant in grants {
            apps.entry(grant.app.clone()).or_default().push(grant);
        }
        let mut changed: BTreeMap<String, String> = BTreeMap::new();
        for entry in std::fs::read_dir(overrides()).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let text = std::fs::read_to_string(entry.path()).unwrap_or_default();
            let lines: Vec<&str> = text.lines().map(str::trim).filter(|line| line.contains('=')).collect();
            if name != "global" && !lines.is_empty() {
                apps.entry(name.clone()).or_default();
                changed.insert(name, lines.join(", "));
            }
        }
        let names: BTreeMap<String, String> = run("flatpak", &["list", "--app", "--columns=application,name"])
            .unwrap_or_default()
            .lines()
            .filter_map(|line| line.split_once('\t'))
            .map(|(id, name)| (id.trim().to_string(), name.trim().to_string()))
            .collect();

        let mut listed: Vec<(String, String, Vec<Grant>)> = apps.into_iter().map(|(app, grants)| (names.get(&app).cloned().unwrap_or_else(|| app.clone()), app, grants)).collect();
        listed.sort_by_key(|(name, _, _)| name.to_lowercase());
        let count = listed.len();
        let mut rows = Vec::new();
        for (name, app, grants) in listed {
            let detail = match (name == app, names.contains_key(&app)) {
                (true, _) => String::new(),
                (_, true) => app.clone(),
                _ => format!("{app} · not installed any more"),
            };
            let mut head = Row::new(format!("app\t{app}"), "app-window", name.clone(), detail).section(name.clone()).action(Action::new("all", "Reset All").confirm(format!("{name} forgets every answer and changed limit, and asks again.")));
            head.picture = desktop::icon(&app).map(Picture::File);
            rows.push(head);
            let mut kinds: BTreeMap<&str, (&'static str, Vec<&Grant>)> = BTreeMap::new();
            for grant in &grants {
                let (title, icon) = kind(grant);
                kinds.entry(title).or_insert((icon, Vec::new())).1.push(grant);
            }
            for (title, (icon, grants)) in kinds {
                let detail = match grants[0].table.as_str() {
                    "documents" => format!("It can still reach {}.", format::count(grants.len(), "file")),
                    "screencast" | "remote-desktop" => "It can start again without asking which screen.".into(),
                    _ => String::new(),
                };
                let mut row = Row::new(format!("kind\t{app}\t{title}"), icon, title, detail).section(name.clone()).indent();
                row.badge = answer(&grants[0].answer).map(|(text, tone)| (text.to_string(), tone));
                rows.push(row.action(Action::new("reset", "Reset")));
            }
            if let Some(lines) = changed.get(&app) {
                rows.push(Row::new(format!("limits\t{app}"), "sliders-horizontal", "Changed App Limits", lines.clone()).section(name).indent().action(Action::new("reset", "Reset").confirm("Puts back the limits the app came with.")));
            }
        }
        let totals = Totals { title: "Apps with answers".into(), number: count.to_string(), unit: if count == 1 { "app" } else { "apps" }.into(), note: "Resetting never deletes an app’s files.".into(), actions: Vec::new() };
        Ok(Loaded { rows, totals, ..Loaded::default() })
    }

    fn act(&self, row: &str, _: Act) -> Result<Outcome> {
        let mut parts = row.split('\t');
        let (what, app) = (parts.next().unwrap_or_default(), parts.next().context("unknown app")?);
        if app.is_empty() || app.starts_with('-') {
            bail!("That app has a name Toolshed can’t handle");
        }
        let title = parts.next();
        let theirs = || Ok::<_, anyhow::Error>(grants(&run("flatpak", &["permissions"])?).into_iter().filter(|grant| grant.app == app && title.is_none_or(|title| kind(grant).0 == title)).collect::<Vec<_>>());
        match what {
            "app" => {
                run("flatpak", &["permission-reset", app])?;
                if overrides().join(app).exists() {
                    run("flatpak", &["override", "--user", "--reset", app])?;
                }
            }
            "limits" => {
                run("flatpak", &["override", "--user", "--reset", app])?;
                return Ok(Outcome::Done("Reset. Close the app and open it again.".into()));
            }
            _ => {
                for grant in theirs()? {
                    run("flatpak", &["permission-remove", &grant.table, &grant.item, app])?;
                }
            }
        }
        if !theirs()?.is_empty() {
            bail!("Flatpak still remembers an answer for this app");
        }
        Ok(Outcome::Done("Reset. The app asks again next time.".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_permission_list() {
        let list = "devices\tcamera\torg.app.One\tyes\t0x00\ndesktop-used-apps\tx-scheme-handler/a\t\tone,2,3\t0x00\ndocuments\tCnF\torg.app.One\tread,write\t(b'/home/a/x', 5)\n";
        let grants = grants(list);
        assert_eq!(grants.len(), 2);
        assert_eq!(kind(&grants[0]).0, "Camera");
        assert_eq!(answer(&grants[0].answer).unwrap().0, "Allowed");
        assert_eq!(answer(&grants[1].answer).map(|(text, _)| text), None);
    }
}
