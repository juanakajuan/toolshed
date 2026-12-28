//! Markdown, web pages and Word: documents that are rebuilt from one kind into another.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, LazyLock, Mutex};

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use pulldown_cmark::{CowStr, Event, Options as Extensions, Parser, Tag, TagEnd};
use regex::Regex;

use super::browser::{self, Paper, Print};
use super::docs::{self, office};
use crate::format;
use crate::jobs::{BatchSpec, Hero, Job, Output, separate};
use crate::options::{Group, Opt};

const MARKDOWN: &[&str] = &["md", "markdown", "mdown", "mkd"];

pub fn is_markdown(ext: &str) -> bool {
    MARKDOWN.contains(&ext)
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn slug(text: &str) -> String {
    text.trim().to_lowercase().chars().filter_map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { Some(c) } else if c.is_whitespace() { Some('-') } else { None }).collect()
}

/// Markdown as HTML that can do nothing but be looked at: scripts, frames, forms and styles are taken out.
/// `picture` gets the address of each image and returns the one to use, or nothing to leave it out.
fn markdown_html(markdown: &str, picture: impl Fn(&str) -> Option<String> + Send + Sync + 'static) -> String {
    let extensions = Extensions::ENABLE_TABLES
        | Extensions::ENABLE_FOOTNOTES
        | Extensions::ENABLE_STRIKETHROUGH
        | Extensions::ENABLE_TASKLISTS
        | Extensions::ENABLE_GFM
        | Extensions::ENABLE_YAML_STYLE_METADATA_BLOCKS;
    let mut events: Vec<Event> = Parser::new_ext(markdown, extensions).collect();

    // Links inside of the document lead to headings by their words.
    let mut used: HashMap<String, usize> = HashMap::new();
    let mut open = None;
    let mut words = String::new();
    let mut names = Vec::new();
    for (i, event) in events.iter_mut().enumerate() {
        match event {
            Event::Start(Tag::Heading { .. }) => {
                open = Some(i);
                words.clear();
            }
            Event::End(TagEnd::Heading(_)) => {
                let base = slug(&words);
                let count = used.entry(base.clone()).or_insert(0);
                let name = if *count == 0 { base } else { format!("{base}-{count}") };
                *count += 1;
                names.extend(open.take().map(|at| (at, name)));
            }
            Event::Text(text) | Event::Code(text) if open.is_some() => words.push_str(text),
            Event::TaskListMarker(done) => *event = Event::Text(CowStr::from(if *done { "☑ " } else { "☐ " })),
            _ => {}
        }
    }
    for (at, name) in names {
        if let Event::Start(Tag::Heading { id, .. }) = &mut events[at] {
            *id = Some(name.into());
        }
    }
    let mut html = String::new();
    pulldown_cmark::html::push_html(&mut html, events.into_iter());
    // Styles are not let through, but the alignment of table columns should be.
    for side in ["left", "center", "right"] {
        html = html.replace(&format!(" style=\"text-align: {side}\""), &format!(" align=\"{side}\""));
    }

    ammonia::Builder::default()
        .url_schemes(HashSet::from(["http", "https", "mailto", "data"]))
        .url_relative(ammonia::UrlRelative::PassThrough)
        .link_rel(None)
        .add_generic_attributes(["id", "align"])
        .add_tag_attributes("blockquote", ["class"])
        .add_tag_attributes("div", ["class"])
        .add_tag_attributes("sup", ["class"])
        .attribute_filter(move |element, attribute, value| match (element, attribute) {
            ("img", "src") => picture(value).map(Cow::Owned),
            // Only pictures may carry data.
            (_, "href" | "src" | "cite") if value.trim_start().get(..5).is_some_and(|start| start.eq_ignore_ascii_case("data:")) => None,
            _ => Some(value.into()),
        })
        .clean(&html)
        .to_string()
}

/// The file that an image in a Markdown file means, if it is a picture on this computer.
fn local_picture(address: &str, folder: &Path) -> Option<PathBuf> {
    let address = address.split(['?', '#']).next()?;
    let path = if let Ok(url) = url::Url::parse(address) {
        if url.scheme() != "file" {
            return None;
        }
        url.to_file_path().ok()?
    } else {
        // Joining keeps an absolute path as it is.
        let base = url::Url::parse("file:///").ok()?.join(&address.replace('\\', "/")).ok()?;
        let plain = base.to_file_path().ok()?;
        let relative = if address.starts_with('/') || address.starts_with("..") { None } else { plain.strip_prefix("/").ok().map(|path| folder.join(path)) };
        relative.filter(|path| path.exists()).unwrap_or_else(|| folder.join(address))
    };
    let known = ["png", "jpg", "jpeg", "gif", "webp", "svg", "avif", "bmp"];
    (path.is_file() && known.contains(&format::extension(&path).as_str())).then_some(path)
}

fn data_address(path: &Path) -> Option<String> {
    let kind = match format::extension(path).as_str() {
        "jpg" | "jpeg" => "jpeg".to_string(),
        "svg" => "svg+xml".to_string(),
        other => other.to_string(),
    };
    let bytes = std::fs::read(path).ok()?;
    Some(format!("data:image/{kind};base64,{}", base64::engine::general_purpose::STANDARD.encode(bytes)))
}

/// Reads a Markdown file into safe HTML with its pictures inside, and says what was left out.
pub fn read_markdown(job: &Job) -> Result<(String, Option<String>)> {
    let path = &job.input().path;
    let bytes = std::fs::read(path)?;
    let text = String::from_utf8_lossy(&bytes);
    let text = text.trim_start_matches('\u{feff}');
    if text.trim().is_empty() {
        bail!("This file is empty");
    }
    let folder = path.parent().unwrap_or(Path::new("/")).to_path_buf();
    let left_out = Arc::new(Mutex::new((0, 0)));
    let counts = left_out.clone();
    let html = markdown_html(text, move |address| {
        let found = local_picture(address, &folder).and_then(|path| data_address(&path));
        if found.is_none() {
            let web = ["http://", "https://", "//"].iter().any(|start| address.starts_with(start));
            let mut counts = counts.lock().unwrap();
            *if web { &mut counts.0 } else { &mut counts.1 } += 1;
        }
        found
    });
    let counts = *left_out.lock().unwrap();
    let note = match counts {
        (0, 0) => None,
        (0, n) => Some(format!("{} not found", format::count(n, "image"))),
        (n, 0) => Some(format!("{} from the web left out", format::count(n, "image"))),
        (web, n) => Some(format!("{} from the web left out, {n} not found", format::count(web, "image"))),
    };
    Ok((html, note))
}

const CLEAN_STYLE: &str = "
body { font: 10.5pt/1.55 'Inter', 'Noto Sans', 'Liberation Sans', sans-serif; color: #1d1d1f; }
h1, h2, h3, h4, h5, h6 { line-height: 1.25; margin: 1.5em 0 .5em; font-weight: 650; letter-spacing: -.01em; }
h1 { font-size: 21pt; } h2 { font-size: 15pt; } h3 { font-size: 12.5pt; } h4, h5, h6 { font-size: 10.5pt; }
a { color: #0a5fd0; text-decoration: none; }
blockquote { border-left: 2.5pt solid #d2d2d7; color: #55555a; }
th { border-bottom: 1pt solid #86868b; } td { border-bottom: .5pt solid #d8d8dc; }
pre { background: #f5f5f7; border-radius: 5pt; } code { background: #f0f0f3; }
hr { border: 0; border-top: .75pt solid #d2d2d7; }
";
const GITHUB_STYLE: &str = "
body { font: 11pt/1.5 'Noto Sans', 'Liberation Sans', Helvetica, Arial, sans-serif; color: #1f2328; }
h1, h2, h3, h4, h5, h6 { line-height: 1.25; margin: 1.5em 0 .7em; font-weight: 600; }
h1 { font-size: 2em; } h2 { font-size: 1.5em; } h3 { font-size: 1.25em; } h4, h5 { font-size: 1em; } h6 { font-size: .85em; color: #59636e; }
h1, h2 { border-bottom: .75pt solid #d1d9e0; padding-bottom: .3em; }
a { color: #0969da; }
blockquote { border-left: 3pt solid #d1d9e0; color: #59636e; }
th, td { border: .75pt solid #d1d9e0; } tr:nth-child(2n) td { background: #f6f8fa; }
pre { background: #f6f8fa; border-radius: 4.5pt; } code { background: #eff1f3; }
hr { border: 0; border-top: 3pt solid #d1d9e0; }
";
const SHARED_STYLE: &str = "
* { box-sizing: border-box; }
body { margin: 0; overflow-wrap: break-word; -webkit-print-color-adjust: exact; print-color-adjust: exact; }
body > :first-child { margin-top: 0; }
h1, h2, h3, h4, h5, h6 { break-after: avoid; }
p, ul, ol, table, pre, blockquote, dl { margin: 0 0 .85em; }
p, li { orphans: 3; widows: 3; }
ul, ol { padding-left: 1.7em; } li > ul, li > ol, li > p { margin-bottom: .3em; } li { margin: .2em 0; }
li:has(> p) { margin: .5em 0; }
img { max-width: 100%; max-height: 230mm; } figure, img { break-inside: avoid; }
th { text-align: start; } table { border-collapse: collapse; font-size: .93em; } th, td { padding: .4em .8em; vertical-align: top; } tr { break-inside: avoid; } thead { display: table-header-group; }
code, pre { font-family: 'JetBrains Mono', 'Noto Sans Mono', 'Liberation Mono', monospace; }
code { font-size: .86em; padding: .12em .35em; border-radius: 3pt; }
pre { font-size: .82em; line-height: 1.5; padding: .9em 1.1em; white-space: pre-wrap; } pre code { font-size: inherit; padding: 0; background: none; }
blockquote { margin-left: 0; padding: .1em 1em; } blockquote > :last-child { margin-bottom: .2em; }
[class^=markdown-alert]::before { display: block; font-weight: 650; margin-bottom: .2em; }
.markdown-alert-note::before { content: 'Note'; } .markdown-alert-tip::before { content: 'Tip'; } .markdown-alert-important::before { content: 'Important'; }
.markdown-alert-warning::before { content: 'Warning'; } .markdown-alert-caution::before { content: 'Caution'; }
.footnote-definition { font-size: .88em; } .footnote-definition p { display: inline; }
";

fn whole_page(title: &str, style: &str, body: &str) -> String {
    format!(
        "<!DOCTYPE html>\n<html><head><meta charset=\"utf-8\"><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; img-src data:; style-src 'unsafe-inline'\"><title>{}</title><style>{style}</style></head>\n<body>\n{body}</body></html>\n",
        escape(title)
    )
}

/// The page for Convert Documents, which people may open on its own.
pub fn markdown_page(title: &str, body: &str) -> String {
    whole_page(title, &format!("{SHARED_STYLE}{CLEAN_STYLE}@media screen {{ body {{ max-width: 46em; margin: 3em auto; padding: 0 1.5em; }} }}"), body)
}

pub static MARKDOWN_TO_PDF: BatchSpec = BatchSpec {
    verb: "Convert",
    noun: "Markdown files",
    accepts: MARKDOWN,
    combine: separate,
    hero: Hero::Output,
    workers: 2,
    groups: &[Group {
        title: "",
        opts: &[
            Opt::seg("style", "Style", &["Clean", "GitHub"], 0),
            Opt::menu("page", "Page size", &["A4", "US Letter"], 0),
            Opt::toggle("numbers", "Page numbers", true),
        ],
        note: "Images on this computer are included. Images from the web are left out, and nothing is loaded from the internet. Uses Chromium.",
    }],
    run: |job| {
        let (body, note) = read_markdown(job)?;
        let size = if job.opts.get("page") == "US Letter" { "Letter" } else { "A4" };
        let numbers = if job.opts.on("numbers") { "@bottom-center { content: counter(page); font: 8.5pt 'Inter', 'Noto Sans', sans-serif; color: #86868b; }" } else { "" };
        let look = if job.opts.get("style") == "GitHub" { GITHUB_STYLE } else { CLEAN_STYLE };
        let style = format!("@page {{ size: {size}; margin: 20mm 20mm 22mm; {numbers} }}{SHARED_STYLE}{look}");
        let page = job.work("page.html");
        std::fs::write(&page, whole_page(&job.stem(), &style, &body))?;
        let address = url::Url::from_file_path(std::path::absolute(&page)?).map_err(|()| anyhow!("bad work folder"))?;
        let out = job.work("out.pdf");
        browser::print(job, &Print { url: address.as_str(), online: false, paper: Paper::Styled, background: true }, &out)?;
        if let Some(note) = note {
            job.note(note);
        }
        Ok(vec![Output { path: out, name: format!("{}.pdf", job.stem()) }])
    },
};

/// Reads what someone typed as a web address. Only web pages are allowed, never files.
pub fn web_address(text: &str) -> Result<url::Url> {
    let text = text.trim();
    // `localhost:8000` would parse as a scheme.
    let has_scheme = text.contains("://") || ["file:", "javascript:", "data:", "about:", "mailto:", "chrome:", "view-source:"].iter().any(|start| text.to_lowercase().starts_with(start));
    // Pages on this computer or network rarely have a certificate.
    let near = text.starts_with("localhost") || text.split([':', '/']).next().is_some_and(|host| host.parse::<std::net::Ipv4Addr>().is_ok());
    let full = if has_scheme { text.to_string() } else { format!("{}://{text}", if near { "http" } else { "https" }) };
    let url = url::Url::parse(&full).map_err(|_| anyhow!("“{text}” isn’t a web address"))?;
    if !["http", "https"].contains(&url.scheme()) || url.host_str().is_none_or(str::is_empty) {
        bail!("“{text}” isn’t a web address. Only http and https work");
    }
    if text.contains(char::is_whitespace) || !(url.host_str().is_some_and(|host| host.contains('.') || host == "localhost" || host.starts_with('['))) {
        bail!("“{text}” isn’t a web address");
    }
    Ok(url)
}

/// The address in a `.url` file, or the first line of a text file.
fn saved_address(text: &str) -> Option<&str> {
    text.lines().map(str::trim).find_map(|line| line.strip_prefix("URL=")).or_else(|| text.lines().map(str::trim).find(|line| !line.is_empty() && !line.starts_with('[')))
}

pub static WEB_PAGE_TO_PDF: BatchSpec = BatchSpec {
    verb: "Save as PDF",
    noun: "saved links",
    accepts: &["url"],
    combine: separate,
    hero: Hero::Output,
    workers: 2,
    groups: &[Group {
        title: "",
        opts: &[
            Opt::seg("layout", "Layout", &["Pages", "One Long Page"], 0),
            Opt::menu("page", "Page size", &["A4", "US Letter"], 0).when(|o| o.get("layout") == "Pages"),
            Opt::toggle("background", "Background colors", true),
        ],
        note: "This goes online to open your links. Pages open in a fresh, private Chromium, so sites that need you to sign in show their sign-in page.",
    }],
    run: |job| {
        let text = std::fs::read_to_string(&job.input().safe).context("could not read this link")?;
        let url = web_address(saved_address(&text).context("There is no link in this file")?)?;
        let paper = match (job.opts.get("layout"), job.opts.get("page")) {
            ("One Long Page", _) => Paper::Long,
            (_, "US Letter") => Paper::Sheets(8.5, 11.),
            _ => Paper::Sheets(8.27, 11.69),
        };
        let out = job.work("out.pdf");
        let printed = browser::print(job, &Print { url: url.as_str(), online: true, paper, background: job.opts.on("background") }, &out)?;
        if let Some(note) = printed.note {
            job.note(note);
        }
        let title: String = printed.title.chars().map(|c| if c.is_control() || "/\\:*?\"<>|".contains(c) { ' ' } else { c }).take(90).collect();
        let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
        let title = title.trim_matches(['.', ' ']);
        let name = if title.is_empty() { url.host_str().unwrap_or("Web page") } else { title };
        Ok(vec![Output { path: out, name: format!("{name}.pdf") }])
    },
};

/// A run of text at one place on a page.
#[derive(Clone, Debug)]
struct Piece {
    left: f32,
    top: f32,
    right: f32,
    size: f32,
    /// Escaped HTML with only bold, italic and links.
    html: String,
    text: String,
    /// Whether a space comes before and after it.
    spaced: (bool, bool),
    /// Set in a typewriter font, like code.
    mono: bool,
}

#[derive(Clone, Debug)]
struct Line {
    top: f32,
    left: f32,
    right: f32,
    size: f32,
    cells: Vec<Piece>,
}

impl Line {
    fn text(&self) -> String {
        join(self.cells.iter().map(|cell| cell.text.as_str()))
    }

    fn html(&self) -> String {
        join(self.cells.iter().map(|cell| cell.html.as_str()))
    }

    fn bold(&self) -> bool {
        self.cells.iter().all(|cell| cell.html.starts_with("<b>") && cell.html.ends_with("</b>") && cell.html.matches("<b>").count() == 1)
    }
}

fn join<'a>(parts: impl Iterator<Item = &'a str>) -> String {
    parts.collect::<Vec<_>>().join(" ")
}

enum Block {
    Heading(u8, String),
    Text(String),
    /// The marker's place from the left, the number for numbered lists, and the text.
    Item(f32, Option<u32>, String),
    Code(String),
    Table(Vec<Vec<String>>),
    Image(String),
}

struct Page {
    height: f32,
    width: f32,
    pieces: Vec<Piece>,
    /// Text that runs up the side of the page.
    sideways: Vec<String>,
    /// Top, width, height and file.
    images: Vec<(f32, f32, f32, PathBuf)>,
}

fn unescape(text: &str) -> String {
    text.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#34;", "\"").replace("&#39;", "'").replace("&apos;", "'").replace("&amp;", "&")
}

/// Reads what `pdftohtml -xml` writes.
fn read_layout(xml: &str, folder: &Path) -> Vec<Page> {
    static PAGE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?s)<page number="\d+"[^>]*?height="([\d.]+)" width="([\d.]+)"[^>]*>(.*?)</page>"#).unwrap());
    static FONT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"<fontspec id="(\d+)" size="(-?[\d.]+)" family="([^"]*)""#).unwrap());
    static PART: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?s)<text top="(-?[\d.]+)" left="(-?[\d.]+)" width="(-?[\d.]+)" height="(-?[\d.]+)" font="(\d+)">(.*?)</text>|<image top="(-?[\d.]+)" left="-?[\d.]+" width="(-?[\d.]+)" height="(-?[\d.]+)" src="([^"]*)"/>"#).unwrap()
    });
    static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]*>").unwrap());
    static BOLD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)bold|black|heavy|demi|medi(?:[^u]|$)").unwrap());
    static ITALIC: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)ital|obli").unwrap());
    static MONO: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)mono|courier|consol|menlo|typewriter|cmtt").unwrap());
    let mut fonts: HashMap<String, (f32, bool, bool, bool)> = HashMap::new();
    let mut pages = Vec::new();
    for page in PAGE.captures_iter(xml) {
        let number = |i: usize| page[i].parse().unwrap_or(1f32);
        let body = &page[3];
        for font in FONT.captures_iter(body) {
            fonts.insert(font[1].to_string(), (font[2].parse().unwrap_or(12.), BOLD.is_match(&font[3]), ITALIC.is_match(&font[3]), MONO.is_match(&font[3])));
        }
        let mut out = Page { height: number(1), width: number(2), pieces: Vec::new(), sideways: Vec::new(), images: Vec::new() };
        for part in PART.captures_iter(body) {
            let number = |i: usize| part.get(i).and_then(|v| v.as_str().parse().ok()).unwrap_or(0f32);
            if let Some(image) = part.get(10) {
                let name = Path::new(image.as_str()).file_name().map(|name| folder.join(name));
                out.images.extend(name.map(|name| (number(7), number(8).abs(), number(9).abs(), name)));
                continue;
            }
            // Tags are kept in step, since a link or style can go on over several runs.
            let mut html = String::new();
            let mut at = 0;
            let inner = &part[6];
            for tag in TAG.find_iter(inner) {
                html.push_str(&inner[at..tag.start()]);
                at = tag.end();
                match tag.as_str() {
                    "<b>" | "</b>" | "<i>" | "</i>" | "</a>" => html.push_str(tag.as_str()),
                    link if link.starts_with("<a href=\"http") || link.starts_with("<a href=\"mailto:") => html.push_str(link),
                    link if link.starts_with("<a ") => html.push_str("<a>"),
                    _ => {}
                }
            }
            html.push_str(&inner[at..]);
            let text = unescape(&TAG.replace_all(inner, "")).replace('\u{a0}', " ");
            if text.trim().is_empty() {
                continue;
            }
            let (size, bold, italic, mono) = fonts.get(&part[5]).copied().unwrap_or((12., false, false, false));
            let mut html = html.replace("<a></a>", "").trim().to_string();
            if number(3) <= 0. && text.trim().chars().count() > 1 {
                out.sideways.push(html);
                continue;
            }
            if italic && !html.contains("<i>") {
                html = format!("<i>{html}</i>");
            }
            if bold && !html.contains("<b>") {
                html = format!("<b>{html}</b>");
            }
            let spaced = (text.starts_with(' '), text.ends_with(' '));
            out.pieces.push(Piece { left: number(2), top: number(1), right: number(2) + number(3), size: size.max(1.), html, text: text.trim().to_string(), spaced, mono });
        }
        pages.push(out);
    }
    pages
}

/// Puts pieces that share a baseline together. Pieces that are far apart stay cells of their own.
fn to_lines(mut pieces: Vec<Piece>) -> Vec<Line> {
    pieces.sort_by(|a, b| a.top.total_cmp(&b.top));
    let mut lines: Vec<Line> = Vec::new();
    for piece in pieces {
        let bottom = piece.top + piece.size;
        let same = lines.iter_mut().rev().take(6).find(|line| {
            let shared = bottom.min(line.top + line.size) - piece.top.max(line.top);
            shared > 0.55 * piece.size.min(line.size)
        });
        match same {
            Some(line) => {
                line.size = line.size.max(piece.size);
                line.cells.push(piece);
            }
            None => lines.push(Line { top: piece.top, left: 0., right: 0., size: piece.size, cells: vec![piece] }),
        }
    }
    for line in &mut lines {
        // One large symbol doesn't make a heading.
        line.size = line.cells.iter().max_by_key(|piece| piece.text.chars().count()).map_or(line.size, |piece| piece.size);
        line.cells.sort_by(|a, b| a.left.total_cmp(&b.left));
        let mut cells: Vec<Piece> = Vec::new();
        for piece in line.cells.drain(..) {
            match cells.last_mut() {
                Some(last) if piece.left - last.right < piece.size || list_marker(&last.text).is_some_and(|(_, rest)| rest.is_empty()) => {
                    // Raised footnote numbers and split words touch, words don't.
                    let space = if last.spaced.1 || piece.spaced.0 || piece.left - last.right > 0.12 * piece.size { " " } else { "" };
                    last.spaced.1 = piece.spaced.1;
                    last.html = format!("{}{space}{}", last.html, piece.html).replace("</b> <b>", " ").replace("</b><b>", "").replace("</i> <i>", " ").replace("</i><i>", "");
                    last.text = format!("{}{space}{}", last.text, piece.text);
                    last.right = last.right.max(piece.right);
                    last.size = last.size.max(piece.size);
                }
                _ => cells.push(piece),
            }
        }
        line.left = cells.first().map_or(0., |cell| cell.left);
        line.right = cells.iter().map(|cell| cell.right).fold(0., f32::max);
        line.cells = cells;
    }
    lines.sort_by(|a, b| a.top.total_cmp(&b.top));
    lines
}

/// Splits a page that is set in columns, so each column is read to its end. Tables stay whole,
/// because their cells don't fill a column's width.
fn columns(pieces: Vec<Piece>, depth: usize) -> Vec<Vec<Piece>> {
    let left = pieces.iter().map(|p| p.left).fold(f32::MAX, f32::min);
    let right = pieces.iter().map(|p| p.right).fold(0., f32::max);
    if depth > 3 || pieces.len() < 12 {
        return vec![pieces];
    }
    let mut size: Vec<f32> = pieces.iter().map(|p| p.size).collect();
    size.sort_by(f32::total_cmp);
    let size = size[size.len() / 2];
    // Titles and footers can go across the gap between columns, above and below them.
    let mut best: Option<(f32, usize, Vec<bool>)> = None;
    let mut x = left + (right - left) * 0.2;
    while x < left + (right - left) * 0.8 {
        let crossing: Vec<bool> = pieces.iter().map(|p| p.left < x + size * 0.35 && p.right > x - size * 0.35).collect();
        let count = crossing.iter().filter(|c| **c).count();
        if count * 5 < pieces.len() && best.as_ref().is_none_or(|(_, least, _)| count < *least) {
            best = Some((x, count, crossing));
        }
        x += size * 0.25;
    }
    let Some((x, _, crossing)) = best else { return vec![pieces] };
    let mut across: Vec<(f32, f32)> = pieces.iter().zip(&crossing).filter(|(_, c)| **c).map(|(p, _)| (p.top, p.top + p.size)).collect();
    across.sort_by(|a, b| a.0.total_cmp(&b.0));
    // Bands between the pieces that go across.
    let band = |p: &Piece| across.iter().filter(|(top, _)| *top < p.top + p.size * 0.5).count();
    let mut bands: Vec<(Vec<Piece>, Vec<Piece>, Vec<Piece>)> = (0..=across.len()).map(|_| Default::default()).collect();
    for (piece, crosses) in pieces.iter().zip(&crossing) {
        let slot = &mut bands[band(piece)];
        if *crosses { &mut slot.0 } else if piece.right <= x { &mut slot.1 } else { &mut slot.2 }.push(piece.clone());
    }
    let full = |side: &[Piece]| {
        let lines = to_lines(side.to_vec());
        let from = side.iter().map(|p| p.left).fold(f32::MAX, f32::min);
        let to = side.iter().map(|p| p.right).fold(0., f32::max);
        let mut widths: Vec<f32> = lines.iter().map(|line| line.cells.iter().map(|c| c.right - c.left).sum::<f32>() / (to - from).max(1.)).collect();
        widths.sort_by(f32::total_cmp);
        lines.len() >= 4 && to - from > size * 9. && widths[widths.len() / 2] > 0.6
    };
    // Next to a figure there is only one full column. Then its lines are not in step with the other side,
    // as they would be in a table.
    let loose = |a: &[Piece], b: &[Piece]| {
        let (a, b) = (to_lines(a.to_vec()), to_lines(b.to_vec()));
        let (long, other) = if a.len() > b.len() { (a, b) } else { (b, a) };
        let level = other.iter().filter(|line| long.iter().any(|next| (next.top + next.size - line.top - line.size).abs() < 1.6)).count();
        long.len() >= 8 && level * 5 < other.len() * 2
    };
    let split = |a: &[Piece], b: &[Piece]| (full(a) && full(b)) || ((full(a) || full(b)) && loose(a, b));
    if !bands.iter().any(|(_, a, b)| split(a, b)) {
        return vec![pieces];
    }
    let mut out: Vec<Vec<Piece>> = Vec::new();
    let mut plain: Vec<Piece> = Vec::new();
    for (whole, a, b) in bands {
        plain.extend(whole);
        if split(&a, &b) {
            if !plain.is_empty() {
                out.push(std::mem::take(&mut plain));
            }
            out.extend(columns(a, depth + 1));
            out.extend(columns(b, depth + 1));
        } else {
            plain.extend(a);
            plain.extend(b);
        }
    }
    if !plain.is_empty() {
        out.push(plain);
    }
    out
}

/// The number of a list item, nothing for a bullet, and the text after the marker.
fn list_marker(text: &str) -> Option<(Option<u32>, &str)> {
    let first = text.chars().next()?;
    if "•◦▪▫‣●○■□–—-*·∙\u{f0b7}\u{f0a7}\u{f076}\u{f0d8}".contains(first) {
        let rest = &text[first.len_utf8()..];
        return (rest.is_empty() || rest.starts_with(' ')).then(|| (None, rest.trim_start()));
    }
    let digits = text.chars().take_while(char::is_ascii_digit).count();
    if (1..=3).contains(&digits) && text[digits..].starts_with(['.', ')']) {
        let rest = &text[digits + 1..];
        return (rest.is_empty() || rest.starts_with(' ')).then(|| (text[..digits].parse().ok(), rest.trim_start()));
    }
    None
}

/// Takes the list marker off the front of HTML.
fn without_marker(html: &str) -> String {
    static MARKER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^((?:<[bi]>)*)(?:\d{1,3}[.)]|[^\w\s<])((?:</[bi]>)*)\s*").unwrap());
    static EMPTY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(?:<b></b>|<i></i>|<b><i></i></b>)\s*").unwrap());
    EMPTY.replace(&MARKER.replace(html, "$1$2"), "").trim().to_string()
}

/// Rows of cells that line up, starting with the first line.
fn table(lines: &[Line]) -> Option<(usize, Vec<Vec<String>>)> {
    let count = lines.iter().take_while(|line| line.cells.len() >= 2).count();
    // Rows can't be far apart.
    let count = (1..count).find(|i| lines[*i].top - lines[i - 1].top > lines[*i].size * 4.).unwrap_or(count);
    let mut rows = &lines[..count];
    while rows.len() >= 2 {
        let mut spans: Vec<(f32, f32)> = rows.iter().flat_map(|line| line.cells.iter().map(|c| (c.left, c.right))).collect();
        spans.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut columns: Vec<(f32, f32)> = Vec::new();
        for (from, to) in spans {
            match columns.last_mut() {
                Some(last) if from < last.1 => last.1 = last.1.max(to),
                _ => columns.push((from, to)),
            }
        }
        let place = |cell: &Piece| columns.iter().position(|(from, to)| cell.left >= *from && cell.right <= *to);
        let fits = columns.len() >= 2
            && rows.iter().all(|line| {
                let mut seen = HashSet::new();
                line.cells.iter().all(|cell| place(cell).is_some_and(|at| seen.insert(at)))
            });
        // Mostly empty cells are scattered labels, such as in a chart.
        let filled: usize = rows.iter().map(|line| line.cells.len()).sum();
        if fits && filled * 2 > rows.len() * columns.len() {
            let made = rows
                .iter()
                .map(|line| {
                    let mut row = vec![String::new(); columns.len()];
                    line.cells.iter().for_each(|cell| row[place(cell).unwrap_or(0)] = cell.html.clone());
                    row
                })
                .collect();
            return Some((rows.len(), made));
        }
        rows = &rows[..rows.len() - 1];
    }
    None
}

/// Adds a line to a paragraph, putting words split by a hyphen back together.
fn append(text: &mut String, line: &str) {
    // A style that goes on over the line break is one style.
    let mut line = line;
    for (open, close) in [("<b>", "</b>"), ("<i>", "</i>")] {
        if text.ends_with(close)
            && let Some(rest) = line.strip_prefix(open)
        {
            text.truncate(text.len() - close.len());
            line = rest;
        }
    }
    let mut end = text.chars().rev();
    if end.next() == Some('-') && end.next().is_some_and(char::is_alphabetic) && line.chars().next().is_some_and(char::is_lowercase) {
        text.pop();
    } else {
        text.push(' ');
    }
    text.push_str(line);
}

/// Works out headings, paragraphs, lists and tables from where the text is.
fn structure(lines: &[Line], body: f32, sizes: &[f32], out: &mut Vec<Block>) {
    let right = lines.iter().map(|line| line.right).fold(0., f32::max);
    let left = lines.iter().map(|line| line.left).fold(f32::MAX, f32::min);
    let mut steps: Vec<f32> = lines.windows(2).filter(|w| (w[0].size - w[1].size).abs() < 1.).map(|w| w[1].top - w[0].top).filter(|step| *step > 0.).collect();
    steps.sort_by(f32::total_cmp);
    // The usual distance between lines of one paragraph.
    let step = steps.get(steps.len() / 4).copied().unwrap_or(body * 1.3).clamp(body * 0.9, body * 2.);
    let level = |line: &Line| sizes.iter().position(|size| line.size >= size - 0.5).map(|at| (at + 1).min(4) as u8);

    let mut i = 0;
    let mut previous: Option<&Line> = None;
    while i < lines.len() {
        let line = &lines[i];
        // Code keeps its lines and indents.
        let code = lines[i..].iter().take_while(|line| line.cells.iter().all(|cell| cell.mono)).count();
        if code > 1 {
            let from = lines[i..i + code].iter().map(|line| line.left).fold(f32::MAX, f32::min);
            let rows: Vec<String> = lines[i..i + code].iter().map(|line| " ".repeat(((line.left - from) / (line.size * 0.6)).round().clamp(0., 40.) as usize) + &escape(&line.text())).collect();
            out.push(Block::Code(rows.join("\n")));
            previous = None;
            i += code;
            continue;
        }
        if let Some((count, rows)) = table(&lines[i..])
            && level(line).is_none()
        {
            out.push(Block::Table(rows));
            previous = None;
            i += count;
            continue;
        }
        let text = line.text();
        let gap = previous.map(|before: &Line| line.top - before.top);
        let close = gap.is_some_and(|gap| gap < line.size.max(previous.map_or(0., |p| p.size)) * 1.75 && gap > 0.);
        let same_size = previous.is_some_and(|before| (before.size - line.size).abs() < 1.);
        previous = Some(line);
        i += 1;

        if let Some(level) = level(line)
            && text.chars().any(char::is_alphanumeric)
        {
            match out.last_mut() {
                Some(Block::Heading(last, heading)) if *last == level && close => append(heading, &escape(&text)),
                _ => out.push(Block::Heading(level, escape(&text))),
            }
            continue;
        }
        let alone = lines.get(i).is_none_or(|next| next.top - line.top > step * 1.15 || !next.bold());
        let apart = gap.is_none_or(|gap| gap > step * 1.15);
        if line.bold() && alone && apart && text.chars().count() < 80 && !text.ends_with(['.', ',', ';', ':']) && list_marker(&text).is_none_or(|(number, _)| number.is_some()) && line.right < right - (right - left) * 0.1 {
            out.push(Block::Heading((sizes.len() + 1).min(4) as u8, escape(&text)));
            previous = None;
            continue;
        }
        if let Some((number, rest)) = list_marker(&text)
            && !rest.is_empty()
        {
            out.push(Block::Item(line.left, number, without_marker(&line.html())));
            continue;
        }
        let before = i.checked_sub(2).map(|at| &lines[at]);
        let ended = before.is_some_and(|before| before.right < right - (right - left) * 0.12 && before.text().ends_with(['.', '!', '?', ':', '”', '"']));
        let joins = close && same_size && gap.is_some_and(|gap| gap <= step * 1.3);
        match out.last_mut() {
            // Text that hangs under its marker belongs to the item.
            Some(Block::Item(marker, _, item)) if joins && line.left > *marker + 2. && line.left < *marker + body * 2.6 => append(item, &line.html()),
            Some(Block::Text(paragraph)) if joins && !ended && !text.starts_with(['☐', '☑', '☒']) && before.is_some_and(|before| line.left < before.left + body * 0.9) => append(paragraph, &line.html()),
            _ => out.push(Block::Text(line.html())),
        }
    }
}

fn to_html(blocks: &[Block]) -> String {
    let mut html = String::new();
    // Open lists, as the place of their markers and the tag that closes them.
    let mut open: Vec<(f32, &str)> = Vec::new();
    for block in blocks {
        if !matches!(block, Block::Item(..)) {
            open.drain(..).rev().for_each(|(_, tag)| html.push_str(tag));
        }
        match block {
            Block::Heading(level, text) => html.push_str(&format!("<h{level}>{text}</h{level}>\n")),
            Block::Code(text) => html.push_str(&format!("<pre>{text}</pre>\n")),
            Block::Text(text) => html.push_str(&format!("<p>{text}</p>\n")),
            Block::Image(address) => html.push_str(&format!("<p>{address}</p>\n")),
            Block::Table(rows) => {
                html.push_str("<table border=\"1\" cellspacing=\"0\" cellpadding=\"4\">\n");
                for row in rows {
                    html.push_str("<tr>");
                    row.iter().for_each(|cell| html.push_str(&format!("<td>{cell}</td>")));
                    html.push_str("</tr>\n");
                }
                html.push_str("</table>\n<p></p>\n");
            }
            Block::Item(left, number, text) => {
                while open.len() > 1 && open.last().is_some_and(|(at, _)| *left < at - 6.) {
                    html.push_str(open.pop().map_or("", |(_, tag)| tag));
                }
                let tag = if number.is_some() { "</ol>\n" } else { "</ul>\n" };
                let start = match number {
                    Some(number) => format!("<ol start=\"{number}\">\n"),
                    None => "<ul>\n".to_string(),
                };
                match open.last() {
                    Some((at, _)) if *left > at + 6. => {
                        html.push_str(&start);
                        open.push((*left, tag));
                    }
                    Some((_, last)) if *last == tag => {}
                    _ => {
                        html.push_str(open.pop().map_or("", |(_, tag)| tag));
                        html.push_str(&start);
                        open.push((*left, tag));
                    }
                }
                html.push_str(&format!("<li>{text}</li>\n"));
            }
        }
    }
    open.drain(..).rev().for_each(|(_, tag)| html.push_str(tag));
    html
}

/// Takes out page numbers and lines that repeat at the edge of many pages. Returns whether there were any.
fn drop_running_lines(pages: &mut [Page]) -> bool {
    let key = |piece: &Piece| piece.text.chars().map(|c| if c.is_ascii_digit() { '#' } else { c }).collect::<String>();
    let edge = |piece: &Piece, height: f32| piece.top < height * 0.09 || piece.top + piece.size > height * 0.91;
    let mut seen: HashMap<String, usize> = HashMap::new();
    for page in pages.iter() {
        let keys: HashSet<String> = page.pieces.iter().filter(|p| edge(p, page.height)).map(key).collect();
        keys.into_iter().for_each(|key| *seen.entry(key).or_default() += 1);
    }
    let needed = (pages.len() / 2).max(3);
    let mut any = false;
    for page in pages.iter_mut() {
        let height = page.height;
        page.pieces.retain(|piece| {
            // Nothing but a number is a page number, even in a short document.
            let needed = if key(piece).chars().all(|c| c == '#') { 2 } else { needed };
            let running = edge(piece, height) && seen.get(&key(piece)).is_some_and(|count| *count >= needed);
            any |= running;
            !running
        });
    }
    any
}

fn rebuild(mut pages: Vec<Page>, with_images: bool) -> (String, bool) {
    let dropped = drop_running_lines(&mut pages);
    // The size that most of the letters have is the body text. Clearly larger ones are headings.
    let mut letters: HashMap<i32, usize> = HashMap::new();
    for piece in pages.iter().flat_map(|page| &page.pieces) {
        *letters.entry(piece.size.round() as i32).or_default() += piece.text.chars().count();
    }
    let body = letters.iter().max_by_key(|(size, count)| (**count, **size)).map_or(12., |(size, _)| *size as f32);
    let mut sizes: Vec<f32> = letters.keys().map(|size| *size as f32).filter(|size| *size >= body * 1.12 && *size >= body + 1.5).collect();
    sizes.sort_by(|a, b| b.total_cmp(a));
    // Sizes that are nearly the same are one level.
    sizes.dedup_by(|next, kept| *kept - *next < kept.max(1.) * 0.06);
    sizes.truncate(4);

    let mut blocks: Vec<Block> = Vec::new();
    for page in pages {
        let start = blocks.len();
        let mut images: Vec<_> = page
            .images
            .into_iter()
            // A picture of the whole page is a scan or a background.
            .filter(|(_, w, h, _)| with_images && *w > 24. && *h > 24. && w * h < page.width * page.height * 0.85)
            .collect();
        images.sort_by(|a, b| b.0.total_cmp(&a.0));
        for column in columns(page.pieces, 0) {
            let lines = to_lines(column);
            let mut from = 0;
            for at in 0..=lines.len() {
                while images.last().is_some_and(|image| at == lines.len() || image.0 < lines[at].top) {
                    let Some((top, width, _, path)) = images.pop() else { break };
                    // An image further down than this column waits for the next one.
                    if at == lines.len() && lines.last().is_some_and(|line| top > line.top + page.height * 0.3) {
                        images.push((top, width, 0., path));
                        break;
                    }
                    structure(&lines[from..at], body, &sizes, &mut blocks);
                    from = at;
                    blocks.extend(picture(&path, width));
                }
            }
            structure(&lines[from..], body, &sizes, &mut blocks);
        }
        while let Some((_, width, _, path)) = images.pop() {
            blocks.extend(picture(&path, width));
        }
        blocks.extend(page.sideways.into_iter().map(Block::Text));
        // A sentence that goes on over the page break.
        if start > 0
            && let Some([Block::Text(before), Block::Text(after)]) = blocks.get_mut(start - 1..=start)
            && !before.trim_end_matches(['>', 'b', 'i', '/', '<']).ends_with(['.', '!', '?', ':'])
            && after.chars().next().is_some_and(char::is_lowercase)
        {
            let after = std::mem::take(after);
            append(before, &after);
            blocks.remove(start);
        }
    }
    (to_html(&blocks), dropped)
}

fn picture(path: &Path, width: f32) -> Option<Block> {
    // The layout is one and a half times as large as the paper's points, and HTML has 96 pixels an inch.
    Some(Block::Image(format!("<img src=\"{}\" width=\"{:.0}\">", data_address(path)?, (width / 1.5 * 96. / 72.).min(640.))))
}

pub static PDF_TO_WORD: BatchSpec = BatchSpec {
    verb: "Convert",
    noun: "PDFs",
    accepts: &["pdf"],
    combine: separate,
    hero: Hero::Output,
    workers: 1,
    groups: &[Group {
        title: "",
        opts: &[
            Opt::menu("format", "Format", &["Word (.docx)", "OpenDocument (.odt)", "Rich Text (.rtf)"], 0),
            Opt::toggle("images", "Include images", true),
        ],
        note: "Rebuilds headings, paragraphs, lists and simple tables as text you can edit. It works best for text documents. Complex layouts come through plainer. Uses LibreOffice.",
    }],
    run: |job| {
        let pages = docs::load(&job.input().safe)?.get_pages().len();
        let folder = job.work("layout");
        std::fs::create_dir(&folder)?;
        let mut cmd = Command::new("pdftohtml");
        cmd.args(["-xml", "-enc", "UTF-8", "-fontfullname", "-zoom", "1.5", "-fmt", "png", "-q"]);
        if !job.opts.on("images") {
            cmd.arg("-i");
        }
        job.exec(cmd.arg(&job.input().safe).arg(folder.join("page")))?;
        let xml = std::fs::read(folder.join("page.xml")).context("Poppler could not read this PDF")?;
        let layout = read_layout(&String::from_utf8_lossy(&xml), &folder);
        if layout.len() != pages {
            bail!("Some pages of this PDF could not be read");
        }
        let empty = layout.iter().filter(|page| page.pieces.is_empty()).count();
        if empty == pages {
            bail!("This PDF has no text in it. If it is a scan, use Make PDF Searchable first");
        }
        job.progress(0.3);
        let (html, dropped) = rebuild(layout, job.opts.on("images"));
        let page = job.work("in0.html");
        std::fs::write(&page, format!("<!DOCTYPE html>\n<html><head><meta charset=\"utf-8\"><title>{}</title></head><body>\n{html}</body></html>\n", escape(&job.stem())))?;
        let (filter, ext) = docs::word_filter(job.opts.get("format"));
        let out = office(job, &page, filter, ext, &["--infilter=HTML (StarWriter)"])?;
        let mut notes = Vec::new();
        if empty > 0 {
            notes.push(format!("{} had no text", format::count(empty, "page")));
        }
        if dropped {
            notes.push("page numbers and repeating headers left out".to_string());
        }
        let note = notes.join(", ");
        let mut letters = note.chars();
        job.note(letters.next().map(|first| first.to_uppercase().chain(letters).collect::<String>()).unwrap_or_default());
        Ok(out)
    },
};

/// Turns HTML that LibreOffice wrote into Markdown.
pub fn html_to_markdown(html: &str) -> Result<String> {
    // LibreOffice writes a <pre> or <code> per line of code, and puts the text of list items in paragraphs.
    static CODE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:</code>)?\s*</pre>\s*<pre[^>]*>\s*?(?:<code[^>]*>)?|</code>\n<code[^>]*>").unwrap());
    static ITEM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<li>\s*<p[^>]*>(.*?)</p>").unwrap());
    let html = CODE.replace_all(html, "\n");
    let html = &*ITEM.replace_all(&html, "<li>$1");
    let options = htmd::options::Options {
        bullet_list_marker: htmd::options::BulletListMarker::Dash,
        ul_bullet_spacing: 1,
        ol_number_spacing: 1,
        hr_style: htmd::options::HrStyle::Dashes,
        bare_pre_as_code_block: true,
        ..Default::default()
    };
    let markdown = htmd::HtmlToMarkdown::builder().options(options).skip_tags(vec!["head", "script", "style", "title"]).build().convert(html)?;
    let mut out = String::new();
    let mut blank = 0;
    for line in markdown.lines() {
        // Two spaces at the end are a line break, so only blank lines are cleaned.
        blank = if line.trim().is_empty() { blank + 1 } else { 0 };
        if blank < 2 {
            out.push_str(if blank == 1 { "" } else { line });
            out.push('\n');
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_cannot_run_or_load_anything() {
        let source = "# Hi\n<script>alert(1)</script>\n<img src=x onerror=alert(1)>\n\n![a](https://evil.example/x.png) [b](javascript:alert(1)) [c](file:///etc/passwd)\n<iframe src=\"https://evil.example\"></iframe><style>@import 'https://evil.example'</style><link rel=stylesheet href=https://evil.example><svg onload=alert(1)><object data=https://evil.example>";
        let html = markdown_html(source, |_| None);
        for bad in ["script", "onerror", "onload", "evil", "file:", "iframe", "import", "<svg", "<object", "<link"] {
            assert!(!html.contains(bad), "{bad} is left in {html}");
        }
        assert!(html.contains("<h1 id=\"hi\">Hi</h1>"), "{html}");
    }

    #[test]
    fn only_web_addresses() {
        for (typed, meant) in [("example.com", "https://example.com/"), (" http://a.b/c?d=e ", "http://a.b/c?d=e"), ("localhost:8000/x", "http://localhost:8000/x")] {
            assert_eq!(web_address(typed).unwrap().as_str(), meant);
        }
        for bad in ["file:///etc/passwd", "javascript:alert(1)", "ftp://a.b", "", "two words", "about:blank", "data:text/html,hi", "chrome://settings", "word"] {
            assert!(web_address(bad).is_err(), "{bad} should be rejected");
        }
    }

    #[test]
    fn list_markers() {
        assert_eq!(list_marker("• One"), Some((None, "One")));
        assert_eq!(list_marker("12. Two"), Some((Some(12), "Two")));
        assert_eq!(list_marker("2024. A year"), None);
        assert_eq!(list_marker("-5 degrees"), None);
        assert_eq!(without_marker("<b>1.</b> Go"), "Go");
        assert_eq!(without_marker("• <b>Bold</b> text"), "<b>Bold</b> text");
    }
}
