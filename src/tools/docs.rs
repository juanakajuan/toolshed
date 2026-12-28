//! PDF, document, text recognition and archive tools.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use anyhow::{Context, Result, anyhow, bail};
use lopdf::encryption::crypt_filters::{Aes256CryptFilter, CryptFilter};
use lopdf::{Dictionary, Document, EncryptionState, EncryptionVersion, Object, ObjectId, Permissions, dictionary};
use rand::Rng;

use super::{convert, images::IMAGES, name_or};
use crate::format;
use crate::jobs::{BatchSpec, Hero, Job, Output, combined, separate};
use crate::options::{Group, Opt, Opts};

const PDF: &[&str] = &["pdf"];
const PDF_OR_IMAGE: &[&str] = &["pdf", "jpg", "jpeg", "png", "webp", "avif", "heic", "heif", "tif", "tiff", "bmp", "jxl"];

/// Reads `1-3, 5, 8-` as page lists, one per comma. An open end runs to the last page.
pub fn parse_pages(text: &str, last: u32) -> Result<Vec<Vec<u32>>> {
    let mut out = Vec::new();
    for part in text.split(',').map(str::trim).filter(|part| !part.is_empty()) {
        let number = |s: &str, empty: u32| -> Result<u32> {
            match s.trim() {
                "" => Ok(empty),
                s => s.parse().map_err(|_| anyhow!("“{part}” isn’t a page range. Try 1-3, 5, 8-")),
            }
        };
        let (from, to) = match part.split_once(['-', '–']) {
            Some((from, to)) if !(from.trim().is_empty() && to.trim().is_empty()) => (number(from, 1)?, number(to, last)?),
            Some(_) => bail!("“{part}” isn’t a page range. Try 1-3, 5, 8-"),
            None => (number(part, 0)?, number(part, 0)?),
        };
        if from == 0 || from > to {
            bail!("“{part}” isn’t a page range. Try 1-3, 5, 8-");
        }
        if to > last {
            bail!("“{part}” goes past the last page, which is {last}");
        }
        out.push((from..=to).collect());
    }
    if out.is_empty() {
        bail!("Enter the pages, like 1-3, 5, 8-");
    }
    Ok(out)
}

pub(super) fn load(path: &Path) -> Result<Document> {
    let doc = Document::load(path).context("could not read this PDF")?;
    if doc.is_encrypted() {
        bail!("This PDF has a password. Use Remove Password first");
    }
    Ok(doc)
}

/// Writes a copy of the document with only these pages.
fn keep_pages(doc: &Document, keep: &BTreeSet<u32>, path: &Path) -> Result<()> {
    let mut copy = with_pages(doc, keep);
    copy.compress();
    copy.save(path)?;
    Ok(())
}

/// Copies only what the kept pages lead to. Copying everything and then deleting pages takes
/// minutes to split a long document, since lopdf walks all objects again for each deleted page.
fn with_pages(doc: &Document, keep: &BTreeSet<u32>) -> Document {
    let (kept, dropped): (Vec<_>, Vec<_>) = doc.get_pages().into_iter().partition(|(number, _)| keep.contains(number));
    let mut dropped: HashSet<ObjectId> = dropped.into_iter().map(|(_, id)| id).collect();
    for (_, id) in &kept {
        dropped.remove(id);
    }
    // How many pages each part of the page tree loses.
    let mut fewer: HashMap<ObjectId, i64> = HashMap::new();
    let parent = |id: &ObjectId| doc.get_dictionary(*id).ok()?.get(b"Parent").and_then(Object::as_reference).ok();
    for page in &dropped {
        // Damaged files can link in circles.
        for id in std::iter::successors(parent(page), parent).take(100) {
            *fewer.entry(id).or_default() += 1;
        }
    }

    let mut copy = Document::with_version(&doc.version);
    copy.binary_mark = doc.binary_mark.clone();
    copy.reference_table.cross_reference_type = doc.reference_table.cross_reference_type;
    copy.max_id = doc.max_id;
    let mut found = Vec::new();
    let mut trailer = Object::Dictionary(doc.trailer.clone());
    unlink(&mut trailer, &dropped, &mut found);
    if let Object::Dictionary(trailer) = trailer {
        copy.trailer = trailer;
    }
    while let Some(id) = found.pop() {
        if copy.objects.contains_key(&id) {
            continue;
        }
        let Some(object) = doc.objects.get(&id) else { continue };
        let mut object = object.clone();
        unlink(&mut object, &dropped, &mut found);
        if let Some(by) = fewer.get(&id)
            && let Ok(node) = object.as_dict_mut()
            && let Ok(count) = node.get(b"Count").and_then(Object::as_i64)
        {
            node.set("Count", count - by);
        }
        copy.objects.insert(id, object);
    }
    copy
}

/// Removes links to dropped pages and notes all other links.
fn unlink(object: &mut Object, dropped: &HashSet<ObjectId>, found: &mut Vec<ObjectId>) {
    let gone = |item: &Object| item.as_reference().is_ok_and(|id| dropped.contains(&id));
    let dict = match object {
        Object::Reference(id) => {
            if !dropped.contains(id) {
                found.push(*id);
            }
            return;
        }
        Object::Array(items) => {
            items.retain(|item| !gone(item));
            return items.iter_mut().for_each(|item| unlink(item, dropped, found));
        }
        Object::Dictionary(dict) => dict,
        Object::Stream(stream) => &mut stream.dict,
        _ => return,
    };
    let keys: Vec<Vec<u8>> = dict.iter().filter(|(_, item)| gone(item)).map(|(key, _)| key.clone()).collect();
    for key in keys {
        dict.remove(&key);
    }
    dict.iter_mut().for_each(|(_, item)| unlink(item, dropped, found));
}

fn pdf(job: &Job, path: PathBuf, suffix: &str) -> Vec<Output> {
    vec![Output { path, name: format!("{}{suffix}.pdf", job.stem()) }]
}

pub(super) fn unite(job: &Job, parts: &[PathBuf], out: &Path) -> Result<()> {
    if let [only] = parts {
        std::fs::copy(only, out)?;
        return Ok(());
    }
    job.exec(Command::new("pdfunite").args(parts).arg(out))?;
    Ok(())
}

/// A bookmark. Pages count from 0.
#[derive(Clone, Debug, PartialEq)]
struct Entry {
    title: String,
    page: usize,
    children: Vec<Entry>,
}

fn shift(entries: &mut [Entry], by: usize) {
    for entry in entries {
        entry.page += by;
        shift(&mut entry.children, by);
    }
}

/// Reads the bookmarks of a PDF. Broken ones and links to other places are left out.
fn outline(doc: &Document) -> Vec<Entry> {
    let pages: BTreeMap<ObjectId, usize> = doc.get_pages().into_values().enumerate().map(|(i, id)| (id, i)).collect();
    let mut seen = BTreeSet::new();
    let first = doc.catalog().ok().and_then(|catalog| catalog.get_deref(b"Outlines", doc).ok()).and_then(|root| root.as_dict().ok()).and_then(|root| root.get(b"First").ok());
    first.map(|first| read_entries(doc, first, &pages, &mut seen)).unwrap_or_default()
}

fn read_entries(doc: &Document, first: &Object, pages: &BTreeMap<ObjectId, usize>, seen: &mut BTreeSet<ObjectId>) -> Vec<Entry> {
    let mut entries = Vec::new();
    let mut next = first.as_reference().ok();
    // Damaged files can link in circles.
    while let Some(id) = next.filter(|id| seen.len() < 20_000 && seen.insert(*id)) {
        let Ok(item) = doc.get_dictionary(id) else { break };
        next = item.get(b"Next").and_then(Object::as_reference).ok();
        let children = item.get(b"First").map(|first| read_entries(doc, first, pages, seen)).unwrap_or_default();
        let target = item.get_deref(b"Dest", doc).ok().or_else(|| {
            let action = item.get_deref(b"A", doc).ok()?.as_dict().ok()?;
            action.get(b"S").and_then(Object::as_name).is_ok_and(|kind| kind == b"GoTo").then(|| action.get_deref(b"D", doc).ok())?
        });
        let page = target.and_then(|target| target_page(doc, target, pages)).or_else(|| children.first().map(|child| child.page));
        let title = item.get_deref(b"Title", doc).ok().and_then(|title| lopdf::decode_text_string(title).ok()).unwrap_or_default();
        match page {
            Some(page) => entries.push(Entry { title: title.trim().to_string(), page, children }),
            None => entries.extend(children),
        }
    }
    entries
}

fn target_page(doc: &Document, target: &Object, pages: &BTreeMap<ObjectId, usize>) -> Option<usize> {
    let named = match target {
        Object::Name(name) | Object::String(name, _) => {
            let catalog = doc.catalog().ok()?;
            let old = catalog.get_deref(b"Dests", doc).ok().and_then(|dests| dests.as_dict().ok()).and_then(|dests| dests.get_deref(name, doc).ok());
            let tree = || catalog.get_deref(b"Names", doc).ok()?.as_dict().ok()?.get_deref(b"Dests", doc).ok()?.as_dict().ok();
            old.or_else(|| find_name(doc, tree()?, name, 0))?
        }
        other => other,
    };
    let list = match named {
        Object::Dictionary(dict) => dict.get_deref(b"D", doc).ok()?.as_array().ok()?,
        other => other.as_array().ok()?,
    };
    pages.get(&list.first()?.as_reference().ok()?).copied()
}

/// Looks a name up in a name tree.
fn find_name<'a>(doc: &'a Document, node: &'a Dictionary, name: &[u8], depth: usize) -> Option<&'a Object> {
    if let Ok(names) = node.get_deref(b"Names", doc).and_then(Object::as_array) {
        let found = names.as_chunks().0.iter().find(|[key, _]| key.as_str().is_ok_and(|key| key == name))?;
        return doc.dereference(&found[1]).ok().map(|(_, value)| value);
    }
    let kids = node.get_deref(b"Kids", doc).and_then(Object::as_array).ok()?;
    kids.iter().filter(|_| depth < 20).find_map(|kid| find_name(doc, doc.get_dictionary(kid.as_reference().ok()?).ok()?, name, depth + 1))
}

/// Gives the document these bookmarks in place of its own.
fn set_outline(doc: &mut Document, entries: &[Entry]) -> Result<()> {
    let pages: Vec<ObjectId> = doc.get_pages().into_values().collect();
    let root = doc.new_object_id();
    let (first, last) = write_entries(doc, root, entries, &pages);
    let mut dict = dictionary! { "Type" => "Outlines", "Count" => entries.len() as i64 };
    dict.set("First", first);
    dict.set("Last", last);
    doc.objects.insert(root, dict.into());
    let catalog = doc.catalog_mut()?;
    catalog.set("Outlines", root);
    catalog.set("PageMode", "UseOutlines");
    Ok(())
}

fn write_entries(doc: &mut Document, parent: ObjectId, entries: &[Entry], pages: &[ObjectId]) -> (ObjectId, ObjectId) {
    let ids: Vec<ObjectId> = entries.iter().map(|_| doc.new_object_id()).collect();
    for (i, entry) in entries.iter().enumerate() {
        let mut dict = dictionary! {
            "Title" => lopdf::text_string(&entry.title),
            "Parent" => parent,
            "Dest" => vec![pages[entry.page].into(), "Fit".into()],
        };
        if i > 0 {
            dict.set("Prev", ids[i - 1]);
        }
        if let Some(next) = ids.get(i + 1) {
            dict.set("Next", *next);
        }
        if !entry.children.is_empty() {
            let (first, last) = write_entries(doc, ids[i], &entry.children, pages);
            dict.set("First", first);
            dict.set("Last", last);
            // Negative means folded up.
            dict.set("Count", -(entry.children.len() as i64));
        }
        doc.objects.insert(ids[i], dict.into());
    }
    (ids[0], ids[ids.len() - 1])
}

pub static MERGE_PDFS: BatchSpec = BatchSpec {
    verb: "Merge",
    noun: "PDFs and images",
    accepts: PDF_OR_IMAGE,
    combine: combined,
    hero: Hero::Output,
    workers: 1,
    groups: &[Group {
        title: "",
        opts: &[Opt::text("name", "File name", "Merged", "Merged"), Opt::toggle("bookmarks", "Add a bookmark for each file", true)],
        note: "Pages are joined in list order. Images become a page each. Drag rows to reorder.",
    }],
    run: |job| {
        if job.inputs.len() < 2 {
            bail!("Add at least two files");
        }
        let mut parts = Vec::new();
        for (i, input) in job.inputs.iter().enumerate() {
            if format::extension(&input.path) == "pdf" {
                parts.push(input.safe.clone());
            } else {
                let page = job.work(&format!("page{i}.pdf"));
                job.exec(Command::new("magick").arg(&input.safe).args(["-auto-orient", "-background", "white", "-alpha", "remove", "-density", "144"]).arg(&page))?;
                parts.push(page);
            }
            job.progress(i as f32 / job.inputs.len() as f32);
        }
        let out = job.work("out.pdf");
        unite(job, &parts, &out)?;
        let mut merged = load(&out)?;
        let mut entries = Vec::new();
        let mut before = 0;
        for (input, part) in job.inputs.iter().zip(&parts) {
            let doc = load(part)?;
            let mut inner = outline(&doc);
            shift(&mut inner, before);
            if job.opts.on("bookmarks") {
                let title = input.path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
                entries.push(Entry { title, page: before, children: inner });
            } else {
                entries.append(&mut inner);
            }
            before += doc.get_pages().len();
        }
        if merged.get_pages().len() != before {
            bail!("Some pages could not be merged");
        }
        if !entries.is_empty() {
            set_outline(&mut merged, &entries)?;
            merged.save(&out)?;
        }
        Ok(vec![Output { path: out, name: format!("{}.pdf", name_or(job.opts.get("name"), "Merged")) }])
    },
};

pub static SPLIT_PDF: BatchSpec = BatchSpec {
    verb: "Split",
    noun: "PDFs",
    accepts: PDF,
    combine: separate,
    hero: Hero::Output,
    workers: 2,
    groups: &[Group {
        title: "",
        opts: &[
            Opt::menu("mode", "Split", &["Every page", "Every few pages", "Custom ranges"], 0),
            Opt::text("every", "Pages per file", "2", "2").when(|o| o.get("mode") == "Every few pages"),
            Opt::text("ranges", "Ranges", "", "1-3, 4-8, 9-").when(|o| o.get("mode") == "Custom ranges"),
        ],
        note: "With custom ranges, each range becomes its own PDF.",
    }],
    run: |job| {
        let doc = load(&job.input().safe)?;
        let last = doc.get_pages().len() as u32;
        let all: Vec<u32> = (1..=last).collect();
        let chunks: Vec<Vec<u32>> = match job.opts.get("mode") {
            "Every page" => all.into_iter().map(|page| vec![page]).collect(),
            "Every few pages" => {
                let every = job.opts.whole("every", "Pages per file", 1, 100_000)?;
                all.chunks(every as usize).map(<[u32]>::to_vec).collect()
            }
            _ => parse_pages(job.opts.get("ranges"), last)?,
        };
        let total = chunks.len();
        let mut outputs = Vec::new();
        for (i, chunk) in chunks.into_iter().enumerate() {
            let path = job.work(&format!("part{i}.pdf"));
            let label = match chunk[..] {
                [page] => format!("page {page}"),
                [from, .., to] => format!("pages {from}-{to}"),
                [] => unreachable!("ranges are never empty"),
            };
            keep_pages(&doc, &chunk.into_iter().collect(), &path)?;
            outputs.push(Output { path, name: format!("{} {label}.pdf", job.stem()) });
            job.progress((i + 1) as f32 / total as f32);
        }
        Ok(outputs)
    },
};

pub static EXTRACT_PAGES: BatchSpec = BatchSpec {
    verb: "Extract",
    noun: "PDFs",
    accepts: PDF,
    combine: separate,
    hero: Hero::Output,
    workers: 2,
    groups: &[Group {
        title: "",
        opts: &[Opt::text("pages", "Pages to keep", "", "1-3, 5, 8-")],
        note: "Saves the pages you list as a new PDF, in their original order.",
    }],
    run: |job| {
        let doc = load(&job.input().safe)?;
        let pages = parse_pages(job.opts.get("pages"), doc.get_pages().len() as u32)?;
        let out = job.work("out.pdf");
        keep_pages(&doc, &pages.into_iter().flatten().collect(), &out)?;
        Ok(pdf(job, out, " extracted"))
    },
};

pub static DELETE_PAGES: BatchSpec = BatchSpec {
    verb: "Delete Pages",
    noun: "PDFs",
    accepts: PDF,
    combine: separate,
    hero: Hero::Output,
    workers: 2,
    groups: &[Group {
        title: "",
        opts: &[Opt::text("pages", "Pages to delete", "", "1-3, 5, 8-")],
        note: "Saves a copy without these pages. The original stays as it is.",
    }],
    run: |job| {
        let doc = load(&job.input().safe)?;
        let last = doc.get_pages().len() as u32;
        let drop: BTreeSet<u32> = parse_pages(job.opts.get("pages"), last)?.into_iter().flatten().collect();
        let keep: BTreeSet<u32> = (1..=last).filter(|page| !drop.contains(page)).collect();
        if keep.is_empty() {
            bail!("That would delete every page");
        }
        let out = job.work("out.pdf");
        keep_pages(&doc, &keep, &out)?;
        Ok(pdf(job, out, " edited"))
    },
};

pub static IMAGES_TO_PDF: BatchSpec = BatchSpec {
    verb: "Create PDF",
    noun: "images",
    accepts: IMAGES,
    combine: combined,
    hero: Hero::Output,
    workers: 1,
    groups: &[Group {
        title: "",
        opts: &[
            Opt::text("name", "File name", "Images", "Images"),
            Opt::menu("page", "Page size", &["Fit to image", "A4", "US Letter"], 0),
        ],
        note: "One image per page, in list order. Drag rows to reorder.",
    }],
    run: |job| {
        let canvas = match job.opts.get("page") {
            "A4" => Some("1240x1754"),
            "US Letter" => Some("1275x1650"),
            _ => None,
        };
        let mut pages = Vec::new();
        for (i, input) in job.inputs.iter().enumerate() {
            let page = job.work(&format!("page{i}.pdf"));
            let mut cmd = Command::new("magick");
            cmd.arg(&input.safe).args(["-auto-orient", "-background", "white", "-alpha", "remove"]);
            if let Some(size) = canvas {
                cmd.args(["-resize", &format!("{size}>"), "-gravity", "center", "-extent", size]);
            }
            job.exec(cmd.args(["-units", "PixelsPerInch", "-density", "150", "-quality", "90"]).arg(&page))?;
            pages.push(page);
            job.progress((i + 1) as f32 / job.inputs.len() as f32);
        }
        let out = job.work("out.pdf");
        unite(job, &pages, &out)?;
        Ok(vec![Output { path: out, name: format!("{}.pdf", name_or(job.opts.get("name"), "Images")) }])
    },
};

pub static PDF_TO_IMAGES: BatchSpec = BatchSpec {
    verb: "Convert",
    noun: "PDFs",
    accepts: PDF,
    combine: separate,
    hero: Hero::Output,
    workers: 2,
    groups: &[Group {
        title: "",
        opts: &[
            Opt::seg("format", "Format", &["PNG", "JPEG", "HEIC"], 0),
            Opt::menu("dpi", "Resolution", &["72 dpi", "150 dpi", "300 dpi", "600 dpi"], 1),
        ],
        note: "Every page becomes an image. 150 dpi suits screens, 300 dpi suits print.",
    }],
    run: |job| {
        let jpeg = job.opts.get("format") == "JPEG";
        let dpi = job.opts.get("dpi").trim_end_matches(" dpi");
        job.exec(
            Command::new("pdftoppm")
                .args([if jpeg { "-jpeg" } else { "-png" }, "-r", dpi])
                .arg(&job.input().safe)
                .arg(job.work("page")),
        )?;
        if job.opts.get("format") != "HEIC" {
            return super::numbered(job, "page-", if jpeg { "jpg" } else { "png" });
        }
        let mut pages = super::numbered(job, "page-", "png")?;
        let total = pages.len();
        for (i, page) in pages.iter_mut().enumerate() {
            let heic = page.path.with_extension("heic");
            job.exec(Command::new("magick").arg(&page.path).args(["-background", "white", "-alpha", "remove", "-alpha", "off", "-quality", "90"]).arg(&heic))?;
            if !heic.metadata().is_ok_and(|meta| meta.len() > 0) {
                bail!("ImageMagick could not save HEIC. It needs the libheif package");
            }
            std::fs::remove_file(&page.path)?;
            page.path = heic;
            page.name = format!("{}heic", page.name.trim_end_matches("png"));
            job.progress((i + 1) as f32 / total as f32);
        }
        Ok(pages)
    },
};

fn ghostscript(job: &Job, extra: &[&str], out: &Path) -> Result<()> {
    job.exec(
        Command::new("gs")
            .args(["-dSAFER", "-dBATCH", "-dNOPAUSE", "-q", "-sDEVICE=pdfwrite", "-dCompatibilityLevel=1.7"])
            .args(extra)
            .arg(format!("-sOutputFile={}", out.display().to_string().replace('%', "%%")))
            .arg(&job.input().safe),
    )
    .map(drop)
}

pub static COMPRESS_PDF: BatchSpec = BatchSpec {
    verb: "Compress",
    noun: "PDFs",
    accepts: PDF,
    combine: separate,
    hero: Hero::Saved,
    workers: 3,
    groups: &[Group {
        title: "",
        opts: &[Opt::seg("quality", "Quality", &["High", "Balanced", "Small"], 1)],
        note: "Recompresses the images inside: 300 dpi, 150 dpi or 72 dpi. PDFs that can’t shrink are copied unchanged.",
    }],
    run: |job| {
        let pages = load(&job.input().safe)?.get_pages().len();
        let preset = match job.opts.get("quality") {
            "High" => "-dPDFSETTINGS=/printer",
            "Small" => "-dPDFSETTINGS=/screen",
            _ => "-dPDFSETTINGS=/ebook",
        };
        let out = job.work("out.pdf");
        ghostscript(job, &[preset, "-dAutoRotatePages=/None"], &out)?;
        // Ghostscript skips pages it can't read without failing.
        if load(&out)?.get_pages().len() != pages {
            bail!("This PDF is damaged, so some pages would be lost");
        }
        // Some PDFs only grow. Those are handed back as they were.
        if out.metadata()?.len() > job.input().path.metadata()?.len() {
            std::fs::copy(&job.input().safe, &out)?;
        }
        Ok(pdf(job, out, ""))
    },
};

pub static ADD_PASSWORD: BatchSpec = BatchSpec {
    verb: "Add Password",
    noun: "PDFs",
    accepts: PDF,
    combine: separate,
    hero: Hero::Output,
    workers: 2,
    groups: &[
        Group {
            title: "",
            opts: &[Opt::text("password", "Password", "", "Needed to open"), Opt::text("owner", "Owner password", "", "Optional")],
            note: "Saves a copy that needs the password to open, with AES-256 encryption. There is no way to get it back if you forget it. The owner password lifts the limits below.",
        },
        Group {
            title: "",
            opts: &[Opt::toggle("print", "Allow printing", true), Opt::toggle("copy", "Allow copying text and images", true)],
            note: "PDF readers are asked to respect these limits. Not all of them do.",
        },
    ],
    run: |job| {
        let (user, owner) = (job.opts.get("password"), job.opts.get("owner"));
        if user.is_empty() {
            bail!("Enter a password");
        }
        if user == owner {
            bail!("The owner password needs to be different from the password");
        }
        if user.len() > 127 || owner.len() > 127 {
            bail!("This password is too long. PDFs take up to 127 letters");
        }
        let mut doc = Document::load(&job.input().safe).context("could not read this PDF")?;
        if doc.is_encrypted() {
            bail!("This PDF already has a password. Use Remove Password first");
        }
        let pages = doc.get_pages().len();
        if pages == 0 {
            bail!("This PDF is damaged");
        }
        // Without an owner password nobody can lift the limits, so it gets one that nobody knows.
        let owner = if owner.is_empty() { format!("{:032x}", rand::rng().random::<u128>()) } else { owner.to_string() };
        encrypt(&mut doc, user, &owner, job.opts.on("print"), job.opts.on("copy"))?;
        let out = job.work("out.pdf");
        doc.save(&out)?;
        // Another program has to agree before this counts as protected.
        if job.exec(Command::new("pdfinfo").arg(&out)).is_ok() {
            bail!("The copy could be opened without the password, so it was not saved");
        }
        let info = job.exec(Command::new("pdfinfo").args(["-upw", user]).arg(&out)).context("The copy could not be opened with the password, so it was not saved")?;
        let count = info.lines().find_map(|line| line.strip_prefix("Pages:")).and_then(|count| count.trim().parse::<usize>().ok());
        if count != Some(pages) || !info.contains("AES-256") {
            bail!("The protected copy came out wrong, so it was not saved");
        }
        let text = |path: &Path, args: &[&str]| job.exec(Command::new("pdftotext").args(args).arg(path).arg("-"));
        let first_page = |path: &Path, args: &[&str], name: &str| -> Result<Vec<u32>> {
            job.exec(Command::new("pdftoppm").args(args).args(["-gray", "-r", "36", "-singlefile"]).arg(path).arg(job.work(name)))?;
            ink(&std::fs::read(job.work(&format!("{name}.pgm")))?)
        };
        let (plain, unlock) = (&job.input().safe, ["-opw", owner.as_str()]);
        let (before, after) = (first_page(plain, &[], "before")?, first_page(&out, &unlock, "after")?);
        let changed: u32 = before.iter().zip(&after).map(|(a, b)| a.abs_diff(*b)).sum();
        // Rounding moves some letters by a hair, so the pictures are only nearly the same.
        if text(plain, &[])? != text(&out, &unlock)? || before.len() != after.len() || changed > before.iter().sum::<u32>() / 3 {
            bail!("The protected copy came out wrong, so it was not saved");
        }
        Ok(pdf(job, out, " protected"))
    },
};

/// How dark each part of a PGM picture is, in blocks of six by six pixels.
fn ink(pgm: &[u8]) -> Result<Vec<u32>> {
    let mut parts = pgm.splitn(4, |byte| byte.is_ascii_whitespace());
    let mut next = || parts.next().and_then(|part| std::str::from_utf8(part).ok());
    let (kind, width, height) = (next(), next().and_then(|n| n.parse::<usize>().ok()), next().and_then(|n| n.parse::<usize>().ok()));
    let (Some("P5"), Some(width), Some(height)) = (kind, width, height) else { bail!("could not check the result") };
    let pixels = pgm.len().checked_sub(width * height).map(|start| &pgm[start..]).context("could not check the result")?;
    let columns = width.div_ceil(6);
    let mut blocks = vec![0; columns * height.div_ceil(6)];
    for (i, pixel) in pixels.iter().enumerate() {
        blocks[i / width / 6 * columns + i % width / 6] += u32::from(255 - pixel);
    }
    Ok(blocks)
}

fn encrypt(doc: &mut Document, user: &str, owner: &str, print: bool, copy: bool) -> Result<()> {
    let mut allowed = Permissions::COPYABLE_FOR_ACCESSIBILITY | Permissions::ANNOTABLE | Permissions::FILLABLE;
    if print {
        allowed |= Permissions::PRINTABLE | Permissions::PRINTABLE_IN_HIGH_QUALITY;
    }
    if copy {
        allowed |= Permissions::COPYABLE;
    }
    if print && copy {
        allowed |= Permissions::MODIFIABLE | Permissions::ASSEMBLABLE;
    }
    let mut key = [0u8; 32];
    rand::rng().fill(&mut key);
    // lopdf leaves the strings in a stream's dictionary as they are, but readers expect them encrypted.
    for object in doc.objects.values_mut() {
        if let Object::Stream(stream) = object
            && !stream.dict.has_type(b"XRef")
        {
            for (_, value) in stream.dict.iter_mut() {
                encrypt_strings(value, &key)?;
            }
        }
    }
    let filter: Arc<dyn CryptFilter> = Arc::new(Aes256CryptFilter);
    let state = EncryptionState::try_from(EncryptionVersion::V5 {
        encrypt_metadata: true,
        crypt_filters: BTreeMap::from([(b"StdCF".to_vec(), filter)]),
        file_encryption_key: &key,
        stream_filter: b"StdCF".to_vec(),
        string_filter: b"StdCF".to_vec(),
        owner_password: owner,
        user_password: user,
        permissions: allowed,
    })
    .map_err(|_| anyhow!("This password has characters that PDFs can’t use"))?;
    doc.encrypt(&state).context("could not encrypt this PDF")?;
    // Poppler needs the key length, which lopdf doesn't write.
    let id = doc.trailer.get(b"Encrypt").and_then(Object::as_reference)?;
    let dict = doc.get_object_mut(id)?.as_dict_mut()?;
    dict.set("Length", 256);
    dict.set("CF", dictionary! { "StdCF" => dictionary! { "Type" => "CryptFilter", "CFM" => "AESV3", "AuthEvent" => "DocOpen", "Length" => 32 } });
    doc.version = "2.0".into();
    Ok(())
}

fn encrypt_strings(object: &mut Object, key: &[u8]) -> Result<()> {
    match object {
        Object::String(text, _) => *text = Aes256CryptFilter.encrypt(key, text).map_err(|_| anyhow!("could not encrypt this PDF"))?,
        Object::Array(items) => items.iter_mut().try_for_each(|item| encrypt_strings(item, key))?,
        Object::Dictionary(dict) => dict.iter_mut().try_for_each(|(_, item)| encrypt_strings(item, key))?,
        _ => {}
    }
    Ok(())
}

pub static REMOVE_PASSWORD: BatchSpec = BatchSpec {
    verb: "Unlock",
    noun: "PDFs",
    accepts: PDF,
    combine: separate,
    hero: Hero::Output,
    workers: 2,
    groups: &[Group {
        title: "",
        opts: &[Opt::text("password", "Password", "", "PDF password")],
        note: "Saves an unlocked copy. You need to know the password. Only unlock PDFs you own.",
    }],
    run: |job| {
        let out = job.work("out.pdf");
        let typed = job.opts.get("password");
        // Ghostscript exits cleanly after a wrong password and saves a blank page, so ask Poppler first.
        let opens = |kind: &str| job.exec(Command::new("pdfinfo").args([kind, typed]).arg(&job.input().safe));
        if let Err(err) = opens("-upw").or_else(|_| opens("-opw")) {
            bail!(if err.to_string().contains("Incorrect password") { "That password doesn’t open this PDF".to_string() } else { err.to_string() });
        }
        ghostscript(job, &[&format!("-sPDFPassword={typed}"), "-dAutoRotatePages=/None"], &out)?;
        load(&out)?;
        Ok(pdf(job, out, " unlocked"))
    },
};

const LANGUAGES: &[Opt] = &[Opt::text("lang", "Language", "eng", "eng")];
pub(super) const LANGUAGE_NOTE: &str = "Three-letter codes, joined with + for several, like eng+deu. Each needs its tesseract-data package.";

/// By default Tesseract starts four threads, which mostly wait for each other. For one page, two are nearly as fast
/// and take a third less CPU time.
pub(super) fn tesseract(threads: usize) -> Command {
    let mut cmd = Command::new("tesseract");
    cmd.env("OMP_THREAD_LIMIT", threads.to_string());
    cmd
}

/// Reads pages side by side with one thread each, which takes less time and work than one after the other with more.
fn read_pages<T: Send>(job: &Job, pages: &[PathBuf], read: impl Fn(usize, &Path, Command) -> Result<T> + Sync) -> Result<Vec<T>> {
    const AT_ONCE: usize = 4;
    if let [page] = pages {
        return Ok(vec![read(0, page, tesseract(2))?]);
    }
    let mut done = Vec::with_capacity(pages.len());
    for (i, group) in pages.chunks(AT_ONCE).enumerate() {
        let results: Vec<Result<T>> = std::thread::scope(|scope| {
            let read = &read;
            let running: Vec<_> = group.iter().enumerate().map(|(j, page)| scope.spawn(move || read(i * AT_ONCE + j, page, tesseract(1)))).collect();
            running.into_iter().map(|page| page.join().expect("reading a page does not panic")).collect()
        });
        for result in results {
            done.push(result?);
        }
        job.progress(done.len() as f32 / pages.len() as f32);
    }
    Ok(done)
}

pub(super) fn check_language(job: &Job) -> Result<()> {
    let installed = job.exec(Command::new("tesseract").arg("--list-langs"))?;
    let have: Vec<&str> = installed.lines().map(str::trim).collect();
    for lang in job.opts.get("lang").split('+').map(str::trim) {
        if !have.contains(&lang) {
            bail!("No text recognition data for “{lang}”. Install it with: sudo pacman -S tesseract-data-{lang}");
        }
    }
    Ok(())
}

/// Turns PDF pages into images for recognition.
fn page_images(job: &Job) -> Result<Vec<PathBuf>> {
    job.exec(Command::new("pdftoppm").args(["-png", "-r", "300"]).arg(&job.input().safe).arg(job.work("scan")))?;
    Ok(super::numbered(job, "scan-", "png")?.into_iter().map(|page| page.path).collect())
}

pub static SEARCHABLE_PDF: BatchSpec = BatchSpec {
    verb: "Make Searchable",
    noun: "scanned PDFs",
    accepts: PDF,
    combine: separate,
    hero: Hero::Output,
    workers: 1,
    groups: &[Group { title: "", opts: LANGUAGES, note: LANGUAGE_NOTE }],
    run: |job| {
        check_language(job)?;
        load(&job.input().safe)?;
        let pages = page_images(job)?;
        let parts = read_pages(job, &pages, |i, page, mut tesseract| {
            let base = job.work(&format!("text{i}"));
            job.exec(tesseract.arg(page).arg(&base).args(["-l", job.opts.get("lang"), "--dpi", "300", "pdf"]))?;
            let part = base.with_extension("pdf");
            if !part.exists() {
                bail!("Tesseract made no PDF. Its data folder may be missing the “pdf” config");
            }
            Ok(part)
        })?;
        let out = job.work("out.pdf");
        unite(job, &parts, &out)?;
        Ok(pdf(job, out, " searchable"))
    },
};

pub static EXTRACT_TEXT: BatchSpec = BatchSpec {
    verb: "Extract Text",
    noun: "images and PDFs",
    accepts: PDF_OR_IMAGE,
    combine: separate,
    hero: Hero::Output,
    workers: 2,
    groups: &[
        Group { title: "", opts: LANGUAGES, note: LANGUAGE_NOTE },
        Group {
            title: "",
            opts: &[Opt::toggle("force", "Always read the page image", false)],
            note: "PDFs that already have text are copied from directly. Turn this on when that text is wrong.",
        },
    ],
    run: |job| {
        let is_pdf = job.ext() == "pdf";
        let mut text = String::new();
        if is_pdf && !job.opts.on("force") {
            text = job.exec(Command::new("pdftotext").arg("-layout").arg(&job.input().safe).arg("-"))?;
        }
        if text.trim().is_empty() {
            check_language(job)?;
            let pages = if is_pdf {
                page_images(job)?
            } else {
                let page = job.work("scan-1.png");
                job.exec(Command::new("magick").arg(&job.input().safe).arg("-auto-orient").arg(&page))?;
                vec![page]
            };
            let read = read_pages(job, &pages, |_, page, mut tesseract| job.exec(tesseract.arg(page).arg("stdout").args(["-l", job.opts.get("lang")])))?;
            text = read.iter().map(|page| format!("{page}\n")).collect();
        }
        if text.trim().is_empty() {
            bail!("No text found");
        }
        let path = job.work("out.txt");
        std::fs::write(&path, text.replace('\u{c}', "\n").trim())?;
        Ok(vec![Output { path, name: format!("{}.txt", job.stem()) }])
    },
};

/// Converts with LibreOffice, in a profile of its own so an open LibreOffice window doesn't get in the way.
pub(super) fn office(job: &Job, input: &Path, filter: &str, ext: &str, args: &[&str]) -> Result<Vec<Output>> {
    let profile = dirs::cache_dir().unwrap_or_else(std::env::temp_dir).join("toolshed/libreoffice");
    let profile = url::Url::from_directory_path(&profile).map_err(|()| anyhow!("bad cache folder"))?;
    job.exec(
        Command::new("soffice")
            .arg(format!("-env:UserInstallation={profile}"))
            .args(["--headless", "--norestore"])
            .args(args)
            .args(["--convert-to", filter, "--outdir"])
            .arg(job.work(""))
            .arg(input),
    )?;
    let path = job.work(&format!("{}.{ext}", input.file_stem().context("this file has no name")?.to_string_lossy()));
    if !path.exists() {
        bail!("LibreOffice could not convert this file");
    }
    Ok(vec![Output { path, name: format!("{}.{ext}", job.stem()) }])
}

const OFFICE_NOTE: &str = "Uses LibreOffice. The first file takes a few seconds while it starts.";

macro_rules! to_pdf {
    ($noun:literal, $accepts:expr) => {
        BatchSpec {
            verb: "Convert",
            noun: $noun,
            accepts: $accepts,
            combine: separate,
            hero: Hero::Output,
            workers: 1,
            groups: &[Group { title: "", opts: &[], note: OFFICE_NOTE }],
            run: |job| office(job, &job.input().safe, "pdf", "pdf", &[]),
        }
    };
}

pub static WORD_TO_PDF: BatchSpec = to_pdf!("documents", &["docx", "doc", "odt", "rtf", "txt"]);
pub static SLIDES_TO_PDF: BatchSpec = to_pdf!("presentations", &["pptx", "ppt", "odp", "ppsx", "pps"]);
pub static SHEETS_TO_PDF: BatchSpec = to_pdf!("spreadsheets", &["xlsx", "xls", "ods", "csv"]);

/// LibreOffice's name for a format in the menu, and the extension.
pub(super) fn word_filter(format: &str) -> (&'static str, &'static str) {
    match format {
        "OpenDocument (.odt)" => ("odt:writer8", "odt"),
        "Rich Text (.rtf)" => ("rtf:Rich Text Format", "rtf"),
        "Web Page (.html)" => ("html:HTML (StarWriter)", "html"),
        "Markdown (.md)" => ("html:HTML (StarWriter)", "md"),
        "Plain Text (.txt)" => ("txt:Text (encoded):UTF8", "txt"),
        _ => ("docx:MS Word 2007 XML", "docx"),
    }
}

/// Goes through LibreOffice's HTML. Images are put in a folder next to the text.
fn to_markdown(job: &Job, args: &[&str]) -> Result<Vec<Output>> {
    let name = format!("{}.md", job.stem());
    // The input itself has this name when it is a web page, and LibreOffice would keep off it.
    let page = office(job, &job.input().safe, "html:HTML (StarWriter)", "html", args)?.remove(0).path;
    let mut markdown = convert::html_to_markdown(&String::from_utf8_lossy(&std::fs::read(&page)?))?;
    let folder = job.work("result");
    let images = folder.join("images");
    let mut count = 0;
    for entry in std::fs::read_dir(job.work(""))?.flatten() {
        let old = format::file_name(&entry.path());
        let ext = format::extension(&entry.path());
        if entry.path().is_file() && ext != "html" && markdown.contains(&old) {
            count += 1;
            std::fs::create_dir_all(&images)?;
            let new = format!("image {count}.{ext}").replace(' ', "-");
            std::fs::rename(entry.path(), images.join(&new))?;
            markdown = markdown.replace(&old, &format!("images/{new}"));
        }
    }
    if markdown.trim().is_empty() {
        bail!("There is no text in this document");
    }
    if count == 0 {
        let out = job.work("out.md");
        std::fs::write(&out, markdown)?;
        return Ok(vec![Output { path: out, name }]);
    }
    std::fs::write(folder.join(name.replace('/', "_")), markdown)?;
    Ok(vec![Output { path: folder, name: job.stem() }])
}

pub static CONVERT_DOCUMENTS: BatchSpec = BatchSpec {
    verb: "Convert",
    noun: "documents",
    accepts: &["docx", "doc", "odt", "rtf", "txt", "html", "htm", "md", "markdown"],
    combine: separate,
    hero: Hero::Output,
    workers: 1,
    groups: &[Group {
        title: "",
        opts: &[Opt::menu("format", "Format", &["Word (.docx)", "OpenDocument (.odt)", "Rich Text (.rtf)", "Web Page (.html)", "Markdown (.md)", "Plain Text (.txt)"], 0)],
        note: "Uses LibreOffice. The first file takes a few seconds while it starts. Markdown with images becomes a folder.",
    }],
    run: |job| {
        let format = job.opts.get("format");
        let (filter, ext) = word_filter(format);
        let from = job.ext();
        if from == ext || (from == "htm" && ext == "html") || (convert::is_markdown(&from) && ext == "md") {
            bail!("This file is already a .{from} file");
        }
        // Web pages open in a different editor unless told otherwise, and that one can't save documents.
        const WEB: &[&str] = &["--infilter=HTML (StarWriter)"];
        let web = ["html", "htm"].contains(&from.as_str());
        if convert::is_markdown(&from) {
            let (body, note) = convert::read_markdown(job)?;
            job.note(note.unwrap_or_default());
            let page = job.work("in0.html");
            std::fs::write(&page, convert::markdown_page(&job.stem(), &body))?;
            if ext == "html" {
                return Ok(vec![Output { path: page, name: format!("{}.html", job.stem()) }]);
            }
            return office(job, &page, filter, ext, WEB);
        }
        if ext == "md" { to_markdown(job, if web { WEB } else { &[] }) } else { office(job, &job.input().safe, filter, ext, if web { WEB } else { &[] }) }
    },
};

fn creating(opts: &Opts) -> bool {
    opts.get("mode") == "Create"
}

pub static ZIP: BatchSpec = BatchSpec {
    verb: "Start",
    noun: "archives or files",
    accepts: &[],
    combine: creating,
    hero: Hero::Output,
    workers: 1,
    groups: &[
        Group {
            title: "",
            opts: &[
                Opt::seg("mode", "Mode", &["Extract", "Create"], 0),
                Opt::menu("format", "Format", &["ZIP", "7z", "TAR.GZ", "TAR.ZST"], 0).when(creating),
                Opt::text("name", "File name", "Archive", "Archive").when(creating),
            ],
            note: "Extract opens ZIP, RAR, 7z, TAR and more, each into its own folder. Create packs everything into one archive.",
        },
        Group {
            title: "",
            opts: &[Opt::text("password", "Password", "", "None")
                .when(|o| !creating(o) || o.get("format") == "ZIP")],
            note: "",
        },
    ],
    run: |job| {
        let password = job.opts.get("password");
        let mut cmd = Command::new("bsdtar");
        if creating(job.opts) {
            let format = job.opts.get("format");
            let ext = format.to_lowercase();
            if format == "ZIP" && !password.is_empty() {
                cmd.args(["--options", "zip:encryption=aes256", "--passphrase", password]);
            }
            let out = job.work(&format!("out.{ext}"));
            let mut names = BTreeSet::new();
            cmd.arg("-acf").arg(&out);
            for input in &job.inputs {
                let name = input.path.file_name().context("this folder has no name")?;
                if !names.insert(name.to_owned()) {
                    bail!("Two items are named {}. Rename one first", name.to_string_lossy());
                }
                // The leading ./ stops names like -x and @x from being read as options.
                cmd.arg("-C").arg(input.path.parent().unwrap_or(Path::new("/"))).arg(Path::new("./").join(name));
            }
            job.exec(&mut cmd)?;
            return Ok(vec![Output { path: out, name: format!("{}.{ext}", name_or(job.opts.get("name"), "Archive")) }]);
        }
        const NOT_ARCHIVE: &str = "This isn’t an archive. To pack it into one, set Mode to Create";
        if job.input().path.is_dir() {
            bail!(NOT_ARCHIVE);
        }
        let dir = job.work("out");
        std::fs::create_dir(&dir)?;
        // An empty passphrase would make bsdtar wait for one on the terminal.
        cmd.args(["--passphrase", if password.is_empty() { " " } else { password }]);
        job.exec(cmd.arg("-xf").arg(&job.input().safe).arg("-C").arg(&dir)).map_err(|err| {
            let text = err.to_string().to_lowercase();
            if text.contains("passphrase") {
                anyhow!("This archive needs the right password")
            } else if text.contains("unrecognized archive") {
                anyhow!(NOT_ARCHIVE)
            } else {
                err
            }
        })?;
        let stem = job.stem();
        Ok(vec![Output { path: dir, name: stem.strip_suffix(".tar").unwrap_or(&stem).to_string() }])
    },
};

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(pages: usize) -> Document {
        let mut doc = Document::with_version("1.7");
        let root = doc.new_object_id();
        let kids: Vec<Object> = (0..pages).map(|i| {
            let text = doc.add_object(lopdf::Stream::new(Dictionary::new(), format!("secret {i}").into_bytes()));
            doc.add_object(dictionary! { "Type" => "Page", "Parent" => root, "Contents" => text, "MediaBox" => vec![0.into(), 0.into(), 9.into(), 9.into()] }).into()
        }).collect();
        doc.objects.insert(root, dictionary! { "Type" => "Pages", "Count" => pages as i64, "Kids" => kids }.into());
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root });
        doc.trailer.set("Root", catalog);
        doc
    }

    #[test]
    fn keeping_pages_matches_deleting_the_others() {
        // Two levels of pages, a link to a page that goes, and bookmarks.
        let mut doc = sample(6);
        let pages: Vec<ObjectId> = doc.get_pages().into_values().collect();
        let root = doc.get_dictionary(pages[0]).unwrap().get(b"Parent").unwrap().as_reference().unwrap();
        let branch = doc.add_object(dictionary! { "Type" => "Pages", "Parent" => root, "Count" => 3, "Kids" => pages[3..].iter().map(|id| Object::Reference(*id)).collect::<Vec<_>>() });
        for page in &pages[3..] {
            doc.get_dictionary_mut(*page).unwrap().set("Parent", branch);
        }
        let mut kids: Vec<Object> = pages[..3].iter().map(|id| Object::Reference(*id)).collect();
        kids.push(branch.into());
        doc.get_dictionary_mut(root).unwrap().set("Kids", kids);
        let link = doc.add_object(dictionary! { "Type" => "Annot", "Subtype" => "Link", "Dest" => vec![pages[5].into(), "Fit".into()] });
        doc.get_dictionary_mut(pages[0]).unwrap().set("Annots", vec![link.into()]);
        set_outline(&mut doc, &[Entry { title: "Here".into(), page: 0, children: vec![] }, Entry { title: "Gone".into(), page: 5, children: vec![] }]).unwrap();

        for keep in [vec![1], vec![4], vec![2, 5], vec![1, 2, 3, 4, 5, 6]] {
            let mut slow = doc.clone();
            slow.delete_pages(&(1..=6).filter(|page| !keep.contains(page)).collect::<Vec<_>>());
            slow.prune_objects();
            let fast = with_pages(&doc, &keep.iter().copied().collect());
            assert_eq!(fast.objects, slow.objects, "{keep:?}");
            assert_eq!(fast.trailer, slow.trailer, "{keep:?}");
            assert_eq!(fast.get_pages().len(), keep.len());
        }
    }

    #[test]
    fn bookmarks_survive() {
        let entries = vec![
            Entry { title: "Año (1)".into(), page: 0, children: vec![Entry { title: "Same".into(), page: 1, children: vec![] }, Entry { title: "Same".into(), page: 2, children: vec![] }] },
            Entry { title: "End".into(), page: 2, children: vec![] },
        ];
        let mut doc = sample(3);
        set_outline(&mut doc, &entries).unwrap();
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        assert_eq!(outline(&Document::load_mem(&bytes).unwrap()), entries);
    }

    #[test]
    fn protected_pdfs_are_encrypted() {
        let mut doc = sample(2);
        encrypt(&mut doc, "pass", "owner", false, false).unwrap();
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        assert!(!bytes.windows(6).any(|part| part == b"secret"));
        let opens = |password: &str| Document::load_mem(&bytes).unwrap().decrypt(password).is_ok();
        assert!(opens("pass") && opens("owner") && !opens("wrong") && !opens(""));
    }

    #[test]
    fn page_ranges() {
        assert_eq!(parse_pages("1-3, 5, 8-", 9).unwrap(), vec![vec![1, 2, 3], vec![5], vec![8, 9]]);
        assert_eq!(parse_pages("-2", 9).unwrap(), vec![vec![1, 2]]);
        for bad in ["", "0", "3-1", "1-10", "-", "x", "1-2-3"] {
            assert!(parse_pages(bad, 9).is_err(), "{bad:?} should be rejected");
        }
    }
}
