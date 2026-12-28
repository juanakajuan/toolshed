//! Puts a name or a logo on photos, PDFs and videos.

use std::process::Command;

use anyhow::{Context, Result, bail};
use image::RgbaImage;

use super::images::IMAGES;
use super::media::VIDEO;
use super::{crop_video, draw, pdf_edit};
use crate::format;
use crate::jobs::{BatchSpec, Cancel, Hero, Job, Output, separate, with_job};
use crate::options::{Group, Opt};

const ACCEPTS: &[&str] = &{
    let mut all = [""; IMAGES.len() + VIDEO.len() + 1];
    let mut i = 0;
    while i < IMAGES.len() {
        all[i] = IMAGES[i];
        i += 1;
    }
    all[i] = "pdf";
    while i < IMAGES.len() + VIDEO.len() {
        all[i + 1] = VIDEO[i - IMAGES.len()];
        i += 1;
    }
    all
};

pub static WATERMARK: BatchSpec = BatchSpec {
    verb: "Add Watermark",
    noun: "photos, PDFs or videos",
    accepts: ACCEPTS,
    combine: separate,
    hero: Hero::Output,
    workers: 2,
    groups: &[Group {
        title: "",
        opts: &[
            Opt::seg("kind", "Use", &["Text", "Logo"], 0),
            Opt::text("text", "Text", "", "© Your Name").when(|o| o.get("kind") == "Text"),
            Opt::file("logo", "Logo", IMAGES).when(|o| o.get("kind") == "Logo"),
            Opt::menu("place", "Position", &["Bottom right", "Bottom left", "Top right", "Top left", "Center"], 0),
            Opt::seg("size", "Size", &["Small", "Medium", "Large"], 1),
            Opt::seg("color", "Color", &["Auto", "White", "Black"], 0).when(|o| o.get("kind") == "Text"),
            Opt::menu("opacity", "Opacity", &["25%", "50%", "75%", "100%"], 1),
        ],
        note: "The size follows the width of each photo, page or video. Auto picks black or white, whichever shows better. A PNG logo with a clear background works best.",
    }],
    run: |job| {
        let ext = job.ext();
        if ext == "pdf" {
            pages(job)
        } else if VIDEO.contains(&ext.as_str()) {
            video(job)
        } else {
            photo(job, &ext)
        }
    },
};

enum Stamp<'a> {
    /// The text and how wide and high it is at a size of 1.
    Text(&'a str, f32, f32),
    Logo(RgbaImage),
}

/// Left, top, width and height.
type Place = (f32, f32, f32, f32);

fn stamp<'a>(job: &'a Job) -> Result<Stamp<'a>> {
    if job.opts.get("kind") == "Text" {
        let text = job.opts.get("text").trim();
        if text.is_empty() {
            bail!("Enter the watermark text");
        }
        let (w, h) = draw::text_picture(text, 100., [0; 3])?.dimensions();
        return Ok(Stamp::Text(text, w as f32 / 100., h as f32 / 100.));
    }
    let path = job.opts.get("logo");
    if path.is_empty() {
        bail!("Choose a logo first");
    }
    let logo = with_job(&[path.into()], job.opts, &Cancel::default(), &|_| {}, &std::env::temp_dir(), |job| Ok(draw::load_picture(job, &job.input().safe, Some(3000))?.0));
    Ok(Stamp::Logo(logo.context("could not read the logo")?))
}

impl Stamp<'_> {
    fn place(&self, job: &Job, (width, height): (f32, f32)) -> Place {
        let pick = |values: [f32; 3]| match job.opts.get("size") {
            "Small" => values[0],
            "Large" => values[2],
            _ => values[1],
        };
        let (w, h, gap) = match self {
            Self::Text(_, w, h) => {
                let size = width * pick([0.022, 0.038, 0.07]);
                (w * size, h * size, size * 0.6)
            }
            Self::Logo(logo) => {
                let w = width * pick([0.1, 0.18, 0.32]);
                (w, w * logo.height() as f32 / logo.width() as f32, width * 0.025)
            }
        };
        let fit = (width * 0.94 / w).min(height * 0.5 / h).min(1.);
        let (w, h) = (w * fit, h * fit);
        let (right, bottom) = ((width - w - gap).max(0.), (height - h - gap).max(0.));
        let (x, y) = match job.opts.get("place") {
            "Bottom left" => (gap, bottom),
            "Top right" => (right, gap),
            "Top left" => (gap, gap),
            "Center" => ((width - w) / 2., (height - h) / 2.),
            _ => (right, bottom),
        };
        (x, y, w, h)
    }

    /// The stamp at this many pixels wide, with its opacity.
    fn picture(&self, job: &Job, pixels: f32, on_light: bool) -> Result<RgbaImage> {
        let mut picture = match self {
            Self::Text(text, w, _) => {
                let black = match job.opts.get("color") {
                    "Auto" => on_light,
                    color => color == "Black",
                };
                draw::text_picture(text, pixels / w, if black { [0; 3] } else { [255; 3] })?
            }
            Self::Logo(logo) => {
                let w = (pixels.round() as u32).max(1);
                let h = ((pixels * logo.height() as f32 / logo.width() as f32).round() as u32).max(1);
                draw::resize(logo, w, h)
            }
        };
        let opacity: f32 = job.opts.get("opacity").trim_end_matches('%').parse()?;
        draw::fade(&mut picture, opacity / 100.);
        Ok(picture)
    }
}

fn photo(job: &Job, ext: &str) -> Result<Vec<Output>> {
    let stamp = stamp(job)?;
    let info = job.exec(Command::new("magick").arg(&job.input().safe).args(["-auto-orient", "-format", "%w %h %[colorspace]\n", "info:"]))?;
    let mut parts = info.lines().next().unwrap_or_default().split_whitespace();
    let mut side = || parts.next().and_then(|side| side.parse::<f32>().ok()).context("could not read the image size");
    let (x, y, w, h) = stamp.place(job, (side()?, side()?));
    let mut first = job.input().safe.clone().into_os_string();
    first.push("[0]");
    let spot = format!("{}x{}+{}+{}", w.ceil(), h.ceil(), x.round(), y.round());
    let light = job.exec(Command::new("magick").arg(first).args(["-auto-orient", "-crop", &spot, "+repage", "-colorspace", "Gray", "-format", "%[fx:mean]\n", "info:"]))?;
    let over = job.work("over.png");
    std::fs::write(&over, draw::png(&stamp.picture(job, w, light.trim().parse::<f32>().is_ok_and(|light| light > 0.7))?)?)?;

    let mut cmd = Command::new("magick");
    cmd.arg(&job.input().safe).arg("-auto-orient");
    if parts.next() != Some("sRGB") {
        cmd.args(["-colorspace", "sRGB", "-type", "TrueColorAlpha", "+profile", "icc,icm"]);
    }
    // Every page or frame of the picture gets the mark.
    cmd.arg("null:").arg(&over).args(["-geometry", &format!("+{}+{}", x.round(), y.round()), "-layers", "composite"]);
    let path = draw::save_as(job, cmd, ext)?;
    Ok(vec![Output { path, name: format!("{}.{ext}", job.stem()) }])
}

fn pages(job: &Job) -> Result<Vec<Output>> {
    let stamp = stamp(job)?;
    let mut doc = pdf_edit::open(&job.input().safe)?;
    let pages = pdf_edit::pages(&doc);
    let places: Vec<Place> = pages.iter().map(|page| stamp.place(job, page.size())).collect();
    // One picture serves every page, sharp enough for the largest.
    let widest = places.iter().map(|place| place.2).fold(1., f32::max);
    let picture = stamp.picture(job, (widest * 300. / 72.).min(3000.), true)?;
    let id = pdf_edit::add_picture(&mut doc, &picture)?;
    for (page, (x, y, w, h)) in pages.iter().zip(places) {
        pdf_edit::place_picture(&mut doc, page, id, x, y, w, h)?;
    }
    let path = job.work("out.pdf");
    pdf_edit::save(&mut doc, &path)?;
    Ok(vec![Output { path, name: format!("{}.pdf", job.stem()) }])
}

fn video(job: &Job) -> Result<Vec<Output>> {
    let stamp = stamp(job)?;
    let clip = crop_video::probe(job, &job.input().safe)?;
    let size = (clip.width / 2 * 2, clip.height / 2 * 2);
    let (x, y, w, _) = stamp.place(job, (size.0 as f32, size.1 as f32));
    let over = job.work("over.png");
    std::fs::write(&over, draw::png(&stamp.picture(job, w, false)?)?)?;
    let ext = format::extension(&job.input().path);
    let ext = if ["mp4", "mov", "mkv", "webm"].contains(&ext.as_str()) { ext.as_str() } else { "mp4" };
    let filter = format!("[0:V:0]crop={}:{}:0:0[base];[base][1:v]overlay={}:{}:format=auto[out]", size.0, size.1, x.round(), y.round());
    let path = crop_video::encode(job, &clip, Some(&over), &filter, size, ext, "High")?;
    Ok(vec![Output { path, name: format!("{}.{ext}", job.stem()) }])
}
