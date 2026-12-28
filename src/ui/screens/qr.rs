use gpui::{Bounds, Context, Div, Entity, FontWeight, IntoElement, Window, canvas, div, fill, point, prelude::*, px, size};
use qrcode::{Color, EcLevel, QrCode};

use crate::catalog::Tool;
use crate::format;
use crate::options::{Group, Opt, Opts};
use crate::theme::theme;
use crate::tools::system::wifi_qr;
use crate::ui::home::tool_page;
use crate::ui::options_panel::OptionsPanel;
use crate::ui::widgets::{GAP, button, card, figure, heading, save_result, small, soft_card, toast_error};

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

pub struct QrView {
    tool: &'static Tool,
    options: Entity<OptionsPanel>,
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
    pub fn new(tool: &'static Tool, cx: &mut Context<Self>) -> Self {
        let options = cx.new(|cx| OptionsPanel::new("Content", "The code updates as you type.", OPTIONS, cx));
        cx.observe(&options, |_, _, cx| cx.notify()).detach();
        Self { tool, options }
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
            .child(button("svg", "Export SVG").disabled(code.is_err()).on_click(cx.listener(|this, _, _, cx| this.export(true, cx))))
            .child(button("png", "Export PNG").primary().disabled(code.is_err()).on_click(cx.listener(|this, _, _, cx| this.export(false, cx))));

        tool_page(self.tool, &t, cx).child(
            div()
                .flex_1()
                .min_h(px(0.))
                .flex()
                .gap(GAP)
                .child(card(&t).w(px(338.)).flex_none().child(self.options.clone()))
                .child(div().flex_1().min_w(px(0.)).flex().flex_col().gap(GAP).child(preview).child(actions)),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_get_a_scheme() {
        let mut opts = Opts::defaults(OPTIONS);
        for (typed, coded) in [("a.com", "https://a.com"), ("http://a.com", "http://a.com"), ("mailto:a@b.c", "mailto:a@b.c")] {
            opts.set("link", typed);
            assert_eq!(content(&opts), coded);
        }
    }
}
