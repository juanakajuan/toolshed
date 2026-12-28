//! One screen for every tool that is a list: rows with switches, choices, sliders and buttons,
//! a search box, a card with totals, and a question before anything risky.

use std::cell::Cell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::{Bounds, Context, Entity, ExternalPaths, FontWeight, Hsla, IntoElement, MouseButton, MouseMoveEvent, Pixels, SharedString, Task, Window, canvas, div, img, prelude::*, px, white};

use crate::catalog::Tool;
use crate::format::{self, tilde};
use crate::theme::{Theme, theme};
use crate::tools::system::rows::{Act, Action, Control, Loaded, Outcome, Page, Picture, Plan, Row, Source, Tone};
use crate::ui::editor::{Editor, EditorEvent, Mode};
use crate::ui::home::{empty_state, tool_page};
use crate::ui::widgets::{GAP, Look, SIDEBAR, button, card, figure, heading, icon, pick_paths, pill, small, soft_card, switch, tile, toast, toast_error};

struct Question {
    row: String,
    act: Act,
    text: String,
    yes: String,
}

pub struct RowsView {
    tool: &'static Tool,
    source: Arc<dyn Source>,
    page: Page,
    search: Entity<Editor>,
    loaded: Loaded,
    problem: Option<String>,
    question: Option<Question>,
    plan: Option<Plan>,
    /// The row being worked on. Empty for the whole list.
    busy: Option<String>,
    loading: Option<Task<()>>,
    acting: Task<()>,
    listening: Task<()>,
    tracks: HashMap<String, Rc<Cell<Bounds<Pixels>>>>,
    dragging: Option<String>,
    /// Slider moves are sent once the hand rests, one task per row.
    slides: HashMap<String, Task<()>>,
}

impl RowsView {
    pub fn new(tool: &'static Tool, source: Arc<dyn Source>, files: Vec<PathBuf>, cx: &mut Context<Self>) -> Self {
        let page = source.page();
        let search = cx.new(|cx| Editor::new(Mode::Line, page.search.unwrap_or("Search"), cx));
        cx.subscribe(&search, |_, _, _: &EditorEvent, cx| cx.notify()).detach();
        if !files.is_empty() {
            source.open(absolute(files));
        }
        let mut view = Self {
            tool,
            page,
            search,
            loaded: Loaded::default(),
            problem: None,
            question: None,
            plan: None,
            busy: None,
            loading: None,
            acting: Task::ready(()),
            listening: Task::ready(()),
            tracks: HashMap::new(),
            dragging: None,
            slides: HashMap::new(),
            source,
        };
        if let Some(changes) = view.source.changes() {
            view.listening = cx.spawn(async move |this, cx| {
                while changes.recv().await.is_ok() {
                    if this.update(cx, |this, cx| this.reload(cx)).is_err() {
                        break;
                    }
                }
            });
        }
        view.reload(cx);
        view
    }

    /// Reads the list again. A newer read replaces one still going.
    fn reload(&mut self, cx: &mut Context<Self>) {
        let source = self.source.clone();
        let job = cx.background_spawn(async move { source.load() });
        self.loading = Some(cx.spawn(async move |this, cx| {
            let loaded = job.await;
            let _ = this.update(cx, |this, cx| {
                this.loading = None;
                this.busy = None;
                match loaded {
                    Ok(loaded) => {
                        this.loaded = loaded;
                        this.problem = None;
                    }
                    Err(err) => {
                        this.loaded = Loaded::default();
                        this.problem = Some(format!("{err:#}"));
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn open(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if self.page.choose.is_none() || self.busy.is_some() {
            return;
        }
        self.source.open(absolute(paths));
        self.plan = None;
        self.question = None;
        self.reload(cx);
    }

    fn act(&mut self, row: String, act: Act, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        self.question = None;
        self.plan = None;
        self.busy = Some(row.clone());
        let source = self.source.clone();
        let job = cx.background_spawn(async move { source.act(&row, act) });
        self.acting = cx.spawn(async move |this, cx| {
            let done = job.await;
            let _ = this.update(cx, |this, cx| {
                match done {
                    Ok(Outcome::Quiet) => {}
                    Ok(Outcome::Done(text)) => toast(text, None, cx),
                    Ok(Outcome::Copy(item)) => {
                        cx.write_to_clipboard(item);
                        toast("Copied", None, cx);
                    }
                    Ok(Outcome::Plan(plan)) => {
                        this.plan = Some(plan);
                        this.busy = None;
                        return cx.notify();
                    }
                    Err(err) => toast_error(format!("{err:#}"), cx),
                }
                this.reload(cx);
            });
        });
        cx.notify();
    }

    /// Asks first when there is a question to ask.
    fn try_act(&mut self, row: String, act: Act, question: Option<String>, yes: String, cx: &mut Context<Self>) {
        match question {
            Some(text) => {
                self.question = Some(Question { row, act, text, yes });
                cx.notify();
            }
            None => self.act(row, act, cx),
        }
    }

    fn slide(&mut self, id: &str, at: Pixels, cx: &mut Context<Self>) {
        let Some(track) = self.tracks.get(id).map(|track| track.get()) else { return };
        let Some(row) = self.loaded.rows.iter_mut().find(|row| row.id == id) else { return };
        let Some(Control::Slider { value, min, max, step, .. }) = &mut row.control else { return };
        let fraction = ((at - track.origin.x) / track.size.width).clamp(0., 1.);
        let steps = (fraction * (*max - *min) as f32 / *step as f32).round() as i32;
        let new = (*min + steps * *step).min(*max);
        if new == *value {
            return;
        }
        *value = new;
        let (source, id) = (self.source.clone(), id.to_string());
        let key = id.clone();
        self.slides.insert(key, cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(250)).await;
            let done = cx.background_spawn(async move { source.act(&id, Act::Slide(new)) }).await;
            if let Err(err) = done {
                let _ = this.update(cx, |this, cx| {
                    toast_error(format!("{err:#}"), cx);
                    this.reload(cx);
                });
            }
        }));
        cx.notify();
    }

    fn slider(&mut self, id: &str, value: i32, (min, max): (i32, i32), unit: &'static str, t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let track = self.tracks.entry(id.to_string()).or_default().clone();
        let fraction = (value - min) as f32 / (max - min).max(1) as f32;
        let key = id.to_string();
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(12.))
            .child(
                div()
                    .id(SharedString::from(format!("slide-{id}")))
                    .relative()
                    .w(px(190.))
                    .h(px(24.))
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .child(canvas(move |bounds, _, _| track.set(bounds), |_, _, _, _| {}).absolute().size_full())
                    .child(
                        div().w_full().h(px(6.)).rounded_full().bg(t.control_hover).child(div().h_full().rounded_full().bg(t.accent).w(gpui::relative(fraction))),
                    )
                    .child(
                        div().absolute().left(gpui::relative(fraction)).ml(px(-8.)).top(px(4.)).size(px(16.)).rounded_full().bg(white()).border_1().border_color(t.separator).shadow(crate::ui::widgets::shadow(t, 1., 3.)),
                    )
                    .on_mouse_down(MouseButton::Left, cx.listener(move |this, event: &gpui::MouseDownEvent, _, cx| {
                        this.dragging = Some(key.clone());
                        this.slide(&key, event.position.x, cx);
                    })),
            )
            .child(div().w(px(46.)).text_right().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).child(format!("{value}{unit}")))
    }

    fn action_button(&self, row: &str, action: &Action, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (id, action, busy) = (row.to_string(), action.clone(), self.busy.is_some());
        let label = action.label.clone();
        let mut made = button(SharedString::from(format!("{id}/{}", action.key)), label.clone()).disabled(busy || !action.enabled);
        if let Some(icon) = action.icon {
            made = made.icon(icon);
        }
        if action.main {
            made = made.primary();
        }
        made.on_click(cx.listener(move |this, _, _, cx| {
            cx.stop_propagation();
            this.try_act(id.clone(), Act::Press(action.key), action.confirm.clone(), label.trim_end_matches('…').to_string(), cx);
        }))
    }

    fn answers(&self, cx: &mut Context<Self>) -> gpui::Div {
        let yes = self.question.as_ref().map(|question| question.yes.clone()).unwrap_or_default();
        div()
            .flex()
            .flex_none()
            .justify_end()
            .gap(px(8.))
            .child(button("no", "Cancel").on_click(cx.listener(|this, _, _, cx| {
                cx.stop_propagation();
                this.question = None;
                cx.notify();
            })))
            .child(button("yes", yes).look(Look::Danger).on_click(cx.listener(|this, _, _, cx| {
                cx.stop_propagation();
                if let Some(question) = this.question.take() {
                    this.act(question.row, question.act, cx);
                }
            })))
    }

    fn row(&mut self, row: &Row, last: bool, slim: bool, t: &Theme, cx: &mut Context<Self>) -> gpui::AnyElement {
        let asked = self.question.as_ref().filter(|question| question.row == row.id).map(|question| question.text.clone());
        let busy = self.busy.as_deref() == Some(row.id.as_str());
        let (fallback, teal) = (row.icon, t.teal);
        let picture = match &row.picture {
            Some(Picture::File(path)) => {
                img(path.clone()).size(px(32.)).flex_none().object_fit(gpui::ObjectFit::Contain).with_fallback(move || tile(fallback, 32., teal).into_any_element()).into_any_element()
            }
            Some(Picture::Image(image)) => div().size(px(40.)).flex_none().rounded(px(8.)).overflow_hidden().bg(t.inset).child(img(image.clone()).size_full().object_fit(gpui::ObjectFit::Contain)).into_any_element(),
            None => tile(row.icon, 32., t.teal).into_any_element(),
        };
        let tone = |tone: Tone| -> (Hsla, Hsla) {
            let color = match tone {
                Tone::Good => t.green,
                Tone::Warn => t.orange,
                Tone::Bad => t.red,
                Tone::Info => t.accent_text,
                Tone::Quiet => return (t.control, t.text_soft),
            };
            (color.opacity(0.16), color)
        };

        let mut end = div().flex().flex_none().items_center().gap(px(10.));
        if asked.is_some() {
            end = end.child(self.answers(cx));
        } else if busy {
            end = end.child(small("Working…", t.text_soft));
        } else {
            if let Some((text, kind)) = &row.badge {
                let (bg, fg) = tone(*kind);
                end = end.child(pill(text.clone(), bg, fg));
            }
            if let Some(value) = &row.value {
                end = end.child(div().max_w(px(260.)).truncate().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).child(value.clone()));
            }
            for action in &row.actions {
                end = end.child(self.action_button(&row.id, action, cx));
            }
            match row.control.clone() {
                Some(Control::Switch { on, confirm_off }) => {
                    let id = row.id.clone();
                    end = end.child(div().id(SharedString::from(format!("switch-{id}"))).p(px(4.)).cursor_pointer().child(switch(on, t)).on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        let question = if on { confirm_off.clone() } else { None };
                        this.try_act(id.clone(), Act::Switch(!on), question, "Turn Off".into(), cx);
                    })));
                }
                Some(Control::Slider { value, min, max, unit, .. }) => end = end.child(self.slider(&row.id, value, (min, max), unit, t, cx)),
                Some(Control::Choice { options, current, confirm }) => {
                    let (on_bg, hover) = (t.selected, t.control_hover);
                    end = end.child(div().flex().rounded(px(7.)).bg(t.control).children(options.into_iter().map(|(value, label)| {
                        let (on, id, confirm) = (value == current, row.id.clone(), confirm.clone());
                        div()
                            .id(SharedString::from(format!("choose-{id}-{value}")))
                            .h(px(24.))
                            .px(px(10.))
                            .flex()
                            .items_center()
                            .rounded(px(7.))
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .whitespace_nowrap()
                            .cursor_pointer()
                            .map(|d| if on { d.bg(on_bg) } else { d.hover(move |s| s.bg(hover)) })
                            .child(label.clone())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                if !on {
                                    let question = confirm.as_ref().map(|text| text.replace("{}", &label));
                                    this.try_act(id.clone(), Act::Choose(value.clone()), question, "Switch".into(), cx);
                                }
                            }))
                    })));
                }
                None => {}
            }
        }

        let hover = t.group;
        let id = row.id.clone();
        let question_color = t.orange;
        div()
            .id(SharedString::from(format!("row-{id}")))
            .min_h(px(54.))
            .flex()
            .items_center()
            .gap(px(12.))
            .when(!slim, |d| d.px(px(8.)).rounded(px(12.)))
            .when(row.indent, |d| d.pl(px(44.)))
            .when(row.click, |d| {
                d.cursor_pointer().hover(move |s| s.bg(hover)).on_click(cx.listener(move |this, _, _, cx| this.act(id.clone(), Act::Click, cx)))
            })
            .when(!slim, |d| d.child(picture))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .min_h(px(54.))
                    .py(px(8.))
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .when(!last, |d| d.border_b_1().border_color(t.separator))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .child(div().text_size(px(13.5)).line_height(px(17.)).font_weight(FontWeight::SEMIBOLD).map(|d| if slim { d } else { d.truncate() }).child(row.title.clone()))
                            .map(|d| match asked {
                                Some(question) => d.child(small(question, question_color).pt(px(2.))),
                                None if row.detail.is_empty() => d,
                                None => d.child(small(row.detail.clone(), t.text_soft).pt(px(2.)).line_clamp(3)),
                            }),
                    )
                    .child(end),
            )
            .into_any_element()
    }

    fn choose_button(&self, id: &'static str, cx: &mut Context<Self>) -> Option<crate::ui::widgets::Button> {
        let choose = self.page.choose?;
        Some(button(id, choose.label).icon(if choose.folder { "folder" } else { "plus" }).on_click(cx.listener(move |_, _, _, cx| pick_paths(choose.folder, false, cx, Self::open))))
    }

    fn list(&mut self, t: &Theme, cx: &mut Context<Self>) -> gpui::AnyElement {
        if let Some(plan) = &self.plan {
            return plan_card(plan, t, |this| &mut this.plan, |this, plan, cx| this.act(plan.row.clone(), Act::Confirm(plan.chosen()), cx), cx);
        }
        let words: Vec<String> = self.search.read(cx).text().to_lowercase().split_whitespace().map(String::from).collect();
        let rows: Vec<Row> = self
            .loaded
            .rows
            .iter()
            .filter(|row| {
                let text = format!("{} {} {}", row.title, row.detail, row.section).to_lowercase();
                words.iter().all(|word| text.contains(word.as_str()))
            })
            .cloned()
            .collect();
        let loading = self.loading.is_some();
        let top = div()
            .p(px(16.))
            .pb(px(6.))
            .flex()
            .flex_none()
            .items_center()
            .gap(px(10.))
            .map(|d| match (&self.loaded.subject, self.page.search) {
                (Some(path), _) => {
                    let name = if self.page.choose.as_ref().is_some_and(|choose| choose.folder) { tilde(path) } else { format::file_name(path) };
                    d.child(div().flex_1().min_w(px(0.)).child(heading(name).truncate()))
                }
                (None, Some(_)) => d.child(
                    div()
                        .flex_1()
                        .max_w(px(330.))
                        .h(px(32.))
                        .px(px(11.))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .rounded_full()
                        .bg(t.inset)
                        .text_size(px(13.))
                        .child(icon("search", 14., t.text_soft))
                        .child(div().flex_1().overflow_hidden().child(self.search.clone())),
                ),
                _ => d.child(heading(self.tool.name)),
            })
            .child(div().flex_1())
            .when(loading && self.busy.is_none(), |d| d.child(small(self.page.busy, t.text_faint)))
            .children(self.choose_button("choose", cx))
            .child(button("refresh", "Refresh").icon("refresh-cw").disabled(loading || self.busy.is_some()).on_click(cx.listener(|this, _, _, cx| {
                this.question = None;
                this.reload(cx);
            })));

        let middle = |inner: gpui::Div| div().flex_1().flex().items_center().justify_center().p(px(20.)).child(inner).into_any_element();
        let body = if let Some(problem) = &self.problem {
            middle(empty_state("circle-alert", "That didn’t work", problem.clone(), t))
        } else if self.loaded.rows.is_empty() && loading {
            middle(empty_state(self.tool.icon, self.page.busy, "", t))
        } else if self.loaded.rows.is_empty() {
            let (icon, title, note) = self.page.empty;
            middle(empty_state(icon, title, note, t).children(self.choose_button("choose-first", cx).map(|choose| div().pt(px(8.)).child(choose.primary()))))
        } else if rows.is_empty() {
            middle(empty_state("search", "Nothing matches that", "Try another word.", t))
        } else {
            let mut list = div().id("rows").flex_1().min_h(px(0.)).overflow_y_scroll().px(px(10.)).pb(px(8.));
            let mut section = "";
            for (i, row) in rows.iter().enumerate() {
                if row.section != section {
                    section = &row.section;
                    // A group that starts with its own name needs no heading.
                    let shown = if row.title == section { String::new() } else { section.to_string() };
                    list = list.child(small(shown, t.text_faint).font_weight(FontWeight::SEMIBOLD).px(px(8.)).pt(px(if i == 0 { 6. } else { 16. })).pb(px(4.)));
                }
                let last = rows.get(i + 1).is_none_or(|next| next.section != row.section);
                list = list.child(self.row(row, last, false, t, cx));
            }
            list.into_any_element()
        };
        div().size_full().flex().flex_col().child(top).child(body).into_any_element()
    }
}

/// A last look at what is about to happen, with a check mark for each part.
/// `slot` is where the view keeps the plan, and `go` gets it back when it is confirmed.
pub fn plan_card<V: 'static>(plan: &Plan, t: &Theme, slot: fn(&mut V) -> &mut Option<Plan>, go: fn(&mut V, Plan, &mut Context<V>), cx: &mut Context<V>) -> gpui::AnyElement {
    let chosen: Vec<_> = plan.items.iter().filter(|item| item.on).collect();
    let size: u64 = chosen.iter().map(|item| item.size).sum();
    div()
        .size_full()
        .p(px(18.))
        .flex()
        .flex_col()
        .child(heading(plan.title.clone()))
        .child(small(plan.note.clone(), t.text_soft).line_height(px(17.)).pt(px(4.)).pb(px(10.)))
        .child(div().id("plan").flex_1().min_h(px(0.)).overflow_y_scroll().children(plan.items.iter().enumerate().map(|(i, item)| {
            let (on, fixed) = (item.on, item.fixed);
            let hover = t.group;
            div()
                .id(i)
                .min_h(px(40.))
                .px(px(8.))
                .flex()
                .items_center()
                .gap(px(11.))
                .rounded(px(9.))
                .when(!fixed, |d| {
                    d.cursor_pointer().hover(move |s| s.bg(hover)).on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(item) = slot(this).as_mut().and_then(|plan| plan.items.get_mut(i)) {
                            item.on = !item.on;
                            cx.notify();
                        }
                    }))
                })
                .child(
                    div()
                        .size(px(16.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(5.))
                        .border_1()
                        .border_color(if on { t.accent } else { t.text_faint })
                        .when(on, |d| d.bg(t.accent).child(icon("check", 11., white())))
                        .when(fixed, |d| d.opacity(0.5)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .py(px(5.))
                        .child(div().truncate().text_size(px(13.)).font_weight(FontWeight::MEDIUM).child(item.title.clone()))
                        .when(!item.detail.is_empty(), |d| d.child(small(item.detail.clone(), t.text_soft).truncate())),
                )
                .when(item.size > 0, |d| d.child(div().flex_none().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).child(format::size(item.size))))
        })))
        .child(
            div()
                .pt(px(12.))
                .flex()
                .items_center()
                .gap(px(8.))
                .child(small(if size > 0 { format!("{} chosen", format::size(size)) } else { String::new() }, t.text_soft))
                .child(div().flex_1())
                .child(button("plan-cancel", "Cancel").on_click(cx.listener(move |this, _, _, cx| {
                    *slot(this) = None;
                    cx.notify();
                })))
                .child(button("plan-confirm", plan.confirm.clone()).look(Look::Danger).disabled(chosen.is_empty()).on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(plan) = slot(this).take() {
                        go(this, plan, cx);
                    }
                }))),
        )
        .into_any_element()
}

fn absolute(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    paths.into_iter().map(|path| std::path::absolute(&path).unwrap_or(path)).collect()
}

impl Render for RowsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        let list = self.list(&t, cx);

        let options = self.loaded.options.clone();
        let shown = options.len();
        let options: Vec<_> = options.iter().enumerate().map(|(i, row)| self.row(row, i + 1 == shown, true, &t, cx)).collect();
        let about = card(&t)
            .id("about")
            .flex_1()
            .min_h(px(0.))
            .overflow_y_scroll()
            .p(px(17.))
            .child(heading(self.page.about_title))
            .child(small(self.page.about, t.text_soft).line_height(px(17.)).pt(px(5.)))
            .when(shown > 0, |d| d.child(div().mt(px(12.)).border_t_1().border_color(t.separator).children(options)));

        let totals = &self.loaded.totals;
        let whole = self.question.as_ref().filter(|question| question.row.is_empty()).map(|question| question.text.clone());
        let buttons = if whole.is_some() {
            self.answers(cx)
        } else {
            div().flex().flex_wrap().justify_end().gap(px(8.)).children(totals.actions.iter().map(|action| self.action_button("", action, cx)))
        };
        let working = self.busy.as_deref() == Some("");
        let totals = (!totals.title.is_empty()).then(|| {
            soft_card(&t)
                .min_h(px(198.))
                .flex_none()
                .p(px(18.))
                .flex()
                .flex_col()
                .child(small(totals.title.clone(), t.text_soft).font_weight(FontWeight::MEDIUM))
                .child(figure(totals.number.clone(), totals.unit.clone(), 44., &t).pt(px(8.)))
                .child(small(whole.clone().unwrap_or_else(|| totals.note.clone()), if whole.is_some() { t.orange } else { t.text_soft }).line_height(px(16.)).pt(px(9.)).pb(px(12.)))
                .child(div().flex_1())
                .child(if working { div().flex().justify_end().child(small("Working…", t.text_soft)) } else { buttons })
        });

        tool_page(self.tool, &t, cx)
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| this.open(paths.paths().to_vec(), cx)))
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if let Some(id) = this.dragging.clone() {
                    if event.pressed_button == Some(MouseButton::Left) {
                        this.slide(&id, event.position.x, cx);
                    } else {
                        this.dragging = None;
                    }
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, _| this.dragging = None))
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .flex()
                    .gap(GAP)
                    .child(card(&t).flex_1().min_w(px(0.)).overflow_hidden().child(list))
                    .child(div().w(SIDEBAR).flex_none().flex().flex_col().gap(GAP).child(about).children(totals)),
            )
    }
}
