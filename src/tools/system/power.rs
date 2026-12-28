//! Battery Health: what UPower knows about batteries, chargers and wireless devices.

use std::collections::HashMap;

use anyhow::Result;

use super::rows::{Act, Loaded, Outcome, Page, Row, Source, Tone, Totals, run};

pub struct Battery;

#[derive(Default)]
struct Device {
    path: String,
    kind: String,
    fields: HashMap<String, String>,
}

impl Device {
    fn get(&self, key: &str) -> Option<&str> {
        self.fields.get(key).map(String::as_str).filter(|value| !value.is_empty())
    }

    fn number(&self, key: &str) -> Option<f64> {
        self.get(key)?.split_whitespace().next()?.trim_end_matches('%').parse().ok()
    }
}

fn devices(dump: &str) -> Vec<Device> {
    let mut devices: Vec<Device> = Vec::new();
    for line in dump.lines() {
        if let Some(path) = line.strip_prefix("Device: ") {
            devices.push(Device { path: path.trim().into(), ..Device::default() });
            continue;
        }
        if line.starts_with("Daemon:") {
            break;
        }
        let Some(device) = devices.last_mut() else { continue };
        match line.split_once(':') {
            Some((key, value)) => {
                device.fields.insert(key.trim().into(), value.trim().into());
            }
            None if line.starts_with("  ") && !line.trim().is_empty() && !line.starts_with("    ") => device.kind = line.trim().into(),
            None => {}
        }
    }
    // The display device repeats the others as one.
    devices.retain(|device| !device.path.ends_with("/DisplayDevice"));
    devices
}

fn state(raw: &str) -> &str {
    match raw {
        "charging" => "Charging",
        "discharging" => "In use",
        "fully-charged" => "Full",
        "pending-charge" => "Plugged in, not charging",
        "empty" => "Empty",
        _ => "",
    }
}

fn level(percent: f64) -> Tone {
    if percent <= 15. {
        Tone::Bad
    } else if percent <= 30. {
        Tone::Warn
    } else {
        Tone::Good
    }
}

fn read(dump: &str) -> Loaded {
    let devices = devices(dump);
    let mut loaded = Loaded::default();
    let own = |device: &&Device| device.kind == "battery" && device.get("power supply") == Some("yes");
    let batteries: Vec<&Device> = devices.iter().filter(own).collect();
    for (i, device) in batteries.iter().enumerate() {
        let section = if batteries.len() > 1 { format!("Battery {}", i + 1) } else { "Battery".into() };
        let id = |name: &str| format!("{}/{name}", device.path);
        let mut add = |name: &str, icon, title: &str, detail: String, value: String| {
            loaded.rows.push(Row::new(id(name), icon, title, detail).section(section.clone()).value(value));
        };
        if let Some(percent) = device.number("percentage") {
            let time = device.get("time to empty").map(|time| format!("{time} left")).or(device.get("time to full").map(|time| format!("{time} until full")));
            add("charge", "battery-full", "Charge", time.unwrap_or_default(), format!("{percent:.0}%"));
        }
        if let Some(text) = device.get("state").map(state).filter(|text| !text.is_empty()) {
            let rate = device.number("energy-rate").filter(|rate| *rate > 0.).map(|rate| format!("{rate:.1} W right now")).unwrap_or_default();
            add("state", "zap", "State", rate, text.into());
        }
        if let (Some(full), Some(design)) = (device.number("energy-full"), device.number("energy-full-design")) {
            add("full", "gauge", "Full Charge Holds", format!("It held {design:.1} Wh when new."), format!("{full:.1} Wh"));
        }
        if let Some(cycles) = device.number("charge-cycles") {
            add("cycles", "repeat", "Charge Cycles", "Most laptop batteries are made for 300 to 1,000.".into(), format!("{cycles:.0}"));
        }
        let maker: Vec<&str> = ["vendor", "model", "technology"].iter().filter_map(|key| device.get(key)).collect();
        if !maker.is_empty() {
            add("model", "info", "Model", String::new(), maker.join(" "));
        }
    }
    if let Some(battery) = batteries.first() {
        let health = battery.number("capacity").filter(|health| *health > 0.).or_else(|| Some(battery.number("energy-full")? / battery.number("energy-full-design")? * 100.));
        loaded.totals = Totals {
            title: "Battery health".into(),
            number: health.map_or("?".into(), |health| format!("{:.0}", health.min(100.))),
            unit: "%".into(),
            note: match health {
                Some(health) if health >= 80. => "Of what it held when new. That is a healthy battery.",
                Some(health) if health >= 60. => "Of what it held when new. It runs out sooner than it used to.",
                Some(_) => "Of what it held when new. A new battery would help a lot.",
                None => "This battery does not say what it held when new.",
            }
            .into(),
            actions: Vec::new(),
        };
    }
    for device in devices.iter().filter(|device| device.kind == "line-power") {
        let online = device.get("online") == Some("yes");
        loaded.rows.push(Row::new(&device.path, "cable", "Charger", "").section("Power").value(if online { "Plugged in" } else { "Not plugged in" }));
    }
    let own_paths: Vec<&str> = batteries.iter().map(|device| device.path.as_str()).collect();
    for device in devices.iter().filter(|device| device.kind != "line-power" && !own_paths.contains(&device.path.as_str())) {
        let (icon, name) = match device.kind.as_str() {
            "mouse" => ("mouse", "Mouse"),
            "keyboard" => ("keyboard", "Keyboard"),
            "headset" | "headphones" | "speakers" | "other-audio" => ("headphones", "Headphones"),
            "gaming-input" => ("gamepad-2", "Controller"),
            "ups" => ("plug-zap", "UPS"),
            _ => ("battery", "Device"),
        };
        let title = device.get("model").unwrap_or(name);
        let mut row = Row::new(&device.path, icon, title, device.get("state").map(state).unwrap_or_default()).section("Wireless Devices");
        // Some devices only say roughly how full they are.
        if let Some(rough) = device.get("battery-level") {
            row = row.value(rough);
        } else if let Some(percent) = device.number("percentage") {
            row = row.badge(format!("{percent:.0}%"), level(percent));
        }
        loaded.rows.push(row);
    }
    loaded
}

impl Source for Battery {
    fn page(&self) -> Page {
        Page {
            about_title: "Making it last",
            about: "Heat and long hours at 100% wear a battery most. If your laptop can stop charging at 80%, that setting is in the power settings of your desktop. Wireless mice, keyboards and headphones show up here when they report their level.",
            empty: ("battery", "No batteries found", "This computer has no battery, and no wireless mouse, keyboard or headset is reporting one."),
            busy: "Reading…",
            search: None,
            choose: None,
        }
    }

    fn load(&self) -> Result<Loaded> {
        Ok(read(&run("upower", &["--dump"])?))
    }

    fn act(&self, _: &str, _: Act) -> Result<Outcome> {
        Ok(Outcome::Quiet)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LAPTOP: &str = "Device: /org/freedesktop/UPower/devices/line_power_AC\n  native-path:          AC\n  power supply:         yes\n  line-power\n    online:             no\n\nDevice: /org/freedesktop/UPower/devices/battery_BAT0\n  native-path:          BAT0\n  vendor:               SMP\n  model:                5B10W\n  power supply:         yes\n  battery\n    present:             yes\n    state:               discharging\n    energy-full:         42.5 Wh\n    energy-full-design:  57 Wh\n    energy-rate:         6.5 W\n    charge-cycles:       213\n    time to empty:       4.2 hours\n    percentage:          82%\n    capacity:            74.5614%\n\nDevice: /org/freedesktop/UPower/devices/mouse_hidpp_battery_0\n  model:                MX Master 3\n  power supply:         no\n  mouse\n    state:               discharging\n    percentage:          20%\n\nDevice: /org/freedesktop/UPower/devices/DisplayDevice\n  power supply:         yes\n  battery\n    percentage:          82%\n\nDaemon:\n  on-battery:      yes\n";

    #[test]
    fn reads_a_laptop() {
        let loaded = read(LAPTOP);
        assert_eq!(loaded.totals.number, "75");
        let value = |title: &str| loaded.rows.iter().find(|row| row.title == title).and_then(|row| row.value.clone());
        assert_eq!(value("Charge Cycles").as_deref(), Some("213"));
        assert_eq!(value("Charger").as_deref(), Some("Not plugged in"));
        assert_eq!(loaded.rows.iter().filter(|row| row.section == "Wireless Devices").count(), 1);
    }

    #[test]
    fn a_desktop_has_nothing_to_show() {
        assert!(read("Device: /org/freedesktop/UPower/devices/DisplayDevice\n  power supply:         no\n  unknown\n    percentage:          0%\n\nDaemon:\n  on-battery: no\n").rows.is_empty());
    }
}
