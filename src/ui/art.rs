//! Draws the small pictures on tool cards.

use gpui::{Div, FontWeight, Hsla, ObjectFit, SharedString, div, img, prelude::*, px, white};

use super::widgets::{icon, pill, shadow};
use crate::catalog::{Art, Tool};
use crate::theme::{MONO, Theme};

fn row(gap: f32) -> Div {
    div().flex().items_center().justify_center().gap(px(gap))
}

fn column(gap: f32) -> Div {
    div().flex().flex_col().items_center().justify_center().gap(px(gap))
}

fn arrow(t: &Theme) -> gpui::Svg {
    icon("arrow-right", 16., t.text_faint)
}

fn scene(name: &'static str, w: f32, h: f32) -> gpui::Img {
    img(SharedString::from(format!("art/scene-{name}.svg"))).w(px(w)).h(px(h)).rounded(px((h * 0.14).min(10.))).object_fit(ObjectFit::Cover)
}

/// A sheet with a file type on it.
fn file(kind: &'static str, size: &'static str, scale: f32, bright: bool, t: &Theme) -> Div {
    let (bg, fg, soft) = if bright {
        (t.text, if t.dark { gpui::black() } else { white() }, if t.dark { gpui::black().opacity(0.55) } else { white().opacity(0.6) })
    } else {
        (t.card, t.text, t.text_soft)
    };
    div()
        .w(px(66. * scale))
        .h(px(84. * scale))
        .flex()
        .flex_col()
        .justify_end()
        .p(px(9. * scale))
        .rounded(px(7.))
        .rounded_tr(px(20. * scale))
        .bg(bg)
        .border_1()
        .border_color(t.card_border)
        .shadow(shadow(t, 2., 6.))
        .child(div().text_size(px(13. * scale.max(0.75))).font_weight(FontWeight::BOLD).text_color(fg).child(kind))
        .when(!size.is_empty(), |d| d.child(div().text_size(px(10.5 * scale.max(0.75))).text_color(soft).child(size)))
}

fn chip(text: &'static str, on: bool, t: &Theme) -> Div {
    if on { pill(text, t.purple, white()) } else { pill(text, t.chip, t.chip_text) }
}

fn panel(t: &Theme) -> Div {
    div().rounded(px(10.)).bg(t.card).border_1().border_color(t.card_border).shadow(shadow(t, 2., 6.))
}

fn wave(from: usize, count: usize, height: f32, color: Hsla) -> Div {
    const BARS: [f32; 20] = [0.3, 0.5, 0.8, 0.55, 1., 0.7, 0.45, 0.85, 0.6, 0.95, 0.5, 0.75, 0.4, 0.65, 0.3, 0.5, 0.8, 0.45, 0.6, 0.3];
    row(3.).h(px(height)).children((0..count).map(move |i| div().w(px(3.)).h(px(height * BARS[(from + i) % BARS.len()])).rounded_full().bg(color)))
}

fn page(number: usize, k: f32, t: &Theme) -> Div {
    let line = |w: f32| div().w(px(w * k)).h(px(3. * k)).rounded_full().bg(t.text_faint.opacity(0.45));
    panel(t)
        .rounded(px(6.))
        .w(px(42. * k))
        .h(px(56. * k))
        .p(px(7. * k))
        .flex()
        .flex_col()
        .gap(px(4. * k))
        .child(line(18.).bg(t.text_soft))
        .child(line(27.))
        .child(line(27.))
        .child(line(20.))
        .child(div().flex_1())
        .child(div().text_size(px(8. * k)).line_height(px(8. * k)).text_color(t.text_faint).child(number.to_string()))
}

pub fn waveform(t: &Theme) -> Div {
    wave(0, 16, 42., t.red.opacity(0.85)).justify_start()
}

pub fn rename(t: &Theme, big: bool, tight: bool) -> Div {
    let (text, height, pad) = match (big, tight) {
        (true, _) => (13., 28., 12.),
        (_, false) => (9.5, 19., 8.),
        _ => (7., 16., 6.),
    };
    let capsule = |bg: Hsla| {
        div().h(px(height)).px(px(pad)).flex().items_center().gap(px(pad / 2.)).rounded_full().font_family(MONO).text_size(px(text)).bg(bg).border_1().border_color(t.card_border)
    };
    let scenes = ["sea", "day", "dusk"];
    row(if big { 16. } else { 9. })
        .child(column(if big { 10. } else { 7. }).children(scenes.iter().enumerate().map(|(i, name)| {
            capsule(t.card).text_color(t.text_soft).child(scene(name, height * 0.8, height * 0.55).rounded(px(2.))).child(SharedString::from(format!("IMG_482{}.HEIC", i + 1)))
        })))
        .child(icon("arrow-right", if big { 20. } else { 13. }, t.text_soft))
        .child(column(if big { 10. } else { 7. }).children((1..=3).map(|n| {
            capsule(t.chip)
                .text_color(t.chip_text)
                .font_weight(FontWeight::BOLD)
                .gap(px(0.))
                .child("Lisbon-")
                .child(div().text_color(t.accent).child(SharedString::from(format!("0{n}"))))
                .child(".heic")
        })))
}

fn qr(side: f32) -> Div {
    let code = qrcode::QrCode::new("https://www.kernel.org").expect("short text fits");
    let width = code.width();
    let colors = code.to_colors();
    let cell = side / width as f32;
    div().p(px(side * 0.08)).rounded(px(9.)).bg(white()).child(div().relative().size(px(side)).children(
        colors.into_iter().enumerate().filter(|(_, color)| *color == qrcode::Color::Dark).map(move |(i, _)| {
            div().absolute().left(px((i % width) as f32 * cell)).top(px((i / width) as f32 * cell)).size(px(cell + 0.3)).bg(gpui::black())
        }),
    ))
}

/// `tight` is for the narrow tiles on the home page.
pub fn draw(tool: &Tool, tight: bool, t: &Theme) -> Div {
    let k = if tight { 0.76 } else { 1. };
    match &tool.art {
        Art::Icon => div()
            .size(px(74.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(19.))
            .bg(t.card)
            .border_1()
            .border_color(t.card_border)
            .child(icon(tool.icon, 34., t.text)),
        Art::Convert(from, to) => row(18.)
            .child(file(from, "", 1., false, t))
            .child(arrow(t))
            .child(column(7.).items_start().children(to.iter().enumerate().map(|(i, name)| chip(name, i == 0, t)))),
        Art::Shrink { from, to, percent } => row(12.)
            .child(file(from.0, from.1, if tight { 0.9 } else { 1.1 }, false, t))
            .child(column(6.).child(pill(*percent, t.purple, white())).child(arrow(t)))
            .child(file(to.0, to.1, 0.7, true, t)),
        Art::Speed => column(12.)
            .child(row(6.).children(["0.5x", "1x", "2x", "4x"].map(|speed| chip(speed, speed == "2x", t))))
            .child(div().w(px(170.)).h(px(6.)).rounded_full().bg(t.control).child(div().w(px(112.)).h_full().rounded_full().bg(t.purple))),
        Art::Frames => row(11.)
            .child(scene("sea", 74., 48.))
            .child(arrow(t))
            .child(row(5.).children([("sea", "0:05"), ("day", "0:10"), ("dusk", "0:15")].map(|(name, time)| {
                column(5.).child(scene(name, 38., 38.)).child(div().text_size(px(9.)).text_color(t.text_soft).child(time))
            }))),
        Art::Resize(from, to) => div()
            .w(px(176.))
            .h(px(100.))
            .p(px(6.))
            .rounded(px(6.))
            .border_1()
            .border_dashed()
            .border_color(t.text_faint)
            .flex()
            .flex_col()
            .items_center()
            .child(div().w_full().text_size(px(8.5)).line_height(px(10.)).text_color(t.text_soft).child(*from))
            .child(scene("day", 96., 54.).border_2().border_color(t.purple))
            .child(pill(*to, t.purple, white()).mt(px(-9.))),
        Art::Trim => column(9.)
            .child(
                row(1.)
                    .child(scene("dusk", 30., 42.).opacity(0.4))
                    .child(
                        row(1.)
                            .p(px(3.))
                            .rounded(px(6.))
                            .bg(gpui::rgb(0xf7c53b))
                            .children(["sea", "day", "dusk"].map(|name| scene(name, 34., 38.).rounded(px(2.)))),
                    )
                    .child(scene("sea", 30., 42.).opacity(0.4)),
            )
            .child(row(48.).child(chip("0:12", false, t)).child(chip("0:57", false, t))),
        Art::Join => column(9.)
            .child(row(7.).children(["sea", "day", "dusk"].map(|name| scene(name, 46., 30.))))
            .child(icon("arrow-down", 13., t.text_soft))
            .child(row(1.).p(px(3.)).rounded(px(6.)).bg(t.control).children(["sea", "sea", "day", "day", "dusk", "dusk"].map(|name| scene(name, 26., 30.).rounded(px(2.))))),
        Art::Muted => div().relative().child(scene("day", 128., 76.)).child(
            div().absolute().top(px(-9.)).right(px(-9.)).size(px(26.)).rounded_full().bg(t.purple).flex().items_center().justify_center().child(icon("volume-x", 14., white())),
        ),
        Art::Wave => row(12.).child(wave(0, 12, 48., t.text_faint.opacity(0.6))).child(arrow(t)).child(wave(2, 12, 48., t.red)),
        Art::WaveTrim => row(3.)
            .child(wave(0, 6, 44., t.text_faint.opacity(0.5)))
            .child(div().px(px(8.)).py(px(4.)).rounded(px(7.)).border_2().border_color(gpui::rgb(0xf7c53b)).child(wave(4, 14, 44., t.red)))
            .child(wave(1, 6, 44., t.text_faint.opacity(0.5))),
        Art::Rename => rename(t, false, tight),
        Art::CutOut => {
            let side = if tight { 68. } else { 92. };
            let picture = |name: &str| img(SharedString::from(format!("art/cutout-{name}.svg"))).size(px(side));
            row(12.).child(picture("from")).child(arrow(t)).child(picture("to"))
        }
        Art::Photo(label) => div().relative().child(scene("sea", 128., 78.)).child(div().absolute().bottom(px(-7.)).right(px(-9.)).child(chip(label, false, t))),
        Art::Code(lines) => panel(t).px(px(13.)).py(px(10.)).font_family(MONO).text_size(px(10.5)).line_height(px(16.)).children(
            lines.iter().map(|(line, on)| div().whitespace_nowrap().text_color(if *on { t.green } else { t.text_soft }).child(*line)),
        ),
        Art::Rows(rows) => panel(t).w(px(184.)).px(px(12.)).py(px(5.)).children(rows.iter().enumerate().map(|(i, (label, value))| {
            div()
                .h(px(25.))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .text_size(px(10.5))
                .when(i > 0, |d| d.border_t_1().border_color(t.separator))
                .child(div().text_color(t.text_soft).truncate().child(*label))
                .child(div().flex_none().font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(*value))
        })),
        Art::Pages { from, to, label } => {
            let stack = |count: usize| row(5.).children((1..=count).map(|n| page(n, k, t)));
            row(11.).child(stack(*from)).child(arrow(t)).child(column(6.).child(stack(*to)).child(pill(*label, t.accent, white()).h(px(17.)).text_size(px(9.5))))
        }
        Art::Pills(names) => div()
            .w(px(200.))
            .flex()
            .flex_wrap()
            .justify_center()
            .gap(px(7.))
            .children(names.iter().enumerate().map(|(i, name)| if i == 0 { pill(*name, t.green, white()) } else { chip(name, false, t) })),
        Art::Qr => row(12.).child(qr(84.)).child(
            column(6.).items_start().child(pill("kernel.org", t.accent, white())).child(chip("Wi-Fi", false, t)),
        ),
    }
}
