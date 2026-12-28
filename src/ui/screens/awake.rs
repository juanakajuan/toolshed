use std::time::{Duration, Instant};

use gpui::{Context, Entity, FontWeight, IntoElement, Task, Window, div, prelude::*, px};

use crate::catalog::Tool;
use crate::options::{Group, Opt};
use crate::theme::theme;
use crate::tools::system::{Awake, on_mains};
use crate::ui::home::tool_page;
use crate::ui::options_panel::{OptionsChanged, OptionsPanel};
use crate::ui::widgets::{GAP, button, card, icon, small, title, toast_error};

static OPTIONS: &[Group] = &[
    Group {
        title: "",
        opts: &[Opt::menu("for", "Keep awake for", &["15 Minutes", "30 Minutes", "1 Hour", "2 Hours", "4 Hours", "8 Hours", "Until I stop it"], 2)],
        note: "Changing this starts the timer again.",
    },
    Group {
        title: "",
        opts: &[Opt::toggle("display", "Keep the display on", true), Opt::toggle("mains", "Only while plugged in", false)],
        note: "With the display allowed to sleep, the screen turns off as usual but downloads and renders keep running. Closing Toolshed lets the computer sleep again.",
    },
];

pub struct AwakeView {
    tool: &'static Tool,
    options: Entity<OptionsPanel>,
    /// The hold itself, and when it ends.
    on: Option<(Awake, Option<Instant>)>,
    clock: Task<()>,
}

impl AwakeView {
    pub fn new(tool: &'static Tool, cx: &mut Context<Self>) -> Self {
        let options = cx.new(|cx| OptionsPanel::new("Options", "Changes apply right away.", OPTIONS, cx));
        cx.subscribe(&options, |this, _, _: &OptionsChanged, cx| {
            if this.on.is_some() {
                this.start(cx);
            }
        })
        .detach();
        Self { tool, options, on: None, clock: Task::ready(()) }
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        let opts = self.options.read(cx).opts();
        let minutes = match opts.get("for") {
            "15 Minutes" => Some(15),
            "30 Minutes" => Some(30),
            "1 Hour" => Some(60),
            "2 Hours" => Some(120),
            "4 Hours" => Some(240),
            "8 Hours" => Some(480),
            _ => None,
        };
        let mains = opts.on("mains");
        if mains && !on_mains() {
            self.on = None;
            cx.notify();
            return toast_error("The computer isn’t plugged in", cx);
        }
        // Start the new hold before the old one is dropped, so there is no gap.
        match Awake::start(opts.on("display")) {
            Ok(awake) => self.on = Some((awake, minutes.map(|m| Instant::now() + Duration::from_secs(m * 60)))),
            Err(err) => return toast_error(format!("{err:#}"), cx),
        }
        self.clock = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let more = this.update(cx, |this, cx| {
                    let over = matches!(&this.on, Some((_, Some(end))) if Instant::now() >= *end);
                    if over || (mains && !on_mains()) {
                        this.on = None;
                    }
                    cx.notify();
                    this.on.is_some()
                });
                if !matches!(more, Ok(true)) {
                    break;
                }
            }
        });
        cx.notify();
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        self.on = None;
        self.clock = Task::ready(());
        cx.notify();
    }
}

impl Render for AwakeView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        let on = self.on.is_some();
        let (label, symbol, color) = if on { ("Keeping awake", "coffee", t.green) } else { ("Not keeping awake", "moon", t.text_soft) };
        let middle = match &self.on {
            Some((_, Some(end))) => {
                let left = end.saturating_duration_since(Instant::now()).as_secs();
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(10.))
                    .child(title(format!("{}:{:02}:{:02}", left / 3600, left / 60 % 60, left % 60), 62.))
                    .child(small("until the computer may sleep again", t.text_soft).text_size(px(13.)))
            }
            Some((_, None)) => div().flex().flex_col().items_center().gap(px(16.)).child(icon("coffee", 62., t.green)).child(small("Awake until you stop it.", t.text_soft).text_size(px(13.))),
            None => div().flex().flex_col().items_center().gap(px(16.)).child(icon("moon-star", 58., t.text_faint)).child(small("Your computer sleeps as usual.", t.text_soft).text_size(px(13.))),
        };
        tool_page(self.tool, &t, cx).child(
            div()
                .h(px(458.))
                .flex()
                .gap(GAP)
                .child(card(&t).w(px(338.)).flex_none().child(self.options.clone()))
                .child(
                    card(&t)
                        .flex_1()
                        .p(px(20.))
                        .flex()
                        .flex_col()
                        .items_center()
                        .child(div().w_full().flex().items_center().gap(px(8.)).child(icon(symbol, 15., color)).child(small(label, color).font_weight(FontWeight::SEMIBOLD)))
                        .child(div().flex_1().flex().items_center().child(middle))
                        .child(if on {
                            button("stop", "Let It Sleep").on_click(cx.listener(|this, _, _, cx| this.stop(cx)))
                        } else {
                            button("start", "Keep Awake").primary().on_click(cx.listener(|this, _, _, cx| this.start(cx)))
                        }),
                ),
        )
    }
}
