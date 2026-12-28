//! Mouse Fixes: scroll and pointer settings for each mouse and touchpad, kept by KWin.

use anyhow::{Context, Result, bail};
use serde_json::Value;

use super::rows::{Act, Action, Control, Loaded, Outcome, Page, Row, Source, run};

pub struct Mouse;

const SERVICE: &str = "org.kde.KWin";
const ROOT: &str = "/org/kde/KWin/InputDevice";
const DEVICE: &str = "org.kde.KWin.InputDevice";

struct Pointer {
    /// A mouse often shows up as several devices. They are changed together.
    paths: Vec<String>,
    facts: Value,
}

impl Pointer {
    fn on(&self, key: &str) -> bool {
        self.facts[key]["data"].as_bool().unwrap_or(false)
    }

    fn number(&self, key: &str) -> f64 {
        self.facts[key]["data"].as_f64().unwrap_or(0.)
    }

    /// The name without the maker said twice.
    fn name(&self) -> String {
        let name = self.facts["name"]["data"].as_str().unwrap_or("Pointer");
        match name.split_once(' ') {
            Some((maker, rest)) if rest.starts_with(maker) => rest.into(),
            _ => name.into(),
        }
    }

    fn touchpad(&self) -> bool {
        self.on("touchpad")
    }
}

fn percent(value: f64) -> i32 {
    (value * 100.).round() as i32
}

fn group(devices: Vec<(String, Value)>) -> Vec<Pointer> {
    let mut pointers: Vec<Pointer> = Vec::new();
    for (path, facts) in devices {
        let device = Pointer { paths: vec![path], facts };
        // Keyboards with a wheel call themselves pointers too.
        if !device.on("pointer") || !device.on("supportsPointerAcceleration") {
            continue;
        }
        let same = |other: &&mut Pointer| other.facts["vendor"] == device.facts["vendor"] && other.facts["product"] == device.facts["product"] && other.touchpad() == device.touchpad();
        match pointers.iter_mut().find(same) {
            Some(other) => other.paths.extend(device.paths),
            None => pointers.push(device),
        }
    }
    pointers.sort_by_key(|pointer| (pointer.touchpad(), pointer.name()));
    pointers
}

fn pointers() -> Result<Vec<Pointer>> {
    let names = run("busctl", &["--user", "--json=short", "get-property", SERVICE, ROOT, "org.kde.KWin.InputDeviceManager", "devicesSysNames"])
        .context("Mouse settings come from KDE Plasma on Wayland, and it did not answer")?;
    let names: Value = serde_json::from_str(&names)?;
    let mut devices = Vec::new();
    for name in names["data"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        let path = format!("{ROOT}/{name}");
        // A device can be unplugged while the list is read.
        let Ok(all) = run("busctl", &["--user", "--json=short", "call", SERVICE, &path, "org.freedesktop.DBus.Properties", "GetAll", "s", DEVICE]) else { continue };
        let mut all: Value = serde_json::from_str(&all)?;
        devices.push((path, all["data"][0].take()));
    }
    Ok(group(devices))
}

fn set(pointer: &Pointer, key: &str, kind: &str, value: &str) -> Result<()> {
    for path in &pointer.paths {
        run("busctl", &["--user", "set-property", SERVICE, path, DEVICE, key, kind, "--", value])?;
    }
    Ok(())
}

fn rows(pointer: &Pointer) -> Vec<Row> {
    let section = format!("{} · {}", if pointer.touchpad() { "Touchpad" } else { "Mouse" }, pointer.name());
    let id = |key: &str| format!("{}\t{key}", pointer.paths[0]);
    let mut rows = Vec::new();
    if pointer.on("supportsNaturalScroll") {
        rows.push(Row::new(id("natural"), "arrow-down", "Natural Scrolling", "The page follows your fingers, like on a phone.").switch(pointer.on("naturalScroll")));
    }
    rows.push(Row::new(id("scroll"), "chevrons-up-down", "Scroll Speed", "How far one turn of the wheel or one swipe goes.").control(Control::Slider { value: percent(pointer.number("scrollFactor")).clamp(10, 300), min: 10, max: 300, step: 10, unit: "%" }));
    rows.push(Row::new(id("speed"), "gauge", "Pointer Speed", "0 is the normal speed.").control(Control::Slider { value: percent(pointer.number("pointerAcceleration")), min: -100, max: 100, step: 5, unit: "" }));
    if pointer.on("supportsPointerAccelerationProfileFlat") && pointer.on("supportsPointerAccelerationProfileAdaptive") {
        let current = if pointer.on("pointerAccelerationProfileFlat") { "flat" } else { "adaptive" };
        rows.push(Row::new(id("profile"), "mouse", "Acceleration", "Off moves the pointer the same distance at any speed, which many players prefer.").control(Control::Choice {
            options: vec![("flat".into(), "Off".into()), ("adaptive".into(), "On".into())],
            current: current.into(),
            confirm: None,
        }));
    }
    if pointer.on("supportsDisableWhileTyping") {
        rows.push(Row::new(id("typing"), "keyboard", "Ignore While Typing", "Stops your palm from moving the pointer.").switch(pointer.on("disableWhileTyping")));
    }
    if pointer.on("supportsMiddleEmulation") {
        rows.push(Row::new(id("middle"), "mouse", "Middle Click With Both Buttons", "Press left and right together.").switch(pointer.on("middleEmulation")));
    }
    if pointer.on("supportsLeftHanded") {
        rows.push(Row::new(id("left"), "arrow-left-right", "Swap Buttons", "For using it with your left hand.").switch(pointer.on("leftHanded")));
    }
    rows.push(Row::new(id("reset"), "rotate-ccw", "Defaults", "Puts back what this device came with.").action(Action::new("reset", "Reset").confirm("Reset every setting of this device?")));
    rows.into_iter().map(|row| row.section(section.clone())).collect()
}

impl Source for Mouse {
    fn page(&self) -> Page {
        Page {
            about_title: "One device at a time",
            about: "Settings apply to one mouse or touchpad only, so a mouse can scroll the usual way while the touchpad scrolls naturally. Changes work right away and stay after a restart. KDE Plasma keeps them, and its own Mouse and Touchpad settings show the same values.",
            empty: ("mouse", "No mouse or touchpad found", "Connect one, then press Refresh."),
            busy: "Reading…",
            search: None,
            choose: None,
        }
    }

    fn load(&self) -> Result<Loaded> {
        Ok(Loaded { rows: pointers()?.iter().flat_map(rows).collect(), ..Loaded::default() })
    }

    fn act(&self, row: &str, act: Act) -> Result<Outcome> {
        let (path, key) = row.split_once('\t').context("unknown setting")?;
        let pointers = pointers()?;
        let pointer = pointers.iter().find(|pointer| pointer.paths.iter().any(|other| other == path)).context("That device is no longer connected")?;
        let truth = |on: bool| if on { "true" } else { "false" };
        match (key, act) {
            ("natural", Act::Switch(on)) => set(pointer, "naturalScroll", "b", truth(on))?,
            ("typing", Act::Switch(on)) => set(pointer, "disableWhileTyping", "b", truth(on))?,
            ("middle", Act::Switch(on)) => set(pointer, "middleEmulation", "b", truth(on))?,
            ("left", Act::Switch(on)) => set(pointer, "leftHanded", "b", truth(on))?,
            ("scroll", Act::Slide(value)) => set(pointer, "scrollFactor", "d", &format!("{:.2}", f64::from(value) / 100.))?,
            ("speed", Act::Slide(value)) => set(pointer, "pointerAcceleration", "d", &format!("{:.2}", f64::from(value) / 100.))?,
            ("profile", Act::Choose(value)) => set(pointer, if value == "flat" { "pointerAccelerationProfileFlat" } else { "pointerAccelerationProfileAdaptive" }, "b", "true")?,
            ("reset", Act::Press(_)) => {
                for (supported, key, default) in [
                    ("supportsNaturalScroll", "naturalScroll", "naturalScrollEnabledByDefault"),
                    ("supportsDisableWhileTyping", "disableWhileTyping", "disableWhileTypingEnabledByDefault"),
                    ("supportsMiddleEmulation", "middleEmulation", "middleEmulationEnabledByDefault"),
                    ("supportsLeftHanded", "leftHanded", "leftHandedEnabledByDefault"),
                ] {
                    if pointer.on(supported) {
                        set(pointer, key, "b", truth(pointer.on(default)))?;
                    }
                }
                set(pointer, "scrollFactor", "d", "1")?;
                set(pointer, "pointerAcceleration", "d", &pointer.number("defaultPointerAcceleration").to_string())?;
                let profile = if pointer.on("defaultPointerAccelerationProfileFlat") { "pointerAccelerationProfileFlat" } else { "pointerAccelerationProfileAdaptive" };
                if pointer.on("supportsPointerAccelerationProfileFlat") {
                    set(pointer, profile, "b", "true")?;
                }
                return Ok(Outcome::Done(format!("{} is back to its defaults", pointer.name())));
            }
            _ => bail!("unknown setting"),
        }
        Ok(Outcome::Quiet)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn one_mouse_is_one_device() {
        let device = |name: &str, product: u32, touchpad: bool, accel: bool| {
            json!({"name": {"data": name}, "vendor": {"data": 1}, "product": {"data": product}, "pointer": {"data": true}, "touchpad": {"data": touchpad}, "supportsPointerAcceleration": {"data": accel}})
        };
        let found = group(vec![
            ("a".into(), device("Razer Razer Viper", 7, false, true)),
            ("b".into(), device("Razer Razer Viper Mouse", 7, false, true)),
            ("c".into(), device("Keychron K2", 8, false, false)),
            ("d".into(), device("Touchpad", 9, true, true)),
        ]);
        assert_eq!(found.len(), 2);
        assert_eq!((found[0].name().as_str(), found[0].paths.len()), ("Razer Viper", 2));
        assert!(found[1].touchpad());
    }
}
