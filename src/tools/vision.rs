//! Tools that find faces or the subject in a photo.
//! The models run on the CPU, inside this program.

use std::path::Path;
use std::process::Command;
use std::sync::{Arc, OnceLock};

use anyhow::{Context, Result, anyhow, bail};
use tract_onnx::prelude::*;

use super::images::IMAGES;
use crate::format;
use crate::jobs::{BatchSpec, Hero, Job, Output, separate};
use crate::options::{Group, Opt};

type Model = Arc<TypedRunnableModel>;

/// Side of the square that the face model takes.
const FACE_INPUT: usize = 640;
/// Side of the square that the subject model takes.
const SUBJECT_INPUT: usize = 320;

fn load_model(bytes: &[u8], side: usize) -> Result<Model> {
    tract_onnx::onnx()
        .model_for_read(&mut std::io::Cursor::new(bytes))?
        .with_input_fact(0, f32::fact([1, 3, side, side]).into())?
        .into_optimized()?
        .into_runnable()
}

fn face_model() -> Result<Model> {
    static MODEL: OnceLock<Result<Model, String>> = OnceLock::new();
    MODEL.get_or_init(|| load_model(crate::assets::model("yunet.onnx"), FACE_INPUT).map_err(|err| format!("{err:#}"))).clone().map_err(|err| anyhow!("The face model did not load: {err}"))
}

fn subject_model() -> Result<Model> {
    static MODEL: OnceLock<Result<Model, String>> = OnceLock::new();
    MODEL.get_or_init(|| load_model(crate::assets::model("u2netp.onnx"), SUBJECT_INPUT).map_err(|err| format!("{err:#}"))).clone().map_err(|err| anyhow!("The subject model did not load: {err}"))
}

/// Gives a model one square picture and returns everything it answers.
fn run_model(model: &Model, side: usize, input: &[f32]) -> Result<Vec<Vec<f32>>> {
    let outputs = model.run(tvec!(Tensor::from_shape(&[1, 3, side, side], input)?.into()))?;
    outputs.iter().map(|output| Ok(output.to_plain_array_view::<f32>()?.iter().copied().collect())).collect()
}

/// Runs `work` for every number below `count` on several threads and returns the results in order.
fn parallel<T: Send>(count: usize, work: impl Fn(usize) -> T + Sync) -> Vec<T> {
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).div_ceil(2).clamp(1, count.max(1));
    let next = std::sync::atomic::AtomicUsize::new(0);
    let mut done: Vec<(usize, T)> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                scope.spawn(|| {
                    let mut mine = Vec::new();
                    loop {
                        let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if i >= count {
                            return mine;
                        }
                        mine.push((i, work(i)));
                    }
                })
            })
            .collect();
        workers.into_iter().flat_map(|worker| worker.join().expect("a worker stopped early")).collect()
    });
    done.sort_by_key(|(i, _)| *i);
    done.into_iter().map(|(_, value)| value).collect()
}

/// Splits `out` into rows of `width` values and fills them on several threads.
pub fn fill_rows<T: Send>(out: &mut [T], width: usize, fill: impl Fn(usize, &mut [T]) + Sync) {
    let height = out.len() / width.max(1);
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).div_ceil(2).max(1);
    let chunk = height.div_ceil(threads).max(1);
    std::thread::scope(|scope| {
        for (i, rows) in out.chunks_mut(chunk * width).enumerate() {
            let fill = &fill;
            scope.spawn(move || {
                for (j, row) in rows.chunks_mut(width).enumerate() {
                    fill(i * chunk + j, row);
                }
            });
        }
    });
}

/// A photo as 8-bit RGBA, turned the right way up.
pub struct Photo {
    pub width: usize,
    pub height: usize,
    pub data: Vec<u8>,
}

/// WebP and JPEG XL, by content since names can be wrong. `magick -ping` finds no color profile in them.
fn hides_profile(path: &Path) -> bool {
    let mut head = [0; 12];
    let read = std::fs::File::open(path).and_then(|mut file| std::io::Read::read_exact(&mut file, &mut head));
    let webp = head.starts_with(b"RIFF") && head.ends_with(b"WEBP");
    let jxl = head.starts_with(b"\xff\x0a") || head.starts_with(b"\0\0\0\x0cJXL ");
    read.is_err() || webp || jxl
}

impl Photo {
    /// Reads any image ImageMagick knows. The pixels keep the color space of the file.
    pub fn read(job: &Job, path: &Path, name: &str) -> Result<Self> {
        let raw = job.work(name);
        let mut first = path.as_os_str().to_owned();
        first.push("[0]");
        let mut target = std::ffi::OsString::from("rgba:");
        target.push(&raw);
        let size = job.exec(Command::new("magick").arg(first).args(["-auto-orient", "-colorspace", "sRGB", "-depth", "8", "-write"]).arg(target).args(["-format", "%w %h", "info:"]))?;
        let (width, height) = size
            .trim()
            .split_once(' ')
            .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
            .context("could not read the size of this image")?;
        let data = std::fs::read(&raw)?;
        std::fs::remove_file(&raw)?;
        if width == 0 || height == 0 || data.len() != width * height * 4 {
            bail!("could not read this image");
        }
        Ok(Self { width, height, data })
    }

    /// Writes the photo, with the color profile of `source` but none of its other metadata:
    /// a preview hidden in there would still show what was covered or cut away.
    fn write(&self, job: &Job, source: &Path, args: &[&str], out: &Path) -> Result<()> {
        let raw = job.work("pixels.raw");
        std::fs::write(&raw, &self.data)?;
        let mut input = std::ffi::OsString::from("rgba:");
        input.push(&raw);
        let profile = job.work("profile.icc");
        let mut read_profile = Command::new("magick");
        // Reads only the header, unless ImageMagick misses the profile that way.
        if !hides_profile(source) {
            read_profile.arg("-ping");
        }
        // Fails when there is no profile, which is fine.
        let _ = job.exec(read_profile.arg(source).arg(&profile));
        let mut cmd = Command::new("magick");
        cmd.args(["-size", &format!("{}x{}", self.width, self.height), "-depth", "8"]).arg(input);
        if profile.metadata().is_ok_and(|meta| meta.len() > 0) {
            cmd.arg("-profile").arg(&profile);
        }
        job.exec(cmd.args(args).arg(out))?;
        std::fs::remove_file(&raw)?;
        if !out.metadata().is_ok_and(|meta| meta.len() > 0) {
            bail!("ImageMagick did not save this image");
        }
        Ok(())
    }

    /// The average color of a part of the photo, black outside of it.
    pub fn average(&self, x0: f32, y0: f32, x1: f32, y1: f32) -> [f32; 3] {
        let (w, h) = (self.width as f32, self.height as f32);
        if x1 <= 0. || y1 <= 0. || x0 >= w || y0 >= h {
            return [0.; 3];
        }
        let from_x = x0.max(0.) as usize;
        let from_y = y0.max(0.) as usize;
        let to_x = (x1.ceil() as usize).clamp(from_x + 1, self.width);
        let to_y = (y1.ceil() as usize).clamp(from_y + 1, self.height);
        // Large areas are sampled, which looks the same and stays fast.
        let (step_x, step_y) = (((to_x - from_x) / 6).max(1), ((to_y - from_y) / 6).max(1));
        let mut sum = [0u32; 3];
        let mut count = 0;
        for y in (from_y..to_y).step_by(step_y) {
            for x in (from_x..to_x).step_by(step_x) {
                let at = (y * self.width + x) * 4;
                for (total, value) in sum.iter_mut().zip(&self.data[at..at + 3]) {
                    *total += u32::from(*value);
                }
                count += 1;
            }
        }
        sum.map(|total| total as f32 / count as f32)
    }

    /// One photo pixel between its neighbors.
    pub fn smooth(&self, x: f32, y: f32) -> [f32; 3] {
        let x = x.clamp(0., (self.width - 1) as f32);
        let y = y.clamp(0., (self.height - 1) as f32);
        let (x0, y0) = (x as usize, y as usize);
        let (x1, y1) = ((x0 + 1).min(self.width - 1), (y0 + 1).min(self.height - 1));
        let (fx, fy) = (x.fract(), y.fract());
        let at = |x: usize, y: usize, c: usize| f32::from(self.data[(y * self.width + x) * 4 + c]);
        std::array::from_fn(|c| (at(x0, y0, c) * (1. - fx) + at(x1, y0, c) * fx) * (1. - fy) + (at(x0, y1, c) * (1. - fx) + at(x1, y1, c) * fx) * fy)
    }
}

#[derive(Clone, Copy, Debug)]
struct Face {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    score: f32,
}

/// A square view of the photo for the face model: `scale` model pixels per photo pixel,
/// starting at (`x`, `y`) in the photo, turned by quarter turns.
#[derive(Clone, Copy)]
struct View {
    x: f32,
    y: f32,
    scale: f32,
    turns: u8,
}

impl View {
    /// Where a point of the model's square is in the photo.
    fn photo(&self, u: f32, v: f32) -> (f32, f32) {
        let side = FACE_INPUT as f32;
        let (u, v) = match self.turns {
            1 => (v, side - u),
            2 => (side - u, side - v),
            3 => (side - v, u),
            _ => (u, v),
        };
        (self.x + u / self.scale, self.y + v / self.scale)
    }
}

/// The photo as a whole at several sizes, then in overlapping tiles for small faces.
fn face_views(width: usize, height: usize) -> Vec<View> {
    let (w, h) = (width as f32, height as f32);
    let side = FACE_INPUT as f32;
    let fit = (side / w.max(h)).min(2.);
    let centered = |scale: f32, turns| View { x: (w - side / scale) / 2., y: (h - side / scale) / 2., scale, turns };
    // The half size view catches a face that fills the picture.
    let mut views = vec![centered(fit, 0), centered(fit / 2., 0), centered(fit, 1), centered(fit, 3), centered(fit, 2)];
    let mut scale = fit * 2.;
    while scale <= 1.5 && views.len() < 40 {
        let span = side / scale;
        let starts = |length: f32| {
            let count = ((length - span * 0.2) / (span * 0.8)).ceil().max(1.) as usize;
            let room = (length - span).max(0.);
            (0..count).map(move |i| if count == 1 { (length - span) / 2. } else { room * i as f32 / (count - 1) as f32 })
        };
        for y in starts(h) {
            for x in starts(w) {
                views.push(View { x, y, scale, turns: 0 });
            }
        }
        scale *= 2.;
    }
    views
}

fn faces_in_view(photo: &Photo, view: View, model: &Model) -> Result<Vec<Face>> {
    let side = FACE_INPUT;
    let mut input = vec![0f32; 3 * side * side];
    let half = 0.5 / view.scale;
    for v in 0..side {
        for u in 0..side {
            let (x, y) = view.photo(u as f32 + 0.5, v as f32 + 0.5);
            let color = photo.average(x - half, y - half, x + half, y + half);
            for c in 0..3 {
                // The model takes blue first.
                input[(2 - c) * side * side + v * side + u] = color[c];
            }
        }
    }
    let outputs = run_model(model, side, &input)?;
    if outputs.len() < 9 {
        bail!("the face model gave an unexpected answer");
    }
    let mut faces = Vec::new();
    for (level, stride) in [8usize, 16, 32].into_iter().enumerate() {
        let (class, object, boxes) = (&outputs[level], &outputs[level + 3], &outputs[level + 6]);
        let columns = side / stride;
        for i in 0..class.len() {
            let score = (class[i].clamp(0., 1.) * object[i].clamp(0., 1.)).sqrt();
            // Sideways and tiled views see more things that only look like faces.
            let needed = if view.turns != 0 { 0.8 } else { 0.6 };
            if score < needed {
                continue;
            }
            let s = stride as f32;
            let cx = ((i % columns) as f32 + boxes[i * 4]) * s;
            let cy = ((i / columns) as f32 + boxes[i * 4 + 1]) * s;
            let (w, h) = (boxes[i * 4 + 2].exp() * s, boxes[i * 4 + 3].exp() * s);
            let (ax, ay) = view.photo(cx - w / 2., cy - h / 2.);
            let (bx, by) = view.photo(cx + w / 2., cy + h / 2.);
            faces.push(Face { x: ax.min(bx), y: ay.min(by), w: (ax - bx).abs(), h: (ay - by).abs(), score });
        }
    }
    Ok(faces)
}

fn find_faces(photo: &Photo) -> Result<Vec<Face>> {
    let model = face_model()?;
    let views = face_views(photo.width, photo.height);
    let mut found = Vec::new();
    for faces in parallel(views.len(), |i| faces_in_view(photo, views[i], &model)) {
        found.extend(faces?);
    }
    found.sort_by(|a, b| b.score.total_cmp(&a.score));
    let mut kept: Vec<Face> = Vec::new();
    for face in found {
        let same = kept.iter().any(|other| {
            let w = (face.x + face.w).min(other.x + other.w) - face.x.max(other.x);
            let h = (face.y + face.h).min(other.y + other.h) - face.y.max(other.y);
            w > 0. && h > 0. && w * h > 0.4 * (face.w * face.h).min(other.w * other.h)
        });
        // The smallest ones are too few pixels to be recognized, and mostly noise.
        if !same && face.w >= 5. && face.h >= 5. {
            kept.push(face);
        }
    }
    Ok(kept)
}

#[derive(Clone, Copy, PartialEq)]
enum Cover {
    Blur,
    Pixelate,
    Black,
}

/// Weights of four neighbors on a cubic B-spline.
fn spline(t: f32) -> [f32; 4] {
    let u = 1. - t;
    [u * u * u / 6., (3. * t * t * t - 6. * t * t + 4.) / 6., (3. * u * u * u - 6. * u * u + 4.) / 6., t * t * t / 6.]
}

/// Covers an oval around the face. Only the average colors of `cells` × `cells` squares are left of
/// what was there, so even the blur can't be sharpened back.
fn cover_face(photo: &mut Photo, face: &Face, cover: Cover, cells: usize) {
    let (rx, ry) = (face.w * 0.66, face.h * 0.64);
    // Hair and forehead stick out above the box the model gives.
    let (cx, cy) = (face.x + face.w / 2., face.y + face.h * 0.47);
    let (left, top) = (cx - rx, cy - ry);
    let (cell_w, cell_h) = (2. * rx / cells as f32, 2. * ry / cells as f32);
    let colors: Vec<[f32; 3]> = (0..cells * cells)
        .map(|i| {
            let clamp = |v: f32, last: usize| v.clamp(0., last as f32 - 1.);
            let (x, y) = (left + (i % cells) as f32 * cell_w, top + (i / cells) as f32 * cell_h);
            let (x0, y0) = (clamp(x, photo.width), clamp(y, photo.height));
            photo.average(x0, y0, clamp(x + cell_w, photo.width).max(x0 + 1.), clamp(y + cell_h, photo.height).max(y0 + 1.))
        })
        .collect();
    let color = |x: isize, y: isize| {
        let last = cells as isize - 1;
        colors[(y.clamp(0, last) * cells as isize + x.clamp(0, last)) as usize]
    };
    for y in top.max(0.) as usize..((top + 2. * ry).ceil().max(0.) as usize).min(photo.height) {
        for x in left.max(0.) as usize..((left + 2. * rx).ceil().max(0.) as usize).min(photo.width) {
            let (mut gx, mut gy) = ((x as f32 + 0.5 - left) / cell_w, (y as f32 + 0.5 - top) / cell_h);
            let (column, row) = (gx.floor() as isize, gy.floor() as isize);
            if cover == Cover::Pixelate {
                (gx, gy) = (column as f32 + 0.5, row as f32 + 0.5);
            }
            let half = cells as f32 / 2.;
            let distance = ((gx - half).abs() / half).powf(2.4) + ((gy - half).abs() / half).powf(2.4);
            if distance >= 1. {
                continue;
            }
            let at = (y * photo.width + x) * 4;
            let paint = match cover {
                Cover::Black => [0.; 3],
                Cover::Pixelate => color(column, row),
                Cover::Blur => {
                    let (gx, gy) = (gx - 0.5, gy - 0.5);
                    let (bx, by) = (gx.floor(), gy.floor());
                    let (wx, wy) = (spline(gx - bx), spline(gy - by));
                    let mut mixed = [0.; 3];
                    for (j, wy) in wy.iter().enumerate() {
                        for (i, wx) in wx.iter().enumerate() {
                            let from = color(bx as isize + i as isize - 1, by as isize + j as isize - 1);
                            for c in 0..3 {
                                mixed[c] += from[c] * wx * wy;
                            }
                        }
                    }
                    // A soft rim, outside of the face itself.
                    let rim = ((1. - distance) / 0.18).min(1.);
                    std::array::from_fn(|c| mixed[c] * rim + f32::from(photo.data[at + c]) * (1. - rim))
                }
            };
            for c in 0..3 {
                photo.data[at + c] = paint[c].round() as u8;
            }
        }
    }
}

pub static BLUR_FACES: BatchSpec = BatchSpec {
    verb: "Blur Faces",
    noun: "photos",
    accepts: IMAGES,
    combine: separate,
    hero: Hero::Output,
    workers: 2,
    groups: &[Group {
        title: "",
        opts: &[
            Opt::seg("style", "Style", &["Blur", "Pixelate", "Black Out"], 0),
            Opt::seg("strength", "Strength", &["Medium", "Strong"], 0).when(|o| o.get("style") != "Black Out"),
        ],
        note: "Faces are found on this computer. Check each result, because a face that is turned away, covered or very small can be missed. Photos without a face are not saved. Location and other metadata are left out.",
    }],
    run: |job| {
        let source = &job.input().safe;
        let mut photo = Photo::read(job, source, "photo.raw")?;
        job.progress(0.2);
        let faces = find_faces(&photo)?;
        if faces.is_empty() {
            bail!("No faces found, so nothing was saved");
        }
        job.progress(0.8);
        let cover = match job.opts.get("style") {
            "Pixelate" => Cover::Pixelate,
            "Black Out" => Cover::Black,
            _ => Cover::Blur,
        };
        let cells = if job.opts.get("strength") == "Strong" { 5 } else { 8 };
        for face in &faces {
            cover_face(&mut photo, face, cover, cells);
        }
        let ext = match job.ext().as_str() {
            "gif" | "" => "png".to_string(),
            ext => ext.to_string(),
        };
        let out = job.work(&format!("out.{ext}"));
        photo.write(job, source, &["-quality", "93"], &out)?;
        let count = format::count(faces.len(), "face");
        job.note(format!("{count} covered"));
        Ok(vec![Output { path: out, name: format!("{} {count} covered.{ext}", job.stem()) }])
    },
};

/// Averages of the square around every value, `radius` out in each direction.
fn box_blur(values: &[f32], width: usize, height: usize, radius: usize) -> Vec<f32> {
    // Sums along rows, then turned, twice. That leaves the picture as it was.
    let pass = |values: &[f32], width: usize, height: usize| {
        let mut rows = vec![0f32; values.len()];
        fill_rows(&mut rows, width, |y, row| {
            let line = &values[y * width..(y + 1) * width];
            let mut sum: f64 = line[..radius.min(width)].iter().map(|v| f64::from(*v)).sum();
            for (x, out) in row.iter_mut().enumerate() {
                if x + radius < width {
                    sum += f64::from(line[x + radius]);
                }
                if x > radius {
                    sum -= f64::from(line[x - radius - 1]);
                }
                *out = (sum / ((x + radius).min(width - 1) + 1 - x.saturating_sub(radius)) as f64) as f32;
            }
        });
        let mut turned = vec![0f32; values.len()];
        fill_rows(&mut turned, height, |x, row| {
            for (y, out) in row.iter_mut().enumerate() {
                *out = rows[y * width + x];
            }
        });
        turned
    };
    let turned = pass(values, width, height);
    pass(&turned, height, width)
}

/// A single channel picture.
struct Mask {
    width: usize,
    height: usize,
    data: Vec<f32>,
}

impl Mask {
    fn smooth(&self, x: f32, y: f32) -> f32 {
        let x = x.clamp(0., (self.width - 1) as f32);
        let y = y.clamp(0., (self.height - 1) as f32);
        let (x0, y0) = (x as usize, y as usize);
        let (x1, y1) = ((x0 + 1).min(self.width - 1), (y0 + 1).min(self.height - 1));
        let (fx, fy) = (x.fract(), y.fract());
        let at = |x: usize, y: usize| self.data[y * self.width + x];
        (at(x0, y0) * (1. - fx) + at(x1, y0) * fx) * (1. - fy) + (at(x0, y1) * (1. - fx) + at(x1, y1) * fx) * fy
    }

    fn resized(&self, width: usize, height: usize) -> Self {
        let mut data = vec![0.; width * height];
        let (sx, sy) = (self.width as f32 / width as f32, self.height as f32 / height as f32);
        fill_rows(&mut data, width, |y, row| {
            for (x, out) in row.iter_mut().enumerate() {
                *out = self.smooth((x as f32 + 0.5) * sx - 0.5, (y as f32 + 0.5) * sy - 0.5);
            }
        });
        Self { width, height, data }
    }
}

/// An area of the photo, as left, top, right and bottom.
type Area = [f32; 4];

/// How much each part of an area belongs to the subject, from 0 to 1.
fn subject_in(photo: &Photo, [left, top, right, bottom]: Area) -> Result<Mask> {
    let model = subject_model()?;
    let side = SUBJECT_INPUT;
    let (step_x, step_y) = ((right - left) / side as f32, (bottom - top) / side as f32);
    let mut colors = vec![[0f32; 3]; side * side];
    fill_rows(&mut colors, side, |v, row| {
        for (u, color) in row.iter_mut().enumerate() {
            let (x, y) = (left + u as f32 * step_x, top + v as f32 * step_y);
            *color = photo.average(x, y, x + step_x, y + step_y);
        }
    });
    let most = colors.iter().flatten().copied().fold(1f32, f32::max);
    let mut input = vec![0f32; 3 * side * side];
    for (i, color) in colors.iter().enumerate() {
        for (c, (mean, spread)) in [(0.485, 0.229), (0.456, 0.224), (0.406, 0.225)].into_iter().enumerate() {
            input[c * side * side + i] = (color[c] / most - mean) / spread;
        }
    }
    let mut data = run_model(&model, side, &input)?.swap_remove(0);
    // Leans doubtful parts to one side, which leaves less haze.
    data.iter_mut().for_each(|v| *v = ((*v - 0.15) / 0.7).clamp(0., 1.));
    Ok(Mask { width: side, height: side, data })
}

/// The part of a mask that is subject, in parts of its size, or nothing if there is hardly any.
fn extent(mask: &Mask) -> Option<Area> {
    let (mut left, mut top, mut right, mut bottom, mut count) = (mask.width, mask.height, 0, 0, 0);
    for (i, value) in mask.data.iter().enumerate() {
        if *value > 0.5 {
            let (x, y) = (i % mask.width, i / mask.width);
            (left, top, right, bottom) = (left.min(x), top.min(y), right.max(x + 1), bottom.max(y + 1));
            count += 1;
        }
    }
    let (w, h) = (mask.width as f32, mask.height as f32);
    (count * 1000 > mask.data.len()).then_some([left as f32 / w, top as f32 / h, right as f32 / w, bottom as f32 / h])
}

/// Sharpens a rough mask along the edges in the photo with a guided filter. The fit is made on a small
/// copy and then used on the full photo.
fn refine(photo: &Photo, rough: &Mask) -> Vec<f32> {
    let scale = (1024. / photo.width.max(photo.height) as f32).min(1.);
    let width = ((photo.width as f32 * scale) as usize).max(1);
    let height = ((photo.height as f32 * scale) as usize).max(1);
    let (sx, sy) = (photo.width as f32 / width as f32, photo.height as f32 / height as f32);
    let mut guide = vec![[0f32; 3]; width * height];
    fill_rows(&mut guide, width, |y, row| {
        for (x, color) in row.iter_mut().enumerate() {
            let (x, y) = (x as f32 * sx, y as f32 * sy);
            *color = photo.average(x, y, x + sx, y + sy).map(|v| v / 255.);
        }
    });
    let mut mask = rough.resized(width, height);

    // A wide pass finds the edge, a tight one cleans it.
    let mut fit: [Vec<f32>; 4] = Default::default();
    for (radius, epsilon) in [(width.max(height) / 100 + 1, 1e-4f32), (width.max(height) / 250 + 1, 1e-5)] {
        let blur = |values: Vec<f32>| box_blur(&values, width, height, radius);
        let channel: [Vec<f32>; 3] = std::array::from_fn(|c| guide.iter().map(|color| color[c]).collect());
        let mean: [Vec<f32>; 3] = std::array::from_fn(|c| blur(channel[c].clone()));
        let mean_mask = blur(mask.data.clone());
        let both: [Vec<f32>; 3] = std::array::from_fn(|c| blur(channel[c].iter().zip(&mask.data).map(|(a, b)| a * b).collect()));
        let product = |a: usize, b: usize| blur(channel[a].iter().zip(&channel[b]).map(|(a, b)| a * b).collect());
        let (rr, rg, rb, gg, gb, bb) = (product(0, 0), product(0, 1), product(0, 2), product(1, 1), product(1, 2), product(2, 2));
        let mut slopes = vec![[0f32; 4]; width * height];
        fill_rows(&mut slopes, width, |y, row| {
            for (x, out) in row.iter_mut().enumerate() {
                let i = y * width + x;
                let m: [f64; 3] = std::array::from_fn(|c| f64::from(mean[c][i]));
                let e = f64::from(epsilon);
                let var = |v: &[f32], a: usize, b: usize| f64::from(v[i]) - m[a] * m[b];
                let (a, b, c, d, f, g) = (var(&rr, 0, 0) + e, var(&rg, 0, 1), var(&rb, 0, 2), var(&gg, 1, 1) + e, var(&gb, 1, 2), var(&bb, 2, 2) + e);
                let cov: [f64; 3] = std::array::from_fn(|k| f64::from(both[k][i]) - m[k] * f64::from(mean_mask[i]));
                let (i00, i01, i02) = (d * g - f * f, c * f - b * g, b * f - c * d);
                let (i11, i12, i22) = (a * g - c * c, b * c - a * f, a * d - b * b);
                let det = (a * i00 + b * i01 + c * i02).max(1e-18);
                let slope = [
                    (i00 * cov[0] + i01 * cov[1] + i02 * cov[2]) / det,
                    (i01 * cov[0] + i11 * cov[1] + i12 * cov[2]) / det,
                    (i02 * cov[0] + i12 * cov[1] + i22 * cov[2]) / det,
                ];
                let base = f64::from(mean_mask[i]) - slope[0] * m[0] - slope[1] * m[1] - slope[2] * m[2];
                *out = [slope[0] as f32, slope[1] as f32, slope[2] as f32, base as f32];
            }
        });
        fit = std::array::from_fn(|k| blur(slopes.iter().map(|s| s[k]).collect()));
        for (i, value) in mask.data.iter_mut().enumerate() {
            let color = guide[i];
            *value = (fit[0][i] * color[0] + fit[1][i] * color[1] + fit[2][i] * color[2] + fit[3][i]).clamp(0., 1.);
        }
    }

    let fit = fit.map(|data| Mask { width, height, data });
    let mut alpha = vec![0f32; photo.width * photo.height];
    fill_rows(&mut alpha, photo.width, |y, row| {
        for (x, out) in row.iter_mut().enumerate() {
            let at = (y * photo.width + x) * 4;
            let (u, v) = ((x as f32 + 0.5) / sx - 0.5, (y as f32 + 0.5) / sy - 0.5);
            let value: f32 = (0..3).map(|c| fit[c].smooth(u, v) * f32::from(photo.data[at + c]) / 255.).sum::<f32>() + fit[3].smooth(u, v);
            // Clears the faint haze and the pinholes that the fit leaves.
            *out = ((value - 0.12) / 0.76).clamp(0., 1.);
        }
    });
    // Far from the subject, or deep inside of it, the photo's texture must not show in the mask.
    let sure = rough.resized(256, 256);
    let spread = box_blur(&sure.data, 256, 256, 5);
    let spread = Mask { width: 256, height: 256, data: spread };
    let (ux, uy) = (256. / photo.width as f32, 256. / photo.height as f32);
    fill_rows(&mut alpha, photo.width, |y, row| {
        for (x, out) in row.iter_mut().enumerate() {
            let near = spread.smooth((x as f32 + 0.5) * ux - 0.5, (y as f32 + 0.5) * uy - 0.5);
            let least = ((near - 0.9) / 0.08).clamp(0., 1.);
            let most = (near / 0.05).clamp(0., 1.);
            *out = out.clamp(least.min(most), most);
        }
    });
    alpha
}

/// Takes the old background's color out of the see-through edge, so no halo shows on a new one.
fn clean_edges(photo: &mut Photo, alpha: &[f32]) {
    let (width, height) = (photo.width, photo.height);
    let radius = (width.max(height) / 300).max(3);
    let back: Vec<f32> = alpha.iter().map(|a| 1. - a).collect();
    let weight = [box_blur(alpha, width, height, radius), box_blur(&back, width, height, radius)];
    for c in 0..3 {
        let blend = |mask: &[f32]| box_blur(&mask.iter().enumerate().map(|(i, a)| a * f32::from(photo.data[i * 4 + c])).collect::<Vec<_>>(), width, height, radius);
        let (front, behind) = (blend(alpha), blend(&back));
        fill_rows(&mut photo.data, width * 4, |y, row| {
            for x in 0..width {
                let i = y * width + x;
                let a = alpha[i];
                if a > 0. && a < 1. {
                    let value = f32::from(row[x * 4 + c]);
                    let front = front[i] / weight[0][i].max(1e-4);
                    let behind = behind[i] / weight[1][i].max(1e-4);
                    row[x * 4 + c] = (front + a * (value - a * front - (1. - a) * behind)).clamp(0., 255.).round() as u8;
                }
            }
        });
    }
}

fn subject_alpha(photo: &Photo) -> Result<Vec<f32>> {
    const NONE: &str = "No clear subject found in this photo";
    let (w, h) = (photo.width as f32, photo.height as f32);
    let first = subject_in(photo, [0., 0., w, h])?;
    let [left, top, right, bottom] = extent(&first).context(NONE)?;
    let (margin_x, margin_y) = ((right - left) * 0.12 + 0.01, (bottom - top) * 0.12 + 0.01);
    let area = [(left - margin_x).max(0.) * w, (top - margin_y).max(0.) * h, (right + margin_x).min(1.) * w, (bottom + margin_y).min(1.) * h];
    // A small subject gets a closer look, for a finer outline.
    let share = (area[2] - area[0]) * (area[3] - area[1]) / (w * h);
    let rough = if share < 0.75 {
        let close = subject_in(photo, area)?;
        extent(&close).context(NONE)?;
        let side = 640;
        let mut data = vec![0.; side * side];
        fill_rows(&mut data, side, |v, row| {
            for (u, out) in row.iter_mut().enumerate() {
                let (x, y) = ((u as f32 + 0.5) / side as f32 * w, (v as f32 + 0.5) / side as f32 * h);
                if x >= area[0] && x < area[2] && y >= area[1] && y < area[3] {
                    *out = close.smooth(
                        (x - area[0]) / (area[2] - area[0]) * SUBJECT_INPUT as f32 - 0.5,
                        (y - area[1]) / (area[3] - area[1]) * SUBJECT_INPUT as f32 - 0.5,
                    );
                }
            }
        });
        Mask { width: side, height: side, data }
    } else {
        first
    };
    Ok(refine(photo, &rough))
}

/// Reads `#1e90ff` or `1e90ff`.
fn hex_color(text: &str) -> Result<[u8; 3]> {
    let hex = text.trim().trim_start_matches('#');
    let value = u32::from_str_radix(hex, 16).ok().filter(|_| hex.len() == 6 && hex.is_ascii());
    let value = value.context("The color needs to look like #1E90FF")?;
    Ok([(value >> 16) as u8, (value >> 8) as u8, value as u8])
}

pub static REMOVE_BACKGROUND: BatchSpec = BatchSpec {
    verb: "Remove",
    noun: "photos",
    accepts: IMAGES,
    combine: separate,
    hero: Hero::Output,
    workers: 2,
    groups: &[Group {
        title: "",
        opts: &[
            Opt::menu("back", "Background", &["Transparent", "White", "Black", "Color"], 0),
            Opt::text("color", "Color", "#1E90FF", "#1E90FF").when(|o| o.get("back") == "Color"),
            Opt::seg("format", "Format", &["PNG", "WebP"], 0),
            Opt::toggle("crop", "Crop to the subject", false),
        ],
        note: "Works best with one clear subject. Fine hair and glass may need a touch-up. Everything stays on this computer.",
    }],
    run: |job| {
        let fill = match job.opts.get("back") {
            "White" => Some([255; 3]),
            "Black" => Some([0; 3]),
            "Color" => Some(hex_color(job.opts.get("color"))?),
            _ => None,
        };
        let source = &job.input().safe;
        let mut photo = Photo::read(job, source, "photo.raw")?;
        job.progress(0.15);
        let alpha = subject_alpha(&photo)?;
        job.progress(0.6);
        clean_edges(&mut photo, &alpha);
        let mut bounds = [photo.width, photo.height, 0, 0];
        for (i, a) in alpha.iter().enumerate() {
            let old = f32::from(photo.data[i * 4 + 3]) / 255.;
            let a = a * old;
            if a > 0.05 {
                let (x, y) = (i % photo.width, i / photo.width);
                bounds = [bounds[0].min(x), bounds[1].min(y), bounds[2].max(x + 1), bounds[3].max(y + 1)];
            }
            let pixel = &mut photo.data[i * 4..i * 4 + 4];
            match fill {
                Some(color) => {
                    for c in 0..3 {
                        pixel[c] = (f32::from(pixel[c]) * a + f32::from(color[c]) * (1. - a)).round() as u8;
                    }
                    pixel[3] = 255;
                }
                None => {
                    pixel[3] = (a * 255.).round() as u8;
                    if pixel[3] == 0 {
                        // The removed part should not be there to bring back.
                        pixel[..3].fill(0);
                    }
                }
            }
        }
        if bounds[2] <= bounds[0] {
            bail!("No clear subject found in this photo");
        }
        job.progress(0.7);
        let ext = job.opts.get("format").to_lowercase();
        let crop = format!("{}x{}+{}+{}", bounds[2] - bounds[0], bounds[3] - bounds[1], bounds[0], bounds[1]);
        let mut args = Vec::new();
        if job.opts.on("crop") {
            args.extend(["-crop", &crop, "+repage"]);
        }
        args.extend(if ext == "webp" { ["-quality", "92"] } else { ["-quality", "75"] });
        let out = job.work(&format!("out.{ext}"));
        photo.write(job, source, &args, &out)?;
        Ok(vec![Output { path: out, name: format!("{} cutout.{ext}", job.stem()) }])
    },
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn covered_faces_are_gone() {
        let side = 200;
        let data = (0..side * side * 4).map(|i| if i % 4 == 3 { 255 } else { (i * 7919 % 251) as u8 }).collect();
        for cover in [Cover::Blur, Cover::Pixelate, Cover::Black] {
            let mut photo = Photo { width: side, height: side, data: Clone::clone(&data) };
            cover_face(&mut photo, &Face { x: 60., y: 60., w: 80., h: 80., score: 1. }, cover, 8);
            let same = (70..130).flat_map(|y| (70..130).map(move |x| (y * side + x) * 4)).filter(|at| photo.data[*at..at + 3] == Vec::<u8>::as_slice(&data)[*at..at + 3]).count();
            assert!(same < 40, "{same} pixels of the face are left");
        }
    }
}
