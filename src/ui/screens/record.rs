//! Record Audio and Record Screen.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui::{Bounds, Context, Entity, FontWeight, IntoElement, Task, Window, canvas, div, fill, point, prelude::*, px, size};
use tempfile::TempDir;

use super::capture::aside;
use crate::catalog::Tool;
use crate::format;
use crate::jobs::free_path;
use crate::options::{Group, Opt};
use crate::store::{OutputKind, Store};
use crate::theme::{Theme, theme};
use crate::tools::capture::{RecordEvent, Recorder, ScreenOptions, Source, Target, join_audio, on_wayland, record_audio, record_screen, recording_folder, rescue, sources};
use super::capture::show_window;
use crate::ui::home::tool_page;
use crate::ui::options_panel::OptionsPanel;
use crate::ui::widgets::{GAP, SIDEBAR, button, card, heading, icon, small, soft_card, title, toast, toast_error};

fn stamp() -> impl std::fmt::Display {
    chrono::Local::now().format("%Y-%m-%d %H.%M.%S")
}

fn timer(seconds: f64) -> String {
    let s = seconds as u64;
    format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

/// Brings back a recording that was running when Toolshed last ended.
fn look_for_lost(cx: &mut gpui::App) {
    let folders = Store::get(cx).destinations().folders();
    cx.spawn(async move |cx| {
        let found = aside(move || {
            let mut saved = Vec::new();
            for folder in folders {
                saved.extend(rescue(&folder));
                if !saved.is_empty() {
                    break;
                }
            }
            saved
        })
        .await;
        if let Some(path) = found.into_iter().next() {
            cx.update(|cx| toast(format!("Saved an unfinished recording as {}", format::file_name(&path)), Some(path), cx));
        }
    })
    .detach();
}

/// The recordings made since the tool was opened.
fn results(saved: &[PathBuf], t: &Theme) -> impl IntoElement + use<> {
    soft_card(t).flex_none().p(px(16.)).flex().flex_col().gap(px(9.)).child(small("Saved", t.text_soft).font_weight(FontWeight::MEDIUM)).children(saved.iter().rev().take(3).enumerate().map(|(i, path)| {
        let (open, folder) = (path.clone(), path.parent().map(Path::to_path_buf).unwrap_or_default());
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(icon("circle-check", 16., t.green))
            .child(div().flex_1().min_w(px(0.)).truncate().text_size(px(13.)).child(format::file_name(path)))
            .child(small(format::size(path.metadata().map_or(0, |meta| meta.len())), t.text_soft))
            .child(button(("open", i), "Open").on_click(move |_, _, cx| cx.open_with_system(&open)))
            .child(button(("folder", i), "").icon("folder").on_click(move |_, _, cx| cx.open_with_system(&folder)))
    }))
}

// Sound

static AUDIO_OPTIONS: &[Group] = &[Group {
    title: "",
    opts: &[Opt::menu("format", "Save as", &["M4A", "MP3", "WAV", "FLAC", "Opus"], 0), Opt::seg("channels", "Channels", &["Mono", "Stereo"], 0)],
    note: "Mono suits a voice. The recording is saved to your results folder when you press Stop.",
}];

/// How many bars of sound are kept on screen.
const BARS: usize = 90;

pub struct RecordAudioView {
    tool: &'static Tool,
    options: Entity<OptionsPanel>,
    sources: Vec<Source>,
    problem: Option<String>,
    source: String,
    recorder: Option<Recorder>,
    /// Whether the running part ends in a pause rather than a finished file.
    pausing: bool,
    saving: bool,
    /// Finished parts, one more after each pause, in a hidden folder next to where the result goes.
    parts: Vec<PathBuf>,
    work: Option<TempDir>,
    /// Seconds in finished parts, and in the current one.
    before: f64,
    now: f64,
    levels: VecDeque<f32>,
    saved: Vec<PathBuf>,
}

impl RecordAudioView {
    pub fn new(tool: &'static Tool, cx: &mut Context<Self>) -> Self {
        let options = cx.new(|cx| OptionsPanel::new("Options", "Used for the next recording.", AUDIO_OPTIONS, cx));
        let mut view = Self {
            tool,
            options,
            sources: Vec::new(),
            problem: None,
            source: String::new(),
            recorder: None,
            pausing: false,
            saving: false,
            parts: Vec::new(),
            work: None,
            before: 0.,
            now: 0.,
            levels: VecDeque::new(),
            saved: Vec::new(),
        };
        view.refresh(cx);
        look_for_lost(cx);
        view
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let found = aside(sources).await;
            let _ = this.update(cx, |this, cx| {
                match found {
                    Ok(found) => {
                        if !found.iter().any(|source| source.id == this.source) {
                            this.source = found.first().map(|source| source.id.clone()).unwrap_or_default();
                        }
                        this.problem = found.is_empty().then(|| "No microphone found. Connect one, then press the refresh button.".into());
                        this.sources = found;
                    }
                    Err(err) => this.problem = Some(format!("{err:#}")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn record(&mut self, cx: &mut Context<Self>) {
        if self.recorder.is_some() || self.saving {
            return;
        }
        if self.work.is_none() {
            match recording_folder(&Store::get(cx).destination_for(OutputKind::Audio)) {
                Ok(work) => self.work = Some(work),
                Err(err) => return toast_error(format!("{err:#}"), cx),
            }
            self.before = 0.;
            self.levels.clear();
        }
        let Some(work) = &self.work else { return };
        let stereo = self.options.read(cx).opts().get("channels") == "Stereo";
        let recorder = record_audio(self.source.clone(), stereo, work.path().join(format!("part{}.wav", self.parts.len())));
        let events = recorder.events.clone();
        self.recorder = Some(recorder);
        self.pausing = false;
        self.now = 0.;
        cx.spawn(async move |this, cx| {
            while let Ok(event) = events.recv().await {
                let _ = this.update(cx, |this, cx| this.on_event(event, cx));
            }
        })
        .detach();
        cx.notify();
    }

    fn on_event(&mut self, event: RecordEvent, cx: &mut Context<Self>) {
        match event {
            RecordEvent::Started => {}
            RecordEvent::Level(level, seconds) => {
                self.now = seconds;
                self.levels.push_back(level);
                if self.levels.len() > BARS {
                    self.levels.pop_front();
                }
            }
            RecordEvent::Finished(result) => {
                self.recorder = None;
                self.before += std::mem::take(&mut self.now);
                match result {
                    Ok(part) => self.parts.extend(part),
                    Err(err) => toast_error(err, cx),
                }
                if !self.pausing {
                    self.save(cx);
                }
            }
        }
        cx.notify();
    }

    fn stop(&mut self, pause: bool, cx: &mut Context<Self>) {
        self.pausing = pause;
        match &self.recorder {
            Some(recorder) => recorder.stop(),
            None if !pause => self.save(cx),
            None => {}
        }
        cx.notify();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let parts = std::mem::take(&mut self.parts);
        let Some(work) = self.work.take() else { return };
        if parts.is_empty() {
            return;
        }
        self.saving = true;
        let format = self.options.read(cx).opts().get("format").to_string();
        cx.spawn(async move |this, cx| {
            let result = aside(move || {
                let folder = work.path().parent().map(Path::to_path_buf).unwrap_or_default();
                let name = format!("Recording {}", stamp());
                join_audio(&parts, &format, &folder, &name).map_err(|err| {
                    keep_raw(&parts, &folder);
                    err.context("The recording is saved as WAV instead")
                })
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                this.saving = false;
                match result {
                    Ok(path) => {
                        toast(format!("Saved to {}", format::tilde(&path)), Some(path.clone()), cx);
                        this.saved.push(path);
                    }
                    Err(err) => toast_error(format!("{err:#}"), cx),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

/// Moves raw recordings out of their hidden folder before it is deleted.
fn keep_raw(parts: &[PathBuf], folder: &Path) {
    for part in parts {
        let _ = std::fs::rename(part, free_path(folder, &format!("Recording {}.wav", stamp())));
    }
}

impl Drop for RecordAudioView {
    fn drop(&mut self) {
        let Some(work) = &self.work else { return };
        let mut parts = std::mem::take(&mut self.parts);
        if let Some(recorder) = self.recorder.take() {
            parts.push(work.path().join(format!("part{}.wav", parts.len())));
            recorder.finish();
        }
        keep_raw(&parts, work.path().parent().unwrap_or(work.path()));
    }
}

impl Render for RecordAudioView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        let recording = self.recorder.is_some();
        let paused = !recording && !self.parts.is_empty();
        let (label, color) = match (recording, paused, self.saving) {
            (true, ..) => ("Recording", t.red),
            (_, true, _) => ("Paused", t.orange),
            (_, _, true) => ("Saving…", t.accent_text),
            _ => ("Ready", t.text_soft),
        };
        let levels = self.levels.clone();
        let (accent, faint) = (if recording { t.red } else { t.text_faint }, t.control);
        let meter = canvas(
            |_, _, _| {},
            move |bounds, (), window, _| {
                let step = bounds.size.width / BARS as f32;
                for i in 0..BARS {
                    let level = (i + levels.len()).checked_sub(BARS).map(|ix| levels[ix]);
                    // Loudness is heard on a curve, so quiet speech still shows.
                    let height = level.map_or(px(3.), |level| (bounds.size.height * level.powf(0.55)).max(px(3.)));
                    let at = bounds.origin + point(step * i as f32, (bounds.size.height - height) / 2.);
                    window.paint_quad(fill(Bounds::new(at, size(step * 0.55, height)), if level.is_some() { accent } else { faint }).corner_radii(px(2.)));
                }
            },
        )
        .w_full()
        .h(px(130.));
        let main = card(&t)
            .flex_1()
            .min_h(px(0.))
            .p(px(20.))
            .flex()
            .flex_col()
            .items_center()
            .child(div().w_full().flex().items_center().gap(px(8.)).child(div().size(px(9.)).rounded_full().bg(color)).child(small(label, color).font_weight(FontWeight::SEMIBOLD)))
            .child(
                div()
                    .flex_1()
                    .w_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(26.))
                    .child(title(timer(self.before + self.now), 62.))
                    .child(div().w_full().max_w(px(640.)).child(meter)),
            )
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .when(recording, |d| d.child(button("pause", "Pause").icon("pause").on_click(cx.listener(|this, _, _, cx| this.stop(true, cx)))))
                    .when(paused, |d| d.child(button("resume", "Resume").icon("mic").on_click(cx.listener(|this, _, _, cx| this.record(cx)))))
                    .child(if recording || paused {
                        button("stop", "Stop and Save").primary().icon("square").on_click(cx.listener(|this, _, _, cx| this.stop(false, cx)))
                    } else {
                        button("record", "Record").primary().icon("mic").disabled(self.saving || self.source.is_empty()).on_click(cx.listener(|this, _, _, cx| this.record(cx)))
                    }),
            );
        let locked = recording || paused;
        let selected = t.selected;
        let picker = card(&t)
            .flex_1()
            .min_h(px(0.))
            .p(px(17.))
            .flex()
            .flex_col()
            .child(
                div()
                    .pb(px(8.))
                    .flex()
                    .items_center()
                    .child(heading("Record from"))
                    .child(div().flex_1())
                    .child(button("refresh", "").icon("refresh-cw").disabled(locked).on_click(cx.listener(|this, _, _, cx| this.refresh(cx)))),
            )
            .when_some(self.problem.clone(), |d, problem| d.child(small(problem, t.orange)))
            .child(div().id("sources").flex_1().min_h(px(0.)).overflow_y_scroll().children(self.sources.iter().enumerate().map(|(i, source)| {
                let id = source.id.clone();
                div()
                    .id(i)
                    .px(px(9.))
                    .py(px(8.))
                    .flex()
                    .items_center()
                    .gap(px(9.))
                    .rounded(px(9.))
                    .text_size(px(13.))
                    .when(source.id == self.source, |d| d.bg(selected))
                    .when(locked && source.id != self.source, |d| d.opacity(0.4))
                    .child(icon(if source.playback { "volume-2" } else { "mic" }, 15., t.text_soft))
                    .child(div().flex_1().min_w(px(0.)).line_height(px(16.)).child(source.name.clone()))
                    .when(!locked, |d| {
                        d.cursor_pointer().on_click(cx.listener(move |this, _, _, cx| {
                            this.source = id.clone();
                            cx.notify();
                        }))
                    })
            })));
        tool_page(self.tool, &t, cx).child(
            div()
                .flex_1()
                .min_h(px(0.))
                .flex()
                .gap(GAP)
                .child(div().flex_1().min_w(px(0.)).flex().flex_col().gap(GAP).child(main).when(!self.saved.is_empty(), |d| d.child(results(&self.saved, &t))))
                .child(div().w(SIDEBAR).flex_none().flex().flex_col().gap(GAP).child(picker).child(card(&t).h(px(230.)).flex_none().child(self.options.clone()))),
        )
    }
}

// Screen

static SCREEN_OPTIONS: &[Group] = &[
    Group {
        title: "",
        opts: &[
            Opt::menu("target", "Record", &["Display", "Window", "Area"], 0),
            Opt::toggle("system", "Computer sound", true),
            Opt::toggle("microphone", "Microphone", false),
            Opt::toggle("pointer", "Show the pointer", true),
            Opt::toggle("hide", "Hide Toolshed while recording", true),
        ],
        note: "If your desktop asks what to share, choose the display or window there. For an area on KDE, choose Share region.",
    },
    Group {
        title: "",
        opts: &[Opt::menu("limit", "Maximum size", &["Original", "1440p", "1080p", "720p"], 0), Opt::seg("fps", "Frame rate", &["30 fps", "60 fps"], 0)],
        note: "Saved as MP4 (H.264). To stop, open Toolshed again and press Stop.",
    },
];

enum Casting {
    Idle,
    /// The desktop is asking what to record.
    Asking(Recorder),
    Recording(Recorder, Instant),
    /// Finishing the file.
    Saving(Recorder),
}

pub struct RecordScreenView {
    tool: &'static Tool,
    options: Entity<OptionsPanel>,
    state: Casting,
    saved: Vec<PathBuf>,
    clock: Task<()>,
}

impl RecordScreenView {
    pub fn new(tool: &'static Tool, cx: &mut Context<Self>) -> Self {
        let options = cx.new(|cx| OptionsPanel::new("Options", "Used for the next recording.", SCREEN_OPTIONS, cx));
        look_for_lost(cx);
        Self { tool, options, state: Casting::Idle, saved: Vec::new(), clock: Task::ready(()) }
    }

    fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.state, Casting::Idle) {
            return;
        }
        let opts = self.options.read(cx).opts();
        let options = ScreenOptions {
            target: match opts.get("target") {
                "Window" => Target::Window,
                "Area" => Target::Area,
                _ => Target::Display,
            },
            fps: if opts.get("fps") == "60 fps" { 60 } else { 30 },
            limit: opts.get("limit").strip_suffix('p').and_then(|side| side.parse().ok()),
            pointer: opts.on("pointer"),
            system: opts.on("system"),
            microphone: opts.on("microphone"),
        };
        let hide = opts.on("hide");
        let root = Store::get(cx).destination_for(OutputKind::Video);
        if let Err(err) = std::fs::create_dir_all(&root) {
            return toast_error(format!("Could not write to {}: {err}", format::tilde(&root)), cx);
        }
        let handle = window.window_handle();
        // Without a portal the person picks on the screen itself, so the window has to go first.
        if hide && !on_wayland() {
            window.minimize_window();
        }
        let recorder = record_screen(options, root, format!("Screen Recording {}", stamp()));
        let events = recorder.events.clone();
        self.state = Casting::Asking(recorder);
        cx.spawn(async move |this, cx| {
            while let Ok(event) = events.recv().await {
                match event {
                    RecordEvent::Started => {
                        if hide {
                            let _ = handle.update(cx, |_, window, _| window.minimize_window());
                        }
                        let _ = this.update(cx, |this, cx| this.started(cx));
                    }
                    RecordEvent::Level(..) => {}
                    RecordEvent::Finished(result) => {
                        if hide {
                            show_window(handle, cx);
                        }
                        let _ = this.update(cx, |this, cx| {
                            this.state = Casting::Idle;
                            this.clock = Task::ready(());
                            match result {
                                Ok(Some(path)) => {
                                    toast(format!("Saved to {}", format::tilde(&path)), Some(path.clone()), cx);
                                    this.saved.push(path);
                                }
                                Ok(None) => {}
                                Err(err) => toast_error(err, cx),
                            }
                            cx.notify();
                        });
                    }
                }
            }
        })
        .detach();
        cx.notify();
    }

    fn started(&mut self, cx: &mut Context<Self>) {
        self.state = match std::mem::replace(&mut self.state, Casting::Idle) {
            Casting::Asking(recorder) => Casting::Recording(recorder, Instant::now()),
            other => other,
        };
        self.clock = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(500)).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        });
        cx.notify();
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        self.state = match std::mem::replace(&mut self.state, Casting::Idle) {
            Casting::Recording(recorder, _) | Casting::Asking(recorder) => {
                recorder.stop();
                Casting::Saving(recorder)
            }
            other => other,
        };
        cx.notify();
    }
}

impl Drop for RecordScreenView {
    fn drop(&mut self) {
        if let Casting::Recording(recorder, _) | Casting::Saving(recorder) = std::mem::replace(&mut self.state, Casting::Idle) {
            recorder.finish();
        }
    }
}

impl Render for RecordScreenView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        let (label, color, figure, note) = match &self.state {
            Casting::Idle => ("Ready", t.text_soft, None, "Press Record to choose what to record."),
            Casting::Asking(_) => ("Waiting", t.orange, None, if on_wayland() { "Choose what to share in the window your desktop opened." } else { "Drag over an area, or click a window." }),
            Casting::Recording(_, since) => ("Recording", t.red, Some(since.elapsed().as_secs_f64()), "Press Stop when you’re done."),
            Casting::Saving(_) => ("Saving…", t.accent_text, None, "Finishing the video."),
        };
        let main = card(&t)
            .flex_1()
            .min_h(px(0.))
            .p(px(20.))
            .flex()
            .flex_col()
            .items_center()
            .child(div().w_full().flex().items_center().gap(px(8.)).child(div().size(px(9.)).rounded_full().bg(color)).child(small(label, color).font_weight(FontWeight::SEMIBOLD)))
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(16.))
                    .child(match figure {
                        Some(seconds) => title(timer(seconds), 62.),
                        None => div().child(icon("monitor", 58., t.text_faint)),
                    })
                    .child(small(note, t.text_soft).text_size(px(13.))),
            )
            .child(match &self.state {
                Casting::Idle => button("record", "Record").primary().icon("video").on_click(cx.listener(|this, _, window, cx| this.start(window, cx))),
                Casting::Asking(_) => button("cancel", "Cancel").on_click(cx.listener(|this, _, _, cx| this.stop(cx))),
                Casting::Recording(..) => button("stop", "Stop").primary().icon("square").on_click(cx.listener(|this, _, _, cx| this.stop(cx))),
                Casting::Saving(_) => button("saving", "Stop").disabled(true),
            });
        tool_page(self.tool, &t, cx).child(
            div()
                .flex_1()
                .min_h(px(0.))
                .flex()
                .gap(GAP)
                .child(div().flex_1().min_w(px(0.)).flex().flex_col().gap(GAP).child(main).when(!self.saved.is_empty(), |d| d.child(results(&self.saved, &t))))
                .child(card(&t).w(SIDEBAR).flex_none().child(self.options.clone())),
        )
    }
}
