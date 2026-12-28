//! Tools that cover every display: Dead Pixel Test, and the black screen of Clean Keyboard.

use std::time::{Duration, Instant};

use gpui::{
    AnyWindowHandle, App, Bounds, Context, Entity, FocusHandle, FontWeight, Hsla, IntoElement, KeyDownEvent, MouseButton, Pixels, SharedString, Task, WeakEntity, Window, WindowBackgroundAppearance,
    WindowBounds, WindowDecorations, WindowKind, WindowOptions, black, div,
    layer_shell::{Anchor, KeyboardInteractivity, Layer, LayerShellOptions},
    prelude::*,
    px, rgb, white,
};

use crate::catalog::Tool;
use crate::format;
use crate::options::{Group, Opt};
use crate::theme::{UI, theme};
use crate::tools::system::keyboard::{Pause, Refused, pause};
use crate::ui::home::tool_page;
use crate::ui::options_panel::OptionsPanel;
use crate::ui::widgets::{GAP, SIDEBAR, button, card, copy, heading, icon, small, title, toast, toast_error};

/// Opens the same view on every display. Wayland gets a layer above panels where the desktop
/// has one. Others get a full-screen window.
async fn cover_all<V: Render + 'static>(cx: &mut gpui::AsyncApp, build: impl Fn(&mut Window, &mut Context<V>) -> V + Clone + 'static) -> Vec<AnyWindowHandle> {
    let displays: Vec<_> = cx.update(|cx| {
        let mut displays: Vec<_> = cx.displays().iter().map(|display| (Some(display.id()), display.bounds())).collect();
        if displays.is_empty() {
            displays.push((None, Bounds::default()));
        }
        displays
    });
    let mut opened = Vec::new();
    for (display_id, bounds) in displays {
        let layers = [true, false];
        for layer in layers.into_iter().skip(usize::from(std::env::var_os("WAYLAND_DISPLAY").is_none_or(|name| name.is_empty()))) {
            let options = options(display_id, bounds, layer);
            let build = build.clone();
            let window = cx.open_window(options, move |window, cx| cx.new(|cx| build(window, cx)));
            if let Ok(window) = window.await {
                opened.push(window.into());
                break;
            }
        }
    }
    opened
}

fn options(display_id: Option<gpui::DisplayId>, bounds: Bounds<Pixels>, layer: bool) -> WindowOptions {
    let kind = if layer {
        WindowKind::LayerShell(LayerShellOptions {
            namespace: "toolshed-cover".into(),
            layer: Layer::Overlay,
            anchor: Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT,
            // Asks for the space under panels too.
            exclusive_zone: Some(px(-1.)),
            keyboard_interactivity: KeyboardInteractivity::Exclusive,
            ..Default::default()
        })
    } else {
        WindowKind::Normal
    };
    WindowOptions {
        window_bounds: Some(if layer { WindowBounds::Windowed(bounds) } else { WindowBounds::Fullscreen(bounds) }),
        display_id,
        kind,
        titlebar: None,
        window_background: WindowBackgroundAppearance::Opaque,
        window_decorations: Some(WindowDecorations::Server),
        app_id: Some("toolshed".into()),
        ..Default::default()
    }
}

fn close(windows: &mut Vec<AnyWindowHandle>, cx: &mut App) {
    for window in windows.drain(..) {
        // The desktop may have closed it already.
        let _ = window.update(cx, |_, window, _| window.remove_window());
    }
}

// Dead Pixel Test

const COLORS: [(&str, u32); 10] = [
    ("Black", 0x000000),
    ("White", 0xffffff),
    ("Red", 0xff0000),
    ("Green", 0x00ff00),
    ("Blue", 0x0000ff),
    ("Cyan", 0x00ffff),
    ("Magenta", 0xff00ff),
    ("Yellow", 0xffff00),
    ("Dark Gray", 0x202020),
    ("Gray", 0x808080),
];

pub struct PixelView {
    tool: &'static Tool,
    at: usize,
    hint_until: Instant,
    windows: Vec<AnyWindowHandle>,
    work: Task<()>,
}

impl PixelView {
    pub fn new(tool: &'static Tool, _: &mut Context<Self>) -> Self {
        Self { tool, at: 0, hint_until: Instant::now(), windows: Vec::new(), work: Task::ready(()) }
    }

    fn start(&mut self, at: usize, cx: &mut Context<Self>) {
        close(&mut self.windows, cx);
        self.at = at;
        self.hint_until = Instant::now() + Duration::from_secs(4);
        let owner = cx.weak_entity();
        self.work = cx.spawn(async move |this, cx| {
            let windows = cover_all(cx, move |window, cx| Color::new(owner.clone(), window, cx)).await;
            let _ = this.update(cx, |this, cx| {
                if windows.is_empty() {
                    toast_error("Your desktop did not allow a full-screen window", cx);
                }
                this.windows = windows;
                cx.notify();
            });
            // Redraws once more without the hint, so it can't hide a bad pixel.
            cx.background_executor().timer(Duration::from_millis(4100)).await;
            let _ = this.update(cx, |_, cx| cx.notify());
        });
    }

    fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        self.at = (self.at as isize + by).rem_euclid(COLORS.len() as isize) as usize;
        self.hint_until = Instant::now();
        cx.notify();
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        close(&mut self.windows, cx);
        cx.notify();
    }
}

/// One display filled with the current color.
struct Color {
    owner: WeakEntity<PixelView>,
    focus: FocusHandle,
}

impl Color {
    fn new(owner: WeakEntity<PixelView>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        if let Some(owner) = owner.upgrade() {
            cx.observe(&owner, |_, _, cx| cx.notify()).detach();
        }
        Self { owner, focus }
    }

    /// Later, because closing a window from inside its own event isn't possible.
    fn tell(&self, cx: &mut Context<Self>, then: impl FnOnce(&mut PixelView, &mut Context<PixelView>) + 'static) {
        let owner = self.owner.clone();
        cx.defer(move |cx| drop(owner.update(cx, then)));
    }
}

impl Render for Color {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (at, hint) = self.owner.upgrade().map_or((0, false), |owner| {
            let owner = owner.read(cx);
            (owner.at, Instant::now() < owner.hint_until)
        });
        let color: Hsla = rgb(COLORS[at].1).into();
        div()
            .id("color")
            .track_focus(&self.focus)
            .size_full()
            .bg(color)
            .font_family(UI)
            .flex()
            .justify_center()
            .items_end()
            .when(hint, |d| {
                d.child(
                    div().mb(px(48.)).px(px(18.)).h(px(40.)).flex().items_center().rounded_full().bg(rgb(0x3a3a3c)).text_color(white()).text_size(px(14.)).child("Click or press any key for the next color. Esc to leave."),
                )
            })
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                cx.stop_propagation();
                match event.keystroke.key.as_str() {
                    "escape" | "q" => this.tell(cx, PixelView::stop),
                    "left" | "up" | "backspace" => this.tell(cx, |view, cx| view.step(-1, cx)),
                    _ => this.tell(cx, |view, cx| view.step(1, cx)),
                }
            }))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.tell(cx, |view, cx| view.step(1, cx))))
            .on_mouse_down(MouseButton::Right, cx.listener(|this, _, _, cx| this.tell(cx, |view, cx| view.step(-1, cx))))
    }
}

impl Render for PixelView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        let displays = cx.displays().len().max(1);
        let swatches = div().flex().flex_wrap().gap(px(14.)).children(COLORS.iter().enumerate().map(|(i, (name, color))| {
            div()
                .id(*name)
                .w(px(148.))
                .cursor_pointer()
                .child(div().h(px(92.)).rounded(px(14.)).border_1().border_color(t.separator).bg(rgb(*color)).hover(|s| s.opacity(0.85)))
                .child(small(*name, t.text_soft).pt(px(7.)).pl(px(3.)).font_weight(FontWeight::MEDIUM))
                .on_click(cx.listener(move |this, _, _, cx| this.start(i, cx)))
        }));
        let about = card(&t).flex_1().p(px(17.)).child(heading("What to look for")).children(
            [
                "Clean the screen first. Dust looks a lot like a bad pixel.",
                "A dead pixel stays black on every color. A stuck pixel keeps one color, often red, green or blue. A hot pixel stays white on black.",
                "On black in a dark room, light at the edges is backlight bleed. On gray, look for darker corners or a faint tint.",
                "Click or press a key for the next color, use the left arrow to go back, and press Esc to leave.",
            ]
            .map(|text| small(text, t.text_soft).line_height(px(17.)).pt(px(8.))),
        );
        tool_page(self.tool, &t, cx).child(
            div()
                .flex_1()
                .min_h(px(0.))
                .flex()
                .gap(GAP)
                .child(card(&t).flex_1().p(px(22.)).flex().flex_col().child(heading("Start with a color")).child(small("It fills every display, over panels and windows.", t.text_soft).pt(px(3.)).pb(px(18.))).child(swatches))
                .child(
                    div().w(SIDEBAR).flex_none().flex().flex_col().gap(GAP).child(about).child(
                        crate::ui::widgets::soft_card(&t)
                            .p(px(18.))
                            .child(small(format!("{} connected", format::count(displays, "display")), t.text_soft))
                            .child(div().pt(px(14.)).flex().justify_end().child(button("start", "Start Test").primary().on_click(cx.listener(|this, _, _, cx| this.start(0, cx))))),
                    ),
                ),
        )
    }
}

// Clean Keyboard

static OPTIONS: &[Group] = &[
    Group {
        title: "",
        opts: &[Opt::seg("for", "Pause for", &["30 s", "60 s", "2 min"], 1)],
        note: "The keyboard comes back by itself when time is up, or when you click.",
    },
    Group {
        title: "",
        opts: &[Opt::toggle("black", "Black screen", false)],
        note: "Turns every display black, so smudges are easy to see while you wipe.",
    },
];

pub struct CleanView {
    tool: &'static Tool,
    options: Entity<OptionsPanel>,
    on: Option<Pause>,
    windows: Vec<AnyWindowHandle>,
    no_access: bool,
    clock: Task<()>,
}

impl CleanView {
    pub fn new(tool: &'static Tool, cx: &mut Context<Self>) -> Self {
        let options = cx.new(|cx| OptionsPanel::new("Options", "Used the next time you start.", OPTIONS, cx));
        Self { tool, options, on: None, windows: Vec::new(), no_access: false, clock: Task::ready(()) }
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        let opts = self.options.read(cx).opts();
        let seconds = match opts.get("for") {
            "30 s" => 30,
            "2 min" => 120,
            _ => 60,
        };
        let black = opts.on("black");
        self.no_access = false;
        match pause(Duration::from_secs(seconds)) {
            Ok(pause) => self.on = Some(pause),
            Err(Refused::NoAccess) => {
                self.no_access = true;
                return cx.notify();
            }
            Err(Refused::Other(err)) => return toast_error(format!("{err:#}"), cx),
        }
        let owner = cx.weak_entity();
        self.clock = cx.spawn(async move |this, cx| {
            if black {
                let windows = cover_all(cx, move |window, cx| Black::new(owner.clone(), window, cx)).await;
                let _ = this.update(cx, |this, _| this.windows = windows);
            }
            loop {
                cx.background_executor().timer(Duration::from_millis(200)).await;
                let more = this.update(cx, |this, cx| {
                    if this.on.as_ref().is_some_and(|pause| Instant::now() >= pause.until) {
                        this.stop(cx);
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
        if self.on.take().is_some() {
            toast("Your keyboard works again", None, cx);
        }
        close(&mut self.windows, cx);
        cx.notify();
    }

    fn left(&self) -> Option<u64> {
        self.on.as_ref().map(|pause| pause.until.saturating_duration_since(Instant::now()).as_millis().div_ceil(1000) as u64)
    }
}

/// A black display with the time left in dim letters. Any click ends the pause.
struct Black {
    owner: WeakEntity<CleanView>,
    focus: FocusHandle,
}

impl Black {
    fn new(owner: WeakEntity<CleanView>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        if let Some(owner) = owner.upgrade() {
            cx.observe(&owner, |_, _, cx| cx.notify()).detach();
        }
        Self { owner, focus }
    }
}

impl Render for Black {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let left = self.owner.upgrade().and_then(|owner| owner.read(cx).left()).unwrap_or(0);
        div()
            .id("black")
            .track_focus(&self.focus)
            .size_full()
            .bg(black())
            .font_family(UI)
            .text_color(rgb(0x4a4a4c))
            .text_size(px(14.))
            .flex()
            .justify_center()
            .items_end()
            .child(div().mb(px(40.)).child(format!("Keyboard paused, {left} s left. Click to end.")))
            .on_key_down(|_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                let owner = this.owner.clone();
                cx.defer(move |cx| drop(owner.update(cx, CleanView::stop)));
            }))
    }
}

const COMMAND: &str = "sudo usermod -aG input $USER";

impl Render for CleanView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        let left = self.left();
        let on = left.is_some();
        let (label, symbol, color) = if on { ("Keyboard paused", "lock-open", t.green) } else { ("Keyboard working", "keyboard", t.text_soft) };
        let middle = div().flex().flex_col().items_center().gap(px(14.));
        let middle = match left {
            Some(left) => middle.child(title(format!("{}:{:02}", left / 60, left % 60), 72.)).child(
                small(format!("Wipe away. {} on hold.", format::count(self.on.as_ref().map_or(0, |pause| pause.count), "input device")), t.text_soft).text_size(px(13.)),
            ),
            None if self.no_access => middle
                .child(icon("key-round", 46., t.orange))
                .child(title("Toolshed may not use the keyboard yet", 19.))
                .child(small("Holding the keyboard needs membership in the input group. Run this once in a terminal, then log out and in:", t.text_soft).text_size(px(13.)).line_height(px(18.)).text_center().max_w(px(430.)))
                .child(div().px(px(14.)).py(px(8.)).rounded(px(9.)).bg(t.inset).font_family(crate::theme::MONO).text_size(px(13.)).child(COMMAND))
                .child(button("copy", "Copy").icon("copy").on_click(|_, _, cx| copy(COMMAND.into(), cx)))
                .child(small("Every app you run can then read what you type, so take it back afterwards if you’d rather not.", t.text_soft).text_center().max_w(px(430.))),
            None => middle.child(icon("keyboard", 62., t.text_faint)).child(small("Start, wipe the keys, and nothing gets typed.", t.text_soft).text_size(px(13.))),
        };
        let page = tool_page(self.tool, &t, cx).child(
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
                        .child(small(SharedString::from(if on { "Click anywhere here to end it now." } else { "Works for every keyboard, volume and media key. Your mouse keeps working." }), t.text_soft).pb(px(14.)))
                        .child(if on {
                            button("stop", "Done").primary().on_click(cx.listener(|this, _, _, cx| this.stop(cx)))
                        } else {
                            button("start", "Pause Keyboard").primary().on_click(cx.listener(|this, _, _, cx| this.start(cx)))
                        }),
                ),
        );
        div().id("clean").size_full().child(page).when(on, |d| d.on_click(cx.listener(|this, _, _, cx| this.stop(cx))))
    }
}
