//! Renders a tool's option table as the settings card and keeps the chosen values.

use std::collections::HashMap;

use gpui::{Anchor, Context, Entity, EventEmitter, FontWeight, IntoElement, SharedString, Window, anchored, deferred, div, point, prelude::*, px};

use super::editor::{Editor, EditorEvent, Mode};
use super::widgets::{button, heading, pick_paths, toast_error, icon, segments, shadow, small, switch};
use crate::i18n::tr;
use crate::options::{Control, Group, Opt, Opts};
use crate::theme::{Theme, theme};

pub struct OptionsPanel {
    title: &'static str,
    subtitle: &'static str,
    groups: &'static [Group],
    opts: Opts,
    fields: HashMap<&'static str, Entity<Editor>>,
    open_menu: Option<&'static str>,
}

/// Sent after any option changes.
pub struct OptionsChanged;

impl EventEmitter<OptionsChanged> for OptionsPanel {}

impl OptionsPanel {
    pub fn new(title: &'static str, subtitle: &'static str, groups: &'static [Group], cx: &mut Context<Self>) -> Self {
        let opts = Opts::defaults(groups);
        let mut fields = HashMap::new();
        for opt in groups.iter().flat_map(|group| group.opts) {
            if let Control::Text { default, placeholder } = &opt.control {
                let field = cx.new(|cx| {
                    let mut editor = Editor::new(Mode::LineRight, *placeholder, cx);
                    editor.set_text(default, cx);
                    editor
                });
                let key = opt.key;
                cx.subscribe(&field, move |this, field, event: &EditorEvent, cx| {
                    if let EditorEvent::Changed = event {
                        let text = field.read(cx).text().to_string();
                        this.set(key, text, cx);
                    }
                })
                .detach();
                fields.insert(key, field);
            }
        }
        Self { title, subtitle, groups, opts, fields, open_menu: None }
    }

    pub fn opts(&self) -> &Opts {
        &self.opts
    }

    /// Changes an option from outside the panel, such as from a timeline or page picker.
    pub fn set_value(&mut self, key: &'static str, value: &str, cx: &mut Context<Self>) {
        if let Some(field) = self.fields.get(key) {
            field.update(cx, |field, cx| field.set_text(value, cx));
        }
        if self.opts.get(key) != value {
            self.set(key, value, cx);
        }
    }

    fn set(&mut self, key: &'static str, value: impl Into<String>, cx: &mut Context<Self>) {
        self.opts.set(key, value);
        cx.emit(OptionsChanged);
        cx.notify();
    }

    fn control(&self, opt: &'static Opt, t: &Theme, cx: &mut Context<Self>) -> gpui::AnyElement {
        let key = opt.key;
        let value = self.opts.get(key).to_string();
        match &opt.control {
            Control::Toggle(_) => switch(value == "true", t).into_any_element(),
            Control::Segmented(choices, _) => {
                let this = cx.entity();
                segments(key, choices, &value, false, t, move |choice, _, cx| this.update(cx, |this, cx| this.set(key, choice, cx))).into_any_element()
            }
            Control::Text { .. } => div().w(px(150.)).text_size(px(13.)).child(self.fields[key].clone()).into_any_element(),
            Control::File(accepts) => {
                let name = if value.is_empty() { "None".to_string() } else { crate::format::file_name(std::path::Path::new(&value)) };
                let picked = !value.is_empty();
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(div().max_w(px(110.)).truncate().text_color(if picked { t.text } else { t.text_faint }).child(name))
                    .when(picked, |d| {
                        d.child(div().id((key, 1usize)).p(px(3.)).cursor_pointer().child(icon("x", 12., t.text_soft)).on_click(cx.listener(move |this, _, _, cx| this.set(key, "", cx))))
                    })
                    .child(button((key, 2usize), "Choose…").on_click(cx.listener(move |_, _, _, cx| {
                        pick_paths(false, false, cx, move |this: &mut Self, paths, cx| {
                            let Some(path) = paths.into_iter().next() else { return };
                            if accepts.is_empty() || accepts.contains(&crate::format::extension(&path).as_str()) {
                                this.set(key, path.to_string_lossy(), cx);
                            } else {
                                toast_error(format!("This needs one of: {}", accepts.join(", ")), cx);
                            }
                        })
                    })))
                    .into_any_element()
            }
            Control::Menu(choices, _) => {
                let open = self.open_menu == Some(key);
                div()
                    .relative()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(choices.iter().find(|choice| **choice == value).map_or(SharedString::from(value.clone()), |choice| tr(choice)))
                    .child(div().size(px(20.)).rounded_full().bg(t.control).flex().items_center().justify_center().child(icon("chevrons-up-down", 12., t.text)))
                    .when(open, |d| d.child(self.menu(key, choices, &value, t, cx)))
                    .into_any_element()
            }
        }
    }

    fn menu(&self, key: &'static str, choices: &'static [&'static str], value: &str, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let (accent, white) = (t.accent, gpui::white());
        let list = div()
            .id("menu")
            .occlude()
            .min_w(px(170.))
            .max_h(px(360.))
            .overflow_y_scroll()
            .p(px(5.))
            .rounded(px(12.))
            .bg(t.popover)
            .border_1()
            .border_color(t.card_border)
            .shadow(shadow(t, 8., 26.))
            .on_mouse_down_out(cx.listener(move |this, _, _, cx| {
                this.open_menu = None;
                cx.stop_propagation();
                cx.notify();
            }))
            .children(choices.iter().enumerate().map(|(i, choice)| {
                let choice: &'static str = choice;
                div()
                    .id(i)
                    .h(px(26.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .rounded(px(7.))
                    .cursor_pointer()
                    .whitespace_nowrap()
                    .hover(move |s| s.bg(accent).text_color(white))
                    .child(div().w(px(14.)).when(choice == value, |d| d.child(icon("check", 13., t.text))))
                    .child(tr(choice))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.open_menu = None;
                        this.set(key, choice, cx);
                    }))
            }));
        // Wrapped so the menu hangs from the right edge of its row.
        div().absolute().top(px(24.)).right(px(0.)).child(deferred(
            anchored().anchor(Anchor::TopRight).offset(point(px(0.), px(4.))).snap_to_window_with_margin(px(12.)).child(list),
        ).with_priority(1))
    }

    fn row(&self, opt: &'static Opt, last: bool, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let key = opt.key;
        let clickable = matches!(opt.control, Control::Toggle(_) | Control::Menu(..));
        // Wide choices get a line of their own.
        let stacked = matches!(&opt.control, Control::Segmented(choices, _) if choices.iter().map(|c| c.len() + 4).sum::<usize>() + opt.label.len() > 34);
        div()
            .id(key)
            .mx(px(10.))
            .min_h(px(37.))
            .py(px(6.))
            .flex()
            .justify_between()
            .gap(px(8.))
            .map(|d| if stacked { d.flex_col().items_start() } else { d.items_center() })
            .when(!last, |d| d.border_b_1().border_color(t.separator))
            .child(div().flex_none().child(tr(opt.label)))
            .child(div().when(stacked, |d| d.self_end()).child(self.control(opt, t, cx)))
            .when(clickable, |d| {
                d.cursor_pointer().on_click(cx.listener(move |this, _, _, cx| match opt.control {
                    Control::Toggle(_) => this.set(key, (!this.opts.on(key)).to_string(), cx),
                    _ => {
                        this.open_menu = if this.open_menu == Some(key) { None } else { Some(key) };
                        cx.notify();
                    }
                }))
            })
    }
}

impl Render for OptionsPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        div()
            .id("options")
            .size_full()
            .overflow_y_scroll()
            .p(px(17.))
            .flex()
            .flex_col()
            .text_size(px(13.))
            .child(heading(self.title))
            .child(small(self.subtitle, t.text_soft).pt(px(2.)).pb(px(10.)))
            .children(self.groups.iter().filter_map(|group| {
                let shown: Vec<_> = group.opts.iter().filter(|opt| (opt.visible)(&self.opts)).collect();
                if shown.is_empty() && (group.note.is_empty() || !group.opts.is_empty()) {
                    return None;
                }
                let count = shown.len();
                Some(
                    div()
                        .flex()
                        .flex_col()
                        .pt(px(8.))
                        .pb(px(10.))
                        .when(!group.title.is_empty(), |d| {
                            d.child(div().px(px(10.)).pb(px(8.)).font_weight(FontWeight::SEMIBOLD).child(tr(group.title)))
                        })
                        .when(count > 0, |d| {
                            d.child(
                                div()
                                    .rounded(px(12.))
                                    .bg(t.group)
                                    .children(shown.into_iter().enumerate().map(|(i, opt)| self.row(opt, i + 1 == count, &t, cx).into_any_element())),
                            )
                        })
                        .when(!group.note.is_empty(), |d| d.child(small(group.note, t.text_soft).px(px(10.)).pt(px(9.)))),
                )
            }))
    }
}
