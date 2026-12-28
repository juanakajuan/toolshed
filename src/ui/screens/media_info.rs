//! What is inside video and audio files.

use std::path::PathBuf;

use gpui::{Context, ExternalPaths, FontWeight, IntoElement, Window, div, prelude::*, px};

use crate::catalog::Tool;
use crate::format;
use crate::theme::theme;
use crate::tools::media::{AUDIO, InfoSection, VIDEO, info_text, media_info};
use crate::ui::home::{empty_state, tool_page};
use crate::ui::widgets::{GAP, SIDEBAR, button, card, copy, heading, icon, pick_paths, save_result, small, toast_error};

struct Entry {
    path: PathBuf,
    /// `None` while it is being read.
    info: Option<Result<Vec<InfoSection>, String>>,
}

pub struct MediaInfoView {
    tool: &'static Tool,
    files: Vec<Entry>,
    current: usize,
}

impl MediaInfoView {
    pub fn new(tool: &'static Tool, files: Vec<PathBuf>, cx: &mut Context<Self>) -> Self {
        let mut view = Self { tool, files: Vec::new(), current: 0 };
        if !files.is_empty() {
            view.add(files, cx);
        }
        view
    }

    fn add(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_spawn(async move {
                    let files = paths.iter().flat_map(|path| walkdir::WalkDir::new(path).sort_by_file_name().into_iter().flatten().map(|entry| entry.into_path()));
                    // A file picked by itself is tried whatever its name says.
                    files.filter(|path| path.is_file() && (paths.contains(path) || [VIDEO, AUDIO].iter().any(|known| known.contains(&format::extension(path).as_str())))).collect::<Vec<_>>()
                })
                .await;
            let fresh = this.update(cx, |this, cx| {
                if found.is_empty() {
                    toast_error("There are no videos or audio files in there", cx);
                }
                let mut fresh = Vec::new();
                for path in found {
                    match this.files.iter().position(|entry| entry.path == path) {
                        Some(ix) => this.current = ix,
                        None => {
                            if fresh.is_empty() {
                                this.current = this.files.len();
                            }
                            this.files.push(Entry { path: path.clone(), info: None });
                            fresh.push(path);
                        }
                    }
                }
                cx.notify();
                fresh
            });
            for path in fresh.unwrap_or_default() {
                let job = path.clone();
                let info = cx.background_spawn(async move { media_info(&job).map_err(|err| format!("{err:#}")) }).await;
                let _ = this.update(cx, |this, cx| {
                    if let Some(entry) = this.files.iter_mut().find(|entry| entry.path == path) {
                        entry.info = Some(info);
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    fn report(&self) -> Option<(String, String)> {
        let entry = self.files.get(self.current)?;
        let Some(Ok(sections)) = &entry.info else { return None };
        let name = format::file_name(&entry.path);
        Some((info_text(&name, sections), format!("{name} info.txt")))
    }
}

impl Render for MediaInfoView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        let accent = t.accent;
        let page = tool_page(self.tool, &t, cx)
            .drag_over::<ExternalPaths>(move |s, _, _, _| s.border_color(accent))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| this.add(paths.paths().to_vec(), cx)));
        let Some(entry) = self.files.get(self.current) else {
            return page.child(card(&t).flex_1().flex().items_center().justify_center().child(
                empty_state(self.tool.icon, "Drop videos or audio here", "See the codec, resolution, frame rate, bitrate and metadata. Nothing in your files is changed.", &t)
                    .child(div().pt(px(8.)).child(button("choose", "Choose Files…").primary().on_click(cx.listener(|_, _, _, cx| pick_paths(false, true, cx, Self::add))))),
            ));
        };

        let ready = matches!(entry.info, Some(Ok(_)));
        let body = match &entry.info {
            None => div().p(px(20.)).child(small("Reading…", t.text_soft)),
            Some(Err(why)) => div().p(px(20.)).flex().gap(px(8.)).child(icon("circle-alert", 16., t.orange)).child(div().text_size(px(13.)).child(why.clone())),
            Some(Ok(sections)) => div().p(px(16.)).pt(px(0.)).flex().flex_col().gap(px(14.)).children(sections.iter().map(|section| {
                let last = section.rows.len().saturating_sub(1);
                div()
                    .child(
                        div()
                            .px(px(4.))
                            .pb(px(7.))
                            .flex()
                            .items_center()
                            .gap(px(7.))
                            .child(icon(section.icon, 14., t.accent_text))
                            .child(small(section.title.clone(), t.text).font_weight(FontWeight::SEMIBOLD)),
                    )
                    .child(div().rounded(px(12.)).bg(t.group).children(section.rows.iter().enumerate().map(|(i, (label, value))| {
                        div()
                            .mx(px(12.))
                            .py(px(9.))
                            .flex()
                            .gap(px(16.))
                            .text_size(px(13.))
                            .line_height(px(17.))
                            .when(i < last, |d| d.border_b_1().border_color(t.separator))
                            .child(div().w(px(170.)).flex_none().text_color(t.text_soft).child(label.clone()))
                            .child(div().flex_1().min_w(px(0.)).child(value.clone()))
                    })))
            })),
        };
        let main = card(&t)
            .flex_1()
            .min_w(px(0.))
            .flex()
            .flex_col()
            .child(
                div()
                    .p(px(16.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().flex_1().min_w(px(0.)).child(heading(format::file_name(&entry.path)).truncate()))
                    .child(button("save", "Save").icon("save").disabled(!ready).on_click(cx.listener(|this, _, _, cx| {
                        if let Some((text, name)) = this.report() {
                            save_result(&name, text.as_bytes(), cx);
                        }
                    })))
                    .child(button("copy", "Copy").primary().icon("copy").disabled(!ready).on_click(cx.listener(|this, _, _, cx| {
                        if let Some((text, _)) = this.report() {
                            copy(text, cx);
                        }
                    }))),
            )
            .child(div().id("info").flex_1().min_h(px(0.)).overflow_y_scroll().child(body));

        let selected = t.selected;
        let list = card(&t)
            .w(SIDEBAR)
            .flex_none()
            .p(px(16.))
            .flex()
            .flex_col()
            .child(
                div()
                    .pb(px(10.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(heading("Files"))
                    .child(div().flex_1())
                    .child(button("add", "Add…").icon("plus").on_click(cx.listener(|_, _, _, cx| pick_paths(false, true, cx, Self::add))))
                    .child(button("clear", "Clear").on_click(cx.listener(|this, _, _, cx| {
                        this.files.clear();
                        this.current = 0;
                        cx.notify();
                    }))),
            )
            .child(div().id("list").flex_1().min_h(px(0.)).overflow_y_scroll().children(self.files.iter().enumerate().map(|(i, entry)| {
                let failed = matches!(entry.info, Some(Err(_)));
                let kind = if AUDIO.contains(&format::extension(&entry.path).as_str()) { "music" } else { "video" };
                div()
                    .id(i)
                    .px(px(9.))
                    .h(px(34.))
                    .flex()
                    .items_center()
                    .gap(px(9.))
                    .rounded(px(9.))
                    .cursor_pointer()
                    .text_size(px(13.))
                    .when(i == self.current, |d| d.bg(selected))
                    .child(if failed { icon("circle-alert", 14., t.orange) } else { icon(kind, 14., t.text_soft) })
                    .child(div().flex_1().min_w(px(0.)).truncate().child(format::file_name(&entry.path)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.current = i;
                        cx.notify();
                    }))
            })));
        page.child(div().flex_1().min_h(px(0.)).flex().gap(GAP).child(main).child(list))
    }
}
