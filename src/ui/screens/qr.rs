use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context as _, Result, bail};
use base64::Engine;
use gpui::{
    AnyElement, Bounds, ClipboardEntry, ClipboardItem, Context, Div, Entity, ExternalPaths, FontWeight, Image, ImageFormat, IntoElement, SharedString, Task, Window, canvas, div, fill, point,
    prelude::*, px, size,
};
use qrcode::{Color, EcLevel, QrCode};

use crate::catalog::Tool;
use crate::format;
use crate::jobs::missing_program;
use crate::options::{Group, Opt, Opts};
use crate::theme::{MONO, Theme, theme};
use crate::tools::images::IMAGES;
use crate::tools::system::wifi_qr;
use crate::ui::home::tool_page;
use crate::ui::options_panel::OptionsPanel;
use crate::ui::widgets::{GAP, button, card, copy, figure, heading, pick_paths, pill, save_result, segments, small, soft_card, toast, toast_error};

static OPTIONS: &[Group] = &[
    Group {
        title: "",
        opts: &[
            Opt::seg("type", "Type", &["Link", "Text", "Wi-Fi"], 0),
            Opt::text("link", "Link", "", "example.com").when(|o| o.get("type") == "Link"),
            Opt::text("text", "Text", "", "Anything").when(|o| o.get("type") == "Text"),
            Opt::text("ssid", "Network", "", "Name").when(|o| o.get("type") == "Wi-Fi"),
            Opt::text("password", "Password", "", "None").when(|o| o.get("type") == "Wi-Fi"),
        ],
        note: "Links without https:// get it added, so phones open them in the browser.",
    },
    Group {
        title: "Style",
        opts: &[
            Opt::menu("level", "Error correction", &["Low (7%)", "Medium (15%)", "High (25%)", "Highest (30%)"], 1),
            Opt::text("dark", "Foreground", "#000000", "#000000"),
            Opt::text("light", "Background", "#FFFFFF", "#FFFFFF"),
            Opt::menu("size", "Size", &["512 px", "1024 px", "2048 px", "4096 px"], 1),
        ],
        note: "Higher correction still scans when part of the code is covered. Keep the foreground darker than the background.",
    },
];

/// Clear space around a code, in modules. Scanners need it.
const QUIET: usize = 4;

const TABS: [&str; 2] = ["Create", "Read"];

struct Found {
    kind: String,
    text: String,
}

pub struct QrView {
    tool: &'static Tool,
    options: Entity<OptionsPanel>,
    tab: &'static str,
    /// The picture that was read, and the codes in it.
    from: Option<SharedString>,
    found: Result<Vec<Found>, SharedString>,
    reading: bool,
    work: Task<()>,
}

/// The codes in zbarimg's XML. Texts sit in CDATA, or in base64 when they hold control characters.
/// Gives nothing when a text isn't UTF-8.
fn parse_codes(xml: &str) -> Option<Vec<Found>> {
    let mut found = Vec::new();
    for symbol in xml.split("<symbol ").skip(1) {
        let kind = symbol.split_once("type='").and_then(|(_, rest)| rest.split_once('\'')).map_or("Code", |(kind, _)| kind);
        let Some((head, body)) = symbol.split_once("<data").and_then(|(_, rest)| rest.split_once('>')) else { continue };
        let Some((_, body)) = body.split_once("<![CDATA[") else { continue };
        // A text with "]]>" in it is split over two sections.
        let text = body.split("</data>").next().unwrap_or_default().trim_end().trim_end_matches("]]>").replace("]]]]><![CDATA[>", "]]>");
        let text = if head.contains("base64") {
            let packed: String = text.split_whitespace().collect();
            String::from_utf8(base64::engine::general_purpose::STANDARD.decode(packed).ok()?).ok()?
        } else {
            text
        };
        found.push(Found { kind: kind.replace("-Code", " code"), text });
    }
    Some(found)
}

/// Reads every QR code and barcode in a picture.
fn read_codes(path: &Path) -> Result<Vec<Found>> {
    // ImageMagick, which zbarimg opens pictures with, reads meaning into some file names.
    let folder = tempfile::tempdir()?;
    let link = folder.path().join(format!("picture.{}", format::extension(path)));
    std::os::unix::fs::symlink(std::path::absolute(path)?, &link)?;
    // zbar guesses the encoding and takes "ñ" for Chinese, so its guess only counts for texts that aren't UTF-8.
    for guess in [&["-Sqrcode.binary"][..], &[]] {
        let out = Command::new("zbarimg").args(["--quiet", "--nodbus", "--xml"]).args(guess).arg(&link).stdin(Stdio::null()).output().map_err(|err| missing_program("zbarimg", err))?;
        match out.status.code() {
            Some(0) => {
                if let Some(found) = String::from_utf8(out.stdout).ok().and_then(|xml| parse_codes(&xml)) {
                    return Ok(found);
                }
            }
            // The picture is fine, but there is no code in it.
            Some(4) => return Ok(Vec::new()),
            _ => bail!("That picture could not be opened"),
        }
    }
    bail!("The code holds data that isn’t text")
}

/// Puts a PNG on the clipboard. gpui can only offer text on Wayland, so wl-copy does it there.
fn copy_png(png: Vec<u8>) -> Result<()> {
    let mut child = Command::new("wl-copy")
        .args(["--type", "image/png"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| missing_program("wl-copy", err))?;
    child.stdin.take().context("wl-copy did not start")?.write_all(&png)?;
    if !child.wait()?.success() {
        bail!("The picture could not be copied");
    }
    Ok(())
}

fn content(opts: &Opts) -> String {
    let text = match opts.get("type") {
        "Link" => {
            let link = opts.get("link").trim();
            // Leaves other schemes such as mailto: alone.
            if link.is_empty() || link.contains("://") || ["mailto:", "tel:", "sms:", "geo:"].iter().any(|scheme| link.starts_with(scheme)) {
                link.to_string()
            } else {
                format!("https://{link}")
            }
        }
        "Text" => opts.get("text").to_string(),
        _ if opts.get("ssid").is_empty() => String::new(),
        _ => wifi_qr(opts.get("ssid"), opts.get("password")),
    };
    if text.is_empty() { "https://example.com".into() } else { text }
}

fn encode(opts: &Opts) -> anyhow::Result<QrCode> {
    let level = match opts.get("level") {
        "Low (7%)" => EcLevel::L,
        "High (25%)" => EcLevel::Q,
        "Highest (30%)" => EcLevel::H,
        _ => EcLevel::M,
    };
    QrCode::with_error_correction_level(content(opts), level).map_err(|_| anyhow::anyhow!("That is too much text for a QR code"))
}

fn color(text: &str) -> Option<[u8; 3]> {
    let hex = text.trim().trim_start_matches('#');
    if hex.len() != 6 {
        return None;
    }
    let value = u32::from_str_radix(hex, 16).ok()?;
    Some([(value >> 16) as u8, (value >> 8) as u8, value as u8])
}

fn colors(opts: &Opts) -> ([u8; 3], [u8; 3]) {
    (color(opts.get("dark")).unwrap_or([0; 3]), color(opts.get("light")).unwrap_or([255; 3]))
}

fn png(code: &QrCode, side: u32, (dark, light): ([u8; 3], [u8; 3])) -> anyhow::Result<Vec<u8>> {
    let (width, modules) = (code.width(), code.to_colors());
    let total = (width + QUIET * 2) as u32;
    let image = image::RgbImage::from_fn(side, side, |x, y| {
        let at = |v: u32| ((v * total / side) as usize).checked_sub(QUIET).filter(|m| *m < width);
        let on = matches!((at(x), at(y)), (Some(x), Some(y)) if modules[y * width + x] == Color::Dark);
        image::Rgb(if on { dark } else { light })
    });
    let mut out = std::io::Cursor::new(Vec::new());
    image.write_to(&mut out, image::ImageFormat::Png)?;
    Ok(out.into_inner())
}

fn svg(code: &QrCode, side: u32, (dark, light): ([u8; 3], [u8; 3])) -> String {
    let (width, modules) = (code.width(), code.to_colors());
    let total = width + QUIET * 2;
    let hex = |[r, g, b]: [u8; 3]| format!("#{r:02x}{g:02x}{b:02x}");
    let path: String = modules
        .iter()
        .enumerate()
        .filter(|(_, color)| **color == Color::Dark)
        .map(|(i, _)| format!("M{} {}h1v1h-1z", i % width + QUIET, i / width + QUIET))
        .collect();
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {total} {total}\" width=\"{side}\" height=\"{side}\" shape-rendering=\"crispEdges\"><rect width=\"{total}\" height=\"{total}\" fill=\"{}\"/><path d=\"{path}\" fill=\"{}\"/></svg>\n",
        hex(light),
        hex(dark)
    )
}

/// A code that fills its square, with the quiet space around it.
pub fn picture(code: &QrCode, side: f32, dark: gpui::Hsla, light: gpui::Hsla) -> Div {
    let (width, modules) = (code.width(), code.to_colors());
    div().size(px(side)).flex_none().rounded(px(side * 0.025)).bg(light).child(
        canvas(
            |_, _, _| {},
            move |bounds, (), window, _| {
                let scale = window.scale_factor();
                let total = width + QUIET * 2;
                // Whole device pixels per module, so there are no seams.
                let cell = (f32::from(bounds.size.width) * scale / total as f32).floor() / scale;
                let inset = (f32::from(bounds.size.width) - cell * width as f32) / 2.;
                let snap = |v: gpui::Pixels| px((f32::from(v) * scale).round() / scale);
                let origin = point(snap(bounds.left() + px(inset)), snap(bounds.top() + px(inset)));
                for (i, module) in modules.iter().enumerate() {
                    if *module == Color::Dark {
                        let at = origin + point(px((i % width) as f32 * cell), px((i / width) as f32 * cell));
                        window.paint_quad(fill(Bounds::new(at, size(px(cell), px(cell))), dark));
                    }
                }
            },
        )
        .size_full(),
    )
}

impl QrView {
    pub fn new(tool: &'static Tool, files: Vec<PathBuf>, cx: &mut Context<Self>) -> Self {
        let options = cx.new(|cx| OptionsPanel::new("Content", "The code updates as you type.", OPTIONS, cx));
        cx.observe(&options, |_, _, cx| cx.notify()).detach();
        let mut view = Self { tool, options, tab: TABS[0], from: None, found: Ok(Vec::new()), reading: false, work: Task::ready(()) };
        view.read(files, cx);
        view
    }

    fn read(&mut self, files: Vec<PathBuf>, cx: &mut Context<Self>) {
        let Some(path) = files.into_iter().next() else { return };
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        self.read_with(name, move || read_codes(&path), cx);
    }

    fn read_clipboard(&mut self, cx: &mut Context<Self>) {
        for entry in cx.read_from_clipboard().map(ClipboardItem::into_entries).into_iter().flatten() {
            match entry {
                ClipboardEntry::Image(image) => {
                    return self.read_with(
                        crate::i18n::tr("Clipboard").to_string(),
                        move || {
                            let mut file = tempfile::Builder::new().suffix(".png").tempfile()?;
                            file.write_all(&image.bytes)?;
                            read_codes(file.path())
                        },
                        cx,
                    );
                }
                ClipboardEntry::ExternalPaths(paths) => return self.read(paths.paths().to_vec(), cx),
                _ => {}
            }
        }
        toast_error("There is no picture on the clipboard", cx);
    }

    fn read_with(&mut self, name: String, read: impl FnOnce() -> Result<Vec<Found>> + Send + 'static, cx: &mut Context<Self>) {
        (self.tab, self.from, self.found, self.reading) = (TABS[1], Some(name.into()), Ok(Vec::new()), true);
        let found = cx.background_spawn(async move { read() });
        self.work = cx.spawn(async move |this, cx| {
            let found = found.await;
            let _ = this.update(cx, |this, cx| {
                this.reading = false;
                this.found = found.map_err(|err| format!("{err:#}").into());
                cx.notify();
            });
        });
        cx.notify();
    }

    fn copy_image(&mut self, cx: &mut Context<Self>) {
        let opts = self.options.read(cx).opts();
        let side = opts.get("size").trim_end_matches(" px").parse().expect("sizes are numbers");
        let png = match encode(opts).and_then(|code| png(&code, side, colors(opts))) {
            Ok(png) => png,
            Err(err) => return toast_error(err, cx),
        };
        if std::env::var_os("WAYLAND_DISPLAY").is_none_or(|name| name.is_empty()) {
            cx.write_to_clipboard(ClipboardItem::new_image(&Image::from_bytes(ImageFormat::Png, png)));
            return toast("Copied", None, cx);
        }
        let copied = cx.background_spawn(async move { copy_png(png) });
        cx.spawn(async move |_, cx| {
            let copied = copied.await;
            cx.update(|cx| match copied {
                Ok(()) => toast("Copied", None, cx),
                Err(err) => toast_error(format!("{err:#}"), cx),
            });
        })
        .detach();
    }

    fn reader(&self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let message = |text: SharedString| div().flex_1().flex().items_center().justify_center().rounded(px(18.)).bg(t.inset).child(small(text, t.text_soft).text_size(px(14.))).into_any_element();
        let body = match &self.found {
            _ if self.reading => message(crate::i18n::tr("Reading…")),
            Err(err) => message(err.clone()),
            Ok(_) if self.from.is_none() => message(crate::i18n::tr("Drop a picture with a code here")),
            Ok(found) if found.is_empty() => message(crate::i18n::tr("No code found. A sharper or closer picture may help.")),
            Ok(found) => div().id("codes").flex_1().min_h(px(0.)).overflow_y_scroll().flex().flex_col().gap(px(10.)).children(found.iter().enumerate().map(|(i, code)| {
                let (text, link) = (code.text.clone(), code.text.clone());
                let web = ["http://", "https://"].iter().any(|scheme| link.to_lowercase().starts_with(scheme));
                div()
                    .flex_none()
                    .p(px(14.))
                    .rounded(px(16.))
                    .bg(t.inset)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(pill(code.kind.clone(), t.control, t.text_soft))
                            .child(div().flex_1())
                            .when(web, |d| d.child(button(("open-code", i), "Open Link").on_click(move |_, _, cx| cx.open_url(&link))))
                            .child(button(("copy-code", i), "Copy").icon("copy").on_click(move |_, _, cx| copy(text.clone(), cx))),
                    )
                    .child(div().pt(px(10.)).font_family(MONO).text_size(px(13.)).child(code.text.clone()))
            })).into_any_element(),
        };
        card(t)
            .flex_1()
            .min_h(px(0.))
            .p(px(16.))
            .flex()
            .flex_col()
            .child(div().pb(px(12.)).flex().items_center().gap(px(8.)).child(heading("Codes")).child(small(self.from.clone().unwrap_or_default(), t.text_faint).pt(px(2.)).truncate()))
            .child(body)
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| this.read(paths.paths().to_vec(), cx)))
            .into_any_element()
    }

    fn export(&mut self, vector: bool, cx: &mut Context<Self>) {
        let opts = self.options.read(cx).opts();
        let side = opts.get("size").trim_end_matches(" px").parse().expect("sizes are numbers");
        let made = encode(opts).and_then(|code| if vector { Ok(svg(&code, side, colors(opts)).into_bytes()) } else { png(&code, side, colors(opts)) });
        match made {
            Ok(bytes) => save_result(if vector { "QR Code.svg" } else { "QR Code.png" }, &bytes, cx),
            Err(err) => toast_error(err, cx),
        }
    }
}

impl Render for QrView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        let opts = self.options.read(cx).opts().clone();
        let code = encode(&opts);
        let (dark, light) = colors(&opts);
        let paint = |[r, g, b]: [u8; 3]| gpui::Hsla::from(gpui::rgb(u32::from_be_bytes([0, r, g, b])));
        let side = (f32::from(window.viewport_size().height) - 420.).clamp(200., 560.);
        let about = code.as_ref().map(|code| {
            let version = match code.version() {
                qrcode::Version::Normal(n) => format!("Version {n}"),
                qrcode::Version::Micro(n) => format!("Micro {n}"),
            };
            format!("{version} · {0} × {0} modules", code.width())
        });
        let preview = card(&t)
            .flex_1()
            .min_h(px(0.))
            .p(px(16.))
            .flex()
            .flex_col()
            .child(div().pb(px(12.)).flex().items_center().gap(px(8.)).child(heading("Preview")).child(small(about.unwrap_or_default(), t.text_faint).pt(px(2.))))
            .child(div().flex_1().min_h(px(0.)).flex().items_center().justify_center().rounded(px(18.)).bg(t.inset).child(match &code {
                Ok(code) => picture(code, side, paint(dark), paint(light)),
                Err(err) => small(err.to_string(), t.orange).text_size(px(14.)),
            }));
        let actions = soft_card(&t)
            .flex_none()
            .p(px(18.))
            .flex()
            .items_end()
            .gap(px(8.))
            .child(
                div()
                    .flex_1()
                    .child(small("PNG or SVG", t.text_soft).font_weight(FontWeight::MEDIUM))
                    .child(figure(opts.get("size").trim_end_matches(" px").to_string(), "px", 28., &t).pt(px(6.))),
            )
            .child(small(format::count(content(&opts).len(), "byte"), t.text_soft).pb(px(7.)).pr(px(6.)))
            .child(button("copy-image", "Copy Image").icon("copy").disabled(code.is_err()).on_click(cx.listener(|this, _, _, cx| this.copy_image(cx))))
            .child(button("svg", "Export SVG").disabled(code.is_err()).on_click(cx.listener(|this, _, _, cx| this.export(true, cx))))
            .child(button("png", "Export PNG").primary().disabled(code.is_err()).on_click(cx.listener(|this, _, _, cx| this.export(false, cx))));

        let view = cx.entity();
        let tabs = segments("qr-tab", &TABS, self.tab, true, &t, move |tab, _, cx| {
            view.update(cx, |this, cx| {
                this.tab = tab;
                cx.notify();
            })
        });
        let reading = self.tab == TABS[1];
        let side = card(&t).w(px(338.)).flex_none().flex().flex_col().child(div().px(px(17.)).pt(px(17.)).flex().child(tabs)).child(if reading {
            div()
                .p(px(17.))
                .flex()
                .flex_col()
                .gap(px(10.))
                .child(small("Reads QR codes and barcodes from a photo or screenshot. A picture can have several.", t.text_soft))
                .child(button("choose-picture", "Choose Picture").primary().on_click(cx.listener(|_, _, _, cx| {
                    pick_paths(false, false, cx, |this, paths, cx| match paths.first() {
                        Some(path) if !IMAGES.contains(&format::extension(path).as_str()) => toast_error("Choose a picture", cx),
                        _ => this.read(paths, cx),
                    })
                })))
                .child(button("paste-picture", "Paste From Clipboard").icon("clipboard").on_click(cx.listener(|this, _, _, cx| this.read_clipboard(cx))))
                .into_any_element()
        } else {
            div().flex_1().min_h(px(0.)).child(self.options.clone()).into_any_element()
        });
        let main = div().flex_1().min_w(px(0.)).flex().flex_col().gap(GAP);
        let main = if reading { main.child(self.reader(&t, cx)) } else { main.child(preview).child(actions) };
        tool_page(self.tool, &t, cx).child(
            div()
                .flex_1()
                .min_h(px(0.))
                .flex()
                .gap(GAP)
                .child(side)
                .child(main),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_code_list() {
        let xml = "<source><index num='0'><symbol type='QR-Code' quality='1'><data><![CDATA[a]]]]><![CDATA[>b]]></data></symbol>\n<symbol type='EAN-13' quality='9'><data format='base64' length='2'><![CDATA[aGk=\n]]></data></symbol></index></source>";
        let found: Vec<_> = parse_codes(xml).unwrap().into_iter().map(|code| (code.kind, code.text)).collect();
        assert_eq!(found, [("QR code".to_string(), "a]]>b".to_string()), ("EAN-13".into(), "hi".into())]);
    }

    #[test]
    fn links_get_a_scheme() {
        let mut opts = Opts::defaults(OPTIONS);
        for (typed, coded) in [("a.com", "https://a.com"), ("http://a.com", "http://a.com"), ("mailto:a@b.c", "mailto:a@b.c")] {
            opts.set("link", typed);
            assert_eq!(content(&opts), coded);
        }
    }
}
