//! Cropping, turning and mirroring video with ffmpeg.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use image::{RgbaImage, imageops};

use super::draw::{Area, read_png};
use crate::jobs::Job;

#[derive(Clone, Debug)]
pub struct Clip {
    pub seconds: f64,
    /// As shown, with the rotation saved in the file applied.
    pub width: u32,
    pub height: u32,
    audio: Option<String>,
}

/// Mirroring first, then quarter turns to the right.
#[derive(Clone, Copy, PartialEq, Default, Debug)]
pub struct Turn {
    pub mirrored: bool,
    pub quarters: u8,
}

impl Turn {
    pub fn right(self, quarters: u8) -> Self {
        Self { quarters: (self.quarters + quarters) % 4, ..self }
    }

    /// Mirrors what is shown left to right.
    pub fn mirror(self) -> Self {
        Self { mirrored: !self.mirrored, quarters: (4 - self.quarters) % 4 }
    }

    pub fn swaps(self) -> bool {
        self.quarters % 2 == 1
    }

    pub fn apply(self, frame: &RgbaImage) -> RgbaImage {
        let frame = if self.mirrored { imageops::flip_horizontal(frame) } else { frame.clone() };
        match self.quarters {
            1 => imageops::rotate90(&frame),
            2 => imageops::rotate180(&frame),
            3 => imageops::rotate270(&frame),
            _ => frame,
        }
    }

    fn filters(self) -> Vec<String> {
        let mut out = Vec::new();
        if self.mirrored {
            out.push("hflip".into());
        }
        match self.quarters {
            1 => out.push("transpose=clock".into()),
            2 => out.extend(["hflip".into(), "vflip".into()]),
            3 => out.push("transpose=cclock".into()),
            _ => {}
        }
        out
    }
}

pub fn probe(job: &Job, file: &Path) -> Result<Clip> {
    let json = job.exec(Command::new("ffprobe").args(["-v", "error", "-show_streams", "-show_format", "-of", "json"]).arg(file))?;
    let info: serde_json::Value = serde_json::from_str(&json)?;
    let streams = info["streams"].as_array().cloned().unwrap_or_default();
    let find = |kind: &str| streams.iter().find(|stream| stream["codec_type"] == kind && stream["disposition"]["attached_pic"] != 1);
    let video = find("video").context("There is no picture in this file")?;
    let side = |key: &str| video[key].as_u64().unwrap_or(0) as u32;
    let (mut width, mut height) = (side("width"), side("height"));
    let turned = video["side_data_list"].as_array().into_iter().flatten().filter_map(|data| data["rotation"].as_f64()).any(|degrees| degrees.abs() as i64 % 180 == 90);
    if turned {
        std::mem::swap(&mut width, &mut height);
    }
    if width < 2 || height < 2 {
        bail!("could not read the size of this video");
    }
    let seconds = info["format"]["duration"].as_str().and_then(|seconds| seconds.parse().ok()).unwrap_or(0.);
    Ok(Clip { seconds, width, height, audio: find("audio").and_then(|stream| stream["codec_name"].as_str().map(str::to_string)) })
}

pub fn frame(job: &Job, file: &Path, seconds: f64) -> Result<RgbaImage> {
    let out = job.work("frame.png");
    for at in [seconds, 0.] {
        job.exec(
            Command::new("ffmpeg")
                .args(["-v", "error", "-nostdin", "-y", "-ss", &format!("{at:.3}"), "-i"])
                .arg(file)
                .args(["-frames:v", "1", "-vf", "scale='min(1600,iw)':-2"])
                .arg(&out),
        )?;
        // Past the last frame ffmpeg succeeds without writing one.
        if out.exists() {
            return read_png(&out);
        }
    }
    bail!("could not read a picture from this video")
}

/// The crop in whole pixels. Video needs even sizes.
pub fn crop_pixels(area: Area, width: u32, height: u32) -> (u32, u32, u32, u32) {
    let span = |from: f32, to: f32, size: u32| {
        let length = ((((to - from) * size as f32).round() as u32).min(size) / 2 * 2).max(2);
        (((from * size as f32).round() as u32).min(size - length), length)
    };
    let ((x, w), (y, h)) = (span(area.x0, area.x1, width), span(area.y0, area.y1, height));
    (x, y, w, h)
}

pub fn export(job: &Job, clip: &Clip, turn: Turn, area: Area, ext: &str, quality: &str) -> Result<PathBuf> {
    let (width, height) = if turn.swaps() { (clip.height, clip.width) } else { (clip.width, clip.height) };
    let (x, y, w, h) = crop_pixels(area, width, height);
    let mut filters = turn.filters();
    filters.push(format!("crop={w}:{h}:{x}:{y}"));
    encode(job, clip, None, &format!("[0:V:0]{}[out]", filters.join(",")), (w, h), ext, quality)
}

/// Makes a new video through a filter graph that ends in `[out]`, with the sound of the input.
pub fn encode(job: &Job, clip: &Clip, over: Option<&Path>, graph: &str, (w, h): (u32, u32), ext: &str, quality: &str) -> Result<PathBuf> {
    let out = job.work(&format!("out.{ext}"));
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-hide_banner", "-nostdin", "-v", "error", "-y", "-progress", "pipe:1", "-nostats", "-i"]).arg(&job.input().safe);
    if let Some(over) = over {
        cmd.arg("-i").arg(over);
    }
    cmd.args(["-filter_complex", graph, "-map", "[out]", "-map", "0:a?"]);
    let crf = match quality {
        "High" => ["16", "24"],
        "Small" => ["27", "38"],
        _ => ["20", "31"],
    };
    if ext == "webm" {
        cmd.args(["-c:v", "libvpx-vp9", "-b:v", "0", "-row-mt", "1", "-cpu-used", "4", "-pix_fmt", "yuv420p", "-crf", crf[1]]);
    } else {
        cmd.args(["-c:v", "libx264", "-preset", "medium", "-pix_fmt", "yuv420p", "-crf", crf[0]]);
    }
    let keep = match (ext, clip.audio.as_deref()) {
        ("webm", codec) => matches!(codec, Some("opus" | "vorbis")),
        (_, codec) => matches!(codec, Some("aac" | "mp3" | "ac3" | "alac")),
    };
    match (keep, ext) {
        (true, _) => cmd.args(["-c:a", "copy"]),
        (false, "webm") => cmd.args(["-c:a", "libopus", "-b:a", "160k"]),
        (false, _) => cmd.args(["-c:a", "aac", "-b:a", "192k"]),
    };
    if ["mp4", "mov"].contains(&ext) {
        cmd.args(["-movflags", "+faststart"]);
    }
    job.exec_lines(cmd.arg(&out), |line| {
        if let Some(us) = line.strip_prefix("out_time_us=").and_then(|us| us.parse::<f64>().ok())
            && clip.seconds > 0.
        {
            job.progress((us / 1e6 / clip.seconds) as f32);
        }
    })?;
    let made = probe(job, &out).context("the new video could not be read back")?;
    if (made.width, made.height) != (w, h) {
        bail!("The new video came out at the wrong size");
    }
    if clip.seconds > 1. && made.seconds < clip.seconds * 0.95 - 1. {
        bail!("The new video is shorter than the original, so part of the original may be damaged");
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turns_match_what_is_shown() {
        let frame = RgbaImage::from_fn(3, 2, |x, y| image::Rgba([x as u8, y as u8, 0, 255]));
        let mut turn = Turn::default();
        let mut shown = frame.clone();
        for step in [1, 0, 1, 1, 0, 3, 0] {
            if step == 0 {
                (turn, shown) = (turn.mirror(), imageops::flip_horizontal(&shown));
            } else {
                turn = turn.right(step);
                shown = Turn { mirrored: false, quarters: step }.apply(&shown);
            }
            assert_eq!(turn.apply(&frame), shown);
        }
    }
}
