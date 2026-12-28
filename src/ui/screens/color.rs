//! Picks a color on the screen, or reads a typed one, and writes it in every common way.

use std::path::PathBuf;

use gpui::{Context, Entity, FontWeight, IntoElement, Window, div, prelude::*, px};

use super::capture::aside;
use crate::catalog::Tool;
use crate::theme::{MONO, theme};
use crate::tools::capture::{color_codes, hex, parse_color, pick_color};
use crate::ui::editor::{Editor, EditorEvent, Mode};
use crate::ui::home::tool_page;
use crate::ui::widgets::{GAP, SIDEBAR, button, card, copy, heading, small, soft_card, title, toast_error};

const KEPT: usize = 24;

pub struct ColorView {
    tool: &'static Tool,
    field: Entity<Editor>,
    color: [u8; 3],
    /// Whether the text in the field isn't a color.
    odd: bool,
    /// Newest first.
    history: Vec<[u8; 3]>,
    picking: bool,
}

fn history_file() -> Option<PathBuf> {
    Some(dirs::data_dir()?.join("toolshed/colors.json"))
}

fn load_history() -> Vec<[u8; 3]> {
    history_file().and_then(|path| std::fs::read(path).ok()).and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
}

fn save_history(history: &[[u8; 3]]) -> std::io::Result<()> {
    let Some(path) = history_file() else { return Ok(()) };
    std::fs::create_dir_all(path.parent().expect("the file has a folder"))?;
    let part = path.with_extension("tmp");
    std::fs::write(&part, serde_json::to_vec(history)?)?;
    std::fs::rename(part, path)
}

impl ColorView {
    pub fn new(tool: &'static Tool, cx: &mut Context<Self>) -> Self {
        let field = cx.new(|cx| Editor::new(Mode::Line, "#3366FF or rgb(51, 102, 255)", cx));
        cx.subscribe(&field, |this, field, event: &EditorEvent, cx| {
            let text = field.read(cx).text().trim().to_string();
            let color = parse_color(&text);
            match event {
                EditorEvent::Changed => {
                    this.odd = !text.is_empty() && color.is_none();
                    if let Some(color) = color {
                        this.color = color;
                    }
                    cx.notify();
                }
                EditorEvent::Submitted => {
                    if let Some(color) = color {
                        this.keep(color, cx);
                    }
                }
            }
        })
        .detach();
        let history = load_history();
        Self { tool, field, color: history.first().copied().unwrap_or([0x33, 0x66, 0xff]), odd: false, history, picking: false }
    }

    /// Shows a color and puts it at the front of the history.
    fn keep(&mut self, color: [u8; 3], cx: &mut Context<Self>) {
        self.color = color;
        self.history.retain(|old| *old != color);
        self.history.insert(0, color);
        self.history.truncate(KEPT);
        if let Err(err) = save_history(&self.history) {
            toast_error(format!("Could not save the history: {err}"), cx);
        }
        cx.notify();
    }

    fn pick(&mut self, cx: &mut Context<Self>) {
        self.picking = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let picked = aside(pick_color).await;
            let _ = this.update(cx, |this, cx| {
                this.picking = false;
                match picked {
                    Ok(Some(color)) => {
                        this.field.update(cx, |field, cx| field.set_text(&hex(color), cx));
                        this.keep(color, cx);
                    }
                    Ok(None) => {}
                    Err(err) => toast_error(format!("{err:#}"), cx),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

fn paint([r, g, b]: [u8; 3]) -> gpui::Hsla {
    gpui::rgb(u32::from_be_bytes([0, r, g, b])).into()
}

impl Render for ColorView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        let [r, g, b] = self.color.map(|v| u32::from(v) as f32);
        let ink = if r * 0.299 + g * 0.587 + b * 0.114 > 150. { gpui::black() } else { gpui::white() };
        let codes = color_codes(self.color);
        let last = codes.len() - 1;
        let hover = t.control_hover;
        let swatch = card(&t).h(px(210.)).flex_none().bg(paint(self.color)).p(px(20.)).flex().flex_col().justify_end().child(title(hex(self.color), 42.).text_color(ink));
        let entry = soft_card(&t)
            .flex_none()
            .p(px(14.))
            .flex()
            .items_center()
            .gap(px(10.))
            .child(
                div()
                    .flex_1()
                    .h(px(34.))
                    .px(px(12.))
                    .flex()
                    .items_center()
                    .rounded(px(10.))
                    .bg(t.inset)
                    .border_1()
                    .border_color(if self.odd { t.orange } else { gpui::transparent_black() })
                    .text_size(px(13.))
                    .child(div().flex_1().overflow_hidden().child(self.field.clone()))
                    .when(self.odd, |d| d.child(small("Not a color", t.orange))),
            )
            .child(button("keep", "Keep").disabled(self.odd).on_click(cx.listener(|this, _, _, cx| this.keep(this.color, cx))))
            .child(button("pick", if self.picking { "Click a color…" } else { "Pick from Screen" }).primary().icon("pipette").disabled(self.picking).on_click(cx.listener(|this, _, _, cx| this.pick(cx))));
        let list = card(&t).flex_1().min_h(px(0.)).id("codes").overflow_y_scroll().p(px(10.)).children(codes.into_iter().enumerate().map(|(i, (name, code))| {
            let text = code.clone();
            div()
                .id(name)
                .px(px(10.))
                .h(px(40.))
                .flex()
                .items_center()
                .gap(px(10.))
                .when(i < last, |d| d.border_b_1().border_color(t.separator))
                .child(small(name, t.text_soft).w(px(76.)).flex_none().font_weight(FontWeight::MEDIUM))
                .child(div().flex_1().min_w(px(0.)).truncate().font_family(MONO).text_size(px(13.)).child(code))
                .child(button(("copy", i), "Copy").icon("copy").on_click(move |_, _, cx| copy(text.clone(), cx)))
        }));
        let history = card(&t)
            .w(SIDEBAR)
            .flex_none()
            .p(px(17.))
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(
                div().flex().items_center().child(heading("History")).child(div().flex_1()).child(button("clear", "Clear").disabled(self.history.is_empty()).on_click(cx.listener(|this, _, _, cx| {
                    this.history.clear();
                    if let Err(err) = save_history(&this.history) {
                        toast_error(format!("Could not clear the history: {err}"), cx);
                    }
                    cx.notify();
                }))),
            )
            .child(if self.history.is_empty() {
                small("Colors you pick or keep stay here.", t.text_soft).into_any_element()
            } else {
                div().id("history").flex_1().min_h(px(0.)).overflow_y_scroll().children(self.history.iter().enumerate().map(|(i, &color)| {
                    div()
                        .id(i)
                        .px(px(6.))
                        .py(px(5.))
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .rounded(px(9.))
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover))
                        .child(div().size(px(26.)).flex_none().rounded(px(7.)).border_1().border_color(t.card_border).bg(paint(color)))
                        .child(div().font_family(MONO).text_size(px(12.5)).child(hex(color)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.color = color;
                            this.field.update(cx, |field, cx| field.set_text(&hex(color), cx));
                            cx.notify();
                        }))
                })).into_any_element()
            });
        tool_page(self.tool, &t, cx).child(
            div().flex_1().min_h(px(0.)).flex().gap(GAP).child(div().flex_1().min_w(px(0.)).flex().flex_col().gap(GAP).child(swatch).child(entry).child(list)).child(history),
        )
    }
}
