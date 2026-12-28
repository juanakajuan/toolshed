//! Speech to text with Whisper, text to speech with Piper or eSpeak NG, and downloads with yt-dlp.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;

use super::media::{AUDIO_OR_VIDEO, clock, encode_from, ffmpeg, gif_filter, one, probe};
use crate::format;
use crate::jobs::{BatchSpec, Hero, Job, Output, missing_program, separate};
use crate::options::{Group, Opt, Opts};

pub fn on_path(program: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join(program).is_file()))
}

/// Downloads a file, keeping it only if all of it arrived.
fn fetch(job: &Job, url: &str, dest: &Path, bytes: u64) -> Result<()> {
    let folder = dest.parent().context("no folder to download to")?;
    std::fs::create_dir_all(folder)?;
    let part = tempfile::Builder::new().prefix(".download-").tempfile_in(folder)?;
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while !done.load(Ordering::Relaxed) {
                let have = part.path().metadata().map_or(0, |meta| meta.len());
                job.progress(have as f32 / bytes.max(1) as f32);
                std::thread::sleep(Duration::from_millis(250));
            }
        });
        let result = job.exec(
            Command::new("curl")
                .args(["-q", "-fsSL", "--proto", "=https", "--proto-redir", "=https", "--connect-timeout", "20", "-A", "Toolshed/0.1", "-o"])
                .arg(part.path())
                .arg(url),
        );
        done.store(true, Ordering::Relaxed);
        result
    })
    .map_err(|err| if err.to_string() == "Stopped" { err } else { err.context("Could not download. Check the internet connection") })?;
    part.persist(dest)?;
    Ok(())
}

fn data_folder(name: &str) -> PathBuf {
    dirs::data_dir().unwrap_or_else(std::env::temp_dir).join("toolshed").join(name)
}

// Speech to text

pub const MODELS: &[&str] = &["Tiny (75 MB)", "Base (145 MB)", "Small (480 MB)", "Medium (1.5 GB)", "Turbo (1.6 GB)", "Large (3 GB)"];

pub const LANGUAGES: &[&str] = &[
    "Detect", "English", "Spanish", "French", "German", "Italian", "Portuguese", "Dutch", "Afrikaans", "Arabic", "Catalan", "Chinese", "Czech", "Danish", "Finnish",
    "Greek", "Hebrew", "Hindi", "Hungarian", "Indonesian", "Japanese", "Korean", "Norwegian", "Polish", "Romanian", "Russian", "Swedish", "Turkish", "Ukrainian",
    "Vietnamese",
];

pub struct Cue {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

/// Reads `00:01.500` or `00:00:01.500` as seconds.
fn stamp(text: &str) -> Option<f64> {
    text.trim().split(':').try_fold(0., |total, part| Some(total * 60. + part.parse::<f64>().ok()?))
}

/// Writes down the speech in a file. Reads the options `model`, `language` and `translate`.
/// Progress runs from 0 to `share`, so callers can do more work after it.
pub fn transcribe(job: &Job, input: &Path, opts: &Opts, share: f32) -> Result<Vec<Cue>> {
    let info = probe(job, input)?;
    if !info.has_audio {
        bail!("There is no sound in this file");
    }
    let translate = opts.on("translate");
    // The two programs name the same models differently.
    let (model, file, bytes) = match opts.get("model").split(' ').next().unwrap_or("") {
        "Tiny" => ("tiny", "ggml-tiny.bin", 77_691_713),
        "Small" => ("small", "ggml-small.bin", 487_601_967),
        "Medium" => ("medium", "ggml-medium.bin", 1_533_763_059),
        "Turbo" => ("turbo", "ggml-large-v3-turbo.bin", 1_624_555_275),
        "Large" => ("large-v3", "ggml-large-v3.bin", 3_095_033_483),
        _ => ("base", "ggml-base.bin", 147_951_465),
    };
    if translate && model == "turbo" {
        bail!("Turbo can’t translate. Choose another model");
    }
    let python = on_path("whisper");
    if !python && !on_path("whisper-cli") {
        bail!("Whisper isn’t installed. Install it with: sudo pacman -S python-openai-whisper");
    }

    let wav = job.work("speech.wav");
    job.exec(ffmpeg().arg("-i").arg(input).args(["-map", "0:a:0", "-ac", "1", "-ar", "16000", "-c:a", "pcm_s16le"]).arg(&wav))?;

    let language = opts.get("language");
    let mut cmd;
    if python {
        cmd = Command::new("whisper");
        cmd.env("PYTHONUNBUFFERED", "1").arg(&wav).args(["--model", model, "--output_format", "json", "--verbose", "True"]);
        cmd.args(["--task", if translate { "translate" } else { "transcribe" }]).arg("--output_dir").arg(job.work(""));
        if language != "Detect" {
            cmd.args(["--language", language]);
        }
    } else {
        let packaged = file.trim_start_matches("ggml-").trim_end_matches(".bin");
        let shared = PathBuf::from(format!("/usr/share/whisper.cpp-model-{packaged}/{file}"));
        let path = if shared.exists() { shared } else { data_folder("whisper").join(file) };
        if !path.exists() {
            fetch(job, &format!("https://huggingface.co/ggerganov/whisper.cpp/resolve/main/{file}"), &path, bytes)?;
        }
        cmd = Command::new("whisper-cli");
        cmd.arg("-m").arg(path).arg("-f").arg(&wav).args(["-oj", "-of"]).arg(job.work("speech"));
        cmd.args(["-l", &if language == "Detect" { "auto".into() } else { language.to_lowercase() }]);
        if translate {
            cmd.arg("-tr");
        }
    }
    job.exec_lines(&mut cmd, |line| {
        // Both print each part as it is recognized: [00:00.000 --> 00:07.500]  Text
        let end = line.strip_prefix('[').and_then(|rest| rest.split_once(" --> ")).and_then(|(_, rest)| stamp(rest.split(']').next()?));
        if let Some(end) = end
            && info.duration > 0.
        {
            job.progress((end / info.duration) as f32 * share);
        }
    })
    .map_err(|err| {
        let text = err.to_string();
        if ["URLError", "ConnectionError", "urlopen", "IncompleteRead"].iter().any(|sign| text.contains(sign)) {
            anyhow!("The model could not be downloaded. Check the internet connection")
        } else if text.contains("OutOfMemory") || text.contains("out of memory") {
            anyhow!("There isn’t enough graphics memory for this model. Choose a smaller one")
        } else {
            err
        }
    })?;

    let json = std::fs::read(job.work("speech.json")).context("Whisper made no transcript")?;
    let cues = parse_cues(&serde_json::from_str(&String::from_utf8_lossy(&json))?);
    if cues.is_empty() {
        bail!("No speech found");
    }
    Ok(cues)
}

/// Reads what either program writes: seconds in `segments`, or milliseconds in `transcription`.
fn parse_cues(json: &Value) -> Vec<Cue> {
    let list = |key: &str| json[key].as_array().cloned().unwrap_or_default();
    let cue = |start: Option<f64>, end: Option<f64>, text: &Value| {
        let text = text.as_str()?.trim().to_string();
        (!text.is_empty()).then_some(Cue { start: start?, end: end?.max(start?), text })
    };
    let mut cues: Vec<Cue> = list("segments").iter().filter_map(|s| cue(s["start"].as_f64(), s["end"].as_f64(), &s["text"])).collect();
    cues.extend(list("transcription").iter().filter_map(|s| {
        let at = |key: &str| s["offsets"][key].as_f64().map(|ms| ms / 1000.);
        cue(at("from"), at("to"), &s["text"])
    }));
    cues
}

fn subtitles(cues: &[Cue], comma: char) -> String {
    let time = |seconds: f64| {
        let ms = (seconds * 1000.).round() as u64;
        format!("{:02}:{:02}:{:02}{comma}{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000)
    };
    cues.iter().enumerate().map(|(i, cue)| format!("{}\n{} --> {}\n{}\n\n", i + 1, time(cue.start), time(cue.end), cue.text)).collect()
}

pub fn srt(cues: &[Cue]) -> String {
    subtitles(cues, ',')
}

pub static TRANSCRIBE: BatchSpec = BatchSpec {
    verb: "Transcribe",
    noun: "audio and videos",
    accepts: AUDIO_OR_VIDEO,
    combine: separate,
    hero: Hero::Output,
    workers: 1,
    groups: &[
        Group {
            title: "",
            opts: &[
                Opt::menu("language", "Spoken language", LANGUAGES, 0),
                Opt::menu("model", "Model", MODELS, 1),
                Opt::toggle("translate", "Translate to English", false),
            ],
            note: "Uses Whisper on this computer, so your recordings stay here. The first use of a model downloads it, and the bar stays at 0% until that’s done. Bigger models hear better but take longer.",
        },
        Group {
            title: "",
            opts: &[
                Opt::seg("format", "Save as", &["TXT", "SRT", "VTT"], 0),
                Opt::toggle("times", "Add times", true).when(|o| o.get("format") == "TXT"),
            ],
            note: "SRT and VTT are subtitle files.",
        },
    ],
    run: |job| {
        let cues = transcribe(job, &job.input().safe, job.opts, 1.)?;
        let format = job.opts.get("format");
        let text = match format {
            "SRT" => srt(&cues),
            "VTT" => format!("WEBVTT\n\n{}", subtitles(&cues, '.')),
            _ if job.opts.on("times") => cues.iter().map(|cue| format!("[{}] {}\n", clock(cue.start.floor()), cue.text)).collect(),
            _ => cues.iter().map(|cue| format!("{}\n", cue.text)).collect(),
        };
        std::fs::write(job.work("out"), text)?;
        Ok(one(job, "out", format!("{}.{}", job.stem(), format.to_lowercase())))
    },
};

// Text to speech

/// A Piper voice: its name in the menu, and its path among the published voices.
const VOICES: [(&str, &str); 17] = [
    ("Amy, US English", "en/en_US/amy/medium/en_US-amy-medium"),
    ("Lessac, US English", "en/en_US/lessac/medium/en_US-lessac-medium"),
    ("Ryan, US English", "en/en_US/ryan/medium/en_US-ryan-medium"),
    ("Alba, British English", "en/en_GB/alba/medium/en_GB-alba-medium"),
    ("Alan, British English", "en/en_GB/alan/medium/en_GB-alan-medium"),
    ("Davefx, Spanish", "es/es_ES/davefx/medium/es_ES-davefx-medium"),
    ("Ald, Mexican Spanish", "es/es_MX/ald/medium/es_MX-ald-medium"),
    ("Siwis, French", "fr/fr_FR/siwis/medium/fr_FR-siwis-medium"),
    ("Thorsten, German", "de/de_DE/thorsten/medium/de_DE-thorsten-medium"),
    ("Paola, Italian", "it/it_IT/paola/medium/it_IT-paola-medium"),
    ("Faber, Brazilian", "pt/pt_BR/faber/medium/pt_BR-faber-medium"),
    ("Ronnie, Dutch", "nl/nl_NL/ronnie/medium/nl_NL-ronnie-medium"),
    ("Nathalie, Flemish", "nl/nl_BE/nathalie/medium/nl_BE-nathalie-medium"),
    ("Gosia, Polish", "pl/pl_PL/gosia/medium/pl_PL-gosia-medium"),
    ("Irina, Russian", "ru/ru_RU/irina/medium/ru_RU-irina-medium"),
    ("Tetiana, Ukrainian", "uk/uk_UA/ukrainian_tts/medium/uk_UA-ukrainian_tts-medium"),
    ("Huayan, Chinese", "zh/zh_CN/huayan/medium/zh_CN-huayan-medium"),
];

const BASIC_VOICES: [(&str, &str); 18] = [
    ("English, US", "en-us"),
    ("English, British", "en-gb"),
    ("Afrikaans", "af"),
    ("Chinese", "cmn"),
    ("Czech", "cs"),
    ("Dutch", "nl"),
    ("French", "fr"),
    ("German", "de"),
    ("Greek", "el"),
    ("Hindi", "hi"),
    ("Italian", "it"),
    ("Polish", "pl"),
    ("Portuguese, Brazilian", "pt-br"),
    ("Russian", "ru"),
    ("Spanish", "es"),
    ("Swedish", "sv"),
    ("Turkish", "tr"),
    ("Ukrainian", "uk"),
];

const fn names<const N: usize>(table: &[(&'static str, &'static str); N]) -> [&'static str; N] {
    let mut out = [""; N];
    let mut i = 0;
    while i < N {
        out[i] = table[i].0;
        i += 1;
    }
    out
}

fn code(table: &[(&'static str, &'static str)], name: &str) -> &'static str {
    table.iter().find(|(known, _)| *known == name).map_or(table[0].1, |(_, code)| code)
}

/// The Piper speech program. There is also a mouse settings app called piper, which is not it.
fn piper() -> Option<&'static str> {
    if on_path("piper-tts") {
        return Some("piper-tts");
    }
    let help = Command::new("piper").arg("--help").stdin(Stdio::null()).output().ok()?;
    let text = [help.stdout, help.stderr].concat();
    String::from_utf8_lossy(&text).contains("--model").then_some("piper")
}

fn natural(opts: &Opts) -> bool {
    opts.get("engine") == "Natural"
}

/// Splits text into parts of a few thousand characters, so progress shows and stopping is quick.
/// Each paragraph becomes a line, since Piper reads line by line.
fn parts(text: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    for paragraph in text.replace("\r\n", "\n").split("\n\n") {
        let line = paragraph.split_whitespace().collect::<Vec<_>>().join(" ");
        if !line.chars().any(char::is_alphanumeric) {
            continue;
        }
        if out.last().is_some_and(|part| part.len() > 3000) {
            out.push(String::new());
        }
        let part = out.last_mut().expect("there is always a part");
        part.push_str(&line);
        part.push('\n');
    }
    out.retain(|part| !part.is_empty());
    out
}

fn speak_piper(job: &Job, parts: &[String]) -> Result<PathBuf> {
    let program = piper().context(
        "Natural voices need Piper, which isn’t installed. It’s in the AUR as piper-tts. Or choose Basic, which needs: sudo pacman -S espeak-ng",
    )?;
    let custom = Path::new(job.opts.get("custom"));
    let model = if custom.as_os_str().is_empty() {
        let voice = code(&VOICES, job.opts.get("voice"));
        let name = voice.rsplit('/').next().unwrap_or(voice);
        let model = data_folder("voices").join(format!("{name}.onnx"));
        let config = data_folder("voices").join(format!("{name}.onnx.json"));
        for (path, ext, bytes) in [(&config, "onnx.json", 5_000), (&model, "onnx", 63_000_000)] {
            if !path.exists() {
                fetch(job, &format!("https://huggingface.co/rhasspy/piper-voices/resolve/main/{voice}.{ext}"), path, bytes)?;
            }
        }
        model
    } else {
        custom.to_path_buf()
    };
    let config = PathBuf::from(format!("{}.json", model.display()));
    let mut settings: Value = serde_json::from_slice(&std::fs::read(&config).context("The voice’s .onnx.json file needs to be next to it")?)?;
    let rate = settings["audio"]["sample_rate"].as_u64().context("This voice file has no sample rate")?;
    let speed: f64 = job.opts.get("speed").trim_end_matches('x').parse()?;

    // Piper from 2023 stops at sounds written with two characters, which newer voices list but don't need.
    let simple = job.work("voice.json");
    if let Some(sounds) = settings["phoneme_id_map"].as_object_mut() {
        sounds.retain(|sound, _| sound.chars().count() == 1);
    }
    std::fs::write(&simple, serde_json::to_vec(&settings)?)?;
    let mut config = config;
    let sound = job.work("speech.raw");
    for (i, part) in parts.iter().enumerate() {
        let text = job.work("part.txt");
        std::fs::write(&text, part)?;
        // Piper reads from its input and writes sound to its output, so a shell connects them to files.
        let speak = |config: &Path| {
            job.exec(
                Command::new("sh")
                    .args(["-c", "exec \"$@\" < \"$TEXT\" >> \"$SOUND\"", "sh", program, "--output_raw", "--length_scale", &format!("{:.3}", 1. / speed), "--model"])
                    .arg(&model)
                    .arg("--config")
                    .arg(config)
                    .env("TEXT", &text)
                    .env("SOUND", &sound),
            )
        };
        match speak(&config) {
            Err(err) if err.to_string().contains("one codepoint") => {
                config = simple.clone();
                speak(&config).map(drop)
            }
            result => result.map(drop),
        }
        .map_err(|err| anyhow!(err.to_string().replacen("sh: ", "Piper: ", 1)))?;
        job.progress((i + 1) as f32 / parts.len() as f32 * 0.95);
    }
    if sound.metadata().map_or(0, |meta| meta.len()) == 0 {
        bail!("Piper made no sound from this text");
    }
    let wav = job.work("speech.wav");
    job.exec(ffmpeg().args(["-f", "s16le", "-ar", &rate.to_string(), "-ac", "1", "-i"]).arg(&sound).arg(&wav))?;
    Ok(wav)
}

fn speak_basic(job: &Job, parts: &[String]) -> Result<PathBuf> {
    let speed: f64 = job.opts.get("speed").trim_end_matches('x').parse()?;
    std::fs::write(job.work("all.txt"), parts.concat())?;
    // It cuts off paths after 200 letters, so it runs in the folder and gets short names.
    job.exec(
        Command::new("espeak-ng")
            .args(["-v", code(&BASIC_VOICES, job.opts.get("basic")), "-s", &format!("{:.0}", 170. * speed), "-f", "all.txt", "-w", "speech.wav"])
            .current_dir(job.work("")),
    )?;
    Ok(job.work("speech.wav"))
}

/// Takes plain text files. The screen turns what is typed, and documents, into those.
pub static SPEAK: BatchSpec = BatchSpec {
    verb: "Save Audio",
    noun: "text",
    accepts: &[],
    combine: separate,
    hero: Hero::Output,
    workers: 1,
    groups: &[
        Group {
            title: "",
            opts: &[
                Opt::seg("engine", "Voice type", &["Natural", "Basic"], 0),
                Opt::menu("voice", "Voice", &names(&VOICES), 0).when(|o| natural(o) && o.get("custom").is_empty()),
                Opt::file("custom", "Your own voice", &["onnx"]).when(natural),
                Opt::menu("basic", "Voice", &names(&BASIC_VOICES), 0).when(|o| !natural(o)),
                Opt::menu("speed", "Speed", &["0.5x", "0.75x", "1x", "1.25x", "1.5x", "2x"], 2),
            ],
            note: "Speech is made on this computer. Natural uses Piper, and downloads each voice (60 MB) the first time you use it. Basic uses eSpeak NG, which sounds like a robot but speaks at once.",
        },
        Group { title: "", opts: &[Opt::seg("format", "Save as", &["MP3", "M4A", "WAV"], 0)], note: "Pick the voice that matches the language of your text." },
    ],
    run: |job| {
        let text = std::fs::read_to_string(&job.input().path)?;
        let parts = parts(&text);
        if parts.is_empty() {
            bail!("There is nothing to read out");
        }
        let wav = if natural(job.opts) { speak_piper(job, &parts)? } else { speak_basic(job, &parts)? };
        let format = job.opts.get("format");
        let file = format!("out.{}", format.to_lowercase());
        let mut cmd = ffmpeg();
        cmd.arg("-i").arg(&wav);
        match format {
            "MP3" => cmd.args(["-c:a", "libmp3lame", "-q:a", "3"]),
            "M4A" => cmd.args(["-c:a", "aac", "-b:a", "128k"]),
            _ => cmd.args(["-c:a", "pcm_s16le"]),
        };
        job.exec(cmd.arg(job.work(&file)))?;
        Ok(one(job, &file, format!("{}.{}", job.stem(), format.to_lowercase())))
    },
};

pub const DOCUMENTS: &[&str] = &["txt", "md", "markdown", "pdf", "docx", "doc", "odt", "rtf", "html", "htm", "epub"];

/// The words in a document.
pub fn document_text(path: &Path) -> Result<String> {
    let path = std::path::absolute(path)?;
    let ext = format::extension(&path);
    let run = |cmd: &mut Command| -> Result<Vec<u8>> {
        let program = cmd.get_program().to_string_lossy().into_owned();
        let out = cmd.stdin(Stdio::null()).output().map_err(|err| missing_program(&program, err))?;
        if !out.status.success() {
            bail!("{} could not be read", format::file_name(&path));
        }
        Ok(out.stdout)
    };
    let text = match ext.as_str() {
        "pdf" => String::from_utf8_lossy(&run(Command::new("pdftotext").arg(&path).arg("-"))?).replace('\u{c}', "\n\n"),
        "docx" | "doc" | "odt" | "rtf" | "html" | "htm" | "epub" => {
            let folder = tempfile::tempdir()?;
            let link = folder.path().join(format!("in.{ext}"));
            std::os::unix::fs::symlink(&path, &link)?;
            let out = folder.path().join("out");
            let profile = dirs::cache_dir().unwrap_or_else(std::env::temp_dir).join("toolshed/libreoffice");
            let profile = url::Url::from_directory_path(&profile).map_err(|()| anyhow!("bad cache folder"))?;
            let mut cmd = Command::new("soffice");
            cmd.arg(format!("-env:UserInstallation={profile}")).args(["--headless", "--norestore"]);
            if ext.starts_with("htm") {
                cmd.arg("--infilter=HTML (StarWriter)");
            }
            run(cmd.args(["--convert-to", "txt:Text (encoded):UTF8", "--outdir"]).arg(&out).arg(&link))?;
            let text = std::fs::read_to_string(out.join("in.txt")).with_context(|| format!("LibreOffice could not read {}", format::file_name(&path)))?;
            // Every line of the export is a paragraph.
            text.trim_start_matches('\u{feff}').lines().map(str::trim_end).filter(|line| !line.is_empty()).collect::<Vec<_>>().join("\n\n")
        }
        _ => crate::ui::text_view::read_text(&path)?,
    };
    if text.trim().is_empty() {
        bail!(if ext == "pdf" { "This PDF has no text. If it’s a scan, use Make PDF Searchable first" } else { "This file has no text" });
    }
    Ok(text.trim().to_string())
}

// Downloads

/// Takes small files that hold one link each.
pub static DOWNLOAD: BatchSpec = BatchSpec {
    verb: "Download",
    noun: "links",
    accepts: &[],
    combine: separate,
    hero: Hero::Output,
    workers: 2,
    groups: &[
        Group {
            title: "",
            opts: &[
                Opt::seg("kind", "Save", &["Video", "GIF", "Audio only"], 0),
                Opt::menu("quality", "Quality", &["Best", "2160p", "1440p", "1080p", "720p", "480p"], 3).when(|o| o.get("kind") == "Video"),
                Opt::menu("fps", "Frame rate", &["10 fps", "15 fps", "24 fps", "30 fps"], 1).when(|o| o.get("kind") == "GIF"),
                Opt::menu("width", "Width", &["320 px", "480 px", "640 px", "800 px", "1080 px", "Original"], 1).when(|o| o.get("kind") == "GIF"),
                Opt::toggle("loop", "Loop forever", true).when(|o| o.get("kind") == "GIF"),
                Opt::seg("audio", "Format", &["M4A", "MP3"], 0).when(|o| o.get("kind") == "Audio only"),
                Opt::toggle("playlist", "Whole playlists", false),
            ],
            note: "X GIFs are saved as animated GIFs automatically. GIF turns any clip into an animated GIF. Other videos are saved as MP4; if one doesn’t come in the size you chose, you get the next smaller one.",
        },
        Group { title: "", opts: &[], note: "This goes online: yt-dlp connects to the site in each link. Only save videos you made, or have the right to save." },
    ],
    run: |job| {
        let link = std::fs::read_to_string(&job.input().path)?;
        let opts = job.opts;
        let kind = opts.get("kind");
        let mut gif = kind == "GIF";
        let folder = job.work("got");
        std::fs::create_dir(&folder)?;
        let mut cmd = Command::new("yt-dlp");
        cmd.args(["--ignore-config", "--no-update", "--newline", "--no-simulate", "--progress", "--no-mtime"]);
        cmd.args(["--print", "before_dl:META %(url)s"]);
        cmd.args(["--progress-template", "download:TS %(progress.downloaded_bytes)s %(progress.total_bytes,progress.total_bytes_estimate)s", "-o", "%(title).120B.%(ext)s"]);
        if opts.on("playlist") {
            cmd.args(["--yes-playlist", "-i"]);
        } else if is_x_link(link.trim()) {
            cmd.arg("-I1");
        } else {
            cmd.args(["--no-playlist", "-I1"]);
        }
        if kind == "Video" || kind == "GIF" {
            cmd.args(["-f", "bv*+ba/b", "--merge-output-format", "mp4", "--remux-video", "mp4"]);
        }
        if kind == "Video" {
            let size = opts.get("quality").trim_end_matches('p');
            cmd.args(["-S", &if size == "Best" { "res,ext".to_string() } else { format!("res:{size},ext") }]);
        } else if kind == "Audio only" {
            let format = opts.get("audio").to_lowercase();
            cmd.args(["-x", "-f", "ba[ext=m4a]/ba/b", "--audio-format", &format, "--audio-quality", "0"]);
        }
        cmd.arg("-P").arg(&folder);
        let ran = job.exec_lines(cmd.arg("--").arg(link.trim()), |line| {
            if let Some(url) = line.strip_prefix("META ") {
                if kind == "Video" && is_x_gif_url(url.trim()) {
                    gif = true;
                }
                return;
            }
            let Some((have, total)) = line.strip_prefix("TS ").and_then(|rest| rest.split_once(' ')) else { return };
            if let (Ok(have), Ok(total)) = (have.parse::<f32>(), total.parse::<f32>())
                && total > 0.
            {
                job.progress(have / total * if gif { 0.8 } else { 1. });
            }
        });
        let mut files: Vec<PathBuf> = std::fs::read_dir(&folder)?.flatten().map(|entry| entry.path()).collect();
        files.retain(|path| !["part", "ytdl", "temp"].contains(&format::extension(path).as_str()));
        files.sort();
        if let Err(err) = ran {
            let text = err.to_string();
            let playlist = opts.on("playlist") && text != "Stopped" && !files.is_empty();
            if !playlist {
                bail!(plain_error(&text));
            }
        }
        if files.is_empty() {
            bail!("The site gave nothing to save");
        }
        if gif {
            let total = files.len();
            let mut outputs = Vec::with_capacity(total);
            for (i, source) in files.iter().enumerate() {
                let info = probe(job, source)?;
                if info.duration <= 0. || info.width == 0 {
                    bail!("This file has no video to turn into a GIF");
                }
                let file = format!("gif-{i}.gif");
                let mut cmd = ffmpeg();
                cmd.arg("-i").arg(source).arg("-an").args(["-filter_complex", &gif_filter(opts)]);
                cmd.args(["-loop", if opts.on("loop") { "0" } else { "-1" }]).arg(job.work(&file));
                encode_from(job, &mut cmd, info.duration, 0.8 + 0.2 * i as f32 / total as f32)?;
                let name = format!("{}.gif", source.file_stem().unwrap_or_default().to_string_lossy());
                outputs.push(Output { path: job.work(&file), name });
            }
            return Ok(outputs);
        }
        Ok(files.into_iter().map(|path| Output { name: format::file_name(&path), path }).collect())
    },
};

fn is_x_link(link: &str) -> bool {
    let Ok(url) = url::Url::parse(link.trim()) else { return false };
    if !matches!(url.scheme(), "http" | "https") {
        return false;
    }
    let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    let host = host.strip_prefix("mobile.").unwrap_or(host);
    host == "x.com" || host == "twitter.com"
}

/// X keeps GIFs as short MP4s under `tweet_video`.
fn is_x_gif_url(url: &str) -> bool {
    url.contains("video.twimg.com/tweet_video/")
}

/// The useful part of what yt-dlp says: no site tag, video id, cause or bug report advice.
fn plain_error(text: &str) -> String {
    let Some(text) = text.strip_prefix("yt-dlp: ").map(|text| text.trim_start_matches("ERROR: ")) else { return text.into() };
    let text = match text.strip_prefix('[').and_then(|rest| rest.split_once("] ")) {
        Some((_, rest)) => rest.split_once(": ").map_or(rest, |(_, reason)| reason),
        None => text,
    };
    text.split("; please report").next().and_then(|text| text.split(" (caused by").next()).unwrap_or(text).to_string()
}

/// The web links in a piece of text, each once.
pub fn links(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for word in text.split_whitespace() {
        let known = url::Url::parse(word).ok().filter(|url| ["http", "https"].contains(&url.scheme()) && url.has_host());
        if let Some(url) = known.map(String::from)
            && !out.contains(&url)
        {
            out.push(url);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_transcript_formats() {
        let python = serde_json::json!({"segments": [{"start": 0.0, "end": 1.5, "text": " Hello"}, {"start": 1.5, "end": 2.0, "text": " "}]});
        let cpp = serde_json::json!({"transcription": [{"offsets": {"from": 0, "to": 1500}, "text": " Hello"}]});
        for json in [python, cpp] {
            assert_eq!(srt(&parse_cues(&json)), "1\n00:00:00,000 --> 00:00:01,500\nHello\n\n");
        }
    }

    #[test]
    fn errors_are_short() {
        let long = "yt-dlp: ERROR: [youtube] abc123: Video unavailable; please report this issue on https://github.com";
        assert_eq!(plain_error(long), "Video unavailable");
        assert_eq!(plain_error("Stopped"), "Stopped");
    }

    #[test]
    fn only_web_links() {
        assert_eq!(links("see https://a.com/x --exec=rm file:///etc/passwd https://a.com/x"), ["https://a.com/x"]);
    }

    #[test]
    fn x_links_and_gifs() {
        for link in ["https://x.com/user/status/1", "https://www.twitter.com/user/status/1", "http://mobile.x.com/user/status/1"] {
            assert!(is_x_link(link), "{link:?}");
        }
        for link in ["https://youtube.com/watch?v=1", "https://x.com.evil.com/user/status/1", "not a link"] {
            assert!(!is_x_link(link), "{link:?}");
        }
        assert!(is_x_gif_url("https://video.twimg.com/tweet_video/abc.mp4"));
        assert!(!is_x_gif_url("https://video.twimg.com/ext_tw_video/123/pu/vid/abc.mp4"));
    }
}
