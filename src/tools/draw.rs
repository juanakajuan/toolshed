//! Marks drawn over pictures and pages. One drawing, made as SVG, serves the screen, saved images and PDFs,
//! so what is saved is what was shown.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, LazyLock};

use anyhow::{Context, Result, anyhow, bail};
use image::{Rgba, RgbaImage};
use rand::{Rng, SeedableRng, rngs::StdRng};
use resvg::tiny_skia::{self, Pixmap, Transform};
use resvg::usvg;

use super::images::strip;
use super::pdf_form::Field;
use crate::jobs::Job;

pub type Rgb = [u8; 3];

/// A place on a page, from 0 to 1 across and down.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Pt {
    pub x: f32,
    pub y: f32,
}

pub fn pt(x: f32, y: f32) -> Pt {
    Pt { x, y }
}

/// Left, top, right and bottom, from 0 to 1.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Area {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl Area {
    pub fn w(self) -> f32 {
        self.x1 - self.x0
    }

    pub fn h(self) -> f32 {
        self.y1 - self.y0
    }

    pub fn has(self, p: Pt) -> bool {
        (self.x0..=self.x1).contains(&p.x) && (self.y0..=self.y1).contains(&p.y)
    }
}

pub type Strokes = Arc<Vec<Vec<Pt>>>;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cover {
    Blur,
    Pixelate,
    Black,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Face {
    Sans,
    /// Matches the Helvetica that PDF text is written in.
    Page,
    Hand(&'static str),
}

pub const HANDS: [&str; 3] = ["Dancing Script", "Homemade Apple", "Mrs Saint Delafield"];

#[derive(Clone)]
pub enum Shape {
    /// `coarse` is how few blocks fit the short side. The seed varies the blocks so they can't be matched to guessed text.
    Cover { look: Cover, coarse: f32, seed: u64 },
    Arrow,
    Line,
    Box,
    Oval,
    Highlight,
    /// Strokes in the mark's own area.
    Pen(Strokes),
    /// Like a pen, with a line that grows with the mark. The number is its share of the width.
    Ink(Strokes, f32),
    Text(Face),
    Step(u32),
    Picture(Arc<RgbaImage>),
    Field(Field),
}

#[derive(Clone)]
pub struct Mark {
    pub id: u64,
    pub page: usize,
    pub shape: Shape,
    pub a: Pt,
    pub b: Pt,
    pub color: Rgb,
    /// Line thickness, in page units.
    pub width: f32,
    /// Text size, in page units.
    pub size: f32,
    pub text: String,
}

impl Mark {
    pub fn area(&self) -> Area {
        Area { x0: self.a.x.min(self.b.x), y0: self.a.y.min(self.b.y), x1: self.a.x.max(self.b.x), y1: self.a.y.max(self.b.y) }
    }

    pub fn is_line(&self) -> bool {
        matches!(self.shape, Shape::Arrow | Shape::Line)
    }

    /// Whether resizing keeps the proportions.
    pub fn fixed_ratio(&self) -> bool {
        matches!(self.shape, Shape::Step(_) | Shape::Picture(_) | Shape::Ink(..) | Shape::Text(_))
    }

    /// Makes a text mark as large as its text.
    pub fn fit_text(&mut self, page: (f32, f32)) {
        if let Shape::Text(face) = self.shape {
            let (w, h) = measure(&self.text, face, self.size);
            self.b = pt(self.a.x + w / page.0, self.a.y + h / page.1);
        }
    }
}

static FONTS: LazyLock<Arc<usvg::fontdb::Database>> = LazyLock::new(|| {
    let mut fonts = usvg::fontdb::Database::new();
    fonts.load_system_fonts();
    for font in crate::assets::fonts() {
        fonts.load_font_data(font.to_vec());
    }
    Arc::new(fonts)
});

/// Reading the installed fonts takes a moment, so screens do it ahead.
pub fn warm_up() {
    LazyLock::force(&FONTS);
}

fn tree(svg: &str) -> Result<usvg::Tree> {
    let options = usvg::Options { fontdb: FONTS.clone(), ..Default::default() };
    usvg::Tree::from_str(svg, &options).context("could not draw this")
}

fn escape(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\t' => out.push_str("    "),
            c if c.is_control() || matches!(c, '\u{fffe}' | '\u{ffff}') => {}
            c => out.push(c),
        }
    }
    out
}

pub fn hex([r, g, b]: Rgb) -> String {
    format!("#{r:02x}{g:02x}{b:02x}")
}

pub const LINE: f32 = 1.22;

fn family(face: Face) -> (&'static str, u32) {
    match face {
        Face::Sans => ("Inter", 600),
        Face::Page => ("Helvetica, Arial, Liberation Sans, Nimbus Sans, Inter", 400),
        Face::Hand(name) => (name, 400),
    }
}

/// One line of text with its baseline at `y`.
pub fn text_svg(text: &str, face: Face, size: f32, x: f32, y: f32, color: Rgb) -> String {
    let (name, weight) = family(face);
    format!(
        "<text xml:space=\"preserve\" x=\"{x}\" y=\"{y}\" font-family=\"{name}\" font-weight=\"{weight}\" font-size=\"{size}\" fill=\"{}\">{}</text>",
        hex(color),
        escape(text)
    )
}

fn lines_svg(text: &str, face: Face, size: f32, x: f32, top: f32, color: Rgb) -> String {
    text.lines().enumerate().map(|(i, line)| text_svg(line, face, size, x, top + size * (0.98 + LINE * i as f32), color)).collect()
}

fn measure(text: &str, face: Face, size: f32) -> (f32, f32) {
    let rows = text.split('\n').count().max(1) as f32;
    let width = text.lines().map(|line| line_width(line, face, size)).fold(size * 0.5, f32::max);
    (width, rows * size * LINE)
}

pub fn line_width(line: &str, face: Face, size: f32) -> f32 {
    // Measured between two bars, since spaces at the ends don't count otherwise.
    let width = |text: &str| -> f32 {
        let svg = format!("<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"9\" height=\"9\">{}</svg>", text_svg(text, face, 100., 0., 0., [0; 3]));
        tree(&svg).ok().and_then(|tree| tree.root().children().first().map(|node| node.bounding_box().right())).unwrap_or(0.)
    };
    (width(&format!("{line}|")) - width("|")).max(0.) * size / 100.
}

/// The mark as SVG, in page units.
fn mark_svg(mark: &Mark, page: (f32, f32)) -> String {
    let area = mark.area();
    let (x, y, w, h) = (area.x0 * page.0, area.y0 * page.1, area.w() * page.0, area.h() * page.1);
    let (color, width) = (hex(mark.color), mark.width);
    let stroke = format!("fill=\"none\" stroke=\"{color}\" stroke-width=\"{width}\" stroke-linecap=\"round\" stroke-linejoin=\"round\"");
    match &mark.shape {
        Shape::Cover { .. } | Shape::Picture(_) => String::new(),
        Shape::Line | Shape::Arrow => {
            let (ax, ay, bx, by) = (mark.a.x * page.0, mark.a.y * page.1, mark.b.x * page.0, mark.b.y * page.1);
            let length = (bx - ax).hypot(by - ay);
            if matches!(mark.shape, Shape::Line) || length < 0.01 {
                return format!("<path d=\"M{ax} {ay}L{bx} {by}\" {stroke}/>");
            }
            let (ux, uy) = ((bx - ax) / length, (by - ay) / length);
            let head = (width * 4.6).min(length);
            let half = head * 0.42;
            // The shaft ends inside the head so its round end stays hidden.
            let (sx, sy) = (bx - ux * head * 0.7, by - uy * head * 0.7);
            let (cx, cy) = (bx - ux * head, by - uy * head);
            format!(
                "<path d=\"M{ax} {ay}L{sx} {sy}\" {stroke}/><path d=\"M{bx} {by}L{} {}L{} {}Z\" fill=\"{color}\" stroke=\"{color}\" stroke-width=\"{}\" stroke-linejoin=\"round\"/>",
                cx - uy * half,
                cy + ux * half,
                cx + uy * half,
                cy - ux * half,
                width * 0.35
            )
        }
        Shape::Box => format!("<rect x=\"{x}\" y=\"{y}\" width=\"{w}\" height=\"{h}\" rx=\"{}\" {stroke}/>", (width * 1.2).min(w.min(h) / 2.)),
        Shape::Oval => format!("<ellipse cx=\"{}\" cy=\"{}\" rx=\"{}\" ry=\"{}\" {stroke}/>", x + w / 2., y + h / 2., w / 2., h / 2.),
        Shape::Highlight => format!("<rect x=\"{x}\" y=\"{y}\" width=\"{w}\" height=\"{h}\" fill=\"{color}\" fill-opacity=\"0.38\"/>"),
        Shape::Pen(strokes) => strokes_svg(strokes, (x, y, w, h), &stroke),
        Shape::Ink(strokes, share) => {
            let stroke = format!("fill=\"none\" stroke=\"{color}\" stroke-width=\"{}\" stroke-linecap=\"round\" stroke-linejoin=\"round\"", share * w);
            strokes_svg(strokes, (x, y, w, h), &stroke)
        }
        Shape::Text(face) => lines_svg(&mark.text, *face, mark.size, x, y, mark.color),
        Shape::Step(n) => {
            let (r, label) = (w.min(h) / 2., n.to_string());
            let size = r * if label.len() > 2 { 0.8 } else { 1.12 };
            let [red, green, blue] = mark.color.map(f32::from);
            let ink = if red * 0.3 + green * 0.59 + blue * 0.11 > 165. { [20; 3] } else { [255; 3] };
            let left = x + w / 2. - line_width(&label, Face::Sans, size) / 2.;
            format!("<circle cx=\"{}\" cy=\"{}\" r=\"{r}\" fill=\"{color}\"/>{}", x + w / 2., y + h / 2., text_svg(&label, Face::Sans, size, left, y + h / 2. + size * 0.365, ink))
        }
        Shape::Field(field) => field.svg((x, y, w, h)),
    }
}

fn strokes_svg(strokes: &[Vec<Pt>], (x, y, w, h): (f32, f32, f32, f32), style: &str) -> String {
    let mut d = String::new();
    for stroke in strokes {
        let at = |p: &Pt| (x + p.x * w, y + p.y * h);
        let Some(first) = stroke.first().map(at) else { continue };
        let _ = write!(d, "M{} {}", first.0, first.1);
        if stroke.len() < 3 {
            let last = stroke.last().map_or(first, at);
            // A dot still needs some length to show.
            let _ = write!(d, "L{} {}", last.0 + 0.01, last.1);
            continue;
        }
        for pair in stroke[1..].windows(2) {
            let (p, q) = (at(&pair[0]), at(&pair[1]));
            let _ = write!(d, "Q{} {} {} {}", p.0, p.1, (p.0 + q.0) / 2., (p.1 + q.1) / 2.);
        }
        let last = at(&stroke[stroke.len() - 1]);
        let _ = write!(d, "L{} {}", last.0, last.1);
    }
    if d.is_empty() { String::new() } else { format!("<path d=\"{d}\" {style}/>") }
}

fn wrap(body: &str, page: (f32, f32)) -> String {
    format!("<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{0}\" height=\"{1}\" viewBox=\"0 0 {0} {1}\">{body}</svg>", page.0, page.1)
}

/// The mark as PDF drawing commands, in page units from the top left.
pub fn mark_pdf(mark: &Mark, page: (f32, f32)) -> Result<Vec<u8>> {
    svg_pdf(&mark_svg(mark, page), page)
}

pub fn svg_pdf(body: &str, page: (f32, f32)) -> Result<Vec<u8>> {
    if body.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = String::new();
    group_pdf(tree(&wrap(body, page))?.root(), &mut out);
    Ok(out.into_bytes())
}

fn group_pdf(group: &usvg::Group, out: &mut String) {
    use tiny_skia::PathSegment::{Close, CubicTo, LineTo, MoveTo, QuadTo};
    for node in group.children() {
        match node {
            usvg::Node::Group(group) => group_pdf(group, out),
            usvg::Node::Text(text) => group_pdf(text.flattened(), out),
            usvg::Node::Image(_) => {}
            usvg::Node::Path(path) => {
                let t = path.abs_transform();
                let _ = write!(out, "q {} {} {} {} {} {} cm ", t.sx, t.ky, t.kx, t.sy, t.tx, t.ty);
                let color = |paint: &usvg::Paint| match paint {
                    usvg::Paint::Color(c) => format!("{:.3} {:.3} {:.3}", f32::from(c.red) / 255., f32::from(c.green) / 255., f32::from(c.blue) / 255.),
                    _ => "0 0 0".into(),
                };
                if let Some(fill) = path.fill() {
                    let _ = write!(out, "{} rg ", color(fill.paint()));
                }
                if let Some(stroke) = path.stroke() {
                    let _ = write!(out, "{} RG {} w 1 J 1 j ", color(stroke.paint()), stroke.width().get());
                }
                let mut at = (0., 0.);
                for segment in path.data().segments() {
                    let _ = match segment {
                        MoveTo(p) => {
                            at = (p.x, p.y);
                            write!(out, "{:.4} {:.4} m ", p.x, p.y)
                        }
                        LineTo(p) => {
                            at = (p.x, p.y);
                            write!(out, "{:.4} {:.4} l ", p.x, p.y)
                        }
                        QuadTo(c, p) => {
                            let third = |from: f32, to: f32| from + (to - from) * 2. / 3.;
                            let line = write!(out, "{:.4} {:.4} {:.4} {:.4} {:.4} {:.4} c ", third(at.0, c.x), third(at.1, c.y), third(p.x, c.x), third(p.y, c.y), p.x, p.y);
                            at = (p.x, p.y);
                            line
                        }
                        CubicTo(c, d, p) => {
                            at = (p.x, p.y);
                            write!(out, "{:.4} {:.4} {:.4} {:.4} {:.4} {:.4} c ", c.x, c.y, d.x, d.y, p.x, p.y)
                        }
                        Close => write!(out, "h "),
                    };
                }
                let even = path.fill().is_some_and(|fill| fill.rule() == usvg::FillRule::EvenOdd);
                out.push_str(match (path.fill().is_some(), path.stroke().is_some()) {
                    (true, true) => if even { "B*" } else { "B" },
                    (true, false) => if even { "f*" } else { "f" },
                    (false, true) => "S",
                    (false, false) => "n",
                });
                out.push_str(" Q\n");
            }
        }
    }
}

/// Averages of the pixels under a cover, one per block.
struct Blocks {
    across: usize,
    down: usize,
    colors: Vec<[f32; 3]>,
}

impl Blocks {
    fn read(base: &RgbaImage, area: Area, page: (f32, f32), coarse: f32, seed: u64) -> Self {
        let (w, h) = (area.w() * page.0, area.h() * page.1);
        // Never finer than a share of the whole picture, so tall areas over small text stay unreadable.
        let side = (w.min(h) / coarse).max(page.0.min(page.1) / (coarse * 22.)).max(0.001);
        let (across, down) = ((w / side).round().clamp(1., 400.) as usize, (h / side).round().clamp(1., 400.) as usize);
        let mut sums = vec![[0f64; 4]; across * down];
        let (bw, bh) = (base.width() as f32, base.height() as f32);
        let span = |from: f32, to: f32, size: f32| {
            let first = (from * size).floor().clamp(0., size - 1.) as u32;
            (first, ((to * size).ceil() as u32).clamp(first + 1, size as u32))
        };
        let ((x0, x1), (y0, y1)) = (span(area.x0, area.x1, bw), span(area.y0, area.y1, bh));
        for y in y0..y1 {
            let row = ((((y as f32 + 0.5) / bh - area.y0) / area.h() * down as f32).max(0.) as usize).min(down - 1);
            for x in x0..x1 {
                let column = ((((x as f32 + 0.5) / bw - area.x0) / area.w() * across as f32).max(0.) as usize).min(across - 1);
                let sum = &mut sums[row * across + column];
                let Rgba([r, g, b, a]) = *base.get_pixel(x, y);
                let a = f64::from(a) + 0.01;
                for (total, value) in sum.iter_mut().zip([r, g, b]) {
                    *total += f64::from(value) * a;
                }
                sum[3] += a;
            }
        }
        let mut random = StdRng::seed_from_u64(seed);
        let colors = sums
            .into_iter()
            .map(|[r, g, b, n]| {
                let shift = random.random_range(-9f32..9.);
                [r, g, b].map(|v| if n > 0. { ((v / n) as f32 + shift).clamp(0., 255.) } else { 128. })
            })
            .collect();
        Self { across, down, colors }
    }

    fn at(&self, column: isize, row: isize) -> [f32; 3] {
        let (column, row) = (column.clamp(0, self.across as isize - 1), row.clamp(0, self.down as isize - 1));
        self.colors[row as usize * self.across + column as usize]
    }

    /// The color at a place in the area, from 0 to 1.
    fn sample(&self, x: f32, y: f32, smooth: bool) -> [f32; 3] {
        let (x, y) = (x * self.across as f32, y * self.down as f32);
        if !smooth {
            return self.at(x as isize, y as isize);
        }
        let weights = |v: f32| {
            let f = v - v.floor() - 0.5;
            [0.5 * (0.5 - f) * (0.5 - f), 0.75 - f * f, 0.5 * (0.5 + f) * (0.5 + f)]
        };
        let (wx, wy) = (weights(x), weights(y));
        let mut out = [0.; 3];
        for (j, wy) in wy.iter().enumerate() {
            for (i, wx) in wx.iter().enumerate() {
                let color = self.at(x.floor() as isize + i as isize - 1, y.floor() as isize + j as isize - 1);
                for (total, value) in out.iter_mut().zip(color) {
                    *total += value * wx * wy;
                }
            }
        }
        out
    }
}

/// The pixels an area touches, rounded outwards so no edge stays readable.
pub fn pixels(area: Area, w: u32, h: u32) -> (u32, u32, u32, u32) {
    let low = |v: f32, size: u32| (v * size as f32 - 0.001).floor().clamp(0., size as f32) as u32;
    let high = |v: f32, size: u32| (v * size as f32 + 0.001).ceil().clamp(0., size as f32) as u32;
    (low(area.x0, w), low(area.y0, h), high(area.x1, w), high(area.y1, h))
}

/// Draws the marks on a clear picture of this size. `base` is the picture below, at any resolution.
pub fn overlay<'a>(marks: impl Iterator<Item = &'a Mark> + Clone, page: (f32, f32), base: Option<&RgbaImage>, w: u32, h: u32) -> Result<RgbaImage> {
    let mut pixmap = Pixmap::new(w.max(1), h.max(1)).context("this picture is too large")?;
    let mut put = |area: Area, color: &dyn Fn(f32, f32) -> [f32; 3]| {
        let (x0, y0, x1, y1) = pixels(area, w, h);
        let data = pixmap.data_mut();
        for y in y0..y1 {
            for x in x0..x1 {
                let inside = |v: u32, size: u32, from: f32, span: f32| (((v as f32 + 0.5) / size as f32 - from) / span).clamp(0., 0.9999);
                let [r, g, b] = color(inside(x, w, area.x0, area.w()), inside(y, h, area.y0, area.h())).map(|v| v.round() as u8);
                let at = ((y * w + x) * 4) as usize;
                data[at..at + 4].copy_from_slice(&[r, g, b, 255]);
            }
        }
    };
    let mut body = String::new();
    for mark in marks.clone() {
        let area = mark.area();
        match &mark.shape {
            Shape::Cover { look: Cover::Black, .. } => put(area, &|_, _| [0.; 3]),
            Shape::Cover { look, coarse, seed } if area.w() > 0. && area.h() > 0. => {
                let blocks = Blocks::read(base.context("there is no picture to blur")?, area, page, *coarse, *seed);
                put(area, &|x, y| blocks.sample(x, y, *look == Cover::Blur));
            }
            // Clears the old answer that is part of the page picture.
            Shape::Field(field) if field.changed() && area.w() > 0. && area.h() > 0. => {
                if let Some(base) = base {
                    let (bw, bh) = (base.width(), base.height());
                    put(area, &|x, y| {
                        let at = |v: f32, from: f32, span: f32, size: u32| (((from + v * span) * size as f32).max(0.) as u32).min(size - 1);
                        let Rgba([r, g, b, _]) = *base.get_pixel(at(x, area.x0, area.w(), bw), at(y, area.y0, area.h(), bh));
                        [r, g, b].map(f32::from)
                    });
                }
            }
            _ => {}
        }
    }
    let scale = Transform::from_scale(w as f32 / page.0, h as f32 / page.1);
    let flush = |body: &mut String, pixmap: &mut Pixmap| -> Result<()> {
        if !body.is_empty() {
            resvg::render(&tree(&wrap(body, page))?, scale, &mut pixmap.as_mut());
            body.clear();
        }
        Ok(())
    };
    for mark in marks {
        if let Shape::Picture(picture) = &mark.shape {
            flush(&mut body, &mut pixmap)?;
            let area = mark.area();
            let (pw, ph) = picture.dimensions();
            let fit = Transform::from_row(area.w() * w as f32 / pw as f32, 0., 0., area.h() * h as f32 / ph as f32, area.x0 * w as f32, area.y0 * h as f32);
            let paint = tiny_skia::PixmapPaint { quality: tiny_skia::FilterQuality::Bilinear, ..Default::default() };
            pixmap.draw_pixmap(0, 0, to_pixmap(picture)?.as_ref(), &paint, fit, None);
        } else {
            body.push_str(&mark_svg(mark, page));
        }
    }
    flush(&mut body, &mut pixmap)?;
    Ok(from_pixmap(pixmap))
}

fn to_pixmap(image: &RgbaImage) -> Result<Pixmap> {
    let mut data = image.as_raw().clone();
    for p in data.as_chunks_mut::<4>().0 {
        let a = u16::from(p[3]);
        for v in &mut p[..3] {
            *v = ((u16::from(*v) * a + 127) / 255) as u8;
        }
    }
    let size = tiny_skia::IntSize::from_wh(image.width(), image.height()).context("this picture is empty")?;
    Pixmap::from_vec(data, size).context("this picture is too large")
}

fn from_pixmap(pixmap: Pixmap) -> RgbaImage {
    let (w, h) = (pixmap.width(), pixmap.height());
    let mut data = pixmap.take();
    for p in data.as_chunks_mut::<4>().0 {
        let a = u16::from(p[3]);
        if a > 0 && a < 255 {
            for v in &mut p[..3] {
                *v = ((u16::from(*v) * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
    RgbaImage::from_raw(w, h, data).expect("four bytes per pixel")
}

/// Text on a clear picture as large as the text, for stamping on photos, pages and video.
pub fn text_picture(text: &str, size: f32, color: Rgb) -> Result<RgbaImage> {
    let (w, h) = measure(text, Face::Sans, size);
    // Letters such as f and j reach past their own width.
    let (w, h) = (w + size * 0.2, h + size * 0.1);
    let mut pixmap = Pixmap::new(w.ceil().max(1.) as u32, h.ceil().max(1.) as u32).context("this text is too large")?;
    resvg::render(&tree(&wrap(&lines_svg(text, Face::Sans, size, size * 0.1, 0., color), (w, h)))?, Transform::identity(), &mut pixmap.as_mut());
    Ok(from_pixmap(pixmap))
}

/// Resizes without letting the color of clear pixels bleed into the edges.
pub fn resize(image: &RgbaImage, w: u32, h: u32) -> RgbaImage {
    let mut soft = image.clone();
    for p in soft.pixels_mut() {
        let a = f32::from(p.0[3]) / 255.;
        p.0[..3].iter_mut().for_each(|v| *v = (f32::from(*v) * a).round() as u8);
    }
    let mut soft = image::imageops::resize(&soft, w, h, image::imageops::FilterType::CatmullRom);
    for p in soft.pixels_mut().filter(|p| p.0[3] > 0) {
        let a = f32::from(p.0[3]) / 255.;
        p.0[..3].iter_mut().for_each(|v| *v = (f32::from(*v) / a).round().min(255.) as u8);
    }
    soft
}

pub fn fade(image: &mut RgbaImage, opacity: f32) {
    for p in image.pixels_mut() {
        p.0[3] = (f32::from(p.0[3]) * opacity).round() as u8;
    }
}

/// Name, two colors and the direction of each background.
pub const BACKGROUNDS: &[(&str, Rgb, Rgb)] = &[
    ("Soft Light", [244, 246, 251], [214, 222, 238]),
    ("Graphite", [72, 76, 88], [24, 25, 31]),
    ("Blue", [66, 153, 255], [24, 84, 214]),
    ("Dusk", [255, 138, 120], [106, 76, 212]),
    ("Peach", [255, 214, 165], [255, 138, 128]),
    ("Mint", [176, 243, 214], [58, 180, 176]),
    ("Grape", [196, 142, 255], [88, 56, 208]),
    ("Sea", [84, 214, 226], [30, 88, 190]),
];

#[derive(Clone, PartialEq)]
pub enum Backdrop {
    Gradient(usize),
    Solid(Rgb),
    Picture(PathBuf),
    Clear,
}

#[derive(Clone, PartialEq)]
pub struct Framing {
    pub backdrop: Backdrop,
    /// Shares of the picture's longer side.
    pub padding: f32,
    pub radius: f32,
    pub shadow: f32,
    /// Width over height. `None` follows the picture.
    pub aspect: Option<f32>,
}

impl Framing {
    /// The size of the result and where the picture sits in it.
    pub fn layout(&self, w: u32, h: u32) -> (u32, u32, i32, i32) {
        let pad = self.padding * w.max(h) as f32;
        let (mut fw, mut fh) = (w as f32 + pad * 2., h as f32 + pad * 2.);
        if let Some(aspect) = self.aspect {
            if fw / fh < aspect { fw = fh * aspect } else { fh = fw / aspect }
        }
        let (fw, fh) = (fw.round() as u32, fh.round() as u32);
        (fw, fh, ((fw - w) / 2) as i32, ((fh - h) / 2) as i32)
    }
}

/// Puts a picture on a background. `behind` is the picture for [`Backdrop::Picture`].
pub fn beautify(base: &RgbaImage, framing: &Framing, behind: Option<&RgbaImage>) -> Result<RgbaImage> {
    let (w, h) = base.dimensions();
    let (fw, fh, x, y) = framing.layout(w, h);
    if u64::from(fw) * u64::from(fh) > 400_000_000 {
        bail!("The result would be too large. Use less padding or another shape");
    }
    let side = w.max(h) as f32;
    let radius = (framing.radius * side).min(w.min(h) as f32 / 2.);
    let mut pixmap = Pixmap::new(fw, fh).context("this picture is too large")?;
    let mut body = String::new();
    match &framing.backdrop {
        Backdrop::Gradient(ix) => {
            let (_, from, to) = BACKGROUNDS[*ix];
            let _ = write!(
                body,
                "<defs><linearGradient id=\"g\" x1=\"0\" y1=\"0\" x2=\"1\" y2=\"1\"><stop offset=\"0\" stop-color=\"{}\"/><stop offset=\"1\" stop-color=\"{}\"/></linearGradient></defs><rect width=\"{fw}\" height=\"{fh}\" fill=\"url(#g)\"/>",
                hex(from),
                hex(to)
            );
        }
        Backdrop::Solid(color) => {
            let _ = write!(body, "<rect width=\"{fw}\" height=\"{fh}\" fill=\"{}\"/>", hex(*color));
        }
        Backdrop::Picture(_) => {
            let behind = behind.context("Choose a background picture")?;
            let scale = (fw as f32 / behind.width() as f32).max(fh as f32 / behind.height() as f32);
            let fit = Transform::from_row(scale, 0., 0., scale, (fw as f32 - behind.width() as f32 * scale) / 2., (fh as f32 - behind.height() as f32 * scale) / 2.);
            let paint = tiny_skia::PixmapPaint { quality: tiny_skia::FilterQuality::Bicubic, ..Default::default() };
            pixmap.draw_pixmap(0, 0, to_pixmap(behind)?.as_ref(), &paint, fit, None);
        }
        Backdrop::Clear => {}
    }
    if framing.shadow > 0. {
        let blur = side * 0.028;
        let _ = write!(
            body,
            "<filter id=\"s\" filterUnits=\"userSpaceOnUse\" x=\"0\" y=\"0\" width=\"{fw}\" height=\"{fh}\"><feGaussianBlur stdDeviation=\"{blur}\"/></filter><rect x=\"{x}\" y=\"{}\" width=\"{w}\" height=\"{h}\" rx=\"{radius}\" fill=\"black\" fill-opacity=\"{}\" filter=\"url(#s)\"/>",
            y as f32 + side * 0.018,
            framing.shadow
        );
    }
    if !body.is_empty() {
        resvg::render(&tree(&wrap(&body, (fw as f32, fh as f32)))?, Transform::identity(), &mut pixmap.as_mut());
    }
    if radius < 0.5 {
        pixmap.draw_pixmap(x, y, to_pixmap(base)?.as_ref(), &tiny_skia::PixmapPaint::default(), Transform::identity(), None);
    } else {
        let source = to_pixmap(base)?;
        let paint = tiny_skia::Paint {
            shader: tiny_skia::Pattern::new(source.as_ref(), tiny_skia::SpreadMode::Pad, tiny_skia::FilterQuality::Nearest, 1., Transform::from_translate(x as f32, y as f32)),
            anti_alias: true,
            ..Default::default()
        };
        let path = rounded(x as f32, y as f32, w as f32, h as f32, radius).context("this picture is empty")?;
        pixmap.fill_path(&path, &paint, tiny_skia::FillRule::Winding, Transform::identity(), None);
    }
    Ok(from_pixmap(pixmap))
}

fn rounded(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<tiny_skia::Path> {
    let k = r * 0.4477;
    let (x1, y1) = (x + w, y + h);
    let mut path = tiny_skia::PathBuilder::new();
    path.move_to(x + r, y);
    path.line_to(x1 - r, y);
    path.cubic_to(x1 - k, y, x1, y + k, x1, y + r);
    path.line_to(x1, y1 - r);
    path.cubic_to(x1, y1 - k, x1 - k, y1, x1 - r, y1);
    path.line_to(x + r, y1);
    path.cubic_to(x + k, y1, x, y1 - k, x, y1 - r);
    path.line_to(x, y + r);
    path.cubic_to(x, y + k, x + k, y, x + r, y);
    path.close();
    path.finish()
}

pub fn read_png(path: &Path) -> Result<RgbaImage> {
    let mut reader = image::ImageReader::open(path)?.with_guessed_format()?;
    reader.no_limits();
    Ok(reader.decode().context("could not read the picture")?.into_rgba8())
}

pub fn png(image: &RgbaImage) -> Result<Vec<u8>> {
    let mut out = std::io::Cursor::new(Vec::new());
    image.write_to(&mut out, image::ImageFormat::Png)?;
    Ok(out.into_inner())
}

/// Starts a command on the first picture in the file, upright and in screen colors.
pub fn magick_read(job: &Job, input: &Path) -> Result<Command> {
    let mut first = input.as_os_str().to_owned();
    first.push("[0]");
    let space = job.exec(Command::new("magick").arg("identify").args(["-ping", "-format", "%[colorspace]\n"]).arg(&first))?;
    let mut cmd = Command::new("magick");
    cmd.arg(&first).arg("-auto-orient");
    if space.trim() != "sRGB" {
        // The old profile describes colors the picture no longer has.
        cmd.args(["-colorspace", "sRGB", "-type", "TrueColorAlpha", "+profile", "icc,icm"]);
    }
    Ok(cmd)
}

/// The picture's pixels, no longer than `limit` on a side, and its full size.
pub fn load_picture(job: &Job, input: &Path, limit: Option<u32>) -> Result<(RgbaImage, (u32, u32))> {
    let out = job.work("picture.png");
    let mut cmd = magick_read(job, input)?;
    cmd.args(["-print", "%w %h\n"]);
    if let Some(limit) = limit {
        cmd.args(["-resize", &format!("{limit}x{limit}>")]);
    }
    let size = job.exec(cmd.args(["-depth", "8", "-define", "png:compression-level=1"]).arg(format!("PNG32:{}", out.display())))?;
    let (w, h) = size.trim().split_once(' ').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?))).ok_or_else(|| anyhow!("could not read the image size"))?;
    let image = read_png(&out)?;
    let _ = std::fs::remove_file(out);
    Ok((image, (w, h)))
}

/// Saves the input with marks on it in the format of `ext`, at full size and without metadata.
/// Metadata can hold a small copy of the picture from before anything was covered.
pub fn save_marked(job: &Job, input: &Path, marks: &[Mark], page: (f32, f32), ext: &str) -> Result<PathBuf> {
    let (base, (w, h)) = load_picture(job, input, None)?;
    let over = job.work("over.png");
    std::fs::write(&over, png(&overlay(marks.iter(), page, Some(&base), w, h)?)?)?;
    drop(base);
    let mut cmd = magick_read(job, input)?;
    cmd.arg(&over).arg("-composite");
    strip(&mut cmd);
    save_as(job, cmd, ext)
}

/// Finishes a command by writing `out.ext`.
pub fn save_as(job: &Job, mut cmd: Command, ext: &str) -> Result<PathBuf> {
    match ext {
        "jpg" | "jpeg" => drop(cmd.args(["-background", "white", "-alpha", "remove", "-alpha", "off", "-quality", "93"])),
        "png" => drop(cmd.args(["-define", "png:compression-level=7"])),
        _ => drop(cmd.args(["-quality", "92"])),
    }
    let out = job.work(&format!("out.{ext}"));
    job.exec(cmd.arg(&out))?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cover(look: Cover) -> Mark {
        Mark { id: 1, page: 0, shape: Shape::Cover { look, coarse: 3., seed: 7 }, a: pt(0.25, 0.25), b: pt(0.75, 0.5), color: [0; 3], width: 1., size: 1., text: String::new() }
    }

    #[test]
    fn covers_leave_no_detail() {
        // Fine stripes stand in for text.
        let base = RgbaImage::from_fn(400, 400, |x, _| if x / 3 % 2 == 0 { Rgba([255; 4]) } else { Rgba([0, 0, 0, 255]) });
        for look in [Cover::Blur, Cover::Pixelate, Cover::Black] {
            let out = overlay([cover(look)].iter(), (400., 400.), Some(&base), 400, 400).unwrap();
            let values: Vec<u8> = (100..300).flat_map(|x| (100..200).map(move |y| (x, y))).map(|(x, y)| out.get_pixel(x, y)).map(|p| {
                assert_eq!(p.0[3], 255, "{look:?} must be solid");
                p.0[0]
            }).collect();
            let (low, high) = (values.iter().min().unwrap(), values.iter().max().unwrap());
            assert!(high - low < 45, "{look:?} still shows the stripes: {low} to {high}");
            assert_eq!(out.get_pixel(50, 50).0[3], 0, "{look:?} spills over");
        }
    }
}
