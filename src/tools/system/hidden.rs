//! Hidden Settings: KDE Plasma settings with no switch in System Settings, or a well hidden one.
//! Every key and default is from the .kcfg files Plasma 6 installs in /usr/share/config.kcfg.

use anyhow::{Context, Result, bail};

use super::rows::{Act, Action, Control, Loaded, Outcome, Page, Row, Source, Tone, run};

pub struct Hidden;

#[derive(Clone, Copy, PartialEq)]
enum After {
    /// KWin reads its settings again when told.
    KWin,
    /// The program watches its file.
    Now,
    Login,
    AppRestart,
}

struct Setting {
    file: &'static str,
    group: &'static str,
    key: &'static str,
    default: &'static str,
    /// Empty for a switch, else pairs of value and label.
    choices: &'static [(&'static str, &'static str)],
    section: &'static str,
    title: &'static str,
    about: &'static str,
    after: After,
}

const SWITCH: &[(&str, &str)] = &[];

#[rustfmt::skip]
static SETTINGS: &[Setting] = &[
    Setting { file: "kwinrc", group: "Windows", key: "BorderlessMaximizedWindows", default: "false", choices: SWITCH, section: "Windows", title: "No Title Bar on Maximized Windows", about: "Gives the space to the app. Drag from the top edge or use Alt+F3 for the window menu.", after: After::KWin },
    Setting { file: "kwinrc", group: "Windows", key: "KillPingTimeout", default: "5000", choices: &[("2000", "2 s"), ("5000", "5 s"), ("15000", "15 s"), ("60000", "1 min")], section: "Windows", title: "Wait for Frozen Apps", about: "How long a closing app may stay silent before Plasma offers to end it.", after: After::KWin },
    Setting { file: "kwinrc", group: "MouseBindings", key: "DoubleClickBorderToMaximize", default: "true", choices: SWITCH, section: "Windows", title: "Double-Click an Edge to Stretch", about: "Double-clicking the edge of a window makes it fill the screen in that direction.", after: After::KWin },
    Setting { file: "kwinrc", group: "Windows", key: "PictureInPictureHomeCorner", default: "BottomRightCorner", choices: &[("TopLeftCorner", "Top Left"), ("TopRightCorner", "Top Right"), ("BottomLeftCorner", "Bottom Left"), ("BottomRightCorner", "Bottom Right")], section: "Windows", title: "Picture-in-Picture Corner", about: "Where small floating videos appear.", after: After::KWin },
    Setting { file: "kwinrc", group: "TabBox", key: "DelayTime", default: "90", choices: &[("0", "None"), ("90", "Short"), ("250", "Medium"), ("500", "Long")], section: "Windows", title: "Alt+Tab Delay", about: "How long to hold Alt+Tab before the list shows. A quick tap switches without it.", after: After::KWin },
    Setting { file: "kwinrc", group: "ScreenEdges", key: "RemainActiveOnFullscreen", default: "false", choices: SWITCH, section: "Windows", title: "Screen Edges in Full Screen", about: "Keeps hot corners and edges working over full-screen apps and games.", after: After::KWin },
    Setting { file: "plasmarc", group: "PlasmaToolTips", key: "Delay", default: "0.7", choices: &[("0.2", "Fast"), ("0.7", "Normal"), ("1.5", "Slow"), ("-1", "Off")], section: "Desktop & Panels", title: "Panel Tooltips", about: "How long to rest on a panel item before its bubble shows.", after: After::Login },
    Setting { file: "plasmarc", group: "OSD", key: "Enabled", default: "true", choices: SWITCH, section: "Desktop & Panels", title: "Volume and Brightness Pop-up", about: "The box in the middle of the screen when you press a volume or brightness key.", after: After::Login },
    Setting { file: "plasmarc", group: "OSD", key: "kbdLayoutChangedEnabled", default: "true", choices: SWITCH, section: "Desktop & Panels", title: "Keyboard Layout Pop-up", about: "Names the new layout when you switch keyboard layouts.", after: After::Login },
    Setting { file: "plasmaparc", group: "General", key: "VolumeStep", default: "5", choices: &[("1", "1%"), ("2", "2%"), ("5", "5%"), ("10", "10%")], section: "Desktop & Panels", title: "Volume Key Step", about: "How much one press of a volume key changes.", after: After::Now },
    Setting { file: "freespacenotifierrc", group: "General", key: "enableNotification", default: "true", choices: SWITCH, section: "Warnings", title: "Low Disk Space Warning", about: "Tells you when your home or system disk is nearly full.", after: After::Now },
    Setting { file: "freespacenotifierrc", group: "General", key: "minimumSpacePercentage", default: "5", choices: &[("1", "1%"), ("2", "2%"), ("5", "5%"), ("10", "10%")], section: "Warnings", title: "Warn When Free Space Is Under", about: "Share of the disk that is still free. On a big disk, 5% can be a lot.", after: After::Now },
    Setting { file: "breezerc", group: "Style", key: "MnemonicsMode", default: "MN_AUTO", choices: &[("MN_NEVER", "Never"), ("MN_AUTO", "With Alt"), ("MN_ALWAYS", "Always")], section: "Breeze Style", title: "Underlined Letters in Menus", about: "The letters you can press with Alt.", after: After::AppRestart },
    Setting { file: "breezerc", group: "Style", key: "WindowDragMode", default: "WD_MINIMAL", choices: &[("WD_NONE", "Title Bar"), ("WD_MINIMAL", "Toolbars Too"), ("WD_FULL", "Any Empty Area")], section: "Breeze Style", title: "Drag Windows By", about: "Where you can grab a window to move it.", after: After::AppRestart },
    Setting { file: "breezerc", group: "Style", key: "ScrollBarAddLineButtons", default: "0", choices: &[("0", "None"), ("1", "One"), ("2", "Two")], section: "Breeze Style", title: "Arrows at the End of Scroll Bars", about: "Small buttons that scroll one line at a time.", after: After::AppRestart },
];

fn id(setting: &Setting) -> String {
    format!("{}/{}/{}", setting.file, setting.group, setting.key)
}

/// The same value can be written in more than one way.
fn plain<'a>(setting: &Setting, value: &'a str) -> &'a str {
    match value.trim() {
        "1" | "yes" | "on" | "True" if setting.choices.is_empty() => "true",
        "0" | "no" | "off" | "False" if setting.choices.is_empty() => "false",
        other => other,
    }
}

fn get(setting: &Setting) -> Result<String> {
    let value = run("kreadconfig6", &["--file", setting.file, "--group", setting.group, "--key", setting.key, "--default", setting.default])?;
    Ok(plain(setting, &value).to_string())
}

fn set(setting: &Setting, value: Option<&str>) -> Result<()> {
    // `--notify` tells programs that watch the file.
    let mut args = vec!["--notify", "--file", setting.file, "--group", setting.group, "--key", setting.key];
    match value {
        Some(value) => {
            if setting.choices.is_empty() {
                args.extend(["--type", "bool"]);
            }
            args.extend(["--", value]);
        }
        None => args.push("--delete"),
    }
    run("kwriteconfig6", &args)?;
    let now = get(setting)?;
    let wanted = value.unwrap_or(setting.default);
    if value.is_some() && now != wanted {
        bail!("The setting did not change. An administrator may have locked it.");
    }
    if setting.after == After::KWin {
        run("busctl", &["--user", "call", "org.kde.KWin", "/KWin", "org.kde.KWin", "reconfigure"]).context("Saved, but the window manager could not be told. It applies the next time you log in")?;
    }
    Ok(())
}

impl Source for Hidden {
    fn page(&self) -> Page {
        Page {
            about_title: "Safe to try",
            about: "These are real KDE Plasma settings that System Settings doesn’t show, or keeps deep inside. They are saved in your own settings only, and Reset removes the change so Plasma uses its default again.",
            empty: ("sliders-horizontal", "Nothing to show", "These settings need KDE Plasma 6."),
            busy: "Reading…",
            search: Some("Search settings"),
            choose: None,
        }
    }

    fn load(&self) -> Result<Loaded> {
        let values = std::thread::scope(|scope| {
            let threads: Vec<_> = SETTINGS.iter().map(|setting| scope.spawn(|| get(setting))).collect();
            threads.into_iter().map(|thread| thread.join().unwrap_or_else(|_| bail!("could not read the settings"))).collect::<Result<Vec<_>>>()
        })?;
        let rows = SETTINGS
            .iter()
            .zip(values)
            .map(|(setting, value)| {
                let when = match setting.after {
                    After::Login => " Applies the next time you log in.",
                    After::AppRestart => " Applies to apps you open from now on.",
                    _ => "",
                };
                let mut row = Row::new(id(setting), "sliders-horizontal", setting.title, format!("{}{when}", setting.about)).section(setting.section);
                if value != setting.default {
                    row = row.badge("Changed", Tone::Info).action(Action::new("reset", "Reset"));
                }
                if setting.choices.is_empty() {
                    row.switch(value == "true")
                } else {
                    let mut options: Vec<(String, String)> = setting.choices.iter().map(|(value, label)| (value.to_string(), label.to_string())).collect();
                    if !options.iter().any(|(option, _)| *option == value) {
                        options.push((value.clone(), format!("Yours ({value})")));
                    }
                    row.control(Control::Choice { options, current: value, confirm: None })
                }
            })
            .collect();
        Ok(Loaded { rows, ..Loaded::default() })
    }

    fn act(&self, row: &str, act: Act) -> Result<Outcome> {
        let setting = SETTINGS.iter().find(|setting| id(setting) == row).context("unknown setting")?;
        match act {
            Act::Switch(on) => set(setting, Some(if on { "true" } else { "false" }))?,
            Act::Choose(value) => set(setting, Some(&value))?,
            _ => set(setting, None)?,
        }
        Ok(match setting.after {
            After::Login => Outcome::Done("Saved. It applies the next time you log in.".into()),
            After::AppRestart => Outcome::Done("Saved. Open an app again to see it.".into()),
            _ => Outcome::Quiet,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Guards against typos and keys Plasma renamed. Skipped where Plasma isn't installed.
    #[test]
    fn every_key_is_in_the_installed_schema() {
        let mut schema = String::new();
        for entry in std::fs::read_dir("/usr/share/config.kcfg").into_iter().flatten().flatten() {
            schema.push_str(&std::fs::read_to_string(entry.path()).unwrap_or_default());
        }
        if !schema.contains("BorderlessMaximizedWindows") {
            return;
        }
        for setting in SETTINGS {
            assert!(schema.contains(&format!("\"{}\"", setting.key)), "{}", setting.key);
            assert!(schema.contains(&format!("\"{}\"", setting.group)), "{}", setting.group);
            for (value, _) in setting.choices.iter().filter(|(value, _)| value.starts_with(|c: char| c.is_ascii_alphabetic())) {
                assert!(schema.contains(&format!("\"{value}\"")), "{value}");
            }
        }
    }
}
