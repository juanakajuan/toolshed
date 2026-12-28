//! Reads text and documents out loud, or saves the reading as audio.

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use gpui::{Context, Entity, ExternalPaths, IntoElement, SharedString, Task, Window, div, prelude::*, px, white};
use tempfile::TempDir;

use crate::catalog::Tool;
use crate::format;
use crate::jobs::{self, Cancel, Event, missing_program};
use crate::store::{Destinations, Store};
use crate::theme::theme;
use crate::tools::capture::end_with_us;
use crate::tools::speech::{DOCUMENTS, SPEAK, document_text, on_path};
use crate::ui::editor::{Editor, EditorEvent, Mode};
use crate::ui::home::tool_page;
use crate::ui::options_panel::OptionsPanel;
use crate::ui::widgets::{GAP, SIDEBAR, button, card, heading, pick_paths, pill, small, toast, toast_error};

enum Phase {
    Idle,
    Opening,
    /// Making speech, to play or to save.
    Making { cancel: Arc<Cancel>, done: f32, save: bool },
    Playing(Child),
}

pub struct SpeakView {
    tool: &'static Tool,
    text: Entity<Editor>,
    options: Entity<OptionsPanel>,
    /// What saved files are called.
    name: String,
    phase: Phase,
    folder: Option<Arc<TempDir>>,
    /// The last speech made for playing, and the text and options it was made from.
    ready: Option<(String, PathBuf)>,
    work: Task<()>,
}

fn player(path: &std::path::Path) -> anyhow::Result<Child> {
    let program = ["pw-play", "paplay", "ffplay"].into_iter().find(|program| on_path(program)).unwrap_or("pw-play");
    let mut cmd = Command::new(program);
    if program == "ffplay" {
        cmd.args(["-nodisp", "-autoexit", "-loglevel", "error"]);
    }
    end_with_us(&mut cmd);
    cmd.arg(path).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().map_err(|err| missing_program(program, err))
}

impl SpeakView {
    pub fn new(tool: &'static Tool, files: Vec<PathBuf>, cx: &mut Context<Self>) -> Self {
        let text = cx.new(|cx| Editor::new(Mode::Area, "Type or paste text, or drop a document or PDF here", cx));
        cx.subscribe(&text, |this, text, event: &EditorEvent, cx| {
            if let EditorEvent::Changed = event {
                if text.read(cx).text().is_empty() {
                    this.name = "Speech".into();
                }
                cx.notify();
            }
        })
        .detach();
        let options = cx.new(|cx| OptionsPanel::new("Options", "Used for playing and saving.", SPEAK.groups, cx));
        let mut view = Self { tool, text, options, name: "Speech".into(), phase: Phase::Idle, folder: tempfile::tempdir().ok().map(Arc::new), ready: None, work: Task::ready(()) };
        if let Some(file) = files.into_iter().next() {
            view.open(file, cx);
        }
        view
    }

    fn open(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if !DOCUMENTS.contains(&format::extension(&path).as_str()) {
            return toast_error(format!("Text to Speech reads {}", DOCUMENTS.join(", ")), cx);
        }
        self.stop(cx);
        self.phase = Phase::Opening;
        cx.notify();
        self.work = cx.spawn(async move |this, cx| {
            let job = path.clone();
            let text = cx.background_spawn(async move { document_text(&job) }).await;
            let _ = this.update(cx, |this, cx| {
                this.phase = Phase::Idle;
                match text {
                    Ok(text) => {
                        this.text.update(cx, |editor, cx| editor.set_text(&text, cx));
                        this.name = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
                    }
                    Err(err) => toast_error(format!("{err:#}"), cx),
                }
                cx.notify();
            });
        });
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        self.work = Task::ready(());
        match std::mem::replace(&mut self.phase, Phase::Idle) {
            Phase::Making { cancel, .. } => cancel.stop(),
            Phase::Playing(mut child) => {
                let _ = child.kill();
                let _ = child.wait();
            }
            Phase::Idle | Phase::Opening => {}
        }
        cx.notify();
    }

    fn make(&mut self, save: bool, cx: &mut Context<Self>) {
        let text = self.text.read(cx).text().to_string();
        let mut opts = self.options.read(cx).opts().clone();
        let Some(folder) = self.folder.clone() else { return toast_error("There is no room for temporary files", cx) };
        if !save {
            opts.set("format", "WAV");
        }
        let key = ["engine", "voice", "custom", "basic", "speed"].iter().map(|key| format!("{}\n", opts.get(key))).collect::<String>() + &text;
        if !save && let Some((made, path)) = &self.ready
            && *made == key
        {
            let path = path.clone();
            return self.play(path, cx);
        }
        // The engine names its result after its input.
        let inputs = folder.path().join("text");
        let input = inputs.join(format!("{}.txt", self.name.replace('/', "_")));
        let destinations = if save { Store::get(cx).destinations() } else { Destinations::flat(folder.path().to_path_buf()) };
        let run = std::fs::create_dir_all(&inputs)
            .and_then(|()| std::fs::write(&input, &text))
            .map_err(anyhow::Error::from)
            .and_then(|()| jobs::start(self.tool.name, &SPEAK, vec![input], opts, &destinations));
        let run = match run {
            Ok(run) => run,
            Err(err) => return toast_error(format!("{err:#}"), cx),
        };
        self.phase = Phase::Making { cancel: run.cancel.clone(), done: 0., save };
        self.work = cx.spawn(async move |this, cx| {
            while let Ok(event) = run.events.recv().await {
                let _ = this.update(cx, |this, cx| {
                    match event {
                        Event::Progress(_, fraction) => {
                            if let Phase::Making { done, .. } = &mut this.phase {
                                *done = fraction;
                            }
                        }
                        Event::Finished(_, Ok(done)) => {
                            this.phase = Phase::Idle;
                            let path = done.files.into_iter().next().unwrap_or_default();
                            if save {
                                toast(format!("Saved to {}", format::tilde(&path)), Some(path), cx);
                            } else {
                                this.ready = Some((key.clone(), path.clone()));
                                // Playing takes over the task this runs in, so it starts after this ends.
                                cx.spawn(async move |this, cx| this.update(cx, |this, cx| this.play(path, cx))).detach();
                            }
                        }
                        Event::Finished(_, Err(err)) => {
                            this.phase = Phase::Idle;
                            toast_error(err, cx);
                        }
                        Event::Started(_) => {}
                    }
                    cx.notify();
                });
            }
        });
        cx.notify();
    }

    fn play(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        match player(&path) {
            Ok(child) => self.phase = Phase::Playing(child),
            Err(err) => return toast_error(format!("{err:#}"), cx),
        }
        self.work = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(200)).await;
                let playing = this.update(cx, |this, cx| {
                    let Phase::Playing(child) = &mut this.phase else { return false };
                    let Ok(Some(status)) = child.try_wait() else { return true };
                    this.phase = Phase::Idle;
                    if !status.success() {
                        toast_error("The sound could not be played", cx);
                    }
                    cx.notify();
                    false
                });
                if !matches!(playing, Ok(true)) {
                    break;
                }
            }
        });
        cx.notify();
    }
}

impl Drop for SpeakView {
    fn drop(&mut self) {
        match &mut self.phase {
            Phase::Making { cancel, .. } => cancel.stop(),
            Phase::Playing(child) => {
                let _ = child.kill();
                let _ = child.wait();
            }
            Phase::Idle | Phase::Opening => {}
        }
    }
}

impl Render for SpeakView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        let accent = t.accent;
        let words = self.text.read(cx).text().split_whitespace().count();
        let idle = matches!(self.phase, Phase::Idle);
        let status: Option<SharedString> = match &self.phase {
            Phase::Idle => None,
            Phase::Opening => Some("Opening…".into()),
            Phase::Making { done, .. } if *done > 0. => Some(format!("Making speech, {:.0}%", done * 100.).into()),
            Phase::Making { .. } => Some("Making speech…".into()),
            Phase::Playing(_) => Some("Playing".into()),
        };
        let saving = matches!(self.phase, Phase::Making { save: true, .. });
        let main = card(&t)
            .flex_1()
            .min_w(px(0.))
            .p(px(11.))
            .flex()
            .flex_col()
            .child(
                div()
                    .h(px(38.))
                    .flex_none()
                    .pb(px(9.))
                    .pl(px(7.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(heading("Text"))
                    .child(small(format::count(words, "word"), t.text_faint).pt(px(2.)))
                    .children(status.map(|status| pill(status, t.accent, white())))
                    .child(div().flex_1())
                    .child(button("open", "Open…").icon("folder").disabled(!idle).on_click(cx.listener(|_, _, _, cx| {
                        pick_paths(false, false, cx, |this: &mut Self, paths, cx| {
                            if let Some(path) = paths.into_iter().next() {
                                this.open(path, cx);
                            }
                        })
                    })))
                    .child(button("clear", "Clear").disabled(words == 0).on_click(cx.listener(|this, _, _, cx| {
                        this.stop(cx);
                        this.text.update(cx, |text, cx| text.set_text("", cx));
                    })))
                    .child(button("save", "Save Audio").icon("save").disabled(!idle || words == 0).on_click(cx.listener(|this, _, _, cx| this.make(true, cx))))
                    .child(if idle {
                        button("play", "Play").primary().icon("play").disabled(words == 0).on_click(cx.listener(|this, _, _, cx| this.make(false, cx)))
                    } else {
                        button("stop", if saving { "Cancel" } else { "Stop" }).primary().icon("square").on_click(cx.listener(|this, _, _, cx| this.stop(cx)))
                    }),
            )
            .child(div().flex_1().min_h(px(0.)).rounded(px(16.)).bg(t.inset).px(px(14.)).py(px(12.)).text_size(px(14.)).child(self.text.clone()));
        tool_page(self.tool, &t, cx)
            .drag_over::<ExternalPaths>(move |s, _, _, _| s.border_color(accent))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                if let Some(path) = paths.paths().first() {
                    this.open(path.clone(), cx);
                }
            }))
            .child(div().flex_1().min_h(px(0.)).flex().gap(GAP).child(main).child(card(&t).w(SIDEBAR).flex_none().child(self.options.clone())))
    }
}
