//! Changes to PDF pages: drawing on them, cropping, redacting and putting them in a new order.
//! Places on a page are given as the page is shown, with its crop and rotation applied.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use image::{Rgba, RgbaImage};
use lopdf::content::Content;
use lopdf::{Dictionary, Document, Object, ObjectId, Stream, dictionary};

use super::docs::tesseract;
use super::draw::{self, Area, Face, LINE, Mark, Rgb, Shape};
use crate::format;
use crate::jobs::Job;

/// Where a page lies in its own coordinates.
#[derive(Clone, Debug)]
pub struct PageBox {
    pub id: ObjectId,
    /// Left, bottom, right and top.
    pub area: [f32; 4],
    /// Clockwise turn when shown: 0, 90, 180 or 270.
    pub rotate: i64,
}

impl PageBox {
    /// Width and height as shown, in points.
    pub fn size(&self) -> (f32, f32) {
        let [x0, y0, x1, y1] = self.area;
        if self.rotate % 180 == 0 { (x1 - x0, y1 - y0) } else { (y1 - y0, x1 - x0) }
    }

    /// Takes points from the shown top left, going down, to the page's own coordinates.
    pub fn matrix(&self) -> [f32; 6] {
        let [x0, y0, x1, y1] = self.area;
        match self.rotate {
            90 => [0., 1., 1., 0., x0, y0],
            180 => [-1., 0., 0., 1., x1, y0],
            270 => [0., -1., -1., 0., x1, y1],
            _ => [1., 0., 0., -1., x0, y1],
        }
    }

    pub fn rect(&self, area: Area) -> [f32; 4] {
        let ((w, h), [a, b, c, d, e, f]) = (self.size(), self.matrix());
        let at = |x: f32, y: f32| (a * x * w + c * y * h + e, b * x * w + d * y * h + f);
        let ((ax, ay), (bx, by)) = (at(area.x0, area.y0), at(area.x1, area.y1));
        [ax.min(bx), ay.min(by), ax.max(bx), ay.max(by)]
    }

    pub fn area_of(&self, rect: [f32; 4]) -> Area {
        let ((w, h), [a, b, c, d, e, f]) = (self.size(), self.matrix());
        // The matrix only turns and mirrors, so its inverse is its transpose.
        let at = |x: f32, y: f32| ((a * (x - e) + b * (y - f)) / w, (c * (x - e) + d * (y - f)) / h);
        let ((ax, ay), (bx, by)) = (at(rect[0], rect[1]), at(rect[2], rect[3]));
        Area { x0: ax.min(bx), y0: ay.min(by), x1: ax.max(bx), y1: ay.max(by) }
    }
}

pub fn open(path: &Path) -> Result<Document> {
    let mut doc = Document::load(path).context("could not read this PDF")?;
    if doc.is_encrypted() {
        bail!("This PDF has a password. Use Remove Password first");
    }
    if doc.get_pages().is_empty() {
        bail!("This PDF has no pages");
    }
    // Annotations written straight into a page get ids of their own, so they can be referred to.
    for id in doc.get_pages().into_values() {
        let Some(annots) = resolve(&doc, id, b"Annots").and_then(|annots| annots.as_array().ok().cloned()) else { continue };
        let annots: Vec<Object> = annots.into_iter().map(|annot| if annot.as_reference().is_ok() { annot } else { Object::Reference(doc.add_object(annot)) }).collect();
        if let Ok(page) = doc.get_dictionary_mut(id) {
            page.set("Annots", annots);
        }
    }
    Ok(doc)
}

/// An entry of a dictionary object, following references.
pub fn resolve<'a>(doc: &'a Document, id: ObjectId, key: &[u8]) -> Option<&'a Object> {
    doc.get_dictionary(id).ok()?.get_deref(key, doc).ok()
}

/// A page entry, which may be set on a parent instead.
fn inherited(doc: &Document, page: ObjectId, key: &[u8]) -> Option<Object> {
    let mut id = page;
    for _ in 0..64 {
        let dict = doc.get_dictionary(id).ok()?;
        if let Ok(value) = dict.get(key) {
            return Some(value.clone());
        }
        id = dict.get(b"Parent").and_then(Object::as_reference).ok()?;
    }
    None
}

pub fn numbers<const N: usize>(doc: &Document, object: &Object) -> Option<[f32; N]> {
    let values: Vec<f32> = doc.dereference(object).ok()?.1.as_array().ok()?.iter().filter_map(|v| doc.dereference(v).ok()?.1.as_float().ok()).collect();
    values.try_into().ok()
}

pub fn rect_of(doc: &Document, object: &Object) -> Option<[f32; 4]> {
    let [a, b, c, d] = numbers::<4>(doc, object)?;
    Some([a.min(c), b.min(d), a.max(c), b.max(d)])
}

pub fn page_box(doc: &Document, id: ObjectId) -> PageBox {
    let find = |key: &[u8]| inherited(doc, id, key).and_then(|object| rect_of(doc, &object)).filter(|r| r[2] - r[0] > 0.1 && r[3] - r[1] > 0.1);
    let media = find(b"MediaBox").unwrap_or([0., 0., 612., 792.]);
    let area = find(b"CropBox")
        .map(|crop| [crop[0].max(media[0]), crop[1].max(media[1]), crop[2].min(media[2]), crop[3].min(media[3])])
        .filter(|r| r[2] - r[0] > 0.1 && r[3] - r[1] > 0.1)
        .unwrap_or(media);
    let rotate = inherited(doc, id, b"Rotate").and_then(|v| doc.dereference(&v).ok()?.1.as_float().ok()).unwrap_or(0.) as i64;
    PageBox { id, area, rotate: rotate.rem_euclid(360) / 90 * 90 }
}

pub fn pages(doc: &Document) -> Vec<PageBox> {
    doc.get_pages().into_values().map(|id| page_box(doc, id)).collect()
}

fn reals(values: &[f32]) -> Object {
    Object::Array(values.iter().map(|v| Object::Real(*v)).collect())
}

/// Writes the document as a whole, so nothing of earlier versions of the file stays in it.
pub fn save(doc: &mut Document, path: &Path) -> Result<()> {
    let pages = doc.get_pages().len();
    // Soft masks need 1.4.
    if doc.version.parse::<f32>().unwrap_or(1.7) < 1.4 {
        doc.version = "1.4".into();
    }
    doc.prune_objects();
    doc.compress();
    doc.save(path)?;
    if Document::load(path).map(|saved| saved.get_pages().len()).unwrap_or(0) != pages {
        bail!("This PDF is damaged and could not be saved completely");
    }
    Ok(())
}

// Drawing on pages

/// The page's own resource dictionary, made from an inherited or shared one if needed.
fn own_resources(doc: &mut Document, page: ObjectId) -> Result<&mut Dictionary> {
    let current = inherited(doc, page, b"Resources").and_then(|r| doc.dereference(&r).ok()?.1.as_dict().ok().cloned()).unwrap_or_default();
    let dict = doc.get_dictionary_mut(page)?;
    dict.set("Resources", current);
    Ok(dict.get_mut(b"Resources")?.as_dict_mut()?)
}

pub fn add_resource(doc: &mut Document, page: ObjectId, kind: &str, name: &str, id: ObjectId) -> Result<()> {
    let group = own_resources(doc, page)?.get(kind.as_bytes()).ok().cloned();
    let mut group = group.and_then(|g| doc.dereference(&g).ok()?.1.as_dict().ok().cloned()).unwrap_or_default();
    group.set(name, id);
    own_resources(doc, page)?.set(kind, group);
    Ok(())
}

/// Draws over a page in its own coordinates.
fn append(doc: &mut Document, page: ObjectId, ops: &[u8]) -> Result<()> {
    let old: Vec<Object> = match doc.get_dictionary(page)?.get(b"Contents") {
        Ok(Object::Reference(id)) => match doc.get_object(*id) {
            Ok(Object::Array(parts)) => parts.clone(),
            Ok(Object::Stream(_)) => vec![Object::Reference(*id)],
            _ => vec![],
        },
        Ok(Object::Array(parts)) => parts.clone(),
        _ => vec![],
    };
    // Pages that save or restore the graphics state too often would otherwise shift what is drawn after them.
    let (mut depth, mut lowest) = (0i32, 0i32);
    if let Ok(content) = doc.get_page_content(page).map_err(drop).and_then(|bytes| Content::decode(&bytes).map_err(drop)) {
        for op in &content.operations {
            match op.operator.as_str() {
                "q" => depth += 1,
                "Q" => depth -= 1,
                _ => {}
            }
            lowest = lowest.min(depth);
        }
    }
    let opens = 1 - lowest;
    let before = doc.add_object(Stream::new(Dictionary::new(), "q\n".repeat(opens as usize).into_bytes()));
    let mut after = vec![b'\n'];
    after.extend("Q\n".repeat((opens + depth).max(0) as usize).bytes());
    after.extend_from_slice(ops);
    let after = doc.add_object(Stream::new(Dictionary::new(), after));
    let mut parts = vec![Object::Reference(before)];
    parts.extend(old);
    parts.push(Object::Reference(after));
    doc.get_dictionary_mut(page)?.set("Contents", parts);
    Ok(())
}

/// Draws over a page in points from the shown top left, going down.
fn draw_over(doc: &mut Document, page: &PageBox, ops: &[u8]) -> Result<()> {
    let [a, b, c, d, e, f] = page.matrix();
    let mut all = format!("q {a} {b} {c} {d} {e} {f} cm\n").into_bytes();
    all.extend_from_slice(ops);
    all.extend_from_slice(b"\nQ\n");
    append(doc, page.id, &all)
}

pub fn add_picture(doc: &mut Document, picture: &RgbaImage) -> Result<ObjectId> {
    let (w, h) = picture.dimensions();
    let base = |space: &str| dictionary! { "Type" => "XObject", "Subtype" => "Image", "Width" => i64::from(w), "Height" => i64::from(h), "ColorSpace" => space, "BitsPerComponent" => 8 };
    let mut colors = Stream::new(base("DeviceRGB"), picture.pixels().flat_map(|p| [p.0[0], p.0[1], p.0[2]]).collect());
    if picture.pixels().any(|p| p.0[3] < 255) {
        let mut mask = Stream::new(base("DeviceGray"), picture.pixels().map(|p| p.0[3]).collect());
        mask.compress()?;
        colors.dict.set("SMask", doc.add_object(mask));
    }
    colors.compress()?;
    Ok(doc.add_object(colors))
}

/// Draws a picture on a page. The place is in points from the shown top left.
pub fn place_picture(doc: &mut Document, page: &PageBox, picture: ObjectId, x: f32, y: f32, w: f32, h: f32) -> Result<()> {
    let name = format!("TsImage{}", picture.0);
    add_resource(doc, page.id, "XObject", &name, picture)?;
    draw_over(doc, page, format!("q {w} 0 0 {} {x} {} cm /{name} Do Q", -h, y + h).as_bytes())
}

pub fn helvetica(doc: &mut Document) -> ObjectId {
    let font = dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica", "Encoding" => "WinAnsiEncoding" };
    let known = doc.objects.iter().find(|(_, object)| object.as_dict().is_ok_and(|dict| *dict == font)).map(|(id, _)| *id);
    known.unwrap_or_else(|| doc.add_object(font))
}

pub const FONT: &str = "TsHelv";

/// Text in the Western encoding that every PDF reader has a font for.
fn win_ansi(text: &str) -> Option<Vec<u8>> {
    const HIGH: &str = "€\u{81}‚ƒ„…†‡ˆ‰Š‹Œ\u{8d}Ž\u{8f}\u{90}‘’“”•–—˜™š›œ\u{9d}žŸ";
    text.chars()
        .map(|c| match c {
            ' '..='~' | '\u{a0}'..='ÿ' => Some(c as u32 as u8),
            c if c.is_control() => None,
            c => HIGH.chars().position(|h| h == c).map(|i| 0x80 + i as u8),
        })
        .collect()
}

/// One line of text in coordinates that go down. Letters outside the Western set are drawn as shapes.
/// The page or form needs the [`FONT`] resource.
pub fn text_ops(text: &str, size: f32, x: f32, y: f32, color: Rgb) -> Result<Vec<u8>> {
    let Some(bytes) = win_ansi(text) else {
        return draw::svg_pdf(&draw::text_svg(text, Face::Page, size, x, y, color), (1000., 1000.));
    };
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let [r, g, b] = color.map(|v| f32::from(v) / 255.);
    Ok(format!("BT {r:.3} {g:.3} {b:.3} rg /{FONT} {size} Tf 1 0 0 -1 {x} {y} Tm <{hex}> Tj ET\n").into_bytes())
}

/// Draws the marks into their pages: text and lines as vectors, pictures with their transparency.
pub fn add_marks<'a>(doc: &mut Document, boxes: &[PageBox], marks: impl Iterator<Item = &'a Mark>) -> Result<()> {
    for mark in marks {
        let page = boxes.get(mark.page).context("this page is gone")?;
        let (size, area) = (page.size(), mark.area());
        let (x, y) = (area.x0 * size.0, area.y0 * size.1);
        match &mark.shape {
            Shape::Picture(picture) => {
                let picture = add_picture(doc, picture)?;
                place_picture(doc, page, picture, x, y, area.w() * size.0, area.h() * size.1)?;
            }
            Shape::Text(Face::Page) => {
                let mut ops = Vec::new();
                for (i, line) in mark.text.lines().enumerate() {
                    ops.extend(text_ops(line, mark.size, x, y + mark.size * (0.98 + LINE * i as f32), mark.color)?);
                }
                let font = helvetica(doc);
                add_resource(doc, page.id, "Font", FONT, font)?;
                draw_over(doc, page, &ops)?;
            }
            Shape::Field(_) | Shape::Cover { .. } => {}
            _ => draw_over(doc, page, &draw::mark_pdf(mark, size)?)?,
        }
    }
    Ok(())
}

/// Turns the chosen annotations into part of the page.
pub fn flatten(doc: &mut Document, page: ObjectId, which: impl Fn(&Dictionary) -> bool) -> Result<()> {
    let Some(annots) = resolve(doc, page, b"Annots").and_then(|annots| annots.as_array().ok().cloned()) else { return Ok(()) };
    let (mut keep, mut ops) = (Vec::new(), String::new());
    for annot in annots {
        let Ok(dict) = doc.dereference(&annot).map(|(_, object)| object.as_dict().cloned().unwrap_or_default()) else { continue };
        if !which(&dict) {
            keep.push(annot);
            continue;
        }
        const HIDDEN: i64 = 2 | 32;
        if dict.get_deref(b"F", doc).and_then(Object::as_i64).unwrap_or(0) & HIDDEN != 0 {
            continue;
        }
        let Some(look) = appearance(doc, &dict) else { continue };
        let Some(rect) = dict.get(b"Rect").ok().and_then(|r| rect_of(doc, r)) else { continue };
        let Ok(form) = doc.get_object(look).and_then(Object::as_stream) else { continue };
        let Some(bbox) = form.dict.get(b"BBox").ok().and_then(|b| rect_of(doc, b)) else { continue };
        let m = form.dict.get(b"Matrix").ok().and_then(|m| numbers::<6>(doc, m)).unwrap_or([1., 0., 0., 1., 0., 0.]);
        let corners = [(0, 1), (2, 1), (0, 3), (2, 3)].map(|(x, y)| (m[0] * bbox[x] + m[2] * bbox[y] + m[4], m[1] * bbox[x] + m[3] * bbox[y] + m[5]));
        let low = corners.iter().fold((f32::MAX, f32::MAX), |low, c| (low.0.min(c.0), low.1.min(c.1)));
        let high = corners.iter().fold((f32::MIN, f32::MIN), |high, c| (high.0.max(c.0), high.1.max(c.1)));
        if high.0 - low.0 < 1e-4 || high.1 - low.1 < 1e-4 {
            continue;
        }
        let (sx, sy) = ((rect[2] - rect[0]) / (high.0 - low.0), (rect[3] - rect[1]) / (high.1 - low.1));
        doc.get_object_mut(look)?.as_stream_mut()?.dict.set("Subtype", "Form");
        let name = format!("TsForm{}", look.0);
        add_resource(doc, page, "XObject", &name, look)?;
        ops += &format!("q {sx} 0 0 {sy} {} {} cm /{name} Do Q\n", rect[0] - low.0 * sx, rect[1] - low.1 * sy);
    }
    let dict = doc.get_dictionary_mut(page)?;
    if keep.is_empty() {
        dict.remove(b"Annots");
    } else {
        dict.set("Annots", keep);
    }
    if !ops.is_empty() {
        append(doc, page, ops.as_bytes())?;
    }
    Ok(())
}

/// Turns form answers and comments into page content, as they are shown.
fn settle(doc: &mut Document) -> Result<()> {
    let boxes = pages(doc);
    let form = super::pdf_form::read(doc, &boxes);
    super::pdf_form::fill(doc, &boxes, form.fields.iter().map(|(page, area, field)| (*page, *area, field)), true)?;
    for page in &boxes {
        flatten(doc, page.id, |annot| annot.get(b"Subtype").and_then(Object::as_name).ok() != Some(b"Popup"))?;
    }
    Ok(())
}

/// The stream an annotation is drawn with in its current state.
pub fn appearance(doc: &Document, annot: &Dictionary) -> Option<ObjectId> {
    let normal = annot.get_deref(b"AP", doc).ok()?.as_dict().ok()?.get(b"N").ok()?;
    let (id, object) = doc.dereference(normal).ok()?;
    match object {
        Object::Stream(_) => id,
        Object::Dictionary(states) => {
            let state = annot.get_deref(b"AS", doc).ok()?.as_name().ok()?;
            doc.dereference(states.get(state).ok()?).ok().filter(|(_, object)| object.as_stream().is_ok())?.0
        }
        _ => None,
    }
}

// Cropping

/// Makes pages smaller. The rest of the page is outside the paper but stays in the file.
pub fn crop(doc: &mut Document, crops: &[(PageBox, Area)]) -> Result<()> {
    for (page, area) in crops {
        let rect = reals(&page.rect(*area));
        let dict = doc.get_dictionary_mut(page.id)?;
        for key in ["BleedBox", "TrimBox", "ArtBox"] {
            dict.remove(key.as_bytes());
        }
        dict.set("MediaBox", rect.clone());
        dict.set("CropBox", rect);
    }
    Ok(())
}

/// The part of a page picture that isn't blank, with a little room around it.
pub fn printed_area(picture: &RgbaImage) -> Option<Area> {
    let (w, h) = picture.dimensions();
    let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0, 0);
    for (x, y, p) in picture.enumerate_pixels() {
        if p.0[..3].iter().any(|v| *v < 240) {
            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1));
        }
    }
    let room = w.max(h) as f32 * 0.006;
    let (w, h) = (w as f32, h as f32);
    (x1 > x0).then(|| Area { x0: ((x0 as f32 - room) / w).max(0.), y0: ((y0 as f32 - room) / h).max(0.), x1: ((x1 as f32 + room) / w).min(1.), y1: ((y1 as f32 + room) / h).min(1.) })
}

// Pictures of pages

/// Draws one page as a picture whose longer side is `side`.
pub fn page_picture(job: &Job, file: &Path, page: usize, side: u32) -> Result<RgbaImage> {
    render(job, file, page, &["-scale-to", &side.to_string()])
}

fn render(job: &Job, file: &Path, page: usize, size: &[&str]) -> Result<RgbaImage> {
    let (out, n) = (job.work(&format!("page{page}")), (page + 1).to_string());
    job.exec(Command::new("pdftoppm").args(["-png", "-pngcompression", "1", "-singlefile", "-cropbox", "-f", &n, "-l", &n]).args(size).arg(file).arg(&out))?;
    let png = out.with_extension("png");
    let picture = draw::read_png(&png).with_context(|| format!("could not draw page {n}"))?;
    let _ = std::fs::remove_file(png);
    Ok(picture)
}

/// Every page as a small picture, in order.
fn small_pictures(job: &Job, file: &Path, prefix: &str) -> Result<BTreeMap<usize, PathBuf>> {
    job.exec(Command::new("pdftoppm").args(["-png", "-pngcompression", "1", "-cropbox", "-forcenum", "-r", "40"]).arg(file).arg(job.work(prefix)))?;
    let mut found = BTreeMap::new();
    for path in std::fs::read_dir(job.work(""))?.flatten().map(|entry| entry.path()) {
        let name = format::file_name(&path);
        if let Some(n) = name.strip_prefix(prefix).and_then(|rest| rest.strip_prefix('-')?.strip_suffix(".png")?.parse::<usize>().ok()) {
            found.insert(n - 1, path);
        }
    }
    Ok(found)
}

// Finding text

pub struct Word {
    pub page: usize,
    pub area: Area,
    pub text: String,
}

/// Every word in a PDF and where it is shown, answers in form fields and typed comments included.
pub fn words(job: &Job, doc: &Document) -> Result<Vec<Word>> {
    let mut doc = doc.clone();
    settle(&mut doc)?;
    let file = job.work("words.pdf");
    save(&mut doc, &file)?;
    let sizes: Vec<_> = pages(&doc).iter().map(PageBox::size).collect();
    let listing = job.exec(Command::new("pdftotext").args(["-bbox", "-cropbox"]).arg(file).arg("-"))?;
    Ok(parse_words(&listing, &sizes))
}

/// The sizes are of the pages as shown. The listing gives those of turned pages the wrong way round.
fn parse_words(listing: &str, sizes: &[(f32, f32)]) -> Vec<Word> {
    let value = |line: &str, key: &str| -> Option<f32> {
        let rest = line.split_once(&format!("{key}=\""))?.1;
        rest.split_once('"')?.0.parse().ok()
    };
    let (mut found, mut page, mut size) = (Vec::new(), 0usize, (1., 1.));
    for line in listing.lines().map(str::trim) {
        if line.starts_with("<page ") {
            page += 1;
            size = sizes.get(page - 1).copied().unwrap_or((1., 1.));
        } else if line.starts_with("<word ") {
            let (Some(x0), Some(y0), Some(x1), Some(y1)) = (value(line, "xMin"), value(line, "yMin"), value(line, "xMax"), value(line, "yMax")) else { continue };
            let Some(text) = line.split_once('>').and_then(|(_, rest)| rest.strip_suffix("</word>")) else { continue };
            let text = text.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'").replace("&apos;", "'").replace("&amp;", "&");
            found.push(Word { page: page.max(1) - 1, area: Area { x0: x0 / size.0, y0: y0 / size.1, x1: x1 / size.0, y1: y1 / size.1 }, text });
        }
    }
    found
}

/// The words that hold any part of the text, whole, ignoring case and line breaks. One entry per match and line.
pub fn find_text(words: &[Word], query: &str) -> Vec<(usize, Area)> {
    let fold = |text: &str| -> Vec<char> { text.chars().flat_map(char::to_lowercase).map(|c| if matches!(c, '’' | '‘') { '\'' } else { c }).collect() };
    let query = fold(&query.split_whitespace().collect::<Vec<_>>().join(" "));
    if query.is_empty() {
        return Vec::new();
    }
    let mut found: Vec<(usize, Area)> = Vec::new();
    for page in words.chunk_by(|a, b| a.page == b.page) {
        let (mut text, mut owner) = (Vec::new(), Vec::new());
        for (i, word) in page.iter().enumerate() {
            let chars = fold(&word.text);
            owner.extend(std::iter::repeat_n(i, chars.len() + 1));
            text.extend(chars);
            text.push(' ');
        }
        let mut at = 0;
        while at + query.len() <= text.len() {
            if text[at..at + query.len()] != query[..] {
                at += 1;
                continue;
            }
            let mut run: Option<Area> = None;
            for word in &page[owner[at]..=owner[at + query.len() - 1]] {
                let next = word.area;
                // Words side by side share a box. A new line starts another.
                match &mut run {
                    Some(area) if next.x0 >= area.x0 && next.y0 < area.y1 && next.y1 > area.y0 => {
                        *area = Area { x0: area.x0, y0: area.y0.min(next.y0), x1: area.x1.max(next.x1), y1: area.y1.max(next.y1) };
                    }
                    _ => found.extend(run.replace(next).map(|area| (word.page, area))),
                }
            }
            found.extend(run.map(|area| (page[0].page, area)));
            at += query.len();
        }
    }
    found
}

// Redacting

const REDACT_DPI: f32 = 200.;

/// Builds a new PDF in which the pages with areas are pictures with those areas painted black, and
/// every other page keeps its text. Only what the other pages show is copied: metadata, attachments,
/// comments, form values, scripts and earlier versions of the file never reach the new one.
/// Returns how many other pages also had to become pictures.
pub fn redact(job: &Job, source: &Document, areas: &BTreeMap<usize, Vec<Area>>, language: Option<&str>, out: &Path) -> Result<usize> {
    let file = &job.input().safe;
    let boxes = pages(source);
    let mut source = source.clone();
    let layers = hidden_layers(&source);
    let mut pictures: BTreeSet<usize> = areas.keys().copied().collect();
    settle(&mut source)?;
    let settled = job.work("settled.pdf");
    if pictures.len() < boxes.len() {
        save(&mut source.clone(), &settled)?;
    }
    let mut ready: HashMap<usize, Document> = HashMap::new();
    for round in 0..2 {
        let mut doc = Document::with_version("1.7");
        let root = doc.new_object_id();
        let mut kids = Vec::new();
        for (i, page) in boxes.iter().enumerate() {
            job.progress((i as f32 / boxes.len() as f32 + round as f32) / 2. * 0.9);
            if !pictures.contains(&i) {
                let (max, before) = (doc.max_id, doc.objects.len());
                match Copier::new(&source, &mut doc, layers).page(page, root) {
                    Ok(id) => {
                        kids.push(Object::Reference(id));
                        continue;
                    }
                    Err(_) => {
                        // Too unusual to copy safely, so it becomes a picture too.
                        doc.objects.retain(|id, _| id.0 <= max);
                        debug_assert_eq!(doc.objects.len(), before);
                        pictures.insert(i);
                    }
                }
            }
            if let std::collections::hash_map::Entry::Vacant(slot) = ready.entry(i) {
                slot.insert(picture_page(job, file, i, page, areas.get(&i).map_or(&[], Vec::as_slice), language)?);
            }
            let made = &ready[&i];
            let from = page_box(made, made.get_pages()[&1]);
            kids.push(Object::Reference(Copier::new(made, &mut doc, false).page(&from, root)?));
        }
        doc.set_object(root, dictionary! { "Type" => "Pages", "Count" => kids.len() as i64, "Kids" => kids });
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root });
        doc.trailer.set("Root", catalog);
        save(&mut doc, out)?;

        // Copied pages must look as they did. One that doesn't is redone as a picture.
        let changed: Vec<usize> = if pictures.len() == boxes.len() {
            Vec::new()
        } else {
            let (old, new) = (small_pictures(job, &settled, "old")?, small_pictures(job, out, "new")?);
            (0..boxes.len()).filter(|i| !pictures.contains(i) && !old.get(i).zip(new.get(i)).is_some_and(|(a, b)| looks_same(a, b))).collect()
        };
        if changed.is_empty() {
            job.progress(1.);
            return Ok(pictures.len() - areas.len());
        }
        pictures.extend(changed);
    }
    bail!("This PDF could not be redacted without changing its other pages")
}

fn looks_same(a: &Path, b: &Path) -> bool {
    let (Ok(a), Ok(b)) = (draw::read_png(a), draw::read_png(b)) else { return false };
    if a.dimensions() != b.dimensions() {
        return false;
    }
    let off = a.pixels().zip(b.pixels()).filter(|(a, b)| a.0.iter().zip(b.0).any(|(a, b)| a.abs_diff(b) > 48)).count();
    off <= 3 + a.len() / 4 / 2000
}

/// A PDF of one page that is a picture, with the areas painted over before it is made.
fn picture_page(job: &Job, file: &Path, ix: usize, page: &PageBox, areas: &[Area], language: Option<&str>) -> Result<Document> {
    let (w, h) = page.size();
    let dpi = REDACT_DPI.min(12_000. * 72. / w.max(h));
    let mut picture = render(job, file, ix, &["-r", &dpi.to_string()])?;
    let (pw, ph) = picture.dimensions();
    for area in areas {
        let (x0, y0, x1, y1) = draw::pixels(*area, pw, ph);
        for y in y0.saturating_sub(1)..(y1 + 1).min(ph) {
            for x in x0.saturating_sub(1)..(x1 + 1).min(pw) {
                picture.put_pixel(x, y, Rgba([0, 0, 0, 255]));
            }
        }
    }
    let mut doc = Document::with_version("1.7");
    let root = doc.new_object_id();
    let image = add_picture(&mut doc, &picture)?;
    // Photos are far smaller as JPEG. Pages of text are smaller, and sharper, without it.
    if doc.get_object(image)?.as_stream()?.content.len() > 1_200_000 {
        let (png, jpg) = (job.work("redacted.png"), job.work("redacted.jpg"));
        std::fs::write(&png, draw::png(&picture)?)?;
        job.exec(Command::new("magick").arg(&png).args(["-alpha", "off", "-quality", "88"]).arg(&jpg))?;
        let stream = doc.get_object_mut(image)?.as_stream_mut()?;
        stream.content = std::fs::read(&jpg)?;
        stream.dict.set("Filter", "DCTDecode");
        stream.dict.set("Length", stream.content.len() as i64);
        stream.dict.remove(b"DecodeParms");
    }
    let content = doc.add_object(Stream::new(Dictionary::new(), format!("q {w} 0 0 {h} 0 0 cm /Im0 Do Q").into_bytes()));
    let mut fonts = Dictionary::new();
    let mut contents = vec![Object::Reference(content)];
    if let Some(language) = language {
        // Reads the painted picture, so only words that can still be seen come back as text.
        let (png, base) = (job.work("read.png"), job.work("read"));
        std::fs::write(&png, draw::png(&picture)?)?;
        job.exec(tesseract(2).arg(&png).arg(&base).args(["-l", language, "--dpi", &(dpi.round() as u32).to_string(), "-c", "textonly_pdf=1", "pdf"]))?;
        let text = Document::load(base.with_extension("pdf")).context("Tesseract made no text layer")?;
        let page = page_box(&text, *text.get_pages().values().next().context("Tesseract made no text layer")?);
        let copied = Copier::new(&text, &mut doc, false).page(&page, root)?;
        let (tw, th) = page.size();
        let copied = doc.objects.remove(&copied).context("Tesseract made no text layer")?;
        let copied = copied.as_dict()?;
        if let Ok(Object::Dictionary(found)) = copied.get(b"Resources").and_then(Object::as_dict).and_then(|r| r.get(b"Font")) {
            fonts = found.clone();
        }
        contents.push(Object::Reference(doc.add_object(Stream::new(Dictionary::new(), format!("q {} 0 0 {} 0 0 cm", w / tw, h / th).into_bytes()))));
        contents.push(copied.get(b"Contents")?.clone());
        contents.push(Object::Reference(doc.add_object(Stream::new(Dictionary::new(), b"\nQ".to_vec()))));
    }
    let resources = dictionary! { "XObject" => dictionary! { "Im0" => image }, "Font" => fonts };
    let id = doc.add_object(dictionary! { "Type" => "Page", "Parent" => root, "MediaBox" => reals(&[0., 0., w, h]), "Contents" => contents, "Resources" => resources });
    doc.set_object(root, dictionary! { "Type" => "Pages", "Count" => 1, "Kids" => vec![Object::Reference(id)] });
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root });
    doc.trailer.set("Root", catalog);
    Ok(doc)
}

/// Whether the document has layers that are switched off.
fn hidden_layers(doc: &Document) -> bool {
    let Some(layers) = doc.catalog().ok().and_then(|catalog| catalog.get_deref(b"OCProperties", doc).ok()?.as_dict().ok()) else { return false };
    let Some(shown) = layers.get_deref(b"D", doc).ok().and_then(|d| d.as_dict().ok()) else { return true };
    let off = shown.get_deref(b"OFF", doc).ok().and_then(|off| off.as_array().ok()).is_some_and(|off| !off.is_empty());
    off || shown.get_deref(b"BaseState", doc).and_then(Object::as_name).is_ok_and(|state| state != b"ON")
}

/// Copies pages into another document with only what they draw.
struct Copier<'a> {
    from: &'a Document,
    to: &'a mut Document,
    done: HashMap<ObjectId, ObjectId>,
    /// Refuse anything on a layer, since a hidden one would become visible.
    refuse_layers: bool,
}

type Names = HashMap<&'static str, HashSet<Vec<u8>>>;

impl<'a> Copier<'a> {
    fn new(from: &'a Document, to: &'a mut Document, refuse_layers: bool) -> Self {
        Self { from, to, done: HashMap::new(), refuse_layers }
    }

    fn page(&mut self, page: &PageBox, parent: ObjectId) -> Result<ObjectId> {
        let content = self.content(page.id)?;
        let resources = inherited(self.from, page.id, b"Resources").and_then(|r| self.from.dereference(&r).ok()?.1.as_dict().ok().cloned()).unwrap_or_default();
        let resources = self.resources(&resources, &[&content])?;
        let mut dict = dictionary! { "Type" => "Page", "Parent" => parent, "MediaBox" => reals(&page.area), "Rotate" => page.rotate, "Resources" => resources };
        for key in ["Group", "UserUnit"] {
            if let Ok(value) = self.from.get_dictionary(page.id)?.get(key.as_bytes()) {
                let value = self.object(value)?;
                dict.set(key, value);
            }
        }
        dict.set("Contents", self.to.add_object(Stream::new(Dictionary::new(), content)));
        Ok(self.to.add_object(dict))
    }

    fn content(&self, page: ObjectId) -> Result<Vec<u8>> {
        let mut all = Vec::new();
        let Ok(contents) = self.from.get_dictionary(page)?.get(b"Contents") else { return Ok(all) };
        let parts = match self.from.dereference(contents)?.1 {
            Object::Array(parts) => parts.clone(),
            _ => vec![contents.clone()],
        };
        for part in &parts {
            all.extend(self.from.dereference(part)?.1.as_stream()?.get_plain_content()?);
            all.push(b'\n');
        }
        Ok(all)
    }

    /// Adds the resource names a content stream uses, and those of forms in it that rely on its resources.
    fn used(&self, content: &[u8], resources: &Dictionary, names: &mut Names, depth: usize) -> Result<()> {
        if depth > 24 {
            bail!("too deep");
        }
        for op in Content::decode(content)?.operations {
            let kind = match op.operator.as_str() {
                "Do" => "XObject",
                "gs" => "ExtGState",
                "Tf" => "Font",
                "sh" => "Shading",
                "scn" | "SCN" => "Pattern",
                "BDC" | "DP" if self.refuse_layers && op.operands.first().and_then(|tag| tag.as_name().ok()) == Some(b"OC") => bail!("has layers"),
                _ => continue,
            };
            let name = if kind == "Font" { op.operands.first() } else { op.operands.last() };
            let Some(name) = name.and_then(|name| name.as_name().ok()) else { continue };
            if !names.entry(kind).or_default().insert(name.to_vec()) || kind != "XObject" {
                continue;
            }
            let form = resources.get_deref(b"XObject", self.from).and_then(Object::as_dict).and_then(|group| group.get_deref(name, self.from)).and_then(Object::as_stream);
            if let Ok(form) = form
                && form.dict.get(b"Subtype").and_then(Object::as_name).ok() == Some(b"Form")
                && !form.dict.has(b"Resources")
            {
                self.used(&form.get_plain_content()?, resources, names, depth + 1)?;
            }
        }
        Ok(())
    }

    /// Only the entries the content uses. Files often share one list between all pages, removed ones included.
    fn resources(&mut self, resources: &Dictionary, contents: &[&[u8]]) -> Result<Dictionary> {
        let mut names = Names::new();
        for content in contents {
            self.used(content, resources, &mut names, 0)?;
        }
        let mut out = Dictionary::new();
        for kind in ["XObject", "ExtGState", "Font", "Shading", "Pattern", "ColorSpace"] {
            let Ok(group) = resources.get_deref(kind.as_bytes(), self.from).and_then(Object::as_dict) else { continue };
            let mut kept = Dictionary::new();
            for (name, value) in group.iter() {
                if kind == "ColorSpace" || names.get(kind).is_some_and(|names| names.contains(name)) {
                    kept.set(name.clone(), self.object(value)?);
                }
            }
            if !kept.is_empty() {
                out.set(kind, kept);
            }
        }
        Ok(out)
    }

    fn object(&mut self, object: &Object) -> Result<Object> {
        Ok(match object {
            Object::Reference(id) => {
                if let Some(id) = self.done.get(id) {
                    return Ok(Object::Reference(*id));
                }
                let Ok(target) = self.from.get_object(*id) else { return Ok(Object::Null) };
                if target.type_name().is_ok_and(|kind| [b"Page".as_slice(), b"Pages", b"Catalog", b"Annot", b"Filespec", b"EmbeddedFile"].contains(&kind)) {
                    return Ok(Object::Null);
                }
                let new = self.to.new_object_id();
                self.done.insert(*id, new);
                let copy = self.object(target)?;
                self.to.set_object(new, copy);
                Object::Reference(new)
            }
            Object::Array(items) => Object::Array(items.iter().map(|item| self.object(item)).collect::<Result<_>>()?),
            Object::Dictionary(dict) => {
                let mut copy = self.dict(dict)?;
                // Letters drawn by content streams of their own.
                if dict.get(b"Subtype").and_then(Object::as_name).ok() == Some(b"Type3") {
                    let glyphs = dict.get_deref(b"CharProcs", self.from)?.as_dict()?;
                    let contents = glyphs.iter().map(|(_, glyph)| Ok(self.from.dereference(glyph)?.1.as_stream()?.get_plain_content()?)).collect::<Result<Vec<_>>>()?;
                    self.prune(dict, &mut copy, &contents.iter().map(Vec::as_slice).collect::<Vec<_>>())?;
                }
                Object::Dictionary(copy)
            }
            Object::Stream(stream) => {
                let mut dict = self.dict(&stream.dict)?;
                let form = stream.dict.get(b"Subtype").and_then(Object::as_name).ok() == Some(b"Form");
                if form || stream.dict.has(b"PatternType") {
                    self.prune(&stream.dict, &mut dict, &[&stream.get_plain_content()?])?;
                }
                let mut copy = Stream::new(dict, stream.content.clone());
                copy.allows_compression = stream.allows_compression;
                Object::Stream(copy)
            }
            other => other.clone(),
        })
    }

    fn prune(&mut self, from: &Dictionary, to: &mut Dictionary, contents: &[&[u8]]) -> Result<()> {
        if let Ok(resources) = from.get_deref(b"Resources", self.from).and_then(Object::as_dict) {
            let resources = self.resources(resources, contents)?;
            to.set("Resources", resources);
        }
        Ok(())
    }

    fn dict(&mut self, dict: &Dictionary) -> Result<Dictionary> {
        const PRIVATE: &[&[u8]] =
            &[b"Metadata", b"PieceInfo", b"StructParent", b"StructParents", b"AF", b"Parent", b"P", b"LastModified", b"Resources", b"OPI", b"OC", b"Thumb", b"Info", b"Measure", b"PtData", b"Alternates"];
        if self.refuse_layers && dict.has(b"OC") {
            bail!("has layers");
        }
        let mut copy = Dictionary::new();
        for (key, value) in dict.iter() {
            if !PRIVATE.contains(&key.as_slice()) {
                copy.set(key.clone(), self.object(value)?);
            }
        }
        Ok(copy)
    }
}

// New orders

/// A page to keep: which document, which page in it, and how far to turn it clockwise.
#[derive(Clone, Copy, PartialEq)]
pub struct Pick {
    pub source: usize,
    pub page: usize,
    pub turn: i64,
}

fn each_reference(object: &mut Object, act: &mut impl FnMut(&mut Object)) {
    match object {
        Object::Reference(_) => act(object),
        Object::Array(items) => items.iter_mut().for_each(|item| each_reference(item, act)),
        Object::Dictionary(dict) => dict.iter_mut().for_each(|(_, value)| each_reference(value, act)),
        Object::Stream(stream) => stream.dict.iter_mut().for_each(|(_, value)| each_reference(value, act)),
        _ => {}
    }
}

/// Builds a PDF of the picked pages. The first document's bookmarks stay, and form fields of all of them.
pub fn assemble(sources: &[Arc<Document>], picks: &[Pick]) -> Result<Document> {
    if picks.is_empty() {
        bail!("There are no pages left to save");
    }
    let mut used: Vec<usize> = picks.iter().map(|pick| pick.source).collect();
    used.sort_unstable();
    used.dedup();
    let mut doc = (*sources[used[0]]).clone();
    let mut page_ids: HashMap<usize, Vec<ObjectId>> = HashMap::from([(used[0], doc.get_pages().into_values().collect())]);
    let mut forms = Vec::new();
    for &source in &used[1..] {
        let mut other = (*sources[source]).clone();
        let offset = doc.max_id;
        let shift = |id: ObjectId| (id.0 + offset, id.1);
        page_ids.insert(source, other.get_pages().into_values().map(shift).collect());
        let mut form = other.catalog().ok().and_then(|catalog| catalog.get_deref(b"AcroForm", &other).ok()?.as_dict().ok().cloned()).map(Object::Dictionary);
        let mut act = |object: &mut Object| {
            if let Object::Reference(id) = object {
                *id = shift(*id);
            }
        };
        form.iter_mut().for_each(|form| each_reference(form, &mut act));
        forms.extend(form);
        for (id, mut object) in std::mem::take(&mut other.objects) {
            each_reference(&mut object, &mut act);
            doc.objects.insert(shift(id), object);
        }
        doc.max_id = offset + other.max_id;
    }

    let root = doc.new_object_id();
    let mut kids = Vec::new();
    for pick in picks {
        let id = page_ids[&pick.source][pick.page];
        let turn = page_box(&doc, id).rotate + pick.turn;
        let values: Vec<_> = [b"Resources".as_slice(), b"MediaBox", b"CropBox"].into_iter().filter_map(|key| Some((key, inherited(&doc, id, key)?))).collect();
        let page = doc.get_dictionary_mut(id)?;
        for (key, value) in values {
            page.set(key, value);
        }
        page.set("Rotate", turn.rem_euclid(360));
        kids.push(id);
    }
    for id in &kids {
        doc.get_dictionary_mut(*id)?.set("Parent", root);
    }

    // Removed pages go for real, along with every link to them and the form fields on them.
    let kept: HashSet<ObjectId> = kids.iter().copied().collect();
    let mut gone: HashSet<ObjectId> = page_ids.values().flatten().copied().filter(|id| !kept.contains(id)).collect();
    let removed = !gone.is_empty();
    for id in gone.clone() {
        if let Some(Object::Array(annots)) = resolve(&doc, id, b"Annots") {
            gone.extend(annots.iter().filter_map(|annot| annot.as_reference().ok()));
        }
    }
    for id in &gone {
        doc.objects.remove(id);
    }
    let mut act = |object: &mut Object| {
        if object.as_reference().is_ok_and(|id| gone.contains(&id)) {
            *object = Object::Null;
        }
    };
    doc.objects.values_mut().chain(&mut forms).for_each(|object| each_reference(object, &mut act));
    for object in doc.objects.values_mut().chain(&mut forms) {
        if let Ok(dict) = object.as_dict_mut() {
            for key in [b"Fields".as_slice(), b"Kids"] {
                if let Ok(Object::Array(items)) = dict.get_mut(key) {
                    items.retain(|item| !item.is_null());
                }
            }
        }
    }

    let count = kids.len() as i64;
    doc.set_object(root, dictionary! { "Type" => "Pages", "Count" => count, "Kids" => kids.into_iter().map(Object::Reference).collect::<Vec<_>>() });
    let fields = merged_form(&mut doc, forms);
    let catalog = doc.catalog_mut()?;
    catalog.set("Pages", root);
    catalog.remove(b"PageLabels");
    if removed || used.len() > 1 {
        catalog.remove(b"StructTreeRoot");
        catalog.remove(b"MarkInfo");
    }
    if let Some(fields) = fields {
        catalog.set("AcroForm", fields);
    }
    Ok(doc)
}

fn merged_form(doc: &mut Document, forms: Vec<Object>) -> Option<Dictionary> {
    if forms.is_empty() {
        return None;
    }
    let mut form = doc.catalog().ok().and_then(|catalog| catalog.get_deref(b"AcroForm", doc).ok()?.as_dict().ok().cloned()).unwrap_or_default();
    let list = |doc: &Document, form: &Dictionary| form.get_deref(b"Fields", doc).and_then(Object::as_array).cloned().unwrap_or_default();
    let name = |doc: &Document, field: &Object| Some(resolve(doc, field.as_reference().ok()?, b"T")?.as_str().ok()?.to_vec());
    let mut fields = list(doc, &form);
    let mut taken: HashSet<Vec<u8>> = fields.iter().filter_map(|field| name(doc, field)).collect();
    for (i, other) in forms.iter().filter_map(|form| form.as_dict().ok()).enumerate() {
        for field in list(doc, other) {
            // Fields with one name share one value, so clashes get a new name.
            if let (Some(old), Ok(id)) = (name(doc, &field), field.as_reference())
                && !taken.insert(old.clone())
                && !old.starts_with(b"\xfe\xff")
            {
                let new = [old, format!("_{}", i + 2).into_bytes()].concat();
                taken.insert(new.clone());
                if let Ok(dict) = doc.get_dictionary_mut(id) {
                    dict.set("T", Object::string_literal(new));
                }
            }
            fields.push(field);
        }
        for key in [b"DR".as_slice(), b"DA"] {
            if let (false, Ok(value)) = (form.has(key), other.get(key)) {
                form.set(key, value.clone());
            }
        }
    }
    form.remove(b"XFA");
    form.set("Fields", fields);
    Some(form)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::{Cancel, with_job};
    use crate::options::Opts;

    fn stream(doc: &mut Document, text: &str) -> ObjectId {
        let mut stream = Stream::new(Dictionary::new(), text.as_bytes().to_vec());
        stream.compress().unwrap();
        doc.add_object(stream)
    }

    /// Two pages that share one resource list. The secret is on page one, in a form only that page draws,
    /// in the metadata, an attachment, a comment, a form value and an older version of the file.
    fn secret_pdf(path: &Path) {
        let mut doc = Document::with_version("1.5");
        let root = doc.new_object_id();
        let font = helvetica(&mut doc);
        let shared = doc.new_object_id();
        let mut form = Stream::new(
            dictionary! { "Type" => "XObject", "Subtype" => "Form", "BBox" => reals(&[0., 0., 600., 800.]), "Resources" => shared },
            b"BT /F1 20 Tf 60 500 Td (SECRETFORM) Tj ET".to_vec(),
        );
        form.compress().unwrap();
        let form = doc.add_object(form);
        doc.set_object(shared, dictionary! { "Font" => dictionary! { "F1" => font }, "XObject" => dictionary! { "Fm1" => form } });
        let one = stream(&mut doc, "BT /F1 20 Tf 60 700 Td (SECRETNAME is here) Tj ET /Fm1 Do");
        let two_text = stream(&mut doc, "BT /F1 20 Tf 60 700 Td (SECRETNAME before the edit) Tj ET");
        let secret = || Object::string_literal("SECRETNAME");
        let note = doc.add_object(dictionary! { "Type" => "Annot", "Subtype" => "Text", "Rect" => reals(&[10., 10., 30., 30.]), "Contents" => secret() });
        let field = doc.add_object(dictionary! { "Type" => "Annot", "Subtype" => "Widget", "FT" => "Tx", "T" => secret(), "V" => secret(), "Rect" => reals(&[10., 40., 190., 60.]) });
        let hidden = doc.add_object(dictionary! { "Type" => "Annot", "Subtype" => "Widget", "FT" => "Tx", "F" => 2, "T" => secret(), "V" => secret(), "Rect" => reals(&[10., 40., 190., 60.]) });
        let page = |content: ObjectId, annots: Vec<Object>| {
            dictionary! { "Type" => "Page", "Parent" => root, "MediaBox" => reals(&[0., 0., 600., 800.]), "Resources" => shared, "Contents" => content, "Annots" => annots }
        };
        let (one, two) = (doc.add_object(page(one, vec![field.into()])), doc.add_object(page(two_text, vec![note.into(), hidden.into()])));
        doc.set_object(root, dictionary! { "Type" => "Pages", "Count" => 2, "Kids" => vec![Object::Reference(one), Object::Reference(two)] });
        let attached = stream(&mut doc, "SECRETNAME");
        let file = doc.add_object(dictionary! { "Type" => "Filespec", "F" => secret(), "EF" => dictionary! { "F" => attached } });
        let metadata = stream(&mut doc, "SECRETNAME");
        let catalog = doc.add_object(dictionary! {
            "Type" => "Catalog", "Pages" => root, "Metadata" => metadata,
            "Names" => dictionary! { "EmbeddedFiles" => dictionary! { "Names" => vec![secret(), file.into()] } },
            "AcroForm" => dictionary! { "Fields" => vec![Object::Reference(field), hidden.into()] },
        });
        doc.trailer.set("Root", catalog);
        let info = doc.add_object(dictionary! { "Title" => secret() });
        doc.trailer.set("Info", info);
        doc.save(path).unwrap();
        // An edit adds the new text of page two at the end and leaves the old one in the file.
        let mut bytes = std::fs::read(path).unwrap();
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let previous = text.rsplit("startxref").next().unwrap().split_whitespace().next().unwrap().to_string();
        let (at, line) = (bytes.len() + 1, "BT /F1 20 Tf 60 700 Td (Public words stay) Tj ET");
        bytes.extend(format!("\n{} 0 obj\n<< /Length {} >>\nstream\n{line}\nendstream\nendobj\n", two_text.0, line.len()).bytes());
        let table = bytes.len();
        bytes.extend(
            format!("xref\n{} 1\n{at:010} 00000 n \ntrailer\n<< /Size {} /Root {} 0 R /Info {} 0 R /Prev {previous} >>\nstartxref\n{table}\n%%EOF\n", two_text.0, doc.max_id + 1, catalog.0, info.0).bytes(),
        );
        std::fs::write(path, bytes).unwrap();
    }

    /// Everything readable in the file, with all streams unpacked.
    fn everything(path: &Path) -> String {
        let mut all = std::fs::read(path).unwrap();
        for object in Document::load(path).unwrap().objects.values() {
            if let Ok(stream) = object.as_stream() {
                all.extend(stream.get_plain_content().unwrap_or_default());
            }
            all.extend(format!("{object:?}").bytes());
        }
        String::from_utf8_lossy(&all).into_owned()
    }

    #[test]
    fn redacted_text_is_gone_for_good() {
        let dir = tempfile::tempdir().unwrap();
        let (file, out) = (dir.path().join("in.pdf"), dir.path().join("out.pdf"));
        secret_pdf(&file);
        assert!(everything(&file).contains("SECRETNAME") && everything(&file).contains("SECRETFORM"));
        let text = with_job(std::slice::from_ref(&file), &Opts::default(), &Cancel::default(), &|_| {}, dir.path(), |job| {
            let found = find_text(&words(job, &open(&job.input().safe)?)?, "secretname");
            let mut areas: BTreeMap<usize, Vec<Area>> = BTreeMap::new();
            for (page, area) in found {
                areas.entry(page).or_default().push(area);
            }
            assert_eq!(areas.keys().copied().collect::<Vec<_>>(), [0], "only page one shows the name");
            assert_eq!(areas[&0].len(), 2, "the name on the page and in the form");
            assert_eq!(redact(job, &open(&job.input().safe)?, &areas, None, &out)?, 0);
            let area = areas[&0][0];
            let picture = page_picture(job, &out, 0, 800)?;
            let middle = picture.get_pixel(((area.x0 + area.x1) / 2. * picture.width() as f32) as u32, ((area.y0 + area.y1) / 2. * picture.height() as f32) as u32);
            assert_eq!(middle.0, [0, 0, 0, 255], "the name is painted over");
            job.exec(Command::new("pdftotext").arg(&out).arg("-"))
        })
        .unwrap();
        assert_eq!(text.replace('\u{c}', "").trim(), "Public words stay");
        let all = everything(&out);
        for gone in ["SECRET", "EmbeddedFile", "Metadata", "AcroForm", "Annot"] {
            assert!(!all.contains(gone), "{gone} is still in the file");
        }
        let hidden: String = "SECRETNAME".bytes().map(|b| format!("{b:02X}")).collect();
        assert!(!all.to_uppercase().contains(&hidden));
    }

    #[test]
    fn places_survive_rotation_and_offsets() {
        for rotate in [0, 90, 180, 270] {
            let page = PageBox { id: (1, 0), area: [100., 50., 400., 850.], rotate };
            let area = Area { x0: 0.1, y0: 0.2, x1: 0.4, y1: 0.9 };
            let back = page.area_of(page.rect(area));
            for (a, b) in [(area.x0, back.x0), (area.y0, back.y0), (area.x1, back.x1), (area.y1, back.y1)] {
                assert!((a - b).abs() < 1e-4, "{rotate}: {area:?} became {back:?}");
            }
        }
        // The shown top left corner of a page turned right is its bottom left.
        let page = PageBox { id: (1, 0), area: [100., 50., 400., 850.], rotate: 90 };
        assert_eq!(page.rect(Area { x0: 0., y0: 0., x1: 0.5, y1: 0.5 }), [100., 50., 250., 450.]);
    }

    #[test]
    fn found_text_is_where_it_is_shown() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("in.pdf");
        for rotate in [0, 90, 180, 270] {
            let mut doc = Document::with_version("1.5");
            let font = helvetica(&mut doc);
            let content = doc.add_object(Stream::new(dictionary! {}, b"BT /F 20 Tf 180 640 Td (Anna) Tj ET".to_vec()));
            let tree = doc.new_object_id();
            let page = doc.add_object(dictionary! {
                "Type" => "Page", "Parent" => tree, "MediaBox" => vec![100.into(), 50.into(), 500.into(), 750.into()], "Rotate" => rotate,
                "Contents" => content, "Resources" => dictionary! { "Font" => dictionary! { "F" => font } },
            });
            doc.objects.insert(tree, dictionary! { "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1 }.into());
            let root = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => tree });
            doc.trailer.set("Root", root);
            doc.save(&file).unwrap();
            let (found, shown) = with_job(std::slice::from_ref(&file), &Opts::default(), &Cancel::default(), &|_| {}, dir.path(), |job| {
                let found = find_text(&words(job, &open(&job.input().safe)?)?, "anna");
                Ok((found[0].1, printed_area(&page_picture(job, &job.input().safe, 0, 1000)?).unwrap()))
            })
            .unwrap();
            let middle = |area: Area| ((area.x0 + area.x1) / 2., (area.y0 + area.y1) / 2.);
            let ((a, b), (c, d)) = (middle(found), middle(shown));
            assert!((a - c).abs() < 0.02 && (b - d).abs() < 0.02, "{rotate}: found at {found:?}, shown at {shown:?}");
        }
    }

    #[test]
    fn removed_pages_leave_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let (file, out) = (dir.path().join("in.pdf"), dir.path().join("out.pdf"));
        secret_pdf(&file);
        let doc = Arc::new(open(&file).unwrap());
        let pick = |source, page, turn| Pick { source, page, turn };
        let mut made = assemble(&[doc.clone(), doc], &[pick(1, 1, 90), pick(0, 1, 0)]).unwrap();
        save(&mut made, &out).unwrap();
        let made = Document::load(&out).unwrap();
        assert_eq!(pages(&made).iter().map(|page| page.rotate).collect::<Vec<_>>(), [90, 0]);
        assert!(!everything(&out).contains("is here"));
    }
}
