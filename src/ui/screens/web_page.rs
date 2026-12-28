//! Prints web pages to PDF from links.

use std::path::PathBuf;
use std::sync::Arc;

use gpui::{Context, Entity, FontWeight, IntoElement, SharedString, Window, div, prelude::*, px};
use tempfile::TempDir;

use crate::catalog::Tool;
use crate::format;
use crate::jobs::{self, Cancel, Event};
use crate::store::Store;
use crate::theme::theme;
use crate::tools::convert::{WEB_PAGE_TO_PDF, web_address};
use crate::ui::editor::{Editor, EditorEvent, Mode};
use crate::ui::home::{empty_state, tool_page};
use crate::ui::options_panel::OptionsPanel;
use crate::ui::widgets::{GAP, SIDEBAR, bar, button, card, heading, icon, small, toast_error};

enum State {
    Waiting,
    Working(f32),
    Done { name: SharedString, bytes: u64, note: String },
    Failed(SharedString),
    Stopped,
}

/// The web addresses in the text, one per line, and how many lines are something else.
fn read_links(text: &str) -> (Vec<String>, usize) {
    let (mut links, mut bad) = (Vec::new(), 0);
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        match web_address(line).map(String::from) {
            Ok(link) if !links.contains(&link) => links.push(link),
            Ok(_) => {}
            Err(_) => bad += 1,
        }
    }
    (links, bad)
}

pub struct WebPageView {
    tool: &'static Tool,
    input: Entity<Editor>,
    options: Entity<OptionsPanel>,
    rows: Vec<(String, State)>,
    running: Option<Arc<Cancel>>,
    folder: Option<PathBuf>,
}

impl WebPageView {
    pub fn new(tool: &'static Tool, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| Editor::new(Mode::Area, "Paste one or more links, each on its own line", cx));
        cx.subscribe(&input, |_, _, event: &EditorEvent, cx| {
            if let EditorEvent::Changed = event {
                cx.notify();
            }
        })
        .detach();
        let options = cx.new(|cx| OptionsPanel::new("Options", "Applies to every link.", WEB_PAGE_TO_PDF.groups, cx));
        Self { tool, input, options, rows: Vec::new(), running: None, folder: None }
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        let (found, _) = read_links(self.input.read(cx).text());
        if self.running.is_some() || found.is_empty() {
            return;
        }
        // Links travel to the job in files, since that is what jobs take.
        let made = tempfile::tempdir().map_err(anyhow::Error::from).and_then(|temp: TempDir| {
            let files = found
                .iter()
                .enumerate()
                .map(|(i, link)| {
                    let path = temp.path().join(i.to_string());
                    std::fs::write(&path, link)?;
                    Ok(path)
                })
                .collect::<anyhow::Result<Vec<_>>>()?;
            let run = jobs::start(self.tool.name, &WEB_PAGE_TO_PDF, files, self.options.read(cx).opts().clone(), &Store::get(cx).destinations())?;
            Ok((run, temp))
        });
        let (run, temp) = match made {
            Ok(made) => made,
            Err(err) => return toast_error(format!("{err:#}"), cx),
        };
        self.rows = found.into_iter().map(|link| (link, State::Waiting)).collect();
        self.running = Some(run.cancel.clone());
        self.folder = Some(run.folder.clone());
        cx.spawn(async move |this, cx| {
            while let Ok(event) = run.events.recv().await {
                let _ = this.update(cx, |this, cx| {
                    let (Event::Started(ix) | Event::Progress(ix, _) | Event::Finished(ix, _)) = event;
                    this.rows[ix].1 = match event {
                        Event::Started(_) => State::Working(0.),
                        Event::Progress(_, done) => State::Working(done),
                        Event::Finished(_, Ok(done)) => {
                            if let Some(folder) = done.files.first().and_then(|path| path.parent()) {
                                this.folder = Some(folder.to_path_buf());
                            }
                            State::Done {
                                name: done.files.first().map(|path| format::file_name(path)).unwrap_or_default().into(),
                                bytes: done.bytes,
                                note: done.note,
                            }
                        }
                        Event::Finished(_, Err(_)) if run.cancel.stopped() => State::Stopped,
                        Event::Finished(_, Err(err)) => State::Failed(err.into()),
                    };
                    cx.notify();
                });
            }
            drop(temp);
            let _ = this.update(cx, |this, cx| {
                this.running = None;
                for (_, state) in &mut this.rows {
                    if matches!(state, State::Waiting | State::Working(_)) {
                        *state = State::Stopped;
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

impl Drop for WebPageView {
    fn drop(&mut self) {
        if let Some(cancel) = &self.running {
            cancel.stop();
        }
    }
}

impl Render for WebPageView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        let (found, bad) = read_links(self.input.read(cx).text());
        let count = found.len();
        let typed = !self.input.read(cx).text().trim().is_empty();
        let mut about = if count > 0 { format::count(count, "link") } else { String::new() };
        if bad > 0 {
            about = format!("{about}{}{}", if about.is_empty() { "" } else { " · " }, if bad == 1 { "1 line is not a web link".to_string() } else { format!("{bad} lines are not web links") });
        }
        let saved = self.rows.iter().any(|(_, state)| matches!(state, State::Done { .. }));
        let entry = card(&t)
            .h(px(214.))
            .flex_none()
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
                    .child(heading("Links"))
                    .child(small(about, if bad > 0 { t.orange } else { t.text_faint }).pt(px(2.)))
                    .child(div().flex_1())
                    .child(button("paste", "Paste").icon("clipboard").on_click(cx.listener(|this, _, _, cx| {
                        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                            this.input.update(cx, |input, cx| {
                                let before = input.text().trim_end().to_string();
                                input.set_text(&if before.is_empty() { text } else { format!("{before}\n{text}") }, cx);
                            });
                        }
                    })))
                    .child(button("clear", "Clear").disabled(!typed).on_click(cx.listener(|this, _, _, cx| this.input.update(cx, |input, cx| input.set_text("", cx)))))
                    .child(match &self.running {
                        Some(cancel) => {
                            let cancel = cancel.clone();
                            button("stop", "Stop").on_click(move |_, _, _| cancel.stop())
                        }
                        None => button("start", WEB_PAGE_TO_PDF.verb).primary().icon("file-down").disabled(count == 0).on_click(cx.listener(|this, _, _, cx| this.start(cx))),
                    }),
            )
            .child(div().flex_1().min_h(px(0.)).rounded(px(16.)).bg(t.inset).px(px(14.)).py(px(12.)).text_size(px(13.)).child(self.input.clone()));

        let last = self.rows.len().saturating_sub(1);
        let list = if self.rows.is_empty() {
            card(&t).flex_1().min_h(px(0.)).flex().items_center().justify_center().child(empty_state(
                self.tool.icon,
                "Your PDFs show up here",
                "Copy a page’s link from your browser, paste it above and press Save as PDF.",
                &t,
            ))
        } else {
            let folder = self.folder.clone().filter(|_| saved);
            card(&t)
                .flex_1()
                .min_h(px(0.))
                .p(px(16.))
                .flex()
                .flex_col()
                .child(
                    div()
                        .pb(px(6.))
                        .flex()
                        .items_center()
                        .child(heading("Pages"))
                        .child(div().flex_1())
                        .children(folder.map(|folder| button("folder", "Open Folder").icon("folder").on_click(move |_, _, cx| cx.open_with_system(&folder)))),
                )
                .child(div().id("rows").flex_1().min_h(px(0.)).overflow_y_scroll().children(self.rows.iter().enumerate().map(|(i, (link, state))| {
                    let (symbol, color) = match state {
                        State::Done { .. } => ("circle-check", t.green),
                        State::Failed(_) => ("circle-alert", t.orange),
                        State::Working(_) => ("globe", t.accent_text),
                        State::Waiting | State::Stopped => ("clock", t.text_faint),
                    };
                    let title = match state {
                        State::Done { name, .. } => name.clone(),
                        _ => link.clone().into(),
                    };
                    let detail = match state {
                        State::Waiting => small("Waiting", t.text_soft),
                        State::Stopped => small("Stopped", t.text_soft),
                        State::Working(done) if *done > 0. => small(format!("{:.0}%", done * 100.), t.text_soft),
                        State::Working(_) => small("Opening the page…", t.text_soft),
                        State::Done { bytes, note, .. } if note.is_empty() => small(format::size(*bytes), t.text_soft),
                        State::Done { bytes, note, .. } => small(format!("{} · {note}", format::size(*bytes)), t.text_soft),
                        State::Failed(why) => small(why.clone(), t.orange),
                    };
                    div()
                        .py(px(11.))
                        .flex()
                        .gap(px(12.))
                        .when(i < last, |d| d.border_b_1().border_color(t.separator))
                        .child(div().pt(px(1.)).child(icon(symbol, 17., color)))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .child(div().text_size(px(13.)).font_weight(FontWeight::MEDIUM).truncate().child(title))
                                .child(detail.pt(px(3.)))
                                .when_some(if let State::Working(done) = state { Some(*done) } else { None }, |d, done| d.child(div().pt(px(8.)).child(bar(done, t.accent, t.inset)))),
                        )
                })))
        };
        tool_page(self.tool, &t, cx).child(
            div()
                .flex_1()
                .min_h(px(0.))
                .flex()
                .gap(GAP)
                .child(div().flex_1().min_w(px(0.)).flex().flex_col().gap(GAP).child(entry).child(list))
                .child(card(&t).w(SIDEBAR).flex_none().child(self.options.clone())),
        )
    }
}
