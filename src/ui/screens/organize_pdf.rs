//! Pages of one or more PDFs as a grid, to put in order, turn and remove.

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context as _, Result, bail};
use gpui::{
    Bounds, ClickEvent, Context, DragMoveEvent, ExternalPaths, FocusHandle, IntoElement, KeyBinding, MouseButton, Pixels, RenderImage, Window, actions, canvas, div, img, point,
    prelude::*, px, uniform_list,
};
use image::RgbaImage;
use lopdf::Document;
use smallvec::SmallVec;

use crate::catalog::Tool;
use crate::format;
use crate::jobs::{Cancel, free_path, with_job};
use crate::options::Opts;
use crate::store::{OutputKind, Store};
use crate::theme::{Theme, theme};
use crate::tools::pdf_edit::{self, Pick};
use crate::ui::home::{empty_state, tool_page};
use crate::ui::widgets::{GAP, button, card, figure, icon, pick_paths, round_button, small, soft_card, toast, toast_error};

actions!(organize, [Remove, Undo, Redo, SelectAll, SelectNone]);

const TILE: f32 = 164.;
const ROW: f32 = 212.;
const THUMB: u32 = 260;

struct Source {
    path: PathBuf,
    doc: Arc<Document>,
}

#[derive(Clone, Copy, PartialEq)]
struct Item {
    id: u64,
    pick: Pick,
}

/// The pages being dragged, by id.
struct Dragged(BTreeSet<u64>);

struct Ghost(usize, Option<Arc<RenderImage>>);

impl Render for Ghost {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        div().relative().children(self.1.clone().map(|picture| img(picture).max_w(px(110.)).max_h(px(130.)).opacity(0.85))).child(
            div()
                .absolute()
                .top(px(-8.))
                .left(px(-8.))
                .px(px(8.))
                .py(px(3.))
                .rounded_full()
                .bg(t.accent)
                .text_color(gpui::white())
                .text_size(px(12.))
                .child(format::count(self.0, "page")),
        )
    }
}

pub struct OrganizeView {
    tool: &'static Tool,
    focus: FocusHandle,
    sources: Vec<Source>,
    items: Vec<Item>,
    undo: Vec<Vec<Item>>,
    redo: Vec<Vec<Item>>,
    next_id: u64,
    selected: BTreeSet<u64>,
    /// Where a range selection starts.
    anchor: Option<u64>,
    /// Where the dragged pages would go.
    gap: Option<usize>,
    pictures: HashMap<(usize, usize), Option<RgbaImage>>,
    turned: HashMap<(usize, usize, i64), Arc<RenderImage>>,
    columns: usize,
    list: gpui::UniformListScrollHandle,
    drawing: bool,
    opening: bool,
    busy: Option<Arc<Cancel>>,
    unsaved: bool,
    loads: Arc<Cancel>,
}

impl OrganizeView {
    pub fn new(tool: &'static Tool, files: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            const HERE: Option<&str> = Some("Organize");
            cx.bind_keys([
                KeyBinding::new("delete", Remove, HERE),
                KeyBinding::new("backspace", Remove, HERE),
                KeyBinding::new("ctrl-z", Undo, HERE),
                KeyBinding::new("ctrl-shift-z", Redo, HERE),
                KeyBinding::new("ctrl-y", Redo, HERE),
                KeyBinding::new("ctrl-a", SelectAll, HERE),
                KeyBinding::new("escape", SelectNone, HERE),
            ]);
        });
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let mut view = Self {
            tool,
            focus,
            sources: Vec::new(),
            items: Vec::new(),
            undo: Vec::new(),
            redo: Vec::new(),
            next_id: 0,
            selected: BTreeSet::new(),
            anchor: None,
            gap: None,
            pictures: HashMap::new(),
            turned: HashMap::new(),
            columns: 5,
            list: gpui::UniformListScrollHandle::new(),
            drawing: false,
            opening: false,
            busy: None,
            unsaved: false,
            loads: Arc::default(),
        };
        if !files.is_empty() {
            view.open(files, cx);
        }
        view
    }

    pub fn open(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if self.opening || self.busy.is_some() {
            return toast_error("Wait for this to finish first", cx);
        }
        self.opening = true;
        let cancel = self.loads.clone();
        let opened = cx.background_spawn(async move {
            let paths: Vec<PathBuf> = paths
                .iter()
                .flat_map(|path| walkdir::WalkDir::new(path).sort_by_file_name().into_iter().flatten().map(|entry| entry.into_path()))
                .filter(|path| path.is_file() && format::extension(path) == "pdf")
                .filter_map(|path| std::path::absolute(path).ok())
                .collect();
            if paths.is_empty() {
                bail!("This works with PDF");
            }
            let mut opened = Vec::new();
            for path in paths {
                let doc = with_job(std::slice::from_ref(&path), &Opts::default(), &cancel, &|_| {}, &std::env::temp_dir(), |job| pdf_edit::open(&job.input().safe));
                let doc = doc.with_context(|| format::file_name(&path))?;
                let pages = doc.get_pages().len();
                opened.push((Source { path, doc: Arc::new(doc) }, pages));
            }
            Ok(opened)
        });
        cx.spawn(async move |this, cx| {
            let opened = opened.await;
            let _ = this.update(cx, |this, cx| {
                this.opening = false;
                cx.notify();
                let opened = match opened {
                    Ok(opened) => opened,
                    Err(err) => return toast_error(format!("{err:#}"), cx),
                };
                let fresh = this.sources.is_empty();
                let before = this.items.clone();
                for (source, pages) in opened {
                    let index = this.sources.len();
                    this.sources.push(source);
                    for page in 0..pages {
                        this.next_id += 1;
                        this.items.push(Item { id: this.next_id, pick: Pick { source: index, page, turn: 0 } });
                    }
                }
                if !fresh {
                    this.undo.push(before);
                    this.redo.clear();
                    this.unsaved = true;
                }
                this.draw(cx);
            });
        })
        .detach();
        cx.notify();
    }

    /// Draws the pages in the background, a few at a time.
    fn draw(&mut self, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.drawing, true) {
            return;
        }
        cx.spawn(async move |this, cx| {
            loop {
                let next = this.update(cx, |this, cx| {
                    let mut wanted: Vec<_> = this.items.iter().map(|item| (item.pick.source, item.pick.page)).filter(|key| !this.pictures.contains_key(key)).collect();
                    // Pages in view come first.
                    let seen = this.list.0.borrow().base_handle.offset().y / px(-ROW);
                    let first = (seen.max(0.) as usize * this.columns).min(this.items.len());
                    let near = this.items[first..].iter().map(|item| (item.pick.source, item.pick.page)).find(|key| !this.pictures.contains_key(key));
                    if let Some(at) = near.and_then(|near| wanted.iter().position(|key| *key == near)) {
                        wanted.rotate_left(at);
                    }
                    wanted.truncate(4);
                    this.drawing = !wanted.is_empty();
                    let tasks: Vec<_> = wanted
                        .into_iter()
                        .map(|(source, page)| {
                            let (path, cancel) = (this.sources[source].path.clone(), this.loads.clone());
                            let task = cx.background_spawn(async move {
                                with_job(&[path], &Opts::default(), &cancel, &|_| {}, &std::env::temp_dir(), |job| pdf_edit::page_picture(job, &job.input().safe, page, THUMB)).ok()
                            });
                            ((source, page), task)
                        })
                        .collect();
                    (tasks, this.loads.clone())
                });
                let Ok((tasks, loads)) = next else { break };
                if tasks.is_empty() {
                    break;
                }
                for (key, task) in tasks {
                    let picture = task.await;
                    let _ = this.update(cx, |this, cx| {
                        if Arc::ptr_eq(&this.loads, &loads) {
                            this.pictures.insert(key, picture);
                            cx.notify();
                        }
                    });
                }
            }
        })
        .detach();
    }

    fn picture(&mut self, pick: Pick) -> Option<Arc<RenderImage>> {
        let turn = pick.turn.rem_euclid(360);
        if let Some(ready) = self.turned.get(&(pick.source, pick.page, turn)) {
            return Some(ready.clone());
        }
        let picture = self.pictures.get(&(pick.source, pick.page))?.as_ref()?;
        let mut data = match turn {
            90 => image::imageops::rotate90(picture),
            180 => image::imageops::rotate180(picture),
            270 => image::imageops::rotate270(picture),
            _ => picture.clone(),
        };
        data.pixels_mut().for_each(|p| p.0.swap(0, 2));
        let made = Arc::new(RenderImage::new(SmallVec::from_elem(image::Frame::new(data), 1)));
        self.turned.insert((pick.source, pick.page, turn), made.clone());
        Some(made)
    }

    // Changes

    fn checkpoint(&mut self) {
        self.undo.push(self.items.clone());
        self.redo.clear();
        self.unsaved = true;
    }

    fn step(&mut self, back: bool, cx: &mut Context<Self>) {
        let (from, to) = if back { (&mut self.undo, &mut self.redo) } else { (&mut self.redo, &mut self.undo) };
        let Some(then) = from.pop() else { return };
        to.push(std::mem::replace(&mut self.items, then));
        let left: BTreeSet<u64> = self.items.iter().map(|item| item.id).collect();
        self.selected.retain(|id| left.contains(id));
        self.unsaved = true;
        self.draw(cx);
        cx.notify();
    }

    fn turn(&mut self, only: Option<u64>, by: i64, cx: &mut Context<Self>) {
        let ids = only.map_or_else(|| self.selected.clone(), |id| BTreeSet::from([id]));
        if ids.is_empty() {
            return;
        }
        self.checkpoint();
        for item in self.items.iter_mut().filter(|item| ids.contains(&item.id)) {
            item.pick.turn = (item.pick.turn + by).rem_euclid(360);
        }
        cx.notify();
    }

    fn remove(&mut self, only: Option<u64>, cx: &mut Context<Self>) {
        let ids = only.map_or_else(|| self.selected.clone(), |id| BTreeSet::from([id]));
        if ids.is_empty() {
            return;
        }
        if self.items.iter().all(|item| ids.contains(&item.id)) {
            return toast_error("A PDF needs at least one page", cx);
        }
        self.checkpoint();
        self.items.retain(|item| !ids.contains(&item.id));
        self.selected.retain(|id| !ids.contains(id));
        cx.notify();
    }

    fn drop_pages(&mut self, ids: &BTreeSet<u64>, cx: &mut Context<Self>) {
        let Some(gap) = self.gap.take() else { return };
        let before = self.items[..gap.min(self.items.len())].iter().filter(|item| !ids.contains(&item.id)).count();
        let (moved, mut rest): (Vec<Item>, Vec<Item>) = self.items.iter().partition(|item| ids.contains(&item.id));
        rest.splice(before..before, moved);
        if rest != self.items {
            self.checkpoint();
            self.items = rest;
        }
        cx.notify();
    }

    fn click(&mut self, id: u64, event: &ClickEvent, cx: &mut Context<Self>) {
        let keys = event.modifiers();
        let at = |id: u64| self.items.iter().position(|item| item.id == id);
        if keys.shift && let (Some(from), Some(to)) = (self.anchor.and_then(at), at(id)) {
            self.selected = self.items[from.min(to)..=from.max(to)].iter().map(|item| item.id).collect();
        } else if keys.control {
            if !self.selected.remove(&id) {
                self.selected.insert(id);
            }
            self.anchor = Some(id);
        } else {
            self.selected = if self.selected.len() == 1 && self.selected.contains(&id) { BTreeSet::new() } else { BTreeSet::from([id]) };
            self.anchor = Some(id);
        }
        cx.notify();
    }

    fn clear(&mut self, cx: &mut Context<Self>) {
        self.loads.stop();
        self.loads = Arc::default();
        self.sources.clear();
        self.items.clear();
        self.undo.clear();
        self.redo.clear();
        self.selected.clear();
        self.pictures.clear();
        // The window keeps what it has painted until told otherwise.
        self.turned.drain().for_each(|(_, picture)| cx.drop_image(picture, None));
        self.unsaved = false;
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.unsaved {
            self.clear(cx);
            return cx.notify();
        }
        let answer = window.prompt(gpui::PromptLevel::Warning, "Close without saving?", Some("Your changes here will be lost. The original files stay as they are."), &["Close", "Cancel"], cx);
        cx.spawn(async move |this, cx| {
            if answer.await == Ok(0) {
                let _ = this.update(cx, |this, cx| {
                    this.clear(cx);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Saves these pages as one new file.
    fn save(&mut self, only_selected: bool, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let picks: Vec<Pick> = self.items.iter().filter(|item| !only_selected || self.selected.contains(&item.id)).map(|item| item.pick).collect();
        let Some(first) = picks.first() else { return };
        let stem = self.sources[first.source].path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let name = format!("{stem} {}.pdf", if only_selected { "pages" } else { "organized" });
        let docs: Vec<Arc<Document>> = self.sources.iter().map(|source| source.doc.clone()).collect();
        let (root, cancel, steps) = (Store::get(cx).destination_for(OutputKind::Documents), Arc::new(Cancel::default()), self.undo.len());
        self.busy = Some(cancel.clone());
        let saved = cx.background_spawn(async move {
            with_job(&[], &Opts::default(), &cancel, &|_| {}, &root, |job| -> Result<PathBuf> {
                let made = job.work("out.pdf");
                pdf_edit::save(&mut pdf_edit::assemble(&docs, &picks)?, &made)?;
                if cancel.stopped() {
                    bail!("stopped");
                }
                let path = free_path(&root, &name);
                std::fs::rename(&made, &path).with_context(|| format!("could not save {name}"))?;
                Ok(path)
            })
        });
        cx.spawn(async move |this, cx| {
            let saved = saved.await;
            let _ = this.update(cx, |this, cx| {
                this.busy = None;
                cx.notify();
                match saved {
                    Ok(path) => {
                        if !only_selected && this.undo.len() == steps {
                            this.unsaved = false;
                        }
                        toast(format!("Saved to {}", format::tilde(&path)), Some(path), cx);
                    }
                    Err(err) => toast_error(format!("{err:#}"), cx),
                }
            });
        })
        .detach();
        cx.notify();
    }

    // Looks

    fn tile(&mut self, ix: usize, t: &Theme, cx: &mut Context<Self>) -> gpui::AnyElement {
        let item = self.items[ix];
        let (id, on) = (item.id, self.selected.contains(&item.id));
        let picture = self.picture(item.pick);
        let failed = matches!(self.pictures.get(&(item.pick.source, item.pick.page)), Some(None));
        let count = if on { self.selected.len() } else { 1 };
        let dragged = Dragged(if on { self.selected.clone() } else { BTreeSet::from([id]) });
        let ghost = picture.clone();
        let several = self.sources.len() > 1;
        let origin = if several { format::file_name(&self.sources[item.pick.source].path) } else { String::new() };
        let was = item.pick.page + 1;
        let label = if several { format!("{origin}, {was}") } else if was == ix + 1 { String::new() } else { format!("was {was}") };
        let edge = |left: bool| {
            let bar = div().absolute().top(px(6.)).bottom(px(6.)).w(px(3.)).rounded_full().bg(t.accent);
            if left { bar.left(px(-2.)) } else { bar.right(px(-2.)) }
        };
        let last_in_row = (ix + 1).is_multiple_of(self.columns) || ix + 1 == self.items.len();
        let dragging = cx.has_active_drag();
        div()
            .id(("page", id as usize))
            .group("page")
            .relative()
            .w(px(TILE))
            .h(px(ROW - 6.))
            .p(px(8.))
            .flex()
            .flex_col()
            .items_center()
            .gap(px(6.))
            .rounded(px(12.))
            .border_2()
            .border_color(if on { t.accent } else { gpui::transparent_black() })
            .when(on, |d| d.bg(t.accent_soft))
            .cursor_pointer()
            .child(
                div().flex_1().w_full().min_h(px(0.)).flex().items_center().justify_center().child(match picture {
                    Some(picture) => img(picture).max_w(px(TILE - 24.)).max_h(px(ROW - 58.)).object_fit(gpui::ObjectFit::Contain).into_any_element(),
                    None => icon(if failed { "circle-alert" } else { "file-text" }, 22., if failed { t.orange } else { t.text_faint }).into_any_element(),
                }),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .justify_center()
                    .gap(px(6.))
                    .child(small((ix + 1).to_string(), if on { t.accent_text } else { t.text }).font_weight(gpui::FontWeight::SEMIBOLD))
                    .when(!label.is_empty(), |d| d.child(small(label, t.text_soft).truncate())),
            )
            .child(
                div()
                    .absolute()
                    .top(px(8.))
                    .right(px(8.))
                    .flex()
                    .gap(px(4.))
                    .invisible()
                    .group_hover("page", |s| s.visible())
                    .child(round_button(("turn", id as usize), "rotate-cw", t).size(px(26.)).bg(t.popover).border_1().border_color(t.card_border).on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()).on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.turn(Some(id), 90, cx);
                    })))
                    .child(round_button(("drop", id as usize), "trash-2", t).size(px(26.)).bg(t.popover).border_1().border_color(t.card_border).on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()).on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.remove(Some(id), cx);
                    }))),
            )
            .when(dragging && self.gap == Some(ix), |d| d.child(edge(true)))
            .when(dragging && self.gap == Some(ix + 1) && last_in_row, |d| d.child(edge(false)))
            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| this.click(id, event, cx)))
            .on_drag(dragged, move |_, _, _, cx| cx.new(|_| Ghost(count, ghost.clone())))
            .on_drag_move(cx.listener(move |this, event: &DragMoveEvent<Dragged>, _, cx| {
                if event.bounds.contains(&event.event.position) {
                    let gap = Some(if event.event.position.x < event.bounds.center().x { ix } else { ix + 1 });
                    if this.gap != gap {
                        this.gap = gap;
                        cx.notify();
                    }
                }
            }))
            .into_any_element()
    }

    /// Scrolls when pages are dragged near the top or bottom.
    fn edge_scroll(&mut self, bounds: Bounds<Pixels>, y: Pixels, cx: &mut Context<Self>) {
        let step = if y < bounds.top() + px(40.) { px(18.) } else if y > bounds.bottom() - px(40.) { px(-18.) } else { return };
        let handle = self.list.0.borrow().base_handle.clone();
        let least = -handle.max_offset().y;
        handle.set_offset(point(px(0.), (handle.offset().y + step).clamp(least.min(px(0.)), px(0.))));
        cx.notify();
    }

    fn grid(&mut self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity();
        let rows = self.items.len().div_ceil(self.columns);
        let list = uniform_list("pages", rows, cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
            let t = theme(cx);
            let columns = this.columns;
            range
                .map(|row| {
                    let tiles: Vec<_> = (row * columns..((row + 1) * columns).min(this.items.len())).map(|ix| this.tile(ix, &t, cx)).collect();
                    div().h(px(ROW)).flex().gap(px(8.)).children(tiles)
                })
                .collect::<Vec<_>>()
        }))
        .track_scroll(&self.list)
        .size_full();
        div()
            .id("grid")
            .relative()
            .flex_1()
            .min_h(px(0.))
            .rounded(px(14.))
            .bg(t.inset)
            .p(px(10.))
            .on_drag_move(cx.listener(|this, event: &DragMoveEvent<Dragged>, _, cx| this.edge_scroll(event.bounds, event.event.position.y, cx)))
            .on_drop(cx.listener(|this, dragged: &Dragged, _, cx| this.drop_pages(&dragged.0, cx)))
            .child(
                canvas(
                    move |bounds, _, cx| {
                        let columns = (((bounds.size.width - px(12.)) / px(TILE + 8.)) as usize).max(1);
                        if this.read(cx).columns != columns {
                            cx.defer(move |cx| {
                                this.update(cx, |this, cx| {
                                    this.columns = columns;
                                    cx.notify();
                                });
                            });
                        }
                    },
                    |_, (), _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .child(list)
    }

    fn toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let none = self.selected.is_empty();
        div()
            .pb(px(12.))
            .flex()
            .items_center()
            .gap(px(7.))
            .child(button("left", "Rotate Left").icon("rotate-ccw").disabled(none).on_click(cx.listener(|this, _, _, cx| this.turn(None, -90, cx))))
            .child(button("right", "Rotate Right").icon("rotate-cw").disabled(none).on_click(cx.listener(|this, _, _, cx| this.turn(None, 90, cx))))
            .child(button("remove", "Delete").icon("trash-2").disabled(none).on_click(cx.listener(|this, _, _, cx| this.remove(None, cx))))
            .child(div().flex_1())
            .child(button("undo", "Undo").icon("undo-2").disabled(self.undo.is_empty()).on_click(cx.listener(|this, _, _, cx| this.step(true, cx))))
            .child(button("redo", "Redo").icon("redo-2").disabled(self.redo.is_empty()).on_click(cx.listener(|this, _, _, cx| this.step(false, cx))))
            .child(button("add", "Add PDFs…").icon("plus").on_click(cx.listener(|_, _, _, cx| pick_paths(false, true, cx, Self::open))))
            .child(button("close", "Close").disabled(self.busy.is_some()).on_click(cx.listener(|this, _, window, cx| this.close(window, cx))))
    }

    fn action_bar(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let note = match (self.selected.len(), self.sources.len()) {
            (0, _) => "Drag pages to move them. Ctrl or Shift selects several.".to_string(),
            (n, _) => format!("{} selected", format::count(n, "page")),
        };
        let unit = match (self.items.len(), self.sources.len()) {
            (1, _) => "page".to_string(),
            (_, 1) => "pages".to_string(),
            (_, n) => format!("pages from {n} files"),
        };
        soft_card(t)
            .flex_none()
            .p(px(18.))
            .flex()
            .items_center()
            .gap(px(8.))
            .child(div().flex_1().min_w(px(0.)).child(figure(self.items.len().to_string(), unit, 26., t)).child(small(note, t.text_soft).pt(px(6.)).truncate()))
            .when(!self.selected.is_empty(), |d| d.child(button("save-selected", "Save Selected Pages").disabled(self.busy.is_some()).on_click(cx.listener(|this, _, _, cx| this.save(true, cx)))))
            .child(button("save", if self.busy.is_some() { "Saving…" } else { "Save as New PDF" }).primary().disabled(self.busy.is_some()).on_click(cx.listener(|this, _, _, cx| this.save(false, cx))))
    }
}

impl Drop for OrganizeView {
    fn drop(&mut self) {
        self.loads.stop();
        if let Some(cancel) = &self.busy {
            cancel.stop();
        }
    }
}

impl Render for OrganizeView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        let accent = t.accent;
        let body = if self.sources.is_empty() {
            card(&t).flex_1().flex().items_center().justify_center().child(
                empty_state(self.tool.icon, if self.opening { "Opening…" } else { "Drop PDFs here" }, "Open several to combine their pages. Your originals aren’t changed.", &t)
                    .child(div().pt(px(8.)).child(button("choose", "Choose Files…").primary().disabled(self.opening).on_click(cx.listener(|_, _, _, cx| pick_paths(false, true, cx, Self::open))))),
            )
        } else {
            div()
                .flex_1()
                .min_h(px(0.))
                .flex()
                .flex_col()
                .gap(GAP)
                .child(card(&t).flex_1().min_h(px(0.)).p(px(14.)).flex().flex_col().child(self.toolbar(cx)).child(self.grid(&t, cx)))
                .child(self.action_bar(&t, cx))
        };
        tool_page(self.tool, &t, cx)
            .key_context("Organize")
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &Remove, _, cx| this.remove(None, cx)))
            .on_action(cx.listener(|this, _: &Undo, _, cx| this.step(true, cx)))
            .on_action(cx.listener(|this, _: &Redo, _, cx| this.step(false, cx)))
            .on_action(cx.listener(|this, _: &SelectAll, _, cx| {
                this.selected = this.items.iter().map(|item| item.id).collect();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &SelectNone, _, cx| {
                if this.selected.is_empty() {
                    return cx.propagate();
                }
                this.selected.clear();
                cx.notify();
            }))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx: &mut Context<Self>| {
                window.focus(&this.focus, cx);
                cx.stop_propagation();
            }))
            .drag_over::<ExternalPaths>(move |s, _, _, _| s.border_color(accent))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx: &mut Context<Self>| this.open(paths.paths().to_vec(), cx)))
            .child(body)
    }
}

