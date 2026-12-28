use std::path::PathBuf;

use gpui::{Context, Entity, ExternalPaths, FontWeight, IntoElement, SharedString, Window, div, prelude::*, px, uniform_list};

use crate::catalog::Tool;
use crate::format::{self, file_name};
use crate::theme::theme;
use crate::tools::rename::{self, Moves, RULES};
use crate::ui::home::{empty_state, tool_page};
use crate::ui::options_panel::{OptionsChanged, OptionsPanel};
use crate::ui::widgets::{GAP, SIDEBAR, button, card, figure, heading, icon, pick_paths, pill, small, soft_card, toast, toast_error};

pub struct RenameView {
    tool: &'static Tool,
    rules: Entity<OptionsPanel>,
    paths: Vec<PathBuf>,
    /// New names in the same order, or why they can't be made.
    plan: Result<Vec<String>, SharedString>,
    last: Option<Moves>,
}

impl RenameView {
    pub fn new(tool: &'static Tool, paths: Vec<PathBuf>, cx: &mut Context<Self>) -> Self {
        let rules = cx.new(|cx| OptionsPanel::new("Rules", "Applied to every item, in list order.", RULES, cx));
        cx.subscribe(&rules, |this, _, _: &OptionsChanged, cx| this.replan(cx)).detach();
        let mut view = Self { tool, rules, paths: Vec::new(), plan: Ok(Vec::new()), last: None };
        view.add(paths, cx);
        view
    }

    fn add(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        for path in paths {
            let path = std::path::absolute(&path).unwrap_or(path);
            if path.file_name().is_some() && !self.paths.contains(&path) {
                self.paths.push(path);
            }
        }
        self.replan(cx);
    }

    fn replan(&mut self, cx: &mut Context<Self>) {
        self.plan = rename::plan(&self.paths, self.rules.read(cx).opts()).map_err(|err| format!("{err:#}").into());
        cx.notify();
    }

    fn apply(&mut self, cx: &mut Context<Self>) {
        let Ok(names) = &self.plan else { return };
        let result = rename::moves(&self.paths, names).and_then(|moves| rename::apply(&moves).map(|()| moves));
        match result {
            Ok(moves) => {
                toast(format!("{} renamed", format::count(moves.len(), "item")), None, cx);
                self.follow(&moves);
                self.last = Some(moves);
                self.replan(cx);
            }
            Err(err) => toast_error(format!("{err:#}"), cx),
        }
    }

    fn undo(&mut self, cx: &mut Context<Self>) {
        let Some(moves) = self.last.take() else { return };
        let back: Moves = moves.iter().map(|(from, to)| (to.clone(), from.clone())).collect();
        match rename::apply(&back) {
            Ok(()) => {
                toast("The old names are back", None, cx);
                self.follow(&back);
                self.replan(cx);
            }
            Err(err) => {
                self.last = Some(moves);
                toast_error(format!("{err:#}"), cx);
            }
        }
    }

    /// Points the list at the files' new places.
    fn follow(&mut self, moves: &Moves) {
        for path in &mut self.paths {
            if let Some((_, to)) = moves.iter().find(|(from, _)| from == path) {
                *path = to.clone();
            }
        }
    }
}

impl Render for RenameView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        let problem = match &self.plan {
            Ok(names) => rename::moves(&self.paths, names).err().map(|err| SharedString::from(format!("{err:#}"))),
            Err(err) => Some(err.clone()),
        };
        let changing = self.plan.as_ref().map_or(0, |names| self.paths.iter().zip(names).filter(|(path, name)| &file_name(path) != *name).count());

        let list = if self.paths.is_empty() {
            card(&t).flex_1().flex().items_center().justify_center().child(
                empty_state("text-cursor-input", "Drop files here", "Files and folders are renamed in place. You see every new name before anything happens.", &t).child(
                    div()
                        .pt(px(8.))
                        .flex()
                        .gap(px(8.))
                        .child(button("choose", "Choose Files…").primary().on_click(cx.listener(|_, _, _, cx| pick_paths(false, true, cx, Self::add))))
                        .child(button("choose-folders", "Choose Folders…").on_click(cx.listener(|_, _, _, cx| pick_paths(true, true, cx, Self::add)))),
                ),
            )
        } else {
            let half = || div().flex_1().min_w(px(0.));
            card(&t)
                .flex_1()
                .min_w(px(0.))
                .p(px(16.))
                .flex()
                .flex_col()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(heading("Preview"))
                        .child(small(format::count(self.paths.len(), "item"), t.text_faint).pt(px(2.)))
                        .when(changing > 0, |d| d.child(pill(format!("{changing} changing"), t.accent_soft, t.accent_text)))
                        .child(div().flex_1())
                        .child(button("sort", "Sort by Name").on_click(cx.listener(|this, _, _, cx| {
                            this.paths.sort();
                            this.replan(cx);
                        })))
                        .child(button("add", "Add…").icon("plus").on_click(cx.listener(|_, _, _, cx| pick_paths(false, true, cx, Self::add))))
                        .child(button("clear", "Clear").on_click(cx.listener(|this, _, _, cx| {
                            this.paths.clear();
                            this.replan(cx);
                        }))),
                )
                .child(div().flex().pt(px(14.)).pb(px(6.)).child(half().pl(px(40.)).child(small("Original Name", t.text_soft).font_weight(FontWeight::MEDIUM))).child(half().child(small("New Name", t.text_soft).font_weight(FontWeight::MEDIUM))))
                .child(
                    uniform_list("names", self.paths.len(), cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                        let t = theme(cx);
                        range
                            .map(|ix| {
                                let old = file_name(&this.paths[ix]);
                                let new = this.plan.as_ref().ok().and_then(|names| names.get(ix)).cloned();
                                let changed = new.as_ref().is_some_and(|new| *new != old);
                                div()
                                    .h(px(34.))
                                    .w_full()
                                    .flex()
                                    .items_center()
                                    .text_size(px(13.))
                                    .child(div().w(px(40.)).flex_none().flex().justify_center().child(icon(if this.paths[ix].is_dir() { "folder" } else { "file" }, 15., t.text_soft)))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.))
                                            .h_full()
                                            .flex()
                                            .items_center()
                                            .border_b_1()
                                            .border_color(t.separator)
                                            .child(div().flex_1().min_w(px(0.)).pr(px(12.)).child(div().truncate().child(old)))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w(px(0.))
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(8.))
                                                    .ml(px(-20.))
                                                    .child(icon("arrow-right", 12., if changed { t.accent_text } else { t.text_faint }))
                                                    .child(div().min_w(px(0.)).truncate().map(|d| if changed { d.font_weight(FontWeight::SEMIBOLD) } else { d.text_color(t.text_faint) }).child(new.unwrap_or_default())),
                                            ),
                                    )
                            })
                            .collect::<Vec<_>>()
                    }))
                    .flex_1(),
                )
        };

        let ready = changing > 0 && problem.is_none();
        let totals = soft_card(&t)
            .h(px(198.))
            .flex_none()
            .p(px(18.))
            .flex()
            .flex_col()
            .child(small("Changes", t.text_soft).font_weight(FontWeight::MEDIUM))
            .child(figure(changing.to_string(), format!("of {}", format::count(self.paths.len(), "name")), 44., &t).pt(px(8.)))
            .child(match &problem {
                Some(problem) => small(problem.clone(), t.orange).pt(px(9.)),
                None => small("Renamed in place. Nothing is copied.", t.text_soft).pt(px(9.)),
            })
            .child(div().flex_1())
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .when(self.last.is_some(), |d| d.child(button("undo", "Undo").icon("undo-2").on_click(cx.listener(|this, _, _, cx| this.undo(cx)))))
                    .child(button("rename", if changing > 0 { format!("Rename {changing}") } else { "Rename".into() }).primary().disabled(!ready).on_click(cx.listener(|this, _, _, cx| this.apply(cx)))),
            );

        tool_page(self.tool, &t, cx)
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| this.add(paths.paths().to_vec(), cx)))
            .child(
                div().flex_1().min_h(px(0.)).flex().gap(GAP).child(list).child(
                    div().w(SIDEBAR).flex_none().flex().flex_col().gap(GAP).child(card(&t).flex_1().min_h(px(0.)).child(self.rules.clone())).child(totals),
                ),
            )
    }
}
