//! Video and audio tools, all built on ffmpeg.

use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;

use super::speech;
use crate::format;
use crate::jobs::{BatchSpec, Hero, Job, Output, combined, missing_program, separate};
use crate::options::{Group, Opt, Opts};

pub const VIDEO: &[&str] = &["mp4", "mov", "m4v", "mkv", "webm", "avi", "wmv", "flv", "mpg", "mpeg", "ts", "m2ts", "3gp", "ogv"];
pub const AUDIO: &[&str] = &["mp3", "m4a", "aac", "wav", "flac", "ogg", "opus", "wma", "aiff", "aif", "m4b"];
pub const AUDIO_OR_VIDEO: &[&str] = &[
    "mp3", "m4a", "aac", "wav", "flac", "ogg", "opus", "wma", "aiff", "aif", "m4b", "mp4", "mov", "m4v", "mkv", "webm", "avi",
];

pub struct Probe {
    pub duration: f64,
    pub width: u32,
    pub height: u32,
    fps: String,
    pub has_audio: bool,
}

pub fn probe(job: &Job, path: &Path) -> Result<Probe> {
    let json = job.exec(
        Command::new("ffprobe")
            .args(["-v", "error", "-show_streams", "-show_format", "-of", "json"])
            .arg(path),
    )?;
    let info: serde_json::Value = serde_json::from_str(&json)?;
    let streams = info["streams"].as_array().cloned().unwrap_or_default();
    let kind = |kind: &str| streams.iter().find(|s| s["codec_type"] == kind);
    let text = |v: &serde_json::Value| v.as_str().and_then(|s| s.parse::<f64>().ok());
    let duration = text(&info["format"]["duration"]).unwrap_or(0.);
    let (mut width, mut height, mut fps) = (0, 0, "30".to_string());
    if let Some(video) = kind("video") {
        width = video["width"].as_u64().unwrap_or(0) as u32;
        height = video["height"].as_u64().unwrap_or(0) as u32;
        if let Some(rate) = video["avg_frame_rate"].as_str().filter(|r| !r.starts_with("0/") && !r.ends_with("/0")) {
            fps = rate.to_string();
        }
        let turned = video["side_data_list"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|side| side["rotation"].as_f64())
            .any(|deg| deg.abs() as i64 % 180 == 90);
        if turned {
            std::mem::swap(&mut width, &mut height);
        }
    }
    Ok(Probe { duration, width, height, fps, has_audio: kind("audio").is_some() })
}

pub fn ffmpeg() -> Command {
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-hide_banner", "-nostdin", "-v", "error", "-y", "-progress", "pipe:1", "-nostats"]);
    cmd
}

/// Runs ffmpeg and reports progress against the expected length of the result.
pub fn encode(job: &Job, cmd: &mut Command, seconds: f64) -> Result<()> {
    encode_from(job, cmd, seconds, 0.)
}

/// Like [`encode`], when a part of the work is already done.
pub(super) fn encode_from(job: &Job, cmd: &mut Command, seconds: f64, done: f32) -> Result<()> {
    job.exec_lines(cmd, |line| {
        if let Some(us) = line.strip_prefix("out_time_us=").and_then(|v| v.parse::<f64>().ok())
            && seconds > 0.
        {
            job.progress(done + (1. - done) * (us / 1e6 / seconds) as f32);
        }
    })
}

pub fn one(job: &Job, file: &str, name: String) -> Vec<Output> {
    vec![Output { path: job.work(file), name }]
}

/// Reads `90`, `1:30` or `1:02:03.5` as seconds.
pub fn parse_time(text: &str) -> Result<f64> {
    let text = text.trim();
    let parts: Vec<f64> = text
        .split(':')
        .map(|part| part.trim().parse::<f64>().ok().filter(|v| v.is_finite() && *v >= 0.))
        .collect::<Option<_>>()
        .with_context(|| format!("“{text}” isn’t a time. Use seconds or m:ss, like 1:30"))?;
    if parts.len() > 3 {
        bail!("“{text}” isn’t a time. Use seconds or m:ss, like 1:30");
    }
    Ok(parts.iter().fold(0., |total, part| total * 60. + part))
}

/// The start and end options as seconds. An empty end means the end of the file.
fn range(opts: &Opts, duration: f64) -> Result<(f64, f64)> {
    let start = match opts.get("start").trim() {
        "" => 0.,
        text => parse_time(text)?,
    };
    let end = match opts.get("end").trim() {
        "" => duration,
        text => parse_time(text)?.min(duration),
    };
    if start >= duration {
        bail!("The start is after the end of the file");
    }
    if end <= start {
        bail!("The end needs to be after the start");
    }
    Ok((start, end))
}

/// Limits the shorter side, so 1080p means the same for landscape and portrait.
fn limit_filter(choice: &str) -> Option<String> {
    let side = choice.strip_suffix('p')?;
    Some(format!(
        "scale='if(gt(iw,ih),-2,trunc(min(iw,{side})/2)*2)':'if(gt(iw,ih),trunc(min(ih,{side})/2)*2,-2)'"
    ))
}

const EVEN: &str = "scale='trunc(iw/2)*2':'trunc(ih/2)*2'";

const H264: [&str; 6] = ["-c:v", "libx264", "-preset", "medium", "-pix_fmt", "yuv420p"];
const AAC: [&str; 4] = ["-c:a", "aac", "-b:a", "160k"];
const STREAMS: [&str; 4] = ["-map", "0:v:0", "-map", "0:a?"];

fn quality(opts: &Opts, high: u32, middle: u32, small: u32) -> String {
    match opts.get("quality") {
        "High" => high,
        "Small" => small,
        _ => middle,
    }
    .to_string()
}

pub static COMPRESS_VIDEO: BatchSpec = BatchSpec {
    verb: "Compress",
    noun: "videos",
    accepts: VIDEO,
    combine: separate,
    hero: Hero::Saved,
    workers: 1,
    groups: &[
        Group {
            title: "",
            opts: &[Opt::seg("quality", "Quality", &["High", "Balanced", "Small"], 1)],
            note: "Balanced suits most videos. Small is for sending.",
        },
        Group {
            title: "",
            opts: &[
                Opt::menu("format", "Format", &["H.264", "H.265"], 0),
                Opt::menu("limit", "Maximum size", &["Original", "2160p", "1440p", "1080p", "720p", "480p"], 0),
            ],
            note: "H.264 plays everywhere. H.265 is smaller. Videos are never enlarged.",
        },
        Group {
            title: "",
            opts: &[Opt::toggle("mute", "Remove audio", false), Opt::toggle("hardware", "Use hardware encoder", false)],
            note: "The hardware encoder (VA-API) is much faster but makes slightly larger files.",
        },
    ],
    run: |job| {
        let info = probe(job, &job.input().safe)?;
        let opts = job.opts;
        let hevc = opts.get("format") == "H.265";
        let mut filter = limit_filter(opts.get("limit")).unwrap_or_else(|| EVEN.into());
        let mut cmd = ffmpeg();
        if opts.on("hardware") {
            cmd.args(["-vaapi_device", "/dev/dri/renderD128"]);
            filter.push_str(",format=nv12,hwupload");
        }
        cmd.arg("-i").arg(&job.input().safe).args(STREAMS).args(["-vf", &filter]);
        if opts.on("hardware") {
            cmd.args(["-c:v", if hevc { "hevc_vaapi" } else { "h264_vaapi" }, "-rc_mode", "CQP"]);
            cmd.args(["-qp", &quality(opts, 22, 27, 32)]);
        } else if hevc {
            cmd.args(["-c:v", "libx265", "-preset", "medium", "-pix_fmt", "yuv420p", "-x265-params", "log-level=error"]);
            cmd.args(["-crf", &quality(opts, 22, 27, 32)]);
        } else {
            cmd.args(H264).args(["-crf", &quality(opts, 20, 26, 31)]);
        }
        if hevc {
            cmd.args(["-tag:v", "hvc1"]);
        }
        if opts.on("mute") {
            cmd.arg("-an");
        } else {
            cmd.args(["-c:a", "aac", "-b:a", "128k"]);
        }
        cmd.args(["-movflags", "+faststart"]).arg(job.work("out.mp4"));
        encode(job, &mut cmd, info.duration)?;
        Ok(one(job, "out.mp4", format!("{}.mp4", job.stem())))
    },
};

pub static CONVERT_VIDEO: BatchSpec = BatchSpec {
    verb: "Convert",
    noun: "videos",
    accepts: VIDEO,
    combine: separate,
    hero: Hero::Output,
    workers: 1,
    groups: &[
        Group {
            title: "",
            opts: &[
                Opt::menu("format", "Format", &["MP4", "MOV", "MKV", "WebM"], 0),
                Opt::seg("quality", "Quality", &["High", "Balanced", "Small"], 0),
            ],
            note: "MP4 plays nearly everywhere. WebM is made for the web.",
        },
        Group {
            title: "",
            opts: &[Opt::toggle("copy", "Keep streams when possible", true).when(|o| o.get("format") != "WebM")],
            note: "Moves the picture and sound to the new format untouched when the format allows it. Fast, with no loss.",
        },
    ],
    run: |job| {
        let info = probe(job, &job.input().safe)?;
        let ext = job.opts.get("format").to_lowercase();
        let file = format!("out.{ext}");
        let name = format!("{}.{ext}", job.stem());
        if ext != "webm" && job.opts.on("copy") {
            let mut cmd = ffmpeg();
            cmd.arg("-i").arg(&job.input().safe).args(STREAMS).args(["-c", "copy"]).arg(job.work(&file));
            match encode(job, &mut cmd, info.duration) {
                Ok(()) => return Ok(one(job, &file, name)),
                Err(err) if err.to_string() == "Stopped" => return Err(err),
                // The format can't hold these streams, so encode them below.
                Err(_) => {}
            }
        }
        let mut cmd = ffmpeg();
        cmd.arg("-i").arg(&job.input().safe).args(STREAMS).args(["-vf", EVEN]);
        if ext == "webm" {
            cmd.args(["-c:v", "libvpx-vp9", "-row-mt", "1", "-cpu-used", "4", "-b:v", "0"]);
            cmd.args(["-crf", &quality(job.opts, 28, 34, 42), "-c:a", "libopus", "-b:a", "128k"]);
        } else {
            cmd.args(H264).args(["-crf", &quality(job.opts, 18, 23, 28)]).args(AAC);
        }
        cmd.arg(job.work(&file));
        encode(job, &mut cmd, info.duration)?;
        Ok(one(job, &file, name))
    },
};

pub static RESIZE_VIDEO: BatchSpec = BatchSpec {
    verb: "Resize",
    noun: "videos",
    accepts: VIDEO,
    combine: separate,
    hero: Hero::Output,
    workers: 1,
    groups: &[Group {
        title: "",
        opts: &[
            Opt::seg("by", "Size", &["Preset", "Exact"], 0),
            Opt::menu("preset", "Preset", &["2160p", "1440p", "1080p", "720p", "480p", "360p"], 2)
                .when(|o| o.get("by") == "Preset"),
            Opt::text("width", "Width", "1280", "Auto").when(|o| o.get("by") == "Exact"),
            Opt::text("height", "Height", "", "Auto").when(|o| o.get("by") == "Exact"),
        ],
        note: "Leave width or height empty to keep the proportions. Presets never enlarge.",
    }],
    run: |job| {
        let info = probe(job, &job.input().safe)?;
        let opts = job.opts;
        let filter = if opts.get("by") == "Preset" {
            limit_filter(opts.get("preset")).expect("presets end in p")
        } else {
            let side = |key, what| -> Result<String> {
                if opts.get(key).trim().is_empty() {
                    return Ok("-2".into());
                }
                Ok((opts.whole(key, what, 16, 7680)? / 2 * 2).to_string())
            };
            let (w, h) = (side("width", "Width")?, side("height", "Height")?);
            if w == "-2" && h == "-2" {
                bail!("Enter a width or a height");
            }
            format!("scale={w}:{h},setsar=1")
        };
        let mut cmd = ffmpeg();
        cmd.arg("-i").arg(&job.input().safe).args(STREAMS).args(["-vf", &filter]);
        cmd.args(H264).args(["-crf", "20"]).args(AAC).args(["-movflags", "+faststart"]).arg(job.work("out.mp4"));
        encode(job, &mut cmd, info.duration)?;
        Ok(one(job, "out.mp4", format!("{}.mp4", job.stem())))
    },
};

const RANGE: &[Opt] = &[Opt::text("start", "Start", "0:00", "0:00"), Opt::text("end", "End", "", "End of file")];

pub static TRIM_VIDEO: BatchSpec = BatchSpec {
    verb: "Trim",
    noun: "videos",
    accepts: VIDEO,
    combine: separate,
    hero: Hero::Output,
    workers: 1,
    groups: &[
        Group { title: "", opts: RANGE, note: "Use seconds or m:ss, like 1:30." },
        Group {
            title: "",
            opts: &[Opt::toggle("precise", "Cut at the exact frame", false)],
            note: "Off: no re-encoding, and the cut lands on the nearest keyframe before the start. On: exact, but re-encodes to MP4.",
        },
    ],
    run: |job| {
        let info = probe(job, &job.input().safe)?;
        let (start, end) = range(job.opts, info.duration)?;
        let precise = job.opts.on("precise");
        let ext = if precise { "mp4".to_string() } else { job.ext() };
        let file = format!("out.{ext}");
        let mut cmd = ffmpeg();
        cmd.args(["-ss", &start.to_string(), "-to", &end.to_string()]).arg("-i").arg(&job.input().safe).args(STREAMS);
        if precise {
            cmd.args(["-vf", EVEN]).args(H264).args(["-crf", "18"]).args(AAC);
        } else {
            cmd.args(["-c", "copy", "-avoid_negative_ts", "make_zero"]);
        }
        cmd.arg(job.work(&file));
        encode(job, &mut cmd, end - start)?;
        Ok(one(job, &file, format!("{} trimmed.{ext}", job.stem())))
    },
};

pub static MERGE_VIDEOS: BatchSpec = BatchSpec {
    verb: "Merge",
    noun: "videos",
    accepts: VIDEO,
    combine: combined,
    hero: Hero::Output,
    workers: 1,
    groups: &[Group {
        title: "",
        opts: &[Opt::text("name", "File name", "Merged", "Merged")],
        note: "Clips are joined in list order, at the size of the first one. Drag rows to reorder.",
    }],
    run: |job| {
        if job.inputs.len() < 2 {
            bail!("Add at least two videos");
        }
        let clips = job.inputs.iter().map(|input| probe(job, &input.safe)).collect::<Result<Vec<_>>>()?;
        let (w, h, fps) = (clips[0].width / 2 * 2, clips[0].height / 2 * 2, clips[0].fps.clone());
        let mut cmd = ffmpeg();
        let (mut graph, mut order) = (String::new(), String::new());
        for (i, (input, clip)) in job.inputs.iter().zip(&clips).enumerate() {
            if clip.width == 0 {
                bail!("{} has no picture", format::file_name(&input.path));
            }
            cmd.arg("-i").arg(&input.safe);
            graph += &format!(
                "[{i}:v:0]scale={w}:{h}:force_original_aspect_ratio=decrease,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2,setsar=1,fps={fps},format=yuv420p[v{i}];"
            );
            graph += &if clip.has_audio {
                format!("[{i}:a:0]aresample=48000,aformat=sample_fmts=fltp:channel_layouts=stereo,apad,atrim=duration={}[a{i}];", clip.duration)
            } else {
                format!("anullsrc=r=48000:cl=stereo,atrim=duration={},aformat=sample_fmts=fltp[a{i}];", clip.duration)
            };
            order += &format!("[v{i}][a{i}]");
        }
        graph += &format!("{order}concat=n={}:v=1:a=1[v][a]", clips.len());
        cmd.args(["-filter_complex", &graph, "-map", "[v]", "-map", "[a]"]);
        cmd.args(H264).args(["-crf", "20"]).args(AAC).args(["-movflags", "+faststart"]).arg(job.work("out.mp4"));
        encode(job, &mut cmd, clips.iter().map(|c| c.duration).sum())?;
        Ok(one(job, "out.mp4", format!("{}.mp4", super::name_or(job.opts.get("name"), "Merged"))))
    },
};

pub static MUTE_VIDEO: BatchSpec = BatchSpec {
    verb: "Mute",
    noun: "videos",
    accepts: VIDEO,
    combine: separate,
    hero: Hero::Output,
    workers: 2,
    groups: &[Group { title: "", opts: &[], note: "The picture is copied as it is, so nothing is re-encoded." }],
    run: |job| {
        let info = probe(job, &job.input().safe)?;
        let file = format!("out.{}", job.ext());
        let mut cmd = ffmpeg();
        cmd.arg("-i").arg(&job.input().safe).args(["-map", "0:v", "-c", "copy", "-an"]).arg(job.work(&file));
        encode(job, &mut cmd, info.duration)?;
        Ok(one(job, &file, format!("{} muted.{}", job.stem(), job.ext())))
    },
};

pub static CHANGE_SPEED: BatchSpec = BatchSpec {
    verb: "Change Speed",
    noun: "videos",
    accepts: VIDEO,
    combine: separate,
    hero: Hero::Output,
    workers: 1,
    groups: &[Group {
        title: "",
        opts: &[
            Opt::menu("speed", "Speed", &["0.25x", "0.5x", "0.75x", "1.25x", "1.5x", "2x", "3x", "4x"], 5),
            Opt::toggle("audio", "Keep audio", true),
        ],
        note: "Voices keep their pitch.",
    }],
    run: |job| {
        let info = probe(job, &job.input().safe)?;
        let label = job.opts.get("speed");
        let speed: f64 = label.trim_end_matches('x').parse()?;
        let mut cmd = ffmpeg();
        cmd.arg("-i").arg(&job.input().safe).args(STREAMS);
        cmd.args(["-vf", &format!("setpts=(PTS-STARTPTS)/{speed},{EVEN}")]).args(H264).args(["-crf", "20"]);
        if info.has_audio && job.opts.on("audio") {
            // atempo takes 0.5 at the lowest, so slower speeds are chained.
            let tempo = if speed < 0.5 { format!("atempo=0.5,atempo={}", speed / 0.5) } else { format!("atempo={speed}") };
            cmd.args(["-af", &tempo]).args(AAC);
        } else {
            cmd.arg("-an");
        }
        cmd.args(["-movflags", "+faststart"]).arg(job.work("out.mp4"));
        encode(job, &mut cmd, info.duration / speed)?;
        Ok(one(job, "out.mp4", format!("{} {label}.mp4", job.stem())))
    },
};

pub static EXTRACT_FRAMES: BatchSpec = BatchSpec {
    verb: "Extract Frames",
    noun: "videos",
    accepts: VIDEO,
    combine: separate,
    hero: Hero::Output,
    workers: 2,
    groups: &[Group {
        title: "",
        opts: &[
            Opt::menu("mode", "Frames", &["Every N seconds", "Evenly spaced", "Single frame"], 0),
            Opt::text("every", "Seconds apart", "5", "5").when(|o| o.get("mode") == "Every N seconds"),
            Opt::text("count", "How many", "10", "10").when(|o| o.get("mode") == "Evenly spaced"),
            Opt::text("at", "Time", "0:00", "0:00").when(|o| o.get("mode") == "Single frame"),
            Opt::menu("format", "Format", &["PNG", "JPEG", "WebP", "HEIC"], 0),
        ],
        note: "Frames keep the size of the video.",
    }],
    run: |job| {
        let info = probe(job, &job.input().safe)?;
        let opts = job.opts;
        let heic = opts.get("format") == "HEIC";
        // ffmpeg can't write HEIC, so those frames are saved as PNG first.
        let ext = if heic { "png".into() } else { super::image_ext(opts.get("format")) };
        let mut cmd = ffmpeg();
        let seek = opts.get("mode") == "Single frame";
        if seek {
            let at = parse_time(opts.get("at"))?;
            if at >= info.duration {
                bail!("That time is after the end of the video");
            }
            cmd.args(["-ss", &at.to_string()]);
        }
        cmd.arg("-i").arg(&job.input().safe).args(["-map", "0:v:0"]);
        match opts.get("mode") {
            "Every N seconds" => {
                let every = opts.number("every", "Seconds apart", 0.01, 86400.)?;
                cmd.args(["-vf", &format!("fps=1/{every}:start_time=0:round=up")]);
            }
            "Evenly spaced" => {
                let count = opts.whole("count", "How many", 1, 10_000)?;
                if info.duration <= 0. {
                    bail!("The length of this video is unknown");
                }
                cmd.args(["-vf", &format!("fps={count}/{}", info.duration), "-frames:v", &count.to_string()]);
            }
            _ => {
                cmd.args(["-frames:v", "1"]);
            }
        }
        if ext == "jpg" {
            cmd.args(["-q:v", "2"]);
        }
        cmd.arg(job.work(&format!("frame-%05d.{ext}")));
        encode(job, &mut cmd, info.duration)?;
        let mut frames = super::numbered(job, "frame-", &ext)?;
        if heic {
            let total = frames.len() as f32;
            for (i, frame) in frames.iter_mut().enumerate() {
                let path = frame.path.with_extension("heic");
                job.exec(Command::new("magick").arg(&frame.path).args(["-quality", "85"]).arg(&path))?;
                if path.metadata().map_or(0, |meta| meta.len()) == 0 {
                    bail!("ImageMagick could not write HEIC. It needs the libheif package");
                }
                std::fs::remove_file(&frame.path)?;
                frame.name = format!("{}.heic", frame.name.trim_end_matches(".png"));
                frame.path = path;
                job.progress((i + 1) as f32 / total);
            }
        }
        Ok(frames)
    },
};

/// Making the palette and the GIF in one go keeps every frame in memory. Past this, the video is read twice instead.
const MOST_GIF_FRAMES: f64 = 500e6;

/// Turns `seconds` of a video into a GIF. `input` adds the file to a command. Progress goes from `done` to the end.
pub(super) fn gif(job: &Job, info: &Probe, seconds: f64, input: impl Fn(&mut Command), file: &str, done: f32) -> Result<()> {
    const PALETTE: &str = "palettegen=stats_mode=diff";
    const USE: &str = "paletteuse=dither=bayer:bayer_scale=4";
    let opts = job.opts;
    let fps = opts.get("fps").trim_end_matches(" fps");
    let (mut width, mut scale) = (f64::from(info.width), String::new());
    if let Some(most) = opts.get("width").strip_suffix(" px") {
        width = width.min(most.parse()?);
        scale = format!(",scale='min({most},iw)':-1:flags=lanczos");
    }
    let height = width * f64::from(info.height) / f64::from(info.width.max(1));
    let frames = format!("[0:v:0]fps={fps}{scale}");
    let start = || {
        let mut cmd = ffmpeg();
        input(&mut cmd);
        cmd
    };
    let mut cmd = start();
    let mut done = done;
    if width * height * 4. * fps.parse::<f64>()? * seconds > MOST_GIF_FRAMES {
        let palette = job.work("palette.png");
        job.exec(start().args(["-filter_complex", &format!("{frames},{PALETTE}"), "-frames:v", "1", "-update", "1"]).arg(&palette))?;
        done += (1. - done) / 2.;
        job.progress(done);
        cmd.arg("-i").arg(palette).args(["-filter_complex", &format!("{frames}[a];[a][1:v]{USE}")]);
    } else {
        cmd.args(["-filter_complex", &format!("{frames},split[a][b];[a]{PALETTE}[p];[b][p]{USE}")]);
    }
    cmd.args(["-loop", if opts.on("loop") { "0" } else { "-1" }]).arg(job.work(file));
    encode_from(job, &mut cmd, seconds, done)
}

pub static VIDEO_TO_GIF: BatchSpec = BatchSpec {
    verb: "Convert",
    noun: "videos",
    accepts: VIDEO,
    combine: separate,
    hero: Hero::Output,
    workers: 1,
    groups: &[
        Group {
            title: "",
            opts: &[
                Opt::menu("fps", "Frame rate", &["10 fps", "15 fps", "24 fps", "30 fps"], 1),
                Opt::menu("width", "Width", &["320 px", "480 px", "640 px", "800 px", "1080 px", "Original"], 1),
                Opt::toggle("loop", "Loop forever", true),
            ],
            note: "Fewer frames and a smaller width make a much smaller GIF.",
        },
        Group {
            title: "",
            opts: &[
                Opt::toggle("part", "Only part of each video", false),
                Opt::text("start", "Start", "0:00", "0:00").when(|o| o.on("part")),
                Opt::text("end", "End", "0:05", "End of file").when(|o| o.on("part")),
            ],
            note: "",
        },
    ],
    run: |job| {
        let info = probe(job, &job.input().safe)?;
        let opts = job.opts;
        let (start, end) = if opts.on("part") { range(opts, info.duration)? } else { (0., info.duration) };
        let input = |cmd: &mut Command| {
            cmd.args(["-ss", &start.to_string(), "-to", &end.to_string()]).arg("-i").arg(&job.input().safe);
        };
        gif(job, &info, end - start, input, "out.gif", 0.)?;
        Ok(one(job, "out.gif", format!("{}.gif", job.stem())))
    },
};

const AUDIO_FORMATS: &[Opt] = &[
    Opt::menu("format", "Format", &["MP3", "M4A", "Opus", "WAV", "FLAC", "AIFF"], 0),
    Opt::menu("bitrate", "Bitrate", &["96 kbps", "128 kbps", "192 kbps", "256 kbps", "320 kbps"], 2)
        .when(|o| ["MP3", "M4A", "Opus"].contains(&o.get("format"))),
    Opt::menu("rate", "Sample rate", &["Original", "48000 Hz", "44100 Hz", "22050 Hz", "16000 Hz"], 0)
        .when(|o| o.get("format") != "Opus"),
];

fn convert_audio(job: &Job) -> Result<Vec<Output>> {
    let info = probe(job, &job.input().safe)?;
    if !info.has_audio {
        bail!("There is no sound in this file");
    }
    let format = job.opts.get("format");
    let ext = format.to_lowercase();
    let file = format!("out.{ext}");
    let mut cmd = ffmpeg();
    cmd.arg("-i").arg(&job.input().safe).args(["-map", "0:a:0", "-vn"]);
    let bitrate = job.opts.get("bitrate").trim_end_matches(" kbps");
    let codec = match format {
        "MP3" => "libmp3lame",
        "M4A" => "aac",
        "Opus" => "libopus",
        "FLAC" => "flac",
        "AIFF" => "pcm_s16be",
        _ => "pcm_s16le",
    };
    cmd.args(["-c:a", codec]);
    if ["MP3", "M4A", "Opus"].contains(&format) {
        cmd.args(["-b:a", &format!("{bitrate}k")]);
    }
    if format != "Opus"
        && let Some(rate) = job.opts.get("rate").strip_suffix(" Hz")
    {
        cmd.args(["-ar", rate]);
    }
    cmd.arg(job.work(&file));
    encode(job, &mut cmd, info.duration)?;
    Ok(one(job, &file, format!("{}.{ext}", job.stem())))
}

pub static EXTRACT_AUDIO: BatchSpec = BatchSpec {
    verb: "Extract",
    noun: "videos",
    accepts: VIDEO,
    combine: separate,
    hero: Hero::Output,
    workers: 2,
    groups: &[Group { title: "", opts: AUDIO_FORMATS, note: "MP3 plays everywhere. WAV and FLAC keep every detail." }],
    run: convert_audio,
};

pub static CONVERT_AUDIO: BatchSpec = BatchSpec {
    verb: "Convert",
    noun: "audio files",
    accepts: AUDIO,
    combine: separate,
    hero: Hero::Output,
    workers: 4,
    groups: &[Group { title: "", opts: AUDIO_FORMATS, note: "MP3 plays everywhere. WAV and FLAC keep every detail." }],
    run: convert_audio,
};

pub static TRIM_AUDIO: BatchSpec = BatchSpec {
    verb: "Trim",
    noun: "audio files",
    accepts: AUDIO,
    combine: separate,
    hero: Hero::Output,
    workers: 2,
    groups: &[Group { title: "", opts: RANGE, note: "Use seconds or m:ss, like 1:30. The format stays the same." }],
    run: |job| {
        let info = probe(job, &job.input().safe)?;
        let (start, end) = range(job.opts, info.duration)?;
        let ext = job.ext();
        let file = format!("out.{ext}");
        let mut cmd = ffmpeg();
        cmd.args(["-ss", &start.to_string(), "-to", &end.to_string()]).arg("-i").arg(&job.input().safe).args(["-map", "0:a:0"]);
        // Lossless files are written again so the cut and the header are exact.
        if !["wav", "flac", "aiff", "aif"].contains(&ext.as_str()) {
            cmd.args(["-c", "copy"]);
        }
        cmd.arg(job.work(&file));
        encode(job, &mut cmd, end - start)?;
        Ok(one(job, &file, format!("{} trimmed.{ext}", job.stem())))
    },
};

pub static CLEAN_AUDIO: BatchSpec = BatchSpec {
    verb: "Clean Up",
    noun: "recordings",
    accepts: AUDIO_OR_VIDEO,
    combine: separate,
    hero: Hero::Output,
    workers: 2,
    groups: &[Group {
        title: "",
        opts: &[
            Opt::seg("strength", "Noise reduction", &["Light", "Medium", "Strong"], 1),
            Opt::toggle("hum", "Remove hum", true),
            Opt::toggle("level", "Even out loudness", true),
        ],
        note: "Works best on steady noise like fans and hiss. Videos keep their picture untouched.",
    }],
    run: |job| {
        let info = probe(job, &job.input().safe)?;
        if !info.has_audio {
            bail!("There is no sound in this file");
        }
        let (reduction, floor) = match job.opts.get("strength") {
            "Light" => (8, -40),
            "Strong" => (24, -25),
            _ => (15, -32),
        };
        let mut chain = vec!["highpass=f=70".to_string()];
        if job.opts.on("hum") {
            chain.extend([50, 60, 100, 120].map(|f| format!("bandreject=f={f}:width_type=q:w=12")));
        }
        chain.push(format!("afftdn=nr={reduction}:nf={floor}:tn=1"));
        if job.opts.on("level") {
            chain.push("loudnorm=I=-16:TP=-1.5:LRA=11,aresample=48000".into());
        }
        let is_video = info.width > 0 && !AUDIO.contains(&job.ext().as_str());
        let ext = if is_video { job.ext() } else { "m4a".into() };
        let file = format!("out.{ext}");
        let mut cmd = ffmpeg();
        cmd.arg("-i").arg(&job.input().safe);
        if is_video {
            cmd.args(["-map", "0:v:0", "-c:v", "copy"]);
        }
        cmd.args(["-map", "0:a:0", "-af", &chain.join(",")]);
        cmd.args(if ext == "webm" { ["-c:a", "libopus", "-b:a", "160k"] } else { AAC }).arg(job.work(&file));
        encode(job, &mut cmd, info.duration)?;
        Ok(one(job, &file, format!("{} cleaned.{ext}", job.stem())))
    },
};

/// Reads a percentage typed as `80` or `80%`.
fn percent(opts: &Opts, key: &str, what: &str) -> Result<f64> {
    let value: f64 = opts.get(key).trim().trim_end_matches('%').trim().parse().map_err(|_| anyhow!("{what} needs to be a number"))?;
    if !(0. ..=400.).contains(&value) {
        bail!("{what} needs to be between 0 and 400");
    }
    Ok(value / 100.)
}

pub static REPLACE_AUDIO: BatchSpec = BatchSpec {
    verb: "Replace Audio",
    noun: "videos",
    accepts: VIDEO,
    combine: separate,
    hero: Hero::Output,
    workers: 2,
    groups: &[
        Group {
            title: "New sound",
            opts: &[
                Opt::file("sound", "File", AUDIO_OR_VIDEO),
                Opt::text("volume", "Volume %", "100", "100"),
                Opt::seg("short", "If it’s shorter", &["Loop", "Play once"], 0),
            ],
            note: "An audio file, or another video to take the sound from. If it’s longer than the video, it’s cut at the end.",
        },
        Group {
            title: "Original sound",
            opts: &[
                Opt::seg("original", "Original", &["Remove", "Keep"], 0),
                Opt::text("under", "Volume %", "25", "25").when(|o| o.get("original") == "Keep"),
            ],
            note: "Keep mixes both. The picture is copied as it is.",
        },
    ],
    run: |job| {
        let opts = job.opts;
        let sound = opts.get("sound");
        if sound.is_empty() {
            bail!("Choose the new sound first");
        }
        let info = probe(job, &job.input().safe)?;
        if info.width == 0 {
            bail!("There is no picture in this file");
        }
        if info.duration <= 0. {
            bail!("The length of this video is unknown");
        }
        let new = probe(job, Path::new(sound))?;
        if !new.has_audio {
            bail!("There is no sound in {}", format::file_name(Path::new(sound)));
        }
        let ext = match job.ext().as_str() {
            ext @ ("mp4" | "mov" | "m4v" | "webm") => ext.to_string(),
            _ => "mkv".into(),
        };
        let file = format!("out.{ext}");
        let mut cmd = ffmpeg();
        cmd.arg("-i").arg(&job.input().safe);
        if opts.get("short") == "Loop" {
            cmd.args(["-stream_loop", "-1"]);
        }
        cmd.arg("-i").arg(sound);
        const SHAPE: &str = "aresample=48000,aformat=sample_fmts=fltp:channel_layouts=stereo,apad";
        let mut graph = format!("[1:a:0]volume={},{SHAPE}", percent(opts, "volume", "Volume")?);
        if opts.get("original") == "Keep" && info.has_audio {
            graph += &format!(
                "[new];[0:a:0]volume={},{SHAPE}[old];[old][new]amix=inputs=2:duration=longest:normalize=0,alimiter=limit=0.95:level=0[a]",
                percent(opts, "under", "Original volume")?
            );
        } else {
            graph += "[a]";
        }
        cmd.args(["-filter_complex", &graph, "-map", "0:v:0", "-map", "[a]", "-c:v", "copy"]);
        cmd.args(if ext == "webm" { ["-c:a", "libopus", "-b:a", "192k"] } else { ["-c:a", "aac", "-b:a", "192k"] });
        cmd.args(["-t", &info.duration.to_string()]).arg(job.work(&file));
        encode(job, &mut cmd, info.duration)?;
        Ok(one(job, &file, format!("{} new audio.{ext}", job.stem())))
    },
};

fn from_file(opts: &Opts) -> bool {
    opts.get("from") == "Subtitle file"
}

/// Styled subtitles bring their own look.
fn plain_subs(opts: &Opts) -> bool {
    let file = opts.get("subs").to_lowercase();
    !(from_file(opts) && (file.ends_with(".ass") || file.ends_with(".ssa")))
}

/// Subtitle files come in old encodings too. The renderer only reads UTF-8.
fn read_subtitles(path: &Path) -> Result<String> {
    let bytes = std::fs::read(path).with_context(|| format!("could not read {}", format::file_name(path)))?;
    let wide = |order: fn([u8; 2]) -> u16| String::from_utf16_lossy(&bytes[2..].as_chunks().0.iter().map(|pair| order(*pair)).collect::<Vec<_>>());
    Ok(match bytes.as_slice() {
        [0xff, 0xfe, ..] => wide(u16::from_le_bytes),
        [0xfe, 0xff, ..] => wide(u16::from_be_bytes),
        _ => match String::from_utf8(bytes) {
            Ok(text) => text.trim_start_matches('\u{feff}').to_string(),
            Err(err) => err.into_bytes().iter().map(|&byte| byte as char).collect(),
        },
    })
}

pub static BURN_SUBTITLES: BatchSpec = BatchSpec {
    verb: "Burn In",
    noun: "videos",
    accepts: VIDEO,
    combine: separate,
    hero: Hero::Output,
    workers: 1,
    groups: &[
        Group {
            title: "",
            opts: &[
                Opt::seg("from", "Subtitles", &["Subtitle file", "Automatic"], 0),
                Opt::file("subs", "File", &["srt", "vtt", "ass", "ssa"]).when(from_file),
                Opt::menu("language", "Spoken language", speech::LANGUAGES, 0).when(|o| !from_file(o)),
                Opt::menu("model", "Model", speech::MODELS, 1).when(|o| !from_file(o)),
                Opt::toggle("translate", "Translate to English", false).when(|o| !from_file(o)),
                Opt::toggle("keep", "Save the subtitles too", true).when(|o| !from_file(o)),
            ],
            note: "Automatic listens to the video with Whisper on this computer. The first use of a model downloads it.",
        },
        Group {
            title: "Look",
            opts: &[
                Opt::menu("size", "Size", &["Small", "Medium", "Large", "Extra large"], 1).when(plain_subs),
                Opt::seg("position", "Position", &["Bottom", "Top"], 0).when(plain_subs),
                Opt::seg("style", "Style", &["Shadow", "Black box"], 0).when(plain_subs),
            ],
            note: "ASS files keep their own look. The text becomes part of the picture, so it can’t be turned off.",
        },
    ],
    run: |job| {
        let opts = job.opts;
        let info = probe(job, &job.input().safe)?;
        if info.width == 0 {
            bail!("There is no picture in this file");
        }
        let mut out = Vec::new();
        let subs = if from_file(opts) {
            let path = Path::new(opts.get("subs"));
            if path.as_os_str().is_empty() {
                bail!("Choose a subtitle file first");
            }
            let text = read_subtitles(path)?;
            if !text.contains("-->") && !text.contains("Dialogue:") {
                bail!("There are no subtitles in {}", format::file_name(path));
            }
            let name = format!("subs.{}", format::extension(path));
            std::fs::write(job.work(&name), text)?;
            name
        } else {
            let cues = speech::transcribe(job, &job.input().safe, opts, 0.6)?;
            std::fs::write(job.work("subs.srt"), speech::srt(&cues))?;
            if opts.on("keep") {
                std::fs::copy(job.work("subs.srt"), job.work("keep.srt"))?;
                out.extend(one(job, "keep.srt", format!("{}.srt", job.stem())));
            }
            "subs.srt".into()
        };
        let mut filter = format!("subtitles={subs}");
        if plain_subs(opts) {
            // The renderer measures in 288ths of the height. Narrow videos get smaller text so lines still fit.
            let narrow = (f64::from(info.width) / f64::from(info.height.max(1))).min(1.);
            let size = narrow
                * match opts.get("size") {
                    "Small" => 13.,
                    "Large" => 21.,
                    "Extra large" => 27.,
                    _ => 17.,
                };
            let look = if opts.get("style") == "Black box" { "BorderStyle=3,Outline=2,Shadow=0,OutlineColour=&H00000000" } else { "BorderStyle=1,Outline=0.8,Shadow=0.8" };
            // Top center is 6 in the numbering this filter uses.
            let place = if opts.get("position") == "Top" { 6 } else { 2 };
            filter += &format!(":force_style='FontName=Sans,Bold=1,Fontsize={size:.1},Alignment={place},MarginV=14,{look}'");
        }
        filter += &format!(",{EVEN}");
        let mut cmd = ffmpeg();
        // Run inside the work folder, so its path needs no escaping in the filter.
        cmd.current_dir(job.work("")).arg("-i").arg(&job.input().safe).args(STREAMS).args(["-vf", &filter]);
        cmd.args(H264).args(["-crf", "20"]).args(AAC).args(["-movflags", "+faststart"]).arg(job.work("out.mp4"));
        encode_from(job, &mut cmd, info.duration, if from_file(opts) { 0. } else { 0.6 })?;
        out.insert(0, one(job, "out.mp4", format!("{} subtitled.mp4", job.stem())).remove(0));
        Ok(out)
    },
};

// Media Info

pub struct InfoSection {
    pub title: String,
    pub icon: &'static str,
    pub rows: Vec<(String, String)>,
}

fn ffprobe(path: &Path) -> Result<Value> {
    let path = std::path::absolute(path)?;
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-show_streams", "-show_format", "-show_chapters", "-of", "json"])
        .arg(&path)
        .stdin(Stdio::null())
        .output()
        .map_err(|err| missing_program("ffprobe", err))?;
    if !out.status.success() {
        bail!("This doesn’t look like a video or audio file");
    }
    Ok(serde_json::from_slice(&out.stdout)?)
}

fn num(value: &Value) -> Option<f64> {
    value.as_f64().or_else(|| value.as_str()?.parse().ok())
}

/// The length of a file in seconds.
pub fn length(path: &Path) -> Result<f64> {
    num(&ffprobe(path)?["format"]["duration"]).filter(|d| *d > 0.).context("the length of this file is unknown")
}

/// `1:02:03.5`, the way times are typed in options.
pub fn clock(seconds: f64) -> String {
    let tenths = (seconds * 10.).round() as u64;
    let (whole, part) = (tenths / 10, tenths % 10);
    let mut out = if whole >= 3600 { format!("{}:{:02}:{:02}", whole / 3600, whole / 60 % 60, whole % 60) } else { format!("{}:{:02}", whole / 60, whole % 60) };
    if part > 0 {
        out += &format!(".{part}");
    }
    out
}

fn bitrate(bits: f64) -> String {
    if bits >= 1e6 { format!("{:.1} Mbps", bits / 1e6) } else { format!("{:.0} kbps", bits / 1e3) }
}

/// A frame rate from a fraction such as `30000/1001`.
fn frame_rate(text: &str) -> Option<String> {
    let (top, bottom) = text.split_once('/')?;
    let rate = top.parse::<f64>().ok()? / bottom.parse::<f64>().ok()?;
    if !rate.is_finite() || rate <= 0. {
        return None;
    }
    let short = format!("{rate:.3}");
    Some(format!("{} fps", short.trim_end_matches('0').trim_end_matches('.')))
}

fn shape(w: u64, h: u64) -> String {
    let (mut a, mut b) = (w, h);
    while b > 0 {
        (a, b) = (b, a % b);
    }
    let (x, y) = (w / a.max(1), h / a.max(1));
    if x > 64 || y > 64 { format!("{:.2}:1", w as f64 / h.max(1) as f64) } else { format!("{x}:{y}") }
}

pub fn media_info(path: &Path) -> Result<Vec<InfoSection>> {
    let info = ffprobe(path)?;
    let text = |value: &Value| value.as_str().filter(|s| !s.is_empty() && *s != "unknown").map(str::to_string);
    let format = &info["format"];
    let mut sections = Vec::new();

    let mut rows: Vec<(String, String)> = Vec::new();
    let mut row = |label: &str, value: Option<String>| {
        if let Some(value) = value {
            rows.push((label.into(), value));
        }
    };
    row("Length", num(&format["duration"]).map(clock));
    row("Size", path.metadata().ok().map(|meta| format::size(meta.len())));
    row("Bitrate", num(&format["bit_rate"]).map(bitrate));
    let ext = format::extension(path);
    let known = format["format_name"].as_str().is_some_and(|names| names.split(',').any(|name| name == ext));
    row("Container", if known { Some(ext.to_uppercase()) } else { text(&format["format_long_name"]) });
    row("Chapters", info["chapters"].as_array().map(Vec::len).filter(|n| *n > 0).map(|n| n.to_string()));
    sections.push(InfoSection { title: "File".into(), icon: "file", rows });

    let streams = info["streams"].as_array().cloned().unwrap_or_default();
    let counts = |kind: &str| streams.iter().filter(|s| s["codec_type"] == kind).count();
    let mut seen = std::collections::HashMap::new();
    for stream in &streams {
        let kind = stream["codec_type"].as_str().unwrap_or("");
        let cover = stream["disposition"]["attached_pic"] == 1;
        let (name, icon) = match kind {
            "video" if cover => ("Cover picture", "image"),
            "video" => ("Video", "video"),
            "audio" => ("Audio", "music"),
            "subtitle" => ("Subtitles", "file-text"),
            _ => continue,
        };
        let nth = seen.entry(name).and_modify(|n| *n += 1).or_insert(1);
        let title = if counts(kind) > 1 && !cover { format!("{name} {nth}") } else { name.into() };
        let mut rows = Vec::new();
        let mut row = |label: &str, value: Option<String>| {
            if let Some(value) = value {
                rows.push((label.to_string(), value));
            }
        };
        // Long names list every alias: "H.264 / AVC / MPEG-4 AVC / MPEG-4 part 10".
        row("Codec", text(&stream["codec_long_name"]).or_else(|| text(&stream["codec_name"])).map(|name| name.split(" / ").next().unwrap_or(&name).to_string()));
        row("Profile", text(&stream["profile"]));
        if let (Some(w), Some(h)) = (stream["width"].as_u64(), stream["height"].as_u64()) {
            row("Resolution", Some(format!("{w} × {h} ({})", shape(w, h))));
        }
        let turn = stream["side_data_list"].as_array().into_iter().flatten().find_map(|side| side["rotation"].as_f64()).filter(|deg| *deg != 0.);
        row("Rotation", turn.map(|deg| format!("{deg}°")));
        if kind == "video" && !cover {
            row("Frame rate", stream["avg_frame_rate"].as_str().and_then(frame_rate));
            row("Pixel format", text(&stream["pix_fmt"]));
            row("Color", text(&stream["color_space"]));
            row("Dynamic range", match stream["color_transfer"].as_str() {
                Some("smpte2084") => Some("HDR (PQ)".into()),
                Some("arib-std-b67") => Some("HDR (HLG)".into()),
                _ => None,
            });
            row("Frames", num(&stream["nb_frames"]).map(|n| format::thousands(n as u64)));
        }
        if kind == "audio" {
            row("Sample rate", num(&stream["sample_rate"]).map(|hz| format!("{} kHz", hz / 1000.)));
            row("Channels", stream["channels"].as_u64().map(|n| match text(&stream["channel_layout"]) {
                Some(layout) => format!("{n} ({layout})"),
                None => n.to_string(),
            }));
            row("Bit depth", num(&stream["bits_per_raw_sample"]).or_else(|| num(&stream["bits_per_sample"])).filter(|n| *n > 0.).map(|n| format!("{n} bits")));
        }
        row("Bitrate", num(&stream["bit_rate"]).map(bitrate));
        row("Language", text(&stream["tags"]["language"]).filter(|lang| lang != "und"));
        row("Title", text(&stream["tags"]["title"]));
        sections.push(InfoSection { title, icon, rows });
    }

    let rows: Vec<(String, String)> = format["tags"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(key, _)| !["major_brand", "minor_version", "compatible_brands"].contains(&key.as_str()))
        .filter_map(|(key, value)| Some((tag_name(key), text(value)?)))
        .collect();
    if !rows.is_empty() {
        sections.push(InfoSection { title: "Metadata".into(), icon: "info", rows });
    }
    Ok(sections)
}

fn tag_name(key: &str) -> String {
    let known = match key.to_lowercase().as_str() {
        "creation_time" => "Created",
        "location" | "com.apple.quicktime.location.iso6709" => "Location",
        "com.apple.quicktime.make" => "Camera maker",
        "com.apple.quicktime.model" => "Camera",
        "com.apple.quicktime.software" => "Software",
        "com.apple.quicktime.creationdate" => "Created, local time",
        "encoder" => "Written by",
        _ => "",
    };
    if !known.is_empty() {
        return known.into();
    }
    let words = key.rsplit('.').next().unwrap_or(key).replace(['_', '-'], " ");
    let mut chars = words.chars();
    chars.next().map(|first| first.to_uppercase().chain(chars.flat_map(char::to_lowercase)).collect()).unwrap_or_default()
}

/// The report as plain text, for copying and saving.
pub fn info_text(name: &str, sections: &[InfoSection]) -> String {
    let mut out = format!("{name}\n");
    for section in sections {
        out += &format!("\n{}\n", section.title);
        for (label, value) in &section.rows {
            out += &format!("  {label}: {}\n", value.replace('\n', " "));
        }
    }
    out
}

// Trim timeline

/// What a file looks or sounds like from start to end.
pub enum Strip {
    /// Frames side by side in one PNG.
    Frames(std::path::PathBuf),
    /// Loudness from 0 to 1.
    Wave(Vec<f32>),
}

const FRAMES: usize = 14;

pub fn strip(path: &Path, seconds: f64, folder: &Path) -> Result<Strip> {
    let path = std::path::absolute(path)?;
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-v", "error", "-nostdin", "-y"]).stdin(Stdio::null()).stderr(Stdio::null());
    if AUDIO.contains(&format::extension(&path).as_str()) {
        const BARS: usize = 220;
        const RATE: f64 = 4000.;
        let out = cmd.arg("-i").arg(&path).args(["-map", "0:a:0", "-ac", "1", "-ar", "4000", "-f", "s16le", "-"]).output().map_err(|err| missing_program("ffmpeg", err))?;
        let samples = out.stdout.as_chunks().0.iter().map(|pair| f32::from(i16::from_le_bytes(*pair).unsigned_abs()) / 32768.);
        let per_bar = seconds * RATE / BARS as f64;
        let mut bars = vec![0f32; BARS];
        for (i, sample) in samples.enumerate() {
            let bar = &mut bars[((i as f64 / per_bar) as usize).min(BARS - 1)];
            *bar = bar.max(sample);
        }
        let top = bars.iter().copied().fold(0.01, f32::max);
        bars.iter_mut().for_each(|bar| *bar /= top);
        return Ok(Strip::Wave(bars));
    }
    // Seeking to each frame is much faster than decoding a long video.
    let mut graph = String::new();
    for i in 0..FRAMES {
        // Each input gets a decoder of its own, and by default each of those one thread and frame buffer per core.
        cmd.args(["-threads", "2", "-ss", &format!("{:.3}", seconds * (i as f64 + 0.5) / FRAMES as f64)]).arg("-i").arg(&path);
        graph += &format!("[{i}:v:0]trim=end_frame=1,setpts=0,scale=128:96:force_original_aspect_ratio=increase,crop=128:96,setsar=1[f{i}];");
    }
    graph += &(0..FRAMES).map(|i| format!("[f{i}]")).collect::<String>();
    graph += &format!("hstack=inputs={FRAMES}");
    let file = folder.join(format!("{}.png", uuid::Uuid::new_v4()));
    cmd.args(["-filter_complex", &graph, "-frames:v", "1"]).arg(&file);
    cmd.status().map_err(|err| missing_program("ffmpeg", err))?;
    if !file.exists() {
        bail!("could not read frames");
    }
    Ok(Strip::Frames(file))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_round_trip() {
        for (seconds, text) in [(0., "0:00"), (90., "1:30"), (3723.5, "1:02:03.5"), (59.96, "1:00")] {
            assert_eq!(clock(seconds), text);
            assert!((parse_time(text).unwrap() - seconds).abs() < 0.05);
        }
        for bad in ["", "x", "-1", "1:2:3:4", "inf"] {
            assert!(parse_time(bad).is_err(), "{bad:?} should be rejected");
        }
    }
}
