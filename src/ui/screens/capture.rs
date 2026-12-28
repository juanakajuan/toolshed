//! Screenshot and Capture Text: both hide the window, take a picture of the screen and work on it.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui::{
    AnyWindowHandle, Bounds, Context, CursorStyle, Entity, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, ObjectFit, Pixels, Point, Task, Window, canvas, div,
    img, point, prelude::*, px, retain_all,
};
use tempfile::TempDir;

use crate::catalog::Tool;
use crate::format;
use crate::jobs::free_path;
use crate::options::{Group, Opt, Opts};
use crate::store::{OutputKind, Store};
use crate::theme::theme;
use crate::tools::capture::{Area, Target, copy_image, preview, raise_on_kde, read_picture, scroll_capture, shoot};
use crate::ui::editor::{Editor, Mode};
use crate::ui::home::{empty_state, tool_page};
use crate::ui::options_panel::OptionsPanel;
use crate::ui::widgets::{GAP, SIDEBAR, button, card, copy, heading, save_result, small, toast, toast_error};

/// Runs slow work on a thread of its own. Waiting for a person can take minutes, which would
/// hold up a shared worker.
pub fn aside<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> impl Future<Output = T> {
    let (tx, rx) = async_channel::bounded(1);
    std::thread::spawn(move || tx.send_blocking(work()));
    async move { rx.recv().await.expect("the thread sends its result") }
}

/// How long the desktop takes to fade out a minimized window.
const FADE: Duration = Duration::from_millis(450);

const DELAYS: &[&str] = &["None", "3 seconds", "5 seconds", "10 seconds"];

fn delay(opts: &Opts) -> Duration {
    let seconds = opts.get("delay").split(' ').next().and_then(|n| n.parse().ok()).unwrap_or(0);
    Duration::from_secs(seconds)
}

pub fn show_window(window: AnyWindowHandle, cx: &mut gpui::AsyncApp) {
    let _ = window.update(cx, |_, window, _| window.activate_window());
    cx.background_executor().spawn(async { raise_on_kde() }).detach();
}

static SHOT_OPTIONS: &[Group] = &[
    Group {
        title: "",
        opts: &[
            Opt::menu("target", "Capture", &["Area", "Window", "This display", "All displays", "Scrolling page"], 0),
            Opt::menu("delay", "Delay", DELAYS, 0),
            Opt::toggle("pointer", "Include the pointer", false).when(|o| o.get("target") != "Scrolling page"),
            Opt::toggle("hide", "Hide Toolshed first", true),
        ],
        note: "Area lets you drag over a part of the screen. On KDE, press Enter to take it. Window lets you click one. Press Escape to cancel.",
    },
    Group {
        title: "",
        opts: &[Opt::seg("format", "Save as", &["PNG", "JPEG"], 0)],
        note: "Scrolling page takes pictures while you scroll and joins them into one tall image. You pick the part that scrolls first.",
    },
];

/// A finished picture in the temporary folder.
struct Shot {
    path: PathBuf,
    /// What the screen shows. The same picture, or a smaller one.
    shown: PathBuf,
    size: (u32, u32),
}

enum Phase {
    Idle,
    Waiting,
    /// Choosing which part of the display scrolls.
    Picking { shot: Shot, area: Option<(Point<f32>, Point<f32>)>, dragging: bool },
    Scrolling(Arc<AtomicBool>),
}

pub struct ScreenshotView {
    tool: &'static Tool,
    options: Entity<OptionsPanel>,
    phase: Phase,
    shot: Option<Shot>,
    folder: Option<Arc<TempDir>>,
    count: usize,
    picture: Rc<Cell<Bounds<Pixels>>>,
    work: Task<()>,
}

impl ScreenshotView {
    pub fn new(tool: &'static Tool, cx: &mut Context<Self>) -> Self {
        let options = cx.new(|cx| OptionsPanel::new("Options", "Used for the next picture.", SHOT_OPTIONS, cx));
        cx.observe(&options, |_, _, cx| cx.notify()).detach();
        Self { tool, options, phase: Phase::Idle, shot: None, folder: tempfile::tempdir().ok().map(Arc::new), count: 0, picture: Rc::default(), work: Task::ready(()) }
    }

    /// New names for a picture and its preview, so the image cache never shows an old one.
    fn paths(&mut self) -> Option<(Arc<TempDir>, PathBuf, PathBuf)> {
        let folder = self.folder.clone()?;
        self.count += 1;
        let (path, shown) = (folder.path().join(format!("{}.png", self.count)), folder.path().join(format!("{}-shown.png", self.count)));
        Some((folder, path, shown))
    }

    fn take(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let opts = self.options.read(cx).opts().clone();
        let scrolling = opts.get("target") == "Scrolling page";
        let target = match opts.get("target") {
            "Area" => Target::Area,
            "Window" => Target::Window,
            "All displays" => Target::Desktop,
            _ => Target::Display,
        };
        let pointer = opts.on("pointer") && !scrolling;
        let Some((folder, path, shown)) = self.paths() else { return toast_error("There is no room for temporary files", cx) };
        let hide = opts.on("hide");
        if hide {
            window.minimize_window();
        }
        let handle = window.window_handle();
        self.phase = Phase::Waiting;
        let wait = delay(&opts).max(if hide { FADE } else { Duration::ZERO });
        self.work = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let result = aside(move || {
                let _folder = folder;
                anyhow::Ok(if shoot(target, pointer, &path)? { Some(Shot { size: preview(&path, &shown)?, path, shown }) } else { None })
            })
            .await;
            if hide {
                show_window(handle, cx);
            }
            let _ = this.update(cx, |this, cx| {
                this.phase = Phase::Idle;
                match result {
                    Ok(Some(shot)) if scrolling => this.phase = Phase::Picking { shot, area: None, dragging: false },
                    Ok(Some(shot)) => this.shot = Some(shot),
                    Ok(None) => {}
                    Err(err) => toast_error(format!("{err:#}"), cx),
                }
                cx.notify();
            });
        });
        cx.notify();
    }

    fn scroll(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Phase::Picking { shot, area, .. } = &self.phase else { return };
        let (w, h) = shot.size;
        // The picked corners are shares of the picture, from 0 to 1.
        let area = area.map_or(Area { x: 0, y: 0, width: w, height: h }, |(a, b)| {
            let at = |share: f32, side: u32| (share * side as f32).round() as u32;
            let (x, y) = (at(a.x.min(b.x), w), at(a.y.min(b.y), h));
            Area { x, y, width: at(a.x.max(b.x), w) - x, height: at(a.y.max(b.y), h) - y }
        });
        if area.width < 60 || area.height < 100 {
            return toast_error("That part is too small. Drag over the whole part that scrolls", cx);
        }
        let Some((folder, path, shown)) = self.paths() else { return };
        window.minimize_window();
        let handle = window.window_handle();
        let stop = Arc::new(AtomicBool::new(false));
        self.phase = Phase::Scrolling(stop.clone());
        self.work = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(FADE).await;
            let result = aside(move || {
                let done = scroll_capture(area, folder.path(), &path, &stop)?;
                anyhow::Ok(match done {
                    Some(done) => Some((Shot { size: preview(&path, &shown)?, path, shown }, done)),
                    None => None,
                })
            })
            .await;
            show_window(handle, cx);
            let _ = this.update(cx, |this, cx| {
                this.phase = Phase::Idle;
                match result {
                    Ok(Some((shot, done))) => {
                        this.shot = Some(shot);
                        if done.joined == 1 {
                            toast_error("Nothing scrolled, so this is a single picture. Scroll the page yourself while Toolshed is hidden", cx);
                        } else if done.cut {
                            toast_error("The page moved too fast near the end, so the last part is missing. Try again and scroll more slowly", cx);
                        } else {
                            toast(format!("Joined {} pictures", done.joined), None, cx);
                        }
                    }
                    Ok(None) => {}
                    Err(err) => toast_error(format!("{err:#}"), cx),
                }
                cx.notify();
            });
        });
        cx.notify();
    }

    fn copy(&mut self, cx: &mut Context<Self>) {
        let Some(shot) = &self.shot else { return };
        let path = shot.path.clone();
        cx.spawn(async move |_, cx| {
            let result = aside(move || copy_image(&path)).await;
            cx.update(|cx| match result {
                Ok(()) => toast("Copied", None, cx),
                Err(err) => toast_error(format!("{err:#}"), cx),
            });
        })
        .detach();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let Some(shot) = &self.shot else { return };
        let jpeg = self.options.read(cx).opts().get("format") == "JPEG";
        let (path, root) = (shot.path.clone(), Store::get(cx).destination_for(OutputKind::Images));
        cx.spawn(async move |_, cx| {
            let result = aside(move || {
                std::fs::create_dir_all(&root)?;
                let dest = free_path(&root, &format!("Screenshot {}.{}", chrono::Local::now().format("%Y-%m-%d %H.%M.%S"), if jpeg { "jpg" } else { "png" }));
                if jpeg {
                    let made = std::process::Command::new("magick").arg(&path).args(["-quality", "92"]).arg(&dest).output().map_err(|err| crate::jobs::missing_program("magick", err))?;
                    if !made.status.success() {
                        anyhow::bail!("ImageMagick could not write the JPEG");
                    }
                } else {
                    std::fs::copy(&path, &dest)?;
                }
                anyhow::Ok(dest)
            })
            .await;
            cx.update(|cx| match result {
                Ok(path) => toast(format!("Saved to {}", format::tilde(&path)), Some(path), cx),
                Err(err) => toast_error(format!("{err:#}"), cx),
            });
        })
        .detach();
    }

    /// Where a point in the window is on the picture, as shares from 0 to 1.
    fn on_picture(&self, at: Point<Pixels>) -> Option<Point<f32>> {
        let bounds = self.picture.get();
        (bounds.size.width > px(0.) && bounds.size.height > px(0.))
            .then(|| point(((at.x - bounds.left()) / bounds.size.width).clamp(0., 1.), ((at.y - bounds.top()) / bounds.size.height).clamp(0., 1.)))
    }

    fn picker(&self, shot: &Shot, area: Option<(Point<f32>, Point<f32>)>, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        // The picture has to fit the card at a known size, so clicks can be placed on it.
        let view = window.viewport_size();
        let (w, h) = (shot.size.0 as f32, shot.size.1 as f32);
        let scale = ((f32::from(view.width) - 440.) / w).min((f32::from(view.height) - 280.) / h).max(0.01);
        let store = self.picture.clone();
        div()
            .relative()
            .w(px(w * scale))
            .h(px(h * scale))
            .cursor(CursorStyle::Crosshair)
            .child(img(shot.shown.clone()).size_full().object_fit(ObjectFit::Fill))
            .child(canvas(move |bounds, _, _| store.set(bounds), |_, (), _, _| {}).absolute().top_0().left_0().size_full())
            .when_some(area, |d, (a, b)| {
                d.child(
                    div()
                        .absolute()
                        .left(gpui::relative(a.x.min(b.x)))
                        .top(gpui::relative(a.y.min(b.y)))
                        .w(gpui::relative((a.x - b.x).abs()))
                        .h(gpui::relative((a.y - b.y).abs()))
                        .border_2()
                        .border_color(t.accent)
                        .bg(t.accent_soft),
                )
            })
            .on_mouse_down(MouseButton::Left, cx.listener(|this, event: &MouseDownEvent, _, cx| {
                let at = this.on_picture(event.position);
                if let (Phase::Picking { area, dragging, .. }, Some(at)) = (&mut this.phase, at) {
                    *area = Some((at, at));
                    *dragging = true;
                    cx.notify();
                }
            }))
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                let at = this.on_picture(event.position);
                if let (Phase::Picking { area: Some((_, end)), dragging, .. }, Some(at)) = (&mut this.phase, at)
                    && *dragging
                {
                    *dragging = event.pressed_button == Some(MouseButton::Left);
                    if *dragging {
                        *end = at;
                    }
                    cx.notify();
                }
            }))
    }
}

impl Drop for ScreenshotView {
    fn drop(&mut self) {
        if let Phase::Scrolling(stop) = &self.phase {
            stop.store(true, Ordering::Relaxed);
        }
    }
}

impl Render for ScreenshotView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        let busy = !matches!(self.phase, Phase::Idle);
        let has_shot = self.shot.is_some() && !busy;
        let bar = |title: String, note: String| {
            div().h(px(38.)).flex_none().pb(px(9.)).pl(px(7.)).flex().items_center().gap(px(8.)).child(heading(title)).child(small(note, t.text_faint).pt(px(2.))).child(div().flex_1())
        };
        let (bar, body) = match &self.phase {
            Phase::Picking { shot, area, .. } => (
                bar("Drag over the part that scrolls".into(), String::new())
                    .child(button("cancel", "Cancel").on_click(cx.listener(|this, _, _, cx| {
                        this.phase = Phase::Idle;
                        cx.notify();
                    })))
                    .child(button("scroll", "Start Scrolling").primary().on_click(cx.listener(|this, _, window, cx| this.scroll(window, cx)))),
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(10.))
                    .child(self.picker(shot, *area, window, cx))
                    .child(small("Then press Start Scrolling. Toolshed hides, and you scroll the page slowly. Rest for 3 seconds to finish.", t.text_soft))
                    .into_any_element(),
            ),
            Phase::Scrolling(stop) => {
                let stop = stop.clone();
                (
                    bar("Scrolling page".into(), String::new()).child(button("stop", "Finish").primary().on_click(move |_, _, _| stop.store(true, Ordering::Relaxed))),
                    empty_state("scroll-text", "Scroll the page slowly", "It ends by itself when the page rests for 3 seconds.", &t).into_any_element(),
                )
            }
            phase => {
                let note = self.shot.as_ref().filter(|_| has_shot).map(|shot| format!("{} × {}", shot.size.0, shot.size.1)).unwrap_or_default();
                let bar = bar("Picture".into(), note)
                    .child(button("discard", "Discard").icon("trash-2").disabled(!has_shot).on_click(cx.listener(|this, _, _, cx| {
                        if let Some(shot) = this.shot.take() {
                            let _ = std::fs::remove_file(shot.path);
                            let _ = std::fs::remove_file(shot.shown);
                        }
                        cx.notify();
                    })))
                    .child(button("save", "Save").icon("save").disabled(!has_shot).on_click(cx.listener(|this, _, _, cx| this.save(cx))))
                    .child(button("copy", "Copy").icon("copy").disabled(!has_shot).on_click(cx.listener(|this, _, _, cx| this.copy(cx))))
                    .child(button("take", "Take Screenshot").primary().icon("camera").disabled(busy).on_click(cx.listener(|this, _, window, cx| this.take(window, cx))));
                let body = match (&self.shot, phase) {
                    (_, Phase::Waiting) => empty_state(self.tool.icon, "Waiting for the picture", "Press Escape on the screen to cancel.", &t).into_any_element(),
                    // Tall pictures scroll. Others fit the card.
                    (Some(shot), _) if shot.size.1 > shot.size.0 * 2 => div()
                        .id("tall")
                        .size_full()
                        .overflow_y_scroll()
                        .flex()
                        .justify_center()
                        .child(img(shot.shown.clone()).w(px(520.)).h(px(520. * shot.size.1 as f32 / shot.size.0 as f32)).flex_none())
                        .into_any_element(),
                    (Some(shot), _) => img(shot.shown.clone()).size_full().object_fit(ObjectFit::ScaleDown).into_any_element(),
                    (None, _) => empty_state(self.tool.icon, "No picture yet", "Choose what to capture, then press Take Screenshot.", &t).into_any_element(),
                };
                (bar, body)
            }
        };
        let main = card(&t).flex_1().min_w(px(0.)).p(px(11.)).flex().flex_col().child(bar).child(
            // Images outside of a cache are never freed. This one goes with its picture or the page.
            div().image_cache(retain_all(("shot", self.count))).flex_1().min_h(px(0.)).rounded(px(16.)).bg(t.inset).p(px(12.)).flex().items_center().justify_center().overflow_hidden().child(body),
        );
        tool_page(self.tool, &t, cx).child(div().flex_1().min_h(px(0.)).flex().gap(GAP).child(main).child(card(&t).w(SIDEBAR).flex_none().child(self.options.clone())))
    }
}

// Capture Text

static TEXT_OPTIONS: &[Group] = &[
    Group {
        title: "",
        opts: &[Opt::text("lang", "Language", "eng", "eng")],
        note: "Three-letter codes, joined with + for several, like eng+deu. Each needs its tesseract-data package.",
    },
    Group {
        title: "",
        opts: &[
            Opt::toggle("copy", "Copy the text right away", true),
            Opt::toggle("lines", "Keep line breaks", true),
            Opt::menu("delay", "Delay", DELAYS, 0),
            Opt::toggle("hide", "Hide Toolshed first", true),
        ],
        note: "The text is read on this computer.",
    },
];

/// Joins the lines of each paragraph.
fn unwrap_lines(text: &str) -> String {
    text.split("\n\n").map(|part| part.split_whitespace().collect::<Vec<_>>().join(" ")).filter(|part| !part.is_empty()).collect::<Vec<_>>().join("\n\n")
}

pub struct CaptureTextView {
    tool: &'static Tool,
    options: Entity<OptionsPanel>,
    text: Entity<Editor>,
    /// What is going on, while something is.
    busy: Option<&'static str>,
    work: Task<()>,
}

impl CaptureTextView {
    pub fn new(tool: &'static Tool, cx: &mut Context<Self>) -> Self {
        let options = cx.new(|cx| OptionsPanel::new("Options", "Used for the next capture.", TEXT_OPTIONS, cx));
        let text = cx.new(|cx| Editor::new(Mode::Output, "The text shows up here", cx));
        Self { tool, options, text, busy: None, work: Task::ready(()) }
    }

    fn take(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let opts = self.options.read(cx).opts().clone();
        let hide = opts.on("hide");
        if hide {
            window.minimize_window();
        }
        let handle = window.window_handle();
        self.busy = Some("Drag over the text on your screen");
        let wait = delay(&opts).max(if hide { FADE } else { Duration::ZERO });
        self.work = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let shot = aside(|| {
                let folder = tempfile::tempdir()?;
                let path = folder.path().join("area.png");
                anyhow::Ok(shoot(Target::Area, false, &path)?.then_some((folder, path)))
            })
            .await;
            if hide {
                show_window(handle, cx);
            }
            let _ = this.update(cx, |this, cx| {
                this.busy = Some("Reading the text");
                cx.notify();
            });
            let read = opts.clone();
            let result = aside(move || match shot? {
                Some((_folder, path)) => read_picture(&path, read.get("lang").trim()).map(Some),
                None => anyhow::Ok(None),
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                this.busy = None;
                match result {
                    Ok(Some(text)) if text.is_empty() => toast_error("No text found in that area", cx),
                    Ok(Some(text)) => {
                        let text = if opts.on("lines") { text } else { unwrap_lines(&text) };
                        this.text.update(cx, |editor, cx| editor.set_text(&text, cx));
                        if opts.on("copy") {
                            copy(text, cx);
                        }
                    }
                    Ok(None) => {}
                    Err(err) => toast_error(format!("{err:#}"), cx),
                }
                cx.notify();
            });
        });
        cx.notify();
    }
}

impl Render for CaptureTextView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        let empty = self.text.read(cx).text().is_empty();
        let main = card(&t)
            .flex_1()
            .min_w(px(0.))
            .p(px(11.))
            .flex()
            .flex_col()
            .child(
                div()
                    .h(px(38.))
                    .flex_none()
                    .pb(px(9.))
                    .pl(px(7.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(heading("Text"))
                    .child(div().flex_1())
                    .child(button("save", "Save").icon("save").disabled(empty).on_click(cx.listener(|this, _, _, cx| save_result("Captured Text.txt", this.text.read(cx).text().to_string().as_bytes(), cx))))
                    .child(button("copy", "Copy").icon("copy").disabled(empty).on_click(cx.listener(|this, _, _, cx| copy(this.text.read(cx).text().to_string(), cx))))
                    .child(button("take", "Capture Text").primary().icon("scan-text").disabled(self.busy.is_some()).on_click(cx.listener(|this, _, window, cx| this.take(window, cx)))),
            )
            .child(div().flex_1().min_h(px(0.)).rounded(px(16.)).bg(t.inset).px(px(14.)).py(px(12.)).text_size(px(14.)).map(|d| match self.busy {
                None if !empty => d.child(self.text.clone()),
                busy => {
                    let (title, note) = match busy {
                        Some(title) => (title, "Press Escape on the screen to cancel."),
                        None => ("Copy text you can’t select", "Press Capture Text, then drag over words in a video, an image or a locked window."),
                    };
                    d.flex().items_center().justify_center().child(empty_state(self.tool.icon, title, note, &t))
                }
            }));
        tool_page(self.tool, &t, cx).child(div().flex_1().min_h(px(0.)).flex().gap(GAP).child(main).child(card(&t).w(SIDEBAR).flex_none().child(self.options.clone())))
    }
}
