//! Runs tools without a window: `toolshed run`, `toolshed list`, and the parts the MCP server shares.

use std::collections::{BTreeMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::io::{IsTerminal, Read, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};

use crate::catalog::{self, Category, Kind, Tool};
use crate::format;
use crate::jobs::{self, BatchSpec, Cancel, Event};
use crate::options::{Control, Group, Opt, Opts};
use crate::store::{Destinations, Store};
use crate::tools::text::{Files, Live, TextIn, TextOut, TextSpec, Tone};

pub const HELP: &str = "\
Usage: toolshed [TOOL [FILE...]]            Open Toolshed, or one tool with files in it
       toolshed --quick                     Open the quick launcher
       toolshed run TOOL [OPTION...] [FILE...]
                                            Run a tool without a window
       toolshed run TOOL --help             Show the options of a tool
       toolshed list                        List every tool
       toolshed mcp                         Offer the tools to AI agents over MCP
       toolshed service-menu install|remove Add the tools to the file manager’s right-click menu
";

const FAILED: i32 = 1;
const USAGE: i32 = 2;
const INTERRUPTED: i32 = 130;

/// A mistake in how a command was written, as opposed to a tool that failed.
#[derive(Debug)]
struct Usage(String);

impl std::fmt::Display for Usage {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Usage {}

macro_rules! usage {
    ($($part:tt)*) => { return Err(Usage(format!($($part)*)).into()) };
}

// Parts shared with the MCP server

pub fn groups(tool: &Tool) -> &'static [Group] {
    match tool.kind {
        Kind::Batch(spec) => spec.groups,
        Kind::Text(spec) => spec.groups,
        Kind::Screen(_) => &[],
    }
}

/// The options of a tool. A key can be in the table twice, for different settings of another option.
pub fn options(tool: &Tool) -> Vec<&'static Opt> {
    let mut seen = HashSet::new();
    groups(tool).iter().flat_map(|group| group.opts).filter(|opt| seen.insert(opt.key)).collect()
}

pub fn runs_without_window(tool: &Tool) -> bool {
    !matches!(tool.kind, Kind::Screen(_))
}

/// Checks a value against the option table and sets it.
pub fn set_option(tool: &Tool, opts: &mut Opts, key: &str, value: &str) -> Result<()> {
    let options = options(tool);
    let Some(opt) = options.iter().find(|opt| opt.key == key) else {
        let known: Vec<&str> = options.iter().map(|opt| opt.key).collect();
        usage!("{} has no option named {key}. {}", tool.id, if known.is_empty() { "It has no options".into() } else { format!("It has: {}", known.join(", ")) });
    };
    let value = match &opt.control {
        Control::Segmented(choices, _) | Control::Menu(choices, _) => match choices.iter().find(|choice| choice.eq_ignore_ascii_case(value)) {
            Some(choice) => choice.to_string(),
            None => usage!("{key} can’t be “{value}”. Choose one of: {}", choices.join(", ")),
        },
        Control::Toggle(_) => match value.to_ascii_lowercase().as_str() {
            "true" | "yes" | "on" | "1" => "true".into(),
            "false" | "no" | "off" | "0" => "false".into(),
            _ => usage!("{key} is a switch. Use true or false"),
        },
        Control::File(accepts) if !value.is_empty() => {
            let path = std::path::absolute(value)?;
            if !path.is_file() {
                usage!("{key} needs a file, and {value} isn’t one");
            }
            if !accepts.is_empty() && !accepts.contains(&format::extension(&path).as_str()) {
                usage!("{key} needs one of these kinds of file: {}", accepts.join(", "));
            }
            match path.into_os_string().into_string() {
                Ok(path) => path,
                Err(_) => usage!("{key} needs a file whose name is valid UTF-8"),
            }
        }
        Control::File(_) | Control::Text { .. } => value.to_string(),
    };
    opts.set(opt.key, value);
    Ok(())
}

#[derive(Default)]
pub struct Batch {
    /// Each finished item: what went in, what came out, and what the tool said about it.
    pub done: Vec<(String, Vec<PathBuf>, String)>,
    pub failed: Vec<(String, String)>,
    pub stopped: bool,
}

/// Runs a file tool. Results go to `out`, or to the folders from the settings like in the app.
pub fn run_batch(
    tool: &Tool,
    spec: &'static BatchSpec,
    files: &[PathBuf],
    opts: Opts,
    out: Option<&Path>,
    on_start: impl FnOnce(Arc<Cancel>),
    mut on_event: impl FnMut(&str, usize, usize, &Event),
) -> Result<Batch> {
    if files.is_empty() {
        usage!("{} needs files: {}", tool.id, spec.noun);
    }
    for file in files {
        file.metadata().with_context(|| format!("could not read {}", file.display()))?;
        let ext = format::extension(file);
        if file.is_file() && !spec.accepts.is_empty() && !spec.accepts.contains(&ext.as_str()) {
            usage!("{} doesn’t work with {}. It takes: {}", tool.id, file.display(), spec.accepts.join(", "));
        }
    }
    let files = jobs::collect(files, spec);
    if files.is_empty() {
        usage!("There are no files in there that {} works with. It takes: {}", tool.id, spec.accepts.join(", "));
    }
    // Results are made next to where they go, then moved in under names that are free.
    let (_staging, destinations) = match out {
        Some(out) => {
            std::fs::create_dir_all(out).with_context(|| format!("could not create {}", out.display()))?;
            let staging = tempfile::Builder::new().prefix(".toolshed-").tempdir_in(out).with_context(|| format!("could not write to {}", out.display()))?;
            let destinations = Destinations::flat(staging.path().to_path_buf());
            (Some(staging), destinations)
        }
        None => (None, Store::load().destinations()),
    };
    let combined = (spec.combine)(&opts);
    let names: Vec<String> = if combined { vec![format::count(files.len(), "file")] } else { files.iter().map(|file| format::file_name(file)).collect() };
    let run = jobs::start(tool.name, spec, files, opts, &destinations)?;
    on_start(run.cancel.clone());
    let mut batch = Batch::default();
    while let Ok(event) = run.events.recv_blocking() {
        let (Event::Started(ix) | Event::Progress(ix, _) | Event::Finished(ix, _)) = event;
        on_event(&names[ix], ix, names.len(), &event);
        let Event::Finished(_, result) = event else { continue };
        match result {
            Ok(done) => {
                let mut paths = done.files;
                if let Some(out) = out {
                    for path in &mut paths {
                        let dest = jobs::free_path(out, &format::file_name(path));
                        std::fs::rename(&*path, &dest).with_context(|| format!("could not save {}", dest.display()))?;
                        *path = dest;
                    }
                }
                batch.done.push((names[ix].clone(), paths, done.note));
            }
            Err(why) => batch.failed.push((names[ix].clone(), why)),
        }
    }
    batch.stopped = run.cancel.stopped();
    Ok(batch)
}

/// Runs a text tool on typed text or files.
pub fn run_text(tool: &Tool, spec: &'static TextSpec, text: &str, files: &[PathBuf], opts: &Opts, live: &Live) -> Result<TextOut> {
    for file in files {
        file.metadata().with_context(|| format!("could not read {}", file.display()))?;
    }
    if spec.input.is_none() && (!files.is_empty() || !text.is_empty()) {
        usage!("{} makes text by itself. It takes no input", tool.id);
    }
    if text.trim().is_empty() && files.is_empty() && !spec.works_empty {
        usage!("{} needs text or a file to work on", tool.id);
    }
    if spec.files == Files::AsText && !files.is_empty() {
        let mut whole = String::new();
        for file in files {
            whole += &crate::ui::text_view::read_text(file)?;
        }
        return (spec.run)(&TextIn { text: &whole.replace("\r\n", "\n"), files: &[], history: &[], live }, opts);
    }
    (spec.run)(&TextIn { text, files, history: &[], live }, opts)
}

/// The file name a text result is saved under.
pub fn text_result_name(tool: &Tool, spec: &TextSpec, opts: &Opts, from: Option<&Path>, result: &TextOut) -> String {
    result.name.clone().unwrap_or_else(|| {
        let ext = match (spec.ext)(opts) {
            "bin" if result.bytes.is_none() => "txt",
            ext => ext,
        };
        let title = tool.name.replace(" ↔ ", " to ");
        let stem = from.and_then(Path::file_stem).map(|stem| format!("{} ({title})", stem.to_string_lossy()));
        format!("{}.{ext}", stem.unwrap_or(title))
    })
}

/// Saves a text result in `out` under a name that is free.
pub fn save_text(tool: &Tool, spec: &TextSpec, opts: &Opts, from: Option<&Path>, result: &TextOut, out: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(out).with_context(|| format!("could not create {}", out.display()))?;
    let name = text_result_name(tool, spec, opts, from, result);
    let path = jobs::free_path(out, &name);
    let bytes = result.bytes.as_deref().unwrap_or(result.text.as_bytes());
    std::fs::OpenOptions::new().write(true).create_new(true).open(&path).and_then(|mut file| file.write_all(bytes)).with_context(|| format!("could not save {}", path.display()))?;
    Ok(path)
}

// The commands

struct Args {
    tool: &'static Tool,
    opts: Opts,
    files: Vec<PathBuf>,
    out: Option<PathBuf>,
    quiet: bool,
    help: bool,
}

fn parse(args: impl Iterator<Item = OsString>) -> Result<Args> {
    let mut args = args;
    let Some(id) = args.next() else { usage!("Name a tool. toolshed list shows them all") };
    let id = id.to_string_lossy().into_owned();
    let Some(tool) = catalog::find(&id) else {
        let near: Vec<&str> = catalog::search(&id.replace('-', " ")).iter().take(3).map(|tool| tool.id).collect();
        usage!("There is no tool named {id}. {}", if near.is_empty() { "toolshed list shows them all".into() } else { format!("Did you mean {}?", near.join(" or ")) })
    };
    if !runs_without_window(tool) {
        usage!("{} needs its window. Open it with: toolshed {}", tool.name, tool.id);
    }
    let mut parsed = Args { tool, opts: Opts::defaults(groups(tool)), files: Vec::new(), out: None, quiet: false, help: false };
    let options = options(tool);
    while let Some(arg) = args.next() {
        let bytes = arg.as_bytes();
        if bytes == b"--" {
            parsed.files.extend(args.by_ref().map(PathBuf::from));
        } else if bytes == b"-h" || bytes == b"--help" {
            parsed.help = true;
        } else if bytes == b"-q" || bytes == b"--quiet" {
            parsed.quiet = true;
        } else if bytes == b"-o" || bytes == b"--output-dir" {
            let Some(dir) = args.next() else { usage!("-o needs a folder") };
            parsed.out = Some(dir.into());
        } else if let Some(dir) = bytes.strip_prefix(b"--output-dir=") {
            parsed.out = Some(OsString::from_vec(dir.to_vec()).into());
        } else if let Some(option) = bytes.strip_prefix(b"--") {
            let Ok(option) = std::str::from_utf8(option) else { usage!("{} isn’t valid UTF-8", arg.to_string_lossy()) };
            let (key, value) = match option.split_once('=') {
                Some((key, value)) => (key.to_string(), value.to_string()),
                None => {
                    let toggle = |key: &str| options.iter().any(|opt| opt.key == key && matches!(opt.control, Control::Toggle(_)));
                    match option.strip_prefix("no-") {
                        _ if toggle(option) => (option.to_string(), "true".into()),
                        Some(key) if toggle(key) => (key.to_string(), "false".into()),
                        // An unknown name is better reported as that than as a missing value.
                        _ if options.iter().any(|opt| opt.key == option) => {
                            let Some(value) = args.next() else { usage!("--{option} needs a value") };
                            (option.to_string(), value.to_string_lossy().into_owned())
                        }
                        _ => (option.to_string(), String::new()),
                    }
                }
            };
            set_option(tool, &mut parsed.opts, &key, &value)?;
        } else if bytes.len() > 1 && bytes[0] == b'-' {
            usage!("There is no option {}. For a file with that name, put -- before it", arg.to_string_lossy());
        } else if bytes != b"-" {
            parsed.files.push(arg.into());
        }
    }
    Ok(parsed)
}

fn help(tool: &Tool) -> String {
    let input = match tool.kind {
        Kind::Batch(_) => " FILE...",
        Kind::Text(spec) if spec.input.is_some() => " [FILE]",
        _ => "",
    };
    let mut text = format!("Usage: toolshed run {} [OPTION...]{input}\n\n{}\n", tool.id, tool.blurb);
    match tool.kind {
        Kind::Batch(spec) => {
            if !spec.accepts.is_empty() {
                text += &format!("Takes: {}\n", spec.accepts.join(", "));
            }
            text += "Originals are never changed. The paths of the results are printed.\n";
        }
        Kind::Text(spec) if spec.input.is_some() => text += "Reads the file, or standard input without one. The result is printed.\n",
        _ => {}
    }
    text += "\nOptions:\n";
    let mut seen = HashSet::new();
    for group in groups(tool) {
        for opt in group.opts.iter().filter(|opt| seen.insert(opt.key)) {
            let (value, fallback) = match &opt.control {
                Control::Segmented(choices, ix) | Control::Menu(choices, ix) => {
                    let quoted: Vec<String> = choices.iter().map(|choice| if choice.contains(|c: char| !c.is_ascii_alphanumeric() && !"-._".contains(c)) { format!("\"{choice}\"") } else { choice.to_string() }).collect();
                    (format!("={}", quoted.join("|")), choices[*ix].to_string())
                }
                Control::Toggle(on) => ("[=true|false]".into(), on.to_string()),
                Control::Text { default, placeholder } => ("=TEXT".into(), if default.is_empty() && !placeholder.is_empty() { format!("none, shown as {placeholder}") } else { default.to_string() }),
                Control::File(accepts) => (if accepts.is_empty() { "=FILE".into() } else { format!("=FILE ({})", accepts.join(", ")) }, String::new()),
            };
            text += &format!("  --{}{value}\n      {}{}\n", opt.key, opt.label, if fallback.is_empty() { String::new() } else { format!(" (default: {fallback})") });
        }
        if !group.note.is_empty() {
            text += &format!("      {}\n", group.note);
        }
    }
    let place = if matches!(tool.kind, Kind::Batch(_)) { "the folders from Settings (Downloads by default)" } else { "printed" };
    text + &format!("  -o, --output-dir=DIR\n      Where results go (default: {place})\n  -q, --quiet\n      No progress\n  -h, --help\n")
}

/// Stops the run on Ctrl+C, and quits at once on the second one.
fn on_interrupt(stop: impl Fn() + Send + 'static) {
    let Ok(mut signals) = signal_hook::iterator::Signals::new([signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM, signal_hook::consts::SIGHUP]) else { return };
    std::thread::spawn(move || {
        for (n, _) in signals.forever().enumerate() {
            if n > 0 {
                std::process::exit(INTERRUPTED);
            }
            stop();
        }
    });
}

/// One line on standard error that is written over while it changes.
struct Progress {
    live: bool,
    quiet: bool,
}

impl Progress {
    fn update(&self, text: &str) {
        if self.live && !self.quiet {
            eprint!("\r\x1b[K{text}");
        }
    }

    /// A line that stays.
    fn say(&self, text: &str) {
        if !self.quiet {
            eprintln!("{}{text}", if self.live { "\r\x1b[K" } else { "" });
        }
    }

    fn clear(&self) {
        self.update("");
    }
}

fn run_command(args: impl Iterator<Item = OsString>) -> Result<i32> {
    let args = parse(args)?;
    if args.help {
        print!("{}", help(args.tool));
        return Ok(0);
    }
    let progress = Progress { live: std::io::stderr().is_terminal(), quiet: args.quiet };
    match args.tool.kind {
        Kind::Batch(spec) => {
            let mut shares: BTreeMap<usize, f32> = BTreeMap::new();
            let batch = run_batch(args.tool, spec, &args.files, args.opts, args.out.as_deref(), |cancel| on_interrupt(move || cancel.stop()), |name, ix, total, event| {
                match event {
                    Event::Started(_) => _ = shares.insert(ix, 0.),
                    Event::Progress(_, share) => _ = shares.insert(ix, *share),
                    Event::Finished(..) => _ = shares.insert(ix, 1.),
                }
                if let Event::Finished(_, result) = event {
                    match result {
                        Ok(done) => progress.say(&format!("{name}: {}{}", format::size(done.bytes), if done.note.is_empty() { String::new() } else { format!(" · {}", done.note) })),
                        Err(why) => progress.say(&format!("{name}: {why}")),
                    }
                }
                let share: f32 = shares.values().sum::<f32>() / total as f32;
                progress.update(&format!("{:.0}%  {name}", share * 100.));
            })?;
            progress.clear();
            let mut out = std::io::stdout().lock();
            for path in batch.done.iter().flat_map(|(_, paths, _)| paths) {
                out.write_all(path.as_os_str().as_bytes())?;
                out.write_all(b"\n")?;
            }
            if batch.stopped {
                return Ok(INTERRUPTED);
            }
            if !batch.failed.is_empty() && args.quiet {
                for (name, why) in &batch.failed {
                    eprintln!("toolshed: {name}: {why}");
                }
            }
            Ok(if batch.failed.is_empty() { 0 } else { FAILED })
        }
        Kind::Text(spec) => {
            let mut text = String::new();
            let mut stdin = std::io::stdin();
            if args.files.is_empty() && spec.input.is_some() && !(spec.works_empty && stdin.is_terminal()) {
                if stdin.is_terminal() {
                    progress.say("Type the text, then press Ctrl+D.");
                }
                let mut bytes = Vec::new();
                stdin.read_to_end(&mut bytes)?;
                text = String::from_utf8(bytes).ok().context("The input isn’t UTF-8 text. Give the file’s name instead")?;
            }
            let live = Arc::new(Live::default());
            on_interrupt({
                let live = live.clone();
                move || live.stop()
            });
            if progress.live && !args.quiet {
                let live = live.clone();
                std::thread::spawn(move || {
                    let mut last = String::new();
                    loop {
                        std::thread::sleep(Duration::from_millis(150));
                        let (status, text) = live.shown();
                        if status != last {
                            eprint!("\r\x1b[K{status}{}", if text.is_empty() { "" } else { "…" });
                            last = status;
                        }
                    }
                });
            }
            // One result per file, except for tools that take them all at once.
            let runs: Vec<&[PathBuf]> = if spec.files == Files::Many || args.files.is_empty() { vec![&args.files] } else { args.files.chunks(1).collect() };
            let mut code = 0;
            for files in runs {
                let result = match run_text(args.tool, spec, &text, files, &args.opts, &live) {
                    Err(_) if live.check().is_err() => return Ok(INTERRUPTED),
                    Err(err) if args.files.len() > 1 && !err.is::<Usage>() => {
                        progress.clear();
                        eprintln!("toolshed: {err:#}");
                        code = FAILED;
                        continue;
                    }
                    result => result?,
                };
                progress.clear();
                if let Some((badge, tone)) = &result.badge
                    && (*tone == Tone::Warn || result.failed || !args.quiet)
                {
                    eprintln!("{badge}");
                }
                if result.failed {
                    code = FAILED;
                }
                let mut out = std::io::stdout();
                if let Some(dir) = &args.out {
                    let path = save_text(args.tool, spec, &args.opts, files.first().map(PathBuf::as_path), &result, dir)?;
                    out.write_all(path.as_os_str().as_bytes())?;
                    out.write_all(b"\n")?;
                } else if let Some(bytes) = &result.bytes {
                    if out.is_terminal() {
                        usage!("The result is a file, not text. Save it with -o DIR, or send the output to a file");
                    }
                    out.write_all(bytes)?;
                } else {
                    out.write_all(result.text.as_bytes())?;
                    if !result.text.ends_with('\n') {
                        out.write_all(b"\n")?;
                    }
                }
            }
            Ok(code)
        }
        Kind::Screen(_) => unreachable!("checked while parsing"),
    }
}

fn list() -> String {
    let mut text = String::new();
    for category in Category::ALL {
        text += &format!("{}\n", category.name());
        for tool in category.tools() {
            text += &format!("  {:<20} {}{}\n", tool.id, tool.blurb, if runs_without_window(tool) { "" } else { " (window only)" });
        }
    }
    text
}

/// Handles the commands that need no window. `None` when a window is wanted.
pub fn command(name: &OsStr, args: impl Iterator<Item = OsString>) -> Option<i32> {
    let result = match name.to_str()? {
        "run" => run_command(args),
        "list" => {
            print!("{}", list());
            Ok(0)
        }
        "mcp" => crate::mcp::serve().map(|()| 0),
        "service-menu" => match args.map(|arg| arg.to_string_lossy().into_owned()).collect::<Vec<_>>().as_slice() {
            [action] if action == "install" => crate::desktop::install_menu().map(|folder| {
                println!("Added to {}", folder.display());
                0
            }),
            [action] if action == "remove" => crate::desktop::remove_menu().map(|()| 0),
            _ => Err(Usage("Use: toolshed service-menu install, or remove".into()).into()),
        },
        "--help" | "-h" => {
            print!("{HELP}\nTools:\n{}", list());
            Ok(0)
        }
        "--version" | "-V" => {
            println!("toolshed {}", env!("CARGO_PKG_VERSION"));
            Ok(0)
        }
        _ => return None,
    };
    Some(result.unwrap_or_else(|err| {
        // The reader went away, as with `| head`.
        if err.downcast_ref::<std::io::Error>().is_some_and(|err| err.kind() == std::io::ErrorKind::BrokenPipe) {
            return 0;
        }
        eprintln!("toolshed: {err:#}");
        if err.is::<Usage>() { USAGE } else { FAILED }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Result<Args> {
        parse(list.iter().map(OsString::from))
    }

    #[test]
    fn values_are_checked() {
        let parsed = args(&["base64", "--mode=decode", "--as", "hex", "--no-spaces", "a", "--", "-b"]).unwrap();
        assert_eq!((parsed.opts.get("mode"), parsed.opts.get("as"), parsed.opts.on("spaces")), ("Decode", "Hex", false));
        assert_eq!(parsed.files, [PathBuf::from("a"), PathBuf::from("-b")]);
        for bad in [&["base64", "--mode=x"][..], &["base64", "--nope=1"], &["base64", "-x"], &["nope"], &["storage"], &["base64", "--as"]] {
            assert!(args(bad).err().unwrap().is::<Usage>(), "{bad:?}");
        }
    }

    /// Every tool's table can be shown and set to its own defaults.
    #[test]
    fn every_table_reads_back() {
        for tool in catalog::TOOLS.iter().filter(|tool| runs_without_window(tool)) {
            assert!(help(tool).contains("Options:"));
            let defaults = Opts::defaults(groups(tool));
            for opt in options(tool) {
                set_option(tool, &mut defaults.clone(), opt.key, defaults.get(opt.key)).unwrap_or_else(|err| panic!("{} {}: {err}", tool.id, opt.key));
            }
        }
    }
}
