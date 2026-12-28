//! PDF, document, text recognition and archive tools.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, anyhow, bail};
use lopdf::Document;

use super::{images::IMAGES, name_or};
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

fn load(path: &Path) -> Result<Document> {
    let doc = Document::load(path).context("could not read this PDF")?;
    if doc.is_encrypted() {
        bail!("This PDF has a password. Use Remove Password first");
    }
    Ok(doc)
}

/// Writes a copy of the document with only these pages.
fn keep_pages(doc: &Document, keep: &BTreeSet<u32>, path: &Path) -> Result<()> {
    let mut copy = doc.clone();
    let drop: Vec<u32> = copy.get_pages().into_keys().filter(|page| !keep.contains(page)).collect();
    copy.delete_pages(&drop);
    copy.prune_objects();
    copy.compress();
    copy.save(path)?;
    Ok(())
}

fn pdf(job: &Job, path: PathBuf, suffix: &str) -> Vec<Output> {
    vec![Output { path, name: format!("{}{suffix}.pdf", job.stem()) }]
}

fn unite(job: &Job, parts: &[PathBuf], out: &Path) -> Result<()> {
    if let [only] = parts {
        std::fs::copy(only, out)?;
        return Ok(());
    }
    job.exec(Command::new("pdfunite").args(parts).arg(out))?;
    Ok(())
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
        opts: &[Opt::text("name", "File name", "Merged", "Merged")],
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
            Opt::seg("format", "Format", &["PNG", "JPEG"], 0),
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
        super::numbered(job, "page-", if jpeg { "jpg" } else { "png" })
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
const LANGUAGE_NOTE: &str = "Three-letter codes, joined with + for several, like eng+deu. Each needs its tesseract-data package.";

fn check_language(job: &Job) -> Result<()> {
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
        let mut parts = Vec::new();
        for (i, page) in pages.iter().enumerate() {
            let base = job.work(&format!("text{i}"));
            job.exec(Command::new("tesseract").arg(page).arg(&base).args(["-l", job.opts.get("lang"), "--dpi", "300", "pdf"]))?;
            let part = base.with_extension("pdf");
            if !part.exists() {
                bail!("Tesseract made no PDF. Its data folder may be missing the “pdf” config");
            }
            parts.push(part);
            job.progress((i + 1) as f32 / pages.len() as f32);
        }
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
            text.clear();
            for (i, page) in pages.iter().enumerate() {
                text += &job.exec(Command::new("tesseract").arg(page).arg("stdout").args(["-l", job.opts.get("lang")]))?;
                text.push('\n');
                job.progress((i + 1) as f32 / pages.len() as f32);
            }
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
fn office(job: &Job, filter: &str, ext: &str, args: &[&str]) -> Result<Vec<Output>> {
    let profile = dirs::cache_dir().unwrap_or_else(std::env::temp_dir).join("toolshed/libreoffice");
    let profile = url::Url::from_directory_path(&profile).map_err(|()| anyhow!("bad cache folder"))?;
    job.exec(
        Command::new("soffice")
            .arg(format!("-env:UserInstallation={profile}"))
            .args(["--headless", "--norestore"])
            .args(args)
            .args(["--convert-to", filter, "--outdir"])
            .arg(job.work(""))
            .arg(&job.input().safe),
    )?;
    let path = job.work(&format!("in0.{ext}"));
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
            run: |job| office(job, "pdf", "pdf", &[]),
        }
    };
}

pub static WORD_TO_PDF: BatchSpec = to_pdf!("documents", &["docx", "doc", "odt", "rtf", "txt"]);
pub static SLIDES_TO_PDF: BatchSpec = to_pdf!("presentations", &["pptx", "ppt", "odp", "ppsx", "pps"]);
pub static SHEETS_TO_PDF: BatchSpec = to_pdf!("spreadsheets", &["xlsx", "xls", "ods", "csv"]);

pub static CONVERT_DOCUMENTS: BatchSpec = BatchSpec {
    verb: "Convert",
    noun: "documents",
    accepts: &["docx", "doc", "odt", "rtf", "txt", "html", "htm"],
    combine: separate,
    hero: Hero::Output,
    workers: 1,
    groups: &[Group {
        title: "",
        opts: &[Opt::menu("format", "Format", &["Word (.docx)", "OpenDocument (.odt)", "Rich Text (.rtf)", "Web Page (.html)", "Plain Text (.txt)"], 0)],
        note: OFFICE_NOTE,
    }],
    run: |job| {
        let (filter, ext) = match job.opts.get("format") {
            "OpenDocument (.odt)" => ("odt:writer8", "odt"),
            "Rich Text (.rtf)" => ("rtf:Rich Text Format", "rtf"),
            "Web Page (.html)" => ("html:HTML (StarWriter)", "html"),
            "Plain Text (.txt)" => ("txt:Text (encoded):UTF8", "txt"),
            _ => ("docx:MS Word 2007 XML", "docx"),
        };
        if job.ext() == ext {
            bail!("This file is already a .{ext} file");
        }
        // Web pages open in a different editor unless told otherwise, and that one can't save documents.
        let html = ["html", "htm"].contains(&job.ext().as_str());
        office(job, filter, ext, if html { &["--infilter=HTML (StarWriter)"] } else { &[] })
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
    use super::parse_pages;

    #[test]
    fn page_ranges() {
        assert_eq!(parse_pages("1-3, 5, 8-", 9).unwrap(), vec![vec![1, 2, 3], vec![5], vec![8, 9]]);
        assert_eq!(parse_pages("-2", 9).unwrap(), vec![vec![1, 2]]);
        for bad in ["", "0", "3-1", "1-10", "-", "x", "1-2-3"] {
            assert!(parse_pages(bad, 9).is_err(), "{bad:?} should be rejected");
        }
    }
}
