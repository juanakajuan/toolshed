//! Saving and copying what a canvas tool made.

use std::collections::BTreeMap;

use anyhow::Context as _;
use gpui::{ClipboardItem, Image, ImageFormat};

use super::*;
use crate::jobs::{Job, free_path};
use crate::store::{OutputKind, Store};
use crate::tools::images::strip;
use crate::ui::widgets::{bar, figure, title};

/// What a run reports: how far along it is, then its result.
enum Step {
    Progress(f32),
    Done(Result<Made>),
}

enum Made {
    /// The new files, and anything worth saying about them.
    Files(Vec<PathBuf>, Option<String>),
    Copied(Vec<u8>),
}

/// Everything a run needs, taken from the screen when it starts.
struct Work {
    does: Does,
    files: Vec<PathBuf>,
    /// The file and size of each page.
    pages: Vec<(usize, Option<(f32, f32)>)>,
    current: usize,
    marks: Vec<Mark>,
    crop: Area,
    fixed: Option<(f32, f32)>,
    framing: Option<draw::Framing>,
    pdf: Option<Arc<Pdf>>,
    video: Option<(Clip, Turn)>,
    opts: Opts,
    copy: bool,
}

impl CanvasView {
    pub(super) fn export(&mut self, copy: bool, cx: &mut Context<Self>) {
        self.end_edit(cx);
        if self.busy.is_some() || self.pages.is_empty() {
            return;
        }
        if let Some(why) = self.missing(cx) {
            return toast_error(why, cx);
        }
        let work = Work {
            does: self.does(),
            files: self.files.clone(),
            pages: self.pages.iter().map(|page| (page.file, page.size)).collect(),
            current: self.current,
            marks: self.marks.clone(),
            crop: self.crop,
            fixed: Some(()).filter(|()| self.does() == Does::CropPdf).and_then(|()| self.crop_shape(cx)).and_then(|(_, fixed)| {
                let (w, h) = self.page_size()?;
                fixed.map(|_| (self.crop.w() * w, self.crop.h() * h))
            }),
            framing: (self.does() == Does::Beautify).then(|| self.framing(cx)),
            pdf: self.pdf.clone(),
            video: self.video.as_ref().map(|video| (video.clip.clone(), video.turn)),
            opts: self.options.read(cx).opts().clone(),
            copy,
        };
        let kind = match self.does() {
            Does::CropVideo => OutputKind::Video,
            Does::CropPdf | Does::SignPdf | Does::FillForms | Does::RedactPdf => OutputKind::Documents,
            _ => OutputKind::Images,
        };
        let root = Store::get(cx).destination_for(kind);
        let cancel = Arc::new(Cancel::default());
        self.busy = Some(Busy { cancel: cancel.clone(), progress: 0. });
        let (tx, steps) = async_channel::unbounded();
        let (stop, revision) = (cancel.clone(), self.undo.len());
        std::thread::spawn(move || {
            let report = |fraction| drop(tx.send_blocking(Step::Progress(fraction)));
            let files = work.files.clone();
            let made = with_job(&files, &work.opts, &cancel, &report, &root, |job| run(job, &work, &root));
            let _ = tx.send_blocking(Step::Done(made));
        });
        cx.spawn(async move |this, cx| {
            while let Ok(step) = steps.recv().await {
                let _ = this.update(cx, |this, cx| {
                    match step {
                        Step::Progress(fraction) => {
                            if let Some(busy) = &mut this.busy {
                                busy.progress = fraction;
                            }
                        }
                        Step::Done(made) => {
                            this.busy = None;
                            if this.undo.len() == revision && made.is_ok() && !copy {
                                this.unsaved = false;
                            }
                            finished(made, stop.stopped(), cx);
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
        cx.notify();
    }

    /// Why there is nothing to save yet.
    fn missing(&self, cx: &App) -> Option<&'static str> {
        let opts = self.options.read(cx).opts();
        match self.does() {
            Does::RedactImage if self.marks.is_empty() => Some("Drag over the picture to cover something first"),
            Does::RedactPdf if self.marks.is_empty() => Some("Drag over a page, or find some text, to redact it first"),
            Does::SignPdf if self.marks.is_empty() => Some("Place your signature on a page first"),
            Does::Beautify if opts.get("background") == "Picture" && opts.get("picture").is_empty() => Some("Choose a background picture first"),
            Does::Beautify if opts.get("background") == "Color" && hex_color(opts.get("color")).is_none() => Some("Enter the color like #F2F2F4"),
            Does::CropVideo if self.crop == WHOLE && self.video.as_ref().is_some_and(|video| video.turn == Turn::default()) => Some("Drag the frame, rotate or flip first"),
            Does::CropPdf if self.crop == WHOLE && opts.get("pages") != "Each page’s margins" => Some("Drag the frame to crop first"),
            _ => None,
        }
    }

    pub(super) fn action_bar(&mut self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let page = self.page_size();
        let name = self.pages.get(self.current).map(|page| format::file_name(&self.files[page.file])).unwrap_or_default();
        let own: Vec<&Mark> = self.marks.iter().filter(|mark| !Self::fixed(mark)).collect();
        let pages = own.iter().map(|mark| mark.page).collect::<std::collections::BTreeSet<_>>().len();
        let whole = |v: f32| format::thousands(v.round() as u64);
        let points = |v: f32| format!("{:.1}", v / 72. * 2.54);
        let (number, unit, note) = match (self.does(), page) {
            (Does::CropVideo, Some((w, h))) => {
                let (_, _, cw, ch) = crop_video::crop_pixels(self.crop, w as u32, h as u32);
                (format!("{cw} × {ch}"), "px", format!("{name} · from {w} × {h}"))
            }
            (Does::CropPdf, Some(_)) if self.trims_each() => (self.pages.len().to_string(), if self.pages.len() == 1 { "page" } else { "pages" }, format!("{name} · each trimmed to what is on it")),
            (Does::CropPdf, Some((w, h))) => {
                (format!("{} × {}", points(self.crop.w() * w), points(self.crop.h() * h)), "cm", format!("{name} · page is {} × {} cm", points(w), points(h)))
            }
            (Does::Beautify | Does::Annotate, Some((w, h))) => (format!("{} × {}", whole(w), whole(h)), "px", name),
            (Does::RedactImage | Does::RedactPdf, _) => {
                let place = if self.pdf.is_some() { "page" } else { "image" };
                let what = if own.len() == 1 { "area" } else { "areas" };
                (own.len().to_string(), what, if own.is_empty() { name } else { format!("{name} · on {}", format::count(pages, place)) })
            }
            (Does::SignPdf, _) => (own.len().to_string(), if own.len() == 1 { "mark" } else { "marks" }, name),
            (Does::FillForms, _) => {
                // Radio buttons are several places for one answer.
                let mut answers = BTreeMap::new();
                for mark in &self.marks {
                    if let Shape::Field(field) = &mark.shape {
                        *answers.entry(&field.name).or_insert(false) |= !field.value.is_empty() && field.value != "Off";
                    }
                }
                let (all, done) = (answers.len(), answers.values().filter(|done| **done).count());
                let note = self.note.clone().map_or(name.clone(), |note| format!("{name} · {note}"));
                (if all == 0 { own.len().to_string() } else { format!("{done} of {all}") }, if all == 0 { "added" } else { "filled in" }, note)
            }
            (_, None) => (String::new(), "", name),
        };
        let progress = self.busy.as_ref().map(|busy| busy.progress);
        let mut row = soft_card(t).flex_none().p(px(18.)).flex().items_center().gap(px(8.)).child(
            div()
                .flex_1()
                .min_w(px(0.))
                .child(if number.is_empty() { title("Loading…", 17.) } else { figure(number, unit, 26., t) })
                .child(small(note, t.text_soft).pt(px(6.)).truncate()),
        );
        if self.does() == Does::CropVideo && progress.is_none() {
            row = row.child(self.scrubber(t, cx));
        }
        match progress {
            Some(progress) => {
                let steady = matches!(self.does(), Does::CropVideo | Does::RedactPdf) || self.pages.len() > 1 && self.spec.many;
                row.when(steady, |d| d.child(small(format!("{:.0}%", progress * 100.), t.accent_text).font_weight(FontWeight::SEMIBOLD)).child(div().w(px(170.)).child(bar(progress, t.accent, t.control))))
                    .when(!steady, |d| d.child(small("Working…", t.text_soft)))
                    .child(button("stop", "Stop").on_click(cx.listener(|this, _, _, _| {
                        if let Some(busy) = &this.busy {
                            busy.cancel.stop();
                        }
                    })))
            }
            None => {
                let many = self.does() == Does::Beautify && self.pages.len() > 1;
                row.when(matches!(self.does(), Does::Annotate | Does::Beautify), |d| {
                    d.child(button("copy", "Copy Image").icon("copy").on_click(cx.listener(|this, _, _, cx| this.export(true, cx))))
                })
                .child(button("export", if many { "Save All" } else { self.spec.verb }).primary().on_click(cx.listener(|this, _, _, cx| this.export(false, cx))))
            }
        }
    }
}

fn finished(made: Result<Made>, stopped: bool, cx: &mut App) {
    match made {
        Ok(Made::Copied(png)) => {
            cx.write_to_clipboard(ClipboardItem::new_image(&Image::from_bytes(ImageFormat::Png, png)));
            toast("Image copied", None, cx);
        }
        Ok(Made::Files(files, note)) => {
            let text = match &files[..] {
                [only] => format!("Saved to {}", format::tilde(only)),
                many => format!("Saved {} to {}", format::count(many.len(), "image"), format::tilde(many[0].parent().unwrap_or(Path::new("")))),
            };
            toast(note.map_or(text.clone(), |note| format!("{text}. {note}")), files.into_iter().next(), cx);
        }
        Err(_) if stopped => toast("Stopped. Nothing was saved.", None, cx),
        Err(err) => toast_error(format!("{err:#}"), cx),
    }
}

fn run(job: &Job, work: &Work, root: &Path) -> Result<Made> {
    let stem = |file: usize| work.files[file].file_stem().unwrap_or_default().to_string_lossy().into_owned();
    // Moved out of the work folder only once complete.
    let keep = |made: &Path, name: String| -> Result<PathBuf> {
        let path = free_path(root, &name);
        std::fs::rename(made, &path).with_context(|| format!("could not save {name}"))?;
        Ok(path)
    };
    let one = |made: &Path, name: String, note: Option<String>| Ok(Made::Files(vec![keep(made, name)?], note));
    match work.does {
        Does::RedactImage | Does::Annotate | Does::Beautify => pictures(job, work, &stem, &keep),
        Does::CropVideo => {
            let (clip, turn) = work.video.as_ref().context("there is no video open")?;
            let ext = work.opts.get("format").to_lowercase();
            let made = crop_video::export(job, clip, *turn, work.crop, &ext, work.opts.get("quality"))?;
            let suffix = if work.crop == WHOLE { "rotated" } else { "cropped" };
            one(&made, format!("{} {suffix}.{ext}", stem(0)), None)
        }
        Does::CropPdf | Does::SignPdf | Does::FillForms | Does::RedactPdf => {
            let pdf = work.pdf.as_ref().context("there is no PDF open")?;
            let out = job.work("out.pdf");
            if work.does == Does::RedactPdf {
                let mut areas: BTreeMap<usize, Vec<Area>> = BTreeMap::new();
                for mark in &work.marks {
                    areas.entry(mark.page).or_default().push(mark.area());
                }
                let language = work.opts.on("searchable").then(|| work.opts.get("lang").trim());
                if let Some(language) = language {
                    check_language(job, language)?;
                }
                let more = pdf_edit::redact(job, &pdf.doc, &areas, language, &out)?;
                let note = (more > 0).then(|| format!("{} without black areas also became {}", format::count(more, "page"), if more == 1 { "a picture" } else { "pictures" }));
                return one(&out, format!("{} redacted.pdf", stem(0)), note);
            }
            let mut doc = pdf.doc.clone();
            let own = || work.marks.iter();
            let suffix = match work.does {
                Does::CropPdf => {
                    pdf_edit::crop(&mut doc, &crops(job, work, pdf)?)?;
                    "cropped"
                }
                Does::SignPdf => {
                    pdf_edit::add_marks(&mut doc, &pdf.boxes, own())?;
                    "signed"
                }
                _ => {
                    let flat = work.opts.get("result") == "Flatten";
                    let fields = own().filter_map(|mark| if let Shape::Field(field) = &mark.shape { Some((mark.page, mark.area(), field)) } else { None });
                    pdf_form::fill(&mut doc, &pdf.boxes, fields, flat)?;
                    pdf_edit::add_marks(&mut doc, &pdf.boxes, own())?;
                    if flat { "filled" } else { "fillable" }
                }
            };
            pdf_edit::save(&mut doc, &out)?;
            one(&out, format!("{} {suffix}.pdf", stem(0)), None)
        }
    }
}

type Stem<'a> = &'a dyn Fn(usize) -> String;
type Keep<'a> = &'a dyn Fn(&Path, String) -> Result<PathBuf>;

fn pictures(job: &Job, work: &Work, stem: Stem, keep: Keep) -> Result<Made> {
    let marks = |page: usize| work.marks.iter().filter(|mark| mark.page == page).cloned().collect::<Vec<_>>();
    let chosen: Vec<usize> = match work.does {
        _ if work.copy => vec![work.current],
        Does::Beautify => (0..work.pages.len()).collect(),
        // Pictures without marks have nothing new to save, unless it is the only one.
        _ => (0..work.pages.len()).filter(|page| work.pages.len() == 1 || !marks(*page).is_empty()).collect(),
    };
    if chosen.is_empty() {
        bail!("Draw on a picture first");
    }
    let mut files = Vec::new();
    for (i, page) in chosen.iter().enumerate() {
        job.progress(i as f32 / chosen.len() as f32);
        let (file, size) = work.pages[*page];
        let input = &job.inputs[file];
        let ext = format::extension(&input.path);
        let made = if let Some(framing) = &work.framing {
            let behind = match &framing.backdrop {
                draw::Backdrop::Picture(path) => Some(with_job(std::slice::from_ref(path), job.opts, &Cancel::default(), &|_| {}, &std::env::temp_dir(), |job| draw::load_picture(job, &job.input().safe, None))?.0),
                _ => None,
            };
            let base = draw::load_picture(job, &input.safe, None)?.0;
            let made = draw::beautify(&base, framing, behind.as_ref())?;
            let out = job.work("framed.png");
            std::fs::write(&out, draw::png(&made)?)?;
            out
        } else {
            let ext = match (work.does, work.opts_format()) {
                (Does::Annotate, Some("JPEG")) if !work.copy => "jpg",
                (Does::Annotate, _) => "png",
                _ => ext.as_str(),
            };
            let size = match size {
                Some(size) => size,
                None => {
                    let (w, h) = draw::load_picture(job, &input.safe, Some(16))?.1;
                    (w as f32, h as f32)
                }
            };
            let marks = marks(*page);
            if marks.is_empty() {
                let mut cmd = draw::magick_read(job, &input.safe)?;
                strip(&mut cmd);
                draw::save_as(job, cmd, ext)?
            } else {
                draw::save_marked(job, &input.safe, &marks, size, ext)?
            }
        };
        if work.copy {
            return Ok(Made::Copied(std::fs::read(made)?));
        }
        let word = match work.does {
            Does::RedactImage => "redacted",
            Does::Annotate => "annotated",
            _ => "framed",
        };
        files.push(keep(&made, format!("{} {word}.{}", stem(file), format::extension(&made)))?);
    }
    Ok(Made::Files(files, None))
}

impl Work {
    fn opts_format(&self) -> Option<&str> {
        (self.does == Does::Annotate).then(|| self.opts.get("format"))
    }
}

fn crops(job: &Job, work: &Work, pdf: &Pdf) -> Result<Vec<(PageBox, Area)>> {
    let each = |page: &PageBox| {
        // A paper size is the same on every page, whatever the page's own size.
        let Some((w, h)) = work.fixed else { return work.crop };
        let (pw, ph) = page.size();
        let (w, h) = ((w / pw).min(1.), (h / ph).min(1.));
        let middle = |low: f32, high: f32, size: f32| ((low + high - size) / 2.).clamp(0., 1. - size);
        let (x, y) = (middle(work.crop.x0, work.crop.x1, w), middle(work.crop.y0, work.crop.y1, h));
        Area { x0: x, y0: y, x1: x + w, y1: y + h }
    };
    match work.opts.get("pages") {
        "Only this page" => Ok(vec![(pdf.boxes[work.current].clone(), work.crop)]),
        "Each page’s margins" => {
            let mut found = Vec::new();
            for (i, page) in pdf.boxes.iter().enumerate() {
                job.progress(i as f32 / pdf.boxes.len() as f32);
                // Blank pages stay as they are.
                if let Some(area) = pdf_edit::printed_area(&pdf_edit::page_picture(job, &job.input().safe, i, 1000)?) {
                    found.push((page.clone(), area));
                }
            }
            Ok(found)
        }
        _ => Ok(pdf.boxes.iter().map(|page| (page.clone(), each(page))).collect()),
    }
}

fn check_language(job: &Job, language: &str) -> Result<()> {
    let installed = job.exec(std::process::Command::new("tesseract").arg("--list-langs"))?;
    for code in language.split('+').map(str::trim) {
        if code.is_empty() || !installed.lines().any(|line| line.trim() == code) {
            bail!("No text recognition data for “{code}”. Install it with: sudo pacman -S tesseract-data-{code}");
        }
    }
    Ok(())
}
