//! PDF form fields: reading them, filling them in, making new ones and turning answers into page content.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;

use anyhow::{Context, Result};
use lopdf::{Dictionary, Document, Object, ObjectId, Stream, decode_text_string, dictionary, text_string};

use super::draw::{Area, Face, Rgb, hex, line_width, text_svg};
use super::pdf_edit::{FONT, PageBox, appearance, flatten, helvetica, numbers, resolve, text_ops};

#[derive(Clone, PartialEq, Debug)]
pub enum Kind {
    Text { lines: bool, secret: bool, cells: bool },
    /// Checkboxes, and radio buttons, which share a name. On when the field's value is `on`.
    Tick { on: String, radio: bool },
    /// Pairs of the value to store and the text to show.
    Choice { options: Vec<(String, String)>, editable: bool },
}

#[derive(Clone, Debug)]
pub struct Field {
    pub name: String,
    pub kind: Kind,
    pub value: String,
    /// The answer in the file. `None` for a field that was placed here.
    original: Option<String>,
    widget: Option<ObjectId>,
    owner: Option<ObjectId>,
    pub locked: bool,
    pub max: Option<usize>,
    /// 0 left, 1 center, 2 right.
    align: i64,
    /// 0 picks a size that fits.
    size: f32,
    color: Rgb,
    back: Option<Rgb>,
    border: Option<Rgb>,
    border_width: f32,
    /// The file has no picture of the answer.
    bare: bool,
}

impl Field {
    pub fn new(name: String, kind: Kind) -> Self {
        Self {
            name,
            kind,
            value: String::new(),
            original: None,
            widget: None,
            owner: None,
            locked: false,
            max: None,
            align: 0,
            size: 0.,
            color: [0; 3],
            back: None,
            border: None,
            border_width: 1.,
            bare: true,
        }
    }

    pub fn is_new(&self) -> bool {
        self.original.is_none()
    }

    /// Whether the answer differs from the one in the page picture.
    pub fn changed(&self) -> bool {
        self.original.as_ref().is_some_and(|original| *original != self.value)
    }

    pub fn ticked(&self) -> bool {
        matches!(&self.kind, Kind::Tick { on, .. } if *on == self.value)
    }

    fn shown(&self) -> String {
        match &self.kind {
            Kind::Choice { options, .. } => options.iter().find(|(value, _)| *value == self.value).map_or(self.value.clone(), |(_, label)| label.clone()),
            Kind::Text { secret: true, .. } => "•".repeat(self.value.chars().count()),
            _ => self.value.clone(),
        }
    }

    /// Each line of the answer: left, baseline from the top, size and text.
    fn layout(&self, w: f32, h: f32) -> Vec<(f32, f32, f32, String)> {
        let text = self.shown();
        if text.is_empty() || w < 2. || h < 2. || matches!(self.kind, Kind::Tick { .. }) {
            return Vec::new();
        }
        let pad = 2f32.min(w / 8.);
        let room = w - pad * 2.;
        if let (Kind::Text { cells: true, .. }, Some(max)) = (&self.kind, self.max.filter(|max| *max > 0)) {
            let cell = w / max as f32;
            let size = if self.size > 0. { self.size } else { (h * 0.7).min(cell * 1.3) };
            return text
                .chars()
                .take(max)
                .enumerate()
                .map(|(i, c)| (cell * (i as f32 + 0.5) - line_width(&c.to_string(), Face::Page, size) / 2., h / 2. + size * 0.35, size, c.to_string()))
                .collect();
        }
        let left = |line: &str, size: f32| match self.align {
            1 => (w - line_width(line, Face::Page, size)) / 2.,
            2 => w - pad - line_width(line, Face::Page, size),
            _ => pad,
        };
        if !matches!(self.kind, Kind::Text { lines: true, .. }) {
            let mut size = self.size;
            if size <= 0. {
                let wide = line_width(&text, Face::Page, 10.).max(0.1) / 10.;
                size = (h * 0.68).min(14.).min(room / wide).max(3.);
            }
            return vec![(left(&text, size), h / 2. + size * 0.35, size, text)];
        }
        let mut size = if self.size > 0. { self.size } else { 11. };
        loop {
            let rows = wrap(&text, room, size);
            if self.size > 0. || size <= 4. || rows.len() as f32 * size * 1.16 + pad * 2. <= h {
                return rows.into_iter().enumerate().map(|(i, row)| (left(&row, size), pad + size * (0.92 + 1.16 * i as f32), size, row)).collect();
            }
            size -= 0.5;
        }
    }

    pub fn svg(&self, (x, y, w, h): (f32, f32, f32, f32)) -> String {
        let mut out = String::new();
        if !self.changed() && !self.is_new() {
            return out;
        }
        self.frame(w, h, &mut |shape| {
            let _ = match shape {
                Paint::Fill(color) => write!(out, "<rect x=\"{x}\" y=\"{y}\" width=\"{w}\" height=\"{h}\" fill=\"{}\"/>", hex(color)),
                Paint::Edge(color, width) => write!(
                    out,
                    "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"none\" stroke=\"{}\" stroke-width=\"{width}\"/>",
                    x + width / 2.,
                    y + width / 2.,
                    (w - width).max(0.1),
                    (h - width).max(0.1),
                    hex(color)
                ),
            };
        });
        if self.ticked() {
            let side = w.min(h);
            let (cx, cy, color) = (x + w / 2., y + h / 2., hex(self.color));
            let _ = if matches!(self.kind, Kind::Tick { radio: true, .. }) {
                write!(out, "<circle cx=\"{cx}\" cy=\"{cy}\" r=\"{}\" fill=\"{color}\"/>", side * 0.27)
            } else {
                let at = |dx: f32, dy: f32| format!("{} {}", cx + dx * side, cy + dy * side);
                write!(out, "<path d=\"M{}L{}L{}\" fill=\"none\" stroke=\"{color}\" stroke-width=\"{}\" stroke-linecap=\"round\" stroke-linejoin=\"round\"/>", at(-0.27, 0.02), at(-0.08, 0.22), at(0.29, -0.23), side * 0.12)
            };
        }
        for (left, base, size, text) in self.layout(w, h) {
            out += &text_svg(&text, Face::Page, size, x + left, y + base, self.color);
        }
        out
    }

    fn frame(&self, w: f32, h: f32, paint: &mut dyn FnMut(Paint)) {
        if let Some(back) = self.back {
            paint(Paint::Fill(back));
        }
        if let Some(border) = self.border.filter(|_| self.border_width > 0.) {
            paint(Paint::Edge(border, self.border_width.min(w.min(h) / 2.)));
        }
    }

    /// The answer as a form that annotations are drawn with, upright on a page with this rotation.
    fn draw(&self, doc: &mut Document, w: f32, h: f32, rotate: i64) -> Result<ObjectId> {
        let mut ops = Vec::new();
        if matches!(self.kind, Kind::Tick { .. }) {
            ops = super::draw::svg_pdf(&Self { original: None, ..self.clone() }.svg((0., 0., w, h)), (w.max(1.), h.max(1.)))?;
        } else {
            self.frame(w, h, &mut |shape| {
                let color = |c: Rgb| c.map(|v| format!("{:.3}", f32::from(v) / 255.)).join(" ");
                ops.extend(
                    match shape {
                        Paint::Fill(c) => format!("{} rg 0 0 {w} {h} re f\n", color(c)),
                        Paint::Edge(c, width) => format!("{} RG {width} w {} {} {} {} re S\n", color(c), width / 2., width / 2., w - width, h - width),
                    }
                    .into_bytes(),
                );
            });
            ops.extend(format!("/Tx BMC q 0 0 {w} {h} re W n\n").bytes());
            for (x, y, size, text) in self.layout(w, h) {
                ops.extend(text_ops(&text, size, x, y, self.color)?);
            }
            ops.extend(b"Q EMC\n");
        }
        let mut content = format!("q 1 0 0 -1 0 {h} cm\n").into_bytes();
        content.extend(ops);
        content.extend(b"Q");
        let matrix = match rotate {
            90 => [0., 1., -1., 0., h, 0.],
            180 => [-1., 0., 0., -1., w, h],
            270 => [0., -1., 1., 0., 0., w],
            _ => [1., 0., 0., 1., 0., 0.],
        };
        let list = |values: &[f32]| Object::Array(values.iter().map(|v| Object::Real(*v)).collect());
        let font = helvetica(doc);
        Ok(doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject", "Subtype" => "Form", "BBox" => list(&[0., 0., w, h]), "Matrix" => list(&matrix),
                "Resources" => dictionary! { "Font" => dictionary! { FONT => font } },
            },
            content,
        )))
    }
}

enum Paint {
    Fill(Rgb),
    Edge(Rgb, f32),
}

fn wrap(text: &str, room: f32, size: f32) -> Vec<String> {
    let mut rows = Vec::new();
    for line in text.split('\n') {
        let mut row = String::new();
        for word in line.split_inclusive(' ') {
            if !row.is_empty() && line_width(&format!("{row}{}", word.trim_end()), Face::Page, size) > room {
                rows.push(std::mem::take(&mut row));
            }
            row.push_str(word);
        }
        rows.push(row);
    }
    rows
}

/// Names are bytes that needn't be text, so each byte stands for one letter.
fn from_name(name: &[u8]) -> String {
    name.iter().map(|b| *b as char).collect()
}

fn to_name(text: &str) -> Object {
    Object::Name(text.chars().map(|c| c as u32 as u8).collect())
}

fn string(object: &Object) -> String {
    match object {
        Object::Name(name) => from_name(name),
        Object::String(..) => decode_text_string(object).unwrap_or_default().replace("\r\n", "\n").replace('\r', "\n"),
        Object::Stream(stream) => stream.get_plain_content().map(|text| String::from_utf8_lossy(&text).into_owned()).unwrap_or_default(),
        Object::Array(items) => items.first().map(string).unwrap_or_default(),
        _ => String::new(),
    }
}

fn color(values: &[f32]) -> Option<Rgb> {
    let byte = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
    match *values {
        [g] => Some([byte(g); 3]),
        [r, g, b] => Some([byte(r), byte(g), byte(b)]),
        [c, m, y, k] => Some([c, m, y].map(|v| byte((1. - v) * (1. - k)))),
        _ => None,
    }
}

/// Text size and color out of a default appearance such as `/Helv 12 Tf 0 g`.
fn style(text: &str) -> (f32, Rgb) {
    let (mut size, mut ink, mut stack) = (0., [0; 3], Vec::new());
    for word in text.split_whitespace() {
        match word {
            "Tf" => size = stack.last().copied().unwrap_or(0.),
            "g" | "rg" | "k" => ink = color(&stack).unwrap_or(ink),
            _ => {
                stack.extend(word.parse::<f32>().ok());
                continue;
            }
        }
        stack.clear();
    }
    (size, ink)
}

pub struct Form {
    pub fields: Vec<(usize, Area, Field)>,
    /// Signature fields, which this can't fill in.
    pub signatures: usize,
    /// The form is made with Adobe's own XML format and has no regular fields.
    pub foreign: bool,
    /// The file works out some answers from others.
    pub calculates: bool,
}

struct Walk<'a> {
    doc: &'a Document,
    boxes: &'a [PageBox],
    pages: HashMap<ObjectId, usize>,
    seen: HashSet<ObjectId>,
    form: Form,
    redraw: bool,
}

const INHERITED: [&[u8]; 7] = [b"FT", b"Ff", b"V", b"DA", b"Q", b"MaxLen", b"Opt"];

pub fn read(doc: &Document, boxes: &[PageBox]) -> Form {
    let form = doc.catalog().ok().and_then(|catalog| catalog.get_deref(b"AcroForm", doc).ok()?.as_dict().ok());
    let empty = Dictionary::new();
    let dict = form.unwrap_or(&empty);
    let mut pages = HashMap::new();
    for (i, page) in boxes.iter().enumerate() {
        if let Some(Object::Array(annots)) = resolve(doc, page.id, b"Annots") {
            pages.extend(annots.iter().filter_map(|annot| Some((annot.as_reference().ok()?, i))));
        }
    }
    let mut walk = Walk {
        doc,
        boxes,
        pages,
        seen: HashSet::new(),
        form: Form { fields: Vec::new(), signatures: 0, foreign: false, calculates: dict.has(b"CO") },
        redraw: dict.get_deref(b"NeedAppearances", doc).and_then(Object::as_bool).unwrap_or(false),
    };
    let mut defaults = Dictionary::new();
    for key in [b"DA".as_slice(), b"Q"] {
        if let Ok(value) = dict.get(key) {
            defaults.set(key, value.clone());
        }
    }
    if let Ok(Object::Array(fields)) = dict.get_deref(b"Fields", doc) {
        for field in fields.iter().filter_map(|field| field.as_reference().ok()) {
            walk.field(field, &defaults, "");
        }
    }
    let mut form = walk.form;
    form.foreign = dict.has(b"XFA") && form.fields.is_empty();
    // In reading order, so Tab goes to the next field.
    form.fields.sort_by(|(a_page, a, _), (b_page, b, _)| {
        let row = |area: &Area| ((area.y0 + area.y1) * 60.).round() as i32;
        (a_page, row(a)).cmp(&(b_page, row(b))).then(a.x0.total_cmp(&b.x0))
    });
    form
}

impl Walk<'_> {
    fn field(&mut self, id: ObjectId, above: &Dictionary, prefix: &str) {
        let Ok(dict) = self.doc.get_dictionary(id) else { return };
        if !self.seen.insert(id) {
            return;
        }
        let mut own = above.clone();
        for key in INHERITED {
            if let Ok(value) = dict.get_deref(key, self.doc) {
                own.set(key, value.clone());
            }
        }
        let part = dict.get_deref(b"T", self.doc).map(string).unwrap_or_default();
        let name = match (prefix, part.as_str()) {
            ("", part) => part.to_string(),
            (prefix, "") => prefix.to_string(),
            (prefix, part) => format!("{prefix}.{part}"),
        };
        let kids: Vec<ObjectId> = dict.get_deref(b"Kids", self.doc).and_then(Object::as_array).map(|kids| kids.iter().filter_map(|kid| kid.as_reference().ok()).collect()).unwrap_or_default();
        if kids.is_empty() {
            return self.widget(id, id, &own, &name);
        }
        for kid in kids {
            if resolve(self.doc, kid, b"T").is_some() || resolve(self.doc, kid, b"Kids").is_some() {
                self.field(kid, &own, &name);
            } else if self.seen.insert(kid) {
                self.widget(kid, id, &own, &name);
            }
        }
    }

    fn widget(&mut self, id: ObjectId, owner: ObjectId, field: &Dictionary, name: &str) {
        let doc = self.doc;
        let (Some(page), Ok(dict)) = (self.pages.get(&id).copied(), doc.get_dictionary(id)) else { return };
        let number = |dict: &Dictionary, key: &[u8]| dict.get_deref(key, doc).and_then(Object::as_i64).unwrap_or(0);
        let Some(rect) = dict.get(b"Rect").ok().and_then(|r| super::pdf_edit::rect_of(doc, r)) else { return };
        const HIDDEN: i64 = 2 | 32;
        if number(dict, b"F") & HIDDEN != 0 {
            return;
        }
        let flags = number(field, b"Ff");
        let flag = |bit: i64| flags & (1 << (bit - 1)) != 0;
        let stored = field.get(b"V").map(string).unwrap_or_default();
        let (kind, value) = match field.get(b"FT").and_then(Object::as_name) {
            Ok(b"Tx") => (Kind::Text { lines: flag(13), secret: flag(14), cells: flag(25) }, stored),
            Ok(b"Btn") if flag(17) => return,
            Ok(b"Btn") => {
                let states = dict.get_deref(b"AP", doc).and_then(Object::as_dict).and_then(|ap| ap.get_deref(b"N", doc)).and_then(Object::as_dict);
                let on = states.ok().and_then(|states| states.iter().map(|(state, _)| from_name(state)).find(|state| state != "Off"));
                (Kind::Tick { on: on.unwrap_or_else(|| "Yes".into()), radio: flag(16) }, if stored.is_empty() { "Off".into() } else { stored })
            }
            Ok(b"Ch") => {
                let options = field.get(b"Opt").and_then(Object::as_array).cloned().unwrap_or_default();
                let options = options
                    .iter()
                    .filter_map(|option| doc.dereference(option).ok())
                    .map(|(_, option)| match option {
                        Object::Array(pair) => (pair.first().map(string).unwrap_or_default(), pair.get(1).map(string).unwrap_or_default()),
                        option => (string(option), string(option)),
                    })
                    .collect();
                (Kind::Choice { options, editable: flag(18) && flag(19) }, stored)
            }
            Ok(b"Sig") => {
                self.form.signatures += 1;
                return;
            }
            _ => return,
        };
        let look = dict.get_deref(b"DA", doc).ok().or_else(|| field.get(b"DA").ok()).map(string).unwrap_or_default();
        let (size, ink) = style(&look);
        let paint = dict.get_deref(b"MK", doc).and_then(Object::as_dict).ok();
        let tint = |key: &[u8]| {
            let values = paint?.get_deref(key, doc).ok()?.as_array().ok()?;
            color(&values.iter().filter_map(|v| v.as_float().ok()).collect::<Vec<_>>())
        };
        let border_width = dict.get_deref(b"BS", doc).and_then(Object::as_dict).and_then(|style| style.get_deref(b"W", doc)).and_then(Object::as_float).ok();
        let bare = self.redraw || appearance(doc, dict).is_none();
        self.form.fields.push((
            page,
            self.boxes[page].area_of(rect),
            Field {
                name: name.to_string(),
                kind,
                original: Some(value.clone()),
                value,
                widget: Some(id),
                owner: Some(owner),
                locked: flag(1),
                max: field.get(b"MaxLen").and_then(Object::as_i64).ok().and_then(|max| usize::try_from(max).ok()),
                align: dict.get_deref(b"Q", doc).and_then(Object::as_i64).unwrap_or_else(|_| number(field, b"Q")),
                size,
                color: ink,
                back: tint(b"BG"),
                border: tint(b"BC"),
                border_width: border_width.or_else(|| Some(numbers::<3>(doc, dict.get(b"Border").ok()?)?[2])).unwrap_or(1.),
                bare,
            },
        ));
    }
}

/// Takes the fields off the pages, to draw the pages without their answers.
pub fn without_fields(doc: &Document, boxes: &[PageBox]) -> Document {
    let mut doc = doc.clone();
    for page in boxes {
        let Some(Object::Array(annots)) = resolve(&doc, page.id, b"Annots") else { continue };
        let keep: Vec<Object> = annots.iter().filter(|annot| !annot.as_reference().is_ok_and(|id| is_widget(&doc, id))).cloned().collect();
        if let Ok(dict) = doc.get_dictionary_mut(page.id) {
            dict.set("Annots", keep);
        }
    }
    doc
}

fn is_widget(doc: &Document, id: ObjectId) -> bool {
    resolve(doc, id, b"Subtype").and_then(|kind| kind.as_name().ok()) == Some(b"Widget")
}

/// Writes the answers and new fields. Flattening makes them plain page content that can't be edited.
pub fn fill<'a>(doc: &mut Document, boxes: &[PageBox], fields: impl Iterator<Item = (usize, Area, &'a Field)>, flat: bool) -> Result<()> {
    let mut added = Vec::new();
    let fields: Vec<_> = fields.collect();
    // Two fields with one name would count as the same field.
    let mut taken: BTreeSet<String> = fields.iter().filter(|(.., field)| !field.is_new()).filter_map(|(.., field)| field.name.split('.').next().map(str::to_string)).collect();
    for (page, area, field) in fields {
        let page = boxes.get(page).context("this page is gone")?;
        let (w, h) = (area.w() * page.size().0, area.h() * page.size().1);
        let tick = matches!(field.kind, Kind::Tick { .. });
        let state = |field: &Field| if field.ticked() { to_name(&field.value) } else { to_name("Off") };
        let Some(widget) = field.widget else {
            if flat && field.value.is_empty() {
                continue;
            }
            let wanted = field.name.trim().replace('.', " ");
            let wanted = if wanted.is_empty() { "Field".to_string() } else { wanted };
            let name = std::iter::once(wanted.clone()).chain((2..).map(|n| format!("{wanted} {n}"))).find(|name| !taken.contains(name)).unwrap_or(wanted);
            taken.insert(name.clone());
            let look = looks(doc, field, w, h, page.rotate)?;
            let rect = page.rect(area).iter().map(|v| Object::Real(*v)).collect::<Vec<_>>();
            let mut dict = dictionary! {
                "Type" => "Annot", "Subtype" => "Widget", "T" => text_string(&name), "F" => 4, "Rect" => rect, "P" => page.id,
                "DA" => Object::string_literal(format!("/{FONT} 0 Tf 0 g")), "MK" => dictionary! { "R" => page.rotate }, "AP" => dictionary! { "N" => look },
            };
            if tick {
                dict.set("FT", "Btn");
                dict.set("V", state(field));
                dict.set("AS", state(field));
            } else {
                dict.set("FT", "Tx");
                dict.set("V", text_string(&field.value));
                if matches!(field.kind, Kind::Text { lines: true, .. }) {
                    dict.set("Ff", 1 << 12);
                }
            }
            let id = doc.add_object(dict);
            let mut annots = resolve(doc, page.id, b"Annots").and_then(|annots| annots.as_array().ok().cloned()).unwrap_or_default();
            annots.push(id.into());
            doc.get_dictionary_mut(page.id)?.set("Annots", annots);
            added.push(Object::Reference(id));
            continue;
        };
        if field.changed() {
            let owner = doc.get_dictionary_mut(field.owner.unwrap_or(widget))?;
            owner.remove(b"I");
            // A rich text copy of the answer would still show the old one.
            owner.remove(b"RV");
            owner.set("V", if tick { if field.value == "Off" { to_name("Off") } else { to_name(&field.value) } } else { text_string(&field.value) });
        }
        if tick {
            doc.get_dictionary_mut(widget)?.set("AS", state(field));
            if appearance(doc, doc.get_dictionary(widget)?).is_some() || !field.ticked() {
                continue;
            }
        } else if !field.changed() && (!field.bare || field.value.is_empty()) {
            continue;
        }
        let look = looks(doc, field, w, h, page.rotate)?;
        doc.get_dictionary_mut(widget)?.set("AP", dictionary! { "N" => look });
    }
    if flat {
        for page in boxes {
            flatten(doc, page.id, |annot| annot.get(b"Subtype").and_then(Object::as_name).ok() == Some(b"Widget"))?;
        }
        doc.catalog_mut()?.remove(b"AcroForm");
        return Ok(());
    }
    let form = doc.catalog()?.get_deref(b"AcroForm", doc).and_then(Object::as_dict).cloned();
    if form.is_err() && added.is_empty() {
        return Ok(());
    }
    let mut form = form.unwrap_or_default();
    // The answers are drawn here, and Adobe's copy of the form would still hold the old ones.
    form.remove(b"NeedAppearances");
    form.remove(b"XFA");
    let mut list = form.get_deref(b"Fields", doc).and_then(Object::as_array).cloned().unwrap_or_default();
    list.extend(added);
    form.set("Fields", list);
    let mut resources = form.get_deref(b"DR", doc).and_then(Object::as_dict).cloned().unwrap_or_default();
    let mut fonts = resources.get_deref(b"Font", doc).and_then(Object::as_dict).cloned().unwrap_or_default();
    fonts.set(FONT, helvetica(doc));
    resources.set("Font", fonts);
    form.set("DR", resources);
    doc.catalog_mut()?.set("AcroForm", form);
    Ok(())
}

/// What goes under `AP /N`: one drawing, or one for each state of a tick box.
fn looks(doc: &mut Document, field: &Field, w: f32, h: f32, rotate: i64) -> Result<Object> {
    let Kind::Tick { on, .. } = &field.kind else { return Ok(field.draw(doc, w, h, rotate)?.into()) };
    let ticked = Field { value: on.clone(), ..field.clone() }.draw(doc, w, h, rotate)?;
    let empty = Field { value: "Off".into(), ..field.clone() }.draw(doc, w, h, rotate)?;
    let mut states = Dictionary::new();
    states.set(on.chars().map(|c| c as u32 as u8).collect::<Vec<_>>(), ticked);
    states.set("Off", empty);
    Ok(states.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::pdf_edit::{open, pages, save};

    #[test]
    fn answers_survive_saving() {
        let dir = tempfile::tempdir().unwrap();
        let (file, out) = (dir.path().join("in.pdf"), dir.path().join("out.pdf"));
        let mut doc = Document::with_version("1.5");
        let root = doc.new_object_id();
        let rect = |v: [i64; 4]| v.iter().map(|v| Object::Integer(*v)).collect::<Vec<_>>();
        let name = doc.add_object(dictionary! { "Subtype" => "Widget", "FT" => "Tx", "T" => Object::string_literal("name"), "V" => Object::string_literal("Old"), "Rect" => rect([100, 100, 300, 120]) });
        let radio = doc.new_object_id();
        let choices: Vec<Object> = ["A", "B"]
            .iter()
            .enumerate()
            .map(|(i, state)| {
                let look = doc.add_object(Stream::new(dictionary! { "Subtype" => "Form", "BBox" => rect([0, 0, 10, 10]) }, b"0 0 10 10 re f".to_vec()));
                let x = 100 + 50 * i as i64;
                Object::Reference(doc.add_object(dictionary! { "Subtype" => "Widget", "Parent" => radio, "Rect" => rect([x, 200, x + 10, 210]), "AS" => "Off", "AP" => dictionary! { "N" => dictionary! { *state => look } } }))
            })
            .collect();
        doc.set_object(radio, dictionary! { "FT" => "Btn", "Ff" => 1 << 15, "T" => Object::string_literal("pick"), "Kids" => choices.clone() });
        let mut annots = vec![Object::Reference(name)];
        annots.extend(choices);
        let page = doc.add_object(dictionary! { "Type" => "Page", "Parent" => root, "Rotate" => 90, "MediaBox" => rect([50, 50, 650, 850]), "Annots" => annots });
        doc.set_object(root, dictionary! { "Type" => "Pages", "Count" => 1, "Kids" => vec![Object::Reference(page)] });
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root, "AcroForm" => dictionary! { "Fields" => vec![Object::Reference(name), radio.into()] } });
        doc.trailer.set("Root", catalog);
        doc.save(&file).unwrap();

        let doc = open(&file).unwrap();
        let boxes = pages(&doc);
        let mut form = read(&doc, &boxes);
        assert_eq!(form.fields.len(), 3);
        for (_, _, field) in &mut form.fields {
            field.value = if field.name == "name" { "Zoë 北京".into() } else { "B".into() };
        }
        for flat in [false, true] {
            let mut copy = doc.clone();
            fill(&mut copy, &boxes, form.fields.iter().map(|(page, area, field)| (*page, *area, field)), flat).unwrap();
            save(&mut copy, &out).unwrap();
            let copy = open(&out).unwrap();
            let boxes = pages(&copy);
            let again = read(&copy, &boxes);
            if flat {
                assert!(again.fields.is_empty() && resolve(&copy, boxes[0].id, b"Annots").is_none());
                continue;
            }
            let find = |name: &str| again.fields.iter().filter(|(_, _, field)| field.name == name).map(|(_, _, field)| field).collect::<Vec<_>>();
            assert_eq!(find("name")[0].value, "Zoë 北京");
            assert_eq!(find("pick").iter().filter(|field| field.ticked()).count(), 1);
        }
    }
}
