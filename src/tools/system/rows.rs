//! What the list screen shows and what a tool does when something in the list is pressed.
//! A tool implements [`Source`]; the screen in `ui/screens/rows.rs` is the same for all of them.

use std::path::PathBuf;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;

use anyhow::{Result, bail};
use rustix::process::{Pid, Signal, kill_process_group};

use crate::jobs::missing_program;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Good,
    Warn,
    Bad,
    Info,
    Quiet,
}

#[derive(Clone)]
pub enum Picture {
    File(PathBuf),
    Image(Arc<gpui::Image>),
}

#[derive(Clone)]
pub enum Control {
    /// `confirm_off` is asked before turning it off.
    Switch { on: bool, confirm_off: Option<String> },
    /// Pairs of value and label.
    Choice { options: Vec<(String, String)>, current: String, confirm: Option<String> },
    Slider { value: i32, min: i32, max: i32, step: i32, unit: &'static str },
}

#[derive(Clone)]
pub struct Action {
    pub key: &'static str,
    pub label: String,
    pub icon: Option<&'static str>,
    pub confirm: Option<String>,
    pub main: bool,
    pub enabled: bool,
}

impl Action {
    pub fn new(key: &'static str, label: impl Into<String>) -> Self {
        Self { key, label: label.into(), icon: None, confirm: None, main: false, enabled: true }
    }

    pub fn icon(mut self, icon: &'static str) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn confirm(mut self, question: impl Into<String>) -> Self {
        self.confirm = Some(question.into());
        self
    }

    pub fn main(mut self) -> Self {
        self.main = true;
        self
    }

    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }
}

#[derive(Clone, Default)]
pub struct Row {
    /// Names the row in [`Source::act`]. Has to be unique.
    pub id: String,
    pub icon: &'static str,
    pub picture: Option<Picture>,
    pub title: String,
    pub detail: String,
    /// Rows with the same section, one after another, share a heading.
    pub section: String,
    pub indent: bool,
    pub badge: Option<(String, Tone)>,
    pub value: Option<String>,
    pub control: Option<Control>,
    pub actions: Vec<Action>,
    /// Whether a click anywhere on the row does something.
    pub click: bool,
}

impl Row {
    pub fn new(id: impl Into<String>, icon: &'static str, title: impl Into<String>, detail: impl Into<String>) -> Self {
        Self { id: id.into(), icon, title: title.into(), detail: detail.into(), ..Self::default() }
    }

    pub fn section(mut self, section: impl Into<String>) -> Self {
        self.section = section.into();
        self
    }

    pub fn badge(mut self, text: impl Into<String>, tone: Tone) -> Self {
        self.badge = Some((text.into(), tone));
        self
    }

    pub fn value(mut self, value: impl Into<String>) -> Self {
        self.value = Some(value.into());
        self
    }

    pub fn control(mut self, control: Control) -> Self {
        self.control = Some(control);
        self
    }

    pub fn switch(self, on: bool) -> Self {
        self.control(Control::Switch { on, confirm_off: None })
    }

    pub fn action(mut self, action: Action) -> Self {
        self.actions.push(action);
        self
    }

    pub fn indent(mut self) -> Self {
        self.indent = true;
        self
    }
}

/// The card with the big number, and the buttons that act on the whole list.
#[derive(Default)]
pub struct Totals {
    pub title: String,
    pub number: String,
    pub unit: String,
    pub note: String,
    pub actions: Vec<Action>,
}

#[derive(Default)]
pub struct Loaded {
    pub rows: Vec<Row>,
    pub totals: Totals,
    /// Settings of the tool itself, shown beside the list.
    pub options: Vec<Row>,
    /// The file or folder being looked at.
    pub subject: Option<PathBuf>,
}

pub enum Act {
    Switch(bool),
    Choose(String),
    Slide(i32),
    Press(&'static str),
    /// The checked items of a [`Plan`].
    Confirm(Vec<String>),
    Click,
}

pub struct PlanItem {
    pub id: String,
    pub title: String,
    pub detail: String,
    pub size: u64,
    pub on: bool,
    /// Part of the job, so it can't be unchecked.
    pub fixed: bool,
}

/// What is about to happen, shown for a last check.
pub struct Plan {
    pub row: String,
    pub title: String,
    pub note: String,
    pub items: Vec<PlanItem>,
    pub confirm: String,
}

impl Plan {
    pub fn chosen(&self) -> Vec<String> {
        self.items.iter().filter(|item| item.on).map(|item| item.id.clone()).collect()
    }
}

pub enum Outcome {
    Quiet,
    Done(String),
    Plan(Plan),
    Copy(gpui::ClipboardItem),
}

#[derive(Clone, Copy)]
pub struct Choose {
    pub label: &'static str,
    pub folder: bool,
}

/// The fixed words of a tool's screen.
pub struct Page {
    pub about: &'static str,
    pub about_title: &'static str,
    pub empty: (&'static str, &'static str, &'static str),
    pub busy: &'static str,
    pub search: Option<&'static str>,
    pub choose: Option<Choose>,
}

/// Runs away from the UI thread, except for `page`, `open` and `changes`.
pub trait Source: Send + Sync + 'static {
    fn page(&self) -> Page;
    fn load(&self) -> Result<Loaded>;
    fn act(&self, row: &str, act: Act) -> Result<Outcome>;
    /// Files or a folder given by the user.
    fn open(&self, _: Vec<PathBuf>) {}
    /// Speaks up when the list should be read again.
    fn changes(&self) -> Option<async_channel::Receiver<()>> {
        None
    }
}

/// Runs a program and returns what it printed. Errors carry the program's own last words.
pub fn run(program: &str, args: &[&str]) -> Result<String> {
    let out = Command::new(program).args(args).stdin(Stdio::null()).env("LC_ALL", "C.UTF-8").output().map_err(|err| missing_program(program, err))?;
    if !out.status.success() {
        let said = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let said = if said.is_empty() { String::from_utf8_lossy(&out.stdout).trim().to_string() } else { said };
        let last = said.lines().rev().find(|line| !line.trim().is_empty()).unwrap_or("it failed without saying why").trim();
        let last = last.trim_start_matches("error: ").trim_start_matches("Error: ");
        bail!("{program}: {last}");
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Runs a program as the administrator. The desktop asks for the password.
pub fn run_admin(program: &str, args: &[&str]) -> Result<String> {
    let mut all = vec![program];
    all.extend_from_slice(args);
    let out = Command::new("pkexec").args(&all).stdin(Stdio::null()).env("LC_ALL", "C.UTF-8").output().map_err(|err| missing_program("pkexec", err))?;
    match out.status.code() {
        Some(0) => Ok(String::from_utf8_lossy(&out.stdout).into_owned()),
        Some(126) => bail!("Cancelled. Nothing was changed."),
        Some(127) => bail!("The system did not allow it, or {program} isn’t installed. Nothing was changed."),
        _ => {
            let said = String::from_utf8_lossy(&out.stderr).trim().to_string();
            bail!("{program}: {}", said.lines().last().unwrap_or("it failed without saying why").trim_start_matches("error: "))
        }
    }
}

/// A program that runs until this is dropped, or until Toolshed ends, even in a crash.
pub struct Tied(pub Child);

impl Tied {
    pub fn start(program: &str, args: &[&str]) -> Result<Self> {
        if !installed(program) {
            return Err(missing_program(program, std::io::ErrorKind::NotFound.into()));
        }
        let script = "me=$1; shift; \"$@\" & job=$!; (while kill -0 $me && kill -0 $job; do sleep 1; done; kill $job) >/dev/null 2>&1 & wait $job";
        let mut cmd = Command::new("sh");
        cmd.args(["-c", script, "sh", &std::process::id().to_string(), program]).args(args);
        cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).process_group(0);
        Ok(Self(cmd.spawn()?))
    }

    pub fn running(&mut self) -> bool {
        matches!(self.0.try_wait(), Ok(None))
    }
}

impl Drop for Tied {
    fn drop(&mut self) {
        if self.running() {
            let _ = kill_process_group(Pid::from_child(&self.0), Signal::TERM);
        }
        let _ = self.0.wait();
    }
}

pub fn installed(program: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join(program).is_file()))
}
