//! The right-click menu for KDE's file manager, made from the tool list.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::catalog::{Category, Kind, TOOLS, Tool};
use crate::i18n;
use crate::tools::text::Files;

/// A kind of file: the menu's file name, its MIME types, extensions that stand for it, and the category that comes first.
const KINDS: &[(&str, &str, &[&str], Category)] = &[
    ("video", "video/*", &["mp4", "mkv"], Category::Video),
    ("audio", "audio/*", &["mp3", "wav"], Category::Audio),
    ("image", "image/*", &["png", "jpg"], Category::Images),
    ("pdf", "application/pdf", &["pdf"], Category::Docs),
    ("word", "application/vnd.openxmlformats-officedocument.wordprocessingml.document;application/msword;application/vnd.oasis.opendocument.text;application/rtf;text/rtf", &["docx"], Category::Docs),
    ("slides", "application/vnd.openxmlformats-officedocument.presentationml.presentation;application/vnd.ms-powerpoint;application/vnd.oasis.opendocument.presentation", &["pptx"], Category::Docs),
    ("sheet", "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet;application/vnd.ms-excel;application/vnd.oasis.opendocument.spreadsheet;text/csv", &["xlsx"], Category::Docs),
    ("markdown", "text/markdown", &["md"], Category::Docs),
    ("subtitles", "application/x-subrip;text/vtt", &["srt"], Category::Text),
];

/// Most tools shown for one kind of file.
const MOST: usize = 16;
/// Tools for any file, shown for everything.
const ANY: &[&str] = &["zip", "batch-rename", "hash"];
const FOLDER: &[&str] = &["zip", "batch-rename", "find-duplicates"];
/// What the text tools that read documents can take.
const DOCUMENTS: &[&str] = &["pdf", "docx", "md"];

fn takes(tool: &Tool, exts: &[&str]) -> bool {
    match tool.kind {
        Kind::Batch(spec) => exts.iter().all(|ext| spec.accepts.contains(ext)),
        Kind::Text(spec) if spec.verb.is_some() && spec.files == Files::One => exts.iter().any(|ext| DOCUMENTS.contains(ext)) || (exts == ["srt"] && tool.id == "translate"),
        _ => false,
    }
}

/// Quotes a program's path for an Exec line.
fn exec(program: &Path) -> String {
    let mut quoted = String::new();
    for c in program.to_string_lossy().chars() {
        match c {
            // A backslash is read twice: as a string value, then inside the quotes.
            '\\' => quoted += "\\\\\\\\",
            '"' | '`' | '$' => {
                quoted += "\\\\";
                quoted.push(c);
            }
            '%' => quoted += "%%",
            c => quoted.push(c),
        }
    }
    format!("\"{quoted}\"")
}

fn menu(mimes: &str, tools: &[&Tool], program: &Path) -> String {
    let ids: Vec<&str> = tools.iter().map(|tool| tool.id).collect();
    let mut text = format!(
        "[Desktop Entry]\nType=Service\nX-KDE-ServiceTypes=KonqPopupMenu/Plugin\nMimeType={mimes};\nActions={};\nX-KDE-Submenu=Toolshed\nX-KDE-Submenu-Icon=toolshed\nIcon=toolshed\n",
        ids.join(";")
    );
    for tool in tools {
        text += &format!("\n[Desktop Action {}]\nName={}\n", tool.id, tool.name);
        for (code, name) in i18n::all(tool.name) {
            text += &format!("Name[{code}]={name}\n");
        }
        text += &format!("Icon=toolshed\nExec={} {} %F\n", exec(program), tool.id);
    }
    text
}

fn menus(program: &Path) -> Vec<(String, String)> {
    let named = |ids: &[&str]| TOOLS.iter().filter(|tool| ids.contains(&tool.id)).collect::<Vec<_>>();
    let mut files: Vec<(String, String)> = KINDS
        .iter()
        .filter_map(|(name, mimes, exts, first)| {
            let mut tools: Vec<&Tool> = TOOLS.iter().filter(|tool| takes(tool, exts)).collect();
            tools.sort_by_key(|tool| tool.category != *first);
            tools.truncate(MOST);
            (!tools.is_empty()).then(|| (format!("toolshed-{name}.desktop"), menu(mimes, &tools, program)))
        })
        .collect();
    files.push(("toolshed-any.desktop".into(), menu("all/allfiles", &named(ANY), program)));
    files.push(("toolshed-folder.desktop".into(), menu("inode/directory", &named(FOLDER), program)));
    files
}

fn folder() -> Result<PathBuf> {
    Ok(dirs::data_dir().context("There is no data folder")?.join("kio/servicemenus"))
}

pub fn menu_installed() -> bool {
    folder().is_ok_and(|folder| folder.join("toolshed-any.desktop").exists())
}

pub fn install_menu() -> Result<PathBuf> {
    let folder = folder()?;
    let program = std::env::current_exe().context("Toolshed can’t find its own program file")?;
    remove_menu()?;
    std::fs::create_dir_all(&folder).with_context(|| format!("could not create {}", folder.display()))?;
    for (name, text) in menus(&program) {
        let path = folder.join(name);
        std::fs::write(&path, text).with_context(|| format!("could not write {}", path.display()))?;
        // KDE ignores menus in the home folder that aren't executable.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
    }
    Ok(folder)
}

pub fn remove_menu() -> Result<()> {
    let Ok(entries) = std::fs::read_dir(folder()?) else { return Ok(()) };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("toolshed-") && name.ends_with(".desktop") {
            std::fs::remove_file(entry.path()).with_context(|| format!("could not remove {}", entry.path().display()))?;
        }
    }
    Ok(())
}
