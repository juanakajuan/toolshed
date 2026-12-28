//! The shared look: cards, buttons, switches and pills.

use std::path::PathBuf;
use std::time::Duration;

use gpui::{
    App, BoxShadow, Context, ClickEvent, Div, ElementId, FontWeight, Global, Hsla, IntoElement, PathPromptOptions, Pixels, SharedString, Stateful, Window, div,
    prelude::*, px, svg, white,
};

use crate::i18n::{Label, tr};
use crate::theme::{DISPLAY, Theme, theme};

pub const RADIUS: Pixels = px(26.);
pub const GAP: Pixels = px(16.);
pub const SIDEBAR: Pixels = px(318.);

pub fn icon(name: &str, size: f32, color: Hsla) -> gpui::Svg {
    svg().path(SharedString::from(format!("icons/{name}.svg"))).size(px(size)).flex_none().text_color(color)
}

pub fn shadow(t: &Theme, y: f32, blur: f32) -> Vec<BoxShadow> {
    vec![BoxShadow::new(px(0.), px(y), t.shadow).blur_radius(px(blur))]
}

pub fn card(t: &Theme) -> Div {
    div().rounded(RADIUS).bg(t.card).border_1().border_color(t.card_border).shadow(shadow(t, 1., 5.))
}

/// The lighter card used for totals and actions.
pub fn soft_card(t: &Theme) -> Div {
    div().rounded(RADIUS).bg(t.card_soft).border_1().border_color(t.card_border)
}

pub fn title(text: impl Into<SharedString>, size: f32) -> Div {
    div().font_family(DISPLAY).font_weight(FontWeight::BOLD).text_size(px(size)).line_height(px(size * 1.2)).child(text.into())
}

pub fn heading(text: impl Label) -> Div {
    title(text.label(), 17.).font_weight(FontWeight::SEMIBOLD)
}

pub fn small(text: impl Label, color: Hsla) -> Div {
    div().text_size(px(12.)).line_height(px(15.)).text_color(color).child(text.label())
}

/// A big number with its unit in a quieter tone.
pub fn figure(number: impl Label, unit: impl Label, size: f32, t: &Theme) -> Div {
    div()
        .flex()
        .items_end()
        .gap(px(3.))
        .child(title(number.label(), size).line_height(px(size)))
        .child(title(unit.label(), (size * 0.44).max(13.)).text_color(t.text_faint).pb(px(size * 0.04)))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Look {
    Primary,
    Plain,
    Danger,
}

type Click = Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// A capsule button. Build with [`button`].
#[derive(IntoElement)]
pub struct Button {
    id: ElementId,
    label: SharedString,
    icon: Option<&'static str>,
    look: Look,
    disabled: bool,
    click: Option<Click>,
}

pub fn button(id: impl Into<ElementId>, label: impl Label) -> Button {
    Button { id: id.into(), label: label.label(), icon: None, look: Look::Plain, disabled: false, click: None }
}

impl Button {
    pub fn icon(mut self, icon: &'static str) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn look(mut self, look: Look) -> Self {
        self.look = look;
        self
    }

    pub fn primary(self) -> Self {
        self.look(Look::Primary)
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn on_click(mut self, click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.click = Some(Box::new(click));
        self
    }
}

impl RenderOnce for Button {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = theme(cx);
        let (bg, hover, fg) = match self.look {
            Look::Primary => (t.accent, t.accent_hover, white()),
            Look::Plain => (t.control, t.control_hover, t.text),
            Look::Danger => (t.red, Hsla { l: t.red.l * 0.9, ..t.red }, white()),
        };
        div()
            .id(self.id)
            .h(px(28.))
            .px(px(if self.label.is_empty() { 13. } else { 14. }))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .gap(px(7.))
            .rounded_full()
            .bg(bg)
            .text_color(fg)
            .text_size(px(13.))
            .font_weight(FontWeight::MEDIUM)
            .whitespace_nowrap()
            .children(self.icon.map(|name| icon(name, 14., fg)))
            .when(!self.label.is_empty(), |d| d.child(self.label))
            .map(|d| match self.click {
                Some(click) if !self.disabled => d.cursor_pointer().hover(move |s| s.bg(hover)).active(|s| s.opacity(0.8)).on_click(click),
                _ => d.opacity(0.4),
            })
    }
}

pub fn switch(on: bool, t: &Theme) -> Div {
    div()
        .w(px(36.))
        .h(px(18.))
        .flex_none()
        .rounded_full()
        .p(px(2.))
        .flex()
        .items_center()
        .bg(if on { t.accent } else { t.control_hover })
        .when(on, |d| d.justify_end())
        .child(div().w(px(21.)).h(px(14.)).rounded_full().bg(white()).shadow(shadow(t, 1., 2.)))
}

pub fn pill(text: impl Label, bg: Hsla, fg: Hsla) -> Div {
    div()
        .px(px(8.))
        .h(px(20.))
        .flex()
        .flex_none()
        .items_center()
        .rounded_full()
        .bg(bg)
        .text_color(fg)
        .text_size(px(11.5))
        .font_weight(FontWeight::BOLD)
        .whitespace_nowrap()
        .child(text.label())
}

/// A row of choices where one is on. `strong` gives the tab look above a tool.
pub fn segments(
    id: &'static str,
    choices: &[&'static str],
    current: &str,
    strong: bool,
    t: &Theme,
    pick: impl Fn(&'static str, &mut Window, &mut App) + Clone + 'static,
) -> Div {
    let (on_bg, on_fg) = if strong { (t.accent, white()) } else { (t.selected, t.text) };
    div().flex().flex_none().rounded(px(7.)).bg(t.control).children(choices.iter().map(|choice| {
        let choice: &'static str = choice;
        let on = choice == current;
        let pick = pick.clone();
        div()
            .id((id, choice.as_ptr() as usize))
            .h(px(24.))
            .px(px(11.))
            .flex()
            .items_center()
            .rounded(px(7.))
            .text_size(px(13.))
            .font_weight(FontWeight::MEDIUM)
            .cursor_pointer()
            .when(on, |d| d.bg(on_bg).text_color(on_fg).when(!strong, |d| d.shadow(shadow(t, 1., 2.))))
            .on_click(move |_, window, cx| pick(choice, window, cx))
            .child(tr(choice))
    }))
}

/// A tinted square with an icon in it.
pub fn tile(name: &str, side: f32, color: Hsla) -> Div {
    div()
        .size(px(side))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(side * 0.27))
        .bg(Hsla { a: 0.15, ..color })
        .child(icon(name, side * 0.52, color))
}

pub fn round_button(id: impl Into<ElementId>, name: &str, t: &Theme) -> Stateful<Div> {
    let hover = t.control_hover;
    div()
        .id(id)
        .size(px(34.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .border_1()
        .border_color(t.card_border)
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .child(icon(name, 17., t.text))
}

pub fn bar(fraction: f32, color: Hsla, track: Hsla) -> Div {
    div().h(px(7.)).w_full().rounded_full().bg(track).child(
        div().h_full().min_w(px(7.)).w(gpui::relative(fraction.clamp(0., 1.))).rounded_full().bg(color),
    )
}

/// A short message at the bottom of the window.
#[derive(Default)]
pub struct Toast {
    pub message: Option<(SharedString, Option<PathBuf>, bool)>,
    serial: usize,
}

impl Global for Toast {}

fn show(text: SharedString, reveal: Option<PathBuf>, failed: bool, cx: &mut App) {
    let toast = cx.global_mut::<Toast>();
    toast.serial += 1;
    toast.message = Some((text, reveal, failed));
    let serial = toast.serial;
    cx.refresh_windows();
    cx.spawn(async move |cx| {
        cx.background_executor().timer(Duration::from_secs(if failed { 8 } else { 5 })).await;
        cx.update(|cx| {
            let toast = cx.global_mut::<Toast>();
            if toast.serial == serial {
                toast.message = None;
                cx.refresh_windows();
            }
        });
    })
    .detach();
}

pub fn toast(text: impl Label, reveal: Option<PathBuf>, cx: &mut App) {
    show(text.label(), reveal, false, cx);
}

pub fn toast_error(err: impl std::fmt::Display, cx: &mut App) {
    show(err.to_string().into(), None, true, cx);
}

pub fn copy(text: String, cx: &mut App) {
    cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
    toast("Copied", None, cx);
}

/// Asks for files or folders with the desktop's own dialog.
pub fn pick_paths<V: 'static>(folders: bool, multiple: bool, cx: &mut Context<V>, then: impl FnOnce(&mut V, Vec<PathBuf>, &mut Context<V>) + 'static) {
    let picked = cx.prompt_for_paths(PathPromptOptions { files: !folders, directories: folders, multiple, prompt: None });
    cx.spawn(async move |this, cx| match picked.await {
        Ok(Ok(Some(paths))) => {
            let _ = this.update(cx, |this, cx| then(this, paths, cx));
        }
        Ok(Err(err)) => {
            cx.update(|cx| toast_error(err, cx));
        }
        _ => {}
    })
    .detach();
}

/// Writes a single result to the output folder and says where it went.
pub fn save_result(name: &str, bytes: &[u8], cx: &mut App) {
    let kind = crate::store::OutputKind::of(std::path::Path::new(name));
    let root = crate::store::Store::get(cx).destination_for(kind);
    let path = crate::jobs::free_path(&root, name);
    let written = std::fs::create_dir_all(&root).and_then(|()| std::fs::write(&path, bytes));
    match written {
        Ok(()) => toast(format!("Saved to {}", crate::format::tilde(&path)), Some(path), cx),
        Err(err) => toast_error(format!("Could not save to {}: {err}", crate::format::tilde(&root)), cx),
    }
}
