//! The home page and the category pages.

use gpui::{Context, Div, FontWeight, IntoElement, SharedString, Stateful, Window, div, img, prelude::*, px};

use super::art;
use super::shell::Shell;
use super::widgets::{GAP, button, card, figure, icon, pill, shadow, small, title};
use crate::catalog::{Category, TOOLS, Tool, find};
use crate::format;
use crate::i18n::{Label, tr, trf};
use crate::store::Store;
use crate::theme::{DISPLAY, Theme};

/// Tools the big card on the home page goes through.
const FEATURED: &[&str] = &["batch-rename", "compress-video", "remove-background", "wifi", "redact-pdf", "storage", "transcribe", "beautify", "merge-pdfs", "keep-awake"];

const ROW: f32 = 222.;

fn header(over: String, first: SharedString, second: &'static str, recent: Div, t: &Theme) -> Div {
    div()
        .flex()
        .items_end()
        .justify_between()
        .gap(px(20.))
        .pb(px(24.))
        .child(
            div().flex_none().child(small(over, t.text_soft).text_size(px(13.))).child(
                div().pt(px(4.)).flex().gap(px(8.)).child(title(first, 34.)).child(title(tr(second), 34.).text_color(t.text_faint)),
            ),
        )
        .child(recent)
}

impl Shell {
    fn recent(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let recent: Vec<&'static Tool> = Store::get(cx).recent.iter().filter_map(|id| find(id)).collect();
        div()
            .flex()
            .flex_wrap()
            .justify_end()
            .items_center()
            .gap(px(10.))
            .when(!recent.is_empty(), |d| d.child(small("Recent", t.text_soft).text_size(px(13.))))
            .children(recent.into_iter().map(|tool| {
                let hover = t.control;
                div()
                    .id(("recent", tool.id.as_ptr() as usize))
                    .h(px(30.))
                    .pl(px(5.))
                    .pr(px(13.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .rounded_full()
                    .bg(t.card)
                    .shadow(shadow(t, 1., 4.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .text_size(px(13.))
                    .font_weight(FontWeight::MEDIUM)
                    .child(div().size(px(20.)).flex().items_center().justify_center().rounded(px(6.)).border_1().border_color(t.card_border).child(icon(tool.icon, 11., t.text)))
                    .child(tr(tool.name))
                    .on_click(cx.listener(move |this, _, window, cx| this.open(tool, window, cx)))
            }))
    }

    /// A card that opens a category, with its name and tool count.
    fn category_card(&self, category: Category, t: &Theme, cx: &mut Context<Self>) -> Stateful<Div> {
        card(t)
            .id(category.name())
            .relative()
            .h_full()
            .p(px(19.))
            .overflow_hidden()
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| this.show_home(Some(category), cx)))
    }

    fn category_title(category: Category, t: &Theme) -> Div {
        div()
            .flex()
            .items_baseline()
            .gap(px(8.))
            .child(title(tr(category.name()), 18.).font_weight(FontWeight::SEMIBOLD))
            .child(small(format::count(category.tools().count(), "tool"), t.text_faint).text_size(px(13.)))
    }

    fn link(&self, tool: &'static Tool, name: &'static str, t: &Theme, cx: &mut Context<Self>) -> Stateful<Div> {
        let accent = t.accent_text;
        div()
            .id(tool.id)
            .text_size(px(13.5))
            .line_height(px(23.))
            .whitespace_nowrap()
            .cursor_pointer()
            .hover(move |s| s.text_color(accent))
            .child(tr(name))
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                this.open(tool, window, cx);
            }))
    }

    /// Tool names in columns of five, ending in "N more" when they don't all fit.
    fn links(&self, category: Category, columns: usize, t: &Theme, cx: &mut Context<Self>) -> Div {
        const ROWS: usize = 5;
        let tools: Vec<_> = category.tools().collect();
        let fits = tools.len() <= columns * ROWS;
        let shown = if fits { tools.len() } else { columns * ROWS - 1 };
        let mut cells: Vec<gpui::AnyElement> = tools[..shown].iter().map(|tool| self.link(tool, tool.short, t, cx).into_any_element()).collect();
        if !fits {
            cells.push(small(trf("{} more", &[&(tools.len() - shown)]), t.text_soft).text_size(px(13.5)).line_height(px(23.)).font_weight(FontWeight::MEDIUM).into_any_element());
        }
        let mut row = div().pt(px(9.)).flex().gap(px(28.));
        let mut cells = cells.into_iter().peekable();
        while cells.peek().is_some() {
            row = row.child(div().flex_none().children(cells.by_ref().take(ROWS)));
        }
        row
    }

    fn featured_card(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let tool = find(FEATURED[self.featured]).expect("featured tools exist");
        let step = |by: isize| {
            cx.listener(move |this: &mut Self, _: &gpui::ClickEvent, _, cx| {
                this.featured = (this.featured as isize + by).rem_euclid(FEATURED.len() as isize) as usize;
                cx.notify();
            })
        };
        let arrow = |id: &'static str, name: &str| {
            let hover = t.control_hover;
            div().id(id).size(px(26.)).flex().items_center().justify_center().rounded_full().bg(t.inset).cursor_pointer().hover(move |s| s.bg(hover)).child(icon(name, 15., t.text))
        };
        let picture = if tool.id == "batch-rename" { art::rename(t, true, false) } else { art::draw(tool, false, t) };
        card(t)
            .h_full()
            .p(px(23.))
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(small("Try this", t.text_soft).text_size(px(13.)).font_weight(FontWeight::MEDIUM))
                    .child(div().flex().gap(px(6.)).child(arrow("previous", "chevron-left").on_click(step(-1))).child(arrow("next", "chevron-right").on_click(step(1)))),
            )
            .child(title(tr(tool.name), 29.).pt(px(12.)))
            .child(div().pt(px(4.)).pb(px(14.)).text_size(px(13.5)).line_height(px(18.)).h(px(54.)).text_color(t.text_soft).line_clamp(2).text_ellipsis().child(tr(tool.blurb)))
            .child(div().flex_1().min_h(px(0.)).flex().items_center().justify_center().rounded(px(18.)).bg(t.inset).overflow_hidden().child(picture))
            .child(
                div()
                    .pt(px(18.))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(div().size(px(30.)).flex().items_center().justify_center().rounded(px(8.)).border_1().border_color(t.card_border).child(icon(tool.icon, 15., t.text)))
                    .child(div().flex_1().text_size(px(13.5)).text_color(t.text_soft).child(tr(tool.category.name())))
                    .child(button("open-featured", trf("Open {}", &[&tr(tool.name)])).primary().on_click(cx.listener(move |this, _, window, cx| this.open(tool, window, cx)))),
            )
    }

    fn week_card(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let week = Store::get(cx).week();
        let (bytes, files) = week.iter().fold((0, 0), |(bytes, files), (_, day)| (bytes + day.bytes, files + day.files));
        let most = week.iter().map(|(_, day)| day.bytes).max().unwrap_or(0).max(1);
        let (number, unit) = format::size_parts(bytes);
        card(t)
            .h_full()
            .p(px(19.))
            .flex()
            .flex_col()
            .child(div().flex().items_center().gap(px(7.)).child(icon("zap", 14., t.green)).child(small("This week", t.green).text_size(px(13.)).font_weight(FontWeight::SEMIBOLD)))
            .child(figure(number, unit, 40., t).pt(px(6.)))
            .child(small(if files == 0 { tr("saved so far. Compress something.").to_string() } else { trf("saved on {}", &[&format::count(files as usize, "file")]) }, t.text_soft).text_size(px(13.)).pt(px(6.)))
            .child(div().flex_1().flex().items_end().justify_between().px(px(6.)).children(week.into_iter().map(|(date, day)| {
                let share = day.bytes as f32 / most as f32;
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(6.))
                    .child(div().w(px(19.)).rounded(px(3.)).when(day.bytes > 0, |d| d.h(px(6. + 30. * share)).bg(if share > 0.35 { t.green } else { t.control_hover })))
                    .child(small(date.format("%a").to_string()[..1].to_string(), t.text_soft).text_size(px(10.)).line_height(px(11.)).font_weight(FontWeight::MEDIUM))
            })))
    }

    fn favorites_card(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let favorites: Vec<&'static Tool> = Store::get(cx).favorites.iter().filter_map(|id| find(id)).collect();
        let count = favorites.len();
        card(t)
            .h_full()
            .p(px(19.))
            .overflow_hidden()
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .gap(px(8.))
                    .child(title(tr("Favorites"), 18.).font_weight(FontWeight::SEMIBOLD))
                    .when(count > 0, |d| d.child(small(count.to_string(), t.text_faint).text_size(px(13.)))),
            )
            .child(div().pt(px(6.)).children(favorites.into_iter().take(6).map(|tool| {
                self.link(tool, tool.name, t, cx)
            })))
            .when(count == 0, |d| d.child(small("Click the star next to a tool’s name to keep it here.", t.text_soft).text_size(px(13.)).line_height(px(18.)).pt(px(4.))))
    }

    /// A small card for one tool, with its picture on top.
    fn tool_tile(&self, id: &'static str, t: &Theme, cx: &mut Context<Self>) -> Stateful<Div> {
        let tool = find(id).expect("home tools exist");
        card(t)
            .id(("tile", id.as_ptr() as usize))
            .h_full()
            .p(px(19.))
            .flex()
            .flex_col()
            .overflow_hidden()
            .cursor_pointer()
            .child(div().flex_1().min_h(px(0.)).flex().items_center().justify_center().child(art::draw(tool, true, t)))
            .child(title(tr(tool.name), 16.).font_weight(FontWeight::SEMIBOLD).pt(px(8.)))
            .child(small(tool.blurb, t.text_soft).text_size(px(12.5)).line_height(px(16.)).pt(px(3.)).line_clamp(2).text_ellipsis())
            .on_click(cx.listener(move |this, _, window, cx| this.open(tool, window, cx)))
    }

    fn corner_icon(name: &str, t: &Theme) -> Div {
        div()
            .absolute()
            .top(px(19.))
            .right(px(19.))
            .size(px(42.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(12.))
            .bg(t.card)
            .border_1()
            .border_color(t.card_border)
            .shadow(shadow(t, 2., 6.))
            .child(icon(name, 21., t.text))
    }

    /// A button inside a category card, with a colored icon.
    fn card_button(&self, tool: &'static Tool, color: gpui::Hsla, t: &Theme, cx: &mut Context<Self>) -> Stateful<Div> {
        let hover = t.control;
        div()
            .id(tool.id)
            .h(px(36.))
            .px(px(12.))
            .flex()
            .items_center()
            .gap(px(9.))
            .rounded(px(11.))
            .bg(t.inset)
            .border_1()
            .border_color(t.card_border)
            .text_size(px(13.5))
            .font_weight(FontWeight::MEDIUM)
            .whitespace_nowrap()
            .overflow_hidden()
            .hover(move |s| s.bg(hover))
            .child(icon(tool.icon, 15., color))
            .child(tr(tool.short))
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                this.open(tool, window, cx);
            }))
    }

    pub fn home_page(&mut self, window: &Window, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let shade = if t.dark { "dark" } else { "light" };
        let tight = window.viewport_size().width < px(1300.);
        let picture = |name: &str, w: f32| img(SharedString::from(format!("art/{name}-{shade}.svg"))).absolute().top(px(14.)).right(px(12.)).w(px(w)).h(px(w * 0.82));
        let colors = [t.accent, t.orange, t.purple, t.green, t.teal, t.red];

        let docs = self
            .category_card(Category::Docs, t, cx)
            .child(Self::category_title(Category::Docs, t))
            .child(self.links(Category::Docs, 2, t, cx))
            .when(!tight, |d| d.child(picture("docs", 168.)));
        let images = self
            .category_card(Category::Images, t, cx)
            .child(Self::category_title(Category::Images, t))
            .child(self.links(Category::Images, 2, t, cx))
            .child(picture("photos", if tight { 120. } else { 160. }))
            .when(!tight, |d| d.child(div().absolute().right(px(48.)).top(px(132.)).child(pill("HEIC → JPG", t.chip, t.chip_text).h(px(24.)).px(px(11.)))));
        let video = self
            .category_card(Category::Video, t, cx)
            .child(Self::category_title(Category::Video, t))
            .child(self.links(Category::Video, 3, t, cx))
            .child(div().absolute().top(px(23.)).right(px(19.)).flex().gap(px(4.)).children([1., 0.75, 0.5].map(|a| div().w(px(22.)).h(px(15.)).rounded(px(4.)).bg(t.selected.opacity(a)).when(!t.dark, |d| d.bg(t.text_faint.opacity(a))))));
        let text = self
            .category_card(Category::Text, t, cx)
            .flex()
            .flex_col()
            .child(Self::category_title(Category::Text, t))
            .child(small("Runs on your machine. Nothing leaves it.", t.text_soft).text_size(px(13.)).pt(px(3.)))
            .child(Self::corner_icon("sparkles", t))
            .child(div().flex_1())
            .child(div().grid().grid_cols(2).gap(px(10.)).children(
                ["transcribe", "summarize", "extract-text", "capture-text"].into_iter().filter_map(find).zip([t.accent, t.orange, t.purple, t.teal]).map(|(tool, color)| self.card_button(tool, color, t, cx)).collect::<Vec<_>>(),
            ));
        let audio = self
            .category_card(Category::Audio, t, cx)
            .flex()
            .flex_col()
            .child(art::waveform(t))
            .child(div().flex_1())
            .child(Self::category_title(Category::Audio, t))
            .child(div().pt(px(8.)).flex().flex_wrap().gap(px(6.)).children(Category::Audio.tools().map(|tool| {
                self.link(tool, tool.short, t, cx).px(px(8.)).line_height(px(20.)).text_size(px(12.5)).rounded_full().bg(t.inset).text_color(t.text_soft)
            }).collect::<Vec<_>>()));
        let developer = self
            .category_card(Category::Developer, t, cx)
            .flex()
            .flex_col()
            .child(Self::category_title(Category::Developer, t))
            .child(small("Format, decode, hash and compare.", t.text_soft).text_size(px(13.)).pt(px(3.)))
            .child(Self::corner_icon("code", t))
            .child(div().flex_1())
            .child(div().grid().grid_cols(5).gap(px(10.)).children(
                Category::Developer.tools().take(10).enumerate().map(|(i, tool)| self.card_button(tool, colors[i % colors.len()], t, cx)).collect::<Vec<_>>(),
            ));
        let linux = self
            .category_card(Category::Linux, t, cx)
            .flex()
            .flex_col()
            .child(Self::category_title(Category::Linux, t))
            .child(small(Category::Linux.blurb(), t.text_soft).text_size(px(13.)).pt(px(3.)))
            .child(Self::corner_icon("monitor", t))
            .child(div().flex_1())
            .child(div().grid().grid_cols(2).gap(px(10.)).children(
                Category::Linux.tools().zip(colors).map(|(tool, color)| self.card_button(tool, color, t, cx)).collect::<Vec<_>>(),
            ));

        let cell = |cols: u16| div().col_span(cols).h(px(ROW)).min_w(px(0.));
        let developer = cell(4).child(developer);
        let qr = cell(1).child(self.tool_tile("qr-code", t, cx));
        let json = cell(1).child(self.tool_tile("json", t, cx));
        let grid = div()
            .grid()
            .grid_cols(if tight { 4 } else { 6 })
            .gap(GAP)
            .child(div().col_span(2).row_span(2).h(px(ROW * 2. + 16.)).min_w(px(0.)).child(self.featured_card(t, cx)))
            .child(cell(2).child(docs))
            .child(cell(1).child(self.week_card(t, cx)))
            .child(cell(1).child(self.favorites_card(t, cx)))
            .child(cell(1).child(self.tool_tile("compress-video", t, cx)))
            .child(cell(1).child(self.tool_tile("remove-background", t, cx)))
            .child(cell(2).child(text))
            .child(cell(2).child(video))
            .child(cell(2).child(images))
            .child(cell(1).child(audio))
            .child(cell(1).child(self.tool_tile("batch-rename", t, cx)))
            .children(if tight { vec![qr, json, developer] } else { vec![developer, qr, json] })
            .child(cell(2).child(linux))
            .child(cell(1).child(self.tool_tile("find-duplicates", t, cx)))
            .child(cell(1).child(self.tool_tile("zip", t, cx)))
            .when(!tight, |d| d.child(cell(1).child(self.tool_tile("hash", t, cx))).child(cell(1).child(self.tool_tile("password", t, cx))));

        let recent = self.recent(t, cx);
        div().id("home").size_full().overflow_y_scroll().p(px(28.)).pt(px(20.)).child(header(format::count(TOOLS.len(), "tool"), tr("Every tool,"), "right on your machine.", recent, t)).child(grid)
    }

    pub fn category_page(&mut self, category: Category, window: &Window, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let count = category.tools().count();
        let columns = if window.viewport_size().width < px(1300.) { 4 } else { 5 };
        let recent = self.recent(t, cx);
        div()
            .id(("category", category as usize))
            .size_full()
            .overflow_y_scroll()
            .p(px(28.))
            .pt(px(20.))
            .child(header(format!("{} · {}", format::count(count, "tool"), tr(category.blurb())), tr(category.name()), "", recent, t))
            .child(div().grid().grid_cols(columns).gap(GAP).children(category.tools().map(|tool| {
                card(t)
                    .id(tool.id)
                    .h(px(246.))
                    .min_w(px(0.))
                    .p(px(9.))
                    .flex()
                    .flex_col()
                    .cursor_pointer()
                    .hover({
                        let edge = t.text_faint;
                        move |s| s.border_color(edge)
                    })
                    .child(div().h(px(158.)).flex_none().flex().items_center().justify_center().overflow_hidden().rounded(px(18.)).bg(t.inset).child(art::draw(tool, false, t)))
                    .child(div().px(px(6.)).pt(px(12.)).font_family(DISPLAY).font_weight(FontWeight::SEMIBOLD).text_size(px(15.5)).line_height(px(19.)).child(tr(tool.name)))
                    .child(small(tool.blurb, t.text_soft).px(px(6.)).pt(px(4.)).text_size(px(12.5)).line_clamp(2).text_ellipsis())
                    .on_click(cx.listener(move |this, _, window, cx| this.open(tool, window, cx)))
            }).collect::<Vec<_>>()))
    }
}

/// The heading above every tool: icon, category, name and star.
pub fn tool_header(tool: &'static Tool, t: &Theme, cx: &gpui::App) -> Div {
    let starred = Store::get(cx).favorites.iter().any(|id| id == tool.id);
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(15.))
        .pb(px(17.))
        .child(div().size(px(42.)).flex_none().flex().items_center().justify_center().rounded(px(11.)).bg(t.card).shadow(shadow(t, 1., 5.)).child(icon(tool.icon, 21., t.text)))
        .child(
            div().min_w(px(0.)).child(small(format!("{} · {}", tr(tool.category.name()), tr(tool.blurb)), t.text_soft).truncate()).child(
                div().flex().items_center().gap(px(11.)).pt(px(2.)).child(title(tr(tool.name), 27.)).child(
                    div()
                        .id("star")
                        .cursor_pointer()
                        .pt(px(4.))
                        .child(icon("star", 19., if starred { gpui::rgb(0xf7b52b).into() } else { t.text_soft }))
                        .on_click(move |_, _, cx| Store::update(cx, |store| store.toggle_favorite(tool.id))),
                ),
            ),
        )
}

/// The page around a tool: its heading, then its cards.
pub fn tool_page(tool: &'static Tool, t: &Theme, cx: &gpui::App) -> Div {
    div().size_full().p(px(26.)).pt(px(17.)).pb(px(23.)).border_2().border_color(gpui::transparent_black()).rounded_b(px(16.)).flex().flex_col().child(tool_header(tool, t, cx))
}

/// A hint in the middle of an empty card.
pub fn empty_state(name: &str, heading: impl Label, note: impl Label, t: &Theme) -> Div {
    div()
        .flex()
        .flex_col()
        .items_center()
        .gap(px(9.))
        .child(div().size(px(64.)).flex().items_center().justify_center().rounded(px(18.)).bg(t.accent_soft).child(icon(name, 31., t.accent_text)))
        .child(title(heading.label(), 19.).pt(px(7.)))
        .child(div().max_w(px(440.)).text_center().text_size(px(13.)).line_height(px(17.)).text_color(t.text_soft).child(note.label()))
}
