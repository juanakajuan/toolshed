//! Presentation Mode: one switch for a clean, quiet screen, and everything back afterwards.
//!
//! What the desktop looked like is written down as a script before anything changes. A small
//! watcher runs that script if Toolshed ends without turning the mode off, even in a crash,
//! and the next start of Toolshed runs any script a crashed session left behind.

use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::Awake;
use super::rows::{Act, Action, Loaded, Outcome, Page, Row, Source, Tied, Totals, run};

pub struct Present(Mutex<State>);

struct State {
    awake: bool,
    quiet: bool,
    icons: bool,
    panels: bool,
    on: Option<On>,
}

struct On {
    _awake: Option<Awake>,
    _quiet: Option<Tied>,
    /// The script that puts the desktop back, and the watcher that runs it if we can't.
    back: Option<(PathBuf, Child)>,
}

impl Default for Present {
    fn default() -> Self {
        Self(Mutex::new(State { awake: true, quiet: true, icons: true, panels: true, on: None }))
    }
}

#[derive(Serialize, Deserialize, Default, PartialEq, Debug, Clone)]
struct Desk {
    panels: Vec<Panel>,
    desktops: Vec<Icons>,
}

#[derive(Serialize, Deserialize, PartialEq, Debug, Clone)]
struct Panel {
    id: i64,
    hiding: String,
}

/// The file filter of one desktop. Showing only files with an impossible name hides them all.
#[derive(Serialize, Deserialize, PartialEq, Debug, Clone)]
struct Icons {
    id: i64,
    mode: String,
    pattern: String,
}

const NO_FILE: &str = "/toolshed-presentation-mode/";

const READ: &str = r#"var r = {panels: [], desktops: []};
panels().forEach(function (p) { r.panels.push({id: p.id, hiding: String(p.hiding)}); });
desktops().forEach(function (d) {
    if (d.type != "org.kde.plasma.folder") return;
    d.currentConfigGroup = ["General"];
    r.desktops.push({id: d.id, mode: String(d.readConfig("filterMode", "0")), pattern: String(d.readConfig("filterPattern", "*"))});
});
print(JSON.stringify(r));"#;

/// The script that makes the desktop look like `desk`. Panels and desktops not in it are left alone.
fn write_script(desk: &Desk) -> String {
    let data = serde_json::to_string(desk).expect("plain data");
    format!(
        r#"var want = {data};
panels().forEach(function (p) {{
    want.panels.forEach(function (w) {{ if (w.id == p.id && p.hiding != w.hiding) p.hiding = w.hiding; }});
}});
desktops().forEach(function (d) {{
    want.desktops.forEach(function (w) {{
        if (w.id != d.id) return;
        d.currentConfigGroup = ["General"];
        d.writeConfig("filterPattern", w.pattern);
        d.writeConfig("filterMode", w.mode);
        d.reloadConfig();
    }});
}});"#
    )
}

const CALL: [&str; 8] = ["--user", "--json=short", "call", "org.kde.plasmashell", "/PlasmaShell", "org.kde.PlasmaShell", "evaluateScript", "s"];

fn plasma(script: &str) -> Result<String> {
    let mut args = CALL.to_vec();
    args.push(script);
    let reply: Value = serde_json::from_str(&run("busctl", &args).context("the Plasma desktop did not answer")?)?;
    Ok(reply["data"][0].as_str().unwrap_or_default().to_string())
}

fn read_desk() -> Result<Desk> {
    let text = plasma(READ)?;
    serde_json::from_str(text.trim()).map_err(|_| anyhow!("the Plasma desktop gave an unexpected answer: {}", text.trim()))
}

fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

fn folder() -> Result<PathBuf> {
    Ok(dirs::state_dir().context("no folder for state")?.join("toolshed"))
}

fn desktop_is(name: &str) -> bool {
    std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|desktop| desktop.split(':').any(|part| part.eq_ignore_ascii_case(name)))
}

/// Writes the way back to disk and leaves a watcher behind.
fn prepare(commands: &[String]) -> Result<(PathBuf, Child)> {
    let folder = folder()?;
    std::fs::create_dir_all(&folder)?;
    let me = std::process::id();
    let path = folder.join(format!("presentation-{me}.sh"));
    let file = std::fs::File::create(&path)?;
    std::io::Write::write_all(&mut &file, format!("{}\n", commands.join(" && ")).as_bytes())?;
    file.sync_all()?;
    let script = "while kill -0 \"$1\" 2>/dev/null; do sleep 1; done; [ -f \"$2\" ] && sh \"$2\" && rm -f \"$2\"";
    let mut watcher = Command::new("sh");
    // Its own group, so closing a terminal does not take it along.
    watcher.args(["-c", script, "sh", &me.to_string()]).arg(&path).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).process_group(0);
    Ok((path, watcher.spawn()?))
}

fn put_back(path: &Path) -> Result<()> {
    if !path.exists() {
        return Ok(());
    }
    run("sh", &[&path.to_string_lossy()]).context("The desktop could not be put back. Toolshed tries again the next time it starts")?;
    std::fs::remove_file(path)?;
    Ok(())
}

/// Puts back what a crashed session left hidden. Called when Toolshed starts.
pub fn recover() {
    let Ok(folder) = folder() else { return };
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(pid) = name.strip_prefix("presentation-").and_then(|name| name.strip_suffix(".sh")) else { continue };
        let running = std::fs::read_to_string(format!("/proc/{pid}/comm")).is_ok_and(|comm| comm.trim() == "toolshed");
        if !running && let Err(err) = put_back(&entry.path()) {
            eprintln!("toolshed: {err:#}");
        }
    }
}

impl State {
    fn start(&mut self) -> Result<Vec<String>> {
        let (mut back, mut now, mut skipped) = (Vec::new(), None, Vec::new());
        if self.icons || self.panels {
            if desktop_is("KDE") {
                let before = read_desk()?;
                let (mut old, mut new) = (before.clone(), before);
                if self.panels {
                    new.panels.iter_mut().for_each(|panel| panel.hiding = "autohide".into());
                } else {
                    old.panels.clear();
                    new.panels.clear();
                }
                if self.icons {
                    new.desktops.iter_mut().for_each(|icons| (icons.mode, icons.pattern) = ("1".into(), NO_FILE.into()));
                } else {
                    old.desktops.clear();
                    new.desktops.clear();
                }
                let args: Vec<String> = CALL.iter().map(|arg| arg.to_string()).chain([write_script(&old)]).map(|arg| quote(&arg)).collect();
                back.push(format!("busctl {} >/dev/null", args.join(" ")));
                now = Some(new);
            } else {
                skipped.push("Icons and panels can only be hidden on KDE Plasma.".to_string());
            }
        }
        let gnome = self.quiet && desktop_is("GNOME");
        if gnome {
            let was = run("gsettings", &["get", "org.gnome.desktop.notifications", "show-banners"])?;
            back.push(format!("gsettings set org.gnome.desktop.notifications show-banners {}", if was.trim() == "false" { "false" } else { "true" }));
        }

        // From here on, dropping `on` or losing the process undoes everything.
        let mut on = On { _awake: None, _quiet: None, back: None };
        if !back.is_empty() {
            on.back = Some(prepare(&back)?);
        }
        let done = (|| {
            if let Some(new) = &now {
                plasma(&write_script(new))?;
                let after = read_desk()?;
                if !new.panels.iter().all(|panel| after.panels.contains(panel)) || !new.desktops.iter().all(|icons| after.desktops.contains(icons)) {
                    bail!("The desktop did not accept the change");
                }
            }
            if gnome {
                run("gsettings", &["set", "org.gnome.desktop.notifications", "show-banners", "false"])?;
            } else if self.quiet {
                if desktop_is("KDE") {
                    let mut hold = Tied::start("kde-inhibit", &["--notifications", "sleep", "infinity"])?;
                    std::thread::sleep(Duration::from_millis(300));
                    if !hold.running() {
                        bail!("Notifications could not be silenced");
                    }
                    on._quiet = Some(hold);
                } else {
                    skipped.push("Notifications can only be silenced on KDE Plasma and GNOME.".into());
                }
            }
            if self.awake {
                on._awake = Some(Awake::start(true)?);
            }
            Ok(())
        })();
        if let Err(err) = done {
            finish(on)?;
            return Err(err);
        }
        self.on = Some(on);
        Ok(skipped)
    }
}

fn finish(mut on: On) -> Result<()> {
    if let Some((path, mut watcher)) = on.back.take() {
        put_back(&path)?;
        let _ = watcher.kill();
        let _ = watcher.wait();
    }
    Ok(())
}

impl Source for Present {
    fn page(&self) -> Page {
        Page {
            about_title: "Before you share your screen",
            about: "Everything goes back to how it was when you turn it off or close Toolshed, and after a crash too. Hidden panels slide in when you touch their edge of the screen. Notifications are not lost: they wait in the notification list. Choose what the switch does while it is off or on.",
            empty: ("presentation", "Nothing to set up", ""),
            busy: "One moment…",
            search: None,
            choose: None,
        }
    }

    fn load(&self) -> Result<Loaded> {
        let state = self.0.lock().unwrap();
        let on = state.on.is_some();
        let rows = vec![
            Row::new("icons", "eye-off", "Hide Desktop Icons", "The files stay in your Desktop folder.").switch(state.icons),
            Row::new("panels", "panel-bottom", "Hide Panels", "Panels move out of the way until you touch the edge.").switch(state.panels),
            Row::new("quiet", "bell-off", "Silence Notifications", "No pop-ups with private messages.").switch(state.quiet),
            Row::new("awake", "coffee", "Stay Awake", "The screen doesn’t dim, lock or sleep.").switch(state.awake),
        ];
        let any = state.icons || state.panels || state.quiet || state.awake;
        let action = if on { Action::new("stop", "Turn Off") } else { Action::new("start", "Turn On").main().enabled(any) };
        let totals = Totals {
            title: "Presentation Mode".into(),
            number: if on { "On" } else { "Off" }.into(),
            unit: String::new(),
            note: if on { "Turn it off here when you are done." } else { "Your desktop is as usual." }.into(),
            actions: vec![action],
        };
        Ok(Loaded { rows, totals, ..Loaded::default() })
    }

    fn act(&self, row: &str, act: Act) -> Result<Outcome> {
        let mut state = self.0.lock().unwrap();
        let mut restart = false;
        match act {
            Act::Switch(on) => {
                match row {
                    "icons" => state.icons = on,
                    "panels" => state.panels = on,
                    "quiet" => state.quiet = on,
                    _ => state.awake = on,
                }
                restart = state.on.is_some();
            }
            Act::Press("start") => restart = true,
            _ => {}
        }
        let was_on = state.on.is_some();
        if let Some(on) = state.on.take_if(|_| restart || matches!(act, Act::Press("stop"))) {
            finish(on)?;
        }
        if restart {
            let skipped = state.start()?;
            if !skipped.is_empty() {
                return Ok(Outcome::Done(skipped.join(" ")));
            }
            return Ok(if was_on { Outcome::Quiet } else { Outcome::Done("Presentation Mode is on".into()) });
        }
        Ok(if was_on && state.on.is_none() { Outcome::Done("Everything is back as it was".into()) } else { Outcome::Quiet })
    }
}
