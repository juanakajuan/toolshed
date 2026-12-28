//! Batch rename. Plans every new name first, then renames through temporary names so that
//! swaps and chains work, and never replaces a file.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use regex::{NoExpand, RegexBuilder};

use super::text::{Case, convert_case};
use crate::format::file_name;
use crate::options::{Group, Opt, Opts};

pub static RULES: &[Group] = &[
    Group {
        title: "",
        opts: &[Opt::menu("mode", "Mode", &["Replace Text", "Add Text", "Number", "Change Case", "Date"], 0)],
        note: "",
    },
    Group {
        title: "",
        opts: &[
            Opt::text("find", "Find", "", "Text").when(|o| o.get("mode") == "Replace Text"),
            Opt::text("replace", "Replace with", "", "Nothing").when(|o| o.get("mode") == "Replace Text"),
            Opt::toggle("case", "Case-sensitive", false).when(|o| o.get("mode") == "Replace Text"),
            Opt::toggle("regex", "Use regular expression", false).when(|o| o.get("mode") == "Replace Text"),
            Opt::toggle("ext", "Include extension", false).when(|o| o.get("mode") == "Replace Text"),
            Opt::text("prefix", "Before name", "", "None").when(|o| o.get("mode") == "Add Text"),
            Opt::text("suffix", "After name", "", "None").when(|o| o.get("mode") == "Add Text"),
            Opt::text("base", "Name", "File-", "File-").when(|o| o.get("mode") == "Number"),
            Opt::text("from", "Start at", "1", "1").when(|o| o.get("mode") == "Number"),
            Opt::text("digits", "Digits", "2", "2").when(|o| o.get("mode") == "Number"),
            Opt::menu("style", "Case", &["lowercase", "UPPERCASE", "Title Case", "kebab-case", "snake_case"], 0)
                .when(|o| o.get("mode") == "Change Case"),
            Opt::seg("where", "Place", &["Before", "After", "Replace"], 0).when(|o| o.get("mode") == "Date"),
        ],
        note: "",
    },
];

fn split(name: &str, is_dir: bool) -> (&str, &str) {
    match name.rfind('.') {
        Some(dot) if dot > 0 && !is_dir => name.split_at(dot),
        _ => (name, ""),
    }
}

/// The new name for every path, in order.
pub fn plan(paths: &[PathBuf], opts: &Opts) -> Result<Vec<String>> {
    let mode = opts.get("mode");
    let find = opts.get("find");
    let pattern = if mode == "Replace Text" && !find.is_empty() {
        let source = if opts.on("regex") { find.to_string() } else { regex::escape(find) };
        Some(RegexBuilder::new(&source).case_insensitive(!opts.on("case")).build().context("That regular expression isn’t valid")?)
    } else {
        None
    };
    let (from, digits) = if mode == "Number" {
        (opts.whole("from", "Start at", 0, 1_000_000)? as usize, opts.whole("digits", "Digits", 1, 10)? as usize)
    } else {
        (0, 0)
    };
    paths
        .iter()
        .enumerate()
        .map(|(i, path)| {
            let name = file_name(path);
            let (stem, ext) = split(&name, path.is_dir());
            Ok(match mode {
                "Replace Text" => {
                    let Some(pattern) = &pattern else { return Ok(name.clone()) };
                    let (target, rest) = if opts.on("ext") { (name.as_str(), "") } else { (stem, ext) };
                    let with = opts.get("replace");
                    let new = if opts.on("regex") {
                        pattern.replace_all(target, with)
                    } else {
                        pattern.replace_all(target, NoExpand(with))
                    };
                    format!("{new}{rest}")
                }
                "Add Text" => format!("{}{stem}{}{ext}", opts.get("prefix"), opts.get("suffix")),
                "Number" => format!("{}{:0digits$}{ext}", opts.get("base"), from + i),
                "Change Case" => {
                    let case = match opts.get("style") {
                        "UPPERCASE" => Case::Upper,
                        "Title Case" => Case::Title,
                        "kebab-case" => Case::Kebab,
                        "snake_case" => Case::Snake,
                        _ => Case::Lower,
                    };
                    format!("{}{ext}", convert_case(stem, case))
                }
                _ => {
                    let modified: chrono::DateTime<chrono::Local> = path.metadata()?.modified()?.into();
                    let date = modified.format("%Y-%m-%d");
                    match opts.get("where") {
                        "After" => format!("{stem} {date}{ext}"),
                        "Replace" => format!("{date} {:02}{ext}", i + 1),
                        _ => format!("{date} {stem}{ext}"),
                    }
                }
            })
        })
        .collect()
}

pub type Moves = Vec<(PathBuf, PathBuf)>;

/// Turns names into moves, or says why they can't all happen.
pub fn moves(paths: &[PathBuf], names: &[String]) -> Result<Moves> {
    let mut targets: HashMap<PathBuf, &Path> = HashMap::new();
    let mut moves = Vec::new();
    for (path, name) in paths.iter().zip(names) {
        if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\0']) {
            bail!("“{name}” can’t be a file name");
        }
        if name.len() > 255 {
            bail!("“{}…” is too long for a file name", name.chars().take(30).collect::<String>());
        }
        let target = path.with_file_name(name);
        if targets.insert(target.clone(), path).is_some() {
            bail!("Two items would be named {name}");
        }
        if &target != path {
            moves.push((path.clone(), target));
        }
    }
    let leaving: HashSet<&PathBuf> = moves.iter().map(|(from, _)| from).collect();
    for (_, to) in &moves {
        if !leaving.contains(to) && to.symlink_metadata().is_ok() {
            bail!("{} already exists", file_name(to));
        }
    }
    Ok(moves)
}

/// Performs the moves. If any fails, puts everything back.
pub fn apply(moves: &Moves) -> Result<()> {
    let mut done: Moves = Vec::new();
    let tag = uuid::Uuid::new_v4().simple().to_string();
    let parked: Vec<PathBuf> =
        (0..moves.len()).map(|i| moves[i].0.with_file_name(format!(".toolshed-{tag}-{i}"))).collect();
    let first = moves.iter().zip(&parked).map(|((from, _), park)| (from.clone(), park.clone()));
    let second = moves.iter().zip(&parked).map(|((_, to), park)| (park.clone(), to.clone()));
    for (from, to) in first.chain(second) {
        if let Err(err) = rename_new(&from, &to) {
            for (from, to) in done.iter().rev() {
                if let Err(err) = rename_new(to, from) {
                    eprintln!("toolshed: could not put back {}: {err}", from.display());
                }
            }
            return Err(err).with_context(|| format!("could not rename to {}. Nothing was changed", file_name(&to)));
        }
        done.push((from, to));
    }
    Ok(())
}

/// Renames without ever replacing an existing file.
fn rename_new(from: &Path, to: &Path) -> std::io::Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    match renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE) {
        // Some filesystems don't know the flag.
        Err(rustix::io::Errno::INVAL) if to.symlink_metadata().is_err() => std::fs::rename(from, to),
        other => Ok(other?),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(dir: &Path, names: &[&str]) -> Vec<PathBuf> {
        names
            .iter()
            .map(|name| {
                let path = dir.join(name);
                std::fs::write(&path, name).unwrap();
                path
            })
            .collect()
    }

    fn read(dir: &Path, name: &str) -> String {
        std::fs::read_to_string(dir.join(name)).unwrap()
    }

    #[test]
    fn swaps_and_undoes() {
        let dir = tempfile::tempdir().unwrap();
        let paths = files(dir.path(), &["a.txt", "b.txt"]);
        let swap = moves(&paths, &["b.txt".into(), "a.txt".into()]).unwrap();
        apply(&swap).unwrap();
        assert_eq!((read(dir.path(), "a.txt"), read(dir.path(), "b.txt")), ("b.txt".into(), "a.txt".into()));
        apply(&swap.into_iter().map(|(from, to)| (to, from)).collect()).unwrap();
        assert_eq!((read(dir.path(), "a.txt"), read(dir.path(), "b.txt")), ("a.txt".into(), "b.txt".into()));
    }

    #[test]
    fn refuses_to_lose_files() {
        let dir = tempfile::tempdir().unwrap();
        let paths = files(dir.path(), &["a.txt", "b.txt", "c.txt"]);
        assert!(moves(&paths[..2], &["x".into(), "x".into()]).is_err());
        assert!(moves(&paths[..1], &["c.txt".into()]).is_err());
        assert!(moves(&paths[..1], &["../a".into()]).is_err());
    }

    #[test]
    fn failure_puts_everything_back() {
        let dir = tempfile::tempdir().unwrap();
        let paths = files(dir.path(), &["a.txt", "b.txt"]);
        let plan = moves(&paths, &["x.txt".into(), "y.txt".into()]).unwrap();
        std::fs::write(dir.path().join("y.txt"), "arrived later").unwrap();
        assert!(apply(&plan).is_err());
        assert_eq!((read(dir.path(), "a.txt"), read(dir.path(), "b.txt")), ("a.txt".into(), "b.txt".into()));
        assert_eq!(read(dir.path(), "y.txt"), "arrived later");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 3);
    }

    #[test]
    fn plans_names() {
        let mut opts = Opts::defaults(RULES);
        let paths = [PathBuf::from("IMG_4821.HEIC"), PathBuf::from("img_4822.heic")];
        opts.set("find", "img_48");
        opts.set("replace", "Lisbon-$1");
        assert_eq!(plan(&paths, &opts).unwrap(), ["Lisbon-$121.HEIC", "Lisbon-$122.heic"]);
        opts.set("mode", "Number");
        assert_eq!(plan(&paths, &opts).unwrap(), ["File-01.HEIC", "File-02.heic"]);
    }
}
