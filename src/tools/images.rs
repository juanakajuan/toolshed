//! Image tools, all built on ImageMagick.

use std::process::Command;

use anyhow::{Context, Result, bail};

use super::image_ext;
use crate::jobs::{BatchSpec, Hero, Job, Output, separate};
use crate::options::{Group, Opt};

pub const IMAGES: &[&str] = &["jpg", "jpeg", "png", "webp", "avif", "heic", "heif", "tif", "tiff", "bmp", "jxl"];
const WORKERS: usize = 4;

/// Reads the input the right way up. Always followed by options and then [`save`].
fn read(job: &Job) -> Command {
    let mut cmd = Command::new("magick");
    cmd.arg(&job.input().safe).arg("-auto-orient");
    cmd
}

fn save(job: &Job, mut cmd: Command, ext: &str, suffix: &str) -> Result<Vec<Output>> {
    if ["jpg", "jpeg"].contains(&ext) {
        cmd.args(["-background", "white", "-alpha", "remove", "-alpha", "off"]);
    }
    let path = job.work(&format!("out.{ext}"));
    job.exec(cmd.arg(&path))?;
    Ok(vec![Output { path, name: format!("{}{suffix}.{ext}", job.stem()) }])
}

/// Drops everything but the color profile, which the colors depend on.
fn strip(cmd: &mut Command) {
    cmd.args(["+profile", "!icc,*", "+set", "comment", "-define", "png:exclude-chunks=date,tIME,tEXt,zTXt,iTXt,eXIf"]);
}

pub static CONVERT_IMAGES: BatchSpec = BatchSpec {
    verb: "Convert",
    noun: "images",
    accepts: IMAGES,
    combine: separate,
    hero: Hero::Output,
    workers: WORKERS,
    groups: &[Group {
        title: "",
        opts: &[
            Opt::menu("format", "Format", &["JPEG", "PNG", "WebP", "AVIF", "HEIC", "TIFF"], 0),
            Opt::seg("quality", "Quality", &["Low", "Medium", "High"], 2)
                .when(|o| !["PNG", "TIFF"].contains(&o.get("format"))),
            Opt::toggle("metadata", "Keep metadata", true),
        ],
        note: "Metadata is the camera, date and location saved in the photo.",
    }],
    run: |job| {
        let mut cmd = read(job);
        let quality = match job.opts.get("quality") {
            "Low" => "60",
            "Medium" => "80",
            _ => "92",
        };
        cmd.args(["-quality", quality]);
        if job.opts.get("format") == "PNG" {
            cmd.args(["-define", "png:compression-level=9"]);
        }
        if !job.opts.on("metadata") {
            strip(&mut cmd);
        }
        save(job, cmd, &image_ext(job.opts.get("format")), "")
    },
};

pub static COMPRESS_IMAGES: BatchSpec = BatchSpec {
    verb: "Compress",
    noun: "images",
    accepts: IMAGES,
    combine: separate,
    hero: Hero::Saved,
    workers: WORKERS,
    groups: &[Group {
        title: "",
        opts: &[
            Opt::seg("quality", "Quality", &["Low", "Medium", "High"], 1),
            Opt::menu("format", "Format", &["Keep Format", "JPEG", "WebP", "AVIF"], 0),
            Opt::toggle("metadata", "Keep metadata", false),
        ],
        note: "PNG files stay lossless on High. On Medium and Low their colors are reduced.",
    }],
    run: |job| {
        let mut cmd = read(job);
        let format = job.opts.get("format");
        let ext = if format == "Keep Format" { job.ext() } else { image_ext(format) };
        let level = job.opts.get("quality");
        if !job.opts.on("metadata") {
            strip(&mut cmd);
        }
        if ext == "png" {
            if level != "High" {
                cmd.args(["-dither", "FloydSteinberg", "-colors", if level == "Low" { "96" } else { "256" }]);
            }
            cmd.args(["-define", "png:compression-level=9", "-define", "png:compression-filter=5"]);
        } else {
            let quality = match (ext.as_str(), level) {
                ("avif" | "heic" | "heif", "Low") => "40",
                ("avif" | "heic" | "heif", "Medium") => "52",
                ("avif" | "heic" | "heif", _) => "65",
                (_, "Low") => "58",
                (_, "Medium") => "74",
                _ => "85",
            };
            cmd.args(["-sampling-factor", "4:2:0", "-interlace", "JPEG", "-quality", quality]);
        }
        save(job, cmd, &ext, "")
    },
};

pub static RESIZE_IMAGES: BatchSpec = BatchSpec {
    verb: "Resize",
    noun: "images",
    accepts: IMAGES,
    combine: separate,
    hero: Hero::Output,
    workers: WORKERS,
    groups: &[Group {
        title: "",
        opts: &[
            Opt::menu("by", "Resize by", &["Percentage", "Longest side", "Size"], 1),
            Opt::text("percent", "Percent", "50", "50").when(|o| o.get("by") == "Percentage"),
            Opt::text("side", "Pixels", "1920", "1920").when(|o| o.get("by") == "Longest side"),
            Opt::text("width", "Width", "1920", "Width").when(|o| o.get("by") == "Size"),
            Opt::text("height", "Height", "1080", "Height").when(|o| o.get("by") == "Size"),
            Opt::toggle("fit", "Keep proportions", true).when(|o| o.get("by") == "Size"),
            Opt::toggle("enlarge", "Enlarge smaller images", false).when(|o| o.get("by") != "Percentage"),
        ],
        note: "",
    }],
    run: |job| {
        let opts = job.opts;
        let mut geometry = match opts.get("by") {
            "Percentage" => format!("{}%", opts.number("percent", "Percent", 1., 1000.)?),
            "Longest side" => {
                let side = opts.whole("side", "Pixels", 1, 30_000)?;
                format!("{side}x{side}")
            }
            _ => {
                let (w, h) = (opts.whole("width", "Width", 1, 30_000)?, opts.whole("height", "Height", 1, 30_000)?);
                format!("{w}x{h}{}", if opts.on("fit") { "" } else { "!" })
            }
        };
        if opts.get("by") != "Percentage" && !opts.on("enlarge") {
            geometry.push('>');
        }
        let mut cmd = read(job);
        cmd.args(["-resize", &geometry]);
        save(job, cmd, &job.ext(), "")
    },
};

pub static ROTATE_IMAGES: BatchSpec = BatchSpec {
    verb: "Rotate",
    noun: "images",
    accepts: IMAGES,
    combine: separate,
    hero: Hero::Output,
    workers: WORKERS,
    groups: &[Group {
        title: "",
        opts: &[
            Opt::menu("rotate", "Rotate", &["90° right", "90° left", "180°", "None"], 0),
            Opt::menu("flip", "Flip", &["None", "Horizontal", "Vertical"], 0),
        ],
        note: "Rotates first, then flips.",
    }],
    run: |job| {
        let (rotate, flip) = (job.opts.get("rotate"), job.opts.get("flip"));
        if rotate == "None" && flip == "None" {
            bail!("Choose a rotation or a flip");
        }
        let mut cmd = read(job);
        match rotate {
            "90° right" => drop(cmd.args(["-rotate", "90"])),
            "90° left" => drop(cmd.args(["-rotate", "270"])),
            "180°" => drop(cmd.args(["-rotate", "180"])),
            _ => {}
        }
        match flip {
            "Horizontal" => drop(cmd.arg("-flop")),
            "Vertical" => drop(cmd.arg("-flip")),
            _ => {}
        }
        cmd.arg("+repage");
        save(job, cmd, &job.ext(), "")
    },
};

pub static REMOVE_METADATA: BatchSpec = BatchSpec {
    verb: "Remove Metadata",
    noun: "photos",
    accepts: IMAGES,
    combine: separate,
    hero: Hero::Output,
    workers: WORKERS,
    groups: &[Group {
        title: "",
        opts: &[],
        note: "Removes location, camera, date and comments. The color profile stays so colors look the same. Photos are saved again at their original quality.",
    }],
    run: |job| {
        let mut cmd = read(job);
        strip(&mut cmd);
        save(job, cmd, &job.ext(), "")
    },
};

pub static WATERMARK: BatchSpec = BatchSpec {
    verb: "Add Watermark",
    noun: "images",
    accepts: IMAGES,
    combine: separate,
    hero: Hero::Output,
    workers: WORKERS,
    groups: &[Group {
        title: "",
        opts: &[
            Opt::text("text", "Text", "", "© Your Name"),
            Opt::menu("place", "Position", &["Bottom right", "Bottom left", "Top right", "Top left", "Center"], 0),
            Opt::seg("size", "Size", &["Small", "Medium", "Large"], 1),
            Opt::seg("color", "Color", &["White", "Black"], 0),
            Opt::menu("opacity", "Opacity", &["25%", "50%", "75%", "100%"], 1),
        ],
        note: "The size follows the width of each image.",
    }],
    run: |job| {
        let opts = job.opts;
        let text = opts.get("text").trim();
        if text.is_empty() {
            bail!("Enter the watermark text");
        }
        let width: f64 = job
            .exec(Command::new("magick").arg(&job.input().safe).args(["-auto-orient", "-format", "%w\n", "info:"]))?
            .lines()
            .next()
            .and_then(|line| line.trim().parse().ok())
            .context("could not read the image size")?;
        let points = width
            * match opts.get("size") {
                "Small" => 0.022,
                "Large" => 0.07,
                _ => 0.038,
            };
        let gravity = match opts.get("place") {
            "Bottom left" => "southwest",
            "Top right" => "northeast",
            "Top left" => "northwest",
            "Center" => "center",
            _ => "southeast",
        };
        let alpha: f64 = opts.get("opacity").trim_end_matches('%').parse::<f64>()? / 100.;
        let color = if opts.get("color") == "White" { "255,255,255" } else { "0,0,0" };
        let margin = if gravity == "center" { 0. } else { (points * 0.7).round() };
        let font = job.exec(Command::new("fc-match").args(["-f", "%{file}", "sans:bold"]))?;
        // ImageMagick expands % and \ and reads a file after a leading @.
        let mut literal = text.replace('\\', "\\\\").replace('%', "%%");
        if literal.starts_with('@') {
            literal.insert(0, '\\');
        }
        let mut cmd = read(job);
        cmd.args(["-font", font.trim(), "-pointsize", &format!("{points:.1}"), "-gravity", gravity]);
        cmd.args(["-fill", &format!("rgba({color},{alpha})"), "-annotate", &format!("+{margin}+{margin}"), &literal]);
        save(job, cmd, &job.ext(), "")
    },
};
