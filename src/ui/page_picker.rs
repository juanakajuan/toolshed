//! Pages of a PDF to click on, kept in step with the page ranges typed in the options.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use anyhow::{Context as _, Result, bail};
use gpui::{ClickEvent, Context, Entity, FontWeight, Hsla, IntoElement, ObjectFit, SharedString, Task, UniformListScrollHandle, Window, div, img, prelude::*, px, retain_all, uniform_list, white};
use tempfile::TempDir;

use super::options_panel::OptionsPanel;
use super::widgets::{button, card, heading, icon, small};
use crate::format;
use crate::jobs::missing_program;
use crate::theme::{Theme, theme};
use crate::tools::docs::parse_pages;

#[derive(Clone, Copy, PartialEq)]
enum Use {
    Keep,
    Delete,
    Split,
}

pub struct PagePicker {
    options: Entity<OptionsPanel>,
    kind: Use,
    file: Option<PathBuf>,
    /// How many pages there are, or why they can't be shown.
    pages: Option<Result<u32, SharedString>>,
    thumbs: BTreeMap<u32, Arc<Path>>,
    /// The first page in view, which is drawn before the others.
    view: u32,
    /// The page clicked last and whether that marked it, for a Shift click to carry on from.
    anchor: Option<(u32, bool)>,
    columns: usize,
    scroll: UniformListScrollHandle,
    /// Replacing this stops work on the file shown before.
    work: Task<()>,
    folder: Option<Arc<TempDir>>,
}

/// Pages drawn by one run of Poppler.
const CHUNK: u32 = 6;
const CELL: f32 = 122.;
const ROW: f32 = 184.;

/// Runs of pages as people write them: `1-3, 5`.
fn write_pages(pages: &BTreeSet<u32>) -> String {
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for page in pages {
        match runs.last_mut() {
            Some((_, to)) if *to + 1 == *page => *to = *page,
            _ => runs.push((*page, *page)),
        }
    }
    write_ranges(&runs)
}

fn write_ranges(ranges: &[(u32, u32)]) -> String {
    ranges.iter().map(|(from, to)| if from == to { from.to_string() } else { format!("{from}-{to}") }).collect::<Vec<_>>().join(", ")
}

/// Starts a new file at this page, or joins it to the file before when one starts here already.
fn cut(ranges: &[(u32, u32)], page: u32, last: u32) -> Vec<(u32, u32)> {
    let mut out = if ranges.is_empty() { vec![(1, last)] } else { ranges.to_vec() };
    match out.iter().position(|(from, to)| (*from..=*to).contains(&page)) {
        Some(i) if out[i].0 == page => {
            if i > 0 && out[i - 1].1 + 1 == page {
                out[i - 1].1 = out[i].1;
                out.remove(i);
            }
        }
        Some(i) => {
            let to = std::mem::replace(&mut out[i].1, page - 1);
            out.insert(i + 1, (page, to));
        }
        None => {
            // A page that no file has yet gets one, up to the next page that is taken.
            let to = out.iter().map(|(from, _)| *from).filter(|from| *from > page).min().map_or(last, |next| next - 1);
            let at = out.iter().position(|(from, _)| *from > page).unwrap_or(out.len());
            out.insert(at, (page, to));
        }
    }
    out
}

fn count_pages(path: &Path) -> Result<u32> {
    let done = Command::new("pdfinfo").arg(path).output().map_err(|err| missing_program("pdfinfo", err))?;
    if !done.status.success() {
        let errors = String::from_utf8_lossy(&done.stderr);
        bail!(if errors.contains("password") { "This PDF has a password. Use Remove Password first" } else { "The pages of this PDF can’t be shown" });
    }
    let text = String::from_utf8_lossy(&done.stdout).into_owned();
    text.lines().find_map(|line| line.strip_prefix("Pages:")?.trim().parse().ok()).context("The pages of this PDF can’t be shown")
}

/// Draws a few pages, and returns where they are.
fn draw(path: &Path, from: u32, to: u32, folder: &Path) -> Vec<(u32, Arc<Path>)> {
    let prefix = folder.join(format!("{from}"));
    let _ = Command::new("pdftoppm").args(["-png", "-scale-to", "264", "-f", &from.to_string(), "-l", &to.to_string()]).arg(path).arg(&prefix).output();
    let start = format!("{from}-");
    let made = std::fs::read_dir(folder).into_iter().flatten().flatten().filter_map(|entry| {
        let name = entry.file_name().into_string().ok()?;
        let page = name.strip_prefix(&start)?.strip_suffix(".png")?.parse().ok()?;
        Some((page, Arc::from(entry.path())))
    });
    made.collect()
}

impl PagePicker {
    /// The picker for tools that work on pages.
    pub fn for_tool(id: &str, options: &Entity<OptionsPanel>, cx: &mut gpui::App) -> Option<Entity<Self>> {
        let kind = match id {
            "extract-pages" => Use::Keep,
            "delete-pages" => Use::Delete,
            "split-pdf" => Use::Split,
            _ => return None,
        };
        let options = options.clone();
        Some(cx.new(|cx| {
            cx.observe(&options, |_, _, cx| cx.notify()).detach();
            Self {
                options,
                kind,
                file: None,
                pages: None,
                thumbs: BTreeMap::new(),
                view: 1,
                anchor: None,
                columns: 5,
                scroll: UniformListScrollHandle::new(),
                work: Task::ready(()),
                folder: None,
            }
        }))
    }

    /// Whether there is a file to pick pages of.
    pub fn ready(&self) -> bool {
        self.file.is_some()
    }

    pub fn show(&mut self, file: Option<PathBuf>, cx: &mut Context<Self>) {
        if self.file == file {
            return;
        }
        self.file = file.clone();
        self.pages = None;
        self.thumbs.clear();
        self.view = 1;
        self.anchor = None;
        self.folder = tempfile::tempdir().ok().map(Arc::new);
        self.work = Task::ready(());
        cx.notify();
        let (Some(file), Some(folder)) = (file, self.folder.clone()) else { return };
        // A relative name could start with a dash.
        let Ok(file) = std::path::absolute(file) else { return };
        self.work = cx.spawn(async move |this, cx| {
            let path = file.clone();
            let count = cx.background_spawn(async move { count_pages(&path) }).await;
            let count = count.map_err(|err| SharedString::from(format!("{err:#}")));
            let total = *count.as_ref().unwrap_or(&0);
            let told = this.update(cx, |this, cx| {
                this.pages = Some(count);
                cx.notify();
            });
            if told.is_err() {
                return;
            }
            let mut left: BTreeSet<u32> = (0..total.div_ceil(CHUNK)).collect();
            while !left.is_empty() {
                let Ok(view) = this.update(cx, |this, _| (this.view - 1) / CHUNK) else { return };
                let Some(next) = left.range(view..).next().or(left.last()).copied() else { return };
                left.remove(&next);
                let (path, folder) = (file.clone(), folder.clone());
                let made = cx.background_spawn(async move { draw(&path, next * CHUNK + 1, ((next + 1) * CHUNK).min(total), folder.path()) }).await;
                let told = this.update(cx, |this, cx| {
                    this.thumbs.extend(made);
                    cx.notify();
                });
                if told.is_err() {
                    return;
                }
            }
        });
    }

    fn picked(&self, last: u32, cx: &gpui::App) -> BTreeSet<u32> {
        parse_pages(self.options.read(cx).opts().get("pages"), last).unwrap_or_default().into_iter().flatten().collect()
    }

    /// The files that Split makes, as first and last pages.
    fn files(&self, last: u32, cx: &gpui::App) -> Vec<(u32, u32)> {
        let opts = self.options.read(cx).opts();
        let every = |n: u32| (1..=last).step_by(n as usize).map(|from| (from, (from + n - 1).min(last))).collect();
        match opts.get("mode") {
            "Every page" => every(1),
            "Every few pages" => opts.get("every").trim().parse().ok().filter(|n| (1..=100_000).contains(n)).map(every).unwrap_or_default(),
            _ => parse_pages(opts.get("ranges"), last).unwrap_or_default().iter().filter_map(|range| Some((*range.first()?, *range.last()?))).collect(),
        }
    }

    fn click(&mut self, page: u32, last: u32, shift: bool, cx: &mut Context<Self>) {
        let (key, value) = if self.kind == Use::Split {
            let custom = self.options.read(cx).opts().get("mode") == "Custom ranges";
            // The other modes are a choice of their own, so the first click starts from one whole file.
            let files = if custom { self.files(last, cx) } else { Vec::new() };
            self.options.update(cx, |options, cx| options.set_value("mode", "Custom ranges", cx));
            ("ranges", write_ranges(&cut(&files, page, last)))
        } else {
            let mut pages = self.picked(last, cx);
            let (from, on) = self.anchor.filter(|_| shift).unwrap_or((page, !pages.contains(&page)));
            for page in from.min(page)..=from.max(page) {
                if on { pages.insert(page) } else { pages.remove(&page) };
            }
            self.anchor = Some((page, on));
            ("pages", write_pages(&pages))
        };
        self.options.update(cx, |options, cx| options.set_value(key, &value, cx));
        cx.notify();
    }

    fn set_all(&mut self, value: String, cx: &mut Context<Self>) {
        self.anchor = None;
        let key = if self.kind == Use::Split { "ranges" } else { "pages" };
        self.options.update(cx, |options, cx| {
            if key == "ranges" {
                options.set_value("mode", "Custom ranges", cx);
            }
            options.set_value(key, &value, cx);
        });
    }

    fn cell(&self, page: u32, last: u32, picked: &BTreeSet<u32>, files: &[(u32, u32)], t: &Theme, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let colors: [Hsla; 4] = [t.accent, t.green, t.orange, t.red];
        let part = files.iter().position(|(from, to)| (*from..=*to).contains(&page));
        let (ring, badge) = match self.kind {
            Use::Split => (part.map(|i| colors[i % 4]), part.filter(|i| files[*i].0 == page).map(|i| format!("File {}", i + 1))),
            Use::Keep => (picked.contains(&page).then_some(t.accent), None),
            Use::Delete => (picked.contains(&page).then_some(t.red), None),
        };
        let marked = ring.is_some() && self.kind != Use::Split;
        let faded = (self.kind == Use::Delete && marked) || (self.kind == Use::Split && part.is_none());
        let symbol = if self.kind == Use::Delete { "trash-2" } else { "check" };
        let hover = t.control;
        div()
            .id(("page", page as usize))
            .w(px(CELL))
            .h(px(ROW - 6.))
            .flex_none()
            .p(px(5.))
            .rounded(px(12.))
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .flex()
            .flex_col()
            .items_center()
            .child(
                div().relative().h(px(144.)).flex().items_center().justify_center().child(
                    // Borders are painted over what is inside them, so the badges sit outside.
                    div()
                        .relative()
                        .child(
                            div()
                                .p(px(3.))
                                .rounded(px(7.))
                                .border_2()
                                .border_color(ring.unwrap_or(t.separator))
                                .child(match self.thumbs.get(&page) {
                                    Some(path) => img(path.clone()).max_w(px(98.)).max_h(px(132.)).rounded(px(3.)).object_fit(ObjectFit::Contain).when(faded, |d| d.opacity(0.35)).into_any_element(),
                                    None => div().w(px(92.)).h(px(130.)).rounded(px(3.)).bg(t.inset).into_any_element(),
                                })
                        )
                        .when(marked, |d| {
                            d.child(div().absolute().top(px(-7.)).right(px(-7.)).size(px(21.)).rounded_full().bg(ring.unwrap_or(t.accent)).flex().items_center().justify_center().child(icon(symbol, 12., white())))
                        })
                        .children(badge.zip(ring).map(|(text, color)| {
                            div().absolute().top(px(-6.)).left(px(-6.)).px(px(7.)).h(px(18.)).flex().items_center().rounded_full().bg(color).text_color(white()).text_size(px(10.5)).line_height(px(14.)).font_weight(FontWeight::BOLD).whitespace_nowrap().child(text)
                        })),
                ),
            )
            .child(small(page.to_string(), if marked { t.text } else { t.text_soft }).pt(px(5.)))
            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| this.click(page, last, event.modifiers().shift, cx)))
    }
}

impl Render for PagePicker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        // The space between the sidebar, the options and the page's edges.
        let taken = 318. + 16. * 3. + 40. + 40.;
        let wide = f32::from(window.viewport_size().width) - taken;
        self.columns = ((wide / CELL) as usize).clamp(2, 14);
        let frame = card(&t).flex_1().min_h(px(0.)).p(px(16.)).pb(px(8.)).flex().flex_col();
        let last = match &self.pages {
            None => return frame.child(heading("Pages")).child(small("Reading the pages…", t.text_soft).pt(px(6.))),
            Some(Err(why)) => return frame.child(heading("Pages")).child(small(why.clone(), t.orange).pt(px(6.))),
            Some(Ok(last)) => *last,
        };
        let (picked, files) = if self.kind == Use::Split { (BTreeSet::new(), self.files(last, cx)) } else { (self.picked(last, cx), Vec::new()) };
        let count = |n: usize| format::count(n, "page");
        let about = match self.kind {
            Use::Keep if picked.is_empty() => "Click the pages to keep. Hold Shift for a range.".to_string(),
            Use::Keep => format!("{} of {last} to keep", picked.len()),
            Use::Delete if picked.is_empty() => "Click the pages to delete. Hold Shift for a range.".to_string(),
            Use::Delete => format!("{} of {last} to delete", picked.len()),
            Use::Split if files.is_empty() => format!("{}. Click a page to start a new file there.", count(last as usize)),
            Use::Split => format!("{}. Click a page to start a new file there.", format::count(files.len(), "file")),
        };
        let columns = self.columns;
        let rows = (last as usize).div_ceil(columns);
        frame
            .child(
                div()
                    .pb(px(10.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(heading("Pages"))
                    .child(small(about, t.text_faint).pt(px(2.)))
                    .child(div().flex_1())
                    .when(self.kind == Use::Keep, |d| d.child(button("all", "Select All").on_click(cx.listener(move |this, _, _, cx| this.set_all(write_ranges(&[(1, last)]), cx)))))
                    .child(button("none", "Clear").on_click(cx.listener(|this, _, _, cx| this.set_all(String::new(), cx)))),
            )
            // Images outside of a cache are never freed. These go with their file or the page.
            .image_cache(retain_all(SharedString::from(format!("pages of {:?}", self.file))))
            .child(
                uniform_list(
                    "pages",
                    rows,
                    cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                        let t = theme(cx);
                        this.view = (range.start * columns) as u32 + 1;
                        range
                            .map(|row| {
                                let pages = (row * columns) as u32 + 1..=(((row + 1) * columns) as u32).min(last);
                                div().h(px(ROW)).flex().children(pages.map(|page| this.cell(page, last, &picked, &files, &t, cx)).collect::<Vec<_>>())
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&self.scroll)
                .flex_1(),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn written_ranges_read_back() {
        let pages = BTreeSet::from([1, 2, 3, 5, 8, 9]);
        let text = write_pages(&pages);
        assert_eq!(text, "1-3, 5, 8-9");
        assert_eq!(parse_pages(&text, 9).unwrap().into_iter().flatten().collect::<BTreeSet<_>>(), pages);
    }

    #[test]
    fn clicking_cuts_and_joins() {
        let one = cut(&[], 4, 9);
        assert_eq!(one, [(1, 3), (4, 9)]);
        let two = cut(&one, 6, 9);
        assert_eq!(two, [(1, 3), (4, 5), (6, 9)]);
        assert_eq!(cut(&two, 4, 9), [(1, 5), (6, 9)]);
        assert_eq!(cut(&two, 1, 9), two);
        assert_eq!(cut(&[(1, 2), (7, 9)], 4, 9), [(1, 2), (4, 6), (7, 9)]);
    }
}
