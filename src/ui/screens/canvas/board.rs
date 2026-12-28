//! The picture itself: fitting it in the window, drawing the marks and handling the mouse.

use std::sync::Arc;

use gpui::{
    Anchor, AnyElement, Bounds, BorderStyle, Context, CursorStyle, Hsla, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PaintQuad, Pixels, Point,
    RenderImage, ScrollEvent, Window, anchored, canvas, deferred, div, fill, point, prelude::*, px, quad, size,
};

use super::{Brush, CanvasView, Does, WHOLE, shown};
use crate::theme::{Theme, theme};
use crate::tools::draw::{self, Area, Face, Mark, Pt, Shape, pt};
use crate::tools::pdf_form::{Field, Kind};
use crate::ui::widgets::{shadow, small};

pub const MOST_ZOOM: f32 = 8.;
const REACH: f32 = 9.;

#[derive(Clone)]
enum Grab {
    /// A new area, line or field, from its first corner.
    New(u64),
    Stroke(u64, Vec<Pt>),
    Move(Mark),
    /// Which side is dragged: -1, 0 or 1 across and down.
    Size(Mark, i8, i8),
    End(Mark, bool),
    MoveCrop(Area),
    SizeCrop(Area, i8, i8),
    Pan(Point<Pixels>),
}

struct Drag {
    grab: Grab,
    from: Pt,
    at: Point<Pixels>,
    moved: bool,
}

/// Revision, page, width and height.
type Key = (u64, usize, u32, u32);

#[derive(Default)]
pub struct Board {
    revision: u64,
    overlay: Option<(Key, Arc<RenderImage>)>,
    /// What the window holds in graphics memory.
    painted: Vec<Arc<RenderImage>>,
    zoom: f32,
    pan: Point<Pixels>,
    /// Where the page is in the window.
    frame: Bounds<Pixels>,
    view: Bounds<Pixels>,
    drag: Option<Drag>,
    cursor: Option<CursorStyle>,
    /// How far the wheel has turned towards the next page.
    wheel: f32,
}

impl Board {
    /// Where the handles of a mark go. They stay clear of small marks.
    fn grip(&self, area: Area) -> Bounds<Pixels> {
        let bounds = self.on_screen(area);
        bounds.dilate(px(if bounds.size.height.min(bounds.size.width) < px(34.) { 6. } else { 1.5 }))
    }

    pub fn zoom(&self) -> f32 {
        self.zoom.max(1.)
    }

    pub fn reset(&mut self) {
        self.zoom = 1.;
        self.pan = Point::default();
        self.wheel = 0.;
        self.drag = None;
    }

    pub fn clear(&mut self) {
        self.reset();
        self.overlay = None;
        self.stale();
    }

    /// The marks changed and have to be drawn again.
    pub fn stale(&mut self) {
        self.revision += 1;
    }

    /// Small marks only have room for their corners.
    fn sides(&self, mark: &Mark) -> usize {
        let size = self.on_screen(mark.area()).size;
        if mark.fixed_ratio() || size.width.min(size.height) < px(18.) { 4 } else { 8 }
    }

    fn place(&self, p: Point<Pixels>) -> Pt {
        let at = p - self.frame.origin;
        pt(at.x / self.frame.size.width.max(px(1.)), at.y / self.frame.size.height.max(px(1.)))
    }

    fn on_screen(&self, area: Area) -> Bounds<Pixels> {
        let at = |x: f32, y: f32| self.frame.origin + point(self.frame.size.width * x, self.frame.size.height * y);
        Bounds::from_corners(at(area.x0, area.y0), at(area.x1, area.y1))
    }
}

/// An area from a fixed corner to the mouse, with a shape to keep and room to stay in.
fn stretch(anchor: Pt, to: Pt, shape: Option<f32>, inside: bool) -> Area {
    let (dx, dy) = (to.x - anchor.x, to.y - anchor.y);
    let (mut w, mut h) = (dx.abs(), dy.abs());
    if let Some(shape) = shape {
        w = w.max(h * shape);
        h = w / shape;
    }
    if inside {
        let room = |from: f32, d: f32| (if d < 0. { from } else { 1. - from }).max(0.);
        let (rw, rh) = (room(anchor.x, dx), room(anchor.y, dy));
        if let Some(shape) = shape {
            w = w.min(rw).min(rh * shape);
            h = w / shape;
        } else {
            (w, h) = (w.min(rw), h.min(rh));
        }
    }
    let (x, y) = (if dx < 0. { anchor.x - w } else { anchor.x }, if dy < 0. { anchor.y - h } else { anchor.y });
    Area { x0: x, y0: y, x1: x + w, y1: y + h }
}

fn resize(start: Area, (across, down): (i8, i8), by: Pt, shape: Option<f32>, inside: bool) -> Area {
    let side = |low: f32, high: f32, way: i8, by: f32| match way {
        -1 => (high, low + by),
        1 => (low, high + by),
        _ => (low, high),
    };
    let ((ax, bx), (ay, by)) = (side(start.x0, start.x1, across, by.x), side(start.y0, start.y1, down, by.y));
    if across != 0 && down != 0 {
        return stretch(pt(ax, ay), pt(bx, by), shape, inside);
    }
    let keep = |a: f32, b: f32| if inside { (a.min(b).max(0.), a.max(b).min(1.)) } else { (a.min(b), a.max(b)) };
    let ((mut x0, mut x1), (mut y0, mut y1)) = (keep(ax, bx), keep(ay, by));
    if let Some(shape) = shape {
        // Dragging a side grows the other two evenly.
        let (cx, cy) = ((start.x0 + start.x1) / 2., (start.y0 + start.y1) / 2.);
        if across != 0 {
            let h = ((x1 - x0) / shape).min(2. * cy.min(1. - cy));
            (y0, y1) = (cy - h / 2., cy + h / 2.);
            if across < 0 { x0 = x1 - h * shape } else { x1 = x0 + h * shape }
        } else {
            let w = ((y1 - y0) * shape).min(2. * cx.min(1. - cx));
            (x0, x1) = (cx - w / 2., cx + w / 2.);
            if down < 0 { y0 = y1 - w / shape } else { y1 = y0 + w / shape }
        }
    }
    Area { x0, y0, x1, y1 }
}

fn put(mark: &mut Mark, area: Area) {
    (mark.a, mark.b) = (pt(area.x0, area.y0), pt(area.x1, area.y1));
}

/// Everything painted in one frame, worked out before painting.
struct Scene {
    frame: Bounds<Pixels>,
    images: Vec<Arc<RenderImage>>,
    quads: Vec<PaintQuad>,
    checkered: bool,
}

const SIDES: [(i8, i8); 8] = [(-1, -1), (1, -1), (-1, 1), (1, 1), (0, -1), (0, 1), (-1, 0), (1, 0)];

fn handle_at(bounds: Bounds<Pixels>, (across, down): (i8, i8)) -> Point<Pixels> {
    let part = |way: i8| (f32::from(way) + 1.) / 2.;
    bounds.origin + point(bounds.size.width * part(across), bounds.size.height * part(down))
}

fn near(a: Point<Pixels>, b: Point<Pixels>) -> bool {
    (a.x - b.x).abs() < px(REACH) && (a.y - b.y).abs() < px(REACH)
}

impl CanvasView {
    pub(super) fn zoom(&mut self, by: f32, around: Option<Point<Pixels>>, cx: &mut Context<Self>) {
        let old = self.board.zoom();
        let new = (old * by).clamp(1., MOST_ZOOM);
        let middle = self.board.view.center();
        let around = around.unwrap_or(middle);
        // Keeps the place under the mouse where it is.
        let away = around - middle - self.board.pan;
        self.board.pan = around - middle - point(away.x * (new / old), away.y * (new / old));
        self.board.zoom = new;
        cx.notify();
    }

    fn fit(&mut self, view: Bounds<Pixels>, page: (f32, f32)) -> Bounds<Pixels> {
        let room = size(view.size.width - px(36.), view.size.height - px(36.));
        let fit = (f32::from(room.width) / page.0).min(f32::from(room.height) / page.1);
        // Small images aren't blown up to fill the window.
        let scale = if self.pdf.is_some() { fit } else { fit.min(2.) }.max(0.0001) * self.board.zoom();
        let (w, h) = (px(page.0 * scale), px(page.1 * scale));
        let slack = |page: Pixels, room: Pixels| ((page - room) / 2.).max(px(0.));
        let (sx, sy) = (slack(w, room.width), slack(h, room.height));
        self.board.pan = point(self.board.pan.x.clamp(-sx, sx), self.board.pan.y.clamp(-sy, sy));
        self.board.view = view;
        Bounds::new(view.center() + self.board.pan - point(w / 2., h / 2.), size(w, h))
    }

    fn shown_marks(&self) -> impl Iterator<Item = &Mark> + Clone {
        let page = self.current;
        self.marks.iter().filter(move |mark| mark.page == page)
    }

    /// Frees the pictures that are no longer shown, which the window would keep forever.
    fn keep(&mut self, images: &[Arc<RenderImage>], window: &mut Window) {
        for old in std::mem::replace(&mut self.board.painted, images.to_vec()) {
            if !images.iter().any(|image| Arc::ptr_eq(image, &old)) {
                let _ = window.drop_image(old);
            }
        }
    }

    fn prepare(&mut self, view: Bounds<Pixels>, window: &mut Window, cx: &mut Context<Self>) -> Option<Scene> {
        let t = theme(cx);
        let page = self.page_size()?;
        let frame = self.fit(view, page);
        if frame != self.board.frame {
            self.board.frame = frame;
            // The typing box is placed from the frame, so it needs another pass.
            let this = cx.entity();
            cx.defer(move |cx| this.update(cx, |_, cx| cx.notify()));
        }
        if self.does() == Does::Beautify {
            let (picture, _) = self.framed.clone()?;
            self.keep(std::slice::from_ref(&picture), window);
            return Some(Scene { frame, images: vec![picture], quads: Vec::new(), checkered: true });
        }
        let slot = &self.pages[self.current];
        let picture = slot.picture.as_ref()?;
        let mut images = vec![picture.shown.clone()];

        let scale = window.scale_factor();
        let (w, h) = (f32::from(frame.size.width) * scale, f32::from(frame.size.height) * scale);
        let limit = (super::PREVIEW as f32 / w.max(h)).min(1.);
        let (w, h) = (((w * limit).round() as u32).max(1), ((h * limit).round() as u32).max(1));
        if self.shown_marks().next().is_some() {
            let key = (self.board.revision, self.current, w, h);
            if self.board.overlay.as_ref().is_none_or(|(old, _)| *old != key) {
                let base = slot.bare.as_ref().unwrap_or(&picture.pixels);
                if let Ok(made) = draw::overlay(self.shown_marks(), page, Some(base), w, h)
                {
                    self.board.overlay = Some((key, shown(&made)));
                }
            }
            images.extend(self.board.overlay.as_ref().map(|(_, image)| image.clone()));
        }

        self.keep(&images, window);

        let mut quads = Vec::new();
        let outline = |bounds: Bounds<Pixels>, color: Hsla, width: f32| quad(bounds, px(0.), gpui::transparent_black(), px(width), color, BorderStyle::Solid);
        let knob = |at: Point<Pixels>| quad(Bounds::new(at - point(px(5.), px(5.)), size(px(10.), px(10.))), px(5.), gpui::white(), px(2.), t.accent, BorderStyle::Solid);
        for mark in self.shown_marks() {
            let on = Some(mark.id) == self.selected;
            let bounds = self.board.on_screen(mark.area());
            if let Shape::Field(field) = &mark.shape {
                let tint = if field.locked { t.text_faint } else { t.accent };
                quads.push(fill(bounds, Hsla { a: if on { 0.2 } else { 0.1 }, ..tint }));
                quads.push(outline(bounds, Hsla { a: if on { 1. } else { 0.4 }, ..tint }, if on { 2. } else { 1. }));
            }
            if !on || Self::fixed(mark) || self.editor.is_some() && matches!(mark.shape, Shape::Field(_)) {
                continue;
            }
            if mark.is_line() {
                quads.extend([mark.a, mark.b].map(|p| knob(self.board.on_screen(Area { x0: p.x, y0: p.y, x1: p.x, y1: p.y }).origin)));
            } else {
                let bounds = self.board.grip(mark.area());
                quads.push(outline(bounds, t.accent, 1.5));
                let sides = self.board.sides(mark);
                quads.extend(SIDES[..sides].iter().map(|side| knob(handle_at(bounds, *side))));
            }
        }
        if self.crops() && !self.trims_each() {
            let bounds = self.board.on_screen(self.crop);
            let shade = gpui::black().opacity(0.55);
            let mut cover = |from: Point<Pixels>, to: Point<Pixels>| {
                if to.x > from.x && to.y > from.y {
                    quads.push(fill(Bounds::from_corners(from, to), shade));
                }
            };
            cover(frame.origin, point(frame.right(), bounds.top()));
            cover(point(frame.left(), bounds.bottom()), frame.bottom_right());
            cover(point(frame.left(), bounds.top()), bounds.bottom_left());
            cover(bounds.top_right(), point(frame.right(), bounds.bottom()));
            let faint = gpui::white().opacity(0.35);
            for i in 1..3 {
                let part = i as f32 / 3.;
                quads.push(fill(Bounds::new(point(bounds.left() + bounds.size.width * part, bounds.top()), size(px(1.), bounds.size.height)), faint));
                quads.push(fill(Bounds::new(point(bounds.left(), bounds.top() + bounds.size.height * part), size(bounds.size.width, px(1.))), faint));
            }
            quads.push(outline(bounds, t.accent, 2.));
            quads.extend(SIDES.iter().map(|side| knob(handle_at(bounds, *side))));
        }
        Some(Scene { frame, images, quads, checkered: false })
    }

    /// The canvas with everything that floats on it.
    pub(super) fn stage(&mut self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let (this, that) = (cx.entity(), cx.entity());
        let (light, dark) = if t.dark { (gpui::white().opacity(0.05), gpui::white().opacity(0.1)) } else { (gpui::white(), gpui::black().opacity(0.08)) };
        let painted = canvas(
            move |bounds, window, cx| this.update(cx, |this, cx| this.prepare(bounds, window, cx)),
            move |bounds, scene, window, _| {
                if let Some(scene) = scene {
                    window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
                        if scene.checkered {
                            window.paint_quad(fill(scene.frame, light));
                            let cell = px(12.);
                            let (columns, rows) = ((scene.frame.size.width / cell).ceil() as i32, (scene.frame.size.height / cell).ceil() as i32);
                            for (column, row) in (0..rows).flat_map(|row| (0..columns).map(move |column| (column, row))).filter(|(column, row)| (column + row) % 2 == 0) {
                                let square = Bounds::new(scene.frame.origin + point(cell * column as f32, cell * row as f32), size(cell, cell)).intersect(&scene.frame);
                                window.paint_quad(fill(square, dark));
                            }
                        }
                        for image in scene.images {
                            let _ = window.paint_image(scene.frame, scene.frame, gpui::Corners::default(), image, 0, false);
                        }
                        for quad in scene.quads {
                            window.paint_quad(quad);
                        }
                    });
                }
                // Dragging goes on outside the canvas, so these listen to the whole window.
                // They are always there, since a quick click is over before the next frame.
                let up = that.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                    if phase.capture() && that.read(cx).board.drag.is_some() {
                        that.update(cx, |this, cx| this.dragged(event, cx));
                    }
                });
                window.on_mouse_event(move |_: &MouseUpEvent, phase, window, cx| {
                    if phase.capture() && up.read(cx).board.drag.is_some() {
                        up.update(cx, |this, cx| this.dropped(window, cx));
                    }
                });
            },
        )
        .absolute()
        .size_full();
        let failed = self.pages.get(self.current).and_then(|page| page.failed.clone());
        let waiting = failed.is_none() && (self.page_size().is_none() || self.pages.get(self.current).is_none_or(|page| page.picture.is_none()));
        div()
            .id("stage")
            .relative()
            .flex_1()
            .min_w(px(0.))
            .rounded(px(14.))
            .overflow_hidden()
            .bg(t.inset)
            .cursor(self.board.cursor.unwrap_or(CursorStyle::Arrow))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::pressed))
            .on_mouse_down(MouseButton::Middle, cx.listener(|this, event: &MouseDownEvent, _, cx| {
                this.board.drag = Some(Drag { grab: Grab::Pan(this.board.pan), from: pt(0., 0.), at: event.position, moved: false });
                cx.stop_propagation();
                cx.notify();
            }))
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                let cursor = this.cursor(event.position);
                if this.board.drag.is_none() && this.board.cursor != Some(cursor) {
                    this.board.cursor = Some(cursor);
                    cx.notify();
                }
            }))
            .on_scroll(cx.listener(Self::scrolled))
            .child(painted)
            .when_some(failed, |d, why| d.child(div().absolute().size_full().flex().items_center().justify_center().child(small(why, t.orange).text_size(px(13.)))))
            .when(waiting, |d| d.child(div().absolute().size_full().flex().items_center().justify_center().child(small("Loading…", t.text_soft).text_size(px(13.)))))
            .children(self.typing_box(t))
            .children(self.choices(t, cx))
    }

    fn typing_box(&self, t: &Theme) -> Option<AnyElement> {
        let (id, editor) = self.editor.as_ref()?;
        let mark = self.mark(*id)?;
        let bounds = self.board.on_screen(mark.area());
        let at = bounds.origin - self.board.view.origin;
        let bordered = div().absolute().occlude().rounded(px(5.)).bg(t.card).border_2().border_color(t.accent).text_size(px(13.));
        Some(if matches!(mark.shape, Shape::Text(_)) {
            // Below the text, which shows on the page as it is typed.
            let top = (at.y + bounds.size.height + px(10.)).min(self.board.view.size.height - px(84.)).max(px(4.));
            let left = at.x.min(self.board.view.size.width - px(268.)).max(px(4.));
            bordered.left(left).top(top).w(px(260.)).h(px(76.)).rounded(px(10.)).p(px(8.)).shadow(shadow(t, 6., 18.)).child(editor.clone()).into_any_element()
        } else {
            let lines = matches!(&mark.shape, Shape::Field(Field { kind: Kind::Text { lines: true, .. }, .. }));
            let height = bounds.size.height.max(px(if lines { 64. } else { 24. }));
            let top = at.y - (height - bounds.size.height) / 2.;
            bordered.left(at.x).top(top).w(bounds.size.width.max(px(90.))).h(height).px(px(4.)).flex().items_center().overflow_hidden().child(div().w_full().when(lines, |d| d.h_full()).child(editor.clone())).into_any_element()
        })
    }

    fn choices(&self, t: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let mark = self.selected_mark()?;
        let Shape::Field(Field { kind: Kind::Choice { options, .. }, value, locked: false, .. }) = &mark.shape else { return None };
        if options.is_empty() || self.board.drag.is_some() {
            return None;
        }
        let (id, bounds) = (mark.id, self.board.on_screen(mark.area()));
        let at = bounds.bottom_left() - self.board.view.origin;
        let (accent, white) = (t.accent, gpui::white());
        let list = div()
            .id("choices")
            .occlude()
            .min_w(bounds.size.width.max(px(150.)))
            .max_h(px(260.))
            .overflow_y_scroll()
            .p(px(5.))
            .rounded(px(12.))
            .bg(t.popover)
            .border_1()
            .border_color(t.card_border)
            .shadow(shadow(t, 8., 26.))
            .text_size(px(13.))
            .children(options.iter().enumerate().map(|(i, (stored, label))| {
                let chosen = stored.clone();
                div()
                    .id(i)
                    .h(px(26.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .rounded(px(7.))
                    .cursor_pointer()
                    .whitespace_nowrap()
                    .hover(move |s| s.bg(accent).text_color(white))
                    .when(stored == value, |d| d.text_color(t.accent_text))
                    .child(if label.is_empty() { "None".to_string() } else { label.clone() })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.end_edit(cx);
                        this.checkpoint();
                        this.answer(id, chosen.clone());
                        this.selected = None;
                        window.focus(&this.focus, cx);
                        cx.stop_propagation();
                        cx.notify();
                    }))
            }));
        Some(div().absolute().left(at.x).top(at.y).child(deferred(anchored().anchor(Anchor::TopLeft).offset(point(px(0.), px(4.))).snap_to_window_with_margin(px(12.)).child(list)).with_priority(1)).into_any_element())
    }

    // Mouse

    fn side_at(&self, bounds: Bounds<Pixels>, sides: usize, at: Point<Pixels>) -> Option<(i8, i8)> {
        SIDES[..sides].iter().copied().find(|side| near(handle_at(bounds, *side), at)).or_else(|| {
            // The whole edge works, not just the dot in its middle.
            let (x, y) = (at.x > bounds.left() && at.x < bounds.right(), at.y > bounds.top() && at.y < bounds.bottom());
            let close = |a: Pixels, b: Pixels| (a - b).abs() < px(5.);
            (sides == 8).then_some(())?;
            Some(match () {
                () if x && close(at.y, bounds.top()) => (0, -1),
                () if x && close(at.y, bounds.bottom()) => (0, 1),
                () if y && close(at.x, bounds.left()) => (-1, 0),
                () if y && close(at.x, bounds.right()) => (1, 0),
                () => return None,
            })
        })
    }

    /// The topmost mark under the mouse that can be picked with the current brush.
    fn mark_at(&self, at: Point<Pixels>) -> Option<&Mark> {
        let brush = self.brush;
        self.marks.iter().rev().filter(|mark| mark.page == self.current).find(|mark| {
            let pickable = brush == Brush::Select
                || Some(mark.id) == self.selected
                || matches!((brush, &mark.shape), (Brush::Cover, Shape::Cover { .. }) | (Brush::Text, Shape::Text(_)) | (Brush::Field | Brush::Tick, Shape::Field(_)));
            pickable && self.touches(mark, at)
        })
    }

    fn touches(&self, mark: &Mark, at: Point<Pixels>) -> bool {
        if mark.is_line() {
            let on = |p: Pt| self.board.on_screen(Area { x0: p.x, y0: p.y, x1: p.x, y1: p.y }).origin;
            let (a, b) = (on(mark.a), on(mark.b));
            let (dx, dy, x, y) = (f32::from(b.x - a.x), f32::from(b.y - a.y), f32::from(at.x - a.x), f32::from(at.y - a.y));
            let along = ((x * dx + y * dy) / (dx * dx + dy * dy).max(0.01)).clamp(0., 1.);
            return (x - along * dx).hypot(y - along * dy) < REACH + 2.;
        }
        self.board.on_screen(mark.area()).dilate(px(3.)).contains(&at)
    }

    fn cursor(&self, at: Point<Pixels>) -> CursorStyle {
        let sized = |(across, down): (i8, i8)| match (across * down, across) {
            (1, _) => CursorStyle::ResizeUpLeftDownRight,
            (-1, _) => CursorStyle::ResizeUpRightDownLeft,
            (_, 0) => CursorStyle::ResizeUpDown,
            _ => CursorStyle::ResizeLeftRight,
        };
        if self.does() == Does::Beautify || self.trims_each() || !self.board.frame.dilate(px(REACH)).contains(&at) {
            return CursorStyle::Arrow;
        }
        if self.crops() {
            if let Some(side) = self.side_at(self.board.on_screen(self.crop), 8, at) {
                return sized(side);
            }
            return if self.crop.has(self.board.place(at)) { CursorStyle::OpenHand } else { CursorStyle::Crosshair };
        }
        if let Some(mark) = self.selected_mark().filter(|mark| !Self::fixed(mark) && !mark.is_line())
            && let Some(side) = self.side_at(self.board.grip(mark.area()), self.board.sides(mark), at)
        {
            return sized(side);
        }
        match (self.mark_at(at), self.brush) {
            (Some(mark), _) if Self::fixed(mark) => CursorStyle::PointingHand,
            (Some(_), _) => CursorStyle::OpenHand,
            (None, Brush::Select) => CursorStyle::Arrow,
            (None, Brush::Text) => CursorStyle::IBeam,
            _ => CursorStyle::Crosshair,
        }
    }

    fn pressed(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        window.focus(&self.focus, cx);
        self.end_edit(cx);
        let (at, place) = (event.position, self.board.place(event.position));
        let mut start = |this: &mut Self, grab: Grab| {
            this.board.drag = Some(Drag { grab, from: place, at, moved: false });
            cx.notify();
        };
        if self.busy.is_some() || self.does() == Does::Beautify || self.trims_each() {
            return start(self, Grab::Pan(self.board.pan));
        }
        if self.crops() {
            let grab = match self.side_at(self.board.on_screen(self.crop), 8, at) {
                Some((across, down)) => Grab::SizeCrop(self.crop, across, down),
                None if self.crop.has(place) && self.crop != WHOLE => Grab::MoveCrop(self.crop),
                None => {
                    let corner = pt(place.x.clamp(0., 1.), place.y.clamp(0., 1.));
                    Grab::SizeCrop(Area { x0: corner.x, y0: corner.y, x1: corner.x, y1: corner.y }, 1, 1)
                }
            };
            return start(self, grab);
        }
        if let Some(mark) = self.selected_mark().filter(|mark| !Self::fixed(mark)).cloned() {
            if mark.is_line() {
                let on = |p: Pt| self.board.on_screen(Area { x0: p.x, y0: p.y, x1: p.x, y1: p.y }).origin;
                if let Some(end) = [mark.a, mark.b].iter().position(|p| near(on(*p), at)) {
                    return start(self, Grab::End(mark, end == 1));
                }
            } else if let Some((across, down)) = self.side_at(self.board.grip(mark.area()), self.board.sides(&mark), at) {
                return start(self, Grab::Size(mark, across, down));
            }
        }
        if let Some(mark) = self.mark_at(at).cloned() {
            self.selected = Some(mark.id);
            if Self::fixed(&mark) {
                return self.click_field(mark.id, window, cx);
            }
            if event.click_count == 2 && matches!(mark.shape, Shape::Text(_) | Shape::Field(_)) {
                return if matches!(mark.shape, Shape::Field(Field { kind: Kind::Tick { .. }, .. })) { self.click_field(mark.id, window, cx) } else { self.edit(mark.id, window, cx) };
            }
            return start(self, Grab::Move(mark));
        }
        self.selected = None;
        let inside = WHOLE.has(place);
        if self.brush == Brush::Select || !inside {
            return start(self, Grab::Pan(self.board.pan));
        }
        self.begin(place, at, window, cx);
    }

    /// Starts a new mark where the mouse went down.
    fn begin(&mut self, place: Pt, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(page) = self.page_size() else { return };
        let sans = if self.pdf.is_some() { Face::Page } else { Face::Sans };
        let count = |kind: fn(&Shape) -> bool| self.marks.iter().filter(|mark| kind(&mark.shape)).count() + 1;
        let shape = match self.brush {
            Brush::Select => return,
            Brush::Cover => self.cover(cx),
            Brush::Arrow => Shape::Arrow,
            Brush::Line => Shape::Line,
            Brush::Box => Shape::Box,
            Brush::Oval => Shape::Oval,
            Brush::Pen => Shape::Pen(Arc::default()),
            Brush::Highlight => Shape::Highlight,
            Brush::Text => Shape::Text(sans),
            Brush::Step => Shape::Step(self.shown_marks().filter_map(|mark| if let Shape::Step(n) = mark.shape { Some(n) } else { None }).max().unwrap_or(0) + 1),
            Brush::Field => Shape::Field(Field::new(format!("Text {}", count(|shape| matches!(shape, Shape::Field(field) if field.is_new()))), Kind::Text { lines: false, secret: false, cells: false })),
            Brush::Tick => Shape::Field(Field::new(format!("Checkbox {}", count(|shape| matches!(shape, Shape::Field(field) if field.is_new()))), Kind::Tick { on: "Yes".into(), radio: false })),
        };
        self.checkpoint();
        let id = self.new_id();
        let mut mark = Mark {
            id,
            page: self.current,
            shape,
            a: place,
            b: place,
            color: super::COLORS[self.color],
            width: self.thickness(cx),
            size: self.text_size(cx),
            text: String::new(),
        };
        let grab = match self.brush {
            Brush::Text => {
                mark.a.y -= mark.size * 0.6 / page.1;
                mark.fit_text(page);
                self.marks.push(mark);
                self.undo.pop();
                self.edit(id, window, cx);
                // Undo goes back to before the text was placed.
                if let Some(then) = self.undo.last_mut() {
                    then.marks.retain(|mark| mark.id != id);
                }
                return;
            }
            Brush::Step => {
                let half = 21. * self.unit();
                put(&mut mark, Area { x0: place.x - half / page.0, y0: place.y - half / page.1, x1: place.x + half / page.0, y1: place.y + half / page.1 });
                Grab::Move(mark.clone())
            }
            Brush::Pen => Grab::Stroke(id, vec![place]),
            _ => Grab::New(id),
        };
        // A step can be picked up at once, but it was already remembered for undo.
        let moved = matches!(grab, Grab::Move(_));
        self.marks.push(mark);
        self.selected = Some(id);
        self.board.drag = Some(Drag { grab, from: place, at, moved });
        self.board.stale();
        cx.notify();
    }

    fn dragged(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(page) = self.page_size() else { return };
        let place = self.board.place(event.position);
        let held = pt(place.x.clamp(0., 1.), place.y.clamp(0., 1.));
        let Some(drag) = &mut self.board.drag else { return };
        let away = event.position - drag.at;
        if !drag.moved && away.x.abs() < px(3.) && away.y.abs() < px(3.) {
            return;
        }
        let first = !std::mem::replace(&mut drag.moved, true);
        let by = pt(place.x - drag.from.x, place.y - drag.from.y);
        let from = drag.from;
        let square = page.1 / page.0;
        let shift = event.modifiers.shift;
        if let Grab::Stroke(id, points) = &mut drag.grab {
            let id = *id;
            if points.last().is_none_or(|last| ((last.x - held.x) * page.0).hypot((last.y - held.y) * page.1) > page.0.max(page.1) / 700.) {
                points.push(held);
            }
            let low = points.iter().fold(pt(1., 1.), |low, p| pt(low.x.min(p.x), low.y.min(p.y)));
            let high = points.iter().fold(pt(0., 0.), |high, p| pt(high.x.max(p.x), high.y.max(p.y)));
            // A flat stroke still needs an area to be placed in.
            let (w, h) = ((high.x - low.x).max(1e-4), (high.y - low.y).max(1e-4));
            let stroke = points.iter().map(|p| pt((p.x - low.x) / w, (p.y - low.y) / h)).collect();
            if let Some(mark) = self.mark_mut(id) {
                mark.shape = Shape::Pen(Arc::new(vec![stroke]));
                put(mark, Area { x0: low.x, y0: low.y, x1: low.x + w, y1: low.y + h });
            }
            return cx.notify();
        }
        let grab = drag.grab.clone();
        if first && !matches!(grab, Grab::New(_) | Grab::Pan(_)) {
            self.checkpoint();
        }
        match grab {
            Grab::Stroke(..) => {}
            Grab::Pan(start) => self.board.pan = start + away,
            Grab::New(id) => {
                let Some(mark) = self.mark_mut(id) else { return };
                if mark.is_line() {
                    mark.b = if shift { straight(mark.a, held, page) } else { held };
                } else {
                    let even = shift || matches!(&mark.shape, Shape::Field(Field { kind: Kind::Tick { .. }, .. }));
                    put(mark, stretch(from, held, even.then_some(square), true));
                }
            }
            Grab::Move(start) => {
                let area = start.area();
                // Some of the mark always stays on the page.
                let keep = |by: f32, low: f32, high: f32| by.clamp(-(low + high) / 2., 1. - (low + high) / 2.);
                let by = pt(keep(by.x, area.x0, area.x1), keep(by.y, area.y0, area.y1));
                if let Some(mark) = self.mark_mut(start.id) {
                    (mark.a, mark.b) = (pt(start.a.x + by.x, start.a.y + by.y), pt(start.b.x + by.x, start.b.y + by.y));
                }
            }
            Grab::End(start, last) => {
                if let Some(mark) = self.mark_mut(start.id) {
                    let other = if last { start.a } else { start.b };
                    let to = if shift { straight(other, held, page) } else { held };
                    if last { mark.b = to } else { mark.a = to }
                }
            }
            Grab::Size(start, across, down) => {
                let old = start.area();
                let shape = if start.fixed_ratio() { Some(old.w() / old.h()) } else { shift.then_some(square) };
                let new = resize(old, (across, down), by, shape, false);
                if new.w() * page.0 < 3. || new.h() * page.1 < 3. {
                    return;
                }
                if let Some(mark) = self.mark_mut(start.id) {
                    put(mark, new);
                    if matches!(mark.shape, Shape::Text(_)) {
                        mark.size = start.size * new.h() / old.h();
                        mark.fit_text(page);
                    }
                }
            }
            Grab::MoveCrop(start) => {
                let by = pt(by.x.clamp(-start.x0, 1. - start.x1), by.y.clamp(-start.y0, 1. - start.y1));
                self.crop = Area { x0: start.x0 + by.x, y0: start.y0 + by.y, x1: start.x1 + by.x, y1: start.y1 + by.y };
            }
            Grab::SizeCrop(start, across, down) => {
                let shape = self.crop_shape(cx).map(|(shape, _)| shape).or(shift.then_some(square));
                let new = resize(start, (across, down), by, shape, true);
                if new.w() > 0.015 && new.h() > 0.015 {
                    self.crop = new;
                }
            }
        }
        cx.notify();
    }

    fn dropped(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(drag) = self.board.drag.take() else { return };
        cx.notify();
        let (Grab::New(id) | Grab::Stroke(id, _)) = drag.grab else { return };
        let (Some(page), Some(mark)) = (self.page_size(), self.mark(id)) else { return };
        let area = mark.area();
        let unit = self.unit();
        let (w, h) = (area.w() * page.0, area.h() * page.1);
        if let Shape::Field(field) = &mark.shape {
            let tick = matches!(field.kind, Kind::Tick { .. });
            if w < 6. || h < 6. {
                // A click places a field of the usual size.
                let (w, h) = if tick { (14., 14.) } else { (180., 20.) };
                let (x, y) = (drag.from.x, drag.from.y - h / 2. / page.1);
                if let Some(mark) = self.mark_mut(id) {
                    put(mark, Area { x0: x, y0: y, x1: x + w / page.0, y1: y + h / page.1 });
                }
            }
            if !tick {
                // A tall box is meant for several lines.
                if h > 40. && let Some(Mark { shape: Shape::Field(Field { kind: Kind::Text { lines, .. }, .. }), .. }) = self.mark_mut(id) {
                    *lines = true;
                }
                self.edit(id, window, cx);
            }
            return;
        }
        let small = if matches!(mark.shape, Shape::Pen(_)) { !drag.moved } else if mark.is_line() { w.hypot(h) < 4. * unit } else { w < 3. * unit || h < 3. * unit };
        if small {
            // A click without a drag draws nothing.
            self.marks.retain(|mark| mark.id != id);
            self.undo.pop();
            self.selected = None;
            self.board.stale();
        } else if self.brush == Brush::Pen {
            // Letters are often several strokes, so handles would get in the way.
            self.selected = None;
        }
    }

    fn scrolled(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let delta = event.delta.pixel_delta(px(40.));
        cx.stop_propagation();
        if event.modifiers.control {
            return self.zoom((f32::from(delta.y) / 260.).exp(), Some(event.position), cx);
        }
        if self.board.zoom() > 1. {
            let delta = if event.modifiers.shift { point(delta.y, delta.x) } else { delta };
            self.board.pan += delta;
            return cx.notify();
        }
        self.board.wheel += f32::from(delta.y);
        if self.board.wheel.abs() >= 80. {
            let next = if self.board.wheel < 0. { self.current + 1 } else { self.current.wrapping_sub(1) };
            self.board.wheel = 0.;
            self.go(next, cx);
        }
    }
}

/// The end of a line that runs level, upright or at 45 degrees.
fn straight(from: Pt, to: Pt, page: (f32, f32)) -> Pt {
    let (dx, dy) = ((to.x - from.x) * page.0, (to.y - from.y) * page.1);
    let step = std::f32::consts::FRAC_PI_4;
    let angle = (dy.atan2(dx) / step).round() * step;
    let length = dx * angle.cos() + dy * angle.sin();
    pt(from.x + length * angle.cos() / page.0, from.y + length * angle.sin() / page.1)
}
