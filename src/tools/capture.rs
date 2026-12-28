//! Reads the screen and records it: screenshots, scrolling pages, colors, sound and video.
//! KDE has Spectacle, other Wayland desktops the desktop portal, and X11 ImageMagick and ffmpeg.

use std::io::Read;
use std::os::fd::{AsRawFd, BorrowedFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use ashpd::desktop::screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType};
use ashpd::desktop::screenshot::Screenshot;
use ashpd::desktop::{Color, ResponseError};
use futures_lite::future::{block_on, or};
use image::{RgbImage, imageops};
use rustix::process::{Pid, Signal, kill_process, set_parent_process_death_signal};

use super::docs::tesseract;
use super::media::{ffmpeg, length};
use super::speech::on_path;
use crate::format;
use crate::jobs::{free_path, missing_program};

pub fn on_wayland() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some_and(|name| !name.is_empty())
}

fn on_kde() -> bool {
    std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|desktop| desktop.contains("KDE"))
}

/// Brings our window back on KDE. It ignores an app that asks for this itself while another
/// window has the focus, so a small script asks the window manager instead.
pub fn raise_on_kde() -> Result<()> {
    if !on_kde() || !on_wayland() {
        return Ok(());
    }
    let folder = tempfile::tempdir()?;
    let script = folder.path().join("raise.js");
    let pid = std::process::id();
    std::fs::write(&script, format!("for (const w of workspace.windowList()) if (w.pid === {pid} && w.normalWindow) {{ w.minimized = false; workspace.activeWindow = w; }}"))?;
    let name = format!("toolshed-raise-{pid}");
    block_on(async {
        let bus = ashpd::zbus::Connection::session().await?;
        let (kwin, scripting) = (Some("org.kde.KWin"), Some("org.kde.kwin.Scripting"));
        let id: i32 = bus.call_method(kwin, "/Scripting", scripting, "loadScript", &(script.to_string_lossy().as_ref(), name.as_str())).await?.body().deserialize()?;
        let ran = bus.call_method(kwin, format!("/Scripting/Script{id}").as_str(), Some("org.kde.kwin.Script"), "run", &()).await;
        bus.call_method(kwin, "/Scripting", scripting, "unloadScript", &name.as_str()).await?;
        ran?;
        anyhow::Ok(())
    })
}

/// Runs a program to its end and returns what it printed.
fn run(cmd: &mut Command) -> Result<Vec<u8>> {
    let program = cmd.get_program().to_string_lossy().into_owned();
    let out = cmd.stdin(Stdio::null()).output().map_err(|err| missing_program(&program, err))?;
    if !out.status.success() {
        let text = String::from_utf8_lossy(&out.stderr).into_owned();
        bail!("{program}: {}", text.lines().rev().map(str::trim).find(|line| !line.is_empty()).unwrap_or("failed"));
    }
    Ok(out.stdout)
}

/// Interrupts the program when the thread that starts it ends, so it never outlives Toolshed.
pub fn end_with_us(cmd: &mut Command) {
    // Safety: one system call between fork and exec.
    unsafe {
        cmd.pre_exec(|| Ok(set_parent_process_death_signal(Some(Signal::INT))?));
    }
}

/// Turns a portal's answer into `None` when the person pressed Cancel.
fn answer<T>(result: ashpd::Result<T>) -> Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(ashpd::Error::Response(ResponseError::Cancelled)) => Ok(None),
        Err(ashpd::Error::Response(_)) => Err(anyhow!("Your desktop ended the request")),
        Err(_) => Err(anyhow!("Your desktop didn’t answer. This needs xdg-desktop-portal and the package for your desktop, like xdg-desktop-portal-kde")),
    }
}

// Screenshots

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Area,
    Window,
    /// The display with the pointer on it.
    Display,
    Desktop,
}

/// Takes a picture of the screen as PNG. Returns false if the person cancelled.
pub fn shoot(target: Target, pointer: bool, dest: &Path) -> Result<bool> {
    if on_kde() && on_path("spectacle") {
        let mut cmd = Command::new("spectacle");
        cmd.args(["-b", "-n", match target {
            Target::Area => "-r",
            Target::Window => "-u",
            Target::Display => "-m",
            Target::Desktop => "-f",
        }]);
        if pointer {
            cmd.arg("-p");
        }
        run(cmd.arg("-o").arg(dest))?;
        // Spectacle writes nothing when the person presses Escape, and may still be writing as it exits.
        for _ in 0..10 {
            if image::image_dimensions(dest).is_ok() {
                return Ok(true);
            }
            std::thread::sleep(Duration::from_millis(80));
        }
        if matches!(target, Target::Display | Target::Desktop) {
            bail!("Spectacle took no picture");
        }
        return Ok(false);
    }
    if on_wayland() {
        let interactive = matches!(target, Target::Area | Target::Window);
        let shot = block_on(async { Screenshot::request().interactive(interactive).modal(true).send().await?.response() });
        let Some(shot) = answer(shot)? else { return Ok(false) };
        let saved = url::Url::parse(shot.uri().as_str()).ok().and_then(|url| url.to_file_path().ok()).context("The desktop gave no picture")?;
        // Desktops leave their own copy behind, which nobody asked for.
        std::fs::copy(&saved, dest)?;
        let _ = std::fs::remove_file(saved);
        return Ok(true);
    }
    let area = match target {
        Target::Area | Target::Window => match pick_x11()? {
            Some(area) => Some(area),
            None => return Ok(false),
        },
        _ => None,
    };
    let mut cmd = ffmpeg();
    grab_x11(&mut cmd, area, pointer, 30);
    run(cmd.args(["-frames:v", "1", "-update", "1"]).arg(dest))?;
    Ok(true)
}

/// A part of the screen in pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Area {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Lets the person drag over an area or click a window.
fn pick_x11() -> Result<Option<Area>> {
    let folder = tempfile::tempdir()?;
    let shot = folder.path().join("pick.miff");
    if let Err(err) = run(Command::new("import").arg("-silent").arg(&shot)) {
        // Escape makes it fail without a picture.
        return if on_path("import") { Ok(None) } else { Err(err) };
    }
    let text = String::from_utf8(run(Command::new("magick").args(["identify", "-format", "%w %h %X %Y"]).arg(&shot))?)?;
    let mut numbers = text.split_whitespace().map(|n| n.parse::<i64>().map(|n| n.max(0) as u32));
    let mut next = || numbers.next().context("could not read the area")?.context("could not read the area");
    let (width, height, x, y) = (next()?, next()?, next()?, next()?);
    Ok((width > 1 && height > 1).then_some(Area { x, y, width, height }))
}

fn grab_x11(cmd: &mut Command, area: Option<Area>, pointer: bool, fps: u32) {
    let display = std::env::var("DISPLAY").unwrap_or_else(|_| ":0".into());
    cmd.args(["-f", "x11grab", "-framerate", &fps.to_string(), "-draw_mouse", if pointer { "1" } else { "0" }]);
    match area {
        Some(area) => cmd.args(["-video_size", &format!("{}x{}", area.width, area.height), "-i", &format!("{display}+{},{}", area.x, area.y)]),
        None => cmd.args(["-i", &display]),
    };
}

/// Puts a PNG on the clipboard. The window library can only copy text.
pub fn copy_image(path: &Path) -> Result<()> {
    let mut cmd = if on_wayland() { Command::new("wl-copy") } else { Command::new("xclip") };
    if on_wayland() { cmd.args(["--type", "image/png"]) } else { cmd.args(["-selection", "clipboard", "-t", "image/png", "-i"]) };
    let program = cmd.get_program().to_string_lossy().into_owned();
    // Both stay in the background to serve the picture, so their output must not be waited for.
    let status = cmd.stdin(std::fs::File::open(path)?).stdout(Stdio::null()).stderr(Stdio::null()).status().map_err(|err| missing_program(&program, err))?;
    if !status.success() {
        bail!("{program} could not copy the picture");
    }
    Ok(())
}

/// The languages Tesseract can read here.
pub fn ocr_languages() -> Result<Vec<String>> {
    let text = String::from_utf8_lossy(&run(Command::new("tesseract").arg("--list-langs"))?).into_owned();
    Ok(text.lines().skip(1).map(str::trim).filter(|lang| !lang.is_empty() && *lang != "osd").map(str::to_string).collect())
}

pub fn read_picture(path: &Path, languages: &str) -> Result<String> {
    let have = ocr_languages()?;
    for lang in languages.split('+').map(str::trim) {
        if !have.iter().any(|known| known == lang) {
            bail!("No text recognition data for “{lang}”. Install it with: sudo pacman -S tesseract-data-{lang}");
        }
    }
    let folder = tempfile::tempdir()?;
    let big = folder.path().join("big.png");
    // Screen text is small for the recognizer, which expects print at 300 dpi.
    run(Command::new("magick").arg(path).args(["-alpha", "remove", "-colorspace", "Gray", "-resize", "300%"]).arg(&big))?;
    // The person picked one block of text (6). Left to itself, it splits lists and code into columns.
    let text = run(tesseract(2).arg(&big).arg("stdout").args(["-l", languages, "--dpi", "288", "--psm", "6"]))?;
    Ok(String::from_utf8_lossy(&text).replace('\u{c}', "").trim().to_string())
}

/// Asks the person to click a color on the screen.
pub fn pick_color() -> Result<Option<[u8; 3]>> {
    let picked = block_on(async { Color::pick().send().await?.response() });
    Ok(answer(picked)?.map(|color| [color.red(), color.green(), color.blue()].map(|part| (part.clamp(0., 1.) * 255.).round() as u8)))
}

// Scrolling pages

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Nothing moved.
    Same,
    /// The page moved up by this many rows.
    Added(u32),
    /// This picture shares too little with the last one.
    Lost,
}

/// Joins overlapping pictures of a page as it scrolls.
pub struct Stitcher {
    width: u32,
    height: u32,
    rows: Vec<u8>,
    last: Rows,
}

/// One picture as brightness samples, for comparing.
struct Rows {
    samples: Vec<u8>,
    across: usize,
    /// How much there is to see in each row. Blank rows match anywhere, so they don’t count.
    detail: Vec<u32>,
}

impl Rows {
    fn new(shot: &RgbImage) -> Self {
        const STEP: usize = 4;
        let (width, height) = (shot.width() as usize, shot.height() as usize);
        // The scroll bar at the right edge moves the other way.
        let used = width - (width / 25).max(18).min(width / 2);
        let across = (used / STEP).max(1);
        let mut samples = Vec::with_capacity(across * height);
        for row in shot.as_raw().chunks_exact(width * 3) {
            samples.extend((0..across).map(|i| {
                let part = &row[i * STEP * 3..((i + 1) * STEP * 3).min(row.len())];
                (part.iter().map(|&v| u32::from(v)).sum::<u32>() / part.len() as u32) as u8
            }));
        }
        let detail = samples.chunks_exact(across).map(|row| row.windows(2).map(|pair| u32::from(pair[0].abs_diff(pair[1]))).sum()).collect();
        Self { samples, across, detail }
    }

    fn row(&self, y: usize) -> &[u8] {
        &self.samples[y * self.across..(y + 1) * self.across]
    }
}

fn difference(a: &[u8], b: &[u8]) -> f32 {
    a.iter().zip(b).map(|(a, b)| u32::from(a.abs_diff(*b))).sum::<u32>() as f32 / a.len() as f32
}

const TALLEST: usize = 40_000;

impl Stitcher {
    pub fn new(first: &RgbImage) -> Self {
        Self { width: first.width(), height: first.height(), rows: first.as_raw().clone(), last: Rows::new(first) }
    }

    pub fn push(&mut self, shot: &RgbImage) -> Step {
        if (shot.width(), shot.height()) != (self.width, self.height) {
            return Step::Lost;
        }
        let (new, height) = (Rows::new(shot), self.height as usize);
        let same = |y: &usize| difference(self.last.row(*y), new.row(*y)) < 0.4;
        // Bars that stay in place while the page moves under them.
        let head = (0..height).take_while(same).count();
        if head == height {
            return Step::Same;
        }
        let tail = (0..height).rev().take_while(same).count();
        let body = height - head - tail;
        // A blinking cursor or a small animation isn’t scrolling.
        if body < (height / 10).max(30) {
            return Step::Same;
        }
        let least = (body / 12).max(20);
        let mut best: Option<(f32, u64, usize)> = None;
        for by in 1..body.saturating_sub(least) {
            let (mut weights, mut total) = (0u64, 0f64);
            for y in (head..height - tail - by).step_by(2) {
                let weight = self.last.detail[y + by].max(new.detail[y]);
                if weight > 0 {
                    weights += u64::from(weight);
                    total += f64::from(weight) * f64::from(difference(self.last.row(y + by), new.row(y)));
                }
            }
            if weights < 400 {
                continue;
            }
            let cost = (total / weights as f64) as f32;
            // Near ties go to the match with more to go on.
            if best.is_none_or(|(least, most, _)| cost < least - 0.3 || (cost < least + 0.3 && weights > most)) {
                best = Some((cost, weights, by));
            }
        }
        let Some((_, _, by)) = best.filter(|(cost, _, _)| *cost < 3.) else { return Step::Lost };
        let line = self.width as usize * 3;
        self.rows.truncate(self.rows.len() - tail * line);
        self.rows.extend_from_slice(&shot.as_raw()[(height - tail - by) * line..]);
        self.last = new;
        Step::Added(by as u32)
    }

    pub fn height(&self) -> u32 {
        (self.rows.len() / (self.width as usize * 3)) as u32
    }

    pub fn finish(self) -> RgbImage {
        let height = self.height();
        RgbImage::from_raw(self.width, height, self.rows).expect("the rows are whole")
    }
}

fn open_rgb(path: &Path) -> Result<RgbImage> {
    Ok(image::open(path).context("could not read the picture")?.into_rgb8())
}

pub struct Scrolled {
    /// Whether the page moved too far between two pictures, so the end is missing.
    pub cut: bool,
    pub joined: usize,
}

/// Takes pictures of an area while the person scrolls, until the page rests for a while.
pub fn scroll_capture(area: Area, folder: &Path, dest: &Path, stop: &AtomicBool) -> Result<Option<Scrolled>> {
    let shot = folder.join("part.png");
    let take = || -> Result<Option<RgbImage>> {
        let _ = std::fs::remove_file(&shot);
        if !shoot(Target::Display, false, &shot)? {
            return Ok(None);
        }
        Ok(Some(imageops::crop_imm(&open_rgb(&shot)?, area.x, area.y, area.width, area.height).to_image()))
    };
    let Some(first) = take()? else { return Ok(None) };
    let mut page = Stitcher::new(&first);
    let (mut joined, mut lost) = (1, 0);
    let mut moved = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(150));
        let Some(next) = take()? else { break };
        match page.push(&next) {
            Step::Added(_) => {
                joined += 1;
                lost = 0;
                moved = Instant::now();
            }
            Step::Lost => lost += 1,
            Step::Same => {}
        }
        let patience = if joined == 1 { 12 } else { 3 };
        if moved.elapsed() > Duration::from_secs(patience) || page.height() as usize > TALLEST {
            break;
        }
    }
    page.finish().save(dest)?;
    Ok(Some(Scrolled { cut: lost > 1, joined }))
}

/// A copy small enough for the graphics card to show. Very tall pictures can’t be shown whole.
pub fn preview(path: &Path, dest: &Path) -> Result<(u32, u32)> {
    let size = image::image_dimensions(path)?;
    if size.0.max(size.1) > 8000 {
        run(Command::new("magick").arg(path).args(["-resize", "8000x8000>"]).arg(dest))?;
    } else if std::fs::hard_link(path, dest).is_err() {
        std::fs::copy(path, dest)?;
    }
    Ok(size)
}

// Recording

pub struct Source {
    pub id: String,
    pub name: String,
    /// What the computer plays, rather than a microphone.
    pub playback: bool,
}

/// Sound sources, the default microphone first.
pub fn sources() -> Result<Vec<Source>> {
    let pactl = |args: &[&str]| {
        run(Command::new("pactl").args(args)).map_err(|err| if err.to_string().contains("pa_context_connect") { anyhow!("The sound system isn’t running, so there is nothing to record from") } else { err })
    };
    let list: serde_json::Value = serde_json::from_slice(&pactl(&["-f", "json", "list", "sources"])?)?;
    let default = String::from_utf8_lossy(&pactl(&["get-default-source"]).unwrap_or_default()).trim().to_string();
    let mut sources: Vec<Source> = list
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|source| {
            let id = source["name"].as_str()?.to_string();
            let playback = source["monitor_source"].as_str().is_some_and(|of| !of.is_empty()) || id.ends_with(".monitor");
            let name = source["description"].as_str().unwrap_or(&id);
            let name = match name.strip_prefix("Monitor of ") {
                Some(of) if playback => format!("Sound playing on {of}"),
                _ => name.to_string(),
            };
            Some(Source { id, name, playback })
        })
        .collect();
    sources.sort_by_key(|source| (source.playback, source.id != default));
    Ok(sources)
}

/// A hidden folder for a recording in progress, next to where the result goes. The name holds
/// our process, so [`rescue`] can tell a crash from a recording that still runs.
pub fn recording_folder(root: &Path) -> Result<tempfile::TempDir> {
    std::fs::create_dir_all(root).and_then(|()| tempfile::Builder::new().prefix(&format!(".recording-{}-", std::process::id())).tempdir_in(root)).with_context(|| format!("could not write to {}", format::tilde(root)))
}

/// Saves recordings that a crash or a sudden exit left behind.
pub fn rescue(root: &Path) -> Vec<PathBuf> {
    let mut saved = Vec::new();
    for entry in std::fs::read_dir(root).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(pid) = name.strip_prefix(".recording-").and_then(|rest| rest.split('-').next()?.parse::<u32>().ok()) else { continue };
        if pid == std::process::id() || std::fs::read_to_string(format!("/proc/{pid}/comm")).is_ok_and(|comm| comm.trim() == "toolshed") {
            continue;
        }
        let parts = walkdir::WalkDir::new(entry.path()).sort_by_file_name().into_iter().flatten();
        let parts = parts.filter(|part| part.metadata().is_ok_and(|meta| meta.is_file() && meta.len() > 1000)).map(|part| part.into_path());
        let parts: Vec<PathBuf> = parts.filter(|part| ["wav", "mkv"].contains(&format::extension(part).as_str())).collect();
        let mut kept = 0;
        for part in &parts {
            let made = part.metadata().and_then(|meta| meta.modified()).map(chrono::DateTime::<chrono::Local>::from).unwrap_or_default();
            let dest = free_path(root, &format!("Recording {}.{}", made.format("%Y-%m-%d %H.%M.%S"), format::extension(part)));
            if std::fs::rename(part, &dest).is_ok() {
                kept += 1;
                saved.push(dest);
            }
        }
        if kept == parts.len() {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
    saved
}

pub enum RecordEvent {
    Started,
    /// Loudness from 0 to 1, and the seconds recorded so far.
    Level(f32, f64),
    /// `None` when the person cancelled the desktop’s dialog.
    Finished(Result<Option<PathBuf>, String>),
}

/// A recording in progress. Dropping it stops it.
pub struct Recorder {
    pub events: async_channel::Receiver<RecordEvent>,
    control: Arc<Control>,
    thread: Option<JoinHandle<()>>,
}

struct Control {
    pid: Mutex<Option<Pid>>,
    /// Closed to ask for the end.
    stop: async_channel::Sender<()>,
    stopped: async_channel::Receiver<()>,
}

impl Control {
    fn stop(&self) {
        self.stop.close();
        if let Some(pid) = *self.pid.lock().unwrap() {
            // Both ffmpeg and GStreamer finish their file on an interrupt.
            let _ = kill_process(pid, Signal::INT);
        }
    }

    /// Starts a program that `stop` will end. It also ends if Toolshed goes away.
    fn spawn(&self, cmd: &mut Command, share: Option<&OwnedFd>) -> Result<Child> {
        let program = cmd.get_program().to_string_lossy().into_owned();
        if let Some(fd) = share.map(AsRawFd::as_raw_fd) {
            // Safety: one system call between fork and exec, on a descriptor the caller still owns.
            unsafe {
                cmd.pre_exec(move || Ok(rustix::io::fcntl_setfd(BorrowedFd::borrow_raw(fd), rustix::io::FdFlags::empty())?));
            }
        }
        end_with_us(cmd);
        let mut pid = self.pid.lock().unwrap();
        if self.stopped.is_closed() {
            bail!("Stopped");
        }
        let child = cmd.stdin(Stdio::null()).spawn().map_err(|err| missing_program(&program, err))?;
        *pid = Some(Pid::from_child(&child));
        Ok(child)
    }

    fn wait(&self, mut child: Child) -> std::io::Result<std::process::ExitStatus> {
        let mut asked: Option<Instant> = None;
        loop {
            {
                // The id is forgotten before it can be reused.
                let mut pid = self.pid.lock().unwrap();
                if let Some(status) = child.try_wait()? {
                    *pid = None;
                    return Ok(status);
                }
            }
            if self.stopped.is_closed() && asked.get_or_insert_with(Instant::now).elapsed() > Duration::from_secs(10) {
                child.kill()?;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Recorder {
    fn start(work: impl FnOnce(&Control, &async_channel::Sender<RecordEvent>) -> Result<Option<PathBuf>> + Send + 'static) -> Self {
        let (tx, events) = async_channel::unbounded();
        let (stop, stopped) = async_channel::bounded(1);
        let control = Arc::new(Control { pid: Mutex::new(None), stop, stopped });
        let shared = control.clone();
        let thread = std::thread::spawn(move || {
            let result = work(&shared, &tx).map_err(|err| format!("{err:#}"));
            let _ = tx.send_blocking(RecordEvent::Finished(result));
        });
        Self { events, control, thread: Some(thread) }
    }

    pub fn stop(&self) {
        self.control.stop();
    }

    /// Stops and waits until the file is complete.
    pub fn finish(mut self) {
        self.stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Reads a program's errors in the background, so a full pipe can't block it.
fn errors(child: &mut Child) -> JoinHandle<String> {
    let mut pipe = child.stderr.take().expect("stderr is piped");
    std::thread::spawn(move || {
        let mut text = Vec::new();
        let _ = pipe.read_to_end(&mut text);
        String::from_utf8_lossy(&text).lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or("it stopped without a reason").to_string()
    })
}

/// Records sound to a WAV file until stopped.
pub fn record_audio(source: String, stereo: bool, dest: PathBuf) -> Recorder {
    Recorder::start(move |control, tx| {
        const METER_RATE: f64 = 8000.;
        let mut cmd = Command::new("ffmpeg");
        cmd.args(["-hide_banner", "-nostdin", "-v", "error", "-y", "-f", "pulse", "-name", "Toolshed", "-fragment_size", "4096", "-i", &source]);
        cmd.args(["-map", "0:a", "-ac", if stereo { "2" } else { "1" }, "-c:a", "pcm_s16le", "-rf64", "auto"]).arg(&dest);
        cmd.args(["-map", "0:a", "-ac", "1", "-ar", "8000", "-f", "s16le", "-flush_packets", "1", "pipe:1"]);
        let mut child = control.spawn(cmd.stdout(Stdio::piped()).stderr(Stdio::piped()), None)?;
        let errors = errors(&mut child);
        let mut meter = child.stdout.take().expect("stdout is piped");
        let mut buffer = [0u8; 800];
        let mut samples = 0usize;
        // Whole reads keep the two bytes of each sample together.
        while meter.read_exact(&mut buffer).is_ok() {
            if samples == 0 {
                let _ = tx.send_blocking(RecordEvent::Started);
            }
            samples += buffer.len() / 2;
            let peak = buffer.as_chunks().0.iter().map(|pair| i16::from_le_bytes(*pair).unsigned_abs()).max().unwrap_or(0);
            let _ = tx.send_blocking(RecordEvent::Level(f32::from(peak) / 32768., samples as f64 / METER_RATE));
        }
        drop(meter);
        control.wait(child)?;
        let why = errors.join().unwrap_or_default();
        if length(&dest).is_err() {
            bail!("Nothing was recorded: {why}");
        }
        Ok(Some(dest))
    })
}

/// Joins the parts of a recording, in the folder that holds them, into one file in `folder`.
pub fn join_audio(parts: &[PathBuf], format: &str, folder: &Path, name: &str) -> Result<PathBuf> {
    let work = parts.first().and_then(|part| part.parent()).context("Nothing was recorded")?;
    let list: String = parts.iter().map(|part| format!("file '{}'\n", format::file_name(part))).collect();
    std::fs::write(work.join("list.txt"), list)?;
    let ext = format.to_lowercase();
    let out = format!("joined.{ext}");
    let codec: &[&str] = match format {
        "WAV" => &["-c:a", "pcm_s16le", "-rf64", "auto"],
        "FLAC" => &["-c:a", "flac"],
        "MP3" => &["-c:a", "libmp3lame", "-q:a", "2"],
        "Opus" => &["-c:a", "libopus", "-b:a", "96k"],
        _ => &["-c:a", "aac", "-b:a", "160k"],
    };
    run(ffmpeg().current_dir(work).args(["-f", "concat", "-i", "list.txt"]).args(codec).arg(&out))?;
    let out = work.join(out);
    let expected: f64 = parts.iter().filter_map(|part| length(part).ok()).sum();
    if length(&out)? < expected - 1. {
        bail!("The joined recording is too short");
    }
    let dest = free_path(folder, &format!("{name}.{ext}"));
    std::fs::rename(&out, &dest)?;
    Ok(dest)
}

#[derive(Clone)]
pub struct ScreenOptions {
    pub target: Target,
    pub fps: u32,
    /// The longest height, or none to keep the size.
    pub limit: Option<u32>,
    pub pointer: bool,
    pub system: bool,
    pub microphone: bool,
}

/// Records the screen to an MP4 file in `folder` until stopped.
pub fn record_screen(options: ScreenOptions, folder: PathBuf, name: String) -> Recorder {
    Recorder::start(move |control, tx| {
        let work = recording_folder(&folder)?;
        let raw = work.path().join("raw.mkv");
        let started = if on_wayland() { cast_wayland(control, tx, &options, work.path(), &raw)? } else { cast_x11(control, tx, &options, &raw)? };
        if !started {
            return Ok(None);
        }
        let out = work.path().join("out.mp4");
        run(ffmpeg().arg("-i").arg(&raw).args(["-map", "0", "-c:v", "copy", "-c:a", "aac", "-b:a", "192k", "-movflags", "+faststart"]).arg(&out)).or_else(|err| {
            // The recording itself is worth more than the format.
            let saved = free_path(&folder, &format!("{name}.mkv"));
            std::fs::rename(&raw, &saved)?;
            Err(err.context(format!("The recording is saved as {}, but could not be turned into MP4", format::file_name(&saved))))
        })?;
        let dest = free_path(&folder, &format!("{name}.mp4"));
        std::fs::rename(&out, &dest)?;
        Ok(Some(dest))
    })
}

fn even(value: u32) -> u32 {
    (value / 2 * 2).max(2)
}

/// Waits for a recording program that has started, and checks that it left something.
fn finish_cast(control: &Control, mut child: Child, raw: &Path) -> Result<bool> {
    let errors = errors(&mut child);
    control.wait(child)?;
    let why = errors.join().unwrap_or_default();
    // ffprobe finds no length in a file cut short, so the size decides.
    if raw.metadata().map_or(0, |meta| meta.len()) < 2000 {
        bail!("Nothing was recorded: {why}");
    }
    Ok(true)
}

fn cast_x11(control: &Control, tx: &async_channel::Sender<RecordEvent>, options: &ScreenOptions, raw: &Path) -> Result<bool> {
    let area = match options.target {
        Target::Area | Target::Window => match pick_x11()? {
            Some(area) => Some(area),
            None => return Ok(false),
        },
        _ => None,
    };
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-hide_banner", "-nostdin", "-v", "error", "-y"]);
    let sounds: Vec<&str> = [(options.system, "@DEFAULT_MONITOR@"), (options.microphone, "@DEFAULT_SOURCE@")].iter().filter(|(on, _)| *on).map(|(_, id)| *id).collect();
    grab_x11(&mut cmd, area, options.pointer, options.fps);
    for sound in &sounds {
        cmd.args(["-f", "pulse", "-name", "Toolshed", "-i", sound]);
    }
    let scale = match options.limit {
        Some(limit) => format!("scale=-2:'trunc(min(ih,{limit})/2)*2'"),
        None => "crop=trunc(iw/2)*2:trunc(ih/2)*2".into(),
    };
    let mut graph = format!("[0:v]{scale},format=yuv420p[v]");
    match sounds.len() {
        0 => {}
        1 => graph += ";[1:a]anull[a]",
        _ => graph += ";[1:a][2:a]amix=inputs=2:normalize=0,alimiter=limit=0.95:level=0[a]",
    }
    cmd.args(["-filter_complex", &graph, "-map", "[v]", "-c:v", "libx264", "-preset", "veryfast", "-crf", "20"]);
    if !sounds.is_empty() {
        cmd.args(["-map", "[a]", "-c:a", "pcm_s16le"]);
    }
    let child = control.spawn(cmd.arg(raw).stdout(Stdio::null()).stderr(Stdio::piped()), None)?;
    let _ = tx.send_blocking(RecordEvent::Started);
    finish_cast(control, child, raw)
}

fn cast_wayland(control: &Control, tx: &async_channel::Sender<RecordEvent>, options: &ScreenOptions, work: &Path, raw: &Path) -> Result<bool> {
    for (element, package) in [("pipewiresrc", "gst-plugin-pipewire"), ("x264enc", "gst-plugins-ugly"), ("matroskamux", "gst-plugins-good"), ("videoconvert", "gst-plugins-base")] {
        let found = Command::new("gst-inspect-1.0").args(["--exists", element]).stdout(Stdio::null()).stderr(Stdio::null()).status();
        let found = found.map_err(|err| if err.kind() == std::io::ErrorKind::NotFound { anyhow!("GStreamer isn’t installed. Install it with: sudo pacman -S gstreamer gst-plugin-pipewire gst-plugins-ugly") } else { err.into() })?;
        if !found.success() {
            bail!("GStreamer is missing a part. Install it with: sudo pacman -S {package}");
        }
    }
    block_on(async {
        let ask = async {
            let portal = Screencast::new().await?;
            let session = portal.create_session(Default::default()).await?;
            let kind = if options.target == Target::Window { SourceType::Window } else { SourceType::Monitor };
            let cursor = if options.pointer { CursorMode::Embedded } else { CursorMode::Hidden };
            portal.select_sources(&session, SelectSourcesOptions::default().set_cursor_mode(cursor).set_sources(ashpd::enumflags2::BitFlags::from(kind)).set_multiple(false)).await?;
            let streams = portal.start(&session, None, Default::default()).await?.response()?;
            Ok::<_, ashpd::Error>(Some((portal, session, streams)))
        };
        // Stop also works while the desktop's dialog is open.
        let stopped = async {
            let _ = control.stopped.recv().await;
            Ok(None)
        };
        let Some((portal, session, streams)) = answer(or(ask, stopped).await)?.flatten() else { return Ok(false) };
        let node = streams.streams().first().context("The desktop shared no screen")?.pipe_wire_node_id();

        let connect = async || portal.open_pipe_wire_remote(&session, Default::default()).await.context("PipeWire didn’t connect");
        // One frame tells the size in pixels. The size the portal gives is before display scaling.
        let frame = work.join("frame.png");
        let remote = connect().await?;
        let mut cmd = Command::new("gst-launch-1.0");
        cmd.args(["-q", "pipewiresrc", &format!("fd={}", remote.as_raw_fd()), &format!("path={node}"), "num-buffers=1", "always-copy=true", "!", "videoconvert", "!", "pngenc", "!", "filesink"]);
        cmd.arg(format!("location={}", frame.display())).stdout(Stdio::null()).stderr(Stdio::piped());
        let mut child = control.spawn(&mut cmd, Some(&remote))?;
        let why = errors(&mut child);
        control.wait(child)?;
        let Ok((width, height)) = image::image_dimensions(&frame) else { bail!("The screen could not be read: {}", why.join().unwrap_or_default()) };
        drop(remote);
        let shrink = options.limit.map_or(1., |limit| (f64::from(limit) / f64::from(height)).min(1.));
        let (width, height) = (even((f64::from(width) * shrink).round() as u32), even((f64::from(height) * shrink).round() as u32));

        let remote = connect().await?;
        let mut cmd = Command::new("gst-launch-1.0");
        cmd.args(["-q", "-e", "matroskamux", "name=mux", "!", "filesink"]).arg(format!("location={}", raw.display()));
        cmd.args(["pipewiresrc", &format!("fd={}", remote.as_raw_fd()), &format!("path={node}")]);
        // The desktop only sends frames when something changes, so the last one is repeated.
        cmd.args(["do-timestamp=true", "always-copy=true", "keepalive-time=500", "resend-last=true", "!", "queue", "!", "videoconvert", "!", "videoscale", "add-borders=true", "!", "videorate", "!"]);
        cmd.arg(format!("video/x-raw,format=I420,width={width},height={height},framerate={}/1,pixel-aspect-ratio=1/1", options.fps));
        cmd.args(["!", "queue", "max-size-time=3000000000", "max-size-bytes=0", "max-size-buffers=0", "!", "x264enc", "speed-preset=veryfast", "pass=quant", "quantizer=20", "bframes=0", "!", "h264parse", "!", "queue", "!", "mux."]);
        let sounds: Vec<&str> = [(options.system, "@DEFAULT_MONITOR@"), (options.microphone, "@DEFAULT_SOURCE@")].iter().filter(|(on, _)| *on).map(|(_, id)| *id).collect();
        if !sounds.is_empty() {
            cmd.args(["audiomixer", "name=mix", "!", "audioconvert", "!", "audio/x-raw,format=S16LE,rate=48000,channels=2", "!", "queue", "!", "mux."]);
            for sound in sounds {
                cmd.args(["pulsesrc", "client-name=Toolshed", &format!("device={sound}"), "!", "audioconvert", "!", "audioresample", "!", "queue", "max-size-time=2000000000", "!", "mix."]);
            }
        }
        let child = control.spawn(cmd.stdout(Stdio::null()).stderr(Stdio::piped()), Some(&remote))?;
        let _ = tx.send_blocking(RecordEvent::Started);
        let result = finish_cast(control, child, raw);
        let _ = session.close().await;
        result
    })
}

// Colors

pub fn hex([r, g, b]: [u8; 3]) -> String {
    format!("#{r:02X}{g:02X}{b:02X}")
}

/// Hue in degrees, then saturation and lightness from 0 to 1.
fn hsl(rgb: [u8; 3]) -> (f64, f64, f64) {
    let [r, g, b] = rgb.map(|v| f64::from(v) / 255.);
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let (light, spread) = ((max + min) / 2., max - min);
    if spread == 0. {
        return (0., 0., light);
    }
    let hue = if max == r {
        ((g - b) / spread).rem_euclid(6.)
    } else if max == g {
        (b - r) / spread + 2.
    } else {
        (r - g) / spread + 4.
    };
    (hue * 60., spread / (1. - (2. * light - 1.).abs()), light)
}

fn from_hsl(hue: f64, saturation: f64, light: f64) -> [u8; 3] {
    let spread = saturation * (0.5 - (light - 0.5).abs());
    [0., 8., 4.].map(|n| {
        let k = (n + hue / 30.).rem_euclid(12.);
        ((light - spread * (k - 3.).min(9. - k).clamp(-1., 1.)) * 255.).round() as u8
    })
}

/// Lightness from 0 to 1, chroma, and hue in degrees.
fn oklch(rgb: [u8; 3]) -> (f64, f64, f64) {
    let [r, g, b] = rgb.map(|v| {
        let v = f64::from(v) / 255.;
        if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    });
    let l = (0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b).cbrt();
    let m = (0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b).cbrt();
    let s = (0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b).cbrt();
    let light = 0.2104542553 * l + 0.7936177850 * m - 0.0040720468 * s;
    let a = 1.9779984951 * l - 2.4285922050 * m + 0.4505937099 * s;
    let b = 0.0259040371 * l + 0.7827717662 * m - 0.8086757660 * s;
    let chroma = a.hypot(b);
    (light, chroma, if chroma < 0.0004 { 0. } else { b.atan2(a).to_degrees().rem_euclid(360.) })
}

fn from_oklch(light: f64, chroma: f64, hue: f64) -> [u8; 3] {
    let (a, b) = (chroma * hue.to_radians().cos(), chroma * hue.to_radians().sin());
    let l = (light + 0.3963377774 * a + 0.2158037573 * b).powi(3);
    let m = (light - 0.1055613458 * a - 0.0638541728 * b).powi(3);
    let s = (light - 0.0894841775 * a - 1.2914855480 * b).powi(3);
    [
        4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s,
        -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s,
        -0.0041960863 * l - 0.7034186147 * m + 1.7076147010 * s,
    ]
    .map(|v| ((if v <= 0.0031308 { v * 12.92 } else { 1.055 * v.powf(1. / 2.4) - 0.055 }).clamp(0., 1.) * 255.).round() as u8)
}

/// Every way to write a color, with its name.
pub fn color_codes(rgb: [u8; 3]) -> Vec<(&'static str, String)> {
    let [r, g, b] = rgb;
    let part = |v: u8| format!("{:.3}", f64::from(v) / 255.);
    let (h, s, l) = hsl(rgb);
    let (ol, oc, oh) = oklch(rgb);
    let plain = hex(rgb).trim_start_matches('#').to_string();
    vec![
        ("HEX", hex(rgb)),
        ("RGB", format!("rgb({r}, {g}, {b})")),
        ("HSL", format!("hsl({h:.0}, {:.0}%, {:.0}%)", s * 100., l * 100.)),
        ("OKLCH", format!("oklch({:.1}% {oc:.3} {oh:.1})", ol * 100.)),
        ("CSS", format!("--color: {};", hex(rgb).to_lowercase())),
        ("Rust", format!("rgb(0x{})", plain.to_lowercase())),
        ("SwiftUI", format!("Color(red: {}, green: {}, blue: {})", part(r), part(g), part(b))),
        ("Kotlin", format!("Color(0xFF{plain})")),
    ]
}

/// Reads a color typed as HEX, `rgb()`, `hsl()`, `oklch()` or three numbers.
pub fn parse_color(text: &str) -> Option<[u8; 3]> {
    let text = text.trim().to_lowercase();
    let digits = text.strip_prefix('#').or_else(|| text.strip_prefix("0x")).unwrap_or(&text);
    if [3, 6].contains(&digits.len()) && digits.chars().all(|c| c.is_ascii_hexdigit()) {
        let wide: String = if digits.len() == 3 { digits.chars().flat_map(|c| [c, c]).collect() } else { digits.into() };
        let value = u32::from_str_radix(&wide, 16).ok()?;
        return Some([(value >> 16) as u8, (value >> 8) as u8, value as u8]);
    }
    let (kind, inside) = match text.split_once('(') {
        Some((kind, rest)) => (kind.trim(), rest.strip_suffix(')')?),
        None => ("rgb", text.as_str()),
    };
    // Transparency is left out.
    let inside = inside.split('/').next()?;
    let words: Vec<&str> = inside.split([',', ' ']).filter(|word| !word.is_empty()).collect();
    if !(3..=4).contains(&words.len()) {
        return None;
    }
    let number = |i: usize, percent: f64| -> Option<f64> {
        let word = words[i].trim_end_matches("deg");
        let value = match word.strip_suffix('%') {
            Some(word) => word.parse::<f64>().ok()? / 100. * percent,
            None => word.parse().ok()?,
        };
        (value.is_finite() && value >= 0.).then_some(value)
    };
    match kind {
        "rgb" | "rgba" => {
            let parts = [number(0, 255.)?, number(1, 255.)?, number(2, 255.)?];
            parts.iter().all(|v| *v <= 255.).then(|| parts.map(|v| v.round() as u8))
        }
        "hsl" | "hsla" => {
            let share = |i: usize| number(i, 100.).filter(|v| *v <= 100.).map(|v| v / 100.);
            Some(from_hsl(number(0, 360.)?, share(1)?, share(2)?))
        }
        "oklch" => Some(from_oklch(number(0, 1.)?.min(1.), number(1, 0.4)?, number(2, 360.)?)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::{Rng, SeedableRng, rngs::StdRng};

    /// A long page with text-like rows, blank gaps and repeats.
    fn page(height: u32) -> RgbImage {
        let mut rng = StdRng::seed_from_u64(7);
        let mut page = RgbImage::from_pixel(300, height, image::Rgb([250; 3]));
        let mut y = 10;
        while y + 12 < height {
            for x in (10..rng.random_range(60..270)).step_by(5) {
                let (w, h) = (rng.random_range(1..4), rng.random_range(4..12));
                for (dx, dy) in (0..w).flat_map(|dx| (0..h).map(move |dy| (dx, dy))) {
                    page.put_pixel(x + dx, y + dy, image::Rgb([30, 30, 40]));
                }
            }
            y += if rng.random_bool(0.2) { 90 } else { 20 };
        }
        page
    }

    /// What the screen shows of a page: a bar on top, one at the bottom, and a scroll bar.
    fn view(page: &RgbImage, at: u32) -> RgbImage {
        RgbImage::from_fn(300, 400, |x, y| match (x, y) {
            (_, 0..40) => image::Rgb([60, (x % 200) as u8, 90]),
            (_, 380..) => image::Rgb([(x % 90) as u8, 20, 20]),
            (292.., _) => image::Rgb([if (y / 40) == at / 200 { 90 } else { 200 }; 3]),
            _ => *page.get_pixel(x, at + y - 40),
        })
    }

    #[test]
    fn scrolled_page_is_whole() {
        let page = page(2000);
        let mut stitcher = Stitcher::new(&view(&page, 0));
        let mut at = 0;
        for by in [0, 57, 130, 3, 260, 0, 211, 90, 301] {
            at += by;
            assert_eq!(stitcher.push(&view(&page, at)), if by == 0 { Step::Same } else { Step::Added(by) });
        }
        let joined = stitcher.finish();
        assert_eq!(joined.height(), 400 + at);
        for y in 40..40 + 340 + at {
            for x in 0..290 {
                assert_eq!(joined.get_pixel(x, y), page.get_pixel(x, y - 40), "at {x},{y}");
            }
        }
    }

    #[test]
    fn a_jump_is_noticed() {
        let page = page(2000);
        let mut stitcher = Stitcher::new(&view(&page, 0));
        assert_eq!(stitcher.push(&view(&page, 900)), Step::Lost);
        assert_eq!(stitcher.push(&view(&page, 100)), Step::Added(100));
    }

    #[test]
    fn colors_read_back() {
        for rgb in [[0, 0, 0], [255, 255, 255], [20, 125, 255], [240, 85, 79], [128, 128, 128], [1, 2, 3]] {
            for (name, code) in color_codes(rgb).iter().take(4) {
                let back = parse_color(code).unwrap_or_else(|| panic!("{code} should read"));
                let slack = if *name == "HSL" { 3 } else { 1 };
                assert!(rgb.iter().zip(back).all(|(a, b)| a.abs_diff(b) <= slack), "{code} gave {back:?} for {rgb:?}");
            }
        }
        for bad in ["", "#12", "red-ish", "rgb(1,2)", "rgb(300,0,0)", "#12345g"] {
            assert_eq!(parse_color(bad), None, "{bad:?}");
        }
    }
}
