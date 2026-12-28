use gpui::{Context, FontWeight, IntoElement, Task, Window, div, prelude::*, px};
use qrcode::QrCode;

use super::qr::picture;
use crate::catalog::Tool;
use crate::theme::{MONO, theme};
use crate::tools::system::{Network, networks};
use crate::ui::home::{empty_state, tool_page};
use crate::ui::widgets::{GAP, SIDEBAR, button, card, copy, heading, icon, pill, small, title};

pub struct WifiView {
    tool: &'static Tool,
    networks: Vec<Network>,
    error: Option<String>,
    selected: usize,
    shown: bool,
    work: Option<Task<()>>,
}

impl WifiView {
    pub fn new(tool: &'static Tool, cx: &mut Context<Self>) -> Self {
        let mut view = Self { tool, networks: Vec::new(), error: None, selected: 0, shown: false, work: None };
        view.load(cx);
        view
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let job = cx.background_spawn(async { networks() });
        self.work = Some(cx.spawn(async move |this, cx| {
            let found = job.await;
            let _ = this.update(cx, |this, cx| {
                this.work = None;
                this.selected = 0;
                match found {
                    Ok(networks) => (this.networks, this.error) = (networks, None),
                    Err(err) => this.error = Some(format!("{err:#}")),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }
}

impl Render for WifiView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        let Some(network) = self.networks.get(self.selected).cloned() else {
            let state = match (&self.error, &self.work) {
                (Some(err), _) => empty_state("circle-alert", "Could not read the networks", err.clone(), &t),
                (_, Some(_)) => empty_state("wifi", "Looking…", "Asking NetworkManager for saved networks.", &t),
                _ => empty_state("wifi", "No saved Wi-Fi networks", "Networks you join on this computer show up here. You can still make a Wi-Fi code by hand in QR Code.", &t),
            };
            return tool_page(self.tool, &t, cx).child(card(&t).flex_1().flex().items_center().justify_center().child(state.child(div().pt(px(8.)).child(button("again", "Look Again").on_click(cx.listener(|this, _, _, cx| this.load(cx)))))));
        };
        let list = card(&t).id("networks").w(SIDEBAR).flex_none().overflow_y_scroll().p(px(16.)).child(heading("Networks").pb(px(8.))).children(self.networks.iter().enumerate().map(|(i, item)| {
            let on = i == self.selected;
            div()
                .id(i)
                .h(px(38.))
                .px(px(10.))
                .flex()
                .items_center()
                .gap(px(10.))
                .rounded(px(10.))
                .cursor_pointer()
                .text_size(px(13.))
                .when(on, |d| d.bg(t.control))
                .child(icon("wifi", 15., if item.active { t.green } else { t.text_soft }))
                .child(div().flex_1().min_w(px(0.)).child(div().truncate().child(item.ssid.clone())))
                .when(item.active, |d| d.child(pill("Connected", t.green.opacity(0.18), t.green)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.selected = i;
                    this.shown = false;
                    cx.notify();
                }))
        }));
        let secret = if network.password.is_empty() {
            "No password".to_string()
        } else if self.shown {
            network.password.clone()
        } else {
            "•".repeat(12)
        };
        let password = network.password.clone();
        let has_password = !password.is_empty();
        let code = QrCode::new(network.qr_text()).ok();
        let detail = card(&t)
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(16.))
            .children(code.map(|code| picture(&code, 280., gpui::black(), gpui::white())))
            .child(title(network.ssid.clone(), 24.))
            .child(div().px(px(16.)).py(px(8.)).rounded_full().bg(t.inset).font_family(MONO).font_weight(FontWeight::BOLD).text_size(px(15.)).child(secret))
            .when(has_password, |d| {
                d.child(
                    div()
                        .flex()
                        .gap(px(8.))
                        .child(button("show", if self.shown { "Hide" } else { "Show" }).icon(if self.shown { "eye-off" } else { "eye" }).on_click(cx.listener(|this, _, _, cx| {
                            this.shown = !this.shown;
                            cx.notify();
                        })))
                        .child(button("copy", "Copy Password").primary().icon("copy").on_click(move |_, _, cx| copy(password.clone(), cx))),
                )
            })
            .child(small("Point a phone’s camera at the code to join.", t.text_soft));
        tool_page(self.tool, &t, cx).child(div().flex_1().min_h(px(0.)).flex().gap(GAP).child(list).child(detail))
    }
}
