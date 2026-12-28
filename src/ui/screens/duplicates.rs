use std::collections::HashSet;
use std::path::PathBuf;

use gpui::{Context, Entity, ExternalPaths, FontWeight, IntoElement, Task, Window, div, prelude::*, px, uniform_list, white};

use crate::catalog::Tool;
use crate::format::{self, file_name, tilde};
use crate::options::{Group, Opt};
use crate::theme::{Theme, theme};
use crate::tools::system::{self, DuplicateGroup};
use crate::ui::home::{empty_state, tool_page};
use crate::ui::options_panel::OptionsPanel;
use crate::ui::widgets::{GAP, Look, SIDEBAR, button, card, figure, heading, icon, pick_paths, small, soft_card, toast, toast_error};

static OPTIONS: &[Group] = &[
    Group {
        title: "",
        opts: &[
            Opt::menu("min", "Skip files under", &["Nothing", "100 KB", "1 MB", "10 MB", "100 MB"], 1),
            Opt::toggle("hidden", "Include hidden files", false),
        ],
        note: "Files are compared by their contents, so names don’t matter. Hard links are left alone.",
    },
];

pub struct DuplicatesView {
    tool: &'static Tool,
    options: Entity<OptionsPanel>,
    folders: Vec<PathBuf>,
    groups: Vec<DuplicateGroup>,
    marked: HashSet<PathBuf>,
    searched: bool,
    confirming: bool,
    work: Option<Task<()>>,
}

enum Row {
    Group(usize),
    File(usize, usize),
}

impl DuplicatesView {
    pub fn new(tool: &'static Tool, folders: Vec<PathBuf>, cx: &mut Context<Self>) -> Self {
        let options = cx.new(|cx| OptionsPanel::new("Options", "Used the next time you search.", OPTIONS, cx));
        let mut view = Self { tool, options, folders: Vec::new(), groups: Vec::new(), marked: HashSet::new(), searched: false, confirming: false, work: None };
        view.add(folders, cx);
        view
    }

    fn add(&mut self, folders: Vec<PathBuf>, cx: &mut Context<Self>) {
        for folder in folders {
            let folder = std::path::absolute(&folder).unwrap_or(folder);
            if folder.is_dir() && !self.folders.contains(&folder) {
                self.folders.push(folder);
            }
        }
        cx.notify();
    }

    fn search(&mut self, cx: &mut Context<Self>) {
        let folders = self.folders.clone();
        let opts = self.options.read(cx).opts();
        let min = match opts.get("min") {
            "100 KB" => 100_000,
            "1 MB" => 1_000_000,
            "10 MB" => 10_000_000,
            "100 MB" => 100_000_000,
            _ => 0,
        };
        let hidden = opts.on("hidden");
        let job = cx.background_spawn(async move { system::duplicates(&folders, min, hidden) });
        self.confirming = false;
        self.work = Some(cx.spawn(async move |this, cx| {
            let groups = job.await;
            let _ = this.update(cx, |this, cx| {
                this.groups = groups;
                this.searched = true;
                this.work = None;
                this.mark(false, cx);
            });
        }));
        cx.notify();
    }

    /// Marks all but one file in every group.
    fn mark(&mut self, keep_newest: bool, cx: &mut Context<Self>) {
        self.marked.clear();
        for group in &self.groups {
            let keep = if keep_newest { group.files.len() - 1 } else { 0 };
            self.marked.extend(group.files.iter().enumerate().filter(|(i, _)| *i != keep).map(|(_, path)| path.clone()));
        }
        self.confirming = false;
        cx.notify();
    }

    fn toggle(&mut self, group: usize, file: usize, cx: &mut Context<Self>) {
        let files = &self.groups[group].files;
        let path = &files[file];
        if !self.marked.remove(path) {
            if files.iter().filter(|other| !self.marked.contains(*other)).count() < 2 {
                return toast_error("One copy in each group has to stay", cx);
            }
            self.marked.insert(path.clone());
        }
        self.confirming = false;
        cx.notify();
    }

    fn trash(&mut self, cx: &mut Context<Self>) {
        let paths: Vec<PathBuf> = self.marked.drain().collect();
        self.confirming = false;
        let job = cx.background_spawn(async move {
            let mut gone = HashSet::new();
            let mut problem = None;
            for path in paths {
                match trash::delete(&path) {
                    Ok(()) => drop(gone.insert(path)),
                    Err(err) => problem = Some(format!("{}: {err}", file_name(&path))),
                }
            }
            (gone, problem)
        });
        self.work = Some(cx.spawn(async move |this, cx| {
            let (gone, problem) = job.await;
            let _ = this.update(cx, |this, cx| {
                let mut freed = 0;
                for group in &mut this.groups {
                    let before = group.files.len();
                    group.files.retain(|path| !gone.contains(path));
                    freed += group.size * (before - group.files.len()) as u64;
                }
                this.groups.retain(|group| group.files.len() > 1);
                this.work = None;
                match problem {
                    Some(problem) => toast_error(format!("Some files could not be moved. {problem}"), cx),
                    None => toast(format!("{} moved to the Trash, {}", format::count(gone.len(), "file"), format::size(freed)), None, cx),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn marked_size(&self) -> u64 {
        self.groups.iter().map(|group| group.size * group.files.iter().filter(|path| self.marked.contains(*path)).count() as u64).sum()
    }

    fn results(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let rows: Vec<Row> = self
            .groups
            .iter()
            .enumerate()
            .flat_map(|(g, group)| std::iter::once(Row::Group(g)).chain((0..group.files.len()).map(move |f| Row::File(g, f))))
            .collect();
        card(t)
            .flex_1()
            .min_h(px(0.))
            .p(px(16.))
            .flex()
            .flex_col()
            .child(
                div()
                    .pb(px(10.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(heading("Duplicates"))
                    .child(small(format::count(self.groups.len(), "group"), t.text_faint).pt(px(2.)))
                    .child(div().flex_1())
                    .child(button("oldest", "Keep Oldest").on_click(cx.listener(|this, _, _, cx| this.mark(false, cx))))
                    .child(button("newest", "Keep Newest").on_click(cx.listener(|this, _, _, cx| this.mark(true, cx)))),
            )
            .child(
                uniform_list("duplicates", rows.len(), cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                    let t = theme(cx);
                    range
                        .map(|ix| match rows[ix] {
                            Row::Group(g) => {
                                let Some(group) = this.groups.get(g) else { return div().into_any_element() };
                                div()
                                    .h(px(36.))
                                    .w_full()
                                    .px(px(6.))
                                    .flex()
                                    .items_end()
                                    .pb(px(6.))
                                    .gap(px(8.))
                                    .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).child(format!("{} copies", group.files.len())))
                                    .child(small(format!("{} each", format::size(group.size)), t.text_soft))
                                    .into_any_element()
                            }
                            Row::File(g, f) => {
                                let Some(path) = this.groups.get(g).and_then(|group| group.files.get(f)) else { return div().into_any_element() };
                                let marked = this.marked.contains(path);
                                let hover = t.group;
                                div()
                                    .id(ix)
                                    .h(px(36.))
                                    .w_full()
                                    .px(px(8.))
                                    .flex()
                                    .items_center()
                                    .gap(px(10.))
                                    .rounded(px(8.))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(hover))
                                    .child(
                                        div()
                                            .size(px(16.))
                                            .flex_none()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .rounded(px(5.))
                                            .border_1()
                                            .border_color(if marked { t.accent } else { t.text_faint })
                                            .when(marked, |d| d.bg(t.accent).child(icon("check", 11., white()))),
                                    )
                                    .child(div().flex_none().max_w(px(360.)).truncate().text_size(px(13.)).when(marked, |d| d.text_color(t.text_soft).line_through()).child(file_name(path)))
                                    .child(div().flex_1().min_w(px(0.)).child(small(path.parent().map(tilde).unwrap_or_default(), t.text_faint).truncate()))
                                    .child(small(if marked { "Trash" } else { "Keep" }, if marked { t.orange } else { t.green }).font_weight(FontWeight::SEMIBOLD))
                                    .on_click(cx.listener(move |this, _, _, cx| this.toggle(g, f, cx)))
                                    .into_any_element()
                            }
                        })
                        .collect::<Vec<_>>()
                }))
                .flex_1(),
            )
    }
}

impl Render for DuplicatesView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        let busy = self.work.is_some();
        let choose = |id: &'static str, label: &'static str| button(id, label).icon("plus").on_click(cx.listener(|_, _, _, cx| pick_paths(true, true, cx, Self::add)));

        let main = if self.folders.is_empty() {
            let quick = [("Downloads", dirs::download_dir()), ("Documents", dirs::document_dir()), ("Pictures", dirs::picture_dir()), ("Videos", dirs::video_dir())];
            card(&t).flex_1().flex().items_center().justify_center().child(
                empty_state("copy", "Drop folders here", "Finds files with the same contents. Extras go to the Trash only after you confirm.", &t)
                    .child(div().pt(px(8.)).child(choose("choose", "Choose Folders…").primary()))
                    .child(div().flex().items_center().gap(px(8.)).pt(px(6.)).child(small("Quick add", t.text_soft)).children(quick.into_iter().filter_map(|(name, path)| {
                        let path = path.filter(|path| path.is_dir())?;
                        Some(button(name, name).on_click(cx.listener(move |this, _, _, cx| this.add(vec![path.clone()], cx))))
                    }))),
            )
        } else {
            let folders = div().flex().flex_wrap().gap(px(8.)).children(self.folders.iter().enumerate().map(|(i, folder)| {
                div()
                    .h(px(28.))
                    .pl(px(11.))
                    .pr(px(7.))
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .rounded_full()
                    .bg(t.group)
                    .text_size(px(13.))
                    .child(icon("folder", 14., t.accent_text))
                    .child(div().max_w(px(420.)).truncate().child(tilde(folder)))
                    .child(div().id(("drop-folder", i)).p(px(3.)).cursor_pointer().child(icon("x", 12., t.text_soft)).on_click(cx.listener(move |this, _, _, cx| {
                        if this.work.is_none() && i < this.folders.len() {
                            this.folders.remove(i);
                            cx.notify();
                        }
                    })))
            }));
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .gap(GAP)
                .child(
                    card(&t).flex_none().p(px(16.)).flex().items_center().gap(px(12.)).child(folders.flex_1().min_w(px(0.))).child(choose("add", "Add…")).child(
                        button("search", if busy { "Searching…" } else { "Find Duplicates" }).primary().disabled(busy).on_click(cx.listener(|this, _, _, cx| this.search(cx))),
                    ),
                )
                .child(if self.groups.is_empty() {
                    card(&t).flex_1().flex().items_center().justify_center().child(match (busy, self.searched) {
                        (true, _) => empty_state("search", "Looking…", "Comparing sizes first, then contents.", &t),
                        (_, true) => empty_state("circle-check", "No duplicates", "Every file here is different.", &t),
                        _ => empty_state("copy", "Ready to search", "Press Find Duplicates to start.", &t),
                    }).into_any_element()
                } else {
                    self.results(&t, cx).into_any_element()
                })
        };

        let (number, unit) = format::size_parts(self.marked_size());
        let count = self.marked.len();
        let totals = soft_card(&t)
            .h(px(198.))
            .flex_none()
            .p(px(18.))
            .flex()
            .flex_col()
            .child(small("Can be freed", t.text_soft).font_weight(FontWeight::MEDIUM))
            .child(figure(number, unit, 44., &t).pt(px(8.)))
            .child(small(if self.confirming { format!("Move {} to the Trash?", format::count(count, "file")) } else { format!("{} marked. You can put them back from the Trash.", format::count(count, "file")) }, if self.confirming { t.orange } else { t.text_soft }).pt(px(9.)))
            .child(div().flex_1())
            .child(div().flex().justify_end().gap(px(8.)).map(|d| {
                if self.confirming {
                    d.child(button("cancel", "Cancel").on_click(cx.listener(|this, _, _, cx| {
                        this.confirming = false;
                        cx.notify();
                    })))
                    .child(button("confirm", "Move to Trash").look(Look::Danger).on_click(cx.listener(|this, _, _, cx| this.trash(cx))))
                } else {
                    d.child(button("trash", "Move to Trash…").icon("trash-2").disabled(count == 0 || busy).on_click(cx.listener(|this, _, _, cx| {
                        this.confirming = true;
                        cx.notify();
                    })))
                }
            }));

        tool_page(self.tool, &t, cx)
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| this.add(paths.paths().to_vec(), cx)))
            .child(div().flex_1().min_h(px(0.)).flex().gap(GAP).child(main).child(
                div().w(SIDEBAR).flex_none().flex().flex_col().gap(GAP).child(card(&t).flex_1().min_h(px(0.)).child(self.options.clone())).child(totals),
            ))
    }
}
