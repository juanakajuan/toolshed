mod app;
mod assets;
mod catalog;
mod cli;
mod desktop;
mod drafts;
mod format;
mod i18n;
mod instance;
mod jobs;
mod mcp;
mod options;
mod shortcut;
mod store;
mod theme;
mod tools;
mod tray;
mod ui;

use std::path::PathBuf;

use crate::instance::Request;

fn main() {
    let mut args = std::env::args_os().skip(1);
    let Some(first) = args.next() else { return app::run(Request::default()) };
    if first == "--quick" {
        return app::run(Request::quick());
    }
    let files: Vec<_> = args.collect();
    if let Some(code) = cli::command(&first, files.iter().cloned()) {
        std::process::exit(code);
    }
    let id = first.to_string_lossy();
    let Some(tool) = catalog::find(&id) else {
        eprintln!("toolshed: no tool named {id}. See toolshed --help");
        std::process::exit(2);
    };
    let files: Vec<PathBuf> = files.into_iter().map(PathBuf::from).collect();
    app::run(Request::open(Some(tool), &files));
}
