//! The screen for tools that turn text into other text.

use std::path::PathBuf;

use gpui::{Focusable as _, Context, Entity, ExternalPaths, FontWeight, IntoElement, SharedString, Task, Window, div, prelude::*, px, white};

use super::editor::{Editor, EditorEvent, Mode};
use super::home::tool_page;
use super::options_panel::{OptionsChanged, OptionsPanel};
use super::widgets::{GAP, SIDEBAR, button, card, copy, heading, icon, pick_paths, pill, save_result, small, toast_error};
use crate::catalog::Tool;
use crate::format;
use crate::theme::theme;
use crate::tools::text::{TextIn, TextSpec, Tone};

pub const MAX_TEXT: u64 = 20_000_000;

pub struct TextView {
    tool: &'static Tool,
    spec: &'static TextSpec,
    input: Entity<Editor>,
    output: Entity<Editor>,
    options: Entity<OptionsPanel>,
    file: Option<PathBuf>,
    badge: Option<(SharedString, Tone)>,
    error: Option<SharedString>,
    bytes: Option<Vec<u8>>,
    /// Replacing this drops the previous run's result.
    work: Task<()>,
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
    pub fn new(tool: &'static Tool, spec: &'static TextSpec, file: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| Editor::new(Mode::Area, spec.input.unwrap_or(""), cx).mono());
        let output = cx.new(|cx| Editor::new(Mode::Output, "The result shows up here", cx).mono());
        let options = cx.new(|cx| OptionsPanel::new("Options", "Changes apply right away.", spec.groups, cx));
        cx.subscribe(&input, |this, _, event: &EditorEvent, cx| {
            if let EditorEvent::Changed = event {
                this.file = None;
                this.run(cx);
            }
        })
        .detach();
        cx.subscribe(&options, |this, _, _: &OptionsChanged, cx| this.run(cx)).detach();
        if spec.input.is_some() {
            window.focus(&input.read(cx).focus_handle(cx), cx);
        }
        let mut view = Self { tool, spec, input, output, options, file: None, badge: None, error: None, bytes: None, work: Task::ready(()) };
        match file {
            Some(file) => view.open(file, cx),
            None => view.run(cx),
        }
        view
    }

    fn open(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.spec.input.is_none() {
            return;
        }
        if self.spec.reads_files {
            self.input.update(cx, |input, cx| input.set_text("", cx));
            self.file = Some(path);
        } else {
            match read_text(&path) {
                Ok(text) => self.input.update(cx, |input, cx| input.set_text(&text, cx)),
                Err(err) => return toast_error(format!("{err:#}"), cx),
            }
        }
        self.run(cx);
    }

    fn run(&mut self, cx: &mut Context<Self>) {
        let spec = self.spec;
        let text = self.input.read(cx).text().to_string();
        let file = self.file.clone();
        let opts = self.options.read(cx).opts().clone();
        if text.trim().is_empty() && file.is_none() && !spec.works_empty {
            self.work = Task::ready(());
            (self.badge, self.error, self.bytes) = (None, None, None);
            self.output.update(cx, |output, cx| output.set_text("", cx));
            cx.notify();
            return;
        }
        let job = cx.background_spawn(async move { (spec.run)(&TextIn { text: &text, file: file.as_deref() }, &opts) });
        self.work = cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |this, cx| {
                let marks = match result {
                    Ok(out) => {
                        this.output.update(cx, |output, cx| {
                            output.set_json(out.json);
                            output.set_text(&out.text, cx);
                        });
                        this.badge = out.badge.map(|(text, tone)| (text.into(), tone));
                        this.bytes = out.bytes;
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

    fn save(&mut self, cx: &mut Context<Self>) {
        let ext = (self.spec.ext)(self.options.read(cx).opts());
        let binary = self.bytes.is_some();
        let bytes = self.bytes.clone().unwrap_or_else(|| self.output.read(cx).text().as_bytes().to_vec());
        save_result(&format!("{}.{}", self.tool.name.replace(" ↔ ", " to "), if ext == "bin" && !binary { "txt" } else { ext }), &bytes, cx);
    }
}

impl Render for TextView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        let well = || div().flex_1().min_h(px(0.)).rounded(px(16.)).bg(t.inset).px(px(14.)).py(px(12.)).text_size(px(13.));
        let column = || card(&t).flex_1().min_w(px(0.)).p(px(11.)).flex().flex_col();
        let bar = || div().h(px(38.)).flex_none().pb(px(9.)).pl(px(7.)).flex().items_center().gap(px(8.));
        let has_output = !self.output.read(cx).text().is_empty() && self.error.is_none();

        let input = self.spec.input.map(|_| {
            column()
                .child(
                    bar()
                        .child(heading("Input"))
                        .child(div().flex_1())
                        .child(button("open", "Open…").icon("folder").on_click(cx.listener(|_, _, _, cx| {
                            pick_paths(false, false, cx, |this: &mut Self, paths, cx| {
                                if let Some(path) = paths.into_iter().next() {
                                    this.open(path, cx);
                                }
                            })
                        })))
                        .child(button("paste", "Paste").icon("clipboard").on_click(cx.listener(|this, _, _, cx| {
                            if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                                this.file = None;
                                this.input.update(cx, |input, cx| input.set_text(&text, cx));
                                this.run(cx);
                            }
                        })))
                        .child(button("clear", "Clear").on_click(cx.listener(|this, _, _, cx| {
                            this.file = None;
                            this.input.update(cx, |input, cx| input.set_text("", cx));
                            this.run(cx);
                        }))),
                )
                .child(match &self.file {
                    Some(file) => well().flex().items_center().justify_center().child(
                        div()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(px(8.))
                            .child(icon("file", 34., t.accent_text))
                            .child(div().font_weight(FontWeight::MEDIUM).child(format::file_name(file)))
                            .child(small(format::size(file.metadata().map_or(0, |meta| meta.len())), t.text_soft)),
                    ),
                    None => well().child(self.input.clone()),
                })
        });

        let output = column()
            .child(
                bar()
                    .child(heading(if self.spec.input.is_some() { "Output" } else { "Results" }))
                    .when_some(self.badge.clone(), |d, (text, tone)| {
                        let color = match tone {
                            Tone::Good => t.green,
                            Tone::Warn => t.orange,
                            Tone::Info => t.accent,
                        };
                        d.child(pill(text, color, white()))
                    })
                    .child(div().flex_1())
                    .when(self.spec.works_empty, |d| d.child(button("again", "New").icon("refresh-cw").on_click(cx.listener(|this, _, _, cx| this.run(cx)))))
                    .child(button("save", "Save").icon("save").disabled(!has_output).on_click(cx.listener(|this, _, _, cx| this.save(cx))))
                    .child(button("copy", "Copy").primary().icon("copy").disabled(!has_output || self.bytes.is_some()).on_click(cx.listener(|this, _, _, cx| copy(this.output.read(cx).text().to_string(), cx)))),
            )
            .child(match &self.error {
                Some(error) => well().child(div().flex().gap(px(8.)).child(icon("circle-alert", 17., t.orange)).child(div().flex_1().line_height(px(18.)).child(error.clone()))),
                None => well().child(self.output.clone()),
            });

        tool_page(self.tool, &t, cx)
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                if let Some(path) = paths.paths().first() {
                    this.open(path.clone(), cx);
                }
            }))
            .child(div().flex_1().min_h(px(0.)).flex().gap(GAP).children(input).child(output).child(card(&t).w(SIDEBAR).flex_none().child(self.options.clone())))
    }
}
