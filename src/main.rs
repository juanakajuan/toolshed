mod assets;
mod catalog;
mod format;
mod jobs;
mod options;
mod store;
mod theme;
mod tools;
mod ui;

use std::path::PathBuf;

use gpui::{App, AppContext, Bounds, WindowBackgroundAppearance, WindowBounds, WindowDecorations, WindowOptions, px, size};

const HELP: &str = "Usage: toolshed [TOOL [FILE...]]\n\nOpens Toolshed, or one tool with files in it. Tools:\n";

fn main() {
    let mut args = std::env::args_os().skip(1);
    let first = args.next().map(|arg| arg.to_string_lossy().into_owned());
    let files: Vec<PathBuf> = args.map(PathBuf::from).collect();
    let tool = match first.as_deref() {
        None => None,
        Some("--help" | "-h") => {
            print!("{HELP}");
            for tool in catalog::TOOLS {
                println!("  {:<20}{}", tool.id, tool.name);
            }
            return;
        }
        Some(id) => match catalog::find(id) {
            Some(tool) => Some(tool),
            None => {
                eprintln!("toolshed: no tool named {id}. See toolshed --help");
                std::process::exit(2);
            }
        },
    };

    gpui_platform::application().with_assets(assets::Assets).run(move |cx: &mut App| {
        if let Err(err) = assets::load_fonts(cx) {
            eprintln!("toolshed: could not load fonts: {err:#}");
        }
        cx.set_global(store::Store::load());
        cx.set_global(ui::widgets::Toast::default());
        ui::editor::bind_keys(cx);
        ui::shell::bind_keys(cx);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        let bounds = Bounds::centered(None, size(px(1440.), px(900.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(1060.), px(660.))),
            window_background: WindowBackgroundAppearance::Transparent,
            window_decorations: Some(WindowDecorations::Client),
            app_id: Some("toolshed".into()),
            ..Default::default()
        };
        let opened = cx.open_window(options, move |window, cx| {
            window.set_window_title("Toolshed");
            theme::apply(window, cx);
            cx.new(|cx| ui::shell::Shell::new(tool, files, window, cx))
        });
        cx.spawn(async move |cx| {
            if let Err(err) = opened.await {
                eprintln!("toolshed: could not open a window: {err:#}");
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
        cx.activate(true);
    });
}
