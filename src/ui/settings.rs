//! The settings popover.

use std::path::PathBuf;

use gpui::{Context, Div, IntoElement, PathPromptOptions, SharedString, Stateful, div, prelude::*, px};

use super::shell::Shell;
use super::widgets::{button, segments, shadow, small, switch, title, toast, toast_error};
use crate::app::{self, Shortcut};
use crate::i18n::{self, tr, trf};
use crate::store::{Appearance, Language, OutputKind, Store};
use crate::theme::{self, Theme};
use crate::{desktop, drafts, format};

fn section(name: &'static str, t: &Theme) -> Div {
    div().flex().flex_col().gap(px(10.)).pt(px(12.)).border_t_1().border_color(t.separator).child(small(name, t.text_soft).font_weight(gpui::FontWeight::SEMIBOLD))
}

/// A row with a switch and what it does under it.
fn toggle(id: &'static str, label: &'static str, note: impl Into<SharedString>, on: bool, t: &Theme) -> Stateful<Div> {
    div()
        .id(id)
        .cursor_pointer()
        .child(div().flex().items_center().justify_between().gap(px(10.)).child(tr(label)).child(switch(on, t)))
        .child(small(note.into(), t.text_soft).pt(px(4.)).pr(px(46.)))
}

impl Shell {
    pub(super) fn settings(&self, max_height: gpui::Pixels, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let store = Store::get(cx);
        let appearance = match store.appearance {
            Appearance::System => "System",
            Appearance::Light => "Light",
            Appearance::Dark => "Dark",
        };
        let language = match store.language {
            Language::System => "System",
            Language::English => "English",
            Language::Spanish => "Español",
        };
        let folder = format::tilde(&store.output_root());
        let custom = store.output_dir.is_some();
        let nested = store.nested_results;
        let kind_dirs: Vec<(OutputKind, Option<PathBuf>)> = OutputKind::ALL.into_iter().map(|kind| (kind, store.kind_dirs.get(&kind).cloned())).collect();
        let (keeps_text, background, shortcut) = (!store.forget_text, store.background, store.shortcut);
        let shortcut_note = match app::shortcut_state(cx) {
            Shortcut::Off => tr("Opens the launcher from any app while Toolshed runs. Your desktop asks which keys to use.").to_string(),
            Shortcut::Asking => tr("Waiting for your desktop…").to_string(),
            Shortcut::On(keys) if keys.is_empty() => tr("Set, but without keys. Pick them in System Settings › Keyboard › Shortcuts.").to_string(),
            Shortcut::On(keys) => trf("Press {} in any app while Toolshed runs.", &[&keys]),
            Shortcut::Failed(why) => trf("{}. You can add a shortcut for “Toolshed: Quick Launcher” in System Settings › Keyboard › Shortcuts instead.", &[&why]),
        };
        let menu = desktop::menu_installed();

        let look = div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(div().flex().items_center().justify_between().child(tr("Appearance")).child(segments("appearance", &["System", "Light", "Dark"], appearance, false, t, |choice, window, cx| {
                Store::update(cx, |store| {
                    store.appearance = match choice {
                        "Light" => Appearance::Light,
                        "Dark" => Appearance::Dark,
                        _ => Appearance::System,
                    }
                });
                theme::apply(window, cx);
            })))
            .child(div().flex().items_center().justify_between().child(tr("Language")).child(segments("language", &["System", "English", "Español"], language, false, t, |choice, _, cx| {
                let language = match choice {
                    "English" => Language::English,
                    "Español" => Language::Spanish,
                    _ => Language::System,
                };
                i18n::choose(language);
                Store::update(cx, |store| store.language = language);
            })));

        let results = section("Results", t)
            .child(div().child(tr("Save results in")).child(small(folder, t.text_soft).pt(px(3.))))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(8.))
                    .child(button("choose-folder", "Choose Folder…").icon("folder").on_click(cx.listener(|_, _, _, cx| {
                        let picked = cx.prompt_for_paths(PathPromptOptions { files: false, directories: true, multiple: false, prompt: None });
                        cx.spawn(async move |_, cx| {
                            let picked = picked.await;
                            cx.update(|cx| match picked {
                                Ok(Ok(Some(paths))) => Store::update(cx, |store| store.output_dir = paths.into_iter().next()),
                                Ok(Err(err)) => toast_error(err, cx),
                                _ => {}
                            });
                        })
                        .detach();
                    })))
                    .when(custom, |d| d.child(button("reset-folder", "Use Downloads").on_click(|_, _, cx| Store::update(cx, |store| store.output_dir = None)))),
            )
            .child(toggle("nested-results", "Keep each run in its own folder", tr("Off saves straight into the folder above. On gives every run a dated folder."), nested, t).on_click(|_, _, cx| {
                Store::update(cx, |store| store.nested_results = !store.nested_results);
            }))
            .child(small("Your originals are never changed.", t.text_soft));

        let by_kind = section("Folders by kind", t)
            .child(small("Choose a folder for each kind of result. Unset kinds go to the results folder.", t.text_soft))
            .children(kind_dirs.into_iter().map(|(kind, dir)| {
                let shown = dir.as_ref().map(|path| format::tilde(path)).unwrap_or_else(|| tr("Same as results folder").to_string());
                let reset = dir.is_some();
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .flex_none()
                    .child(div().flex_1().min_w(px(0.)).flex().flex_col().child(tr(kind.label())).child(small(shown, t.text_soft).truncate()))
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .gap(px(5.))
                            .child(button(("kind-folder", kind as usize), "Choose Folder…").on_click(cx.listener(move |_, _, _, cx| {
                                let picked = cx.prompt_for_paths(PathPromptOptions { files: false, directories: true, multiple: false, prompt: None });
                                cx.spawn(async move |_, cx| {
                                    let picked = picked.await;
                                    cx.update(|cx| match picked {
                                        Ok(Ok(Some(paths))) => {
                                            if let Some(path) = paths.into_iter().next() {
                                                Store::update(cx, |store| {
                                                    store.kind_dirs.insert(kind, path);
                                                });
                                            }
                                        }
                                        Ok(Err(err)) => toast_error(err, cx),
                                        _ => {}
                                    });
                                })
                                .detach();
                            })))
                            .when(reset, |d| {
                                d.child(button(("kind-reset", kind as usize), "Reset").on_click(move |_, _, cx| {
                                    Store::update(cx, |store| {
                                        store.kind_dirs.remove(&kind);
                                    });
                                }))
                            }),
                    )
            }))
            .child(button("use-my-folders", "Use My Folders").on_click(|_, _, cx| {
                Store::update(cx, |store| {
                    for kind in OutputKind::ALL {
                        if let Some(dir) = kind.system_dir() {
                            store.kind_dirs.insert(kind, dir);
                        }
                    }
                });
            }));

        let privacy = section("Privacy", t)
            .child(toggle("keep-text", "Keep typed text", tr("For 7 days after closing, only on this computer. Never for passwords, tokens, hashes and Base64."), keeps_text, t).on_click(|_, _, cx| {
                let keeps = !Store::get(cx).forget_text;
                Store::update(cx, |store| store.forget_text = keeps);
                // Turning it off also forgets what was kept.
                if keeps && let Err(err) = drafts::clear(cx) {
                    toast_error(format!("Could not delete the kept text: {err}"), cx);
                }
            }))
            .when(keeps_text, |d| {
                d.child(div().flex().child(button("clear-text", "Clear Kept Text").on_click(|_, _, cx| match drafts::clear(cx) {
                    Ok(()) => toast("Kept text deleted", None, cx),
                    Err(err) => toast_error(format!("Could not delete the kept text: {err}"), cx),
                })))
            });

        let desktop = section("Desktop", t)
            .child(toggle("background", "Keep running in the background", tr("Closing the window leaves a tray icon, and jobs go on. Quit from the tray menu."), background, t).on_click(|_, _, cx| {
                Store::update(cx, |store| store.background = !store.background);
                app::follow_settings(cx);
            }))
            .child(toggle("shortcut", "Quick launcher shortcut", shortcut_note, shortcut, t).on_click(|_, _, cx| {
                Store::update(cx, |store| store.shortcut = !store.shortcut);
                app::follow_settings(cx);
            }))
            .child(toggle("service-menu", "Right-click menu in Dolphin", tr("Adds the tools that fit to a file’s menu."), menu, t).on_click(cx.listener(|_, _, _, cx| {
                let changed = if desktop::menu_installed() { desktop::remove_menu() } else { desktop::install_menu().map(|_| ()) };
                if let Err(err) = changed {
                    toast_error(format!("{err:#}"), cx);
                }
                cx.notify();
            })));

        div()
            .id("settings-panel")
            .occlude()
            .absolute()
            .top(px(42.))
            .right(px(0.))
            .w(px(356.))
            .max_h(max_height)
            .overflow_y_scroll()
            .p(px(16.))
            .flex()
            .flex_col()
            .gap(px(12.))
            .rounded(px(18.))
            .bg(t.popover)
            .border_1()
            .border_color(t.card_border)
            .shadow(shadow(t, 10., 32.))
            .text_size(px(13.))
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.close_settings();
                cx.stop_propagation();
                cx.notify();
            }))
            .child(title(tr("Settings"), 17.))
            .child(look)
            .child(results)
            .child(by_kind)
            .child(privacy)
            .child(desktop)
    }
}
