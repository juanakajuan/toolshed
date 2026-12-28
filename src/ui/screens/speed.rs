//! The disk and network speed tests: a big number while it runs, then the results so far.

use std::path::PathBuf;

use chrono::{DateTime, Local};
use gpui::{Context, FontWeight, IntoElement, Task, Window, div, prelude::*, px};

use crate::catalog::Tool;
use crate::format::{self, tilde};
use crate::theme::{Theme, theme};
use crate::tools::system::disk;
use crate::tools::system::speed::{Event, Test, test_disk, test_network};
use crate::ui::home::tool_page;
use crate::ui::widgets::{GAP, SIDEBAR, bar, button, card, figure, heading, icon, pick_paths, segments, small, soft_card, toast_error};

pub struct Measure {
    key: &'static str,
    name: &'static str,
    icon: &'static str,
    note: &'static str,
    unit: Unit,
}

#[derive(Clone, Copy, PartialEq)]
enum Unit {
    /// Bytes per second.
    Disk,
    /// Bytes per second in 4 KB pieces, also worth counting as pieces.
    Small,
    /// Bits per second.
    Network,
    Milliseconds,
}

impl Unit {
    fn parts(self, value: f64) -> (String, &'static str) {
        let short = |value: f64| if value < 10. { format!("{value:.1}") } else { format!("{value:.0}") };
        match self {
            Self::Disk | Self::Small if value >= 1e9 => (format!("{:.2}", value / 1e9), "GB/s"),
            Self::Disk | Self::Small => (short(value / 1e6), "MB/s"),
            Self::Network if value >= 1e9 => (format!("{:.2}", value / 1e9), "Gbps"),
            Self::Network => (short(value / 1e6), "Mbps"),
            Self::Milliseconds => (short(value), "ms"),
        }
    }
}

pub struct SpeedSpec {
    disk: bool,
    measures: &'static [Measure],
    /// The two shown for each run in the history.
    main: [&'static str; 2],
    about: &'static str,
    about_title: &'static str,
    note: &'static str,
}

pub static DISK: SpeedSpec = SpeedSpec {
    disk: true,
    measures: &[
        Measure { key: "write", name: "Write", icon: "download", note: "Big files, one after another", unit: Unit::Disk },
        Measure { key: "read", name: "Read", icon: "upload", note: "Big files, one after another", unit: Unit::Disk },
        Measure { key: "random-read", name: "Small Reads", icon: "layers", note: "4 KB at random places", unit: Unit::Small },
        Measure { key: "random-write", name: "Small Writes", icon: "layers", note: "4 KB at random places", unit: Unit::Small },
    ],
    main: ["write", "read"],
    about_title: "What it measures",
    about: "The test goes straight to the disk, past the copy Linux keeps in memory, so these are the disk’s own numbers. Big reads and writes matter for copying files and video. Small ones matter for starting apps and for how quick the computer feels.\n\nAs a guide, a hard drive writes about 150 MB/s, a SATA SSD about 500 MB/s, and an NVMe SSD 1,500 MB/s or more. A disk behind a USB 2 cable stops at about 40 MB/s.",
    note: "Writes one test file, which has no name and is gone afterwards even if the test is stopped.",
};

pub static NETWORK: SpeedSpec = SpeedSpec {
    disk: false,
    measures: &[
        Measure { key: "latency", name: "Latency", icon: "timer", note: "Time there and back on a quiet line", unit: Unit::Milliseconds },
        Measure { key: "download", name: "Download", icon: "download", note: "How fast things arrive", unit: Unit::Network },
        Measure { key: "upload", name: "Upload", icon: "upload", note: "How fast you send", unit: Unit::Network },
        Measure { key: "loaded", name: "Latency Under Load", icon: "gauge", note: "The same trip while the line is full", unit: Unit::Milliseconds },
    ],
    main: ["download", "upload"],
    about_title: "What it measures",
    about: "Streaming in 4K needs about 25 Mbps, and a video call about 4 Mbps each way. Latency under load is what you feel in calls and games while someone else downloads. If it is far above the quiet number, your router lets big transfers crowd out everything else.\n\nWi-Fi is often the slowest part. Try again next to the router, or with a cable.",
    note: "This goes online, to speed.cloudflare.com, and only when you press the button. It uses up to 450 MB on a fast line. Cloudflare sees your internet address, as any site does.",
};

struct Run {
    at: DateTime<Local>,
    folder: String,
    values: Vec<(&'static str, f64)>,
}

pub struct SpeedView {
    tool: &'static Tool,
    spec: &'static SpeedSpec,
    folder: PathBuf,
    size: &'static str,
    /// The numbers of the run going on or just finished.
    values: Vec<(&'static str, f64)>,
    now: Option<(&'static str, f32)>,
    history: Vec<Run>,
    /// Dropping this stops the test.
    work: Option<Task<()>>,
}

impl SpeedView {
    pub fn new(tool: &'static Tool, spec: &'static SpeedSpec, files: Vec<PathBuf>, _: &mut Context<Self>) -> Self {
        let given = files.into_iter().find(|path| path.is_dir()).and_then(|path| std::path::absolute(path).ok());
        let folder = given.or_else(dirs::home_dir).unwrap_or_else(|| "/tmp".into());
        Self { tool, spec, folder, size: "1 GB", values: Vec::new(), now: None, history: Vec::new(), work: None }
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        self.values.clear();
        self.now = None;
        let test: Test = if self.spec.disk {
            let megabytes = match self.size {
                "256 MB" => 256,
                "4 GB" => 4096,
                _ => 1024,
            };
            test_disk(self.folder.clone(), megabytes)
        } else {
            test_network()
        };
        let folder = if self.spec.disk { tilde(&self.folder) } else { String::new() };
        self.work = Some(cx.spawn(async move |this, cx| {
            while let Ok(event) = test.events.recv().await {
                let more = this.update(cx, |this, cx| {
                    let more = match event {
                        Event::Reading(reading) => {
                            this.now = Some((reading.key, reading.progress));
                            match this.values.iter_mut().find(|(key, _)| *key == reading.key) {
                                Some((_, value)) => *value = reading.value,
                                None => this.values.push((reading.key, reading.value)),
                            }
                            true
                        }
                        Event::Finished(done) => {
                            this.now = None;
                            match done {
                                Ok(()) => this.history.insert(0, Run { at: Local::now(), folder: folder.clone(), values: this.values.clone() }),
                                Err(err) => {
                                    // Half a run is not a result.
                                    this.values.clear();
                                    toast_error(err, cx);
                                }
                            }
                            false
                        }
                    };
                    cx.notify();
                    more
                });
                if !matches!(more, Ok(true)) {
                    break;
                }
            }
            let _ = this.update(cx, |this, cx| {
                this.work = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        self.work = None;
        self.now = None;
        self.values.clear();
        cx.notify();
    }

    fn measure(&self, key: &str) -> &'static Measure {
        self.spec.measures.iter().find(|measure| measure.key == key).unwrap_or(&self.spec.measures[0])
    }

    fn value(&self, key: &str) -> Option<f64> {
        self.values.iter().find(|(other, _)| *other == key).map(|(_, value)| *value)
    }

    fn big(&self, t: &Theme) -> impl IntoElement {
        let running = self.work.is_some();
        let key = self.now.map_or(self.spec.main[0], |(key, _)| key);
        let measure = self.measure(key);
        let (number, unit) = self.value(key).map_or(("0".into(), measure.unit.parts(0.).1), |value| measure.unit.parts(value));
        let label = match (running, self.values.is_empty()) {
            (true, _) if self.now.is_none() => "Getting ready",
            (_, true) if !running => "Ready",
            _ => measure.name,
        };
        // Each part of the test fills an equal share of the bar.
        let count = self.spec.measures.len() as f32;
        let done = self.values.len().saturating_sub(1) as f32;
        let fraction = self.now.map_or(if self.values.is_empty() { 0. } else { 1. }, |(_, progress)| (done + progress) / count);
        card(t)
            .flex_none()
            .h(px(214.))
            .p(px(24.))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .child(div().flex().items_center().gap(px(7.)).child(icon(measure.icon, 15., t.text_soft)).child(small(label, t.text_soft).text_size(px(14.)).font_weight(FontWeight::MEDIUM)))
            .child(figure(number, unit, 72., t).pt(px(14.)))
            .child(div().w(px(420.)).pt(px(26.)).child(bar(fraction, t.accent, t.inset)))
    }

    fn results(&self, t: &Theme) -> impl IntoElement {
        div().flex().flex_none().gap(GAP).children(self.spec.measures.iter().map(|measure| {
            let active = self.now.is_some_and(|(key, _)| key == measure.key);
            let value = self.value(measure.key);
            let (number, unit) = value.map_or(("–".into(), ""), |value| measure.unit.parts(value));
            let note = match value {
                Some(value) if measure.unit == Unit::Small => format!("{} a second", format::thousands((value / 4096.) as u64)),
                _ => measure.note.into(),
            };
            soft_card(t)
                .flex_1()
                .min_w(px(0.))
                .p(px(16.))
                .when(active, |d| d.border_color(t.accent))
                .child(small(measure.name, t.text_soft).font_weight(FontWeight::MEDIUM))
                .child(figure(number, unit, 28., t).pt(px(8.)))
                .child(small(note, t.text_faint).truncate().pt(px(7.)))
        }))
    }

    fn past(&self, t: &Theme) -> impl IntoElement {
        let list = div().id("past").flex_1().min_h(px(0.)).overflow_y_scroll().pt(px(6.));
        card(t).flex_1().min_h(px(0.)).p(px(18.)).flex().flex_col().child(heading("This Session")).child(if self.history.is_empty() {
            list.child(small("Finished tests are listed here until you close Toolshed.", t.text_soft))
        } else {
            list.children(self.history.iter().map(|run| {
                let number = |key: &str| {
                    let measure = self.measure(key);
                    let (number, unit) = run.values.iter().find(|(other, _)| *other == key).map_or(("–".into(), ""), |(_, value)| measure.unit.parts(*value));
                    div().w(px(130.)).flex().gap(px(6.)).items_center().child(icon(measure.icon, 13., t.text_faint)).child(format!("{number} {unit}"))
                };
                div()
                    .h(px(38.))
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(12.))
                    .border_b_1()
                    .border_color(t.separator)
                    .text_size(px(13.))
                    .child(div().w(px(64.)).text_color(t.text_soft).child(run.at.format("%H:%M").to_string()))
                    .children(self.spec.main.iter().map(|key| number(key).font_weight(FontWeight::SEMIBOLD)))
                    .child(div().flex_1().min_w(px(0.)).truncate().text_color(t.text_soft).child(run.folder.clone()))
            }))
        })
    }
}

impl Render for SpeedView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        let running = self.work.is_some();
        let this = cx.entity();
        let options = self.spec.disk.then(|| {
            let free = disk(&self.folder).map(|disk| format!("{} free there", format::size(disk.free))).unwrap_or_default();
            card(&t)
                .flex_none()
                .p(px(17.))
                .child(heading("Test"))
                .child(
                    div()
                        .pt(px(12.))
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .child(div().flex_1().min_w(px(0.)).child(div().truncate().text_size(px(13.)).font_weight(FontWeight::MEDIUM).child(tilde(&self.folder))).child(small(free, t.text_soft)))
                        .child(button("folder", "Choose…").disabled(running).on_click(cx.listener(|_, _, _, cx| {
                            pick_paths(true, false, cx, |this: &mut Self, paths, cx| {
                                if let Some(folder) = paths.into_iter().next() {
                                    this.folder = folder;
                                    cx.notify();
                                }
                            })
                        }))),
                )
                .child(div().pt(px(12.)).flex().items_center().justify_between().text_size(px(13.)).child("Size").child(segments("size", &["256 MB", "1 GB", "4 GB"], self.size, false, &t, move |size, _, cx| {
                    this.update(cx, |this, cx| {
                        if this.work.is_none() {
                            this.size = size;
                            cx.notify();
                        }
                    })
                })))
        });
        let about = card(&t)
            .id("about")
            .flex_1()
            .min_h(px(0.))
            .overflow_y_scroll()
            .p(px(17.))
            .child(heading(self.spec.about_title))
            .children(self.spec.about.split("\n\n").map(|part| small(part, t.text_soft).line_height(px(17.)).pt(px(6.))));
        let go = soft_card(&t).flex_none().p(px(18.)).child(small(self.spec.note, t.text_soft).line_height(px(16.))).child(div().pt(px(14.)).flex().justify_end().child(if running {
            button("stop", "Stop").on_click(cx.listener(|this, _, _, cx| this.stop(cx)))
        } else {
            button("start", if self.history.is_empty() { "Start Test" } else { "Test Again" }).primary().on_click(cx.listener(|this, _, _, cx| this.start(cx)))
        }));
        tool_page(self.tool, &t, cx).child(
            div()
                .flex_1()
                .min_h(px(0.))
                .flex()
                .gap(GAP)
                .child(div().flex_1().min_w(px(0.)).flex().flex_col().gap(GAP).child(self.big(&t)).child(self.results(&t)).child(self.past(&t)))
                .child(div().w(SIDEBAR).flex_none().flex().flex_col().gap(GAP).children(options).child(about).child(go)),
        )
    }
}
