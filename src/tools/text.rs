//! Text and developer tools. Each is a function from what is typed to what is shown.

use std::collections::HashMap;
use std::io::Read;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use base64::alphabet;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, SecondsFormat, TimeZone, Utc};
use rand::Rng;
use rand::seq::IndexedRandom;
use serde_json::Value;
use sha2::Digest;
use unicode_segmentation::UnicodeSegmentation;

use crate::format;
use crate::options::{Group, Opt, Opts};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Good,
    Warn,
    Info,
}

#[derive(Default)]
pub struct TextOut {
    pub text: String,
    pub badge: Option<(String, Tone)>,
    /// Parts of the input to highlight.
    pub marks: Vec<Range<usize>>,
    /// What to save when the result isn't text.
    pub bytes: Option<Vec<u8>>,
    pub json: bool,
    /// What to call the saved file, when it follows from the input.
    pub name: Option<String>,
    /// Whether a check the user asked for came out negative, such as a hash that doesn't match.
    pub failed: bool,
}

pub struct TextIn<'a> {
    pub text: &'a str,
    pub files: &'a [PathBuf],
    /// Earlier questions and answers, for tools that ask.
    pub history: &'a [(String, String)],
    pub live: &'a Live,
}

/// A run while it goes on: what to show meanwhile, and whether to stop.
#[derive(Default)]
pub struct Live {
    stopped: AtomicBool,
    shown: Mutex<(String, String)>,
}

impl Live {
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
    }

    pub fn check(&self) -> Result<()> {
        if self.stopped.load(Ordering::SeqCst) { bail!("Stopped") } else { Ok(()) }
    }

    /// `status` says what is going on. `text` is the result so far.
    pub fn show(&self, status: impl Into<String>, text: impl Into<String>) {
        *self.shown.lock().unwrap() = (status.into(), text.into());
    }

    pub fn shown(&self) -> (String, String) {
        self.shown.lock().unwrap().clone()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Files {
    /// A file's text goes into the input, as if it was pasted.
    AsText,
    /// The tool reads the file itself, so it can be big or binary.
    One,
    /// Like `One`, with any number of files in one run.
    Many,
}

pub struct TextSpec {
    /// The hint in the empty input. `None` for tools that only generate.
    pub input: Option<&'static str>,
    pub files: Files,
    /// Whether the tool has something to show before anything is typed.
    pub works_empty: bool,
    /// The button of a tool that only runs when asked, such as "Summarize".
    pub verb: Option<&'static str>,
    /// The hint of the question field, for tools that have one. The question is the "question" option.
    pub ask: Option<&'static str>,
    /// Whether what is typed is a secret, so it is never kept.
    pub private: bool,
    pub ext: fn(&Opts) -> &'static str,
    pub groups: &'static [Group],
    pub run: fn(&TextIn, &Opts) -> Result<TextOut>,
}

impl TextSpec {
    pub const BASE: Self = Self {
        input: None,
        works_empty: false,
        files: Files::AsText,
        verb: None,
        ask: None,
        private: false,
        ext: txt,
        groups: &[],
        run: |_, _| Ok(TextOut::default()),
    };
}

fn txt(_: &Opts) -> &'static str {
    "txt"
}

fn good(text: String, badge: impl Into<String>) -> Result<TextOut> {
    Ok(TextOut { text, badge: Some((badge.into(), Tone::Good)), ..Default::default() })
}

fn info(text: String, badge: impl Into<String>) -> Result<TextOut> {
    Ok(TextOut { text, badge: Some((badge.into(), Tone::Info)), ..Default::default() })
}

// JSON

fn pretty(value: &Value, indent: &str) -> Result<String> {
    if indent == "Minify" {
        return Ok(serde_json::to_string(value)?);
    }
    let unit: &[u8] = match indent {
        "4 spaces" => b"    ",
        "Tabs" => b"\t",
        _ => b"  ",
    };
    let mut out = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(unit);
    serde::Serialize::serialize(value, &mut serde_json::Serializer::with_formatter(&mut out, formatter))?;
    Ok(String::from_utf8(out)?)
}

fn sort_keys(value: Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut entries: Vec<_> = map.into_iter().map(|(k, v)| (k, sort_keys(v))).collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            Value::Object(entries.into_iter().collect())
        }
        Value::Array(items) => Value::Array(items.into_iter().map(sort_keys).collect()),
        other => other,
    }
}

fn parse_json(text: &str) -> Result<Value> {
    serde_json::from_str(text).map_err(|err| {
        let message = err.to_string();
        let reason = message.split(" at line ").next().unwrap_or(&message);
        anyhow!("Line {}, column {}: {reason}", err.line(), err.column())
    })
}

pub static JSON: TextSpec = TextSpec {
    input: Some("Paste JSON or drop a .json file"),
    ext: |_| "json",
    groups: &[Group {
        title: "",
        opts: &[
            Opt::menu("indent", "Format", &["2 spaces", "4 spaces", "Tabs", "Minify"], 0),
            Opt::toggle("sort", "Sort keys", false),
        ],
        note: "Keys keep their order unless sorted. Long numbers are kept exactly as written.",
    }],
    run: |input, opts| {
        let mut value = parse_json(input.text)?;
        if opts.on("sort") {
            value = sort_keys(value);
        }
        Ok(TextOut { json: true, ..good(pretty(&value, opts.get("indent"))?, "Valid JSON")? })
    },
    ..TextSpec::BASE
};

// Base64

/// The bytes a codec works on: a file, or what is typed.
fn small_input(input: &TextIn) -> Result<Vec<u8>> {
    match input.files.first() {
        Some(path) => {
            if path.metadata()?.len() > 20_000_000 {
                bail!("This file is larger than 20 MB");
            }
            Ok(std::fs::read(path)?)
        }
        None => Ok(input.text.as_bytes().to_vec()),
    }
}

/// Reads digits of a base that packs whole into bytes: 1 bit each for binary, 4 for hex.
fn read_digits(text: &str, radix: u32, name: &str) -> Result<Vec<u8>> {
    let per_byte = if radix == 16 { 2 } else { 8 };
    let mut digits = Vec::new();
    for word in text.split(|c: char| c.is_whitespace() || matches!(c, ':' | ',' | ';' | '-' | '_')).filter(|word| !word.is_empty()) {
        let bare = match (radix, word.get(..2)) {
            (16, Some("0x" | "0X" | "\\x")) | (2, Some("0b" | "0B")) => &word[2..],
            _ => word,
        };
        for c in bare.chars() {
            digits.push(c.to_digit(radix).with_context(|| format!("Not valid {name}: “{c}” isn’t a {name} digit"))? as u8);
        }
    }
    if digits.len() % per_byte != 0 {
        bail!("Not valid {name}: {} digits don’t make whole bytes. Each byte needs {per_byte}", digits.len());
    }
    Ok(digits.chunks(per_byte).map(|byte| byte.iter().fold(0u32, |value, digit| value * radix + u32::from(*digit)) as u8).collect())
}

fn read_base64(text: &str) -> Result<Vec<u8>> {
    let mut text: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    if text.starts_with("data:")
        && let Some((_, data)) = text.split_once(";base64,")
    {
        text = data.to_string();
    }
    let text = text.replace('-', "+").replace('_', "/");
    let engine = GeneralPurpose::new(&alphabet::STANDARD, GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent));
    engine.decode(text).map_err(|err| anyhow!("Not valid Base64: {err}"))
}

fn encoding_as_base64(o: &Opts) -> bool {
    o.get("mode") == "Encode" && o.get("as") == "Base64"
}

pub static BASE64: TextSpec = TextSpec {
    input: Some("Type or paste text, or drop a file"),
    files: Files::One,
    private: true,
    ext: |o| if o.get("mode") == "Decode" { "bin" } else { "txt" },
    groups: &[Group {
        title: "",
        opts: &[
            Opt::seg("mode", "Mode", &["Encode", "Decode"], 0),
            Opt::seg("as", "Encoding", &["Base64", "Hex", "Binary"], 0),
            Opt::toggle("url", "URL-safe", false).when(encoding_as_base64),
            Opt::menu("wrap", "Wrap lines", &["None", "64", "76"], 0).when(encoding_as_base64),
            Opt::toggle("upper", "Uppercase", false).when(|o| o.get("mode") == "Encode" && o.get("as") == "Hex"),
            Opt::toggle("spaces", "Space between bytes", true).when(|o| o.get("mode") == "Encode" && o.get("as") != "Base64"),
        ],
        note: "Decoding accepts both Base64 alphabets, with or without padding, and hex with 0x, spaces or colons. Files up to 20 MB.",
    }],
    run: |input, opts| {
        let bytes = small_input(input)?;
        if opts.get("mode") == "Encode" {
            let gap = if opts.on("spaces") { " " } else { "" };
            let text = match opts.get("as") {
                "Hex" if opts.on("upper") => bytes.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(gap),
                "Hex" => bytes.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(gap),
                "Binary" => bytes.iter().map(|b| format!("{b:08b}")).collect::<Vec<_>>().join(gap),
                _ => {
                    let engine = if opts.on("url") { &base64::prelude::BASE64_URL_SAFE_NO_PAD } else { &base64::prelude::BASE64_STANDARD as &GeneralPurpose };
                    let text = engine.encode(&bytes);
                    match opts.get("wrap").parse::<usize>() {
                        Ok(width) => text.as_bytes().chunks(width).map(|line| std::str::from_utf8(line).expect("base64 is ASCII")).collect::<Vec<_>>().join("\n"),
                        Err(_) => text,
                    }
                }
            };
            let badge = format!("{} characters", format::thousands(text.len() as u64));
            return info(text, badge);
        }
        let text = String::from_utf8_lossy(&bytes);
        let bytes = match opts.get("as") {
            "Hex" => read_digits(&text, 16, "hex")?,
            "Binary" => read_digits(&text, 2, "binary")?,
            _ => read_base64(&text)?,
        };
        let badge = format::size(bytes.len() as u64);
        match String::from_utf8(bytes) {
            Ok(text) => good(text, badge),
            Err(err) => Ok(TextOut {
                bytes: Some(err.into_bytes()),
                ..info("This decodes to a file, not text. Use Save to keep it.".into(), badge)?
            }),
        }
    },
    ..TextSpec::BASE
};

// Hashes

const HASHES: [&str; 5] = ["MD5", "SHA-1", "SHA-256", "SHA-384", "SHA-512"];

/// Every hash of what `read` hands over, in the order of [`HASHES`].
fn hashes(mut from: impl Read, live: &Live, on_read: &mut dyn FnMut(u64)) -> Result<[String; 5]> {
    let (mut md5, mut sha1) = (md5::Md5::new(), sha1::Sha1::new());
    let (mut sha256, mut sha384, mut sha512) = (sha2::Sha256::new(), sha2::Sha384::new(), sha2::Sha512::new());
    let mut buffer = vec![0; 1 << 20];
    loop {
        live.check()?;
        let n = from.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        let bytes = &buffer[..n];
        md5.update(bytes);
        sha1.update(bytes);
        sha256.update(bytes);
        sha384.update(bytes);
        sha512.update(bytes);
        on_read(n as u64);
    }
    let hex = |bytes: &[u8]| -> String { bytes.iter().map(|b| format!("{b:02x}")).collect() };
    Ok([hex(&md5.finalize()), hex(&sha1.finalize()), hex(&sha256.finalize()), hex(&sha384.finalize()), hex(&sha512.finalize())])
}

pub static HASH: TextSpec = TextSpec {
    input: Some("Type or paste text, or drop files of any size"),
    files: Files::Many,
    private: true,
    groups: &[
        Group {
            title: "",
            opts: &[Opt::menu("kind", "Show", &["All", "MD5", "SHA-1", "SHA-256", "SHA-384", "SHA-512"], 0), Opt::toggle("upper", "Uppercase", false)],
            note: "One kind for several files gives a list that sha256sum and its relatives can check.",
        },
        Group {
            title: "Compare",
            opts: &[Opt::text("expected", "Expected", "", "Paste a hash")],
            note: "Paste a hash to check it against all of them.",
        },
    ],
    run: |input, opts| {
        let mut found: Vec<(String, [String; 5])> = Vec::new();
        if input.files.is_empty() {
            found.push((String::new(), hashes(input.text.as_bytes(), input.live, &mut |_| {})?));
        }
        let total: u64 = input.files.iter().filter_map(|file| file.metadata().ok()).map(|meta| meta.len()).sum();
        let mut done = 0;
        for path in input.files {
            let name = path.to_string_lossy().into_owned();
            if path.is_dir() {
                bail!("{} is a folder. This works with files", format::file_name(path));
            }
            let file = std::fs::File::open(path).with_context(|| format!("could not open {}", format::file_name(path)))?;
            let hashed = hashes(file, input.live, &mut |n| {
                done += n;
                input.live.show(format!("{} of {}", format::size(done), format::size(total)), "");
            });
            found.push((name, hashed.with_context(|| format!("could not read {}", format::file_name(path)))?));
        }
        let show = |hash: &str| if opts.on("upper") { hash.to_uppercase() } else { hash.to_string() };
        let text = match HASHES.iter().position(|kind| *kind == opts.get("kind")) {
            Some(ix) if input.files.is_empty() => show(&found[0].1[ix]),
            Some(ix) => found.iter().map(|(name, hashes)| format!("{}  {name}", show(&hashes[ix]))).collect::<Vec<_>>().join("\n"),
            None => found
                .iter()
                .map(|(name, hashes)| {
                    let lines: Vec<String> = HASHES.iter().zip(hashes).map(|(kind, hash)| format!("{kind}\n{}", show(hash))).collect();
                    let title = if found.len() > 1 { format!("{}\n\n", format::file_name(std::path::Path::new(name))) } else { String::new() };
                    title + &lines.join("\n\n")
                })
                .collect::<Vec<_>>()
                .join("\n\n\n"),
        };
        // Accepts `sha256:…` and `hash  filename`.
        let expected = opts.get("expected").trim();
        let expected = expected.split_whitespace().next().unwrap_or("").rsplit(':').next().unwrap_or("");
        if expected.is_empty() {
            let badge = (found.len() > 1).then(|| (format::count(found.len(), "file"), Tone::Info));
            return Ok(TextOut { text, badge, ..Default::default() });
        }
        let hit = found.iter().find_map(|(name, hashes)| Some((name, hashes.iter().position(|hash| hash.eq_ignore_ascii_case(expected))?)));
        let badge = match hit {
            Some((name, ix)) if found.len() > 1 => (format!("{} matches {}", format::file_name(std::path::Path::new(name)), HASHES[ix]), Tone::Good),
            Some((_, ix)) => (format!("Matches {}", HASHES[ix]), Tone::Good),
            None => ("No match".into(), Tone::Warn),
        };
        Ok(TextOut { text, badge: Some(badge), failed: hit.is_none(), ..Default::default() })
    },
    ..TextSpec::BASE
};

// UUID

pub static UUID: TextSpec = TextSpec {
    input: Some("Paste a UUID to inspect it, or leave this empty to make new ones"),
    works_empty: true,
    groups: &[Group {
        title: "",
        opts: &[
            Opt::seg("version", "Version", &["v4", "v7"], 0),
            Opt::text("count", "How many", "5", "5"),
            Opt::toggle("upper", "Uppercase", false),
        ],
        note: "v4 is random. v7 starts with the time, so new ones sort last.",
    }],
    run: |input, opts| {
        let pasted = input.text.trim();
        if !pasted.is_empty() {
            let id = uuid::Uuid::parse_str(pasted).map_err(|_| anyhow!("That isn’t a UUID"))?;
            let mut lines = vec![format!("UUID      {id}"), format!("Version   {}", id.get_version_num()), format!("Variant   {:?}", id.get_variant())];
            if let Some(time) = id.get_timestamp() {
                let (secs, nanos) = time.to_unix();
                if let Some(time) = DateTime::from_timestamp(secs as i64, nanos) {
                    lines.push(format!("Created   {}", time.to_rfc3339_opts(SecondsFormat::Millis, true)));
                }
            }
            return good(lines.join("\n"), "Valid UUID");
        }
        let count = opts.whole("count", "How many", 1, 10_000)?;
        let ids: Vec<String> = (0..count)
            .map(|_| if opts.get("version") == "v7" { uuid::Uuid::now_v7() } else { uuid::Uuid::new_v4() })
            .map(|id| if opts.on("upper") { id.to_string().to_uppercase() } else { id.to_string() })
            .collect();
        info(ids.join("\n"), opts.get("version"))
    },
    ..TextSpec::BASE
};

// JWT

/// Whether the secret signed the token. `None` when no secret is given.
fn check_signature(header: &Value, parts: &[&str], opts: &Opts) -> Result<Option<bool>> {
    let secret = opts.get("secret");
    if secret.is_empty() {
        return Ok(None);
    }
    let key = if opts.on("base64") { read_base64(secret).context("The secret")? } else { secret.as_bytes().to_vec() };
    let signature = base64::prelude::BASE64_URL_SAFE_NO_PAD.decode(parts[2].trim_end_matches('=')).context("The signature isn’t valid Base64")?;
    let signed = format!("{}.{}", parts[0], parts[1]);
    // `verify_slice` takes the same time wherever the first difference is.
    macro_rules! verify {
        ($hash:ty) => {{
            let mut mac = <hmac::Hmac<$hash> as hmac::Mac>::new_from_slice(&key).expect("any key length works");
            hmac::Mac::update(&mut mac, signed.as_bytes());
            hmac::Mac::verify_slice(mac, &signature).is_ok()
        }};
    }
    Ok(Some(match header["alg"].as_str().unwrap_or("none") {
        "HS256" => verify!(sha2::Sha256),
        "HS384" => verify!(sha2::Sha384),
        "HS512" => verify!(sha2::Sha512),
        "none" => bail!("This token isn’t signed, so there is no signature to check"),
        other => bail!("{other} uses a public key, not a shared secret. Only HS256, HS384 and HS512 can be checked"),
    }))
}

pub static JWT: TextSpec = TextSpec {
    input: Some("Paste a JSON Web Token"),
    private: true,
    groups: &[Group {
        title: "Signature",
        opts: &[Opt::text("secret", "Secret", "", "Not checked"), Opt::toggle("base64", "Secret is Base64", false).when(|o| !o.get("secret").is_empty())],
        note: "Type the shared secret to check HS256, HS384 and HS512 tokens. Without it, don’t trust a token just because it reads well. Nothing leaves this machine.",
    }],
    run: |input, opts| {
        let token: String = input.text.trim().trim_matches(['"', '\'']).trim_start_matches("Bearer ").chars().filter(|c| !c.is_whitespace()).collect();
        let parts: Vec<&str> = token.split('.').collect();
        if parts.len() != 3 {
            bail!("A token has three parts separated by dots. This has {}", parts.len());
        }
        let decode = |part: &str, what: &str| -> Result<Value> {
            let bytes = base64::prelude::BASE64_URL_SAFE_NO_PAD.decode(part.trim_end_matches('=')).with_context(|| format!("The {what} isn’t valid Base64"))?;
            serde_json::from_slice(&bytes).with_context(|| format!("The {what} isn’t valid JSON"))
        };
        let (header, claims) = (decode(parts[0], "header")?, decode(parts[1], "payload")?);
        let time = |key: &str| claims[key].as_f64().and_then(|secs| DateTime::from_timestamp(secs as i64, 0));
        let mut text = format!("// Header\n{}\n\n// Payload\n{}", pretty(&header, "")?, pretty(&claims, "")?);
        let dates: Vec<String> = [("iat", "Issued"), ("nbf", "Valid from"), ("exp", "Expires")]
            .into_iter()
            .filter_map(|(key, label)| Some(format!("{label:<12}{} ({})", time(key)?.with_timezone(&Local).format("%Y-%m-%d %H:%M:%S %:z"), relative(time(key)?))))
            .collect();
        if !dates.is_empty() {
            text += &format!("\n\n// Dates\n{}", dates.join("\n"));
        }
        let badge = match time("exp") {
            Some(exp) if exp < Utc::now() => (format!("Expired {}", relative(exp)), Tone::Warn),
            Some(exp) => (format!("Expires {}", relative(exp)), Tone::Good),
            None => ("Never expires".into(), Tone::Info),
        };
        let (badge, failed) = match check_signature(&header, &parts, opts)? {
            Some(true) => ((format!("Signature is valid · {}", badge.0), badge.1), false),
            Some(false) => (("Signature doesn’t match".into(), Tone::Warn), true),
            None => (badge, false),
        };
        Ok(TextOut { text, badge: Some(badge), json: true, failed, ..Default::default() })
    },
    ..TextSpec::BASE
};

// Timestamps

fn relative(time: DateTime<Utc>) -> String {
    let seconds = (time - Utc::now()).num_seconds();
    let (n, unit) = match seconds.unsigned_abs() {
        s @ 0..60 => (s, "second"),
        s @ 60..3600 => (s / 60, "minute"),
        s @ 3600..86_400 => (s / 3600, "hour"),
        s @ 86_400..31_557_600 => (s / 86_400, "day"),
        s => (s / 31_557_600, "year"),
    };
    let span = format::count(n as usize, unit);
    if seconds < 0 { format!("{span} ago") } else { format!("in {span}") }
}

/// Finds a time zone by its full name, its city, or any part of its name.
fn find_zone(typed: &str) -> Result<chrono_tz::Tz> {
    let plain = |name: &str| name.to_lowercase().replace(['_', '-'], " ");
    let wanted = plain(typed.trim());
    let zones = || chrono_tz::TZ_VARIANTS.iter().map(|zone| (*zone, plain(zone.name())));
    if let Some((zone, _)) = zones().find(|(_, name)| *name == wanted) {
        return Ok(zone);
    }
    let cities: Vec<_> = zones().filter(|(_, name)| name.rsplit('/').next() == Some(&wanted)).collect();
    let found = if cities.is_empty() { zones().filter(|(_, name)| name.contains(&wanted)).collect() } else { cities };
    match &found[..] {
        [] => bail!("No time zone matches “{}”. Try a city, such as Madrid or New York", typed.trim()),
        [(zone, _)] => Ok(*zone),
        // Old names for the same place, such as US/… and America/…, sort after the current one.
        several => {
            let names: Vec<&str> = several.iter().take(6).map(|(zone, _)| zone.name()).collect();
            bail!("Which one? {}{}", names.join(", "), if several.len() > 6 { format!(" and {} more", several.len() - 6) } else { String::new() })
        }
    }
}

fn parse_moment(text: &str, unit: &str, zone: Option<chrono_tz::Tz>) -> Result<(DateTime<Utc>, String)> {
    let text = text.trim();
    if let Ok(number) = text.parse::<i128>() {
        let unit = match unit {
            "Detect" => match number.unsigned_abs() {
                0..100_000_000_000 => "Seconds",
                100_000_000_000..100_000_000_000_000 => "Milliseconds",
                100_000_000_000_000..100_000_000_000_000_000 => "Microseconds",
                _ => "Nanoseconds",
            },
            unit => unit,
        };
        let scale: i128 = match unit {
            "Seconds" => 1_000_000_000,
            "Milliseconds" => 1_000_000,
            "Microseconds" => 1000,
            _ => 1,
        };
        let time = number.checked_mul(scale).and_then(|nanos| {
            DateTime::from_timestamp(i64::try_from(nanos.div_euclid(1_000_000_000)).ok()?, nanos.rem_euclid(1_000_000_000) as u32)
        });
        return Ok((time.context("That timestamp is out of range")?, unit.to_string()));
    }
    if let Ok(time) = DateTime::parse_from_rfc3339(text).or_else(|_| DateTime::parse_from_rfc2822(text)) {
        return Ok((time.to_utc(), "Date".into()));
    }
    let naive = ["%Y-%m-%d %H:%M:%S", "%Y-%m-%dT%H:%M:%S", "%Y-%m-%d %H:%M", "%Y-%m-%dT%H:%M"]
        .iter()
        .find_map(|pattern| NaiveDateTime::parse_from_str(text, pattern).ok())
        .or_else(|| NaiveDate::parse_from_str(text, "%Y-%m-%d").ok()?.and_hms_opt(0, 0, 0));
    let local = naive
        .and_then(|naive| match zone {
            Some(zone) => zone.from_local_datetime(&naive).earliest().map(|time| time.to_utc()),
            None => Local.from_local_datetime(&naive).earliest().map(|time| time.to_utc()),
        })
        .context("Not a timestamp or a date. Try 1714564800 or 2026-05-01 12:00")?;
    Ok((local, zone.map_or("Local date".into(), |zone| format!("Date in {}", zone.name()))))
}

pub static TIMESTAMP: TextSpec = TextSpec {
    input: Some("Paste a timestamp or a date, or leave this empty for the time now"),
    works_empty: true,
    groups: &[Group {
        title: "",
        opts: &[
            Opt::menu("unit", "Unit", &["Detect", "Seconds", "Milliseconds", "Microseconds", "Nanoseconds"], 0),
            Opt::text("zone", "Time zone", "", "Local"),
        ],
        note: "Type a city or a full name, such as Tokyo or America/New_York. Dates without a time zone are read as being in this one.",
    }],
    run: |input, opts| {
        let zone = if opts.get("zone").trim().is_empty() { None } else { Some(find_zone(opts.get("zone"))?) };
        let (time, kind) = if input.text.trim().is_empty() { (Utc::now(), "Now".into()) } else { parse_moment(input.text, opts.get("unit"), zone)? };
        let here = time.with_timezone(&Local);
        let local = zone.map_or_else(|| here.fixed_offset(), |zone| time.with_timezone(&zone).fixed_offset());
        const LONG: &str = "%A, %-d %B %Y, %H:%M:%S";
        let there = zone.map(|zone| format!("{:<11}{} {}\n", "Zone", time.with_timezone(&zone).format(&format!("{LONG} %Z")), zone.name()));
        let rows = [
            ("Local", here.format(LONG).to_string()),
            ("ISO 8601", local.to_rfc3339_opts(SecondsFormat::AutoSi, false)),
            ("UTC", time.to_rfc3339_opts(SecondsFormat::AutoSi, true)),
            ("RFC 2822", local.to_rfc2822()),
            ("Seconds", time.timestamp().to_string()),
            ("Millis", time.timestamp_millis().to_string()),
            ("Micros", time.timestamp_micros().to_string()),
            ("Relative", relative(time)),
            ("Week", local.format("%G-W%V, day %j").to_string()),
        ];
        info(there.unwrap_or_default() + &rows.map(|(label, value)| format!("{label:<11}{value}")).join("\n"), kind)
    },
    ..TextSpec::BASE
};

// Links

fn is_tracker(key: &str) -> bool {
    const EXACT: &[&str] = &[
        "fbclid", "gclid", "gclsrc", "dclid", "gbraid", "wbraid", "msclkid", "yclid", "twclid", "ttclid", "li_fat_id", "igshid", "igsh",
        "mc_cid", "mc_eid", "_hsenc", "_hsmi", "mkt_tok", "vero_id", "oly_enc_id", "oly_anon_id", "wickedid", "s_cid", "srsltid", "ref_src",
        "ref_url", "_openstat", "rb_clickid", "ml_subscriber", "ml_subscriber_hash", "si", "epik", "pk_campaign", "pk_kwd",
    ];
    let key = key.to_ascii_lowercase();
    key.starts_with("utm_") || key.starts_with("mtm_") || key.starts_with("hsa_") || EXACT.contains(&key.as_str())
}

fn clean_link(link: &str, removed: &mut usize) -> String {
    let Ok(mut url) = url::Url::parse(link) else { return link.to_string() };
    let host = url.host_str().unwrap_or("").trim_start_matches("www.").to_string();
    let wrapped = match (host.as_str(), url.path()) {
        (h, "/url") if h.starts_with("google.") => &["q", "url"][..],
        ("l.facebook.com" | "lm.facebook.com" | "l.instagram.com", _) => &["u"],
        ("youtube.com", "/redirect") => &["q"],
        ("out.reddit.com", _) => &["url"],
        _ => &[],
    };
    let target = wrapped.iter().find_map(|key| url.query_pairs().find(|(k, v)| k == key && v.starts_with("http")).map(|(_, v)| v.into_owned()));
    if let Some(target) = target {
        *removed += 1;
        return clean_link(&target, removed);
    }
    // Works on the raw pairs so the parameters that stay keep their exact spelling.
    let query = url.query().unwrap_or("").to_string();
    let kept: Vec<&str> = query.split('&').filter(|pair| !is_tracker(pair.split('=').next().unwrap_or(""))).collect();
    let dropped = query.split('&').count() - kept.len();
    if dropped == 0 {
        return link.to_string();
    }
    *removed += dropped;
    url.set_query(if kept.is_empty() { None } else { Some(kept.join("&")) }.as_deref());
    url.to_string()
}

pub static CLEAN_LINKS: TextSpec = TextSpec {
    input: Some("Paste one or more links, or text with links in it"),
    groups: &[Group { title: "", opts: &[], note: "Removes trackers like utm_source and fbclid, and opens up Google, Facebook, YouTube and Reddit redirects. Nothing is looked up online." }],
    run: |input, _| {
        let links = regex::Regex::new(r#"https?://[^\s<>"']+"#)?;
        let mut removed = 0;
        let text = links.replace_all(input.text, |found: &regex::Captures| clean_link(&found[0], &mut removed)).into_owned();
        if removed == 0 { info(text, "Nothing to remove") } else { good(text, format!("{removed} removed")) }
    },
    ..TextSpec::BASE
};

// CSV and JSON

fn plain(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// Rows with the column names first.
fn read_table(text: &str, opts: &Opts) -> Result<Vec<Vec<String>>> {
    if text.trim_start().starts_with(['[', '{']) {
        let items = match parse_json(text)? {
            Value::Array(items) => items,
            object => vec![object],
        };
        let mut columns: Vec<String> = Vec::new();
        let mut index = HashMap::new();
        for item in &items {
            let object = item.as_object().context("The JSON needs to be a list of objects")?;
            for key in object.keys() {
                if !index.contains_key(key) {
                    index.insert(key.clone(), columns.len());
                    columns.push(key.clone());
                }
            }
        }
        let rows = items.iter().map(|item| columns.iter().map(|key| plain(&item[key])).collect()).collect::<Vec<_>>();
        return Ok(std::iter::once(columns).chain(rows).collect());
    }
    let first = text.lines().next().unwrap_or("");
    let delimiter = match opts.get("delimiter") {
        "Comma" => b',',
        "Semicolon" => b';',
        "Tab" => b'\t',
        _ => *b",;\t".iter().max_by_key(|d| (first.bytes().filter(|b| b == *d).count(), **d == b',')).expect("not empty"),
    };
    let mut reader = csv::ReaderBuilder::new().has_headers(false).delimiter(delimiter).from_reader(text.trim_start_matches('\u{feff}').as_bytes());
    let mut rows = reader
        .records()
        .map(|record| Ok(record?.iter().map(str::to_string).collect()))
        .collect::<Result<Vec<Vec<String>>, csv::Error>>()
        .map_err(|err| match err.kind() {
            csv::ErrorKind::UnequalLengths { pos: Some(pos), expected_len, len } => {
                anyhow!("Line {} has {len} fields. The first line has {expected_len}", pos.line())
            }
            _ => anyhow!(err),
        })?;
    if !opts.on("header") {
        let width = rows.first().map_or(0, Vec::len);
        rows.insert(0, (1..=width).map(|n| format!("column{n}")).collect());
    }
    Ok(rows)
}

pub static CSV_JSON: TextSpec = TextSpec {
    input: Some("Paste CSV or JSON, or drop a file"),
    ext: |o| match o.get("to") {
        "CSV" => "csv",
        "Markdown" => "md",
        _ => "json",
    },
    groups: &[
        Group { title: "", opts: &[Opt::seg("to", "To", &["JSON", "CSV", "Markdown"], 0)], note: "" },
        Group {
            title: "CSV input",
            opts: &[
                Opt::menu("delimiter", "Delimiter", &["Auto", "Comma", "Semicolon", "Tab"], 0),
                Opt::toggle("header", "First row has names", true),
                Opt::toggle("types", "Detect numbers", true),
            ],
            note: "Numbers, true and false become real JSON values. Codes like 007 stay text.",
        },
    ],
    run: |input, opts| {
        let rows = read_table(input.text, opts)?;
        let (columns, rows) = rows.split_first().context("There is nothing to convert")?;
        let badge = format!("{} × {}", format::count(rows.len(), "row"), format::count(columns.len(), "column"));
        let text = match opts.get("to") {
            "CSV" => {
                let mut writer = csv::Writer::from_writer(Vec::new());
                writer.write_record(columns)?;
                for row in rows {
                    writer.write_record(row)?;
                }
                String::from_utf8(writer.into_inner()?)?
            }
            "Markdown" => {
                let line = |cells: &[String]| {
                    format!("| {} |", cells.iter().map(|c| c.replace('|', "\\|").replace('\n', "<br>")).collect::<Vec<_>>().join(" | "))
                };
                let mut lines = vec![line(columns), format!("|{}", " --- |".repeat(columns.len()))];
                lines.extend(rows.iter().map(|row| line(row)));
                lines.join("\n")
            }
            _ => {
                let typed = |cell: &str| -> Value {
                    let looks_typed = matches!(cell, "true" | "false") || cell.starts_with(|c: char| c.is_ascii_digit() || c == '-');
                    match serde_json::from_str(cell) {
                        Ok(value @ (Value::Number(_) | Value::Bool(_))) if opts.on("types") && looks_typed => value,
                        _ => Value::String(cell.to_string()),
                    }
                };
                let items: Vec<Value> = rows
                    .iter()
                    .map(|row| Value::Object(columns.iter().cloned().zip(row.iter().map(|cell| typed(cell))).collect()))
                    .collect();
                return Ok(TextOut { json: true, ..good(pretty(&Value::Array(items), "")?, badge)? });
            }
        };
        good(text, badge)
    },
    ..TextSpec::BASE
};

// Regular expressions

pub static REGEX: TextSpec = TextSpec {
    input: Some("Paste the text to search"),
    groups: &[
        Group {
            title: "",
            opts: &[
                Opt::text("pattern", "Pattern", "", r"(\d{4})-(\d{2})"),
                Opt::toggle("case", "Ignore case", false),
                Opt::toggle("lines", "^ and $ match lines", true),
                Opt::toggle("dot", "Dot matches new lines", false),
            ],
            note: "Uses Rust syntax, which has no look-around or back-references.",
        },
        Group { title: "", opts: &[Opt::toggle("swap", "Replace", false), Opt::text("with", "With", "", "$1").when(|o| o.on("swap"))], note: "" },
    ],
    run: |input, opts| {
        let pattern = opts.get("pattern");
        if pattern.is_empty() {
            return info("Type a pattern in the options.".into(), "No pattern");
        }
        let regex = regex::RegexBuilder::new(pattern)
            .case_insensitive(opts.on("case"))
            .multi_line(opts.on("lines"))
            .dot_matches_new_line(opts.on("dot"))
            .build()
            .map_err(|err| anyhow!("{}", err.to_string().lines().last().unwrap_or("Not a valid pattern").trim_start_matches("error: ")))?;
        let mut marks = Vec::new();
        let mut listing = String::new();
        for (n, found) in regex.captures_iter(input.text).enumerate() {
            let whole = found.get(0).expect("group 0 is the match");
            marks.push(whole.range());
            if n < 1000 {
                listing += &format!("Match {}  “{}”\n", n + 1, whole.as_str());
                for (i, name) in regex.capture_names().enumerate().skip(1) {
                    let label = name.map_or_else(|| format!("${i}"), |name| format!("${name}"));
                    listing += &format!("   {label}  {}\n", found.get(i).map_or("not matched", |group| group.as_str()));
                }
            }
        }
        let tone = if marks.is_empty() { Tone::Warn } else { Tone::Good };
        let badge = Some((format!("{} match{}", marks.len(), if marks.len() == 1 { "" } else { "es" }), tone));
        let text = if opts.on("swap") { regex.replace_all(input.text, opts.get("with")).into_owned() } else { listing };
        Ok(TextOut { text, badge, marks, ..Default::default() })
    },
    ..TextSpec::BASE
};

// Unicode

fn odd_character(c: char) -> Option<&'static str> {
    Some(match c {
        '\u{200b}'..='\u{200f}' | '\u{2060}'..='\u{2064}' | '\u{feff}' | '\u{ad}' | '\u{180e}' => "hidden",
        '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => "changes text direction",
        '\u{e0000}'..='\u{e007f}' => "hidden tag",
        '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{202f}' | '\u{205f}' | '\u{3000}' => "odd space",
        'а' | 'е' | 'о' | 'р' | 'с' | 'у' | 'х' | 'і' | 'ј' | 'ѕ' | 'А' | 'В' | 'Е' | 'К' | 'М' | 'Н' | 'О' | 'Р' | 'С' | 'Т' | 'Х' => "looks like a Latin letter",
        'ο' | 'ν' | 'Α' | 'Β' | 'Ε' | 'Ζ' | 'Η' | 'Ι' | 'Κ' | 'Μ' | 'Ν' | 'Ο' | 'Ρ' | 'Τ' | 'Υ' | 'Χ' => "looks like a Latin letter",
        '\u{ff01}'..='\u{ff5e}' => "full-width",
        c if c.is_control() && !matches!(c, '\n' | '\t') => "control character",
        _ => return None,
    })
}

pub static UNICODE: TextSpec = TextSpec {
    input: Some("Type or paste text to see every character"),
    groups: &[Group {
        title: "",
        opts: &[Opt::toggle("odd", "Only show odd characters", false)],
        note: "Odd means hidden, a strange space, or a letter that looks like another one.",
    }],
    run: |input, opts| {
        const LIMIT: usize = 5000;
        let mut marks = Vec::new();
        let mut lines = Vec::new();
        for (at, c) in input.text.char_indices() {
            let odd = odd_character(c);
            if odd.is_some() {
                marks.push(at..at + c.len_utf8());
            }
            if lines.len() < LIMIT && (odd.is_some() || !opts.on("odd")) {
                let name = unicode_names2::name(c).map(|n| n.to_string()).unwrap_or_else(|| match c {
                    '\n' => "NEW LINE".into(),
                    '\t' => "TAB".into(),
                    _ => "UNNAMED".into(),
                });
                let shown = if c.is_control() || odd.is_some_and(|why| why.contains("hidden") || why.contains("direction")) { '·' } else { c };
                let flag = odd.map(|why| format!("   ⚠ {why}")).unwrap_or_default();
                lines.push(format!("{shown}  U+{:04X}  {name}{flag}", c as u32));
            }
        }
        let badge = if marks.is_empty() { ("Nothing odd".to_string(), Tone::Good) } else { (format!("{} odd", marks.len()), Tone::Warn) };
        Ok(TextOut { text: lines.join("\n"), badge: Some(badge), marks, ..Default::default() })
    },
    ..TextSpec::BASE
};

// Placeholder text

const LOREM: &str = "lorem ipsum dolor sit amet consectetur adipiscing elit sed do eiusmod tempor incididunt ut labore et dolore magna aliqua enim ad minim veniam quis nostrud exercitation ullamco laboris nisi aliquip ex ea commodo consequat duis aute irure in reprehenderit voluptate velit esse cillum eu fugiat nulla pariatur excepteur sint occaecat cupidatat non proident sunt culpa qui officia deserunt mollit anim id est laborum";

fn sentence(words: &[&str], opening: bool) -> String {
    let mut rng = rand::rng();
    let length = rng.random_range(7..16);
    let mut picked: Vec<String> = if opening {
        words[..8].iter().map(|w| w.to_string()).collect()
    } else {
        (0..length).map(|_| words.choose(&mut rng).expect("not empty").to_string()).collect()
    };
    if !opening && length > 10 {
        picked[length / 2].push(',');
    }
    let first = picked[0].remove(0).to_uppercase().to_string();
    picked[0].insert_str(0, &first);
    picked.join(" ") + "."
}

/// Dresses a paragraph up: one with a heading, one with bold words, a list, then a quote.
fn markdown_block(i: usize, paragraph: &str) -> String {
    let words: Vec<&str> = paragraph.split(' ').collect();
    match i % 4 {
        _ if words.len() < 9 => paragraph.to_string(),
        0 => {
            let title = words[1..4].join(" ").replace([',', '.'], "");
            format!("## {}\n\n{paragraph}", capitalize(&title))
        }
        1 => format!("{} **{}** {}", words[..3].join(" "), words[3..6].join(" "), words[6..].join(" ")),
        2 => paragraph.split_inclusive('.').map(|sentence| format!("- {}", sentence.trim())).collect::<Vec<_>>().join("\n"),
        _ => format!("> {paragraph}"),
    }
}

pub static LOREM_IPSUM: TextSpec = TextSpec {
    works_empty: true,
    ext: |o| match o.get("format") {
        "HTML" => "html",
        "Markdown" => "md",
        _ => "txt",
    },
    groups: &[Group {
        title: "",
        opts: &[
            Opt::seg("unit", "Unit", &["Paragraphs", "Sentences", "Words"], 0),
            Opt::text("count", "How many", "3", "3"),
            Opt::seg("format", "Format", &["Plain", "HTML", "Markdown"], 0),
            Opt::toggle("start", "Start with “Lorem ipsum”", true),
        ],
        note: "Markdown adds headings, a list, a quote and some bold text between the paragraphs.",
    }],
    run: |_, opts| {
        let words: Vec<&str> = LOREM.split(' ').collect();
        let count = opts.whole("count", "How many", 1, 5000)? as usize;
        let start = opts.on("start");
        let mut rng = rand::rng();
        let paragraphs: Vec<String> = match opts.get("unit") {
            "Words" => vec![(0..count).map(|i| if start && i < 8 { words[i] } else { words.choose(&mut rng).expect("not empty") }).collect::<Vec<_>>().join(" ")],
            "Sentences" => vec![(0..count).map(|i| sentence(&words, start && i == 0)).collect::<Vec<_>>().join(" ")],
            _ => (0..count)
                .map(|p| (0..rng.random_range(4..7)).map(|i| sentence(&words, start && p == 0 && i == 0)).collect::<Vec<_>>().join(" "))
                .collect(),
        };
        let total: usize = paragraphs.iter().map(|p| p.split(' ').count()).sum();
        let text = match opts.get("format") {
            "HTML" => paragraphs.iter().map(|p| format!("<p>{p}</p>")).collect::<Vec<_>>().join("\n"),
            "Markdown" if opts.get("unit") == "Paragraphs" => paragraphs.iter().enumerate().map(|(i, p)| markdown_block(i, p)).collect::<Vec<_>>().join("\n\n"),
            _ => paragraphs.join("\n\n"),
        };
        info(text, format::count(total, "word"))
    },
    ..TextSpec::BASE
};

// Passwords

pub static PASSWORD: TextSpec = TextSpec {
    works_empty: true,
    private: true,
    groups: &[
        Group { title: "", opts: &[Opt::seg("kind", "Type", &["Password", "Passphrase"], 0), Opt::text("count", "How many", "5", "5")], note: "" },
        Group {
            title: "",
            opts: &[
                Opt::text("length", "Length", "20", "20").when(|o| o.get("kind") == "Password"),
                Opt::toggle("upper", "A–Z", true).when(|o| o.get("kind") == "Password"),
                Opt::toggle("lower", "a–z", true).when(|o| o.get("kind") == "Password"),
                Opt::toggle("digits", "0–9", true).when(|o| o.get("kind") == "Password"),
                Opt::toggle("symbols", "Symbols", true).when(|o| o.get("kind") == "Password"),
                Opt::text("words", "Words", "5", "5").when(|o| o.get("kind") == "Passphrase"),
                Opt::text("separator", "Separator", "-", "None").when(|o| o.get("kind") == "Passphrase"),
                Opt::toggle("capital", "Capitalize", false).when(|o| o.get("kind") == "Passphrase"),
            ],
            note: "Made with the system’s secure random source. Nothing is saved.",
        },
    ],
    run: |_, opts| {
        let count = opts.whole("count", "How many", 1, 50)?;
        let mut rng = rand::rng();
        let (made, bits): (Vec<String>, f64) = if opts.get("kind") == "Passphrase" {
            let list: Vec<&str> = crate::assets::WORDS.lines().collect();
            let words = opts.whole("words", "Words", 3, 12)?;
            let mut one = || {
                (0..words)
                    .map(|_| {
                        let word = *list.choose(&mut rng).expect("not empty");
                        if opts.on("capital") { capitalize(word) } else { word.to_string() }
                    })
                    .collect::<Vec<_>>()
                    .join(opts.get("separator"))
            };
            ((0..count).map(|_| one()).collect(), f64::from(words) * (list.len() as f64).log2())
        } else {
            let length = opts.whole("length", "Length", 8, 128)? as usize;
            let sets: Vec<&[u8]> = [
                ("upper", &b"ABCDEFGHIJKLMNOPQRSTUVWXYZ"[..]),
                ("lower", b"abcdefghijklmnopqrstuvwxyz"),
                ("digits", b"0123456789"),
                ("symbols", b"!@#$%^&*()-_=+[]{};:,.?/"),
            ]
            .into_iter()
            .filter(|(key, _)| opts.on(key))
            .map(|(_, set)| set)
            .collect();
            if sets.is_empty() {
                bail!("Turn on at least one kind of character");
            }
            let all = sets.concat();
            // Drawing again until every kind appears keeps each accepted password equally likely.
            let mut one = || loop {
                let picked: Vec<u8> = (0..length).map(|_| *all.choose(&mut rng).expect("not empty")).collect();
                if sets.iter().all(|set| picked.iter().any(|c| set.contains(c))) {
                    break String::from_utf8(picked).expect("characters are ASCII");
                }
            };
            ((0..count).map(|_| one()).collect(), length as f64 * (all.len() as f64).log2())
        };
        let (label, tone) = match bits as u32 {
            0..50 => ("Weak", Tone::Warn),
            50..75 => ("Good", Tone::Info),
            _ => ("Strong", Tone::Good),
        };
        Ok(TextOut { text: made.join("\n"), badge: Some((format!("{label} · {bits:.0} bits"), tone)), ..Default::default() })
    },
    ..TextSpec::BASE
};

// Case

#[derive(Clone, Copy)]
pub enum Case {
    Upper,
    Lower,
    Title,
    Sentence,
    Camel,
    Pascal,
    Snake,
    Kebab,
    Constant,
}

fn capitalize(word: &str) -> String {
    let mut chars = word.chars();
    chars.next().map(|first| first.to_uppercase().collect::<String>() + chars.as_str()).unwrap_or_default()
}

/// Splits on anything that isn't a letter or digit, and where lowercase meets uppercase.
fn words(text: &str) -> Vec<String> {
    let mut words = vec![String::new()];
    let mut last_lower = false;
    for c in text.chars() {
        if !c.is_alphanumeric() {
            words.push(String::new());
        } else {
            if c.is_uppercase() && last_lower {
                words.push(String::new());
            }
            words.last_mut().expect("never empty").extend(c.to_lowercase());
        }
        last_lower = c.is_lowercase() || c.is_numeric();
    }
    words.retain(|word| !word.is_empty());
    words
}

pub fn convert_case(line: &str, case: Case) -> String {
    let capitals = |text: &str| -> String { text.split_word_bounds().map(|word| capitalize(&word.to_lowercase())).collect() };
    match case {
        Case::Upper => line.to_uppercase(),
        Case::Lower => line.to_lowercase(),
        Case::Title => capitals(line),
        Case::Sentence => {
            let mut start = true;
            line.to_lowercase()
                .chars()
                .flat_map(|c| {
                    let up = start && c.is_alphabetic();
                    start = matches!(c, '.' | '!' | '?') || (start && !c.is_alphanumeric());
                    if up { c.to_uppercase().collect::<Vec<_>>() } else { vec![c] }
                })
                .collect()
        }
        Case::Camel => words(line).iter().enumerate().map(|(i, w)| if i == 0 { w.clone() } else { capitalize(w) }).collect(),
        Case::Pascal => words(line).iter().map(|w| capitalize(w)).collect(),
        Case::Snake => words(line).join("_"),
        Case::Kebab => words(line).join("-"),
        Case::Constant => words(line).join("_").to_uppercase(),
    }
}

pub static CASE_CONVERTER: TextSpec = TextSpec {
    input: Some("Type or paste text"),
    groups: &[Group {
        title: "",
        opts: &[Opt::menu(
            "case",
            "Case",
            &["UPPERCASE", "lowercase", "Title Case", "Sentence case", "camelCase", "PascalCase", "snake_case", "kebab-case", "CONSTANT_CASE"],
            2,
        )],
        note: "Each line is converted on its own.",
    }],
    run: |input, opts| {
        let case = match opts.get("case") {
            "UPPERCASE" => Case::Upper,
            "lowercase" => Case::Lower,
            "Sentence case" => Case::Sentence,
            "camelCase" => Case::Camel,
            "PascalCase" => Case::Pascal,
            "snake_case" => Case::Snake,
            "kebab-case" => Case::Kebab,
            "CONSTANT_CASE" => Case::Constant,
            _ => Case::Title,
        };
        let text = input.text.split('\n').map(|line| convert_case(line, case)).collect::<Vec<_>>().join("\n");
        info(text, opts.get("case"))
    },
    ..TextSpec::BASE
};

// Word counts

pub struct Counts {
    pub words: usize,
    pub rows: Vec<(&'static str, String)>,
    pub common: Vec<(String, usize)>,
}

pub fn count_words(text: &str) -> Counts {
    const COMMON: &[&str] = &[
        "the", "and", "a", "an", "of", "to", "in", "is", "it", "for", "on", "that", "this", "with", "as", "are", "was", "be", "by", "or", "at", "from",
        "but", "not", "have", "has", "had", "you", "i", "we", "they", "he", "she", "its", "if", "so", "do", "can", "will", "your", "my", "our", "their",
    ];
    let words: Vec<String> = text.unicode_words().map(str::to_lowercase).collect();
    let mut tally: HashMap<&str, usize> = HashMap::new();
    for word in &words {
        *tally.entry(word).or_default() += 1;
    }
    let mut common: Vec<(String, usize)> =
        tally.iter().filter(|(word, n)| **n > 1 && !COMMON.contains(word)).map(|(word, n)| (word.to_string(), *n)).collect();
    common.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    common.truncate(8);
    let letters: usize = words.iter().map(|word| word.chars().count()).sum();
    let average = if words.is_empty() { 0. } else { letters as f64 / words.len() as f64 };
    let seconds = words.len() * 60 / 238;
    let number = |n: usize| format::thousands(n as u64);
    let rows = vec![
        ("Characters", number(text.graphemes(true).count())),
        ("Characters without spaces", number(text.graphemes(true).filter(|g| !g.trim().is_empty()).count())),
        ("Sentences", number(text.unicode_sentences().filter(|s| s.unicode_words().next().is_some()).count())),
        ("Paragraphs", number(text.split("\n\n").filter(|p| !p.trim().is_empty()).count())),
        ("Lines", number(text.lines().count())),
        ("Unique words", number(tally.len())),
        ("Average word length", format!("{average:.1}")),
        ("Reading time", if seconds < 60 { format!("{seconds} sec") } else { format!("{} min {} sec", seconds / 60, seconds % 60) }),
    ];
    Counts { words: words.len(), rows, common }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(spec: &TextSpec, text: &str, set: &[(&'static str, &str)]) -> Result<TextOut> {
        let mut opts = Opts::defaults(spec.groups);
        for (key, value) in set {
            opts.set(key, *value);
        }
        (spec.run)(&TextIn { text, files: &[], history: &[], live: &Live::default() }, &opts)
    }

    #[test]
    fn json_keeps_order_and_exact_numbers() {
        let out = run(&JSON, r#"{"b":12345678901234567890123,"a":1.10}"#, &[("indent", "Minify")]).unwrap();
        assert_eq!(out.text, r#"{"b":12345678901234567890123,"a":1.10}"#);
        assert!(run(&JSON, "{\n \"a\": }", &[]).err().unwrap().to_string().starts_with("Line 2, column 7"));
    }

    #[test]
    fn links_lose_only_trackers() {
        let out = run(&CLEAN_LINKS, "see https://shop.com/i?id=4%20x&utm_source=ig&fbclid=Iw#top ok", &[]).unwrap();
        assert_eq!(out.text, "see https://shop.com/i?id=4%20x#top ok");
        let out = run(&CLEAN_LINKS, "https://www.google.com/url?q=https%3A%2F%2Fa.com%2F%3Futm_id%3D1&sa=D", &[]).unwrap();
        assert_eq!(out.text, "https://a.com/");
    }

    #[test]
    fn csv_types() {
        let out = run(&CSV_JSON, "zip;n;ok\n007;1.50;true\n", &[]).unwrap();
        let value: Value = serde_json::from_str(&out.text).unwrap();
        assert_eq!(value.to_string(), r#"[{"zip":"007","n":1.50,"ok":true}]"#);
    }

    #[test]
    fn base64_round_trip() {
        let encoded = run(&BASE64, "héllo??>", &[("url", "true")]).unwrap().text;
        assert_eq!(run(&BASE64, &encoded, &[("mode", "Decode")]).unwrap().text, "héllo??>");
    }

    #[test]
    fn hex_and_binary_round_trip() {
        assert_eq!(run(&BASE64, "hé", &[("as", "Hex")]).unwrap().text, "68 c3 a9");
        assert_eq!(run(&BASE64, "0x68:C3 a9", &[("mode", "Decode"), ("as", "Hex")]).unwrap().text, "hé");
        assert_eq!(run(&BASE64, "0110100001101001", &[("mode", "Decode"), ("as", "Binary")]).unwrap().text, "hi");
        assert!(run(&BASE64, "68c", &[("mode", "Decode"), ("as", "Hex")]).is_err());
    }

    #[test]
    fn jwt_signatures() {
        // The example token from jwt.io.
        let token = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkpvaG4gRG9lIiwiaWF0IjoxNTE2MjM5MDIyfQ.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c";
        assert!(!run(&JWT, token, &[("secret", "your-256-bit-secret")]).unwrap().failed);
        assert!(run(&JWT, token, &[("secret", "your-256-bit-secreT")]).unwrap().failed);
        let unsigned = "eyJhbGciOiJub25lIn0.e30.";
        assert!(run(&JWT, unsigned, &[("secret", "x")]).is_err());
    }

    #[test]
    fn zones_by_city() {
        assert_eq!(find_zone("madrid").unwrap().name(), "Europe/Madrid");
        assert_eq!(find_zone("new york").unwrap().name(), "America/New_York");
        assert!(find_zone("indiana").err().unwrap().to_string().starts_with("Which one?"));
    }

    #[test]
    fn timestamps_detect_units() {
        for text in ["1714564800", "1714564800000", "2024-05-01T12:00:00Z"] {
            assert_eq!(parse_moment(text, "Detect", None).unwrap().0.timestamp(), 1_714_564_800, "{text}");
        }
    }
}
