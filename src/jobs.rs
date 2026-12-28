//! Runs file tools. Each run writes to its own new folder and never touches the originals:
//! tools produce files in a private work folder, and only finished files are moved out of it.

use std::collections::HashSet;
use std::io::{BufRead, BufReader, Read};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, anyhow, bail};
use chrono::Local;
use rustix::process::{Pid, Signal, kill_process_group};

use crate::format;
use crate::options::{Group, Opts};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Hero {
    /// The point of the tool is smaller files.
    Saved,
    /// The point of the tool is the new files themselves.
    Output,
}

pub struct BatchSpec {
    pub verb: &'static str,
    /// What the tool takes, as in "Drop videos here".
    pub noun: &'static str,
    /// Lowercase extensions. Empty means any file or folder, taken as it is.
    pub accepts: &'static [&'static str],
    /// Whether every input goes into one output.
    pub combine: fn(&Opts) -> bool,
    pub hero: Hero,
    /// How many files to work on at once.
    pub workers: usize,
    pub groups: &'static [Group],
    pub run: fn(&Job) -> Result<Vec<Output>>,
}

pub fn separate(_: &Opts) -> bool {
    false
}

pub fn combined(_: &Opts) -> bool {
    true
}

pub struct Input {
    pub path: PathBuf,
    /// A link to `path` with a plain name, safe to hand to tools that give meaning
    /// to characters like `%`, `[` or a leading `-`.
    pub safe: PathBuf,
}

/// A finished file or folder in the work folder, and the name it should get.
pub struct Output {
    pub path: PathBuf,
    pub name: String,
}

pub struct Job<'a> {
    pub inputs: Vec<Input>,
    pub opts: &'a Opts,
    work: PathBuf,
    cancel: &'a Cancel,
    report: &'a (dyn Fn(f32) + Sync),
    note: Mutex<String>,
}

#[derive(Default)]
pub struct Cancel {
    stopped: AtomicBool,
    groups: Mutex<HashSet<Pid>>,
}

impl Cancel {
    pub fn stop(&self) {
        let groups = self.groups.lock().unwrap();
        self.stopped.store(true, Ordering::SeqCst);
        for pid in groups.iter() {
            let _ = kill_process_group(*pid, Signal::KILL);
        }
    }

    pub fn stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }
}

fn package(program: &str) -> &str {
    match program {
        "magick" => "imagemagick",
        "pdftoppm" | "pdftotext" | "pdfunite" | "pdfinfo" => "poppler",
        "gs" => "ghostscript",
        "zbarimg" => "zbar",
        "soffice" => "libreoffice-fresh",
        "bsdtar" => "libarchive",
        "ffprobe" => "ffmpeg",
        "nmcli" => "networkmanager",
        "import" => "imagemagick",
        "pdftohtml" => "poppler",
        "wl-copy" => "wl-clipboard",
        "pactl" => "libpulse",
        "pw-play" => "pipewire-audio",
        "wl-paste" => "wl-clipboard",
        "busctl" | "systemctl" | "systemd-inhibit" => "systemd",
        "kreadconfig6" | "kwriteconfig6" => "kconfig",
        "kde-inhibit" => "kde-cli-tools",
        "lsblk" => "util-linux",
        "udisksctl" => "udisks2",
        "readelf" => "binutils",
        "paccache" => "pacman-contrib",
        "pkexec" => "polkit",
        other => other,
    }
}

pub fn missing_program(program: &str, err: std::io::Error) -> anyhow::Error {
    if err.kind() == std::io::ErrorKind::NotFound {
        anyhow!("{program} isn’t installed. Install it with: sudo pacman -S {}", package(program))
    } else {
        anyhow!(err).context(format!("could not start {program}"))
    }
}

impl Job<'_> {
    pub fn input(&self) -> &Input {
        &self.inputs[0]
    }

    pub fn stem(&self) -> String {
        let path = &self.input().path;
        path.file_stem().unwrap_or(path.as_os_str()).to_string_lossy().into_owned()
    }

    pub fn ext(&self) -> String {
        format::extension(&self.input().path)
    }

    /// A path in the work folder.
    pub fn work(&self, name: &str) -> PathBuf {
        self.work.join(name)
    }

    pub fn progress(&self, fraction: f32) {
        (self.report)(fraction.clamp(0., 1.));
    }

    /// Says something about the result that its size doesn't, shown with the finished file.
    pub fn note(&self, text: impl Into<String>) {
        *self.note.lock().unwrap() = text.into();
    }

    pub fn exec(&self, cmd: &mut Command) -> Result<String> {
        let mut out = String::new();
        self.exec_lines(cmd, |line| {
            out.push_str(line);
            out.push('\n');
        })?;
        Ok(out)
    }

    /// Starts a program to exchange messages with. It is stopped when `talk` is done.
    pub fn converse<T>(&self, cmd: &mut Command, talk: impl FnOnce(ChildStdin, ChildStdout) -> Result<T>) -> Result<T> {
        let program = cmd.get_program().to_string_lossy().into_owned();
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).process_group(0);
        let (mut child, group) = {
            let mut groups = self.cancel.groups.lock().unwrap();
            if self.cancel.stopped() {
                bail!("Stopped");
            }
            let child = cmd.spawn().map_err(|err| missing_program(&program, err))?;
            let group = Pid::from_child(&child);
            groups.insert(group);
            (child, group)
        };
        let result = talk(child.stdin.take().expect("stdin is piped"), child.stdout.take().expect("stdout is piped"));
        {
            // Not reaped yet, so the id still belongs to this program.
            let mut groups = self.cancel.groups.lock().unwrap();
            let _ = kill_process_group(group, Signal::KILL);
            groups.remove(&group);
        }
        let _ = child.wait();
        if self.cancel.stopped() {
            bail!("Stopped");
        }
        result
    }

    /// Runs a program to its end, handing over each line it prints.
    pub fn exec_lines(&self, cmd: &mut Command, mut on_line: impl FnMut(&str)) -> Result<()> {
        let program = cmd.get_program().to_string_lossy().into_owned();
        cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).process_group(0);

        let (mut child, group) = {
            let mut groups = self.cancel.groups.lock().unwrap();
            if self.cancel.stopped() {
                bail!("Stopped");
            }
            let child = cmd.spawn().map_err(|err| missing_program(&program, err))?;
            let group = Pid::from_child(&child);
            groups.insert(group);
            (child, group)
        };

        let mut stderr = child.stderr.take().expect("stderr is piped");
        let errors = std::thread::spawn(move || {
            let mut text = Vec::new();
            let _ = stderr.read_to_end(&mut text);
            String::from_utf8_lossy(&text).into_owned()
        });
        let mut stdout = BufReader::new(child.stdout.take().expect("stdout is piped"));
        let mut line = Vec::new();
        while stdout.read_until(b'\n', &mut line)? > 0 {
            on_line(String::from_utf8_lossy(&line).trim_end_matches(['\n', '\r']));
            line.clear();
        }

        // The group leaves the set before its id can be reused.
        let status = loop {
            let mut groups = self.cancel.groups.lock().unwrap();
            if let Some(status) = child.try_wait()? {
                groups.remove(&group);
                break status;
            }
            drop(groups);
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        let errors = errors.join().unwrap_or_default();
        if self.cancel.stopped() {
            bail!("Stopped");
        }
        if !status.success() {
            let lines: Vec<&str> = errors.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
            match lines.last() {
                Some(last) => bail!("{program}: {}", last.trim_start_matches(&format!("{program}: "))),
                None => bail!("{program} failed ({status})"),
            }
        }
        Ok(())
    }
}

pub enum Event {
    Started(usize),
    Progress(usize, f32),
    Finished(usize, Result<Done, String>),
}

pub struct Done {
    pub files: Vec<PathBuf>,
    pub bytes: u64,
    /// What the tool said with [`Job::note`], or empty.
    pub note: String,
}

pub struct Run {
    pub events: async_channel::Receiver<Event>,
    pub cancel: Arc<Cancel>,
    pub folder: PathBuf,
}

fn new_folder(root: &Path, tool: &str) -> Result<PathBuf> {
    std::fs::create_dir_all(root).with_context(|| format!("could not create {}", root.display()))?;
    let base = format!("{tool} {}", Local::now().format("%Y-%m-%d %H.%M.%S"));
    for n in 1.. {
        let folder = root.join(if n == 1 { base.clone() } else { format!("{base} ({n})") });
        match std::fs::create_dir(&folder) {
            Ok(()) => return Ok(folder),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err).with_context(|| format!("could not write to {}", root.display())),
        }
    }
    unreachable!()
}

/// `name` in `folder`, numbered if it is taken.
pub fn free_path(folder: &Path, name: &str) -> PathBuf {
    let name = name.replace('/', "_");
    let direct = folder.join(&name);
    if direct.symlink_metadata().is_err() {
        return direct;
    }
    let (stem, ext) = match name.rfind('.') {
        Some(dot) if dot > 0 => name.split_at(dot),
        _ => (name.as_str(), ""),
    };
    (2..)
        .map(|n| folder.join(format!("{stem} ({n}){ext}")))
        .find(|path| path.symlink_metadata().is_err())
        .expect("some number is free")
}

pub fn size_of(path: &Path) -> u64 {
    walkdir::WalkDir::new(path)
        .into_iter()
        .flatten()
        .filter(|entry| entry.file_type().is_file())
        .filter_map(|entry| entry.metadata().ok())
        .map(|meta| meta.len())
        .sum()
}

/// Starts a run in the background. In a combined run, everything reports as item 0.
pub fn start(tool: &str, spec: &'static BatchSpec, files: Vec<PathBuf>, opts: Opts, root: &Path) -> Result<Run> {
    let folder = new_folder(root, tool)?;
    let batches: Vec<Vec<PathBuf>> = if (spec.combine)(&opts) {
        vec![files]
    } else {
        files.into_iter().map(|file| vec![file]).collect()
    };
    let (tx, events) = async_channel::unbounded();
    let cancel = Arc::new(Cancel::default());

    let run = Run { events, cancel: cancel.clone(), folder: folder.clone() };
    std::thread::spawn(move || {
        let next = AtomicUsize::new(0);
        let placing = Mutex::new(());
        std::thread::scope(|scope| {
            for _ in 0..spec.workers.min(batches.len()) {
                scope.spawn(|| {
                    loop {
                        let ix = next.fetch_add(1, Ordering::SeqCst);
                        let Some(files) = batches.get(ix) else { break };
                        if cancel.stopped() {
                            break;
                        }
                        let _ = tx.send_blocking(Event::Started(ix));
                        let report = |fraction| {
                            let _ = tx.send_blocking(Event::Progress(ix, fraction));
                        };
                        let result = run_one(spec, files, &opts, &folder, ix, &cancel, &placing, &report);
                        let _ = tx.send_blocking(Event::Finished(ix, result.map_err(|err| format!("{err:#}"))));
                    }
                });
            }
        });
        // Leaves the folder alone unless nothing was written to it.
        let _ = std::fs::remove_dir(&folder);
    });
    Ok(run)
}

/// Links the files under plain names in `folder`.
fn link_inputs(files: &[PathBuf], folder: &Path) -> Result<Vec<Input>> {
    files
        .iter()
        .enumerate()
        .map(|(n, path)| {
            let path = std::path::absolute(path)?;
            path.metadata().with_context(|| format!("could not read {}", format::file_name(&path)))?;
            let ext: String = format::extension(&path).chars().filter(char::is_ascii_alphanumeric).collect();
            let safe = folder.join(if ext.is_empty() { format!("in{n}") } else { format!("in{n}.{ext}") });
            std::os::unix::fs::symlink(&path, &safe)?;
            Ok(Input { path, safe })
        })
        .collect::<Result<Vec<_>>>()
}

/// Gives code outside a [`BatchSpec`] a [`Job`], with a work folder in `dir` that goes away afterwards.
pub fn with_job<T>(files: &[PathBuf], opts: &Opts, cancel: &Cancel, report: &(dyn Fn(f32) + Sync), dir: &Path, run: impl FnOnce(&Job) -> Result<T>) -> Result<T> {
    let links = tempfile::tempdir().context("could not create a temporary folder")?;
    let inputs = link_inputs(files, links.path())?;
    std::fs::create_dir_all(dir).with_context(|| format!("could not create {}", dir.display()))?;
    let work = tempfile::Builder::new().prefix(".working-").tempdir_in(dir).with_context(|| format!("could not write to {}", dir.display()))?;
    run(&Job { inputs, opts, work: work.path().to_path_buf(), cancel, report, note: Mutex::default() })
}

#[allow(clippy::too_many_arguments)]
fn run_one(
    spec: &BatchSpec,
    files: &[PathBuf],
    opts: &Opts,
    folder: &Path,
    ix: usize,
    cancel: &Cancel,
    placing: &Mutex<()>,
    report: &(dyn Fn(f32) + Sync),
) -> Result<Done> {
    let links = tempfile::tempdir().context("could not create a temporary folder")?;
    let inputs = link_inputs(files, links.path())?;

    let work = tempfile::Builder::new().prefix(&format!(".working-{ix}-")).tempdir_in(folder)?;
    let job = Job { inputs, opts, work: work.path().to_path_buf(), cancel, report, note: Mutex::default() };
    let outputs = (spec.run)(&job)?;
    if outputs.is_empty() {
        bail!("There was nothing to save");
    }

    let _placing = placing.lock().unwrap();
    let mut done = Done { files: Vec::new(), bytes: 0, note: job.note.into_inner().unwrap() };
    for output in outputs {
        let dest = free_path(folder, &output.name);
        std::fs::rename(&output.path, &dest).with_context(|| format!("could not save {}", output.name))?;
        done.bytes += size_of(&dest);
        done.files.push(dest);
    }
    Ok(done)
}

/// Expands folders and keeps the files the tool can read.
pub fn collect(paths: &[PathBuf], spec: &BatchSpec) -> Vec<PathBuf> {
    if spec.accepts.is_empty() {
        return paths.to_vec();
    }
    paths
        .iter()
        .flat_map(|path| {
            walkdir::WalkDir::new(path)
                .sort_by_file_name()
                .into_iter()
                .filter_entry(|entry| entry.depth() == 0 || !entry.file_name().as_encoded_bytes().starts_with(b"."))
                .flatten()
                .filter(|entry| entry.path().is_file())
                .map(|entry| entry.into_path())
        })
        .filter(|path| spec.accepts.contains(&format::extension(path).as_str()))
        .collect()
}
