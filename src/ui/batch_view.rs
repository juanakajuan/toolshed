//! The screen for every tool that turns files into other files.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use gpui::{
    AnyElement, Context, Entity, ExternalPaths, FontWeight, IntoElement, ObjectFit, SharedString, Window, div, img, prelude::*, px, uniform_list, white,
};

use super::home::{empty_state, tool_page};
use super::options_panel::OptionsPanel;
use super::page_picker::PagePicker;
use super::timeline::Timeline;
use super::widgets::{GAP, SIDEBAR, bar, button, card, figure, heading, icon, pick_paths, pill, shadow, small, soft_card, toast_error};
use crate::catalog::Tool;
use crate::format;
use crate::i18n::{tr, trf};
use crate::jobs::{self, BatchSpec, Cancel, Event, Hero};
use crate::store::Store;
use crate::theme::{Theme, theme};

enum State {
    Waiting,
    Working(f32),
    Done(u64, SharedString),
    /// Went into a combined result with the first file.
    Joined,
    Failed(SharedString),
}

struct FileRow {
    path: PathBuf,
    size: u64,
    state: State,
    /// `None` until looked for, then the picture if there is one.
    thumb: Option<Option<Arc<Path>>>,
}

enum Phase {
    Idle,
    Running(Arc<Cancel>),
    Finished { stopped: bool },
}

pub struct BatchView {
    tool: &'static Tool,
    spec: &'static BatchSpec,
    options: Entity<OptionsPanel>,
    files: Vec<FileRow>,
    phase: Phase,
    folder: Option<PathBuf>,
    /// Whether the last run made one result from everything.
    combined: bool,
    making_thumbs: bool,
    /// Shown by the trimming tools for the selected file.
    timeline: Option<Entity<Timeline>>,
    /// Shown by the tools that work on pages, for a single PDF.
    pages: Option<Entity<PagePicker>>,
    selected: Option<PathBuf>,
}

/// Tools with `start` and `end` options for the whole file.
const WITH_TIMELINE: [&str; 2] = ["trim-video", "trim-audio"];

struct DragRow {
    ix: usize,
    name: SharedString,
}

struct DragLabel(SharedString);

impl Render for DragLabel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        div().px(px(12.)).py(px(7.)).rounded(px(10.)).bg(t.popover).shadow(shadow(&t, 6., 18.)).text_color(t.text).text_size(px(13.)).child(self.0.clone())
    }
}

/// Makes a small preview in the cache, or finds the one made before.
fn thumbnail(path: &Path) -> Option<Arc<Path>> {
    let meta = path.metadata().ok()?;
    let key = blake3::hash(format!("{}{}{:?}", path.display(), meta.len(), meta.modified().ok()).as_bytes()).to_hex();
    let dir = dirs::cache_dir()?.join("toolshed/thumbs");
    let out = dir.join(format!("{}.png", &key[..32]));
    if out.exists() {
        return Some(out.into());
    }
    std::fs::create_dir_all(&dir).ok()?;
    let links = tempfile::tempdir().ok()?;
    let ext = format::extension(path);
    let link = links.path().join(format!("in.{ext}"));
    std::os::unix::fs::symlink(std::path::absolute(path).ok()?, &link).ok()?;
    let made = links.path().join("thumb.png");
    let mut cmd = match ext.as_str() {
        "pdf" => {
            let mut cmd = Command::new("pdftoppm");
            cmd.args(["-png", "-singlefile", "-scale-to", "96"]).arg(&link).arg(links.path().join("thumb"));
            cmd
        }
        "jpg" | "jpeg" | "png" | "webp" | "avif" | "heic" | "heif" | "tif" | "tiff" | "bmp" | "jxl" | "gif" => {
            let mut cmd = Command::new("magick");
            cmd.args(["-define", "jpeg:size=192x192"]).arg(format!("{}[0]", link.display())).args(["-auto-orient", "-thumbnail", "96x96"]).arg(&made);
            cmd
        }
        "mp4" | "mov" | "m4v" | "mkv" | "webm" | "avi" | "wmv" | "flv" | "mpg" | "mpeg" | "ts" | "m2ts" | "3gp" | "ogv" => {
            let mut cmd = Command::new("ffmpeg");
            cmd.args(["-v", "error", "-nostdin"]).arg("-i").arg(&link).args(["-frames:v", "1", "-vf", "scale=96:-2"]).arg(&made);
            cmd
        }
        _ => return None,
    };
    let done = cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().ok()?;
    if !done.success() {
        return None;
    }
    let staged = out.with_extension("tmp");
    std::fs::copy(&made, &staged).ok()?;
    std::fs::rename(staged, &out).ok()?;
    Some(out.into())
}

impl BatchView {
    pub fn new(tool: &'static Tool, spec: &'static BatchSpec, files: Vec<PathBuf>, cx: &mut Context<Self>) -> Self {
        let options = cx.new(|cx| OptionsPanel::new("Options", "Applies to every file in this batch.", spec.groups, cx));
        cx.observe(&options, |_, _, cx| cx.notify()).detach();
        let timeline = WITH_TIMELINE.contains(&tool.id).then(|| cx.new(|cx| Timeline::new(options.clone(), cx)));
        let pages = PagePicker::for_tool(tool.id, &options, cx);
        let mut view = Self { tool, spec, options, files: Vec::new(), phase: Phase::Idle, folder: None, combined: false, making_thumbs: false, timeline, pages, selected: None };
        if !files.is_empty() {
            view.add(files, cx);
        }
        view
    }

    fn running(&self) -> bool {
        matches!(self.phase, Phase::Running(_))
    }

    pub fn add(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if self.running() {
            toast_error("Wait for this run to finish before adding files", cx);
            return;
        }
        let spec = self.spec;
        let found = cx.background_spawn(async move {
            jobs::collect(&paths, spec).into_iter().map(|path| (jobs::size_of(&path), path)).collect::<Vec<_>>()
        });
        cx.spawn(async move |this, cx| {
            let found = found.await;
            let _ = this.update(cx, |this, cx| {
                if this.running() {
                    return;
                }
                if found.is_empty() {
                    toast_error(trf("{} works with {}", &[&tr(this.tool.name), &tr(this.spec.noun)]), cx);
                }
                for (size, path) in found {
                    if !this.files.iter().any(|file| file.path == path) {
                        this.files.push(FileRow { path, size, state: State::Waiting, thumb: None });
                    }
                }
                if matches!(this.phase, Phase::Finished { .. }) {
                    this.reset();
                }
                this.make_thumbs(cx);
                this.select(this.selected.clone(), cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Selects a file for the timeline, or the first one when that file is gone.
    fn select(&mut self, path: Option<PathBuf>, cx: &mut Context<Self>) {
        if let Some(pages) = &self.pages {
            let only = if let [file] = &self.files[..] { Some(file.path.clone()) } else { None };
            pages.update(cx, |pages, cx| pages.show(only, cx));
        }
        let Some(timeline) = &self.timeline else { return };
        self.selected = path.filter(|path| self.files.iter().any(|file| file.path == *path)).or_else(|| self.files.first().map(|file| file.path.clone()));
        timeline.update(cx, |timeline, cx| timeline.show(self.selected.clone(), cx));
        cx.notify();
    }

    fn reset(&mut self) {
        self.phase = Phase::Idle;
        self.folder = None;
        for file in &mut self.files {
            file.state = State::Waiting;
        }
    }

    fn make_thumbs(&mut self, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.making_thumbs, true) {
            return;
        }
        cx.spawn(async move |this, cx| {
            loop {
                let next = this.update(cx, |this, _| {
                    let next = this.files.iter().find(|file| file.thumb.is_none()).map(|file| file.path.clone());
                    this.making_thumbs = next.is_some();
                    next
                });
                let Ok(Some(path)) = next else { break };
                let job = path.clone();
                let thumb = cx.background_spawn(async move { thumbnail(&job) }).await;
                let _ = this.update(cx, |this, cx| {
                    if let Some(file) = this.files.iter_mut().find(|file| file.path == path) {
                        file.thumb = Some(thumb);
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        if self.running() || self.files.is_empty() {
            return;
        }
        let opts = self.options.read(cx).opts().clone();
        self.combined = (self.spec.combine)(&opts);
        let paths = self.files.iter().map(|file| file.path.clone()).collect();
        let run = match jobs::start(self.tool.name, self.spec, paths, opts, &Store::get(cx).destinations()) {
            Ok(run) => run,
            Err(err) => return toast_error(format!("{err:#}"), cx),
        };
        self.reset();
        self.folder = Some(run.folder);
        self.phase = Phase::Running(run.cancel);
        cx.spawn(async move |this, cx| {
            while let Ok(event) = run.events.recv().await {
                let mut events = vec![event];
                while let Ok(event) = run.events.try_recv() {
                    events.push(event);
                }
                let _ = this.update(cx, |this, cx| {
                    for event in events {
                        this.on_event(event, cx);
                    }
                    cx.notify();
                });
            }
            let _ = this.update(cx, |this, cx| this.finish(cx));
        })
        .detach();
        cx.notify();
    }

    fn on_event(&mut self, event: Event, cx: &mut Context<Self>) {
        let (Event::Started(ix) | Event::Progress(ix, _) | Event::Finished(ix, _)) = event;
        let combined = self.combined;
        let rows = if combined { &mut self.files[..] } else { &mut self.files[ix..=ix] };
        match event {
            Event::Started(_) => rows.iter_mut().for_each(|file| file.state = State::Working(0.)),
            Event::Progress(_, fraction) => rows.iter_mut().for_each(|file| file.state = State::Working(fraction)),
            Event::Finished(_, Ok(done)) => {
                if let Some(folder) = done.files.first().and_then(|path| path.parent()) {
                    self.folder = Some(folder.to_path_buf());
                }
                for (i, file) in rows.iter_mut().enumerate() {
                    file.state = if i == 0 { State::Done(done.bytes, done.note.clone().into()) } else { State::Joined };
                }
                let before = rows[0].size;
                if self.spec.hero == Hero::Saved && done.bytes < before {
                    Store::update(cx, |store| store.record_saving(before - done.bytes));
                }
            }
            Event::Finished(_, Err(err)) => {
                let err = SharedString::from(err);
                rows.iter_mut().for_each(|file| file.state = State::Failed(err.clone()));
            }
        }
    }

    fn finish(&mut self, cx: &mut Context<Self>) {
        let stopped = matches!(&self.phase, Phase::Running(cancel) if cancel.stopped());
        self.phase = Phase::Finished { stopped };
        for file in &mut self.files {
            if stopped && !matches!(file.state, State::Done(..) | State::Joined) {
                file.state = State::Waiting;
            }
        }
        if cx.active_window().is_none() && !stopped {
            let failed = self.files.iter().filter(|file| matches!(file.state, State::Failed(_))).count();
            let text = if failed == 0 { trf("{} done", &[&format::count(self.files.len(), "file")]) } else { trf("{} failed", &[&format::count(failed, "file")]) };
            let _ = Command::new("notify-send").args(["--app-name=Toolshed", &tr(self.tool.name), &text]).spawn().map(|mut child| std::thread::spawn(move || child.wait()));
        }
        cx.notify();
    }

    fn stop(&mut self) {
        if let Phase::Running(cancel) = &self.phase {
            cancel.stop();
        }
    }

    fn hero(&self, t: &Theme) -> impl IntoElement {
        let total: u64 = self.files.iter().map(|file| file.size).sum();
        let (mut before, mut after, mut last) = (0, 0, None);
        for file in &self.files {
            match file.state {
                State::Done(bytes, _) => {
                    before += file.size;
                    after += bytes;
                    last = Some((file, bytes));
                }
                State::Joined => before += file.size,
                _ => {}
            }
        }
        let failed: Vec<_> = self.files.iter().filter_map(|file| if let State::Failed(why) = &file.state { Some((file, why)) } else { None }).collect();
        let saved = self.spec.hero == Hero::Saved && after <= before;
        let started = last.is_some();
        let (label, symbol, color, amount) = match (started, saved) {
            (false, _) => ("Ready", "file", t.accent_text, total),
            (true, true) => ("Saved so far", "zap", t.green, before - after),
            (true, false) => ("Output", "circle-check", t.accent_text, after),
        };
        let (number, unit) = format::size_parts(amount);
        let line = |text: SharedString| div().text_size(px(13.)).truncate().child(text);
        let story = match (last, &self.phase) {
            _ if !failed.is_empty() => div().child(line(format!("{}: {}", format::file_name(&failed[0].0.path), failed[0].1).into()).font_weight(FontWeight::MEDIUM).text_color(t.orange)).child(
                small(if failed.len() > 1 { trf("{} failed. Hover a row to see why.", &[&format::count(failed.len(), "file")]) } else { tr("The original is unchanged.").to_string() }, t.text_soft).pt(px(4.)),
            ),
            (Some((file, bytes)), phase) => {
                let text = if self.combined {
                    trf("{} became one of {}.", &[&format::count(self.files.len(), "file"), &format::size(bytes)])
                } else {
                    trf("{} went from {} to {}.", &[&format::file_name(&file.path), &format::size(file.size), &format::size(bytes)])
                };
                let note = match phase {
                    Phase::Running(_) => tr("Working on the next one."),
                    Phase::Finished { stopped: true } => tr("Stopped before the end."),
                    _ => match &file.state {
                        State::Done(_, note) if !note.is_empty() && (self.combined || self.files.len() == 1) => note.clone(),
                        _ => tr("Every file is done."),
                    },
                };
                div().child(line(text.into()).font_weight(FontWeight::MEDIUM)).child(small(note, t.text_soft).pt(px(4.)))
            }
            (None, Phase::Running(_)) => div().child(line(tr("Working…"))).child(small("You can open another tool. This keeps going.", t.text_soft).pt(px(4.))),
            (None, _) => div()
                .child(line(trf("{} to work on.", &[&format::count(self.files.len(), if self.spec.accepts.is_empty() { "item" } else { "file" })]).into()).font_weight(FontWeight::MEDIUM))
                .child(small(trf("Check the options, then press {}.", &[&tr(self.spec.verb)]), t.text_soft).pt(px(4.))),
        };
        let compare = started.then(|| {
            let most = before.max(after).max(1) as f32;
            let change = (after as f32 / before.max(1) as f32 - 1.) * 100.;
            let row = |name: &'static str, bytes: u64| div().flex().justify_between().pb(px(6.)).child(small(name, t.text_soft)).child(small(format::size(bytes), t.text).font_weight(FontWeight::SEMIBOLD));
            div()
                .w(px(172.))
                .flex_none()
                .child(row("Before", before))
                .child(bar(before as f32 / most, t.selected, t.inset))
                .child(div().h(px(11.)))
                .child(row("After", after))
                .child(bar(after as f32 / most, if saved { t.green } else { t.accent }, t.inset))
                .when(before > 0 && change.abs() >= 0.5, |d| {
                    d.child(div().pt(px(10.)).flex().justify_end().child(if change <= 0. {
                        pill(trf("−{}% smaller", &[&format!("{:.0}", -change)]), t.green, white())
                    } else {
                        pill(trf("+{}% larger", &[&format!("{change:.0}")]), t.orange, white())
                    }))
                })
        });
        card(t)
            .flex_1()
            .min_w(px(0.))
            .p(px(20.))
            .flex()
            .justify_between()
            .gap(px(20.))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .child(div().flex().items_center().gap(px(7.)).child(icon(symbol, 14., color)).child(small(label, color).font_weight(FontWeight::SEMIBOLD)))
                    .child(figure(number, unit, 56., t).pt(px(11.)))
                    .child(div().flex_1())
                    .child(story),
            )
            .children(compare)
    }

    fn batch_card(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let total = self.files.len();
        let done = self.files.iter().filter(|file| matches!(file.state, State::Done(..) | State::Joined)).count();
        let failed = self.files.iter().filter(|file| matches!(file.state, State::Failed(_))).count();
        let finished = matches!(self.phase, Phase::Finished { .. });
        let root = self.folder.as_ref().map(|folder| format::file_name(folder)).unwrap_or_else(|| format::file_name(&Store::get(cx).output_root()));
        let status = match &self.phase {
            Phase::Idle => trf("Saves to {}", &[&root]),
            Phase::Running(_) => tr("Working…").to_string(),
            Phase::Finished { stopped: true } => tr("Stopped").to_string(),
            Phase::Finished { .. } if failed > 0 => trf("{} failed", &[&failed]),
            Phase::Finished { .. } => trf("All done · {}", &[&root]),
        };
        // One bar per file while they fit, else a single one.
        let shown: Vec<(f32, gpui::Hsla)> = if total <= 12 {
            self.files.iter().map(|file| match file.state {
                State::Waiting => (0., t.green),
                State::Working(fraction) => (fraction.max(0.03), t.accent),
                State::Done(..) | State::Joined => (1., t.green),
                State::Failed(_) => (1., t.orange),
            }).collect()
        } else {
            let sum: f32 = self.files.iter().map(|file| match file.state {
                State::Waiting => 0.,
                State::Working(fraction) => fraction,
                _ => 1.,
            }).sum();
            vec![(sum / total as f32, if finished { t.green } else { t.accent })]
        };
        let folder = self.folder.clone().filter(|_| finished && done > 0);
        soft_card(t)
            .w(px(278.))
            .flex_none()
            .p(px(18.))
            .flex()
            .flex_col()
            .child(small("Batch", t.text_soft).font_weight(FontWeight::MEDIUM))
            .child(figure(done.to_string(), trf("of {}", &[&total]), 44., t).pt(px(8.)))
            .child(small(status, t.text_soft).text_size(px(12.5)).pt(px(9.)))
            .child(div().flex_1())
            .child(div().flex().gap(px(5.)).children(shown.into_iter().map(|(fraction, color)| {
                div().flex_1().h(px(6.)).rounded_full().bg(t.control).when(fraction > 0., |d| d.child(div().h_full().w(gpui::relative(fraction.min(1.))).rounded_full().bg(color)))
            })))
            .child(
                div()
                    .pt(px(12.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().flex_1().child(small(if finished { "Finished" } else { "" }, t.text_soft)))
                    .children(folder.map(|folder| button("open-folder", "").icon("folder").on_click(move |_, _, cx| cx.open_with_system(&folder))))
                    .child(if self.running() {
                        button("stop", "Stop").on_click(cx.listener(|this, _, _, _| this.stop()))
                    } else {
                        let run = button("run", self.spec.verb).on_click(cx.listener(|this, _, _, cx| this.start(cx)));
                        if finished { run } else { run.primary() }
                    }),
            )
    }

    fn file_row(&self, ix: usize, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let file = &self.files[ix];
        let name = SharedString::from(format::file_name(&file.path));
        let locked = self.running();
        let thumb = match &file.thumb {
            Some(Some(path)) => div()
                .size(px(40.))
                .flex()
                .items_center()
                .justify_center()
                .child(img(path.clone()).max_w(px(40.)).max_h(px(40.)).rounded(px(4.)).border_1().border_color(t.separator).object_fit(ObjectFit::Contain))
                .into_any_element(),
            _ => {
                let symbol = if file.path.is_dir() { "folder" } else { "file" };
                div().size(px(40.)).flex().items_center().justify_center().rounded(px(9.)).border_1().border_color(t.card_border).child(icon(symbol, 18., t.text_soft)).into_any_element()
            }
        };
        let mut detail = div().flex().items_center().gap(px(5.)).pt(px(3.)).child(small(format::size(file.size), t.text_soft));
        let mut badge = None;
        let mut why = None;
        match &file.state {
            State::Done(bytes, note) => {
                detail = detail.child(icon("arrow-right", 11., t.text_soft)).child(small(format::size(*bytes), t.text));
                if !note.is_empty() {
                    detail = detail.child(small(format!("· {note}"), t.text_soft).truncate());
                    why = Some(note.clone());
                }
                let change = (*bytes as f32 / file.size.max(1) as f32 - 1.) * 100.;
                badge = Some(if self.spec.hero == Hero::Saved && file.size > 0 {
                    if change < 0.5 { pill(format!("−{:.0}%", (-change).max(0.)), t.green, white()) } else { pill(format!("+{change:.0}%"), t.orange, white()) }
                } else {
                    div().child(icon("circle-check", 17., t.green))
                });
            }
            State::Joined => badge = Some(div().child(icon("circle-check", 17., t.green))),
            State::Working(fraction) => badge = Some(small(format!("{:.0}%", fraction * 100.), t.accent_text).font_weight(FontWeight::SEMIBOLD)),
            State::Failed(err) => {
                detail = div().pt(px(3.)).child(small(err.clone(), t.orange).truncate());
                badge = Some(div().child(icon("circle-alert", 17., t.orange)));
                why = Some(err.clone());
            }
            State::Waiting => {}
        }
        let accent = t.accent_soft;
        let selected = self.files.len() > 1 && self.selected.as_ref() == Some(&file.path);
        let path = file.path.clone();
        div()
            .id(("file", ix))
            .when(self.timeline.is_some(), |d| d.cursor_pointer().on_click(cx.listener(move |this, _, _, cx| this.select(Some(path.clone()), cx))))
            .when(selected, |d| d.bg(accent).rounded(px(10.)))
            .group("row")
            .h(px(56.))
            .w_full()
            .px(px(8.))
            .flex()
            .items_center()
            .gap(px(12.))
            .child(div().w(px(40.)).flex_none().child(thumb))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .h_full()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .when(ix + 1 < self.files.len(), |d| d.border_b_1().border_color(t.separator))
                    .child(div().flex_1().min_w(px(0.)).child(div().text_size(px(13.)).line_height(px(16.)).font_weight(FontWeight::MEDIUM).truncate().child(name.clone())).child(detail))
                    .when(!locked, |d| {
                        d.child(
                            div()
                                .id(("remove", ix))
                                .opacity(0.)
                                .group_hover("row", |s| s.opacity(1.))
                                .p(px(4.))
                                .cursor_pointer()
                                .child(icon("x", 14., t.text_soft))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if !this.running() && ix < this.files.len() {
                                        this.files.remove(ix);
                                        if this.files.is_empty() {
                                            this.phase = Phase::Idle;
                                        }
                                        this.select(this.selected.clone(), cx);
                                        cx.notify();
                                    }
                                })),
                        )
                    })
                    .children(badge),
            )
            .when_some(why, |d, why| d.tooltip(move |_, cx| cx.new(|_| DragLabel(why.clone())).into()))
            .when(!locked, |d| {
                d.on_drag(DragRow { ix, name }, |row, _, _, cx| cx.new(|_| DragLabel(row.name.clone())))
                    .drag_over::<DragRow>(move |s, _, _, _| s.bg(accent).rounded(px(10.)))
                    .on_drop(cx.listener(move |this, row: &DragRow, _, cx| {
                        if !this.running() && row.ix < this.files.len() && ix < this.files.len() {
                            let file = this.files.remove(row.ix);
                            this.files.insert(ix, file);
                            cx.notify();
                        }
                    }))
            })
            .into_any_element()
    }

    fn file_list(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let total: u64 = self.files.iter().map(|file| file.size).sum();
        let combine = (self.spec.combine)(self.options.read(cx).opts());
        let locked = self.running();
        card(t)
            .flex_1()
            .min_h(px(0.))
            .p(px(16.))
            .flex()
            .flex_col()
            .child(
                div()
                    .pb(px(12.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(heading("Files"))
                    .child(small(format!("{} · {}", self.files.len(), format::size(total)), t.text_faint).pt(px(2.)))
                    .when(combine && self.files.len() > 1, |d| d.child(small("Drag to reorder", t.text_faint).pt(px(2.))))
                    .child(div().flex_1())
                    .child(button("add", "Add Files…").icon("plus").disabled(locked).on_click(cx.listener(|_, _, _, cx| pick_paths(false, true, cx, Self::add))))
                    .child(button("add-folder", "").icon("folder-open").disabled(locked).on_click(cx.listener(|_, _, _, cx| pick_paths(true, true, cx, Self::add))))
                    .child(button("clear", "Clear").disabled(locked).on_click(cx.listener(|this, _, _, cx| {
                        this.files.clear();
                        this.phase = Phase::Idle;
                        this.select(None, cx);
                        cx.notify();
                    }))),
            )
            .child(
                uniform_list("files", self.files.len(), cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                    let t = theme(cx);
                    range.map(|ix| this.file_row(ix, &t, cx)).collect::<Vec<_>>()
                }))
                .flex_1(),
            )
    }

    fn drop_zone(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let kinds = if self.spec.accepts.is_empty() { tr("Any file or folder.").to_string() } else { trf("Works with {}.", &[&self.spec.accepts.iter().map(|ext| ext.to_uppercase()).collect::<Vec<_>>().join(", ")]) };
        card(t).flex_1().flex().items_center().justify_center().child(
            empty_state(self.tool.icon, trf("Drop {} here", &[&tr(self.spec.noun)]), format!("{} {kinds}", tr("One file, hundreds, or a whole folder.")), t).child(
                div()
                    .pt(px(8.))
                    .flex()
                    .gap(px(8.))
                    .child(button("choose", "Choose Files…").primary().on_click(cx.listener(|_, _, _, cx| pick_paths(false, true, cx, Self::add))))
                    .child(button("choose-folder", "Choose Folder…").on_click(cx.listener(|_, _, _, cx| pick_paths(true, true, cx, Self::add)))),
            ),
        )
    }
}

impl Drop for BatchView {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Render for BatchView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        let accent = t.accent;
        let pages = self.pages.clone().filter(|pages| pages.read(cx).ready());
        let main = if self.files.is_empty() {
            div().flex_1().min_w(px(0.)).flex().child(self.drop_zone(&t, cx))
        } else {
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .gap(GAP)
                .child(div().h(px(194.)).flex_none().flex().gap(GAP).child(self.hero(&t)).child(self.batch_card(&t, cx)))
                .children(self.timeline.clone())
                .children(pages.clone())
                .child(if pages.is_some() { div().h(px(130.)).flex_none().flex().flex_col().child(self.file_list(&t, cx)) } else { div().flex_1().min_h(px(0.)).flex().flex_col().child(self.file_list(&t, cx)) })
        };
        tool_page(self.tool, &t, cx)
            .drag_over::<ExternalPaths>(move |s, _, _, _| s.border_color(accent))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| this.add(paths.paths().to_vec(), cx)))
            .child(div().flex_1().min_h(px(0.)).flex().gap(GAP).child(main).child(card(&t).w(SIDEBAR).flex_none().child(self.options.clone())))
    }
}
