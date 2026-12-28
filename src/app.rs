//! The running app: its windows, tray icon and global shortcut, and requests from later starts.

use gpui::{App, AppContext, Bounds, Entity, Global, QuitMode, SharedString, Task, WindowBackgroundAppearance, WindowBounds, WindowDecorations, WindowHandle, WindowOptions, px, size};

use crate::instance::{self, Claim, Request};
use crate::store::Store;
use crate::tray::{self, Tray};
use crate::ui::launcher::{self, Launcher};
use crate::ui::shell::Shell;
use crate::ui::widgets::{Toast, toast_error};
use crate::{assets, drafts, i18n, shortcut, theme, ui};

#[derive(Clone, PartialEq)]
pub enum Shortcut {
    Off,
    Asking,
    /// The keys, as the desktop describes them.
    On(SharedString),
    Failed(SharedString),
}

struct Running {
    /// Outlives its window in the background, so jobs go on and nothing typed is lost.
    shell: Option<Entity<Shell>>,
    window: Option<WindowHandle<Shell>>,
    launcher: Option<launcher::Handle>,
    tray: Option<Tray>,
    shortcut: Shortcut,
    listening: Task<()>,
    /// Requests that came while the main window was opening.
    waiting: Option<Vec<Request>>,
    requests: async_channel::Sender<Request>,
    quit: async_channel::Sender<()>,
}

impl Global for Running {}

/// Opens Toolshed, unless one that runs took the request.
pub fn run(request: Request) {
    let request = request.with_token(std::env::var("XDG_ACTIVATION_TOKEN").ok());
    let listener = match instance::claim(&request) {
        Claim::Sent => return,
        Claim::First(listener) => Some(listener),
        Claim::Alone => None,
    };
    gpui_platform::application().with_assets(assets::Assets).run(move |cx: &mut App| {
        if let Err(err) = assets::load_fonts(cx) {
            eprintln!("toolshed: could not load fonts: {err:#}");
        }
        let store = Store::load();
        i18n::choose(store.language);
        cx.set_global(store);
        cx.set_global(Toast::default());
        drafts::start(cx);
        cx.on_app_quit(|cx| {
            drafts::finish(cx);
            async {}
        })
        .detach();
        ui::editor::bind_keys(cx);
        ui::shell::bind_keys(cx);
        launcher::bind_keys(cx);

        let (requests, incoming) = async_channel::unbounded();
        let (quit, quitting) = async_channel::bounded(1);
        if let Some(listener) = listener {
            instance::listen(listener, requests.clone());
        }
        cx.set_global(Running { shell: None, window: None, launcher: None, tray: None, shortcut: Shortcut::Off, listening: Task::ready(()), waiting: None, requests, quit });
        cx.spawn(async move |cx| {
            while let Ok(request) = incoming.recv().await {
                cx.update(|cx| handle(request, cx));
            }
        })
        .detach();
        cx.spawn(async move |cx| {
            if quitting.recv().await.is_ok() {
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
        cx.on_window_closed(|cx, _| {
            let running = cx.global_mut::<Running>();
            if running.tray.is_none() {
                running.shell = None;
            }
        })
        .detach();
        std::thread::spawn(crate::tools::system::present::recover);
        follow_settings(cx);
        handle(request.with_token(None), cx);
        cx.activate(true);
    });
}

/// Shows or hides the tray icon and asks for or drops the shortcut, as the settings say.
pub fn follow_settings(cx: &mut App) {
    let (background, wanted, recent) = {
        let store = Store::get(cx);
        (store.background, store.shortcut, store.recent.clone())
    };
    let running = cx.global_mut::<Running>();
    match (background, &running.tray) {
        (true, None) => {
            let (requests, quit) = (running.requests.clone(), running.quit.clone());
            // Until the icon is there, closing the window quits: nobody could find Toolshed again.
            let shown = cx.background_executor().spawn(async move { tray::show(requests, quit, recent) });
            cx.spawn(async move |cx| {
                let shown = shown.await;
                cx.update(|cx| match shown {
                    Ok(tray) if Store::get(cx).background => {
                        cx.global_mut::<Running>().tray = Some(tray);
                        cx.set_quit_mode(QuitMode::Explicit);
                        cx.refresh_windows();
                    }
                    Ok(tray) => _ = tray.shutdown(),
                    Err(err) => {
                        eprintln!("toolshed: no tray icon: {err:#}");
                        toast_error("This desktop has no tray, so Toolshed quits when you close it", cx);
                    }
                });
            })
            .detach();
        }
        (false, Some(_)) => {
            if let Some(tray) = running.tray.take() {
                tray.shutdown();
            }
            cx.set_quit_mode(QuitMode::LastWindowClosed);
        }
        _ => {}
    }
    let running = cx.global_mut::<Running>();
    match (wanted, running.shortcut == Shortcut::Off) {
        (true, true) => ask_shortcut(cx),
        (false, false) => {
            running.listening = Task::ready(());
            running.shortcut = Shortcut::Off;
        }
        _ => {}
    }
}

fn ask_shortcut(cx: &mut App) {
    let requests = cx.global::<Running>().requests.clone();
    let listening = cx.spawn(async move |cx| {
        let (bound, keys) = async_channel::bounded(1);
        let told = cx.spawn(async move |cx| {
            if let Ok(keys) = keys.recv().await {
                cx.update(|cx| set_shortcut(Shortcut::On(SharedString::from(keys)), cx));
            }
        });
        let ended = shortcut::run(requests, move |keys: String| _ = bound.try_send(keys)).await;
        drop(told);
        if let Err(err) = ended {
            cx.update(|cx| set_shortcut(Shortcut::Failed(format!("{err:#}").into()), cx));
        }
    });
    let running = cx.global_mut::<Running>();
    running.listening = listening;
    running.shortcut = Shortcut::Asking;
}

fn set_shortcut(state: Shortcut, cx: &mut App) {
    cx.global_mut::<Running>().shortcut = state;
    cx.refresh_windows();
}

pub fn shortcut_state(cx: &App) -> Shortcut {
    cx.global::<Running>().shortcut.clone()
}

/// Keeps the tray menu's list of recent tools up to date.
pub fn recent_changed(cx: &App) {
    if let Some(tray) = &cx.global::<Running>().tray {
        tray::set_recent(tray, Store::get(cx).recent.clone());
    }
}

/// Does what a start of Toolshed, the tray or the shortcut asks for.
pub fn handle(request: Request, cx: &mut App) {
    if request.quick {
        open_launcher(request, cx);
    } else {
        open_main(request, cx);
    }
}

fn open_launcher(request: Request, cx: &mut App) {
    if let Some(launcher) = cx.global::<Running>().launcher {
        let shown = launcher.update(cx, |launcher, window, cx| {
            launcher.restart(window, cx);
            instance::raise(window, request.token.as_deref());
        });
        if shown.is_ok() {
            return;
        }
    }
    let options = launcher::options(cx);
    let opened = cx.open_window(options, |window, cx| cx.new(|cx| Launcher::new(window, cx)));
    cx.spawn(async move |cx| {
        let opened = opened.await;
        cx.update(|cx| match opened {
            Ok(window) => {
                cx.global_mut::<Running>().launcher = Some(window);
                let _ = window.update(cx, |_, window, _| instance::raise(window, request.token.as_deref()));
            }
            Err(err) => failed(&err, cx),
        });
    })
    .detach();
}

fn close_launcher(cx: &mut App) {
    if let Some(launcher) = cx.global_mut::<Running>().launcher.take() {
        let _ = launcher.update(cx, |_, window, _| window.remove_window());
    }
}

fn open_main(request: Request, cx: &mut App) {
    if let Some(waiting) = &mut cx.global_mut::<Running>().waiting {
        waiting.push(request);
        return;
    }
    let (tool, files) = (request.tool(), request.files());
    if let Some(window) = cx.global::<Running>().window {
        let shown = window.update(cx, |shell, window, cx| {
            if let Some(tool) = tool {
                shell.open_with(tool, files.clone(), window, cx);
            }
            instance::raise(window, request.token.as_deref());
        });
        if shown.is_ok() {
            close_launcher(cx);
            return;
        }
    }
    cx.global_mut::<Running>().waiting = Some(Vec::new());
    let bounds = Bounds::centered(None, size(px(1440.), px(900.)), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(1060.), px(660.))),
        window_background: WindowBackgroundAppearance::Transparent,
        window_decorations: Some(WindowDecorations::Client),
        app_id: Some("toolshed".into()),
        ..Default::default()
    };
    let kept = cx.global::<Running>().shell.clone();
    let opened = cx.open_window(options, move |window, cx| {
        window.set_window_title("Toolshed");
        theme::apply(window, cx);
        let shell = kept.unwrap_or_else(|| cx.new(Shell::new));
        shell.update(cx, |shell, cx| {
            shell.attach(window, cx);
            if let Some(tool) = tool {
                shell.open_with(tool, files, window, cx);
            }
        });
        cx.global_mut::<Running>().shell = Some(shell.clone());
        shell
    });
    cx.spawn(async move |cx| {
        let opened = opened.await;
        cx.update(|cx| {
            match opened {
                Ok(window) => {
                    cx.global_mut::<Running>().window = Some(window);
                    if request.token.is_some() {
                        let _ = window.update(cx, |_, window, _| instance::raise(window, request.token.as_deref()));
                    }
                }
                Err(err) => failed(&err, cx),
            }
            close_launcher(cx);
            for request in cx.global_mut::<Running>().waiting.take().unwrap_or_default() {
                open_main(request, cx);
            }
        });
    })
    .detach();
}

fn failed(err: &anyhow::Error, cx: &mut App) {
    eprintln!("toolshed: could not open a window: {err:#}");
    if cx.windows().is_empty() && cx.global::<Running>().tray.is_none() {
        cx.quit();
    }
}
