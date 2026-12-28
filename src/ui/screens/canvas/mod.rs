//! One screen for every tool that works on a picture: images, a video frame or PDF pages, with marks on them.
//! A [`Spec`] says what a tool opens, which marks it draws and what it saves.

mod board;
mod save;
mod side;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Result, bail};
use gpui::{
    App, Bounds, ClipboardEntry, Context, Entity, ExternalPaths, FocusHandle, FontWeight, IntoElement, KeyBinding, KeyDownEvent, Pixels, Point, RenderImage,
    SharedString, UniformListScrollHandle, Window, actions, div, img, point, prelude::*, px, uniform_list,
};
use image::RgbaImage;
use lopdf::Document;
use smallvec::SmallVec;

use crate::catalog::Tool;
use crate::format;
use crate::jobs::{Cancel, with_job};
use crate::options::{Group, Opt, Opts};
use crate::theme::{Theme, theme};
use crate::tools::crop_video::{self, Clip, Turn};
use crate::tools::draw::{self, Area, BACKGROUNDS, Cover, Face, Mark, Pt, Rgb, Shape, pt};
use crate::tools::images::IMAGES;
use crate::tools::media::VIDEO;
use crate::tools::pdf_edit::{self, PageBox, Word};
use crate::tools::pdf_form::{self, Field, Kind};
use crate::ui::editor::{Editor, EditorEvent, Mode};
use crate::ui::home::{empty_state, tool_page};
use crate::ui::options_panel::{OptionsChanged, OptionsPanel};
use crate::ui::widgets::{GAP, SIDEBAR, button, card, icon, pick_paths, small, soft_card, toast, toast_error};

actions!(canvas, [Remove, Undo, Redo, Escape, Paste, CopyResult, ZoomIn, ZoomOut, ZoomFit, NextPage, PreviousPage]);

fn bind_keys(cx: &mut App) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        const CANVAS: Option<&str> = Some("Canvas");
        cx.bind_keys([
            KeyBinding::new("delete", Remove, CANVAS),
            KeyBinding::new("backspace", Remove, CANVAS),
            KeyBinding::new("ctrl-z", Undo, CANVAS),
            KeyBinding::new("ctrl-shift-z", Redo, CANVAS),
            KeyBinding::new("ctrl-y", Redo, CANVAS),
            KeyBinding::new("escape", Escape, CANVAS),
            // The shell's own Escape would win while typing without this.
            KeyBinding::new("escape", Escape, Some("Canvas > Editor")),
            KeyBinding::new("ctrl-v", Paste, CANVAS),
            KeyBinding::new("ctrl-c", CopyResult, CANVAS),
            KeyBinding::new("ctrl-=", ZoomIn, CANVAS),
            KeyBinding::new("ctrl-+", ZoomIn, CANVAS),
            KeyBinding::new("ctrl--", ZoomOut, CANVAS),
            KeyBinding::new("ctrl-0", ZoomFit, CANVAS),
            KeyBinding::new("pagedown", NextPage, CANVAS),
            KeyBinding::new("pageup", PreviousPage, CANVAS),
        ]);
    });
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Does {
    RedactImage,
    Annotate,
    Beautify,
    CropVideo,
    CropPdf,
    SignPdf,
    FillForms,
    RedactPdf,
}

/// What the mouse makes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Brush {
    Select,
    Cover,
    Arrow,
    Line,
    Box,
    Oval,
    Pen,
    Highlight,
    Text,
    Step,
    Field,
    Tick,
}

#[derive(Clone, Copy, PartialEq)]
enum Press {
    On,
    Ready,
    Off,
}

impl Press {
    fn when(ready: bool) -> Self {
        if ready { Self::Ready } else { Self::Off }
    }
}

struct BrushButton {
    brush: Brush,
    icon: &'static str,
    name: &'static str,
    key: &'static str,
}

const fn brush(brush: Brush, icon: &'static str, name: &'static str, key: &'static str) -> BrushButton {
    BrushButton { brush, icon, name, key }
}

pub struct Spec {
    does: Does,
    noun: &'static str,
    accepts: &'static [&'static str],
    /// Whether several files can be open together.
    many: bool,
    brushes: &'static [BrushButton],
    colors: &'static [usize],
    verb: &'static str,
    title: &'static str,
    subtitle: &'static str,
    groups: &'static [Group],
}

const PDF: &[&str] = &["pdf"];

const COLORS: [Rgb; 9] = [[240, 62, 56], [255, 140, 26], [255, 206, 32], [46, 184, 92], [20, 125, 255], [148, 84, 240], [24, 24, 28], [255, 255, 255], [18, 56, 140]];

const SELECT: BrushButton = brush(Brush::Select, "mouse-pointer-2", "Select", "v");

pub static REDACT_IMAGE: Spec = Spec {
    does: Does::RedactImage,
    noun: "images",
    accepts: IMAGES,
    many: true,
    brushes: &[],
    colors: &[],
    verb: "Export Redacted",
    title: "Cover",
    subtitle: "Drag over anything you want hidden.",
    groups: &[Group {
        title: "",
        opts: &[
            Opt::seg("look", "Style", &["Blur", "Pixelate", "Black Box"], 1),
            Opt::seg("strength", "Strength", &["Medium", "Strong", "Strongest"], 1).when(|o| o.get("look") != "Black Box"),
        ],
        note: "Use Black Box for names, numbers and passwords. Blurred text can sometimes be guessed.\n\nCopies keep their format and size. Location, camera and date details are left out.",
    }],
};

pub static ANNOTATE: Spec = Spec {
    does: Does::Annotate,
    noun: "an image",
    accepts: IMAGES,
    many: true,
    brushes: &[
        SELECT,
        brush(Brush::Arrow, "arrow-up-right", "Arrow", "a"),
        brush(Brush::Line, "slash", "Line", "l"),
        brush(Brush::Box, "square", "Box", "r"),
        brush(Brush::Oval, "circle", "Oval", "o"),
        brush(Brush::Pen, "pencil", "Pen", "p"),
        brush(Brush::Highlight, "highlighter", "Highlight", "h"),
        brush(Brush::Text, "type", "Text", "t"),
        brush(Brush::Step, "list-ordered", "Numbered step", "n"),
        brush(Brush::Cover, "eye-off", "Blur", "b"),
    ],
    colors: &[0, 1, 2, 3, 4, 5, 6, 7],
    verb: "Save",
    title: "Marks",
    subtitle: "For new marks and the selected one.",
    groups: &[
        Group {
            title: "",
            opts: &[
                Opt::menu("thickness", "Thickness", &["Thin", "Medium", "Thick", "Extra thick"], 1),
                Opt::menu("size", "Text size", &["Small", "Medium", "Large", "Extra large"], 1),
                Opt::seg("look", "Hide with", &["Blur", "Pixelate", "Black Box"], 0),
            ],
            note: "Hold Shift for straight lines and even shapes. Double-click text to change it.",
        },
        Group { title: "", opts: &[Opt::seg("format", "Save as", &["PNG", "JPEG"], 0)], note: "Location, camera and date details are left out of the copy." },
    ],
};

pub static BEAUTIFY: Spec = Spec {
    does: Does::Beautify,
    noun: "screenshots",
    accepts: IMAGES,
    many: true,
    brushes: &[],
    colors: &[],
    verb: "Save",
    title: "Frame",
    subtitle: "Applies to every open screenshot.",
    groups: &[
        Group {
            title: "",
            opts: &[
                Opt::menu("background", "Background", &["Soft Light", "Graphite", "Blue", "Dusk", "Peach", "Mint", "Grape", "Sea", "Color", "Picture", "Transparent"], 2),
                Opt::text("color", "Color", "#F2F2F4", "#F2F2F4").when(|o| o.get("background") == "Color"),
                Opt::file("picture", "Picture", IMAGES).when(|o| o.get("background") == "Picture"),
                Opt::menu("aspect", "Shape", &["Auto", "16:9", "3:2", "4:3", "1:1", "4:5", "9:16"], 0),
            ],
            note: "",
        },
        Group {
            title: "",
            opts: &[
                Opt::menu("padding", "Padding", &["None", "Small", "Medium", "Large", "Extra large"], 2),
                Opt::menu("corners", "Corners", &["Square", "Small", "Medium", "Large"], 2),
                Opt::menu("shadow", "Shadow", &["None", "Light", "Medium", "Strong"], 2),
            ],
            note: "Saved as PNG at the screenshot’s own resolution. 16:9 suits X, 4:5 Instagram and 9:16 stories.",
        },
    ],
};

pub static CROP_VIDEO: Spec = Spec {
    does: Does::CropVideo,
    noun: "a video",
    accepts: VIDEO,
    many: false,
    brushes: &[],
    colors: &[],
    verb: "Export",
    title: "Crop",
    subtitle: "Drag the frame or its corners.",
    groups: &[
        Group { title: "", opts: &[Opt::menu("aspect", "Shape", &["Free", "Original", "16:9", "9:16", "1:1", "4:3", "3:4", "4:5"], 0)], note: "" },
        Group {
            title: "Export",
            opts: &[Opt::menu("format", "Format", &["MP4", "MOV", "MKV", "WebM"], 0), Opt::seg("quality", "Quality", &["High", "Balanced", "Small"], 1)],
            note: "The size is rounded to even numbers, which video needs. The sound is kept.",
        },
    ],
};

pub static CROP_PDF: Spec = Spec {
    does: Does::CropPdf,
    noun: "a PDF",
    accepts: PDF,
    many: false,
    brushes: &[],
    colors: &[],
    verb: "Crop",
    title: "Crop",
    subtitle: "Drag the frame or its corners.",
    groups: &[Group {
        title: "",
        opts: &[
            Opt::menu("size", "Size", &["Free", "4 × 6 in label", "A4", "A5", "A6", "US Letter", "Half Letter", "Square"], 0).when(|o| o.get("pages") != "Each page’s margins"),
            Opt::menu("pages", "Crop", &["All pages", "Only this page", "Each page’s margins"], 0),
        ],
        note: "The paper itself gets smaller, so it prints at the new size. What is cut off is hidden but stays in the file. To remove something for good, use Redact PDF.",
    }],
};

const PDF_SIZES: Opt = Opt::menu("size", "Text size", &["8 pt", "10 pt", "12 pt", "14 pt", "18 pt", "24 pt", "36 pt"], 2);

pub static SIGN_PDF: Spec = Spec {
    does: Does::SignPdf,
    noun: "a PDF",
    accepts: PDF,
    many: false,
    brushes: &[SELECT, brush(Brush::Text, "type", "Text or date", "t")],
    colors: &[6, 8, 4],
    verb: "Export Signed PDF",
    title: "Text",
    subtitle: "For names and dates next to the signature.",
    groups: &[Group {
        title: "",
        opts: &[PDF_SIZES],
        note: "This puts a picture of your signature on the page, like signing on paper. It isn’t a certificate-based digital signature.",
    }],
};

pub static FILL_FORMS: Spec = Spec {
    does: Does::FillForms,
    noun: "a PDF form",
    accepts: PDF,
    many: false,
    brushes: &[
        brush(Brush::Select, "mouse-pointer-2", "Fill in", "v"),
        brush(Brush::Text, "type", "Add text", "t"),
        brush(Brush::Field, "text-cursor-input", "Add a text field", "f"),
        brush(Brush::Tick, "square-check", "Add a checkbox", "c"),
    ],
    colors: &[6, 8, 4],
    verb: "Save PDF",
    title: "Saving",
    subtitle: "What happens to the answers.",
    groups: &[
        Group {
            title: "",
            opts: &[Opt::seg("result", "Fields", &["Flatten", "Keep fillable"], 0)],
            note: "Flattened answers print the same everywhere and can’t be edited. Kept fields can still be filled in.",
        },
        Group { title: "Added text", opts: &[PDF_SIZES], note: "Click a field to fill it in. Tab goes to the next one. If the PDF has no fields, add your own or type anywhere." },
    ],
};

pub static REDACT_PDF: Spec = Spec {
    does: Does::RedactPdf,
    noun: "a PDF",
    accepts: PDF,
    many: false,
    brushes: &[],
    colors: &[],
    verb: "Export Redacted PDF",
    title: "Redacted pages",
    subtitle: "Drag over anything you want gone.",
    groups: &[Group {
        title: "",
        opts: &[
            Opt::toggle("searchable", "Keep them searchable", false),
            Opt::text("lang", "Language", "eng", "eng").when(|o| o.on("searchable")),
        ],
        note: "Pages with black areas become pictures, so what is under them no longer exists. Searchable reads the text that is still visible and adds it back.\n\nOther pages keep their text. Metadata, attachments, links, comments and form fields are removed from the whole file. Answers that can be seen stay as plain text.",
    }],
};

struct Picture {
    pixels: Arc<RgbaImage>,
    shown: Arc<RenderImage>,
}

struct Page {
    /// Which open file, and which page of it.
    file: usize,
    number: usize,
    /// In points or image pixels. Unknown until loaded.
    size: Option<(f32, f32)>,
    picture: Option<Picture>,
    /// The page without its form fields.
    bare: Option<Arc<RgbaImage>>,
    thumb: Option<Arc<RenderImage>>,
    failed: Option<SharedString>,
}

struct Pdf {
    doc: Document,
    boxes: Vec<PageBox>,
    /// The file without form fields, for drawing pages under changed answers.
    bare: Option<tempfile::TempPath>,
}

struct Video {
    clip: Clip,
    turn: Turn,
    frame: Option<Arc<RgbaImage>>,
    at: f64,
    /// The time last asked for, when a newer frame is wanted.
    wanted: Option<f64>,
    reading: bool,
}

#[derive(Clone)]
struct Snapshot {
    marks: Vec<Mark>,
    crop: Area,
    turn: Turn,
}

struct Busy {
    cancel: Arc<Cancel>,
    progress: f32,
}

const WHOLE: Area = Area { x0: 0., y0: 0., x1: 1., y1: 1. };
/// Longest side of the pictures kept for the screen.
const PREVIEW: u32 = 2200;

pub struct CanvasView {
    tool: &'static Tool,
    spec: &'static Spec,
    options: Entity<OptionsPanel>,
    /// The options as last acted on, to see which one changed.
    seen: Opts,
    focus: FocusHandle,
    files: Vec<PathBuf>,
    pages: Vec<Page>,
    current: usize,
    pdf: Option<Arc<Pdf>>,
    video: Option<Video>,
    note: Option<SharedString>,
    marks: Vec<Mark>,
    crop: Area,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    next_id: u64,
    brush: Brush,
    color: usize,
    selected: Option<u64>,
    editor: Option<(u64, Entity<Editor>)>,
    board: board::Board,
    side: side::Side,
    /// Beautify's result at screen size, and its full size.
    framed: Option<(Arc<RenderImage>, (u32, u32))>,
    backdrop: Option<(PathBuf, Arc<RgbaImage>)>,
    framing: usize,
    words: Option<Arc<Vec<Word>>>,
    busy: Option<Busy>,
    opening: bool,
    pumping: bool,
    /// Goes up when other files are opened, so late results of the old ones are dropped.
    generation: usize,
    loads: Arc<Cancel>,
    unsaved: bool,
    pasted: Option<tempfile::TempDir>,
    strip: UniformListScrollHandle,
}

fn shown(image: &RgbaImage) -> Arc<RenderImage> {
    let mut data = image.clone();
    for p in data.pixels_mut() {
        p.0.swap(0, 2);
    }
    Arc::new(RenderImage::new(SmallVec::from_elem(image::Frame::new(data), 1)))
}

fn shrink(image: &RgbaImage, side: u32) -> RgbaImage {
    let (w, h) = image.dimensions();
    let scale = side as f32 / w.max(h) as f32;
    if scale >= 1. {
        return image.clone();
    }
    image::imageops::thumbnail(image, ((w as f32 * scale) as u32).max(1), ((h as f32 * scale) as u32).max(1))
}

fn ratio(text: &str) -> Option<f32> {
    let (w, h) = text.split_once(':')?;
    Some(w.parse::<f32>().ok()? / h.parse::<f32>().ok()?)
}

/// What a file turned out to hold.
enum Opened {
    Images(Vec<PathBuf>),
    Pdf { path: PathBuf, pdf: Box<Pdf>, fields: Vec<(usize, Area, Field)>, note: Option<String> },
    Video { path: PathBuf, clip: Clip },
}

fn open_files(spec: &Spec, paths: Vec<PathBuf>, cancel: &Cancel) -> Result<Opened> {
    let mut found: Vec<PathBuf> = paths
        .iter()
        .flat_map(|path| walkdir::WalkDir::new(path).sort_by_file_name().into_iter().flatten().map(|entry| entry.into_path()))
        .filter(|path| path.is_file() && spec.accepts.contains(&format::extension(path).as_str()))
        .filter_map(|path| std::path::absolute(path).ok())
        .collect();
    if found.is_empty() {
        bail!("This works with {}", spec.accepts.iter().map(|ext| ext.to_uppercase()).collect::<Vec<_>>().join(", "));
    }
    if spec.many {
        return Ok(Opened::Images(found));
    }
    if found.len() > 1 {
        bail!("Open one file at a time");
    }
    let path = found.remove(0);
    with_job(std::slice::from_ref(&path), &Opts::default(), cancel, &|_| {}, &std::env::temp_dir(), |job| {
        let safe = &job.input().safe;
        if spec.does == Does::CropVideo {
            return Ok(Opened::Video { path: path.clone(), clip: crop_video::probe(job, safe)? });
        }
        let doc = pdf_edit::open(safe)?;
        let boxes = pdf_edit::pages(&doc);
        let (mut fields, mut bare, mut note) = (Vec::new(), None, None);
        if spec.does == Does::FillForms {
            let form = pdf_form::read(&doc, &boxes);
            if form.foreign {
                bail!("This form only works in Adobe Reader. Open it there and print it to a PDF first");
            }
            note = match (form.fields.len(), form.signatures, form.calculates) {
                (0, 0, _) => Some("No fields found. Type anywhere, or add fields.".to_string()),
                (_, n, _) if n > 0 => Some(format!("{} left for Sign PDF.", format::count(n, "signature field"))),
                (_, _, true) => Some("Totals aren’t worked out here. Fill them in yourself.".to_string()),
                _ => None,
            };
            if !form.fields.is_empty() {
                let file = tempfile::Builder::new().prefix("toolshed-").suffix(".pdf").tempfile()?.into_temp_path();
                pdf_edit::save(&mut pdf_form::without_fields(&doc, &boxes), &file)?;
                bare = Some(file);
            }
            fields = form.fields;
        }
        Ok(Opened::Pdf { path: path.clone(), pdf: Box::new(Pdf { doc, boxes, bare }), fields, note })
    })
}

enum Loaded {
    Page { picture: RgbaImage, size: (f32, f32), bare: Option<RgbaImage> },
    Thumb(RgbaImage),
}

impl CanvasView {
    pub fn new(tool: &'static Tool, spec: &'static Spec, files: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        bind_keys(cx);
        let options = cx.new(|cx| OptionsPanel::new(spec.title, spec.subtitle, spec.groups, cx));
        cx.subscribe(&options, |this, _, _: &OptionsChanged, cx| this.options_changed(cx)).detach();
        cx.background_spawn(async { draw::warm_up() }).detach();
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let mut view = Self {
            tool,
            spec,
            seen: options.read(cx).opts().clone(),
            options,
            focus,
            files: Vec::new(),
            pages: Vec::new(),
            current: 0,
            pdf: None,
            video: None,
            note: None,
            marks: Vec::new(),
            crop: WHOLE,
            undo: Vec::new(),
            redo: Vec::new(),
            next_id: 1,
            brush: match spec.does {
                Does::RedactImage | Does::RedactPdf => Brush::Cover,
                Does::Annotate => Brush::Arrow,
                _ => Brush::Select,
            },
            color: spec.colors.first().copied().unwrap_or(0),
            selected: None,
            editor: None,
            board: board::Board::default(),
            side: side::Side::new(window, cx),
            framed: None,
            backdrop: None,
            framing: 0,
            words: None,
            busy: None,
            opening: false,
            pumping: false,
            generation: 0,
            loads: Arc::default(),
            unsaved: false,
            pasted: None,
            strip: UniformListScrollHandle::new(),
        };
        if !files.is_empty() {
            view.open(files, cx);
        }
        view
    }

    fn does(&self) -> Does {
        self.spec.does
    }

    fn crops(&self) -> bool {
        matches!(self.does(), Does::CropPdf | Does::CropVideo)
    }

    /// Whether every page finds its own crop, so there is no frame to drag.
    fn trims_each(&self) -> bool {
        self.does() == Does::CropPdf && self.seen.get("pages") == "Each page’s margins"
    }

    /// The size of the current page in its own units.
    fn page_size(&self) -> Option<(f32, f32)> {
        if self.does() == Does::Beautify {
            return self.framed.as_ref().map(|(_, (w, h))| (*w as f32, *h as f32));
        }
        self.pages.get(self.current)?.size
    }

    /// Lengths for new marks: a thousandth of an image's longer side, or a point.
    fn unit(&self) -> f32 {
        match (self.spec.accepts == PDF, self.page_size()) {
            (false, Some((w, h))) => w.max(h) / 1000.,
            _ => 1.,
        }
    }

    // Opening

    pub fn open(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if self.busy.is_some() || self.opening {
            return toast_error("Wait for this to finish first", cx);
        }
        if !self.spec.many && self.unsaved {
            return toast_error("Export or close the open file first. It has changes that aren’t saved.", cx);
        }
        self.opening = true;
        let (spec, cancel) = (self.spec, self.loads.clone());
        let opened = cx.background_spawn(async move { open_files(spec, paths, &cancel) });
        cx.spawn(async move |this, cx| {
            let opened = opened.await;
            let _ = this.update(cx, |this, cx| {
                this.opening = false;
                match opened {
                    Ok(opened) => this.opened(opened, cx),
                    Err(err) => toast_error(format!("{err:#}"), cx),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn opened(&mut self, opened: Opened, cx: &mut Context<Self>) {
        let page = |file, number, size| Page { file, number, size, picture: None, bare: None, thumb: None, failed: None };
        match opened {
            Opened::Images(paths) => {
                let first = self.pages.len();
                for path in paths {
                    if !self.files.contains(&path) {
                        self.pages.push(page(self.files.len(), 0, None));
                        self.files.push(path);
                    }
                }
                self.go(first.min(self.pages.len() - 1), cx);
            }
            Opened::Pdf { path, pdf, fields, note } => {
                self.clear(cx);
                self.pages = pdf.boxes.iter().enumerate().map(|(i, page_box)| page(0, i, Some(page_box.size()))).collect();
                self.files = vec![path];
                self.note = note.map(Into::into);
                for (page, area, field) in fields {
                    let id = self.new_id();
                    self.marks.push(Mark { id, page, shape: Shape::Field(field), a: pt(area.x0, area.y0), b: pt(area.x1, area.y1), color: [0; 3], width: 1., size: 0., text: String::new() });
                }
                self.pdf = Some(Arc::from(pdf));
                if self.does() == Does::CropPdf {
                    self.crop = Area { x0: 0.05, y0: 0.05, x1: 0.95, y1: 0.95 };
                    self.fit_crop(cx);
                }
                self.go(0, cx);
            }
            Opened::Video { path, clip } => {
                self.clear(cx);
                self.pages = vec![page(0, 0, Some((clip.width as f32, clip.height as f32)))];
                self.files = vec![path];
                self.video = Some(Video { clip, turn: Turn::default(), frame: None, at: 0., wanted: Some(0.), reading: false });
                self.fit_crop(cx);
                self.read_frame(cx);
            }
        }
    }

    /// Closes everything that is open.
    fn clear(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        self.loads.stop();
        self.loads = Arc::default();
        self.files.clear();
        // The window keeps what it has painted until told otherwise.
        self.pages.drain(..).filter_map(|page| page.thumb).for_each(|thumb| cx.drop_image(thumb, None));
        self.current = 0;
        self.pdf = None;
        self.video = None;
        self.note = None;
        self.marks.clear();
        self.crop = WHOLE;
        self.undo.clear();
        self.redo.clear();
        self.selected = None;
        self.editor = None;
        self.board.clear();
        self.framed = None;
        self.words = None;
        self.pumping = false;
        self.unsaved = false;
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        if !self.unsaved {
            self.clear(cx);
            return cx.notify();
        }
        let answer = window.prompt(gpui::PromptLevel::Warning, "Close without saving?", Some("Your changes here will be lost. The original file stays as it is."), &["Close", "Cancel"], cx);
        cx.spawn(async move |this, cx| {
            if answer.await == Ok(0) {
                let _ = this.update(cx, |this, cx| {
                    this.clear(cx);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn go(&mut self, page: usize, cx: &mut Context<Self>) {
        if page >= self.pages.len() {
            return;
        }
        self.end_edit(cx);
        self.selected = None;
        self.current = page;
        self.board.reset();
        self.strip.scroll_to_item(page, gpui::ScrollStrategy::Nearest);
        self.pump(cx);
        self.reframe(cx);
        cx.notify();
    }

    /// Draws pages in the background, the one on screen first.
    fn pump(&mut self, cx: &mut Context<Self>) {
        if self.does() == Does::CropVideo || std::mem::replace(&mut self.pumping, true) {
            return;
        }
        let generation = self.generation;
        cx.spawn(async move |this, cx| {
            loop {
                let next = this.update(cx, |this, cx| {
                    if this.generation != generation {
                        return None;
                    }
                    let next = this.next_load();
                    this.pumping = next.is_some();
                    let (page, thumb) = next?;
                    let (file, number, cancel) = (this.files[this.pages[page].file].clone(), this.pages[page].number, this.loads.clone());
                    let pdf = this.pdf.clone();
                    Some((page, cx.background_spawn(async move { load(&file, number, pdf.as_deref(), thumb, &cancel) })))
                });
                let Ok(Some((page, task))) = next else { break };
                let loaded = task.await;
                let _ = this.update(cx, |this, cx| {
                    if this.generation == generation {
                        this.loaded(page, loaded, cx);
                    }
                });
            }
        })
        .detach();
    }

    /// The next page to draw, and whether only its small picture is needed.
    fn next_load(&self) -> Option<(usize, bool)> {
        let missing = |page: &Page| page.picture.is_none() && page.failed.is_none();
        if self.pages.get(self.current).is_some_and(missing) {
            return Some((self.current, false));
        }
        let thumb = self.pages.iter().position(|page| page.thumb.is_none() && page.failed.is_none());
        thumb.filter(|_| self.pages.len() > 1).map(|page| (page, self.pdf.is_some()))
    }

    fn loaded(&mut self, page: usize, loaded: Result<Loaded>, cx: &mut Context<Self>) {
        match loaded {
            Ok(Loaded::Thumb(picture)) => self.pages[page].thumb = Some(shown(&picture)),
            Ok(Loaded::Page { picture, size, bare }) => {
                let slot = &mut self.pages[page];
                if slot.thumb.is_none() {
                    slot.thumb = Some(shown(&shrink(&picture, 180)));
                }
                slot.size = Some(size);
                // Off-screen pictures are only kept nearby, since each takes many megabytes.
                if page.abs_diff(self.current) <= 2 {
                    slot.picture = Some(Picture { shown: shown(&picture), pixels: Arc::new(picture) });
                    slot.bare = bare.map(Arc::new);
                }
                for (i, page) in self.pages.iter_mut().enumerate() {
                    if i.abs_diff(self.current) > 2 {
                        page.picture = None;
                        page.bare = None;
                    }
                }
                self.board.stale();
                if page == self.current {
                    self.reframe(cx);
                }
            }
            Err(err) => self.pages[page].failed = Some(format!("{err:#}").into()),
        }
        cx.notify();
    }

    // Video

    fn read_frame(&mut self, cx: &mut Context<Self>) {
        let (generation, cancel, file) = (self.generation, self.loads.clone(), self.files[0].clone());
        let Some(video) = &mut self.video else { return };
        if video.reading {
            return;
        }
        let Some(at) = video.wanted.take() else { return };
        video.reading = true;
        let frame = cx.background_spawn(async move {
            with_job(&[file], &Opts::default(), &cancel, &|_| {}, &std::env::temp_dir(), |job| crop_video::frame(job, &job.input().safe, at))
        });
        cx.spawn(async move |this, cx| {
            let frame = frame.await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                let Some(video) = &mut this.video else { return };
                video.reading = false;
                match frame {
                    Ok(frame) => {
                        video.frame = Some(Arc::new(frame));
                        this.turn_frame();
                    }
                    Err(err) if video.frame.is_none() => this.pages[0].failed = Some(format!("{err:#}").into()),
                    Err(_) => {}
                }
                this.read_frame(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Shows the video frame the way the export will be turned.
    fn turn_frame(&mut self) {
        let Some(video) = &self.video else { return };
        let (w, h) = (video.clip.width as f32, video.clip.height as f32);
        self.pages[0].size = Some(if video.turn.swaps() { (h, w) } else { (w, h) });
        if let Some(frame) = &video.frame {
            let frame = video.turn.apply(frame);
            self.pages[0].picture = Some(Picture { shown: shown(&frame), pixels: Arc::new(frame) });
        }
        self.board.stale();
    }

    fn turn(&mut self, change: impl Fn(Turn) -> Turn, corner: impl Fn(Pt) -> Pt, cx: &mut Context<Self>) {
        if self.video.is_none() {
            return;
        }
        self.checkpoint();
        let (a, b) = (corner(pt(self.crop.x0, self.crop.y0)), corner(pt(self.crop.x1, self.crop.y1)));
        self.crop = Area { x0: a.x.min(b.x), y0: a.y.min(b.y), x1: a.x.max(b.x), y1: a.y.max(b.y) };
        if let Some(video) = &mut self.video {
            video.turn = change(video.turn);
        }
        self.turn_frame();
        self.fit_crop(cx);
        cx.notify();
    }

    // Beautify

    fn framing(&self, cx: &App) -> draw::Framing {
        let opts = self.options.read(cx).opts();
        let pick = |key: &str, names: &[&str], values: &[f32]| names.iter().position(|name| *name == opts.get(key)).map_or(0., |i| values[i]);
        draw::Framing {
            backdrop: match opts.get("background") {
                "Color" => draw::Backdrop::Solid(hex_color(opts.get("color")).unwrap_or([242, 242, 244])),
                "Picture" if !opts.get("picture").is_empty() => draw::Backdrop::Picture(opts.get("picture").into()),
                "Picture" => draw::Backdrop::Solid([242, 242, 244]),
                "Transparent" => draw::Backdrop::Clear,
                name => draw::Backdrop::Gradient(BACKGROUNDS.iter().position(|(other, ..)| *other == name).unwrap_or(0)),
            },
            padding: pick("padding", &["None", "Small", "Medium", "Large", "Extra large"], &[0., 0.04, 0.08, 0.13, 0.2]),
            radius: pick("corners", &["Square", "Small", "Medium", "Large"], &[0., 0.008, 0.016, 0.032]),
            shadow: pick("shadow", &["None", "Light", "Medium", "Strong"], &[0., 0.22, 0.4, 0.62]),
            aspect: ratio(opts.get("aspect")),
        }
    }

    /// Makes the framed picture again, in the background.
    fn reframe(&mut self, cx: &mut Context<Self>) {
        if self.does() != Does::Beautify {
            return;
        }
        self.framing += 1;
        let (serial, framing, current) = (self.framing, self.framing(cx), self.current);
        let Some(Page { picture: Some(picture), size: Some(size), .. }) = self.pages.get(current) else {
            self.framed = None;
            return;
        };
        let (pixels, size, cancel) = (picture.pixels.clone(), (size.0 as u32, size.1 as u32), self.loads.clone());
        let known = self.backdrop.clone();
        let made = cx.background_spawn(async move {
            let behind = match &framing.backdrop {
                draw::Backdrop::Picture(path) => Some(match known {
                    Some((old, picture)) if old == *path => picture,
                    _ => Arc::new(with_job(std::slice::from_ref(path), &Opts::default(), &cancel, &|_| {}, &std::env::temp_dir(), |job| draw::load_picture(job, &job.input().safe, Some(1600)))?.0),
                }),
                _ => None,
            };
            let made = draw::beautify(&shrink(&pixels, 1400), &framing, behind.as_deref())?;
            let (w, h, ..) = framing.layout(size.0, size.1);
            let backdrop = if let draw::Backdrop::Picture(path) = framing.backdrop { behind.map(|behind| (path, behind)) } else { None };
            anyhow::Ok((shown(&made), (w, h), backdrop))
        });
        cx.spawn(async move |this, cx| {
            let made = made.await;
            let _ = this.update(cx, |this, cx| {
                if this.framing != serial {
                    return;
                }
                match made {
                    Ok((picture, size, backdrop)) => {
                        this.framed = Some((picture, size));
                        this.backdrop = backdrop.or(this.backdrop.take());
                    }
                    Err(err) => toast_error(format!("{err:#}"), cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    // Changes

    fn new_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot { marks: self.marks.clone(), crop: self.crop, turn: self.video.as_ref().map_or(Turn::default(), |video| video.turn) }
    }

    /// Remembers how things are, before a change.
    fn checkpoint(&mut self) {
        self.undo.push(self.snapshot());
        if self.undo.len() > 200 {
            self.undo.remove(0);
        }
        self.redo.clear();
        self.unsaved = true;
        self.board.stale();
    }

    fn step(&mut self, back: bool, cx: &mut Context<Self>) {
        self.end_edit(cx);
        let now = self.snapshot();
        let (from, to) = if back { (&mut self.undo, &mut self.redo) } else { (&mut self.redo, &mut self.undo) };
        let Some(then) = from.pop() else { return };
        to.push(now);
        self.marks = then.marks;
        self.crop = then.crop;
        if let Some(video) = &mut self.video
            && video.turn != then.turn
        {
            video.turn = then.turn;
            self.turn_frame();
        }
        self.unsaved = true;
        self.selected = self.selected.filter(|id| self.marks.iter().any(|mark| mark.id == *id && mark.page == self.current));
        self.board.stale();
        cx.notify();
    }

    fn mark(&self, id: u64) -> Option<&Mark> {
        self.marks.iter().find(|mark| mark.id == id)
    }

    fn mark_mut(&mut self, id: u64) -> Option<&mut Mark> {
        self.board.stale();
        self.marks.iter_mut().find(|mark| mark.id == id)
    }

    fn selected_mark(&self) -> Option<&Mark> {
        self.selected.and_then(|id| self.mark(id))
    }

    /// Whether the mark is a field that came with the file, which stays where it is.
    fn fixed(mark: &Mark) -> bool {
        matches!(&mark.shape, Shape::Field(field) if !field.is_new())
    }

    fn remove(&mut self, cx: &mut Context<Self>) {
        let Some(mark) = self.selected_mark().filter(|mark| !Self::fixed(mark)) else { return };
        let id = mark.id;
        self.checkpoint();
        self.editor = None;
        self.marks.retain(|mark| mark.id != id);
        self.selected = None;
        cx.notify();
    }

    /// An option's value, or nothing if this tool doesn't have it.
    fn option<'a>(&self, key: &str, cx: &'a App) -> &'a str {
        let known = self.spec.groups.iter().flat_map(|group| group.opts).any(|opt| opt.key == key);
        if known { self.options.read(cx).opts().get(key) } else { "" }
    }

    fn thickness(&self, cx: &App) -> f32 {
        let value = match self.option("thickness", cx) {
            "Thin" => 2.4,
            "Thick" => 7.5,
            "Extra thick" => 12.,
            _ => 4.4,
        };
        value * self.unit()
    }

    fn text_size(&self, cx: &App) -> f32 {
        let size = self.option("size", cx);
        if let Some(points) = size.strip_suffix(" pt") {
            return points.parse().unwrap_or(12.);
        }
        let value = match size {
            "Small" => 18.,
            "Large" => 42.,
            "Extra large" => 64.,
            _ => 27.,
        };
        value * self.unit()
    }

    fn cover(&self, cx: &App) -> Shape {
        if self.does() == Does::RedactPdf {
            return Shape::Cover { look: Cover::Black, coarse: 1., seed: 0 };
        }
        let opts = self.options.read(cx).opts();
        let look = match opts.get("look") {
            "Blur" => Cover::Blur,
            "Pixelate" => Cover::Pixelate,
            _ => Cover::Black,
        };
        let strength = if self.does() == Does::RedactImage { opts.get("strength") } else { "Strong" };
        let coarse = match strength {
            "Medium" => 3.6,
            "Strongest" => 1.7,
            _ => 2.6,
        };
        Shape::Cover { look, coarse, seed: rand::random() }
    }

    fn options_changed(&mut self, cx: &mut Context<Self>) {
        let opts = self.options.read(cx).opts().clone();
        let changed: Vec<&str> = self.spec.groups.iter().flat_map(|group| group.opts).map(|opt| opt.key).filter(|key| opts.get(key) != self.seen.get(key)).collect();
        self.seen = opts;
        match self.does() {
            Does::Beautify => self.reframe(cx),
            Does::CropPdf | Does::CropVideo if changed.iter().any(|key| ["aspect", "size"].contains(key)) && !self.pages.is_empty() => {
                self.checkpoint();
                self.fit_crop(cx);
            }
            // The style is the whole tool here, so it applies to every area.
            Does::RedactImage if !changed.is_empty() && !self.marks.is_empty() => {
                self.checkpoint();
                let Shape::Cover { look, coarse, .. } = self.cover(cx) else { return };
                for mark in &mut self.marks {
                    if let Shape::Cover { look: old_look, coarse: old_coarse, .. } = &mut mark.shape {
                        (*old_look, *old_coarse) = (look, coarse);
                    }
                }
            }
            _ => {
                let Some(mark) = self.selected_mark().cloned() else { return cx.notify() };
                let mut new = mark.clone();
                for key in changed {
                    match (key, &mark.shape) {
                        ("thickness", _) => new.width = self.thickness(cx),
                        ("size", Shape::Text(Face::Sans | Face::Page)) => new.size = self.text_size(cx),
                        ("look", Shape::Cover { .. }) => new.shape = self.cover(cx),
                        _ => continue,
                    }
                    if let Some(page) = self.page_size() {
                        new.fit_text(page);
                    }
                    self.checkpoint();
                    if let Some(mark) = self.mark_mut(mark.id) {
                        *mark = new.clone();
                    }
                }
            }
        }
        cx.notify();
    }

    fn pick_color(&mut self, color: usize, cx: &mut Context<Self>) {
        self.color = color;
        let paints = self.selected_mark().is_some_and(|mark| !matches!(mark.shape, Shape::Cover { .. } | Shape::Picture(_) | Shape::Field(_)) && mark.color != COLORS[color]);
        if paints && let Some(id) = self.selected {
            self.checkpoint();
            if let Some(mark) = self.mark_mut(id) {
                mark.color = COLORS[color];
            }
        }
        cx.notify();
    }

    // Cropping

    /// The shape the crop has to keep, as width over height in shares of the page. The second part is a fixed size.
    fn crop_shape(&self, cx: &App) -> Option<(f32, Option<(f32, f32)>)> {
        let (w, h) = self.page_size()?;
        let opts = self.options.read(cx).opts();
        if self.does() == Does::CropVideo {
            let aspect = match opts.get("aspect") {
                "Original" => w / h,
                aspect => ratio(aspect)?,
            };
            return Some((aspect * h / w, None));
        }
        let paper = match opts.get("size") {
            "4 × 6 in label" => (288., 432.),
            "A4" => (595.28, 841.89),
            "A5" => (419.53, 595.28),
            "A6" => (297.64, 419.53),
            "US Letter" => (612., 792.),
            "Half Letter" => (396., 612.),
            "Square" => return Some((h / w, None)),
            _ => return None,
        };
        let share = (paper.0 / w, paper.1 / h);
        Some((share.0 / share.1, Some(share)))
    }

    /// Gives the crop the chosen shape, around the same middle.
    fn fit_crop(&mut self, cx: &mut Context<Self>) {
        let Some((shape, fixed)) = self.crop_shape(cx) else { return };
        let crop = self.crop;
        let (mut w, mut h) = fixed.unwrap_or(if crop.w() / crop.h() > shape { (crop.w(), crop.w() / shape) } else { (crop.h() * shape, crop.h()) });
        let over = w.max(h).max(1.);
        (w, h) = (w / over, h / over);
        let (x, y) = (((crop.x0 + crop.x1 - w) / 2.).clamp(0., 1. - w), ((crop.y0 + crop.y1 - h) / 2.).clamp(0., 1. - h));
        self.crop = Area { x0: x, y0: y, x1: x + w, y1: y + h };
        cx.notify();
    }

    fn trim_margins(&mut self, cx: &mut Context<Self>) {
        let Some(picture) = self.pages.get(self.current).and_then(|page| page.picture.as_ref()) else { return };
        match pdf_edit::printed_area(&picture.pixels) {
            Some(area) => {
                self.checkpoint();
                self.options.update(cx, |options, cx| options.set_value("size", "Free", cx));
                self.seen.set("size", "Free");
                self.crop = area;
                cx.notify();
            }
            None => toast_error("This page is blank", cx),
        }
    }

    // Typing

    fn edit(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.end_edit(cx);
        let Some(mark) = self.mark(id) else { return };
        let (text, mode, hint) = match &mark.shape {
            Shape::Text(_) => (mark.text.clone(), Mode::Area, "Type here"),
            Shape::Field(Field { kind: Kind::Tick { .. }, .. }) => return,
            Shape::Field(field) => {
                let lines = matches!(field.kind, Kind::Text { lines: true, .. });
                (field.value.clone(), if lines { Mode::Area } else { Mode::Line }, "")
            }
            _ => return,
        };
        let editor = cx.new(|cx| {
            let mut editor = Editor::new(mode, hint, cx);
            editor.set_text(&text, cx);
            editor
        });
        cx.subscribe_in(&editor, window, move |this, editor, event: &EditorEvent, window, cx| match event {
            EditorEvent::Changed => {
                let text = editor.read(cx).text().to_string();
                this.typed(id, text, cx);
            }
            EditorEvent::Submitted => this.next_field(false, window, cx),
        })
        .detach();
        window.focus(&gpui::Focusable::focus_handle(editor.read(cx), cx), cx);
        self.checkpoint();
        self.selected = Some(id);
        self.editor = Some((id, editor));
        cx.notify();
    }

    fn typed(&mut self, id: u64, text: String, cx: &mut Context<Self>) {
        let page = self.page_size();
        let Some(mark) = self.mark_mut(id) else { return };
        if let Shape::Field(field) = &mark.shape {
            let text = match field.max {
                Some(max) if max > 0 => text.chars().take(max).collect(),
                _ => text,
            };
            self.answer(id, text);
        } else {
            mark.text = text;
            if let Some(page) = page {
                mark.fit_text(page);
            }
        }
        cx.notify();
    }

    /// Sets a field's value, on every place the same field appears.
    fn answer(&mut self, id: u64, value: String) {
        let Some(Mark { shape: Shape::Field(field), .. }) = self.mark(id) else { return };
        let (name, fresh) = (field.name.clone(), field.is_new());
        for mark in &mut self.marks {
            if let Shape::Field(field) = &mut mark.shape
                && (mark.id == id || (!fresh && !field.is_new() && field.name == name))
            {
                field.value.clone_from(&value);
            }
        }
        self.unsaved = true;
        self.board.stale();
    }

    /// Finishes typing. Text that was left empty goes away.
    fn end_edit(&mut self, cx: &mut Context<Self>) {
        let Some((id, _)) = self.editor.take() else { return };
        let before = self.undo.last().and_then(|then| then.marks.iter().find(|mark| mark.id == id));
        let same = |a: &Mark, b: &Mark| match (&a.shape, &b.shape) {
            (Shape::Field(a), Shape::Field(b)) => a.value == b.value,
            _ => a.text == b.text,
        };
        let unchanged = before.is_some_and(|before| self.mark(id).is_some_and(|mark| same(before, mark)));
        if unchanged {
            self.undo.pop();
        }
        if self.mark(id).is_some_and(|mark| matches!(mark.shape, Shape::Text(_)) && mark.text.trim().is_empty()) {
            self.marks.retain(|mark| mark.id != id);
            self.selected = None;
            self.board.stale();
        }
        cx.notify();
    }

    fn click_field(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.end_edit(cx);
        self.selected = Some(id);
        let Some(Mark { shape: Shape::Field(field), .. }) = self.mark(id) else { return };
        if field.locked {
            return toast_error("This field can’t be changed", cx);
        }
        match &field.kind {
            Kind::Tick { on, radio } => {
                let value = if field.ticked() && !radio { "Off".to_string() } else { on.clone() };
                self.checkpoint();
                self.answer(id, value);
            }
            Kind::Choice { editable: false, .. } => {}
            _ => self.edit(id, window, cx),
        }
        cx.notify();
    }

    fn next_field(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        let now = self.selected;
        self.end_edit(cx);
        let fields: Vec<(u64, usize)> = self
            .marks
            .iter()
            .filter(|mark| matches!(&mark.shape, Shape::Field(field) if !field.locked && !matches!(field.kind, Kind::Tick { .. })))
            .map(|mark| (mark.id, mark.page))
            .collect();
        let at = fields.iter().position(|(id, _)| Some(*id) == now);
        let next = match (at, back) {
            (Some(at), false) => at + 1,
            (Some(at), true) => at.wrapping_sub(1),
            (None, _) => 0,
        };
        let Some((id, page)) = fields.get(next).copied() else {
            window.focus(&self.focus, cx);
            return;
        };
        if page != self.current {
            self.go(page, cx);
        }
        self.click_field(id, window, cx);
    }

    fn paste(&mut self, cx: &mut Context<Self>) {
        if !self.spec.many {
            return;
        }
        for entry in cx.read_from_clipboard().map(|item| item.entries().to_vec()).unwrap_or_default() {
            match entry {
                ClipboardEntry::Image(image) => {
                    let folder = match &self.pasted {
                        Some(folder) => folder.path().to_path_buf(),
                        None => match tempfile::tempdir() {
                            Ok(folder) => self.pasted.insert(folder).path().to_path_buf(),
                            Err(err) => return toast_error(err, cx),
                        },
                    };
                    let path = crate::jobs::free_path(&folder, "Pasted image.png");
                    return match std::fs::write(&path, image.bytes()) {
                        Ok(()) => self.open(vec![path], cx),
                        Err(err) => toast_error(err, cx),
                    };
                }
                ClipboardEntry::ExternalPaths(paths) => return self.open(paths.paths().to_vec(), cx),
                ClipboardEntry::String(_) => {}
            }
        }
        toast_error("There is no image on the clipboard", cx);
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        if key.key == "tab" && self.does() == Does::FillForms {
            self.next_field(key.modifiers.shift, window, cx);
            return cx.stop_propagation();
        }
        if self.editor.is_some() || key.modifiers.control || key.modifiers.alt || key.modifiers.platform || !self.focus.is_focused(window) {
            return;
        }
        if let Some(found) = self.spec.brushes.iter().find(|brush| brush.key == key.key) {
            self.brush = found.brush;
            cx.stop_propagation();
            return cx.notify();
        }
        let by = match key.key.as_str() {
            "left" => pt(-1., 0.),
            "right" => pt(1., 0.),
            "up" => pt(0., -1.),
            "down" => pt(0., 1.),
            _ => return,
        };
        let far = if key.modifiers.shift { 10. } else { 1. } * self.unit();
        if let (Some(size), Some(mark)) = (self.page_size(), self.selected_mark().filter(|mark| !Self::fixed(mark))) {
            let id = mark.id;
            self.checkpoint();
            if let Some(mark) = self.mark_mut(id) {
                for p in [&mut mark.a, &mut mark.b] {
                    *p = pt(p.x + by.x * far / size.0, p.y + by.y * far / size.1);
                }
            }
            cx.stop_propagation();
            cx.notify();
        }
    }

    // Looks

    fn tool_button(&self, id: &'static str, symbol: &'static str, hint: String, press: Press, click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        let (hover, on, enabled) = (t.control_hover, press == Press::On, press != Press::Off);
        div()
            .id(id)
            .size(px(30.))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(8.))
            .child(icon(symbol, 16., if on { gpui::white() } else { t.text }))
            .when(on, |d| d.bg(t.accent))
            .when(!enabled, |d| d.opacity(0.35))
            .when(enabled, |d| d.cursor_pointer().when(!on, |d| d.hover(move |s| s.bg(hover))).on_click(cx.listener(move |this, _, window, cx| click(this, window, cx))))
            .tooltip(move |_, cx| cx.new(|_| Hint(hint.clone().into())).into())
    }

    fn toolbar(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let line = || div().w(px(1.)).h(px(20.)).mx(px(4.)).flex_none().bg(t.separator);
        let mut bar = div().pb(px(12.)).flex().flex_wrap().items_center().gap(px(3.));
        for found in self.spec.brushes {
            let brush = found.brush;
            bar = bar.child(self.tool_button(found.name, found.icon, format!("{} ({})", found.name, found.key.to_uppercase()), if self.brush == brush { Press::On } else { Press::Ready }, move |this, _, cx| {
                this.end_edit(cx);
                this.brush = brush;
                if brush != Brush::Select {
                    this.selected = None;
                }
                cx.notify();
            }, cx));
        }
        if !self.spec.colors.is_empty() {
            bar = bar.child(line()).children(self.spec.colors.iter().map(|ix| {
                let (ix, [r, g, b]) = (*ix, COLORS[*ix]);
                let color = gpui::rgb(u32::from_be_bytes([0, r, g, b]));
                div()
                    .id(("color", ix))
                    .size(px(24.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .border_2()
                    .border_color(if self.color == ix { t.accent } else { gpui::transparent_black() })
                    .cursor_pointer()
                    .child(div().size(px(16.)).rounded_full().bg(color).border_1().border_color(t.text_faint))
                    .on_click(cx.listener(move |this, _, _, cx| this.pick_color(ix, cx)))
            }));
        }
        match self.does() {
            Does::Beautify => {
                let now = self.options.read(cx).opts().get("background").to_string();
                bar = bar.children(BACKGROUNDS.iter().enumerate().map(|(i, (name, from, to))| {
                    let paint = |[r, g, b]: Rgb| gpui::Hsla::from(gpui::rgb(u32::from_be_bytes([0, r, g, b])));
                    let name: &'static str = name;
                    div()
                        .id(("background", i))
                        .p(px(2.))
                        .rounded(px(10.))
                        .border_2()
                        .border_color(if now == name { t.accent } else { gpui::transparent_black() })
                        .cursor_pointer()
                        .child(div().w(px(34.)).h(px(22.)).rounded(px(6.)).bg(gpui::linear_gradient(135., gpui::linear_color_stop(paint(*from), 0.), gpui::linear_color_stop(paint(*to), 1.))))
                        .on_click(cx.listener(move |this, _, _, cx| this.options.update(cx, |options, cx| options.set_value("background", name, cx))))
                        .tooltip(move |_, cx| cx.new(|_| Hint(name.into())).into())
                }));
            }
            Does::CropVideo => {
                bar = bar
                    .child(self.tool_button("left", "rotate-ccw", "Rotate left".into(), Press::Ready, |this, _, cx| this.turn(|turn| turn.right(3), |p| pt(p.y, 1. - p.x), cx), cx))
                    .child(self.tool_button("right", "rotate-cw", "Rotate right".into(), Press::Ready, |this, _, cx| this.turn(|turn| turn.right(1), |p| pt(1. - p.y, p.x), cx), cx))
                    .child(self.tool_button("mirror", "flip-horizontal", "Flip left to right".into(), Press::Ready, |this, _, cx| this.turn(Turn::mirror, |p| pt(1. - p.x, p.y), cx), cx))
                    .child(self.tool_button("flip", "flip-vertical", "Flip upside down".into(), Press::Ready, |this, _, cx| this.turn(|turn| turn.mirror().right(2), |p| pt(p.x, 1. - p.y), cx), cx));
            }
            Does::CropPdf => bar = bar.child(button("trim", "Trim Margins").icon("crop").on_click(cx.listener(|this, _, _, cx| this.trim_margins(cx)))),
            _ => {}
        }
        if self.crops() {
            bar = bar.child(div().pl(px(6.)).child(button("whole", "Reset Crop").on_click(cx.listener(|this, _, _, cx| {
                this.checkpoint();
                this.crop = WHOLE;
                this.fit_crop(cx);
                cx.notify();
            }))));
        }
        let removable = self.selected_mark().is_some_and(|mark| !Self::fixed(mark));
        bar = bar.child(div().flex_1());
        if self.does() != Does::Beautify {
            if !self.crops() {
                bar = bar.child(self.tool_button("remove", "trash-2", "Remove (Delete)".into(), Press::when(removable), |this, _, cx| this.remove(cx), cx));
            }
            bar = bar
                .child(self.tool_button("undo", "undo-2", "Undo (Ctrl Z)".into(), Press::when(!self.undo.is_empty()), |this, _, cx| this.step(true, cx), cx))
                .child(self.tool_button("redo", "redo-2", "Redo (Ctrl Shift Z)".into(), Press::when(!self.redo.is_empty()), |this, _, cx| this.step(false, cx), cx))
                .child(line());
        }
        bar.child(self.tool_button("zoom-out", "zoom-out", "Zoom out (Ctrl −)".into(), Press::when(self.board.zoom() > 1.), |this, _, cx| this.zoom(1. / 1.4, None, cx), cx))
            .child(self.tool_button("zoom-in", "zoom-in", "Zoom in (Ctrl +)".into(), Press::when(self.board.zoom() < board::MOST_ZOOM), |this, _, cx| this.zoom(1.4, None, cx), cx))
            .child(line())
            .when(self.spec.many, |d| d.child(button("add", "Add…").icon("plus").on_click(cx.listener(|_, _, _, cx| pick_paths(false, true, cx, Self::open)))))
            .child(div().pl(px(5.)).child(button("close", "Close").disabled(self.busy.is_some()).on_click(cx.listener(|this, _, window, cx| this.close(window, cx)))))
    }

    fn page_strip(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let list = uniform_list("strip", self.pages.len(), cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
            let t = theme(cx);
            range.map(|ix| this.strip_row(ix, &t, cx)).collect::<Vec<_>>()
        }))
        .track_scroll(&self.strip)
        .flex_1();
        div().w(px(112.)).flex_none().flex().flex_col().rounded(px(14.)).bg(t.inset).p(px(6.)).child(list)
    }

    fn strip_row(&self, ix: usize, t: &Theme, cx: &mut Context<Self>) -> gpui::AnyElement {
        let page = &self.pages[ix];
        let marks = self.marks.iter().filter(|mark| mark.page == ix && !Self::fixed(mark)).count();
        let picture = match (&page.thumb, &page.failed) {
            (Some(thumb), _) => img(thumb.clone()).max_w(px(82.)).max_h(px(82.)).object_fit(gpui::ObjectFit::Contain).into_any_element(),
            (_, Some(_)) => icon("circle-alert", 18., t.orange).into_any_element(),
            _ => icon("image", 18., t.text_faint).into_any_element(),
        };
        div().id(ix).h(px(114.)).w_full().py(px(3.)).cursor_pointer().on_click(cx.listener(move |this, _, _, cx| this.go(ix, cx))).child(
            div()
                .size_full()
                .relative()
                .flex()
                .flex_col()
                .items_center()
                .justify_between()
                .p(px(5.))
                .rounded(px(10.))
                .when(ix == self.current, |d| d.bg(t.accent_soft))
                .child(div().h(px(82.)).w_full().flex().items_center().justify_center().child(picture))
                .child(small((ix + 1).to_string(), if ix == self.current { t.accent_text } else { t.text_soft }))
                .when(marks > 0, |d| {
                    d.child(div().absolute().top(px(3.)).right(px(3.)).min_w(px(17.)).h(px(17.)).px(px(4.)).flex().items_center().justify_center().rounded_full().bg(t.accent).text_color(gpui::white()).text_size(px(10.5)).font_weight(FontWeight::BOLD).child(marks.to_string()))
                }),
        ).into_any_element()
    }

    fn drop_zone(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let many = self.spec.many;
        let kinds = self.spec.accepts.iter().map(|ext| ext.to_uppercase()).collect::<Vec<_>>().join(", ");
        card(t).flex_1().flex().items_center().justify_center().child(
            empty_state(self.tool.icon, if self.opening { "Opening…".to_string() } else { format!("Drop {} here", self.spec.noun) }, format!("Works with {kinds}. Your original isn’t changed."), t).child(
                div()
                    .pt(px(8.))
                    .flex()
                    .gap(px(8.))
                    .child(button("choose", if many { "Choose Files…" } else { "Choose File…" }).primary().disabled(self.opening).on_click(cx.listener(move |_, _, _, cx| pick_paths(false, many, cx, Self::open))))
                    .when(many, |d| d.child(button("paste", "Paste").icon("clipboard").on_click(cx.listener(|this, _, _, cx| this.paste(cx))))),
            ),
        )
    }
}

struct Hint(SharedString);

impl Render for Hint {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        div().px(px(9.)).py(px(5.)).rounded(px(8.)).bg(t.popover).border_1().border_color(t.card_border).text_color(t.text).text_size(px(12.)).child(self.0.clone())
    }
}

fn hex_color(text: &str) -> Option<Rgb> {
    let hex = text.trim().trim_start_matches('#');
    let value = u32::from_str_radix(hex, 16).ok().filter(|_| hex.len() == 6)?;
    Some([(value >> 16) as u8, (value >> 8) as u8, value as u8])
}

/// Reads one page, as a small picture for the strip or a large one for the canvas.
fn load(file: &Path, number: usize, pdf: Option<&Pdf>, thumb: bool, cancel: &Cancel) -> Result<Loaded> {
    with_job(&[file.to_path_buf()], &Opts::default(), cancel, &|_| {}, &std::env::temp_dir(), |job| {
        let safe = &job.input().safe;
        let Some(pdf) = pdf else {
            let (picture, (w, h)) = draw::load_picture(job, safe, Some(PREVIEW))?;
            return Ok(Loaded::Page { picture, size: (w as f32, h as f32), bare: None });
        };
        if thumb {
            return Ok(Loaded::Thumb(pdf_edit::page_picture(job, safe, number, 180)?));
        }
        let bare = pdf.bare.as_ref().map(|bare| pdf_edit::page_picture(job, bare, number, PREVIEW)).transpose()?;
        Ok(Loaded::Page { picture: pdf_edit::page_picture(job, safe, number, PREVIEW)?, size: pdf.boxes[number].size(), bare })
    })
}

impl Drop for CanvasView {
    fn drop(&mut self) {
        self.loads.stop();
        if let Some(busy) = &self.busy {
            busy.cancel.stop();
        }
    }
}

impl Render for CanvasView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        let accent = t.accent;
        let main = if self.pages.is_empty() {
            div().flex_1().min_w(px(0.)).flex().child(self.drop_zone(&t, cx))
        } else {
            let canvas = card(&t)
                .flex_1()
                .min_h(px(0.))
                .p(px(14.))
                .flex()
                .flex_col()
                .child(self.toolbar(&t, cx))
                .child(div().flex_1().min_h(px(0.)).flex().gap(px(10.)).when(self.pages.len() > 1, |d| d.child(self.page_strip(&t, cx))).child(self.stage(&t, cx)));
            div().flex_1().min_w(px(0.)).flex().flex_col().gap(GAP).child(canvas).child(self.action_bar(&t, cx))
        };
        let side = div().w(SIDEBAR).flex_none().flex().flex_col().gap(GAP).children(self.side_card(&t, cx)).child(card(&t).flex_1().min_h(px(0.)).child(self.options.clone()));
        tool_page(self.tool, &t, cx)
            .key_context("Canvas")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .on_action(cx.listener(|this, _: &Remove, _, cx| this.remove(cx)))
            .on_action(cx.listener(|this, _: &Undo, _, cx| this.step(true, cx)))
            .on_action(cx.listener(|this, _: &Redo, _, cx| this.step(false, cx)))
            .on_action(cx.listener(|this, _: &Paste, _, cx| this.paste(cx)))
            .on_action(cx.listener(|this, _: &CopyResult, _, cx| {
                if matches!(this.does(), Does::Annotate | Does::Beautify) {
                    this.export(true, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ZoomIn, _, cx| this.zoom(1.4, None, cx)))
            .on_action(cx.listener(|this, _: &ZoomOut, _, cx| this.zoom(1. / 1.4, None, cx)))
            .on_action(cx.listener(|this, _: &ZoomFit, _, cx| {
                this.board.reset();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &NextPage, _, cx| this.go(this.current + 1, cx)))
            .on_action(cx.listener(|this, _: &PreviousPage, _, cx| this.go(this.current.saturating_sub(1), cx)))
            .on_action(cx.listener(|this, _: &Escape, window, cx| {
                if this.editor.is_none() && this.selected.is_none() {
                    return cx.propagate();
                }
                this.end_edit(cx);
                this.selected = None;
                window.focus(&this.focus, cx);
                cx.notify();
            }))
            .drag_over::<ExternalPaths>(move |s, _, _, _| s.border_color(accent))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| this.open(paths.paths().to_vec(), cx)))
            .child(div().flex_1().min_h(px(0.)).flex().gap(GAP).child(main).child(side))
    }
}
