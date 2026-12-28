//! The quick launcher: a small window that finds a tool and opens it.

use gpui::{
    App, Context, Entity, Focusable as _, IntoElement, KeyBinding, ScrollHandle, Window, WindowBackgroundAppearance, WindowBounds, WindowDecorations, WindowHandle, WindowOptions, actions,
    div, prelude::*, px, size,
};

use super::editor::{Editor, EditorEvent, Mode};
use super::shell::tool_row;
use super::widgets::{icon, small};
use crate::app;
use crate::catalog::{self, TOOLS, Tool};
use crate::instance::Request;
use crate::store::Store;
use crate::theme::{self, UI, theme};

actions!(launcher, [Dismiss, Next, Previous]);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("escape", Dismiss, Some("Launcher")),
        KeyBinding::new("down", Next, Some("Launcher")),
        KeyBinding::new("tab", Next, Some("Launcher")),
        KeyBinding::new("up", Previous, Some("Launcher")),
        KeyBinding::new("shift-tab", Previous, Some("Launcher")),
    ]);
}

pub struct Launcher {
    search: Entity<Editor>,
    results: Vec<&'static Tool>,
    selected: usize,
    scroll: ScrollHandle,
    /// Losing focus closes the launcher, but only after it had it.
    was_active: bool,
}

/// Recent and favorite tools, then the rest.
fn suggestions(cx: &App) -> Vec<&'static Tool> {
    let store = Store::get(cx);
    let mut tools: Vec<&'static Tool> = store.recent.iter().chain(&store.favorites).filter_map(|id| catalog::find(id)).collect();
    tools.extend(TOOLS);
    let mut seen = std::collections::HashSet::new();
    tools.retain(|tool| seen.insert(tool.id));
    tools
}

pub fn options(cx: &App) -> WindowOptions {
    let area = size(px(600.), px(420.));
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(gpui::Bounds::centered(None, area, cx))),
        window_min_size: Some(area),
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        window_decorations: Some(WindowDecorations::Client),
        app_id: Some("toolshed".into()),
        ..Default::default()
    }
}

impl Launcher {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        window.set_window_title("Toolshed Quick Launcher");
        theme::apply(window, cx);
        let search = cx.new(|cx| Editor::new(Mode::Line, "Search tools", cx));
        cx.subscribe_in(&search, window, |this, search, event: &EditorEvent, _, cx| match event {
            EditorEvent::Changed => {
                let typed = search.read(cx).text().trim().to_string();
                this.results = if typed.is_empty() { suggestions(cx) } else { catalog::search(&typed) };
                this.select(0, cx);
            }
            EditorEvent::Submitted => {
                if let Some(tool) = this.results.get(this.selected) {
                    Self::open(tool, cx);
                }
            }
        })
        .detach();
        cx.observe_window_activation(window, |this, window, _| {
            if window.is_window_active() {
                this.was_active = true;
            } else if this.was_active {
                window.remove_window();
            }
        })
        .detach();
        window.focus(&search.read(cx).focus_handle(cx), cx);
        Self { search, results: suggestions(cx), selected: 0, scroll: ScrollHandle::new(), was_active: false }
    }

    /// Clears what was typed, for when the shortcut is pressed again.
    pub fn restart(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search.update(cx, |search, cx| search.set_text("", cx));
        self.results = suggestions(cx);
        self.select(0, cx);
        window.focus(&self.search.read(cx).focus_handle(cx), cx);
    }

    fn select(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.selected = ix;
        self.scroll.scroll_to_item(ix);
        cx.notify();
    }

    fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        if !self.results.is_empty() {
            self.select((self.selected as isize + by).rem_euclid(self.results.len() as isize) as usize, cx);
        }
    }

    fn open(tool: &'static Tool, cx: &mut Context<Self>) {
        // It closes this window once the main one is there: with no window left, Toolshed would quit.
        cx.defer(move |cx| app::handle(Request::open(Some(tool), &[]), cx));
    }
}

impl Render for Launcher {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        div()
            .key_context("Launcher")
            .size_full()
            .font_family(UI)
            .text_color(t.text)
            .rounded(px(18.))
            .overflow_hidden()
            .bg(t.popover)
            .border_1()
            .border_color(t.card_border)
            .flex()
            .flex_col()
            .on_action(cx.listener(|_, _: &Dismiss, window, _| window.remove_window()))
            .on_action(cx.listener(|this, _: &Next, _, cx| this.step(1, cx)))
            .on_action(cx.listener(|this, _: &Previous, _, cx| this.step(-1, cx)))
            .child(
                div()
                    .h(px(58.))
                    .flex_none()
                    .px(px(18.))
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .border_b_1()
                    .border_color(t.separator)
                    .text_size(px(17.))
                    .child(icon("search", 19., t.text_soft))
                    .child(div().flex_1().overflow_hidden().child(self.search.clone())),
            )
            .child(
                div()
                    .id("launcher-results")
                    .flex_1()
                    .min_h(px(0.))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .p(px(8.))
                    .children(self.results.iter().enumerate().map(|(i, tool)| {
                        let tool: &'static Tool = tool;
                        tool_row(tool, i == self.selected, &t)
                            .on_mouse_move(cx.listener(move |this, _, _, cx| {
                                if this.selected != i {
                                    this.selected = i;
                                    cx.notify();
                                }
                            }))
                            .on_click(cx.listener(move |_, _, _, cx| Self::open(tool, cx)))
                    }))
                    .when(self.results.is_empty(), |d| d.child(small("No tool matches that.", t.text_soft).text_size(px(13.)).p(px(14.)))),
            )
    }
}

pub type Handle = WindowHandle<Launcher>;
