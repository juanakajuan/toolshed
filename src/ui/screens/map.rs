//! Coordinate Picker: a map to click, search and measure on.

use std::cell::Cell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    AnyElement, Bounds, Context, Entity, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PathBuilder, Pixels, Point as Spot, RenderImage, ScrollEvent, SharedString,
    Task, Window, canvas, div, img, point, prelude::*, px, white,
};

use crate::catalog::Tool;
use crate::theme::{MONO, Theme, theme};
use crate::tools::geo::{self, Download, Place, Point, Tile};
use crate::ui::editor::{Editor, EditorEvent, Mode};
use crate::ui::home::tool_page;
use crate::ui::widgets::{GAP, button, card, copy, figure, heading, icon, save_result, segments, shadow, small, toast_error};

const TABS: [&str; 3] = ["Pick", "Measure", "List"];
const SIDE: f64 = 256.;
const FAR: u8 = 19;
/// Decoded tiles kept in memory, about 50 MB.
const KEPT: usize = 200;
/// The place search is a shared, free service, so lists stay small.
const MOST: usize = 100;

pub struct MapView {
    tool: &'static Tool,
    /// The middle of the view on a world map with sides of 1.
    center: (f64, f64),
    zoom: u8,
    area: Rc<Cell<Bounds<Pixels>>>,
    /// The size that was last asked tiles for.
    seen: Bounds<Pixels>,
    tiles: HashMap<Tile, Arc<RenderImage>>,
    loading: Task<()>,
    trouble: Option<SharedString>,
    press: Option<(Spot<Pixels>, (f64, f64), bool)>,
    tab: &'static str,
    pin: Option<Point>,
    pin_name: Option<SharedString>,
    path: Vec<Point>,
    search: Entity<Editor>,
    searching: bool,
    found: Vec<Place>,
    looking: Task<()>,
    list: Entity<Editor>,
    rows: Vec<[String; 4]>,
    /// Lines done and lines in all, while a list is looked up.
    progress: Option<(usize, usize)>,
    batch: Task<()>,
    wheel: f32,
}

fn decode(path: &Path) -> Option<Arc<RenderImage>> {
    let mut picture = image::open(path).ok()?.into_rgba8();
    for pixel in picture.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(picture)])))
}

impl MapView {
    pub fn new(tool: &'static Tool, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| Editor::new(Mode::Line, "Search a place, or paste coordinates or a map link", cx));
        cx.subscribe(&search, |this, _, event: &EditorEvent, cx| match event {
            EditorEvent::Submitted => this.search(cx),
            EditorEvent::Changed => {
                this.found.clear();
                cx.notify();
            }
        })
        .detach();
        let list = cx.new(|cx| Editor::new(Mode::Area, "One address or pair of coordinates per line", cx));
        cx.subscribe(&list, |_, _, _: &EditorEvent, cx| cx.notify()).detach();
        cx.background_spawn(async { geo::prune_tiles() }).detach();
        Self {
            tool,
            center: (0.5, 0.36),
            zoom: 2,
            area: Rc::default(),
            seen: Bounds::default(),
            tiles: HashMap::new(),
            loading: Task::ready(()),
            trouble: None,
            press: None,
            tab: TABS[0],
            pin: None,
            pin_name: None,
            path: Vec::new(),
            search,
            searching: false,
            found: Vec::new(),
            looking: Task::ready(()),
            list,
            rows: Vec::new(),
            progress: None,
            batch: Task::ready(()),
            wheel: 0.,
        }
    }

    /// Pixels across the whole world at this zoom.
    fn world(&self) -> f64 {
        SIDE * f64::from(1u32 << self.zoom)
    }

    fn corner(&self) -> (f64, f64) {
        let (area, world) = (self.area.get(), self.world());
        (self.center.0 * world - f64::from(area.size.width) / 2., self.center.1 * world - f64::from(area.size.height) / 2.)
    }

    fn point_at(&self, at: Spot<Pixels>) -> (f64, f64) {
        let (corner, world, origin) = (self.corner(), self.world(), self.area.get().origin);
        ((corner.0 + f64::from(at.x - origin.x)) / world, (corner.1 + f64::from(at.y - origin.y)) / world)
    }

    /// Where a place is in the view, on the copy of the world nearest to the middle.
    fn spot(&self, place: Point) -> (f32, f32) {
        let (corner, world) = (self.corner(), self.world());
        let (x, y) = place.project();
        let x = x - (x - self.center.0).round();
        ((x * world - corner.0) as f32, (y * world - corner.1) as f32)
    }

    /// Keeps the map filled from top to bottom.
    fn settle(&mut self, cx: &mut Context<Self>) {
        let half = (f64::from(self.area.get().size.height) / 2. / self.world()).min(0.5);
        self.center = (self.center.0.rem_euclid(1.), self.center.1.clamp(half, 1. - half));
        self.load(cx);
        cx.notify();
    }

    fn zoom_by(&mut self, by: i8, around: Option<Spot<Pixels>>, cx: &mut Context<Self>) {
        // Any further out and the world is smaller than the view.
        let least = (f64::from(self.area.get().size.height) / SIDE).max(2.).log2().ceil() as u8;
        let zoom = self.zoom.saturating_add_signed(by).clamp(least, FAR);
        if zoom == self.zoom {
            return;
        }
        // The place under the pointer stays there.
        let held = around.map(|at| (at, self.point_at(at)));
        self.zoom = zoom;
        if let Some((at, before)) = held {
            let after = self.point_at(at);
            self.center = (self.center.0 + before.0 - after.0, self.center.1 + before.1 - after.1);
        }
        self.settle(cx);
    }

    fn go(&mut self, place: Point, zoom: u8, cx: &mut Context<Self>) {
        self.center = place.project();
        self.zoom = zoom.clamp(1, FAR);
        self.settle(cx);
    }

    /// The tiles in view, nearest to the middle first, and where each goes. The world repeats sideways.
    fn visible(&self) -> Vec<(Tile, f32, f32)> {
        let (corner, area) = (self.corner(), self.area.get().size);
        let count = 1i64 << self.zoom;
        let range = |start: f64, length: Pixels| (start / SIDE).floor() as i64..=((start + f64::from(length)) / SIDE).floor() as i64;
        let mut tiles = Vec::new();
        for y in range(corner.1, area.height).filter(|y| (0..count).contains(y)) {
            for x in range(corner.0, area.width) {
                tiles.push(((self.zoom, x.rem_euclid(count) as u32, y as u32), (x as f64 * SIDE - corner.0) as f32, (y as f64 * SIDE - corner.1) as f32));
            }
        }
        let (mx, my) = ((f32::from(area.width) - SIDE as f32) / 2., (f32::from(area.height) - SIDE as f32) / 2.);
        tiles.sort_by(|a, b| (a.1 - mx).hypot(a.2 - my).total_cmp(&(b.1 - mx).hypot(b.2 - my)));
        tiles
    }

    /// Loads the tiles in view that aren't there yet: from the disk, then from OpenStreetMap.
    fn load(&mut self, cx: &mut Context<Self>) {
        self.seen = self.area.get();
        if self.seen.size.width <= px(0.) {
            return;
        }
        let mut wanted: Vec<Tile> = self.visible().into_iter().map(|(tile, ..)| tile).filter(|tile| !self.tiles.contains_key(tile)).collect();
        let mut seen = std::collections::HashSet::new();
        wanted.retain(|tile| seen.insert(*tile));
        if wanted.is_empty() {
            self.loading = Task::ready(());
            return;
        }
        // A new view replaces this task, which also ends its download.
        self.loading = cx.spawn(async move |this, cx| {
            let from_disk = cx.background_spawn(async move {
                let mut ready = Vec::new();
                let mut missing = Vec::new();
                for tile in wanted {
                    match geo::cached_tile(tile).and_then(|(path, old)| Some((decode(&path)?, old))) {
                        Some((picture, old)) => {
                            ready.push((tile, picture));
                            if old {
                                missing.push(tile);
                            }
                        }
                        None => missing.push(tile),
                    }
                }
                (ready, missing)
            });
            let (ready, missing) = from_disk.await;
            let _ = this.update(cx, |this, cx| this.keep(ready, cx));
            if missing.is_empty() {
                return;
            }
            // Views that only pass by while dragging or zooming aren't asked for.
            cx.background_executor().timer(Duration::from_millis(220)).await;
            enum News {
                Tile(Tile, PathBuf),
                End(anyhow::Result<()>),
            }
            let (tx, news) = async_channel::unbounded();
            let started: anyhow::Result<Download> = geo::fetch_tiles(
                &missing,
                {
                    let tx = tx.clone();
                    move |tile, path| _ = tx.send_blocking(News::Tile(tile, path))
                },
                move |end| _ = tx.send_blocking(News::End(end)),
            );
            let _download = match started {
                Ok(download) => download,
                Err(err) => {
                    let _ = this.update(cx, |this, cx| {
                        this.trouble = Some(format!("{err:#}").into());
                        cx.notify();
                    });
                    return;
                }
            };
            while let Ok(news) = news.recv().await {
                match news {
                    News::Tile(tile, path) => {
                        let Some(picture) = cx.background_spawn(async move { decode(&path) }).await else { continue };
                        let _ = this.update(cx, |this, cx| this.keep(vec![(tile, picture)], cx));
                    }
                    News::End(end) => {
                        let _ = this.update(cx, |this, cx| {
                            this.trouble = end.err().map(|err| format!("{err:#}").into());
                            cx.notify();
                        });
                    }
                }
            }
        });
    }

    fn keep(&mut self, tiles: Vec<(Tile, Arc<RenderImage>)>, cx: &mut Context<Self>) {
        for (tile, picture) in tiles {
            if let Some(old) = self.tiles.insert(tile, picture) {
                cx.drop_image(old, None);
            }
        }
        if self.tiles.len() > KEPT {
            let shown: std::collections::HashSet<Tile> = self.visible().into_iter().map(|(tile, ..)| tile).collect();
            let gone: Vec<Tile> = self.tiles.keys().filter(|tile| !shown.contains(*tile)).copied().take(self.tiles.len() - KEPT / 2).collect();
            for tile in gone {
                if let Some(old) = self.tiles.remove(&tile) {
                    cx.drop_image(old, None);
                }
            }
        }
        cx.notify();
    }

    fn search(&mut self, cx: &mut Context<Self>) {
        let typed = self.search.read(cx).text().trim().to_string();
        self.found.clear();
        if typed.is_empty() {
            return;
        }
        if let Some(place) = geo::parse(&typed) {
            self.choose(place, None, cx);
            return;
        }
        self.searching = true;
        let found = cx.background_spawn(async move { geo::search(&typed, 6) });
        self.looking = cx.spawn(async move |this, cx| {
            let found = found.await;
            let _ = this.update(cx, |this, cx| {
                this.searching = false;
                match found {
                    Ok(places) if places.is_empty() => toast_error("Nothing found with that name", cx),
                    Ok(mut places) if places.len() == 1 => {
                        let place = places.remove(0);
                        this.choose(place.point, Some(place.name), cx);
                    }
                    Ok(places) => this.found = places,
                    Err(err) => toast_error(format!("{err:#}"), cx),
                }
                cx.notify();
            });
        });
        cx.notify();
    }

    fn choose(&mut self, place: Point, name: Option<String>, cx: &mut Context<Self>) {
        self.found.clear();
        self.pin = Some(place);
        self.pin_name = name.map(SharedString::from);
        if self.tab == TABS[2] {
            self.tab = TABS[0];
        }
        self.go(place, self.zoom.max(13), cx);
    }

    fn click(&mut self, at: Spot<Pixels>, cx: &mut Context<Self>) {
        if !self.found.is_empty() {
            self.found.clear();
            return cx.notify();
        }
        let (x, y) = self.point_at(at);
        let place = Point::unproject(x, y);
        if self.tab == TABS[1] {
            self.path.push(place);
        } else {
            (self.pin, self.pin_name) = (Some(place), None);
            self.tab = TABS[0];
        }
        cx.notify();
    }

    fn look_up(&mut self, cx: &mut Context<Self>) {
        let lines: Vec<String> = self.list.read(cx).text().lines().map(str::trim).filter(|line| !line.is_empty()).map(str::to_string).collect();
        if lines.len() > MOST {
            return toast_error(format!("This looks up {MOST} lines at a time. The list has {}", lines.len()), cx);
        }
        self.rows.clear();
        self.progress = Some((0, lines.len()));
        self.batch = cx.spawn(async move |this, cx| {
            for (i, line) in lines.into_iter().enumerate() {
                let asked = line.clone();
                let answer = cx
                    .background_spawn(async move {
                        match geo::parse(&asked) {
                            Some(place) => geo::address(place).map(|found| (Some(place), found.map(|found| found.name))),
                            None => geo::search(&asked, 1).map(|mut found| if found.is_empty() { (None, None) } else { (Some(found[0].point), Some(found.remove(0).name)) }),
                        }
                    })
                    .await;
                let row = match answer {
                    Ok((place, name)) => {
                        let (lat, lon) = place.map_or(Default::default(), |place| (format!("{:.6}", place.lat), format!("{:.6}", place.lon)));
                        [line, lat, lon, name.unwrap_or_else(|| "Not found".into())]
                    }
                    Err(err) => [line, String::new(), String::new(), format!("{err:#}")],
                };
                let alive = this.update(cx, |this, cx| {
                    this.rows.push(row);
                    this.progress = this.progress.map(|(_, total)| (i + 1, total));
                    cx.notify();
                });
                if alive.is_err() {
                    return;
                }
            }
            let _ = this.update(cx, |this, cx| {
                this.progress = None;
                cx.notify();
            });
        });
        cx.notify();
    }

    fn csv(&self) -> Vec<u8> {
        let mut writer = csv::Writer::from_writer(Vec::new());
        let _ = writer.write_record(["input", "latitude", "longitude", "address"]);
        for row in &self.rows {
            let _ = writer.write_record(row);
        }
        writer.into_inner().unwrap_or_default()
    }

    fn map(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let (area, seen) = (self.area.clone(), self.seen);
        let view = cx.entity();
        // Learns its size while painting, and asks for tiles again when that changed.
        let measure = canvas(
            move |bounds, window, _| {
                area.set(bounds);
                if bounds.size != seen.size {
                    window.on_next_frame(move |_, cx| view.update(cx, |this, cx| this.settle(cx)));
                }
            },
            |_, (), _, _| {},
        )
        .absolute()
        .size_full();
        let tiles = self.visible().into_iter().filter_map(|(tile, x, y)| {
            let picture = self.tiles.get(&tile)?.clone();
            Some(img(picture).absolute().left(px(x)).top(px(y)).size(px(SIDE as f32)))
        });
        let mut overlay: Vec<AnyElement> = Vec::new();
        if self.tab == TABS[1] {
            let spots: Vec<(f32, f32)> = self.path.iter().map(|place| self.spot(*place)).collect();
            let color = t.accent;
            let line = spots.clone();
            overlay.push(
                canvas(
                    |_, _, _| {},
                    move |bounds, (), window, _| {
                        let mut path = PathBuilder::stroke(px(3.));
                        for (i, (x, y)) in line.iter().enumerate() {
                            let at = bounds.origin + point(px(*x), px(*y));
                            if i == 0 { path.move_to(at) } else { path.line_to(at) }
                        }
                        if line.len() > 1 && let Ok(path) = path.build() {
                            window.paint_path(path, color);
                        }
                    },
                )
                .absolute()
                .size_full()
                .into_any_element(),
            );
            overlay.extend(spots.into_iter().map(|(x, y)| div().absolute().left(px(x - 6.)).top(px(y - 6.)).size(px(12.)).rounded_full().bg(white()).border_3().border_color(color).into_any_element()));
        } else if let Some(pin) = self.pin {
            let (x, y) = self.spot(pin);
            overlay.push(div().absolute().left(px(x - 15.)).top(px(y - 28.)).child(icon("map-pin", 30., t.red)).into_any_element());
            overlay.push(div().absolute().left(px(x - 3.)).top(px(y - 3.)).size(px(6.)).rounded_full().bg(t.red).into_any_element());
        }
        let zoom = |id: &'static str, name: &'static str, by: i8| {
            div()
                .id(id)
                .size(px(32.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(10.))
                .bg(t.popover)
                .shadow(shadow(t, 1., 5.))
                .cursor_pointer()
                .child(icon(name, 16., t.text))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, _, cx| this.zoom_by(by, None, cx)))
        };
        let credit = div()
            .id("credit")
            .absolute()
            .bottom(px(0.))
            .right(px(0.))
            .px(px(8.))
            .py(px(3.))
            .rounded_tl(px(8.))
            .bg(white().opacity(0.85))
            .text_color(gpui::black())
            .text_size(px(11.))
            .cursor_pointer()
            .child("© OpenStreetMap contributors")
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(|_, _, cx| cx.open_url("https://www.openstreetmap.org/copyright"));
        div()
            .id("map")
            .relative()
            .flex_1()
            .min_h(px(0.))
            .overflow_hidden()
            .rounded(px(16.))
            .bg(t.inset)
            .cursor_crosshair()
            .child(measure)
            .children(tiles)
            .children(overlay)
            .child(div().absolute().top(px(12.)).right(px(12.)).flex().flex_col().gap(px(6.)).child(zoom("zoom-in", "plus", 1)).child(zoom("zoom-out", "minus", -1)))
            .child(credit)
            .children(self.trouble.clone().map(|why| {
                div().absolute().left(px(12.)).bottom(px(12.)).max_w(px(460.)).px(px(12.)).py(px(8.)).rounded(px(12.)).bg(t.popover).shadow(shadow(t, 2., 8.)).child(small(why, t.orange))
            }))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, event: &MouseDownEvent, _, cx| {
                if event.click_count == 2 && this.tab != TABS[1] {
                    this.zoom_by(1, Some(event.position), cx);
                }
                this.press = Some((event.position, this.center, event.click_count > 1 && this.tab != TABS[1]));
                cx.stop_propagation();
            }))
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                let Some((from, center, moved)) = &mut this.press else { return };
                if event.pressed_button != Some(MouseButton::Left) {
                    this.press = None;
                    return;
                }
                let by = event.position - *from;
                *moved |= f32::from(by.x).hypot(f32::from(by.y)) > 4.;
                if *moved {
                    let center = *center;
                    let world = this.world();
                    this.center = (center.0 - f64::from(by.x) / world, center.1 - f64::from(by.y) / world);
                    let half = (f64::from(this.area.get().size.height) / 2. / world).min(0.5);
                    this.center.1 = this.center.1.clamp(half, 1. - half);
                    this.load(cx);
                    cx.notify();
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, event: &MouseUpEvent, _, cx| {
                if let Some((_, _, false)) = this.press.take() {
                    this.click(event.position, cx);
                }
            }))
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| {
                // Touchpads send many small steps, wheels a few big ones.
                this.wheel += f32::from(event.delta.pixel_delta(px(20.)).y);
                if this.wheel.abs() >= 40. {
                    let by = if this.wheel > 0. { 1 } else { -1 };
                    this.wheel = 0.;
                    this.zoom_by(by, Some(event.position), cx);
                }
                cx.stop_propagation();
            }))
    }

    fn search_bar(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .relative()
            .pb(px(10.))
            .flex()
            .items_center()
            .gap(px(8.))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .h(px(34.))
                    .px(px(13.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .rounded_full()
                    .bg(t.inset)
                    .text_size(px(13.))
                    .child(icon("search", 15., t.text_soft))
                    .child(div().flex_1().overflow_hidden().child(self.search.clone())),
            )
            .child(button("search-place", if self.searching { "Searching…" } else { "Search" }).disabled(self.searching).on_click(cx.listener(|this, _, _, cx| this.search(cx))))
            .when(!self.found.is_empty(), |d| {
                d.child(gpui::deferred(
                    div()
                        .occlude()
                        .absolute()
                        .top(px(40.))
                        .left(px(0.))
                        .w(px(640.))
                        .p(px(5.))
                        .rounded(px(14.))
                        .bg(t.popover)
                        .border_1()
                        .border_color(t.card_border)
                        .shadow(shadow(t, 8., 26.))
                        .children(self.found.iter().enumerate().map(|(i, place)| {
                            let hover = t.control;
                            let place = place.clone();
                            div()
                                .id(("place", i))
                                .px(px(10.))
                                .py(px(8.))
                                .rounded(px(9.))
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover))
                                .text_size(px(13.))
                                .line_height(px(18.))
                                .child(place.name.clone())
                                .on_click(cx.listener(move |this, _, _, cx| this.choose(place.point, Some(place.name.clone()), cx)))
                        })),
                ))
            })
    }

    fn pick_panel(&self, t: &Theme) -> AnyElement {
        let Some(pin) = self.pin else {
            return small("Click the map to get a place’s coordinates. Drag to move, scroll to zoom.", t.text_soft).text_size(px(13.)).line_height(px(18.)).into_any_element();
        };
        div()
            .flex()
            .flex_col()
            .children(self.pin_name.clone().map(|name| small(name, t.text_soft).pb(px(10.))))
            .children(pin.formats().into_iter().enumerate().map(|(i, (name, value))| {
                let text = value.clone();
                div()
                    .py(px(8.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .border_b_1()
                    .border_color(t.separator)
                    .child(div().flex_1().min_w(px(0.)).child(small(name, t.text_soft)).child(div().pt(px(2.)).font_family(MONO).text_size(px(12.)).truncate().child(value)))
                    .child(button(("copy-format", i), "").icon("copy").on_click(move |_, _, cx| copy(text.clone(), cx)))
            }))
            .into_any_element()
    }

    fn measure_panel(&self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let steps: Vec<f64> = self.path.windows(2).map(|pair| pair[0].distance(pair[1])).collect();
        let total = geo::length(steps.iter().sum());
        let (number, unit) = total.split_once(' ').unwrap_or((&total, ""));
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(small("Click points on the map to measure between them.", t.text_soft))
            .child(figure(number.to_string(), unit.to_string(), 40., t))
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(button("undo-point", "Undo").icon("undo-2").disabled(self.path.is_empty()).on_click(cx.listener(|this, _, _, cx| {
                        this.path.pop();
                        cx.notify();
                    })))
                    .child(button("clear-points", "Clear").disabled(self.path.is_empty()).on_click(cx.listener(|this, _, _, cx| {
                        this.path.clear();
                        cx.notify();
                    })))
                    .child(button("copy-distance", "Copy").icon("copy").disabled(steps.is_empty()).on_click(move |_, _, cx| copy(total.clone(), cx))),
            )
            .children((steps.len() > 1).then(|| {
                div().children(steps.iter().enumerate().map(|(i, step)| {
                    div().py(px(6.)).flex().justify_between().border_b_1().border_color(t.separator).child(small(format!("{} → {}", i + 1, i + 2), t.text_soft)).child(small(geo::length(*step), t.text))
                }))
            }))
            .into_any_element()
    }

    fn list_panel(&self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let empty = self.list.read(cx).text().trim().is_empty();
        let run = match self.progress {
            Some(_) => button("stop-list", "Stop").on_click(cx.listener(|this, _, _, cx| {
                (this.batch, this.progress) = (Task::ready(()), None);
                cx.notify();
            })),
            None => button("run-list", "Look Up").primary().disabled(empty).on_click(cx.listener(|this, _, _, cx| this.look_up(cx))),
        };
        let done = !self.rows.is_empty() && self.progress.is_none();
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(div().h(px(170.)).rounded(px(12.)).bg(t.inset).p(px(10.)).text_size(px(13.)).child(self.list.clone()))
            .child(small("Addresses get coordinates and coordinates get an address, one line a second.", t.text_soft))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.))
                    .child(run)
                    .child(button("copy-list", "Copy CSV").disabled(!done).on_click(cx.listener(|this, _, _, cx| copy(String::from_utf8_lossy(&this.csv()).into_owned(), cx))))
                    .child(button("save-list", "Save").icon("save").disabled(!done).on_click(cx.listener(|this, _, _, cx| save_result("Coordinates.csv", &this.csv(), cx))))
                    .children(self.progress.map(|(done, total)| small(format!("{done} / {total}"), t.text_soft))),
            )
            .children(self.rows.iter().enumerate().map(|(i, [asked, lat, lon, name])| {
                let place = lat.parse().ok().zip(lon.parse().ok()).and_then(|(lat, lon)| Point::new(lat, lon));
                let title = name.clone();
                div()
                    .id(("row", i))
                    .py(px(7.))
                    .border_b_1()
                    .border_color(t.separator)
                    .child(small(asked.clone(), t.text).truncate())
                    .when(!lat.is_empty(), |d| d.child(small(format!("{lat}, {lon}"), t.text_soft)))
                    .child(small(if name == "Not found" { crate::i18n::tr("Not found") } else { name.clone().into() }, if lat.is_empty() || name == "Not found" { t.orange } else { t.text_soft }))
                    .when_some(place, |d, place| d.cursor_pointer().on_click(cx.listener(move |this, _, _, cx| this.choose(place, Some(title.clone()), cx))))
            }))
            .into_any_element()
    }
}

impl Render for MapView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        let view = cx.entity();
        let tabs = segments("map-tab", &TABS, self.tab, false, &t, move |tab, _, cx| {
            view.update(cx, |this, cx| {
                this.tab = tab;
                this.found.clear();
                cx.notify();
            })
        });
        let panel = match self.tab {
            "Measure" => self.measure_panel(&t, cx),
            "List" => self.list_panel(&t, cx),
            _ => self.pick_panel(&t),
        };
        let side = card(&t)
            .w(px(338.))
            .flex_none()
            .p(px(17.))
            .flex()
            .flex_col()
            .gap(px(13.))
            .child(div().flex().items_center().justify_between().child(heading("Coordinates")).child(tabs))
            .child(div().id("map-panel").flex_1().min_h(px(0.)).overflow_y_scroll().child(panel))
            .child(small("Goes online. The map and place search come from OpenStreetMap, which sees the areas you view and what you search for. Nothing else is sent.", t.text_soft));
        let main = card(&t).flex_1().min_w(px(0.)).p(px(11.)).flex().flex_col().child(self.search_bar(&t, cx)).child(self.map(&t, cx));
        tool_page(self.tool, &t, cx).child(div().flex_1().min_h(px(0.)).flex().gap(GAP).child(main).child(side))
    }
}
