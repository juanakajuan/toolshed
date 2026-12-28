//! Display Control: brightness, contrast, volume and input of external monitors over the cable.

use std::collections::HashMap;
use std::sync::Mutex;

use anyhow::{Context, Result, bail};

use super::rows::{Act, Control, Loaded, Outcome, Page, Row, Source, run};

#[derive(Default)]
pub struct Monitors {
    /// Monitors only answer one question at a time.
    line: Mutex<()>,
    /// The inputs each monitor has. Asking takes seconds, so it is asked once.
    inputs: Mutex<HashMap<String, Vec<(u8, String)>>>,
}

#[derive(Debug, PartialEq)]
struct Monitor {
    bus: String,
    name: String,
}

const BRIGHTNESS: &str = "10";
const CONTRAST: &str = "12";
const INPUT: &str = "60";
const VOLUME: &str = "62";

fn monitors(list: &str) -> Vec<Monitor> {
    let mut found = Vec::new();
    // Displays that don't answer are listed as invalid, and have no controls.
    for block in list.split("\n\n").filter(|block| block.trim_start().starts_with("Display ")) {
        let get = |key: &str| block.lines().find_map(|line| line.trim().strip_prefix(key)).map(str::trim);
        let Some(bus) = get("I2C bus:").and_then(|bus| bus.strip_prefix("/dev/i2c-")) else { continue };
        let name = get("Monitor:").and_then(|monitor| monitor.split(':').nth(1)).filter(|name| !name.is_empty()).unwrap_or("Monitor");
        found.push(Monitor { bus: bus.into(), name: name.into() });
    }
    found
}

/// Reads `VCP 10 C 50 100` lines into current and highest values.
fn levels(text: &str) -> HashMap<String, (u16, u16)> {
    text.lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let hex = |text: &str| u16::from_str_radix(text.trim_start_matches('x'), 16).ok();
            match fields[..] {
                ["VCP", code, "C", now, max] => Some((code.to_string(), (now.parse().ok()?, max.parse().ok()?))),
                ["VCP", code, "SNC", now] => Some((code.to_string(), (hex(now)?, 0))),
                ["VCP", code, "CNC", _, max, _, now] => Some((code.to_string(), (hex(now)?, hex(max)?))),
                _ => None,
            }
        })
        .collect()
}

fn input_name(code: u8) -> String {
    match code {
        0x01 => "VGA 1".into(),
        0x02 => "VGA 2".into(),
        0x03 => "DVI 1".into(),
        0x04 => "DVI 2".into(),
        0x0f => "DisplayPort 1".into(),
        0x10 => "DisplayPort 2".into(),
        0x11 => "HDMI 1".into(),
        0x12 => "HDMI 2".into(),
        0x1b => "USB-C".into(),
        other => format!("Input {other}"),
    }
}

fn inputs(capabilities: &str) -> Vec<(u8, String)> {
    let mut lines = capabilities.lines().skip_while(|line| !line.trim().starts_with("Feature: 60"));
    lines.next();
    lines
        .skip_while(|line| line.trim().starts_with("Values"))
        .map_while(|line| {
            let (code, _) = line.trim().split_once(':')?;
            let code = u8::from_str_radix(code, 16).ok().filter(|_| code.len() == 2)?;
            Some((code, input_name(code)))
        })
        .collect()
}

impl Source for Monitors {
    fn page(&self) -> Page {
        Page {
            about_title: "The monitor’s own controls",
            about: "This changes the same settings as the buttons on the monitor, over the video cable. Most external monitors understand it once DDC/CI is on in their own menu. TVs, laptop screens and some docks don’t. A monitor keeps the values when you turn it off.",
            empty: ("monitor", "No monitor answered", "Turn on DDC/CI in your monitor’s own menu, then press Refresh. Laptop screens are not covered here."),
            busy: "Asking your monitors…",
            search: None,
            choose: None,
        }
    }

    fn load(&self) -> Result<Loaded> {
        let _line = self.line.lock().unwrap();
        let found = monitors(&run("ddcutil", &["detect", "--terse"])?);
        let mut known = self.inputs.lock().unwrap();
        for monitor in found.iter().filter(|monitor| !known.contains_key(&monitor.bus)).collect::<Vec<_>>() {
            let capabilities = run("ddcutil", &["--bus", &monitor.bus, "capabilities"]).unwrap_or_default();
            let inputs = inputs(&capabilities);
            if !inputs.is_empty() {
                known.insert(monitor.bus.clone(), inputs);
            }
        }
        let mut rows = Vec::new();
        for monitor in &found {
            // Fails when a single value is missing but still prints the others.
            let out = std::process::Command::new("ddcutil").args(["--bus", &monitor.bus, "--terse", "getvcp", BRIGHTNESS, CONTRAST, VOLUME, INPUT]).output()?;
            let levels = levels(&String::from_utf8_lossy(&out.stdout));
            let before = rows.len();
            for (code, icon, title, detail) in [(BRIGHTNESS, "sun", "Brightness", ""), (CONTRAST, "contrast", "Contrast", ""), (VOLUME, "volume-2", "Volume", "For its built-in speakers or headphone jack.")] {
                if let Some((now, max)) = levels.get(code).filter(|(_, max)| *max > 0) {
                    let unit = if *max == 100 { "%" } else { "" };
                    let control = Control::Slider { value: i32::from(*now), min: 0, max: i32::from(*max), step: 1, unit };
                    rows.push(Row::new(format!("{}\t{code}", monitor.bus), icon, title, detail).control(control));
                }
            }
            if let Some((now, _)) = levels.get(INPUT) {
                let now = (*now & 0xff) as u8;
                let mut options = known.get(&monitor.bus).cloned().unwrap_or_default();
                let row = Row::new(format!("{}\t{INPUT}", monitor.bus), "cable", "Input", "");
                if options.is_empty() {
                    rows.push(Row { detail: "This monitor doesn’t say which others it has.".into(), ..row }.value(input_name(now)));
                } else {
                    if !options.iter().any(|(code, _)| *code == now) {
                        options.push((now, input_name(now)));
                    }
                    rows.push(row.control(Control::Choice {
                        options: options.into_iter().map(|(code, name)| (code.to_string(), name)).collect(),
                        current: now.to_string(),
                        confirm: Some("The screen shows {} instead of this computer. To come back, use the monitor’s buttons.".into()),
                    }));
                }
            }
            let twins = found.iter().filter(|other| other.name == monitor.name).count() > 1;
            let section = if twins { format!("{} (bus {})", monitor.name, monitor.bus) } else { monitor.name.clone() };
            for row in &mut rows[before..] {
                row.section = section.clone();
            }
        }
        Ok(Loaded { rows, ..Loaded::default() })
    }

    fn act(&self, row: &str, act: Act) -> Result<Outcome> {
        let (bus, code) = row.split_once('\t').context("unknown setting")?;
        let value = match act {
            Act::Slide(value) => value.to_string(),
            Act::Choose(value) => value,
            _ => bail!("unknown setting"),
        };
        let _line = self.line.lock().unwrap();
        // An input that switches away can't be read back, so it is not checked.
        let args: &[&str] = if code == INPUT { &["--noverify"] } else { &[] };
        let mut all = vec!["--bus", bus];
        all.extend_from_slice(args);
        all.extend(["setvcp", code, &value]);
        run("ddcutil", &all)?;
        Ok(Outcome::Quiet)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_ddcutil() {
        let list = "Display 1\n   I2C bus:          /dev/i2c-6\n   Monitor:          GSM:LG ULTRAFINE:1\n\nInvalid display\n   I2C bus:          /dev/i2c-9\n   Monitor:          X:Y:Z\n\nDisplay 2\n   I2C bus:          /dev/i2c-7\n   Monitor:          AUS:PG32:2\n\n";
        assert_eq!(monitors(list), [Monitor { bus: "6".into(), name: "LG ULTRAFINE".into() }, Monitor { bus: "7".into(), name: "PG32".into() }]);
        let levels = levels("VCP 10 C 40 100\nVCP 60 SNC x0f\nVCP 62 CNC x00 x64 x00 x32\nVCP 12 ERR\n");
        assert_eq!((levels["10"], levels["60"], levels["62"]), ((40, 100), (15, 0), (50, 100)));
        assert_eq!(levels.len(), 3);
        let text = "   Feature: 14 (Select color preset)\n      Values:\n         05: 6500 K\n   Feature: 60 (Input Source)\n      Values:\n         11: HDMI-1\n         0f: DisplayPort-1\n   Feature: D6 (Power mode)\n      Values:\n         01: On\n";
        assert_eq!(inputs(text).iter().map(|(code, _)| *code).collect::<Vec<_>>(), [0x11, 0x0f]);
    }
}
