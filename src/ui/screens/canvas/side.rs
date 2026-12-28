//! The extra card some tools have: making a signature, finding text to redact, and the video position.

use gpui::{MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, canvas, fill, size};

use super::*;
use crate::tools::draw::HANDS;
use crate::ui::widgets::{heading, segments};

#[derive(Clone, Copy, PartialEq)]
enum How {
    Draw,
    Type,
    Picture,
}

pub struct Side {
    how: How,
    /// Strokes on the pad, in pixels.
    strokes: Vec<Vec<Pt>>,
    drawing: bool,
    typed: Entity<Editor>,
    hand: usize,
    /// The name of the selected new form field, and which mark that is.
    name: Entity<Editor>,
    named: Option<u64>,
    find: Entity<Editor>,
    finding: bool,
    /// Where the pad and the position bar are in the window.
    pad: Bounds<Pixels>,
    track: Bounds<Pixels>,
    scrubbing: bool,
}

/// How much of the page's width a new signature takes.
const SIGNATURE: f32 = 0.3;
const INK: f32 = 2.6;

impl Side {
    pub fn new(window: &mut Window, cx: &mut Context<CanvasView>) -> Self {
        let typed = cx.new(|cx| Editor::new(Mode::Line, "Your name", cx));
        cx.observe(&typed, |_, _, cx| cx.notify()).detach();
        let find = cx.new(|cx| Editor::new(Mode::Line, "Name, number or phrase", cx));
        cx.subscribe(&find, |this: &mut CanvasView, _, event: &EditorEvent, cx| match event {
            EditorEvent::Submitted => this.find(cx),
            EditorEvent::Changed => cx.notify(),
        })
        .detach();
        let name = cx.new(|cx| Editor::new(Mode::Line, "Field name", cx));
        cx.subscribe_in(&name, window, |this: &mut CanvasView, name, event: &EditorEvent, window, cx| match event {
            EditorEvent::Submitted => window.focus(&this.focus, cx),
            EditorEvent::Changed => {
                let text = name.read(cx).text().to_string();
                if let Some(mark) = this.side.named.and_then(|id| this.mark_mut(id))
                    && let Shape::Field(field) = &mut mark.shape
                    && field.name != text
                {
                    field.name = text;
                    this.unsaved = true;
                }
            }
        })
        .detach();
        Self { how: How::Draw, name, named: None, strokes: Vec::new(), drawing: false, typed, hand: 0, find, finding: false, pad: Bounds::default(), track: Bounds::default(), scrubbing: false }
    }
}

impl CanvasView {
    pub(super) fn side_card(&mut self, t: &Theme, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let body = match self.does() {
            Does::SignPdf => self.signature_card(t, cx).into_any_element(),
            Does::RedactPdf => self.find_card(t, cx).into_any_element(),
            Does::FillForms => self.name_card(t, cx)?.into_any_element(),
            _ => return None,
        };
        Some(card(t).flex_none().p(px(17.)).child(body).into_any_element())
    }

    fn field(&self, editor: &Entity<Editor>, t: &Theme) -> impl IntoElement {
        div().h(px(34.)).px(px(11.)).flex().items_center().rounded(px(9.)).bg(t.group).border_1().border_color(t.card_border).text_size(px(13.)).child(div().w_full().child(editor.clone()))
    }

    fn name_card(&mut self, t: &Theme, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let field = self.selected_mark().filter(|mark| !Self::fixed(mark)).and_then(|mark| if let Shape::Field(field) = &mark.shape { Some((mark.id, field.name.clone())) } else { None });
        let Some((id, name)) = field else {
            self.side.named = None;
            return None;
        };
        if self.side.named.replace(id) != Some(id) {
            self.side.name.update(cx, |editor, cx| editor.set_text(&name, cx));
        }
        Some(div().flex().flex_col().gap(px(10.)).child(heading("New field")).child(self.field(&self.side.name, t)).child(small("The name shows when someone points at the field. It is kept when you save the form fillable.", t.text_soft)))
    }

    // Signing

    fn signature_card(&mut self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let how = self.side.how;
        let this = cx.entity();
        let names = ["Draw", "Type", "Picture"];
        let now = names[how as usize];
        let pick = segments("how", &["Draw", "Type", "Picture"], now, false, t, move |choice, _, cx| {
            this.update(cx, |this, cx| {
                this.side.how = match choice {
                    "Type" => How::Type,
                    "Picture" => How::Picture,
                    _ => How::Draw,
                };
                cx.notify();
            });
        });
        let open = !self.pages.is_empty();
        let place = |ready: bool| button("place", "Place on Page").primary().disabled(!ready || !open);
        let body = match how {
            How::Draw => {
                let ready = self.side.strokes.iter().any(|stroke| stroke.len() > 1);
                div().child(self.pad(t, cx)).child(
                    div()
                        .pt(px(10.))
                        .flex()
                        .gap(px(8.))
                        .child(button("clear-pad", "Clear").disabled(self.side.strokes.is_empty()).on_click(cx.listener(|this, _, _, cx| {
                            this.side.strokes.clear();
                            cx.notify();
                        })))
                        .child(div().flex_1())
                        .child(place(ready).on_click(cx.listener(|this, _, _, cx| this.place_drawn(cx)))),
                )
            }
            How::Type => {
                let text = self.side.typed.read(cx).text().trim().to_string();
                let shown = if text.is_empty() { "Your name".to_string() } else { text.clone() };
                div()
                    .child(self.field(&self.side.typed, t))
                    .child(div().pt(px(8.)).flex().flex_col().gap(px(6.)).children(HANDS.iter().enumerate().map(|(i, hand)| {
                        let on = self.side.hand == i;
                        div()
                            .id(("hand", i))
                            .h(px(44.))
                            .px(px(12.))
                            .flex()
                            .items_center()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .rounded(px(10.))
                            .bg(gpui::white())
                            .border_2()
                            .border_color(if on { t.accent } else { gpui::transparent_black() })
                            .text_color(gpui::rgb(0x18181c))
                            .font_family(*hand)
                            .text_size(px([22., 17., 28.][i]))
                            .cursor_pointer()
                            .child(shown.clone())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.side.hand = i;
                                cx.notify();
                            }))
                    })))
                    .child(div().pt(px(10.)).flex().justify_end().child(place(!text.is_empty()).on_click(cx.listener(|this, _, _, cx| this.place_typed(cx)))))
            }
            How::Picture => div()
                .child(small("A photo or scan of your signature on white paper. The paper becomes see-through.", t.text_soft))
                .child(div().pt(px(10.)).flex().justify_end().child(button("picture", "Choose Picture…").primary().disabled(!open).on_click(cx.listener(|_, _, _, cx| {
                    pick_paths(false, false, cx, |this: &mut Self, paths, cx| this.place_picture(paths, cx));
                })))),
        };
        div().flex().flex_col().gap(px(10.)).child(div().flex().items_center().justify_between().child(heading("Signature")).child(pick)).child(body)
    }

    fn pad(&mut self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let (this, that) = (cx.entity(), cx.entity());
        let [r, g, b] = COLORS[self.color];
        let ink = gpui::rgb(u32::from_be_bytes([0, r, g, b]));
        let strokes = self.side.strokes.clone();
        div()
            .id("pad")
            .relative()
            .h(px(118.))
            .w_full()
            .rounded(px(12.))
            .bg(gpui::white())
            .border_1()
            .border_color(t.card_border)
            .cursor(gpui::CursorStyle::Crosshair)
            .on_mouse_down(MouseButton::Left, cx.listener(|this, event: &MouseDownEvent, window, cx| {
                window.focus(&this.focus, cx);
                cx.stop_propagation();
                let at = event.position - this.side.pad.origin;
                this.side.strokes.push(vec![pt(at.x.into(), at.y.into())]);
                this.side.drawing = true;
                cx.notify();
            }))
            .when(self.side.strokes.is_empty(), |d| d.child(div().absolute().size_full().flex().items_center().justify_center().text_size(px(12.)).text_color(gpui::rgb(0x98989d)).child("Sign here with the mouse")))
            .child(
                canvas(
                    move |bounds, _, cx| this.update(cx, |this, _| this.side.pad = bounds),
                    move |bounds, (), window, _| {
                        for stroke in &strokes {
                            let at = |p: &Pt| bounds.origin + point(px(p.x), px(p.y));
                            if let [only] = &stroke[..] {
                                window.paint_quad(fill(Bounds::new(at(only) - point(px(1.3), px(1.3)), size(px(INK), px(INK))), ink).corner_radii(px(1.3)));
                                continue;
                            }
                            let mut path = gpui::PathBuilder::stroke(px(INK));
                            path.move_to(at(&stroke[0]));
                            for pair in stroke[1..].windows(2) {
                                path.curve_to(at(&pt((pair[0].x + pair[1].x) / 2., (pair[0].y + pair[1].y) / 2.)), at(&pair[0]));
                            }
                            path.line_to(at(&stroke[stroke.len() - 1]));
                            if let Ok(path) = path.build() {
                                window.paint_path(path, ink);
                            }
                        }
                        let up = that.clone();
                        window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                            if phase.capture() && that.read(cx).side.drawing {
                                that.update(cx, |this, cx| {
                                    let pad = this.side.pad;
                                    let at = event.position - pad.origin;
                                    let at = pt(f32::from(at.x).clamp(2., f32::from(pad.size.width) - 2.), f32::from(at.y).clamp(2., f32::from(pad.size.height) - 2.));
                                    if let Some(stroke) = this.side.strokes.last_mut().filter(|stroke| stroke.last().is_none_or(|last| (last.x - at.x).hypot(last.y - at.y) > 1.5)) {
                                        stroke.push(at);
                                        cx.notify();
                                    }
                                });
                            }
                        });
                        window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                            if phase.capture() && up.read(cx).side.drawing {
                                up.update(cx, |this, cx| {
                                    this.side.drawing = false;
                                    cx.notify();
                                });
                            }
                        });
                    },
                )
                .absolute()
                .size_full(),
            )
    }

    /// Puts a signature on the page being shown. `shape` is its width over its height.
    fn place(&mut self, shape: Shape, text: String, ratio: f32, cx: &mut Context<Self>) {
        let Some(page) = self.page_size() else { return };
        self.end_edit(cx);
        self.checkpoint();
        let id = self.new_id();
        let mut w = SIGNATURE;
        let mut h = w * page.0 / ratio / page.1;
        if h > 0.2 {
            (w, h) = (w * 0.2 / h, 0.2);
        }
        // Later ones move down a little, so they don't hide each other.
        let y = 0.62 + 0.05 * (self.marks.iter().filter(|mark| mark.page == self.current).count() % 4) as f32;
        let mut mark = Mark { id, page: self.current, shape, a: pt(0.5 - w / 2., y), b: pt(0.5 + w / 2., y + h), color: COLORS[self.color], width: 1., size: h * page.1 / draw::LINE, text };
        mark.fit_text(page);
        self.marks.push(mark);
        self.brush = Brush::Select;
        self.selected = Some(id);
        cx.notify();
    }

    fn place_drawn(&mut self, cx: &mut Context<Self>) {
        let strokes: Vec<_> = self.side.strokes.iter().filter(|stroke| !stroke.is_empty()).collect();
        let points = || strokes.iter().flat_map(|stroke| stroke.iter());
        let low = points().fold(pt(f32::MAX, f32::MAX), |low, p| pt(low.x.min(p.x), low.y.min(p.y)));
        let high = points().fold(pt(0., 0.), |high, p| pt(high.x.max(p.x), high.y.max(p.y)));
        let (w, h) = ((high.x - low.x).max(4.), (high.y - low.y).max(4.));
        let strokes = strokes.iter().map(|stroke| stroke.iter().map(|p| pt((p.x - low.x) / w, (p.y - low.y) / h)).collect()).collect();
        self.place(Shape::Ink(Arc::new(strokes), INK / w), String::new(), w / h, cx);
    }

    fn place_typed(&mut self, cx: &mut Context<Self>) {
        let text = self.side.typed.read(cx).text().trim().to_string();
        let face = Face::Hand(HANDS[self.side.hand]);
        let width = draw::line_width(&text, face, 100.).max(1.);
        self.place(Shape::Text(face), text, width / (100. * draw::LINE), cx);
    }

    fn place_picture(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let Some(path) = paths.into_iter().next() else { return };
        if !IMAGES.contains(&format::extension(&path).as_str()) {
            return toast_error("Choose a picture, such as a PNG or JPEG", cx);
        }
        let (cancel, generation) = (self.loads.clone(), self.generation);
        let read = cx.background_spawn(async move {
            with_job(&[path], &Opts::default(), &cancel, &|_| {}, &std::env::temp_dir(), |job| Ok(clear_paper(draw::load_picture(job, &job.input().safe, Some(1600))?.0)))
        });
        cx.spawn(async move |this, cx| {
            let read = read.await;
            let _ = this.update(cx, |this, cx| match read {
                Ok(Some(picture)) if this.generation == generation => {
                    let ratio = picture.width() as f32 / picture.height() as f32;
                    this.place(Shape::Picture(Arc::new(picture)), String::new(), ratio, cx);
                }
                Ok(None) => toast_error("No signature found in this picture", cx),
                Err(err) => toast_error(format!("{err:#}"), cx),
                Ok(_) => {}
            });
        })
        .detach();
    }

    // Finding

    fn find_card(&mut self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let ready = !self.side.finding && !self.pages.is_empty() && !self.side.find.read(cx).text().trim().is_empty();
        let label = if self.side.finding { "Finding…" } else { "Redact All" };
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(heading("Find and redact"))
            .child(self.field(&self.side.find, t))
            .child(div().flex().justify_end().child(button("find", label).primary().disabled(!ready).on_click(cx.listener(|this, _, _, cx| this.find(cx)))))
            .child(small("Covers every match, whole words at a time. Text inside scans and pictures isn’t found, so look through the pages too.", t.text_soft))
    }

    fn find(&mut self, cx: &mut Context<Self>) {
        let query = self.side.find.read(cx).text().trim().to_string();
        let Some(pdf) = self.pdf.clone().filter(|_| !query.is_empty() && !self.side.finding) else { return };
        self.side.finding = true;
        let (known, cancel, generation) = (self.words.clone(), self.loads.clone(), self.generation);
        let found = cx.background_spawn(async move {
            let words = match known {
                Some(words) => words,
                None => Arc::new(with_job(&[], &Opts::default(), &cancel, &|_| {}, &std::env::temp_dir(), |job| pdf_edit::words(job, &pdf.doc))?),
            };
            anyhow::Ok((pdf_edit::find_text(&words, &query), words))
        });
        cx.spawn(async move |this, cx| {
            let found = found.await;
            let _ = this.update(cx, |this, cx| {
                this.side.finding = false;
                cx.notify();
                if this.generation != generation {
                    return;
                }
                let (found, words) = match found {
                    Ok(found) => found,
                    Err(err) => return toast_error(format!("{err:#}"), cx),
                };
                let blank = words.is_empty();
                this.words = Some(words);
                this.cover_found(found, blank, cx);
            });
        })
        .detach();
        cx.notify();
    }

    fn cover_found(&mut self, found: Vec<(usize, Area)>, blank: bool, cx: &mut Context<Self>) {
        let covered = |this: &Self, page: usize, area: Area| {
            this.marks.iter().any(|mark| {
                let over = mark.area();
                mark.page == page && over.x0 <= area.x0 && over.y0 <= area.y0 && over.x1 >= area.x1 && over.y1 >= area.y1
            })
        };
        let new: Vec<_> = found.iter().copied().filter(|(page, area)| !covered(self, *page, *area)).collect();
        let Some((first, _)) = new.first().copied() else {
            return match (found.is_empty(), blank) {
                (false, _) => toast("Every match is already covered", None, cx),
                (_, true) => toast_error("This PDF has no text to search. It may be a scan. Drag over the pages instead.", cx),
                _ => toast_error("No matches", cx),
            };
        };
        self.checkpoint();
        let pages = new.iter().map(|(page, _)| page).collect::<std::collections::BTreeSet<_>>().len();
        toast(format!("Covered {} on {}", format::count(new.len(), "place"), format::count(pages, "page")), None, cx);
        for (page, area) in new {
            let id = self.new_id();
            self.marks.push(Mark { id, page, shape: self.cover(cx), a: pt(area.x0 - 0.002, area.y0 - 0.001), b: pt(area.x1 + 0.002, area.y1 + 0.001), color: [0; 3], width: 1., size: 1., text: String::new() });
        }
        if !self.marks.iter().any(|mark| mark.page == self.current) {
            self.go(first, cx);
        }
        cx.notify();
    }

    // Video position

    pub(super) fn scrubber(&mut self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let (seconds, at) = self.video.as_ref().map_or((0., 0.), |video| (video.clip.seconds, video.at));
        let part = if seconds > 0. { (at / seconds) as f32 } else { 0. };
        let clock = |seconds: f64| format!("{}:{:02}", seconds as u64 / 60, seconds as u64 % 60);
        let (this, that) = (cx.entity(), cx.entity());
        div()
            .pr(px(10.))
            .flex()
            .items_center()
            .gap(px(9.))
            .child(small(clock(at), t.text_soft))
            .child(
                div()
                    .id("scrubber")
                    .relative()
                    .w(px(230.))
                    .h(px(20.))
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, event: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        this.side.scrubbing = true;
                        this.scrub(event.position, cx);
                    }))
                    .child(crate::ui::widgets::bar(part, t.accent, t.control))
                    .child(div().absolute().left(gpui::relative(part)).ml(px(-7.)).size(px(14.)).rounded_full().bg(gpui::white()).border_1().border_color(t.card_border).shadow(crate::ui::widgets::shadow(t, 1., 3.)))
                    .child(
                        canvas(
                            move |bounds, _, cx| this.update(cx, |this, _| this.side.track = bounds),
                            move |_, (), window, _| {
                                let up = that.clone();
                                window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                                    if phase.capture() && that.read(cx).side.scrubbing {
                                        that.update(cx, |this, cx| this.scrub(event.position, cx));
                                    }
                                });
                                window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                                    if phase.capture() && up.read(cx).side.scrubbing {
                                        up.update(cx, |this, cx| {
                                            this.side.scrubbing = false;
                                            cx.notify();
                                        });
                                    }
                                });
                            },
                        )
                        .absolute()
                        .size_full(),
                    ),
            )
            .child(small(clock(seconds), t.text_soft))
    }

    fn scrub(&mut self, at: Point<Pixels>, cx: &mut Context<Self>) {
        let track = self.side.track;
        let Some(video) = &mut self.video else { return };
        let part = ((at.x - track.left()) / track.size.width.max(px(1.))).clamp(0., 1.);
        video.at = video.clip.seconds * f64::from(part);
        video.wanted = Some((video.at).min(video.clip.seconds - 0.05).max(0.));
        self.read_frame(cx);
        cx.notify();
    }
}

/// Makes light paper see-through and trims the empty edges. `None` when nothing is left.
fn clear_paper(mut picture: RgbaImage) -> Option<RgbaImage> {
    if picture.pixels().all(|p| p.0[3] == 255) {
        let light = |p: &image::Rgba<u8>| p.0[..3].iter().map(|v| u32::from(*v)).sum::<u32>() / 3;
        // Paper in a photo is rarely white, so it is judged by the picture's own brighter parts.
        let mut counts = [0usize; 256];
        picture.pixels().for_each(|p| counts[light(p) as usize] += 1);
        let (mut seen, half) = (0, picture.pixels().len() / 2);
        let paper = counts.iter().position(|n| {
            seen += n;
            seen > half
        })? as f32;
        let (dark, clear) = (paper * 0.55, paper * 0.86);
        for p in picture.pixels_mut() {
            p.0[3] = (((clear - light(p) as f32) / (clear - dark).max(1.)).clamp(0., 1.) * 255.) as u8;
        }
    }
    let (w, h) = picture.dimensions();
    let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0, 0);
    for (x, y, p) in picture.enumerate_pixels() {
        if p.0[3] > 40 {
            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1));
        }
    }
    (x1 > x0 + 1 && y1 > y0 + 1).then(|| image::imageops::crop_imm(&picture, x0, y0, x1 - x0, y1 - y0).to_image())
}
