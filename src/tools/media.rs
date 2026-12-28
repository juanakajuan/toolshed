//! Video and audio tools, all built on ffmpeg.

use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::jobs::{BatchSpec, Hero, Job, Output, combined, separate};
use crate::options::{Group, Opt, Opts};

const VIDEO: &[&str] = &["mp4", "mov", "m4v", "mkv", "webm", "avi", "wmv", "flv", "mpg", "mpeg", "ts", "m2ts", "3gp", "ogv"];
const AUDIO: &[&str] = &["mp3", "m4a", "aac", "wav", "flac", "ogg", "opus", "wma", "aiff", "aif", "m4b"];
const AUDIO_OR_VIDEO: &[&str] = &[
    "mp3", "m4a", "aac", "wav", "flac", "ogg", "opus", "wma", "aiff", "aif", "m4b", "mp4", "mov", "m4v", "mkv", "webm", "avi",
];

struct Probe {
    duration: f64,
    width: u32,
    height: u32,
    fps: String,
    has_audio: bool,
}

fn probe(job: &Job, path: &Path) -> Result<Probe> {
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

fn ffmpeg() -> Command {
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-hide_banner", "-nostdin", "-v", "error", "-y", "-progress", "pipe:1", "-nostats"]);
    cmd
}

/// Runs ffmpeg and reports progress against the expected length of the result.
fn encode(job: &Job, cmd: &mut Command, seconds: f64) -> Result<()> {
    job.exec_lines(cmd, |line| {
        if let Some(us) = line.strip_prefix("out_time_us=").and_then(|v| v.parse::<f64>().ok())
            && seconds > 0.
        {
            job.progress((us / 1e6 / seconds) as f32);
        }
    })
}

fn one(job: &Job, file: &str, name: String) -> Vec<Output> {
    vec![Output { path: job.work(file), name }]
}

/// Reads `90`, `1:30` or `1:02:03.5` as seconds.
fn parse_time(text: &str) -> Result<f64> {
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
                bail!("{} has no picture", crate::format::file_name(&input.path));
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
            Opt::menu("format", "Format", &["PNG", "JPEG", "WebP"], 0),
        ],
        note: "Frames keep the size of the video.",
    }],
    run: |job| {
        let info = probe(job, &job.input().safe)?;
        let opts = job.opts;
        let ext = super::image_ext(opts.get("format"));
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
        super::numbered(job, "frame-", &ext)
    },
};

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
        let fps = opts.get("fps").trim_end_matches(" fps");
        let scale = match opts.get("width").strip_suffix(" px") {
            Some(width) => format!("scale='min({width},iw)':-1:flags=lanczos,"),
            None => String::new(),
        };
        let mut cmd = ffmpeg();
        cmd.args(["-ss", &start.to_string(), "-to", &end.to_string()]).arg("-i").arg(&job.input().safe);
        cmd.args([
            "-filter_complex",
            &format!("[0:v:0]fps={fps},{scale}split[a][b];[a]palettegen=stats_mode=diff[p];[b][p]paletteuse=dither=bayer:bayer_scale=4"),
        ]);
        cmd.args(["-loop", if opts.on("loop") { "0" } else { "-1" }]).arg(job.work("out.gif"));
        encode(job, &mut cmd, end - start)?;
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
