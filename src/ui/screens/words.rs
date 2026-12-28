use std::path::PathBuf;
use std::time::Duration;

use gpui::{Context, Entity, ExternalPaths, FontWeight, IntoElement, Task, Window, div, prelude::*, px};

use crate::catalog::Tool;
use crate::drafts;
use crate::format;
use crate::theme::theme;
use crate::tools::text::{Counts, count_words};
use crate::ui::editor::{Editor, EditorEvent, Mode};
use crate::ui::home::tool_page;
use crate::ui::text_view::read_text;
use crate::ui::widgets::{GAP, button, card, copy, heading, pick_paths, small, soft_card, title, toast_error};

pub struct WordsView {
    tool: &'static Tool,
    editor: Entity<Editor>,
    counts: Counts,
    work: Task<()>,
}

impl WordsView {
    pub fn new(tool: &'static Tool, file: Option<PathBuf>, cx: &mut Context<Self>) -> Self {
        let editor = cx.new(|cx| Editor::new(Mode::Area, "Type or paste text, or drop a text file", cx));
        cx.subscribe(&editor, |this, _, event: &EditorEvent, cx| {
            if let EditorEvent::Changed = event {
                let text = this.editor.read(cx).text().to_string();
                drafts::note("words", &text, cx);
                this.count(cx);
            }
        })
        .detach();
        let mut view = Self { tool, editor, counts: count_words(""), work: Task::ready(()) };
        if let Some(file) = file {
            view.open(file, cx);
        } else if let Some(text) = drafts::load("words", cx) {
            view.set(&text, cx);
        }
        view
    }

    fn open(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        match read_text(&path) {
            Ok(text) => self.set(&text, cx),
            Err(err) => toast_error(format!("{err:#}"), cx),
        }
    }

    fn set(&mut self, text: &str, cx: &mut Context<Self>) {
        self.editor.update(cx, |editor, cx| editor.set_text(text, cx));
        self.count(cx);
    }

    fn count(&mut self, cx: &mut Context<Self>) {
        let text = self.editor.read(cx).text().to_string();
        self.work = cx.spawn(async move |this, cx| {
            // Typing replaces this task, so only a pause counts.
            cx.background_executor().timer(Duration::from_millis(60)).await;
            let counts = cx.background_spawn(async move { count_words(&text) }).await;
            let _ = this.update(cx, |this, cx| {
                this.counts = counts;
                cx.notify();
            });
        });
    }

    fn stats(&self) -> String {
        let mut lines = vec![format!("Words: {}", self.counts.words)];
        lines.extend(self.counts.rows.iter().map(|(label, value)| format!("{label}: {value}")));
        lines.join("\n")
    }
}

impl Render for WordsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        let row = |label: String, value: String| {
            div()
                .py(px(7.))
                .flex()
                .justify_between()
                .border_b_1()
                .border_color(t.separator)
                .text_size(px(13.))
                .child(div().text_color(t.text_soft).child(label))
                .child(div().font_weight(FontWeight::SEMIBOLD).child(value))
        };
        let text = card(&t)
            .flex_1()
            .min_w(px(0.))
            .p(px(11.))
            .flex()
            .flex_col()
            .child(
                div()
                    .h(px(38.))
                    .pb(px(9.))
                    .pl(px(7.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(heading("Text"))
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
                            this.set(&text, cx);
                        }
                    }))),
            )
            .child(div().flex_1().min_h(px(0.)).rounded(px(16.)).bg(t.inset).px(px(16.)).py(px(13.)).text_size(px(14.)).child(self.editor.clone()));
        let total = soft_card(&t)
            .flex_none()
            .p(px(18.))
            .flex()
            .items_center()
            .justify_between()
            .child(div().child(small("Words", t.text_soft).font_weight(FontWeight::MEDIUM)).child(title(format::thousands(self.counts.words as u64), 28.)))
            .child(button("copy", "Copy Stats").icon("copy").disabled(self.counts.words == 0).on_click(cx.listener(|this, _, _, cx| copy(this.stats(), cx))));
        let counts = card(&t).flex_none().p(px(17.)).pb(px(12.)).child(heading("Counts").pb(px(5.))).children(self.counts.rows.iter().map(|(label, value)| row(label.to_string(), value.clone())));
        let common = card(&t)
            .id("common")
            .flex_1()
            .min_h(px(90.))
            .overflow_y_scroll()
            .p(px(17.))
            .child(heading("Most used").pb(px(4.)))
            .when(self.counts.common.is_empty(), |d| d.child(small("Words you use more than once show up here. Common ones like “the” are left out.", t.text_soft)))
            .children(self.counts.common.iter().map(|(word, n)| row(word.clone(), n.to_string())));

        tool_page(self.tool, &t, cx)
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                if let Some(path) = paths.paths().first() {
                    this.open(path.clone(), cx);
                }
            }))
            .child(div().flex_1().min_h(px(0.)).flex().gap(GAP).child(text).child(div().w(px(358.)).flex_none().flex().flex_col().gap(GAP).child(total).child(counts).child(common)))
    }
}
