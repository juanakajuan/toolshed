//! The window: title bar, search, settings, and whichever page is open.

use std::collections::HashMap;
use std::path::PathBuf;

use gpui::{WindowButton, WindowButtonLayout, Focusable as _, 
    AnyView, App, Bounds, Context, CursorStyle, Decorations, Entity, FocusHandle, FontWeight, HitboxBehavior, KeyBinding, MouseButton,
    Div, Pixels, Point, ResizeEdge, SharedString, Size, Stateful, Subscription, Window, actions, canvas, deferred, div, img, point, prelude::*, px,
};

use super::batch_view::BatchView;
use super::editor::{Editor, EditorEvent, Mode};
use super::screens;
use super::text_view::TextView;
use super::widgets::{Toast, button, icon, round_button, shadow, small};
use crate::catalog::{self, Category, Kind, Screen, Tool};
use crate::i18n::tr;
use crate::store::Store;
use crate::theme::{self, Theme, UI, theme};

actions!(toolshed, [FocusSearch, Back, NextResult, PreviousResult, Quit]);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-k", FocusSearch, None),
        KeyBinding::new("ctrl-f", FocusSearch, None),
        KeyBinding::new("escape", Back, None),
        KeyBinding::new("alt-left", Back, None),
        KeyBinding::new("ctrl-q", Quit, None),
        KeyBinding::new("down", NextResult, Some("Search")),
        KeyBinding::new("up", PreviousResult, Some("Search")),
    ]);
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Page {
    /// All tools, or one category.
    Home(Option<Category>),
    Tool(&'static str),
}

pub struct Shell {
    pub page: Page,
    /// The home page to go back to from a tool.
    home: Option<Category>,
    /// Open tools stay alive, so switching away keeps their files, text and running jobs.
    views: HashMap<&'static str, AnyView>,
    pub featured: usize,
    focus: FocusHandle,
    search: Entity<Editor>,
    results: Vec<&'static Tool>,
    selected: usize,
    settings_open: bool,
    attached: Vec<Subscription>,
}

impl Shell {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            page: Page::Home(None),
            home: None,
            views: HashMap::new(),
            featured: 0,
            focus: cx.focus_handle(),
            search: cx.new(|cx| Editor::new(Mode::Line, "Search tools", cx)),
            results: Vec::new(),
            selected: 0,
            settings_open: false,
            attached: Vec::new(),
        }
    }

    /// Ties the shell to the window that shows it. In the background it outlives its window and gets a new one.
    pub fn attach(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let search = self.search.clone();
        let searching = cx.subscribe_in(&search, window, |this, search, event: &EditorEvent, window, cx| match event {
            EditorEvent::Changed => {
                this.results = catalog::search(search.read(cx).text());
                this.selected = 0;
                cx.notify();
            }
            EditorEvent::Submitted => {
                if let Some(tool) = this.results.get(this.selected) {
                    this.open(tool, window, cx);
                }
            }
        });
        let appearance = cx.observe_window_appearance(window, |_, window, cx| theme::apply(window, cx));
        self.attached = vec![searching, appearance];
        window.focus(&self.focus, cx);
        cx.notify();
    }

    pub(super) fn close_settings(&mut self) {
        self.settings_open = false;
    }

    pub fn open(&mut self, tool: &'static Tool, window: &mut Window, cx: &mut Context<Self>) {
        self.open_with(tool, Vec::new(), window, cx);
    }

    pub fn open_with(&mut self, tool: &'static Tool, files: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        self.close_search(window, cx);
        self.settings_open = false;
        if !files.is_empty() && let Some(view) = self.views.get(tool.id) {
            // An open tool takes the files in, so a running job or a conversation stays.
            if let Ok(view) = view.clone().downcast::<BatchView>() {
                view.update(cx, |view, cx| view.add(files.clone(), cx));
            } else if let Ok(view) = view.clone().downcast::<TextView>() {
                view.update(cx, |view, cx| view.open(files.clone(), cx));
            } else if let Ok(view) = view.clone().downcast::<screens::canvas::CanvasView>() {
                view.update(cx, |view, cx| view.open(files.clone(), cx));
            } else if let Ok(view) = view.clone().downcast::<screens::organize_pdf::OrganizeView>() {
                view.update(cx, |view, cx| view.open(files.clone(), cx));
            } else {
                self.views.remove(tool.id);
            }
        }
        if !self.views.contains_key(tool.id) {
            let view: AnyView = match tool.kind {
                Kind::Batch(spec) => cx.new(|cx| BatchView::new(tool, spec, files, cx)).into(),
                Kind::Text(spec) => cx.new(|cx| TextView::new(tool, spec, files, window, cx)).into(),
                Kind::Screen(screen) => match screen {
                    Screen::Rename => cx.new(|cx| screens::rename::RenameView::new(tool, files, cx)).into(),
                    Screen::Duplicates => cx.new(|cx| screens::duplicates::DuplicatesView::new(tool, files, cx)).into(),
                    Screen::QrCode => cx.new(|cx| screens::qr::QrView::new(tool, files, cx)).into(),
                    Screen::Diff => cx.new(|cx| screens::diff::DiffView::new(tool, files, cx)).into(),
                    Screen::Map => cx.new(|cx| screens::map::MapView::new(tool, cx)).into(),
                    Screen::WordCounter => cx.new(|cx| screens::words::WordsView::new(tool, files.into_iter().next(), cx)).into(),
                    Screen::Storage => cx.new(|cx| screens::storage::StorageView::new(tool, cx)).into(),
                    Screen::Rows(source) => cx.new(|cx| screens::rows::RowsView::new(tool, source(), files, cx)).into(),
                    Screen::Speed(spec) => cx.new(|cx| screens::speed::SpeedView::new(tool, spec, files, cx)).into(),
                    Screen::DeadPixel => cx.new(|cx| screens::cover::PixelView::new(tool, cx)).into(),
                    Screen::CleanKeyboard => cx.new(|cx| screens::cover::CleanView::new(tool, cx)).into(),
                    Screen::KeepAwake => cx.new(|cx| screens::awake::AwakeView::new(tool, cx)).into(),
                    Screen::Wifi => cx.new(|cx| screens::wifi::WifiView::new(tool, cx)).into(),
                    Screen::MediaInfo => cx.new(|cx| screens::media_info::MediaInfoView::new(tool, files, cx)).into(),
                    Screen::Download => cx.new(|cx| screens::download::DownloadView::new(tool, cx)).into(),
                    Screen::WebPage => cx.new(|cx| screens::web_page::WebPageView::new(tool, cx)).into(),
                    Screen::Speak => cx.new(|cx| screens::speak::SpeakView::new(tool, files, cx)).into(),
                    Screen::Screenshot => cx.new(|cx| screens::capture::ScreenshotView::new(tool, cx)).into(),
                    Screen::CaptureText => cx.new(|cx| screens::capture::CaptureTextView::new(tool, cx)).into(),
                    Screen::ColorPicker => cx.new(|cx| screens::color::ColorView::new(tool, cx)).into(),
                    Screen::RecordAudio => cx.new(|cx| screens::record::RecordAudioView::new(tool, cx)).into(),
                    Screen::RecordVideo => cx.new(|cx| screens::record::RecordScreenView::new(tool, cx)).into(),
                    Screen::OrganizePdf => cx.new(|cx| screens::organize_pdf::OrganizeView::new(tool, files, window, cx)).into(),
                    Screen::Canvas(spec) => cx.new(|cx| screens::canvas::CanvasView::new(tool, spec, files, window, cx)).into(),
                },
            };
            self.views.insert(tool.id, view);
        }
        self.page = Page::Tool(tool.id);
        Store::update(cx, |store| store.push_recent(tool.id));
        crate::app::recent_changed(cx);
        cx.notify();
    }

    pub fn show_home(&mut self, category: Option<Category>, cx: &mut Context<Self>) {
        self.home = category;
        self.page = Page::Home(category);
        cx.notify();
    }

    fn close_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search.update(cx, |search, cx| search.set_text("", cx));
        self.results.clear();
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn back(&mut self, _: &Back, window: &mut Window, cx: &mut Context<Self>) {
        let searching = !self.search.read(cx).text().is_empty();
        if self.settings_open {
            self.settings_open = false;
        } else if searching {
            self.close_search(window, cx);
        } else if matches!(self.page, Page::Tool(_)) {
            window.focus(&self.focus, cx);
            self.page = Page::Home(self.home);
        } else if self.home.is_some() {
            self.show_home(None, cx);
        }
        cx.notify();
    }

    fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        if !self.results.is_empty() {
            self.selected = (self.selected as isize + by).rem_euclid(self.results.len() as isize) as usize;
            cx.notify();
        }
    }

    /// Minimize, maximize and close for one side of the title bar.
    fn window_buttons(side: [Option<WindowButton>; 3], window: &Window, t: &Theme) -> Option<impl IntoElement> {
        side[0]?;
        let color = if window.is_window_active() { t.text } else { t.text_faint };
        let maximized = window.is_maximized();
        Some(div().flex().flex_none().gap(px(4.)).children(side.into_iter().flatten().map(|kind| {
            let (id, glyph) = match kind {
                WindowButton::Minimize => ("minimize", "minus"),
                WindowButton::Maximize if maximized => ("maximize", "copy"),
                WindowButton::Maximize => ("maximize", "square"),
                WindowButton::Close => ("close", "x"),
            };
            let close = kind == WindowButton::Close;
            let hover = if close { t.red } else { t.control_hover };
            div()
                .id(id)
                .group(id)
                .size(px(32.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(9.))
                .hover(move |s| s.bg(hover))
                .child(icon(glyph, if kind == WindowButton::Maximize { 13. } else { 16. }, color).when(close, |i| i.group_hover(id, |s| s.text_color(gpui::white()))))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, window, _| match kind {
                    WindowButton::Minimize => window.minimize_window(),
                    WindowButton::Maximize => window.zoom_window(),
                    WindowButton::Close => window.remove_window(),
                })
        })))
    }

    fn tabs(&self, current: Option<Category>, window: &Window, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = t.control_hover;
        let narrow = window.viewport_size().width < px(1300.);
        let tabs = std::iter::once(None).chain(Category::ALL.map(Some)).collect::<Vec<_>>();
        let at = tabs.iter().position(|tab| *tab == current).unwrap_or(0);
        div().h(px(36.)).p(px(3.)).flex().items_center().rounded_full().border_1().border_color(t.card_border).children(tabs.into_iter().enumerate().map(|(i, tab)| {
            let on = i == at;
            // Thin lines between tabs, except next to the selected one.
            let divider = i > 0 && !on && i != at + 1;
            div()
                .flex()
                .items_center()
                .child(div().w(px(1.)).h(px(18.)).when(divider, |d| d.bg(t.separator)))
                .child(
                    div()
                        .id(i)
                        .h(px(28.))
                        .w(px(if narrow { 70. } else { 98. }))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .text_size(px(13.))
                        .font_weight(FontWeight::MEDIUM)
                        .cursor_pointer()
                        .when(on, |d| d.bg(selected))
                        .child(tr(match tab {
                            None => "All",
                            Some(Category::Text) if narrow => "Text",
                            Some(category) => category.name(),
                        }))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, _, cx| this.show_home(tab, cx))),
                )
        }))
    }

    fn search_box(&self, window: &Window, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.search.read(cx).focus_handle(cx).is_focused(window);
        let typed = !self.search.read(cx).text().is_empty();
        div()
            .key_context("Search")
            .relative()
            .w(px(if window.viewport_size().width < px(1300.) { 180. } else { 232. }))
            .flex_none()
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| {
                window.focus(&this.search.read(cx).focus_handle(cx), cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &NextResult, _, cx| this.step(1, cx)))
            .on_action(cx.listener(|this, _: &PreviousResult, _, cx| this.step(-1, cx)))
            .child(
                div()
                    .h(px(36.))
                    .px(px(12.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .rounded_full()
                    .border_1()
                    .border_color(if focused { t.accent } else { t.card_border })
                    .text_size(px(13.))
                    .child(icon("search", 15., t.text_soft))
                    .child(div().flex_1().overflow_hidden().child(self.search.clone()))
                    .map(|d| {
                        if typed {
                            d.child(div().id("clear-search").cursor_pointer().child(icon("x", 14., t.text_soft)).on_click(cx.listener(|this, _, window, cx| this.close_search(window, cx))))
                        } else {
                            d.child(small("Ctrl K", t.text_faint))
                        }
                    }),
            )
            .when(typed, |d| d.child(deferred(self.search_results(t, cx)).with_priority(2)))
    }

    fn search_results(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("results")
            .occlude()
            .absolute()
            .top(px(42.))
            .right(px(0.))
            .w(px(360.))
            .max_h(px(440.))
            .overflow_y_scroll()
            .p(px(6.))
            .rounded(px(16.))
            .bg(t.popover)
            .border_1()
            .border_color(t.card_border)
            .shadow(shadow(t, 10., 32.))
            .when(self.results.is_empty(), |d| d.child(div().p(px(14.)).text_size(px(13.)).text_color(t.text_soft).child(tr("No tool matches that."))))
            .children(self.results.iter().enumerate().map(|(i, tool)| {
                let tool: &'static Tool = tool;
                let on = i == self.selected;
                tool_row(tool, on, t)
                    .on_mouse_move(cx.listener(move |this, _, _, cx| {
                        if this.selected != i {
                            this.selected = i;
                            cx.notify();
                        }
                    }))
                    .on_click(cx.listener(move |this, _, window, cx| this.open(tool, window, cx)))
            }))
    }

    fn title_bar(&self, window: &Window, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        // Follows the desktop's own button order when it has one.
        let buttons = cx.button_layout().unwrap_or_else(WindowButtonLayout::linux_default);
        div()
            .h(px(52.))
            .flex_none()
            .px(px(12.))
            .flex()
            .items_center()
            .gap(px(12.))
            .on_mouse_down(MouseButton::Left, |event, window, _| {
                if event.click_count == 2 { window.zoom_window() } else { window.start_window_move() }
            })
            .children(Self::window_buttons(buttons.left, window, t))
            .map(|d| match self.page {
                Page::Home(current) => d.child(div().flex_1().flex().justify_center().child(self.tabs(current, window, t, cx))),
                Page::Tool(_) => d
                    .child(
                        round_button("back", "chevron-left", t)
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(|this, _, window, cx| this.back(&Back, window, cx))),
                    )
                    .child(div().flex_1()),
            })
            .child(self.search_box(window, t, cx))
            .child(
                div()
                    .relative()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(round_button("settings", "settings", t).on_click(cx.listener(|this, _, _, cx| {
                        this.settings_open = !this.settings_open;
                        cx.notify();
                    })))
                    .when(self.settings_open, |d| d.child(deferred(self.settings(window.viewport_size().height - px(80.), t, cx)).with_priority(2))),
            )
            .children(Self::window_buttons(buttons.right, window, t))
    }

    fn toast(&self, t: &Theme, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let (message, reveal, failed) = cx.global::<Toast>().message.clone()?;
        let bar = div()
            .occlude()
            .max_w(px(680.))
            .min_h(px(40.))
            .pl(px(14.))
            .pr(px(if reveal.is_some() { 6. } else { 16. }))
            .py(px(6.))
            .flex()
            .items_center()
            .gap(px(9.))
            .rounded(px(20.))
            .bg(t.popover)
            .border_1()
            .border_color(t.card_border)
            .shadow(shadow(t, 8., 26.))
            .text_size(px(13.))
            .child(if failed { icon("circle-alert", 16., t.orange) } else { icon("circle-check", 16., t.green) })
            .child(div().min_w(px(0.)).child(message))
            .children(reveal.map(|path| button("reveal", "Show").on_click(move |_, _, cx| cx.reveal_path(&path))));
        Some(deferred(div().absolute().bottom(px(24.)).left(px(0.)).right(px(0.)).flex().justify_center().child(bar)).with_priority(3))
    }
}

/// A tool in a list of search results.
pub fn tool_row(tool: &'static Tool, on: bool, t: &Theme) -> Stateful<Div> {
    let soft = if on { gpui::white().opacity(0.8) } else { t.text_soft };
    div()
        .id(tool.id)
        .p(px(7.))
        .flex()
        .items_center()
        .gap(px(10.))
        .rounded(px(10.))
        .cursor_pointer()
        .when(on, |d| d.bg(t.accent).text_color(gpui::white()))
        .child(div().size(px(28.)).flex_none().rounded(px(8.)).bg(t.control.opacity(if on { 0.25 } else { 1. })).flex().items_center().justify_center().child(icon(tool.icon, 15., if on { gpui::white() } else { t.text })))
        .child(
            div()
                .flex_1()
                .overflow_hidden()
                .child(div().text_size(px(13.)).font_weight(FontWeight::MEDIUM).child(tr(tool.name)))
                .child(small(tool.blurb, soft).truncate()),
        )
}

const EDGE: Pixels = px(10.);

fn resize_edge(at: Point<Pixels>, size: Size<Pixels>) -> Option<ResizeEdge> {
    let (left, right) = (at.x < EDGE, at.x > size.width - EDGE);
    let (top, bottom) = (at.y < EDGE, at.y > size.height - EDGE);
    Some(match (top, bottom, left, right) {
        (true, _, true, _) => ResizeEdge::TopLeft,
        (true, _, _, true) => ResizeEdge::TopRight,
        (_, true, true, _) => ResizeEdge::BottomLeft,
        (_, true, _, true) => ResizeEdge::BottomRight,
        (true, ..) => ResizeEdge::Top,
        (_, true, ..) => ResizeEdge::Bottom,
        (_, _, true, _) => ResizeEdge::Left,
        (_, _, _, true) => ResizeEdge::Right,
        _ => return None,
    })
}

/// Cursor shapes over the invisible border that resizes the window.
fn resize_cursors() -> impl IntoElement {
    canvas(
        |_, window, _| {
            let area = Bounds::new(point(px(0.), px(0.)), window.window_bounds().get_bounds().size);
            window.insert_hitbox(area, HitboxBehavior::Normal)
        },
        |_, hitbox, window, _| {
            let Some(edge) = resize_edge(window.mouse_position(), window.window_bounds().get_bounds().size) else { return };
            let cursor = match edge {
                ResizeEdge::Top | ResizeEdge::Bottom => CursorStyle::ResizeUpDown,
                ResizeEdge::Left | ResizeEdge::Right => CursorStyle::ResizeLeftRight,
                ResizeEdge::TopLeft | ResizeEdge::BottomRight => CursorStyle::ResizeUpLeftDownRight,
                ResizeEdge::TopRight | ResizeEdge::BottomLeft => CursorStyle::ResizeUpRightDownLeft,
            };
            window.set_cursor_style(cursor, &hitbox);
        },
    )
    .absolute()
    .size_full()
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        let floating = matches!(window.window_decorations(), Decorations::Client { tiling } if !tiling.is_tiled()) && !window.is_maximized();
        window.set_client_inset(if floating { EDGE } else { px(0.) });
        let radius = if floating { px(16.) } else { px(0.) };

        let content = match self.page {
            Page::Home(None) => self.home_page(window, &t, cx).into_any_element(),
            Page::Home(Some(category)) => self.category_page(category, window, &t, cx).into_any_element(),
            Page::Tool(id) => self.views[id].clone().into_any_element(),
        };
        let backdrop = matches!(self.page, Page::Home(_)).then(|| {
            let name = if t.dark { "dark" } else { "light" };
            img(SharedString::from(format!("art/backdrop-{name}.png"))).absolute().size_full().object_fit(gpui::ObjectFit::Fill).rounded_b(radius)
        });

        let frame = div()
            .size_full()
            .flex()
            .flex_col()
            .relative()
            .rounded(radius)
            .bg(t.titlebar)
            .cursor(CursorStyle::Arrow)
            .when(floating, |d| d.shadow(vec![gpui::BoxShadow::new(px(0.), px(0.), gpui::black().opacity(0.4)).blur_radius(px(5.))]))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| {
                window.focus(&this.focus, cx);
                cx.stop_propagation();
            }))
            .on_mouse_move(|_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Navigate(gpui::NavigationDirection::Back), cx.listener(|this, _, window, cx| this.back(&Back, window, cx)))
            .child(self.title_bar(window, &t, cx))
            .child(div().relative().flex_1().min_h(px(0.)).rounded_b(radius).bg(t.page).children(backdrop).child(div().relative().size_full().child(content)))
            .children(self.toast(&t, cx));

        div()
            .id("window")
            .key_context("Toolshed")
            .track_focus(&self.focus)
            .size_full()
            .font_family(UI)
            .text_color(t.text)
            .on_action(cx.listener(|this, _: &FocusSearch, window, cx| window.focus(&this.search.read(cx).focus_handle(cx), cx)))
            .on_action(cx.listener(Self::back))
            .on_action(|_: &Quit, _, cx| cx.quit())
            .when(floating, |d| {
                d.p(EDGE).child(resize_cursors()).on_mouse_move(|_, window, _| window.refresh()).on_mouse_down(MouseButton::Left, |event, window, _| {
                    if let Some(edge) = resize_edge(event.position, window.window_bounds().get_bounds().size) {
                        window.start_window_resize(edge);
                    }
                })
            })
            .child(frame)
    }
}
