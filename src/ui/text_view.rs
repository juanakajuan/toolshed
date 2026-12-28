//! The screen for tools that turn text into other text.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui::{Focusable as _, Context, Entity, ExternalPaths, FontWeight, IntoElement, SharedString, Task, Window, div, prelude::*, px, white};

use super::editor::{Editor, EditorEvent, Mode};
use super::home::tool_page;
use super::options_panel::{OptionsChanged, OptionsPanel};
use super::widgets::{GAP, SIDEBAR, button, card, copy, heading, icon, pick_paths, pill, save_result, small, toast_error};
use crate::catalog::Tool;
use crate::drafts;
use crate::format;
use crate::store::Store;
use crate::theme::{MONO, Theme, theme};
use crate::tools::llm::{self, Model};
use crate::tools::text::{Files, Live, TextIn, TextSpec, Tone};

pub const MAX_TEXT: u64 = 20_000_000;

pub struct TextView {
    tool: &'static Tool,
    spec: &'static TextSpec,
    input: Entity<Editor>,
    output: Entity<Editor>,
    question: Entity<Editor>,
    options: Entity<OptionsPanel>,
    files: Vec<PathBuf>,
    history: Vec<(String, String)>,
    badge: Option<(SharedString, Tone)>,
    error: Option<SharedString>,
    bytes: Option<Vec<u8>>,
    /// The name the result asks for when it is saved.
    name: Option<String>,
    running: Option<Arc<Live>>,
    status: SharedString,
    /// Replacing this drops the previous run's result.
    work: Task<()>,
    models: Models,
}

/// What Ollama has, for tools that need a language model.
enum Models {
    NotNeeded,
    Looking,
    Ready(Vec<Model>),
    Missing(SharedString),
}

/// Reads a text file for an editor.
pub fn read_text(path: &std::path::Path) -> anyhow::Result<String> {
    let name = format::file_name(path);
    if path.metadata()?.len() > MAX_TEXT {
        anyhow::bail!("{name} is larger than 20 MB");
    }
    String::from_utf8(std::fs::read(path)?).map_err(|_| anyhow::anyhow!("{name} isn’t a text file"))
}

impl TextView {
    pub fn new(tool: &'static Tool, spec: &'static TextSpec, files: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| Editor::new(Mode::Area, spec.input.unwrap_or(""), cx).mono());
        let output = cx.new(|cx| Editor::new(Mode::Output, "The result shows up here", cx).mono());
        let question = cx.new(|cx| Editor::new(Mode::Line, spec.ask.unwrap_or(""), cx));
        let subtitle = if spec.verb.is_some() { "Used the next time you run it." } else { "Changes apply right away." };
        let options = cx.new(|cx| OptionsPanel::new("Options", subtitle, spec.groups, cx));
        cx.subscribe(&input, |this, _, event: &EditorEvent, cx| {
            if let EditorEvent::Changed = event {
                this.files.clear();
                this.changed(cx);
            }
        })
        .detach();
        cx.subscribe(&question, |this, _, event: &EditorEvent, cx| {
            if let EditorEvent::Submitted = event
                && this.running.is_none()
            {
                this.run(cx);
            }
        })
        .detach();
        cx.subscribe(&options, |this, _, _: &OptionsChanged, cx| {
            if this.spec.verb.is_none() {
                this.run(cx);
            }
        })
        .detach();
        if spec.input.is_some() {
            window.focus(&input.read(cx).focus_handle(cx), cx);
        }
        let mut view = Self {
            tool,
            spec,
            input,
            output,
            question,
            options,
            files: Vec::new(),
            history: Vec::new(),
            badge: None,
            error: None,
            bytes: None,
            name: None,
            running: None,
            status: SharedString::default(),
            work: Task::ready(()),
            models: Models::NotNeeded,
        };
        if spec.verb.is_some() {
            view.find_models(cx);
        }
        if files.is_empty() {
            if spec.input.is_some()
                && !spec.private
                && let Some(text) = drafts::load(tool.id, cx)
            {
                view.input.update(cx, |input, cx| input.set_text(&text, cx));
            }
            view.changed(cx);
        } else {
            view.open(files, cx);
        }
        view
    }

    pub fn open(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if self.spec.input.is_none() || paths.is_empty() {
            return;
        }
        match self.spec.files {
            Files::AsText => match read_text(&paths[0]) {
                Ok(text) => self.input.update(cx, |input, cx| input.set_text(&text, cx)),
                Err(err) => return toast_error(format!("{err:#}"), cx),
            },
            Files::One | Files::Many => {
                self.input.update(cx, |input, cx| input.set_text("", cx));
                self.files = paths;
                if self.spec.files == Files::One {
                    self.files.truncate(1);
                }
            }
        }
        self.changed(cx);
    }

    /// The input is different now. Runs the tool, unless it waits for its button.
    fn changed(&mut self, cx: &mut Context<Self>) {
        self.history.clear();
        if self.spec.input.is_some() && !self.spec.private {
            let text = self.input.read(cx).text().to_string();
            drafts::note(self.tool.id, &text, cx);
        }
        self.stop(cx);
        if self.spec.verb.is_none() {
            // Typing replaces this task, so only a pause runs the tool.
            self.work = cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(60)).await;
                let _ = this.update(cx, |this, cx| this.run(cx));
            });
            return;
        }
        self.reset(cx);
    }

    fn reset(&mut self, cx: &mut Context<Self>) {
        (self.badge, self.error, self.bytes, self.name) = (None, None, None, None);
        self.output.update(cx, |output, cx| output.set_text("", cx));
        cx.notify();
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(live) = self.running.take() {
            live.stop();
            self.work = Task::ready(());
            cx.notify();
        }
    }

    fn is_empty(&self, cx: &Context<Self>) -> bool {
        self.input.read(cx).text().trim().is_empty() && self.files.is_empty()
    }

    fn run(&mut self, cx: &mut Context<Self>) {
        self.stop(cx);
        let spec = self.spec;
        if self.is_empty(cx) && !spec.works_empty {
            self.work = Task::ready(());
            return self.reset(cx);
        }
        let text = self.input.read(cx).text().to_string();
        let files = self.files.clone();
        let mut opts = self.options.read(cx).opts().clone();
        let question = self.question.read(cx).text().trim().to_string();
        if spec.ask.is_some() {
            if question.is_empty() {
                return toast_error("Type a question first", cx);
            }
            opts.set("question", question.clone());
        }
        let history = self.history.clone();
        // Earlier answers stay above the new one.
        let above: String = history.iter().map(|(question, answer)| format!("Q: {question}\n\n{answer}\n\n\n")).collect();
        let above = if spec.ask.is_some() { format!("{above}Q: {question}\n\n") } else { above };
        let live = Arc::new(Live::default());
        self.running = Some(live.clone());
        self.status = SharedString::default();
        let job = {
            let live = live.clone();
            cx.background_spawn(async move { (spec.run)(&TextIn { text: &text, files: &files, history: &history, live: &live }, &opts) })
        };
        self.work = cx.spawn(async move |this, cx| {
            let ticks = cx.spawn({
                let (this, above) = (this.clone(), above.clone());
                async move |cx| {
                    let mut last = Default::default();
                    loop {
                        cx.background_executor().timer(Duration::from_millis(120)).await;
                        let shown = live.shown();
                        if shown == last {
                            continue;
                        }
                        let (status, text) = shown.clone();
                        last = shown;
                        let alive = this.update(cx, |this, cx| {
                            this.status = status.into();
                            if this.spec.verb.is_some() {
                                (this.error, this.badge, this.bytes, this.name) = (None, None, None, None);
                                this.output.update(cx, |output, cx| output.set_text(&format!("{above}{text}"), cx));
                            }
                            cx.notify();
                        });
                        if alive.is_err() {
                            break;
                        }
                    }
                }
            });
            let result = job.await;
            drop(ticks);
            let _ = this.update(cx, |this, cx| {
                this.running = None;
                let marks = match result {
                    Ok(out) => {
                        this.output.update(cx, |output, cx| {
                            output.set_json(out.json);
                            output.set_text(&format!("{above}{}", out.text), cx);
                        });
                        if this.spec.ask.is_some() {
                            this.history.push((question, out.text));
                            this.question.update(cx, |question, cx| question.set_text("", cx));
                        }
                        this.badge = out.badge.map(|(text, tone)| (text.into(), tone));
                        this.bytes = out.bytes;
                        this.name = out.name;
                        this.error = None;
                        out.marks
                    }
                    Err(err) => {
                        this.error = Some(format!("{err:#}").into());
                        this.badge = None;
                        this.bytes = None;
                        Vec::new()
                    }
                };
                this.input.update(cx, |input, cx| input.set_marks(marks, cx));
                cx.notify();
            });
        });
        cx.notify();
    }

    fn find_models(&mut self, cx: &mut Context<Self>) {
        self.models = Models::Looking;
        let found = cx.background_spawn(async { llm::models() });
        cx.spawn(async move |this, cx| {
            let found = found.await;
            let _ = this.update(cx, |this, cx| {
                match found {
                    Ok(models) => {
                        let last = Store::get(cx).model.clone();
                        let chosen = models.iter().find(|model| model.name == last).unwrap_or(&models[0]).name.clone();
                        this.options.update(cx, |options, cx| options.set_value("model", &chosen, cx));
                        this.models = Models::Ready(models);
                    }
                    Err(err) => this.models = Models::Missing(format!("{err:#}").into()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let ext = (self.spec.ext)(self.options.read(cx).opts());
        let binary = self.bytes.is_some();
        let bytes = self.bytes.clone().unwrap_or_else(|| self.output.read(cx).text().as_bytes().to_vec());
        let name = self.name.clone().unwrap_or_else(|| format!("{}.{}", self.tool.name.replace(" ↔ ", " to "), if ext == "bin" && !binary { "txt" } else { ext }));
        save_result(&name, &bytes, cx);
    }

    /// An error, with a copy button on each line that ends in a command.
    fn explain(&self, message: &str, t: &Theme) -> impl IntoElement {
        let lines: Vec<String> = message.lines().filter(|line| !line.is_empty()).map(str::to_string).collect();
        div().flex().gap(px(8.)).child(icon("circle-alert", 17., t.orange)).child(div().flex_1().min_w(px(0.)).flex().flex_col().gap(px(9.)).children(lines.into_iter().enumerate().map(|(i, line)| {
            let command = line.split_once(": ").filter(|(_, rest)| rest.starts_with("sudo ") || rest.starts_with("ollama ")).map(|(before, rest)| (format!("{before}:"), rest.to_string()));
            let Some((before, command)) = command else { return div().line_height(px(18.)).child(line) };
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(8.))
                .child(before)
                .child(div().px(px(8.)).py(px(4.)).rounded(px(7.)).bg(t.control).font_family(MONO).text_size(px(12.)).child(command.clone()))
                .child(button(("copy-command", i), "Copy").on_click(move |_, _, cx| copy(command.clone(), cx)))
        })))
    }

    fn models_card(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let chosen = self.options.read(cx).opts().get("model").to_string();
        let row = |i: usize, model: &Model| {
            let on = model.name == chosen;
            let name = model.name.clone();
            let hover = t.control;
            div()
                .id(("model", i))
                .px(px(10.))
                .py(px(7.))
                .flex()
                .items_center()
                .gap(px(8.))
                .rounded(px(9.))
                .cursor_pointer()
                .when(on, |d| d.bg(t.control))
                .hover(move |s| s.bg(hover))
                .child(div().w(px(14.)).flex_none().when(on, |d| d.child(icon("check", 13., t.text))))
                .child(div().flex_1().min_w(px(0.)).truncate().child(name.clone()))
                .child(small(model.about.clone(), t.text_soft).flex_none())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.options.update(cx, |options, cx| options.set_value("model", &name, cx));
                    Store::update(cx, |store| store.model = name.clone());
                }))
        };
        let refresh = button("models-again", "").icon("refresh-cw").on_click(cx.listener(|this, _, _, cx| this.find_models(cx)));
        card(t)
            .w_full()
            .flex_none()
            .p(px(17.))
            .text_size(px(13.))
            .child(div().pb(px(8.)).flex().items_center().justify_between().child(heading("Model")).child(refresh))
            .child(match &self.models {
                Models::Ready(models) => div().id("models").max_h(px(190.)).overflow_y_scroll().rounded(px(12.)).bg(t.group).p(px(4.)).children(models.iter().enumerate().map(|(i, model)| row(i, model))).into_any_element(),
                Models::Missing(_) => small("No model found. The steps are on the left.", t.orange).into_any_element(),
                _ => small("Looking for models…", t.text_soft).into_any_element(),
            })
            .child(small(llm::MODEL_NOTE, t.text_soft).pt(px(10.)))
    }

    fn file_card(&self, t: &Theme) -> impl IntoElement {
        let total: u64 = self.files.iter().filter_map(|file| file.metadata().ok()).map(|meta| meta.len()).sum();
        let more = self.files.len().saturating_sub(12);
        div()
            .max_w_full()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(8.))
            .child(icon("file", 34., t.accent_text))
            .children(self.files.iter().take(12).map(|file| div().max_w_full().truncate().font_weight(FontWeight::MEDIUM).child(format::file_name(file))))
            .when(more > 0, |d| d.child(small(format!("and {more} more"), t.text_soft)))
            .child(small(if self.files.len() > 1 { format!("{} · {}", format::count(self.files.len(), "file"), format::size(total)) } else { format::size(total) }, t.text_soft))
    }
}

impl Drop for TextView {
    fn drop(&mut self) {
        if let Some(live) = &self.running {
            live.stop();
        }
    }
}

impl Render for TextView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        let well = || div().flex_1().min_h(px(0.)).rounded(px(16.)).bg(t.inset).px(px(14.)).py(px(12.)).text_size(px(13.));
        let column = || card(&t).flex_1().min_w(px(0.)).p(px(11.)).flex().flex_col();
        let bar = || div().h(px(38.)).flex_none().pb(px(9.)).pl(px(7.)).flex().items_center().gap(px(8.));
        let running = self.running.is_some();
        let has_output = !self.output.read(cx).text().is_empty() && self.error.is_none() && !(running && self.spec.verb.is_some());
        let many = self.spec.files == Files::Many;
        let missing = match &self.models {
            Models::Missing(why) => Some(why.clone()),
            _ => None,
        };

        let input = self.spec.input.map(|_| {
            column()
                .child(
                    bar()
                        .child(heading(if self.spec.ask.is_some() { "Document" } else { "Input" }))
                        .child(div().flex_1())
                        .child(button("open", "Open…").icon("folder").on_click(cx.listener(move |_, _, _, cx| pick_paths(false, many, cx, Self::open))))
                        .child(button("paste", "Paste").icon("clipboard").on_click(cx.listener(|this, _, _, cx| {
                            if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                                this.files.clear();
                                this.input.update(cx, |input, cx| input.set_text(&text, cx));
                                this.changed(cx);
                            }
                        })))
                        .child(button("clear", "Clear").on_click(cx.listener(|this, _, _, cx| {
                            this.files.clear();
                            this.input.update(cx, |input, cx| input.set_text("", cx));
                            this.changed(cx);
                        }))),
                )
                .child(if self.files.is_empty() { well().child(self.input.clone()) } else { well().flex().items_center().justify_center().child(self.file_card(&t)) })
        });

        let run = self.spec.verb.map(|verb| {
            if running {
                button("stop", "Stop").on_click(cx.listener(|this, _, _, cx| {
                    this.stop(cx);
                    this.reset(cx);
                }))
            } else {
                button("run", verb).primary().icon("sparkles").disabled(self.is_empty(cx)).on_click(cx.listener(|this, _, _, cx| this.run(cx)))
            }
        });
        let copy_button = button("copy", "Copy").icon("copy").disabled(!has_output || (self.bytes.is_some() && self.name.is_none())).on_click(cx.listener(|this, _, _, cx| copy(this.output.read(cx).text().to_string(), cx)));
        let title = match (self.spec.ask, self.spec.input) {
            (Some(_), _) => "Answers",
            (_, Some(_)) => "Output",
            _ => "Results",
        };
        let badge = self.badge.clone().map(|(text, tone)| {
            let color = match tone {
                Tone::Good => t.green,
                Tone::Warn => t.orange,
                Tone::Info => t.accent,
            };
            pill(text, color, white())
        });
        // Three buttons leave no room next to the title.
        let (beside, below) = if self.spec.verb.is_some() { (None, badge) } else { (badge, None) };
        let output = column()
            .child(
                bar()
                    .child(heading(title))
                    .when(running && !self.status.is_empty(), |d| d.child(small(self.status.clone(), t.text_soft).truncate()))
                    .children(beside)
                    .child(div().flex_1())
                    .when(self.spec.works_empty, |d| d.child(button("again", "New").icon("refresh-cw").on_click(cx.listener(|this, _, _, cx| this.run(cx)))))
                    .child(button("save", "Save").icon("save").disabled(!has_output).on_click(cx.listener(|this, _, _, cx| this.save(cx))))
                    .child(if run.is_some() { copy_button } else { copy_button.primary() })
                    .when(self.spec.ask.is_none(), |d| d.children(run)),
            )
            .child(match self.error.clone().or(missing.filter(|_| !has_output)) {
                Some(error) => well().child(self.explain(&error, &t)),
                None => well().child(self.output.clone()),
            })
            .children(below.map(|badge| div().pt(px(9.)).pl(px(7.)).flex().child(badge)))
            .when(self.spec.ask.is_some(), |d| {
                d.child(
                    div()
                        .pt(px(10.))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(div().flex_1().min_w(px(0.)).h(px(34.)).px(px(13.)).flex().items_center().rounded_full().bg(t.inset).text_size(px(13.)).overflow_hidden().child(self.question.clone()))
                        .children(self.ask_button(running, cx)),
                )
            });
        let side = div()
            .w(SIDEBAR)
            .flex_none()
            .flex()
            .flex_col()
            .gap(GAP)
            .child(card(&t).w_full().flex_1().min_h(px(0.)).child(self.options.clone()))
            .when(self.spec.verb.is_some(), |d| d.child(self.models_card(&t, cx)));

        tool_page(self.tool, &t, cx)
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| this.open(paths.paths().to_vec(), cx)))
            .child(div().flex_1().min_h(px(0.)).flex().gap(GAP).children(input).child(output).child(side))
    }
}

impl TextView {
    fn ask_button(&self, running: bool, cx: &mut Context<Self>) -> Option<super::widgets::Button> {
        let verb = self.spec.verb?;
        Some(if running {
            button("stop-asking", "Stop").on_click(cx.listener(|this, _, _, cx| {
                this.stop(cx);
                let above: String = this.history.iter().map(|(question, answer)| format!("Q: {question}\n\n{answer}\n\n\n")).collect();
                this.output.update(cx, |output, cx| output.set_text(above.trim_end(), cx));
            }))
        } else {
            button("ask", verb).primary().icon("sparkles").disabled(self.is_empty(cx)).on_click(cx.listener(|this, _, _, cx| this.run(cx)))
        })
    }
}
