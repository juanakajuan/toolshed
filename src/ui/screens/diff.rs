//! Diff Checker: two texts next to each other, or one above the other.

use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui::{AnyElement, Context, Entity, ExternalPaths, HighlightStyle, Hsla, IntoElement, ScrollStrategy, SharedString, StyledText, Task, UniformListScrollHandle, Window, div, prelude::*, px, uniform_list, white};

use crate::catalog::Tool;
use crate::drafts;
use crate::format;
use crate::i18n::{tr, trf};
use crate::options::{Group, Opt};
use crate::theme::{MONO, Theme, theme};
use crate::tools::diff::{Diff, Row, Rules, words};
use crate::ui::editor::{Editor, EditorEvent, Mode};
use crate::ui::home::tool_page;
use crate::ui::options_panel::{OptionsChanged, OptionsPanel};
use crate::ui::text_view::read_text;
use crate::ui::widgets::{GAP, SIDEBAR, button, card, copy, heading, pick_paths, pill, segments, small, soft_card, toast_error};

static OPTIONS: &[Group] = &[Group {
    title: "",
    opts: &[Opt::toggle("space", "Ignore whitespace", false), Opt::toggle("case", "Ignore case", false), Opt::toggle("fold", "Hide unchanged", false)],
    note: "Hide Unchanged keeps three lines around each change.",
}];

const TABS: [&str; 3] = ["Edit", "Side by Side", "Inline"];
const LINE: f32 = 21.;

struct Side {
    editor: Entity<Editor>,
    name: Option<SharedString>,
}

pub struct DiffView {
    tool: &'static Tool,
    sides: [Side; 2],
    options: Entity<OptionsPanel>,
    tab: &'static str,
    rules: Rules,
    diff: Option<Arc<Diff>>,
    rows: Arc<Vec<Row>>,
    /// Rows where a run of changes starts.
    changes: Vec<usize>,
    at_change: usize,
    scroll: UniformListScrollHandle,
    work: Task<()>,
}

/// One line of the inline view.
#[derive(Clone, Copy)]
enum Line {
    Same(usize, usize),
    Old(usize, Option<usize>),
    New(usize, Option<usize>),
    Folded(usize),
}

impl DiffView {
    pub fn new(tool: &'static Tool, files: Vec<PathBuf>, cx: &mut Context<Self>) -> Self {
        let options = cx.new(|cx| OptionsPanel::new("Options", "Changes apply right away.", OPTIONS, cx));
        cx.subscribe(&options, |this, _, _: &OptionsChanged, cx| this.compare(cx)).detach();
        let sides = [("diff-left", "Paste the original, or drop a file"), ("diff-right", "Paste the changed text, or drop a file")].map(|(id, hint)| {
            let editor = cx.new(|cx| Editor::new(Mode::Area, hint, cx).mono());
            if files.is_empty() && let Some(text) = drafts::load(id, cx) {
                editor.update(cx, |editor, cx| editor.set_text(&text, cx));
            }
            cx.subscribe(&editor, move |this: &mut Self, editor, event: &EditorEvent, cx| {
                if let EditorEvent::Changed = event {
                    let text = editor.read(cx).text().to_string();
                    drafts::note(id, &text, cx);
                    this.compare(cx);
                }
            })
            .detach();
            Side { editor, name: None }
        });
        let mut view = Self {
            tool,
            sides,
            options,
            tab: TABS[0],
            rules: Rules::default(),
            diff: None,
            rows: Arc::default(),
            changes: Vec::new(),
            at_change: 0,
            scroll: UniformListScrollHandle::new(),
            work: Task::ready(()),
        };
        if files.is_empty() { view.compare(cx) } else { view.open(0, files, cx) }
        view
    }

    /// Two files fill both sides. One goes to the side it was dropped on.
    fn open(&mut self, side: usize, files: Vec<PathBuf>, cx: &mut Context<Self>) {
        let pairs: Vec<(usize, PathBuf)> = if files.len() > 1 { files.into_iter().take(2).enumerate().collect() } else { files.into_iter().map(|file| (side, file)).collect() };
        for (side, file) in pairs {
            match read_text(&file) {
                Ok(text) => {
                    self.sides[side].name = Some(format::file_name(&file).into());
                    self.sides[side].editor.update(cx, |editor, cx| editor.set_text(&text, cx));
                }
                Err(err) => toast_error(format!("{err:#}"), cx),
            }
        }
        if self.sides.iter().all(|side| !side.editor.read(cx).text().is_empty()) && self.tab == TABS[0] {
            self.tab = TABS[1];
        }
        self.compare(cx);
    }

    fn compare(&mut self, cx: &mut Context<Self>) {
        let [left, right] = [0, 1].map(|side| self.sides[side].editor.read(cx).text().to_string());
        let opts = self.options.read(cx).opts();
        let rules = Rules { ignore_space: opts.on("space"), ignore_case: opts.on("case") };
        let context = opts.on("fold").then_some(3);
        if left.is_empty() && right.is_empty() {
            (self.diff, self.rows, self.changes, self.work) = (None, Arc::default(), Vec::new(), Task::ready(()));
            cx.notify();
            return;
        }
        self.work = cx.spawn(async move |this, cx| {
            // Typing replaces this task, so only a pause compares.
            cx.background_executor().timer(Duration::from_millis(60)).await;
            let compared = cx.background_spawn(async move {
                let diff = Diff::new(&left, &right, rules);
                let rows = diff.rows(context);
                let changed = |row: &Row| !matches!(row, Row::Same(..) | Row::Folded(_));
                let changes = (0..rows.len()).filter(|i| changed(&rows[*i]) && (*i == 0 || !changed(&rows[i - 1]))).collect();
                (diff, rows, changes)
            });
            let (diff, rows, changes) = compared.await;
            let _ = this.update(cx, |this, cx| {
                (this.diff, this.rows, this.changes, this.at_change, this.rules) = (Some(Arc::new(diff)), Arc::new(rows), changes, 0, rules);
                cx.notify();
            });
        });
    }

    fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        if self.changes.is_empty() {
            return;
        }
        self.at_change = (self.at_change as isize + by).rem_euclid(self.changes.len() as isize) as usize;
        let row = self.changes[self.at_change];
        let row = if self.tab == TABS[2] { self.inline_index(row) } else { row };
        self.scroll.scroll_to_item(row, ScrollStrategy::Center);
        cx.notify();
    }

    fn inline_index(&self, row: usize) -> usize {
        self.rows[..row].iter().map(|row| if matches!(row, Row::Changed(..)) { 2 } else { 1 }).sum()
    }

    fn swap(&mut self, cx: &mut Context<Self>) {
        let [left, right] = [0, 1].map(|side| self.sides[side].editor.read(cx).text().to_string());
        self.sides[0].editor.update(cx, |editor, cx| editor.set_text(&right, cx));
        self.sides[1].editor.update(cx, |editor, cx| editor.set_text(&left, cx));
        let name = self.sides[0].name.take();
        self.sides[0].name = std::mem::replace(&mut self.sides[1].name, name);
        drafts::note("diff-left", &right, cx);
        drafts::note("diff-right", &left, cx);
        self.compare(cx);
    }

    fn name(&self, side: usize) -> SharedString {
        self.sides[side].name.clone().unwrap_or_else(|| tr(if side == 0 { "Original" } else { "Changed" }))
    }

    /// Text with the changed words marked.
    fn text(line: &str, marks: Vec<Range<usize>>, color: Hsla) -> AnyElement {
        // A tab has no width of its own here, and very long lines are cut: nobody reads them on screen.
        let mut shown = String::new();
        let mut moved = Vec::new();
        for (at, c) in line.char_indices().take(2000) {
            moved.push((at, shown.len()));
            if c == '\t' { shown += "    " } else if c != '\r' { shown.push(c) }
        }
        let place = |at: usize| moved.binary_search_by_key(&at, |(from, _)| *from).map_or(shown.len(), |i| moved[i].1);
        let style = HighlightStyle { background_color: Some(color), ..Default::default() };
        let marks: Vec<_> = marks.into_iter().map(|mark| (place(mark.start)..place(mark.end), style)).filter(|(range, _)| !range.is_empty()).collect();
        StyledText::new(shown).with_highlights(marks).into_any_element()
    }

    fn noted(text: AnyElement, note: Option<&'static str>, t: &Theme) -> AnyElement {
        match note {
            Some(note) => div().flex().items_center().gap(px(12.)).child(text).child(small(note, t.text_soft)).into_any_element(),
            None => text,
        }
    }

    fn cell(number: Option<usize>, sign: &'static str, tint: Option<Hsla>, text: Option<AnyElement>, t: &Theme) -> gpui::Div {
        div()
            .flex_1()
            .min_w(px(0.))
            .h(px(LINE))
            .flex()
            .items_center()
            .overflow_hidden()
            .when_some(tint, |d, tint| d.bg(tint))
            .child(div().w(px(50.)).flex_none().pr(px(9.)).text_right().text_color(t.text_faint).text_size(px(11.)).children(number.map(|n| (n + 1).to_string())))
            .child(div().w(px(14.)).flex_none().text_color(t.text_soft).child(sign))
            .child(div().flex_1().min_w(px(0.)).whitespace_nowrap().overflow_hidden().children(text))
    }

    fn fold(count: usize, t: &Theme) -> AnyElement {
        let label = if count == 1 { tr("1 line is the same").to_string() } else { trf("{} lines are the same", &[&format::thousands(count as u64)]) };
        div().h(px(LINE)).w_full().flex().items_center().justify_center().bg(t.control.opacity(0.5)).child(small(label, t.text_soft)).into_any_element()
    }

    fn row(&self, ix: usize, diff: &Diff, t: &Theme) -> AnyElement {
        let (red, green) = (t.red.opacity(0.14), t.green.opacity(0.14));
        let (red_word, green_word) = (t.red.opacity(0.38), t.green.opacity(0.38));
        let empty = || Self::cell(None, "", Some(t.control.opacity(0.35)), None, t);
        let pair = |left: gpui::Div, right: gpui::Div| div().w_full().flex().gap(px(2.)).child(left).child(right).into_any_element();
        match self.rows[ix] {
            Row::Same(l, r) => pair(Self::cell(Some(l), "", None, Some(Self::text(&diff.left[l], Vec::new(), red)), t), Self::cell(Some(r), "", None, Some(Self::text(&diff.right[r], Vec::new(), red)), t)),
            Row::Changed(l, r) => {
                let (old, new) = words(&diff.left[l], &diff.right[r], self.rules);
                pair(
                    Self::cell(Some(l), "−", Some(red), Some(Self::text(&diff.left[l], old, red_word)), t),
                    Self::cell(Some(r), "+", Some(green), Some(Self::noted(Self::text(&diff.right[r], new, green_word), diff.unseen(l, r), t)), t),
                )
            }
            Row::Removed(l) => pair(Self::cell(Some(l), "−", Some(red), Some(Self::text(&diff.left[l], Vec::new(), red)), t), empty()),
            Row::Added(r) => pair(empty(), Self::cell(Some(r), "+", Some(green), Some(Self::text(&diff.right[r], Vec::new(), green)), t)),
            Row::Folded(count) => Self::fold(count, t),
        }
    }

    fn inline_row(&self, line: Line, diff: &Diff, t: &Theme) -> AnyElement {
        let (tint, word) = if matches!(line, Line::Old(..)) { (t.red.opacity(0.14), t.red.opacity(0.38)) } else { (t.green.opacity(0.14), t.green.opacity(0.38)) };
        let number = |n: Option<usize>| div().w(px(50.)).h(px(LINE)).flex().flex_none().items_center().justify_end().text_color(t.text_faint).text_size(px(11.)).children(n.map(|n| (n + 1).to_string()));
        let row = |first: Option<usize>, cell: gpui::Div| div().w_full().flex().child(number(first)).child(cell).into_any_element();
        match line {
            Line::Same(l, r) => row(Some(l), Self::cell(Some(r), "", None, Some(Self::text(&diff.left[l], Vec::new(), word)), t)),
            Line::Old(l, r) => {
                let marks = r.map_or(Vec::new(), |r| words(&diff.left[l], &diff.right[r], self.rules).0);
                row(Some(l), Self::cell(None, "−", Some(tint), Some(Self::text(&diff.left[l], marks, word)), t))
            }
            Line::New(r, l) => {
                let marks = l.map_or(Vec::new(), |l| words(&diff.left[l], &diff.right[r], self.rules).1);
                row(None, Self::cell(Some(r), "+", Some(tint), Some(Self::noted(Self::text(&diff.right[r], marks, word), l.and_then(|l| diff.unseen(l, r)), t)), t))
            }
            Line::Folded(count) => Self::fold(count, t),
        }
    }

    /// The inline view shows a run of changes as all old lines, then all new ones.
    fn inline_lines(rows: &[Row]) -> Vec<Line> {
        let mut lines = Vec::new();
        let mut new = Vec::new();
        for row in rows {
            match *row {
                Row::Changed(l, r) => {
                    lines.push(Line::Old(l, Some(r)));
                    new.push(Line::New(r, Some(l)));
                }
                Row::Removed(l) => lines.push(Line::Old(l, None)),
                Row::Added(r) => new.push(Line::New(r, None)),
                Row::Same(l, r) => {
                    lines.append(&mut new);
                    lines.push(Line::Same(l, r));
                }
                Row::Folded(count) => {
                    lines.append(&mut new);
                    lines.push(Line::Folded(count));
                }
            }
        }
        lines.append(&mut new);
        lines
    }

    fn editor_card(&self, side: usize, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        card(t)
            .flex_1()
            .min_w(px(0.))
            .p(px(11.))
            .flex()
            .flex_col()
            .on_drop(cx.listener(move |this, paths: &ExternalPaths, _, cx| {
                cx.stop_propagation();
                this.open(side, paths.paths().to_vec(), cx);
            }))
            .child(
                div()
                    .h(px(38.))
                    .flex_none()
                    .pb(px(9.))
                    .pl(px(7.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().flex_1().min_w(px(0.)).child(heading(self.name(side)).truncate()))
                    .child(button(("open", side), "Open…").icon("folder").on_click(cx.listener(move |_, _, _, cx| pick_paths(false, true, cx, move |this: &mut Self, paths, cx| this.open(side, paths, cx)))))
                    .child(button(("paste", side), "Paste").icon("clipboard").on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                            this.sides[side].name = None;
                            this.sides[side].editor.update(cx, |editor, cx| editor.set_text(&text, cx));
                            drafts::note(if side == 0 { "diff-left" } else { "diff-right" }, &text, cx);
                            this.compare(cx);
                        }
                    }))),
            )
            .child(div().flex_1().min_h(px(0.)).rounded(px(16.)).bg(t.inset).px(px(14.)).py(px(12.)).text_size(px(13.)).child(self.sides[side].editor.clone()))
    }

    fn result(&self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(diff) = &self.diff else {
            return card(t).flex_1().flex().items_center().justify_center().child(small("Add two texts to compare them.", t.text_soft).text_size(px(13.))).into_any_element();
        };
        let inline = self.tab == TABS[2];
        let body = if diff.same() {
            div().flex_1().flex().items_center().justify_center().child(small("Both texts are the same.", t.text_soft).text_size(px(14.))).into_any_element()
        } else {
            let lines = Arc::new(if inline { Self::inline_lines(&self.rows) } else { Vec::new() });
            let count = if inline { lines.len() } else { self.rows.len() };
            let diff = diff.clone();
            uniform_list(
                "diff",
                count,
                cx.processor(move |this, range: Range<usize>, _, cx| {
                    let t = theme(cx);
                    range.map(|ix| if inline { this.inline_row(lines[ix], &diff, &t) } else { this.row(ix, &diff, &t) }).collect::<Vec<_>>()
                }),
            )
            .track_scroll(&self.scroll)
            .flex_1()
            .into_any_element()
        };
        let names = div().h(px(30.)).flex_none().px(px(12.)).flex().items_center().map(|d| {
            if inline {
                d.child(small(format!("{} → {}", self.name(0), self.name(1)), t.text_soft).truncate())
            } else {
                d.children([0, 1].map(|side| div().flex_1().min_w(px(0.)).child(small(self.name(side), t.text_soft).truncate())))
            }
        });
        card(t)
            .flex_1()
            .min_w(px(0.))
            .p(px(11.))
            .flex()
            .flex_col()
            .child(names)
            .child(div().flex_1().min_h(px(0.)).flex().flex_col().rounded(px(16.)).bg(t.inset).py(px(8.)).overflow_hidden().font_family(MONO).text_size(px(12.5)).child(body))
            .into_any_element()
    }
}

impl Render for DiffView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        let view = cx.entity();
        let tabs = segments("diff-tab", &TABS, self.tab, true, &t, move |tab, _, cx| {
            view.update(cx, |this, cx| {
                this.tab = tab;
                cx.notify();
            })
        });
        let main = if self.tab == TABS[0] {
            div().flex_1().min_w(px(0.)).flex().gap(GAP).child(self.editor_card(0, &t, cx)).child(self.editor_card(1, &t, cx))
        } else {
            div().flex_1().min_w(px(0.)).flex().child(self.result(&t, cx))
        };
        let (removed, added) = self.diff.as_ref().map_or((0, 0), |diff| (diff.removed, diff.added));
        let differs = removed + added > 0;
        let summary = soft_card(&t)
            .w_full()
            .flex_none()
            .p(px(17.))
            .flex()
            .flex_col()
            .gap(px(13.))
            .child(heading("Changes"))
            .child(if self.diff.is_none() {
                small("Nothing to compare yet", t.text_soft)
            } else if differs {
                div().flex().gap(px(7.)).child(pill(format!("−{}", format::thousands(removed as u64)), t.red, white())).child(pill(format!("+{}", format::thousands(added as u64)), t.green, white())).child(small(
                    format::count(self.changes.len(), "place"),
                    t.text_soft,
                ).pt(px(3.)))
            } else {
                small("No differences", t.green)
            })
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(button("previous", "Previous").disabled(!differs || self.tab == TABS[0]).on_click(cx.listener(|this, _, _, cx| this.step(-1, cx))))
                    .child(button("next", "Next").disabled(!differs || self.tab == TABS[0]).on_click(cx.listener(|this, _, _, cx| this.step(1, cx)))),
            )
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(button("copy-patch", "Copy Patch").primary().icon("copy").disabled(!differs).on_click(cx.listener(|this, _, _, cx| {
                        if let Some(diff) = &this.diff {
                            copy(diff.patch(&this.name(0), &this.name(1)), cx);
                        }
                    })))
                    .child(button("swap", "Swap").icon("arrow-left-right").on_click(cx.listener(|this, _, _, cx| this.swap(cx)))),
            );
        let side = div().w(SIDEBAR).flex_none().flex().flex_col().gap(GAP).child(summary).child(card(&t).w_full().flex_1().min_h(px(0.)).child(self.options.clone()));
        tool_page(self.tool, &t, cx)
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                let side = usize::from(!this.sides[0].editor.read(cx).text().is_empty());
                this.open(side, paths.paths().to_vec(), cx);
            }))
            .child(div().pb(px(12.)).flex().child(tabs))
            .child(div().flex_1().min_h(px(0.)).flex().gap(GAP).child(main).child(side))
    }
}
