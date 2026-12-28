use std::path::PathBuf;

use gpui::{Context, FontWeight, IntoElement, Task, Window, div, prelude::*, px, uniform_list};

use crate::catalog::Tool;
use crate::format::{self, file_name, tilde};
use crate::theme::{Theme, theme};
use crate::tools::system::{self, Disk, Hog, Item};
use crate::ui::home::{empty_state, tool_page};
use crate::ui::widgets::{GAP, SIDEBAR, bar, button, card, figure, heading, icon, pill, segments, small, soft_card, tile, toast_error};

pub struct StorageView {
    tool: &'static Tool,
    exploring: bool,
    folder: PathBuf,
    items: Vec<Item>,
    hogs: Vec<Hog>,
    disk: Option<Disk>,
    exploring_work: Option<Task<()>>,
    hogs_work: Option<Task<()>>,
}

impl StorageView {
    pub fn new(tool: &'static Tool, cx: &mut Context<Self>) -> Self {
        let mut view = Self {
            tool,
            exploring: false,
            folder: dirs::home_dir().unwrap_or_else(|| "/".into()),
            items: Vec::new(),
            hogs: Vec::new(),
            disk: None,
            exploring_work: None,
            hogs_work: None,
        };
        view.measure(cx);
        view
    }

    fn measure(&mut self, cx: &mut Context<Self>) {
        self.disk = system::disk(&dirs::home_dir().unwrap_or_else(|| "/".into())).ok();
        let job = cx.background_spawn(async { system::space_hogs() });
        self.hogs_work = Some(cx.spawn(async move |this, cx| {
            let hogs = job.await;
            let _ = this.update(cx, |this, cx| {
                this.hogs = hogs;
                this.hogs_work = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn explore(&mut self, folder: PathBuf, cx: &mut Context<Self>) {
        self.exploring = true;
        self.folder = folder.clone();
        self.items.clear();
        let job = cx.background_spawn(async move { system::explore(&folder) });
        self.exploring_work = Some(cx.spawn(async move |this, cx| {
            let items = job.await;
            let _ = this.update(cx, |this, cx| {
                this.exploring_work = None;
                match items {
                    Ok(items) => this.items = items,
                    Err(err) => toast_error(format!("{err:#}"), cx),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn hog_list(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let last = self.hogs.len().saturating_sub(1);
        div().id("hogs").size_full().overflow_y_scroll().px(px(16.)).py(px(4.)).children(self.hogs.iter().enumerate().map(|(i, hog)| {
            let path = hog.path.clone();
            div()
                .id(i)
                .h(px(54.))
                .flex()
                .items_center()
                .gap(px(12.))
                .cursor_pointer()
                .child(tile(hog.icon, 32., t.teal))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .h_full()
                        .flex()
                        .items_center()
                        .gap(px(12.))
                        .when(i < last, |d| d.border_b_1().border_color(t.separator))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .child(div().text_size(px(13.5)).line_height(px(17.)).font_weight(FontWeight::SEMIBOLD).child(hog.name))
                                .child(small(hog.note, t.text_soft).truncate().pt(px(1.))),
                        )
                        // A total that misses folders would look like good news, so say so.
                        .when(!hog.complete, |d| d.child(pill("Needs access", t.orange.opacity(0.16), t.orange)))
                        .when(hog.complete || hog.size > 100_000, |d| {
                            d.child(div().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).child(format!("{}{}", if hog.complete { "" } else { "at least " }, format::size(hog.size))))
                        })
                        .child(icon("chevron-right", 14., t.text_faint)),
                )
                .on_click(cx.listener(move |this, _, _, cx| this.explore(path.clone(), cx)))
        }))
    }

    fn explorer(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let busy = self.exploring_work.is_some();
        let parent = self.folder.parent().map(PathBuf::from);
        let here = self.folder.clone();
        let total: u64 = self.items.iter().map(|item| item.size).sum();
        div()
            .size_full()
            .p(px(16.))
            .flex()
            .flex_col()
            .child(
                div()
                    .pb(px(10.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(button("up", "").icon("chevron-left").disabled(parent.is_none()).on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(parent) = &parent {
                            this.explore(parent.clone(), cx);
                        }
                    })))
                    .child(heading(tilde(&self.folder)).truncate())
                    .when(!busy, |d| d.child(small(format::size(total), t.text_faint).pt(px(2.)).flex_none()))
                    .child(div().flex_1())
                    .child(button("files", "Open Folder").icon("external-link").on_click(move |_, _, cx| cx.open_with_system(&here))),
            )
            .child(if self.items.is_empty() {
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(if busy { empty_state("search", "Measuring…", "Big folders can take a minute.", t) } else { empty_state("folder-open", "Nothing here", "This folder is empty.", t) })
                    .into_any_element()
            } else {
                uniform_list("items", self.items.len(), cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                    let t = theme(cx);
                    let largest = this.items.first().map_or(1, |item| item.size).max(1);
                    range
                        .map(|ix| {
                            let item = &this.items[ix];
                            let hover = t.group;
                            let (path, is_dir) = (item.path.clone(), item.is_dir);
                            div()
                                .id(ix)
                                .h(px(38.))
                                .w_full()
                                .px(px(8.))
                                .flex()
                                .items_center()
                                .gap(px(11.))
                                .rounded(px(9.))
                                .text_size(px(13.))
                                .when(is_dir, |d| d.cursor_pointer().hover(move |s| s.bg(hover)))
                                .child(icon(if is_dir { "folder" } else { "file" }, 16., if is_dir { t.accent_text } else { t.text_soft }))
                                .child(div().flex_1().min_w(px(0.)).child(div().truncate().child(file_name(&item.path))))
                                .child(div().w(px(180.)).flex_none().child(bar(item.size as f32 / largest as f32, t.accent, t.inset)))
                                .child(div().w(px(76.)).flex_none().text_right().font_weight(FontWeight::SEMIBOLD).child(format::size(item.size)))
                                .child(div().w(px(14.)).flex_none().when(is_dir, |d| d.child(icon("chevron-right", 14., t.text_faint))))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if is_dir {
                                        this.explore(path.clone(), cx);
                                    }
                                }))
                        })
                        .collect::<Vec<_>>()
                }))
                .flex_1()
                .into_any_element()
            })
    }
}

impl Render for StorageView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        let this = cx.entity();
        let tabs = segments("view", &["Space Hogs", "Explore"], if self.exploring { "Explore" } else { "Space Hogs" }, true, &t, move |choice, _, cx| {
            this.update(cx, |this, cx| {
                if choice == "Explore" && this.items.is_empty() && this.exploring_work.is_none() {
                    this.explore(this.folder.clone(), cx);
                }
                this.exploring = choice == "Explore";
                cx.notify();
            })
        });
        let measuring = self.hogs_work.is_some();
        let list = card(&t).flex_1().min_w(px(0.)).overflow_hidden().child(if self.exploring {
            self.explorer(&t, cx).into_any_element()
        } else if self.hogs.is_empty() {
            div().size_full().flex().items_center().justify_center().child(empty_state("hard-drive", "Measuring…", "Checking the places that usually fill a disk.", &t)).into_any_element()
        } else {
            self.hog_list(&t, cx).into_any_element()
        });

        let disk = self.disk.as_ref().map(|disk| {
            let used = disk.total.saturating_sub(disk.free);
            let legend = |name: &'static str, color: gpui::Hsla, bytes: u64| {
                div()
                    .child(div().flex().items_center().gap(px(6.)).child(div().size(px(7.)).rounded_full().bg(color)).child(small(name, t.text_soft)))
                    .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).child(format::size(bytes)))
            };
            card(&t)
                .flex_none()
                .p(px(17.))
                .child(div().flex().items_baseline().gap(px(8.)).pb(px(10.)).child(heading("Home Disk")).child(small(format::size(disk.total), t.text_faint)))
                .child(bar(used as f32 / disk.total.max(1) as f32, t.accent, t.inset).h(px(10.)))
                .child(div().pt(px(11.)).pb(px(6.)).flex().gap(px(26.)).child(legend("Used", t.accent, used)).child(legend("Free", t.text_faint, disk.free)))
        });
        let about = card(&t).flex_1().p(px(17.)).child(heading("Clearing space")).child(
            small("Toolshed only measures. Click a row to look inside, then open the folder to remove things yourself. Where a command does it better, the row says which.", t.text_soft).line_height(px(17.)).pt(px(5.)),
        );
        let (number, unit) = format::size_parts(self.hogs.iter().map(|hog| hog.size).sum());
        let found = soft_card(&t)
            .h(px(198.))
            .flex_none()
            .p(px(18.))
            .flex()
            .flex_col()
            .child(small("Found", t.text_soft).font_weight(FontWeight::MEDIUM))
            .child(figure(number, unit, 44., &t).pt(px(8.)))
            .child(small("In the places listed here.", t.text_soft).pt(px(9.)))
            .child(div().flex_1())
            .child(div().flex().justify_end().child(button("measure", if measuring { "Measuring…" } else { "Measure Again" }).primary().disabled(measuring).on_click(cx.listener(|this, _, _, cx| this.measure(cx)))));

        tool_page(self.tool, &t, cx)
            .child(div().flex().pb(px(14.)).child(tabs))
            .child(div().flex_1().min_h(px(0.)).flex().gap(GAP).child(list).child(div().w(SIDEBAR).flex_none().flex().flex_col().gap(GAP).children(disk).child(about).child(found)))
    }
}
