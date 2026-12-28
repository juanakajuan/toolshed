//! Declarative tool settings. A tool lists its options in a static table; the options
//! panel renders them and the tool reads the chosen values back from [`Opts`].

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail};

pub enum Control {
    Segmented(&'static [&'static str], usize),
    Menu(&'static [&'static str], usize),
    Toggle(bool),
    Text { default: &'static str, placeholder: &'static str },
    /// A file picked with the desktop's dialog. The value is its path, empty for none.
    File(&'static [&'static str]),
}

pub struct Opt {
    pub key: &'static str,
    pub label: &'static str,
    pub control: Control,
    pub visible: fn(&Opts) -> bool,
}

fn always(_: &Opts) -> bool {
    true
}

impl Opt {
    const fn new(key: &'static str, label: &'static str, control: Control) -> Self {
        Self { key, label, control, visible: always }
    }

    pub const fn seg(key: &'static str, label: &'static str, choices: &'static [&'static str], default: usize) -> Self {
        Self::new(key, label, Control::Segmented(choices, default))
    }

    pub const fn menu(key: &'static str, label: &'static str, choices: &'static [&'static str], default: usize) -> Self {
        Self::new(key, label, Control::Menu(choices, default))
    }

    pub const fn toggle(key: &'static str, label: &'static str, default: bool) -> Self {
        Self::new(key, label, Control::Toggle(default))
    }

    pub const fn text(key: &'static str, label: &'static str, default: &'static str, placeholder: &'static str) -> Self {
        Self::new(key, label, Control::Text { default, placeholder })
    }

    /// `accepts` lists lowercase extensions. Empty means any file.
    pub const fn file(key: &'static str, label: &'static str, accepts: &'static [&'static str]) -> Self {
        Self::new(key, label, Control::File(accepts))
    }

    /// Shows this option only while the condition holds.
    pub const fn when(mut self, visible: fn(&Opts) -> bool) -> Self {
        self.visible = visible;
        self
    }

    fn default_value(&self) -> String {
        match &self.control {
            Control::Segmented(choices, ix) | Control::Menu(choices, ix) => choices[*ix].to_string(),
            Control::Toggle(on) => on.to_string(),
            Control::Text { default, .. } => default.to_string(),
            Control::File(_) => String::new(),
        }
    }
}

pub struct Group {
    pub title: &'static str,
    pub opts: &'static [Opt],
    pub note: &'static str,
}

#[derive(Clone, Default)]
pub struct Opts(BTreeMap<&'static str, String>);

impl Opts {
    pub fn defaults(groups: &[Group]) -> Self {
        Self(
            groups
                .iter()
                .flat_map(|group| group.opts)
                .map(|opt| (opt.key, opt.default_value()))
                .collect(),
        )
    }

    pub fn set(&mut self, key: &'static str, value: impl Into<String>) {
        self.0.insert(key, value.into());
    }

    /// Panics on an unknown key: keys are literals shared with the tool's option table.
    pub fn get(&self, key: &str) -> &str {
        self.0.get(key).unwrap_or_else(|| panic!("no option named {key}"))
    }

    pub fn on(&self, key: &str) -> bool {
        self.get(key) == "true"
    }

    pub fn number(&self, key: &str, what: &str, min: f64, max: f64) -> Result<f64> {
        let raw = self.get(key).trim();
        let value: f64 = raw.parse().with_context(|| format!("{what} needs to be a number"))?;
        if !(min..=max).contains(&value) {
            bail!("{what} needs to be between {min} and {max}");
        }
        Ok(value)
    }

    pub fn whole(&self, key: &str, what: &str, min: u32, max: u32) -> Result<u32> {
        let value = self.number(key, what, min.into(), max.into())?;
        if value.fract() != 0. {
            bail!("{what} needs to be a whole number");
        }
        Ok(value as u32)
    }
}
