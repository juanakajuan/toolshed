//! A strip of frames, or a waveform, with two handles that set the `start` and `end` options.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    Bounds, Context, CursorStyle, Entity, FontWeight, IntoElement, MouseButton, MouseMoveEvent, MouseUpEvent, ObjectFit, Pixels, Task, Window, canvas, div, fill, img,
    point, prelude::*, px, relative, size,
};
use tempfile::TempDir;

use super::options_panel::OptionsPanel;
use super::widgets::{card, small};
use crate::format;
use crate::theme::theme;
use crate::tools::media::{Strip, clock, length, parse_time, strip};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Handle {
    Start,
    End,
}

pub struct Timeline {
    options: Entity<OptionsPanel>,
    file: Option<PathBuf>,
    /// The length in seconds, and the picture once it is made.
    loaded: Option<(f64, Option<Strip>)>,
    problem: bool,
    drag: Option<Handle>,
    bounds: Rc<Cell<Bounds<Pixels>>>,
    folder: Option<Arc<TempDir>>,
    /// Replacing this drops the picture of the file shown before.
    work: Task<()>,
}

/// The shortest part a handle can leave.
const LEAST: f64 = 0.1;

impl Timeline {
    pub fn new(options: Entity<OptionsPanel>, cx: &mut Context<Self>) -> Self {
        cx.observe(&options, |_, _, cx| cx.notify()).detach();
        Self {
            options,
            file: None,
            loaded: None,
            problem: false,
            drag: None,
            bounds: Rc::default(),
            folder: tempfile::tempdir().ok().map(Arc::new),
            work: Task::ready(()),
        }
    }

    pub fn show(&mut self, file: Option<PathBuf>, cx: &mut Context<Self>) {
        if self.file == file {
            return;
        }
        self.file = file.clone();
        self.loaded = None;
        self.problem = false;
        cx.notify();
        let (Some(file), Some(folder)) = (file, self.folder.clone()) else { return };
        self.work = cx.spawn(async move |this, cx| {
            let path = file.clone();
            let seconds = cx.background_spawn(async move { length(&path) }).await.ok();
            let more = this.update(cx, |this, cx| {
                this.loaded = seconds.map(|seconds| (seconds, None));
                this.problem = seconds.is_none();
                cx.notify();
            });
            let (Some(seconds), Ok(())) = (seconds, more) else { return };
            let picture = cx.background_spawn(async move { strip(&file, seconds, folder.path()) }).await;
            let _ = this.update(cx, |this, cx| {
                this.loaded = Some((seconds, picture.ok()));
                cx.notify();
            });
        });
    }

    /// The part to keep. Times that don't read count as the start and end of the file.
    fn range(&self, seconds: f64, cx: &gpui::App) -> (f64, f64) {
        let opts = self.options.read(cx).opts();
        let start = parse_time(opts.get("start")).unwrap_or(0.).min(seconds);
        let end = parse_time(opts.get("end")).unwrap_or(seconds).min(seconds);
        (start, end.max(start))
    }

    fn drag_to(&mut self, x: Pixels, cx: &mut Context<Self>) {
        let (Some(handle), Some((seconds, _))) = (self.drag, &self.loaded) else { return };
        let (seconds, bounds) = (*seconds, self.bounds.get());
        if bounds.size.width <= px(0.) {
            return;
        }
        let at = f64::from((x - bounds.left()) / bounds.size.width).clamp(0., 1.) * seconds;
        let (start, end) = self.range(seconds, cx);
        let (key, value) = match handle {
            Handle::Start => ("start", clock(at.min(end - LEAST).max(0.))),
            Handle::End if at >= seconds - LEAST / 2. => ("end", String::new()),
            Handle::End => ("end", clock(at.max(start + LEAST).min(seconds))),
        };
        self.options.update(cx, |options, cx| options.set_value(key, &value, cx));
    }

    /// Takes hold of the handle nearest to the pointer.
    fn grab(&mut self, x: Pixels, cx: &mut Context<Self>) {
        let Some((seconds, _)) = &self.loaded else { return };
        let (start, end) = self.range(*seconds, cx);
        let bounds = self.bounds.get();
        let at = f64::from((x - bounds.left()) / bounds.size.width.max(px(1.))) * seconds;
        self.drag = Some(if at < start || (at < end && at - start < end - at) { Handle::Start } else { Handle::End });
        self.drag_to(x, cx);
        cx.notify();
    }
}

impl Render for Timeline {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        let name = self.file.as_deref().map(format::file_name).unwrap_or_default();
        let seconds = self.loaded.as_ref().map(|(seconds, _)| *seconds);
        let (start, end) = seconds.map_or((0., 0.), |seconds| self.range(seconds, cx));
        let share = move |at: f64| (at / seconds.unwrap_or(1.)) as f32;
        let status = match seconds {
            Some(seconds) => format!("Keeps {} of {}", clock(end - start), clock(seconds)),
            None if self.problem => "The length of this file is unknown. Type the times instead.".into(),
            None => "Reading…".into(),
        };
        let accent = t.accent;
        let quiet = t.text_faint;
        let picture = match self.loaded.as_ref().and_then(|(_, strip)| strip.as_ref()) {
            Some(Strip::Frames(path)) => img(path.clone()).size_full().object_fit(ObjectFit::Fill).into_any_element(),
            Some(Strip::Wave(bars)) => {
                let bars = bars.clone();
                canvas(
                    |_, _, _| {},
                    move |bounds, (), window, _| {
                        let step = bounds.size.width / bars.len() as f32;
                        for (i, bar) in bars.iter().enumerate() {
                            let height = (bounds.size.height * (0.86 * bar)).max(px(2.));
                            let middle = (i as f32 + 0.5) / bars.len() as f32;
                            let color = if middle >= share(start) && middle <= share(end) { accent } else { quiet };
                            let at = bounds.origin + point(step * i as f32, (bounds.size.height - height) / 2.);
                            window.paint_quad(fill(Bounds::new(at, size((step * 0.6).max(px(1.)), height)), color));
                        }
                    },
                )
                .size_full()
                .into_any_element()
            }
            None => div().size_full().into_any_element(),
        };
        let view = cx.entity();
        let store = self.bounds.clone();
        let dragging = self.drag.is_some();
        // Follows the pointer outside the strip too, until the button is released.
        let follow = canvas(
            move |bounds, _, _| store.set(bounds),
            move |_, (), window, _| {
                if !dragging {
                    return;
                }
                let moved = view.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, _, _, cx| {
                    moved.update(cx, |this, cx| {
                        if event.pressed_button == Some(MouseButton::Left) {
                            this.drag_to(event.position.x, cx);
                        } else {
                            this.drag = None;
                            cx.notify();
                        }
                    });
                });
                window.on_mouse_event(move |_: &MouseUpEvent, _, _, cx| {
                    view.update(cx, |this, cx| {
                        this.drag = None;
                        cx.notify();
                    });
                });
            },
        )
        .absolute()
        .size_full();
        let shade = || div().absolute().top_0().bottom_0().bg(gpui::Hsla { a: 0.72, ..t.card });
        let handle = |at: f32| {
            div()
                .absolute()
                .top(px(-3.))
                .bottom(px(-3.))
                .left(relative(at))
                .ml(px(-5.))
                .w(px(10.))
                .rounded(px(4.))
                .bg(accent)
                .flex()
                .items_center()
                .justify_center()
                .child(div().w(px(2.)).h(px(16.)).rounded_full().bg(gpui::white()))
        };
        card(&t)
            .flex_none()
            .px(px(20.))
            .py(px(14.))
            .child(
                div()
                    .pb(px(10.))
                    .flex()
                    .gap(px(8.))
                    .child(small(name, t.text).font_weight(FontWeight::SEMIBOLD).truncate())
                    .child(div().flex_1())
                    .child(small(status, t.text_soft).flex_none()),
            )
            .child(
                div()
                    .id("strip")
                    .relative()
                    .h(px(52.))
                    .rounded(px(6.))
                    .bg(t.inset)
                    .cursor(CursorStyle::ResizeLeftRight)
                    .child(picture)
                    .child(follow)
                    .when(seconds.is_some(), |d| {
                        d.child(shade().left_0().w(relative(share(start))))
                            .child(shade().right_0().w(relative(1. - share(end))))
                            .child(handle(share(start)))
                            .child(handle(share(end)))
                            .on_mouse_down(MouseButton::Left, cx.listener(|this, event: &gpui::MouseDownEvent, _, cx| this.grab(event.position.x, cx)))
                    }),
            )
    }
}
