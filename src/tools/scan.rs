//! Scan Document: finds the sheet of paper in a photo, straightens it and cleans it up.

use std::f32::consts::{FRAC_1_SQRT_2, SQRT_2};
use std::process::Command;

use anyhow::{Result, bail};

use super::docs::{LANGUAGE_NOTE, check_language, unite};
use super::images::IMAGES;
use super::name_or;
use super::vision::{Photo, fill_rows};
use crate::format;
use crate::jobs::{BatchSpec, Hero, Job, Output, combined};
use crate::options::{Group, Opt};

type Point = [f32; 2];
/// Four corners, clockwise from the top left.
type Quad = [Point; 4];

fn sub(a: Point, b: Point) -> Point {
    [a[0] - b[0], a[1] - b[1]]
}

fn cross(a: Point, b: Point) -> f32 {
    a[0] * b[1] - a[1] * b[0]
}

fn length(a: Point) -> f32 {
    a[0].hypot(a[1])
}

/// Where the line through `a` and `b` meets the line through `c` and `d`.
fn meet(a: Point, b: Point, c: Point, d: Point) -> Option<Point> {
    let (r, s) = (sub(b, a), sub(d, c));
    let turn = cross(r, s);
    if turn.abs() < 1e-3 * length(r) * length(s) {
        return None;
    }
    let t = cross(sub(c, a), s) / turn;
    Some([a[0] + r[0] * t, a[1] + r[1] * t])
}

fn area(points: &[Point]) -> f32 {
    (0..points.len()).map(|i| cross(points[i], points[(i + 1) % points.len()])).sum::<f32>().abs() / 2.
}

/// A small gray or single color copy of the photo.
#[derive(Clone)]
struct Plane {
    width: usize,
    height: usize,
    data: Vec<f32>,
}

impl Plane {
    fn at(&self, x: f32, y: f32) -> f32 {
        let x = (x.max(0.) as usize).min(self.width - 1);
        let y = (y.max(0.) as usize).min(self.height - 1);
        self.data[y * self.width + x]
    }

    /// The most extreme value around each pixel, along rows and then columns.
    fn spread(&self, radius: usize, pick: fn(f32, f32) -> f32) -> Self {
        let (w, h) = (self.width, self.height);
        let mut rows = self.data.clone();
        fill_rows(&mut rows, w, |y, row| {
            let line = &self.data[y * w..(y + 1) * w];
            for (x, out) in row.iter_mut().enumerate() {
                *out = line[x.saturating_sub(radius)..(x + radius + 1).min(w)].iter().copied().fold(line[x], pick);
            }
        });
        let mut data = rows.clone();
        fill_rows(&mut data, w, |y, row| {
            for (x, out) in row.iter_mut().enumerate() {
                for other in y.saturating_sub(radius)..(y + radius + 1).min(h) {
                    *out = pick(*out, rows[other * w + x]);
                }
            }
        });
        Self { data, ..*self }
    }

    /// How much the values change around each pixel.
    fn slopes(&self) -> Self {
        let mut data = self.data.clone();
        fill_rows(&mut data, self.width, |y, row| {
            for (x, out) in row.iter_mut().enumerate() {
                let (x, y) = (x as f32, y as f32);
                *out = (self.at(x + 1., y) - self.at(x - 1., y)).hypot(self.at(x, y + 1.) - self.at(x, y - 1.));
            }
        });
        Self { data, ..*self }
    }

    /// Removes dark things thinner than twice the radius, such as writing.
    fn without_ink(&self, radius: usize) -> Self {
        self.spread(radius, f32::max).spread(radius, f32::min)
    }

    fn blurred(&self, radius: usize) -> Self {
        let (w, h) = (self.width, self.height);
        let mean = |values: &mut dyn Iterator<Item = f32>| {
            let (mut sum, mut count) = (0., 0.);
            for v in values {
                sum += v;
                count += 1.;
            }
            sum / count
        };
        let mut rows = self.data.clone();
        fill_rows(&mut rows, w, |y, row| {
            let line = &self.data[y * w..(y + 1) * w];
            for (x, out) in row.iter_mut().enumerate() {
                *out = mean(&mut line[x.saturating_sub(radius)..(x + radius + 1).min(w)].iter().copied());
            }
        });
        let mut data = rows.clone();
        fill_rows(&mut data, w, |y, row| {
            for (x, out) in row.iter_mut().enumerate() {
                *out = mean(&mut (y.saturating_sub(radius)..(y + radius + 1).min(h)).map(|other| rows[other * w + x]));
            }
        });
        Self { data, ..*self }
    }

    fn smooth(&self, x: f32, y: f32) -> f32 {
        let x = x.clamp(0., (self.width - 1) as f32);
        let y = y.clamp(0., (self.height - 1) as f32);
        let (x0, y0, fx, fy) = (x.floor(), y.floor(), x.fract(), y.fract());
        (self.at(x0, y0) * (1. - fx) + self.at(x0 + 1., y0) * fx) * (1. - fy) + (self.at(x0, y0 + 1.) * (1. - fx) + self.at(x0 + 1., y0 + 1.) * fx) * fy
    }
}

/// Copies of the photo at most `side` long, one for each way of turning a color into one value.
fn planes<const N: usize>(photo: &Photo, side: usize, value: fn([f32; 3]) -> [f32; N]) -> [Plane; N] {
    let scale = (side as f32 / photo.width.max(photo.height) as f32).min(1.);
    let width = ((photo.width as f32 * scale).round() as usize).max(1);
    let height = ((photo.height as f32 * scale).round() as usize).max(1);
    let (sx, sy) = (photo.width as f32 / width as f32, photo.height as f32 / height as f32);
    let mut colors = vec![[0f32; N]; width * height];
    fill_rows(&mut colors, width, |y, row| {
        for (x, out) in row.iter_mut().enumerate() {
            let (x, y) = (x as f32 * sx, y as f32 * sy);
            *out = value(photo.average(x, y, x + sx, y + sy));
        }
    });
    std::array::from_fn(|n| Plane { width, height, data: colors.iter().map(|color| color[n]).collect() })
}

fn luma([r, g, b]: [f32; 3]) -> f32 {
    r * 0.299 + g * 0.587 + b * 0.114
}

/// The outline of every large connected part of `inside`, as a convex hull.
fn blobs(inside: &[bool], width: usize, height: usize) -> Vec<Vec<Point>> {
    let mut seen = vec![false; inside.len()];
    let mut out = Vec::new();
    for start in 0..inside.len() {
        if !inside[start] || seen[start] {
            continue;
        }
        let mut stack = vec![start];
        let mut count = 0;
        // Only the ends of each row can be on the hull.
        let mut ends: std::collections::BTreeMap<usize, (usize, usize)> = Default::default();
        seen[start] = true;
        while let Some(i) = stack.pop() {
            count += 1;
            let (x, y) = (i % width, i / width);
            let end = ends.entry(y).or_insert((x, x));
            *end = (end.0.min(x), end.1.max(x));
            let mut visit = |next: usize| {
                if inside[next] && !seen[next] {
                    seen[next] = true;
                    stack.push(next);
                }
            };
            if x > 0 {
                visit(i - 1);
            }
            if x + 1 < width {
                visit(i + 1);
            }
            if y > 0 {
                visit(i - width);
            }
            if y + 1 < height {
                visit(i + width);
            }
        }
        if count * 12 < inside.len() {
            continue;
        }
        let mut points: Vec<Point> = Vec::new();
        for (y, (from, to)) in ends {
            let (y, from, to) = (y as f32, from as f32, to as f32 + 1.);
            points.extend([[from, y], [from, y + 1.], [to, y], [to, y + 1.]]);
        }
        points.sort_by(|a, b| a[0].total_cmp(&b[0]).then(a[1].total_cmp(&b[1])));
        let half = |points: &mut dyn Iterator<Item = Point>| {
            let mut hull: Vec<Point> = Vec::new();
            for p in points {
                while let [.., a, b] = hull[..] {
                    if cross(sub(b, a), sub(p, b)) > 0. {
                        break;
                    }
                    hull.pop();
                }
                hull.push(p);
            }
            hull.pop();
            hull
        };
        let mut hull = half(&mut points.iter().copied());
        hull.extend(half(&mut points.iter().rev().copied()));
        // How much of its hull the part fills tells paper from odd shapes.
        if count as f32 > area(&hull) * 0.8 {
            out.push(hull);
        }
    }
    out
}

/// Drops the sides that matter least until four are left, letting their neighbors meet.
fn to_quad(mut hull: Vec<Point>) -> Option<Quad> {
    while hull.len() > 4 {
        let n = hull.len();
        let (i, corner, _) = (0..n)
            .filter_map(|i| {
                let [a, b, c, d] = std::array::from_fn(|k| hull[(i + k) % n]);
                let corner = meet(a, b, c, d)?;
                // The lines have to meet outside, past the side that goes away.
                (cross(sub(c, b), sub(corner, b)) <= 0.).then(|| (i, corner, area(&[b, corner, c])))
            })
            .min_by(|a, b| a.2.total_cmp(&b.2))?;
        hull[(i + 1) % n] = corner;
        hull.remove((i + 2) % n);
    }
    let quad: Quad = hull.try_into().ok()?;
    let first = (0..4).min_by(|a, b| (quad[*a][0] + quad[*a][1]).total_cmp(&(quad[*b][0] + quad[*b][1])))?;
    Some(std::array::from_fn(|i| quad[(first + i) % 4]))
}

/// How clearly the sides stand out from what is around them, from 0 to 1, or nothing for shapes
/// that can't be a page.
fn score(quad: &Quad, plane: &Plane) -> Option<f32> {
    let (w, h) = (plane.width as f32, plane.height as f32);
    let share = area(quad) / (w * h);
    if !(0.1..0.985).contains(&share) || quad.iter().any(|p| p[0] < -w * 0.1 || p[0] > w * 1.1 || p[1] < -h * 0.1 || p[1] > h * 1.1) {
        return None;
    }
    let mut total = 0.;
    let mut open = 0;
    for i in 0..4 {
        let (a, b, before) = (quad[i], quad[(i + 1) % 4], quad[(i + 3) % 4]);
        let (side, back) = (sub(b, a), sub(before, a));
        let sine = cross(side, back) / (length(side) * length(back)).max(1e-6);
        if !(0.55..).contains(&sine) {
            return None;
        }
        let normal = [-side[1] / length(side), side[0] / length(side)];
        let (mut lighter, mut darker) = (0, 0);
        let mut checked = 0;
        for k in 1..40 {
            let t = k as f32 / 40.;
            let p = [a[0] + side[0] * t, a[1] + side[1] * t];
            let (inner, outer) = ([p[0] + normal[0] * 3., p[1] + normal[1] * 3.], [p[0] - normal[0] * 3., p[1] - normal[1] * 3.]);
            if outer[0] < 0. || outer[1] < 0. || outer[0] >= w || outer[1] >= h {
                continue;
            }
            checked += 1;
            match plane.at(inner[0], inner[1]) - plane.at(outer[0], outer[1]) {
                9.0.. => lighter += 1,
                ..=-9.0 => darker += 1,
                _ => {}
            }
        }
        // A side on the border of the photo means that the page runs out of it.
        if checked < 20 {
            open += 1;
            total += 0.6;
        } else {
            // Paper is nearly always the lighter of the two.
            let part = f32::max(lighter as f32, darker as f32 * 0.85) / checked as f32;
            if part < 0.6 {
                return None;
            }
            total += part;
        }
    }
    (open == 0 || share > if open == 1 { 0.2 } else { 0.35 }).then_some(total / 4. + share * 0.15)
}

/// Moves each side onto the strongest nearby edge in a larger copy.
fn sharpen(quad: &Quad, plane: &Plane) -> Quad {
    let reach = 7;
    let lines: Vec<(Point, Point)> = (0..4)
        .map(|i| {
            let (a, b) = (quad[i], quad[(i + 1) % 4]);
            let side = sub(b, a);
            let normal = [-side[1] / length(side), side[0] / length(side)];
            let mut offsets: Vec<(f32, f32)> = Vec::new();
            for k in 4..=76 {
                let t = k as f32 / 80.;
                let p = [a[0] + side[0] * t, a[1] + side[1] * t];
                let value = |d: f32| plane.smooth(p[0] + normal[0] * d, p[1] + normal[1] * d);
                let best = (-reach..=reach).map(|d| (d as f32, (value(d as f32 + 1.5) - value(d as f32 - 1.5)).abs())).max_by(|a, b| a.1.total_cmp(&b.1));
                if let Some((d, step)) = best
                    && step > 10.
                {
                    offsets.push((t, d));
                }
            }
            if offsets.len() < 20 {
                return (a, b);
            }
            // The line that most of the found points agree on.
            let mut best = (0, 0., 0.);
            for (i, one) in offsets.iter().enumerate() {
                for two in offsets[i + 1..].iter().filter(|two| two.0 - one.0 > 0.3) {
                    let slope = (two.1 - one.1) / (two.0 - one.0);
                    let base = one.1 - slope * one.0;
                    let count = offsets.iter().filter(|o| (o.1 - base - slope * o.0).abs() <= 1.).count();
                    if count > best.0 {
                        best = (count, base, slope);
                    }
                }
            }
            if best.0 < offsets.len() / 3 {
                return (a, b);
            }
            let (from, to) = (best.1, best.1 + best.2);
            ([a[0] + normal[0] * from, a[1] + normal[1] * from], [b[0] + normal[0] * to, b[1] + normal[1] * to])
        })
        .collect();
    std::array::from_fn(|i| {
        let (before, after) = (lines[(i + 3) % 4], lines[i]);
        meet(before.0, before.1, after.0, after.1).filter(|p| length(sub(*p, quad[i])) < 30.).unwrap_or(quad[i])
    })
}

/// The corners of the page in the photo, or nothing when no page stands out.
fn find_page(photo: &Photo) -> Option<Quad> {
    // Paper is bright, and in most colored light its weakest color is still stronger than the table's.
    let views = planes(photo, 360, |color| [luma(color), color[0].min(color[1]).min(color[2]), color[2]]);
    let mut best: Option<(f32, Quad)> = None;
    for view in &views {
        for radius in [3, 8] {
            let clean = view.without_ink(radius);
            let mut sorted = clean.data.clone();
            sorted.sort_by(f32::total_cmp);
            let (low, high) = (sorted[sorted.len() / 50], sorted[sorted.len() * 49 / 50]);
            let bright = (1..16).map(|step| {
                let level = low + (high - low) * step as f32 / 16.;
                clean.data.iter().map(|v| *v > level).collect::<Vec<bool>>()
            });
            // Areas without an edge in them, for a page in uneven light or on a white table.
            let slopes = clean.slopes();
            let even = [4., 7., 11., 16., 24.].iter().map(|most| slopes.data.iter().map(|v| v < most).collect::<Vec<bool>>());
            for inside in bright.chain(even) {
                for hull in blobs(&inside, clean.width, clean.height) {
                    let Some(quad) = to_quad(hull) else { continue };
                    if let Some(score) = score(&quad, &clean)
                        && best.is_none_or(|(most, _)| score > most)
                    {
                        best = Some((score, quad));
                    }
                }
            }
        }
    }
    let (_, quad) = best?;
    let [large] = planes(photo, 1200, |color| [luma(color)]);
    let grow = large.width as f32 / views[0].width as f32;
    let quad = sharpen(&quad.map(|p| p.map(|v| v * grow)), &large);
    let grow = photo.width as f32 / large.width as f32;
    Some(quad.map(|p| p.map(|v| v * grow)))
}

/// The matrix that takes the unit square to the four corners.
fn projection(quad: &Quad) -> [f32; 8] {
    let [a, b, c, d] = *quad;
    let (d1, d2) = (sub(b, c), sub(d, c));
    let s = [a[0] - b[0] + c[0] - d[0], a[1] - b[1] + c[1] - d[1]];
    let turn = cross(d1, d2);
    let (g, h) = (cross(s, d2) / turn, cross(d1, s) / turn);
    [b[0] - a[0] + g * b[0], d[0] - a[0] + h * d[0], a[0], b[1] - a[1] + g * b[1], d[1] - a[1] + h * d[1], a[1], g, h]
}

/// Height over width of the real page, worked out from its perspective.
fn proportion(quad: &Quad, photo: &Photo) -> f32 {
    // The first two columns of the projection are at a right angle and scaled by the page's sides,
    // which gives the focal length and then the sides.
    let center: Point = [photo.width as f32 / 2., photo.height as f32 / 2.];
    let scale = photo.width.max(photo.height) as f32;
    let m = projection(&quad.map(|p| [(p[0] - center[0]) / scale, (p[1] - center[1]) / scale]));
    let (across, down) = ([m[0], m[3], m[6]], [m[1], m[4], m[7]]);
    let bend = across[2] * down[2];
    let squared = -(across[0] * down[0] + across[1] * down[1]) / bend;
    // Seen straight from one side, the photo doesn't tell. Then it is taken for a phone's wide camera.
    let squared = if bend.abs() > 0.01 && (0.3..3.).contains(&squared) { squared } else { 0.55 };
    let real = |v: [f32; 3]| ((v[0] * v[0] + v[1] * v[1]) / squared + v[2] * v[2]).sqrt();
    let found = real(down) / real(across);
    // Nearly a common size means that size.
    let common = [SQRT_2, 1.2941, FRAC_1_SQRT_2, 1. / 1.2941].into_iter().find(|size| (found / size - 1.).abs() < 0.04);
    common.unwrap_or(found)
}

/// Copies the page out of the photo as a flat rectangle.
fn flatten(photo: &Photo, quad: &Quad) -> Photo {
    let side = |a: usize, b: usize| length(sub(quad[a], quad[b]));
    let ratio = proportion(quad, photo);
    let mut width = side(0, 1).max(side(3, 2)).max(side(0, 3).max(side(1, 2)) / ratio);
    width *= (3508. / (width * ratio.max(1.))).min(1.);
    let (width, height) = ((width.round() as usize).max(8), ((width * ratio).round() as usize).max(8));
    let m = projection(quad);
    let mut data = vec![255u8; width * height * 4];
    fill_rows(&mut data, width * 4, |y, row| {
        // Slightly inside, so no sliver of the table is left on the edges.
        let inset = |v: usize, size: usize| 0.004 + 0.992 * (v as f32 + 0.5) / size as f32;
        let v = inset(y, height);
        for (x, pixel) in row.chunks_mut(4).enumerate() {
            let u = inset(x, width);
            let depth = m[6] * u + m[7] * v + 1.;
            let color = photo.smooth((m[0] * u + m[1] * v + m[2]) / depth - 0.5, (m[3] * u + m[4] * v + m[5]) / depth - 0.5);
            for (out, value) in pixel.iter_mut().zip(color) {
                *out = value.round() as u8;
            }
        }
    });
    Photo { width, height, data }
}

#[derive(Clone, Copy, PartialEq)]
enum Look {
    Color,
    Gray,
    BlackWhite,
    Original,
}

/// Evens out shadows by dividing by the color of the paper around each spot.
fn clean(page: &mut Photo, look: Look) {
    if look == Look::Original {
        return;
    }
    let paper = planes(page, 300, |color| color).map(|plane| {
        let bright = plane.without_ink(9);
        // A dark picture is not a shadow, so it can only be lifted so far.
        let mut sorted = bright.data.clone();
        sorted.sort_by(f32::total_cmp);
        let least = sorted[sorted.len() * 3 / 4] * 0.4;
        let floor = Plane { data: bright.data.iter().map(|v| v.max(least).max(1.)).collect(), ..bright };
        floor.blurred(6)
    });
    let (sx, sy) = (paper[0].width as f32 / page.width as f32, paper[0].height as f32 / page.height as f32);
    fill_rows(&mut page.data, page.width * 4, |y, row| {
        for (x, pixel) in row.chunks_mut(4).enumerate() {
            let (u, v) = ((x as f32 + 0.5) * sx - 0.5, (y as f32 + 0.5) * sy - 0.5);
            let even: [f32; 3] = std::array::from_fn(|c| f32::from(pixel[c]) / paper[c].smooth(u, v));
            // Almost white becomes white, and ink becomes a bit darker.
            let curve = |v: f32| (((v - 0.12) / 0.80).clamp(0., 1.) * 255.).round() as u8;
            let gray = luma(even);
            match look {
                Look::Color => (0..3).for_each(|c| pixel[c] = curve(even[c])),
                Look::Gray => pixel[..3].fill(curve(gray)),
                _ => pixel[..3].fill(if gray < 0.72 { 0 } else { 255 }),
            }
        }
    });
}

/// The width of the page in points, and the paper around it. Close matches become A4 or US Letter.
fn paper_size(size: &str, page: &Photo) -> (f32, (f32, f32)) {
    let ratio = page.height as f32 / page.width as f32;
    let long = ratio.max(1. / ratio);
    let near = |target: f32| (long / target - 1.).abs() < 0.045;
    let (short_side, long_side) = match size {
        "A4" => (595.28, 841.89),
        "US Letter" => (612., 792.),
        _ if near(1.294) && (long - 1.294).abs() < (long - 1.414).abs() => (612., 792.),
        _ if near(1.414) => (595.28, 841.89),
        // Something else, such as a receipt. A4 is as large as it gets.
        _ => (595.28, 841.89),
    };
    // The page has to fit on the paper both ways.
    let (across, down) = if ratio >= 1. { (short_side, long_side) } else { (long_side, short_side) };
    (f32::min(across, down / ratio), (across, down))
}

pub static SCAN_DOCUMENT: BatchSpec = BatchSpec {
    verb: "Create PDF",
    noun: "photos of paper",
    accepts: IMAGES,
    combine: combined,
    hero: Hero::Output,
    workers: 1,
    groups: &[
        Group {
            title: "",
            opts: &[
                Opt::text("name", "File name", "Scan", "Scan"),
                Opt::menu("look", "Clean up", &["Color", "Gray", "Black & White", "None"], 0),
                Opt::menu("page", "Page size", &["Automatic", "A4", "US Letter"], 0),
                Opt::toggle("find", "Find the page edges", true),
            ],
            note: "One page per photo, in list order. Drag rows to reorder. Works best when the whole sheet is in the photo, on a darker surface.",
        },
        Group { title: "", opts: &[Opt::toggle("text", "Make text searchable", false)], note: "" },
        Group { title: "", opts: &[Opt::text("lang", "Language", "eng", "eng").when(|o| o.on("text"))], note: LANGUAGE_NOTE },
    ],
    run: |job| {
        let look = match job.opts.get("look") {
            "Gray" => Look::Gray,
            "Black & White" => Look::BlackWhite,
            "None" => Look::Original,
            _ => Look::Color,
        };
        let search = job.opts.on("text");
        if search {
            check_language(job)?;
        }
        let total = job.inputs.len();
        let mut parts = Vec::new();
        let mut whole = 0;
        for (i, input) in job.inputs.iter().enumerate() {
            let step = |part: f32| job.progress((i as f32 + part) / total as f32);
            let photo = Photo::read(job, &input.safe, "photo.raw").map_err(|err| err.context(format::file_name(&input.path)))?;
            step(0.3);
            let mut page = match job.opts.on("find").then(|| find_page(&photo)).flatten() {
                Some(quad) => flatten(&photo, &quad),
                None => {
                    whole += 1;
                    photo
                }
            };
            step(0.6);
            clean(&mut page, look);
            parts.push(save_page(job, i, &page, look, search)?);
            step(1.);
        }
        if job.opts.on("find") && whole > 0 {
            job.note(if total == 1 { "No page edges found, so the whole photo was used".to_string() } else { format!("No page edges found in {}, used whole", format::count(whole, "photo")) });
        }
        let out = job.work("out.pdf");
        unite(job, &parts, &out)?;
        if super::docs::load(&out)?.get_pages().len() != total {
            bail!("Some pages could not be saved");
        }
        Ok(vec![Output { path: out, name: format!("{}.pdf", name_or(job.opts.get("name"), "Scan")) }])
    },
};

/// Saves one cleaned page as a PDF.
fn save_page(job: &Job, i: usize, page: &Photo, look: Look, search: bool) -> Result<std::path::PathBuf> {
    let raw = job.work("page.raw");
    std::fs::write(&raw, &page.data)?;
    let size = job.opts.get("page");
    let (width, (across, down)) = paper_size(size, page);
    let density = page.width as f32 * 72. / width;
    let mut cmd = Command::new("magick");
    cmd.args(["-size", &format!("{}x{}", page.width, page.height), "-depth", "8"]).arg(format!("rgba:{}", raw.display())).args(["-alpha", "off", "-units", "PixelsPerInch", "-density", &format!("{density:.3}")]);
    if ["A4", "US Letter"].contains(&size) {
        // Someone who picks a paper size gets that size, with white around a page of another shape.
        cmd.args(["-background", "white", "-gravity", "center", "-extent", &format!("{:.0}x{:.0}", across * density / 72., down * density / 72.)]);
    }
    match look {
        Look::BlackWhite => cmd.args(["-monochrome", "-compress", "Group4"]),
        Look::Gray => cmd.args(["-colorspace", "Gray", "-compress", "JPEG", "-quality", "85"]),
        _ => cmd.args(["-compress", "JPEG", "-quality", "85"]),
    };
    let out = job.work(&format!("page{i}.pdf"));
    if !search {
        job.exec(cmd.arg(&out))?;
        return Ok(out);
    }
    let image = job.work(if look == Look::BlackWhite { "page.tif" } else { "page.jpg" });
    job.exec(cmd.arg(&image))?;
    job.exec(Command::new("tesseract").arg(&image).arg(out.with_extension("")).args(["-l", job.opts.get("lang"), "--dpi", &format!("{density:.0}"), "pdf"]))?;
    if !out.exists() {
        bail!("Tesseract made no PDF. Its data folder may be missing the “pdf” config");
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_a_tilted_page() {
        let corners: Quad = [[160., 90.], [610., 140.], [560., 700.], [90., 640.]];
        let inside = |x: f32, y: f32| (0..4).all(|i| cross(sub(corners[(i + 1) % 4], corners[i]), sub([x, y], corners[i])) > 0.);
        let data = (0..800 * 700).flat_map(|i| {
            let (x, y) = (i % 700, i / 700);
            let ink = y % 24 < 6 && x % 9 < 6 && (200..480).contains(&x) && (180..600).contains(&y);
            let v = if !inside(x as f32, y as f32) { 90 + (x * y % 13) as u8 } else if ink { 40 } else { 215 };
            [v, v, v, 255]
        });
        let photo = Photo { width: 700, height: 800, data: data.collect() };
        let found = find_page(&photo).expect("a page");
        for (found, real) in found.iter().zip(corners) {
            assert!(length(sub(*found, real)) < 4., "{found:?} is far from {real:?}");
        }
    }

    #[test]
    fn plain_photo_has_no_page() {
        let data = (0..500 * 400).flat_map(|i| [(i % 400 / 2) as u8, 80, 90, 255]).collect();
        assert!(find_page(&Photo { width: 400, height: 500, data }).is_none());
    }
}
