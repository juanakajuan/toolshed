//! Fix App That Won't Open: looks at an app file and says what stops it. The file is only read, never run.

use std::collections::{HashSet, VecDeque};
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result, bail};

use super::desktop;
use super::rows::{Act, Action, Choose, Loaded, Outcome, Page, Row, Source, Tone, Totals, run};
use crate::format;

#[derive(Default)]
pub struct FixApp(Mutex<Option<PathBuf>>);

#[derive(PartialEq, Clone, Copy)]
enum Verdict {
    Good,
    Problem,
    Maybe,
    Fact,
}

struct Check {
    verdict: Verdict,
    icon: &'static str,
    title: String,
    detail: String,
    fix: Option<Action>,
}

fn check(verdict: Verdict, icon: &'static str, title: impl Into<String>, detail: impl Into<String>) -> Check {
    Check { verdict, icon, title: title.into(), detail: detail.into(), fix: None }
}

use Verdict::{Fact, Good, Maybe, Problem};

/// What readelf says about a program or library.
#[derive(Default, Debug)]
struct Elf {
    wide: bool,
    machine: String,
    interpreter: Option<String>,
    needed: Vec<String>,
    /// Extra folders to look for libraries in, with $ORIGIN filled in.
    paths: Vec<PathBuf>,
}

fn parse_elf(text: &str, folder: &Path) -> Elf {
    let mut elf = Elf::default();
    let bracket = |line: &str| line.split_once('[').and_then(|(_, rest)| rest.rsplit_once(']')).map(|(inside, _)| inside.trim().to_string());
    for line in text.lines().map(str::trim) {
        if let Some(class) = line.strip_prefix("Class:") {
            elf.wide = class.trim() == "ELF64";
        } else if let Some(machine) = line.strip_prefix("Machine:") {
            elf.machine = machine.trim().into();
        } else if line.starts_with("[Requesting program interpreter:") {
            elf.interpreter = bracket(line).and_then(|text| text.split_once(':').map(|(_, path)| path.trim().to_string()));
        } else if line.contains("(NEEDED)") {
            elf.needed.extend(bracket(line));
        } else if line.contains("(RUNPATH)") || line.contains("(RPATH)") {
            let folder = folder.to_string_lossy();
            elf.paths = bracket(line).unwrap_or_default().split(':').filter(|path| !path.is_empty()).map(|path| path.replace("${ORIGIN}", &folder).replace("$ORIGIN", &folder).into()).collect();
        }
    }
    elf
}

fn read_elf(path: &Path) -> Result<Elf> {
    let folder = path.canonicalize()?.parent().map(Path::to_path_buf).unwrap_or_default();
    let full = std::path::absolute(path)?;
    let text = run("readelf", &["-W", "-h", "-l", "-d", "--", &full.to_string_lossy()])?;
    Ok(parse_elf(&text, &folder))
}

fn readable_machine(machine: &str) -> &str {
    match machine {
        text if text.contains("X86-64") => "64-bit Intel and AMD",
        text if text.contains("80386") => "32-bit Intel and AMD",
        "AArch64" => "64-bit ARM, such as a phone or Raspberry Pi",
        "ARM" => "32-bit ARM",
        "RISC-V" => "RISC-V",
        other => other,
    }
}

fn runs_here(elf: &Elf) -> bool {
    match std::env::consts::ARCH {
        "x86_64" => elf.machine.contains("X86-64") || elf.machine.contains("80386"),
        "aarch64" => elf.machine == "AArch64" || elf.machine == "ARM",
        _ => true,
    }
}

/// The libraries the system knows, by name and width.
fn system_libraries() -> HashSet<(String, bool)> {
    let list = run("ldconfig", &["-p"]).or_else(|_| run("/usr/sbin/ldconfig", &["-p"])).unwrap_or_default();
    list.lines()
        .filter_map(|line| {
            let (name, rest) = line.trim().split_once(" (")?;
            Some((name.to_string(), rest.contains("x86-64") || rest.contains("AArch64")))
        })
        .collect()
}

/// Libraries that can't be found, for the file and for what it brings along itself.
fn missing_libraries(path: &Path, elf: &Elf) -> Vec<String> {
    let known = system_libraries();
    if known.is_empty() {
        return Vec::new();
    }
    let mut missing = Vec::new();
    let mut seen = HashSet::new();
    let mut queue = VecDeque::from([(path.to_path_buf(), elf.needed.clone(), elf.paths.clone())]);
    while let Some((_, needed, paths)) = queue.pop_front() {
        for name in needed {
            if !seen.insert(name.clone()) || elf.interpreter.as_ref().is_some_and(|loader| loader.ends_with(&name)) {
                continue;
            }
            // An app's own libraries come first and can need more of their own.
            if let Some(own) = paths.iter().map(|dir| dir.join(&name)).find(|path| path.is_file()) {
                if let Ok(inner) = read_elf(&own) {
                    let mut all = inner.paths;
                    all.extend(paths.iter().cloned());
                    queue.push_back((own, inner.needed, all));
                }
            } else if !(known.contains(&(name.clone(), elf.wide)) || name.starts_with('/') && Path::new(&name).is_file()) {
                missing.push(name);
            }
        }
    }
    missing
}

/// The package with a library, if pacman's file list has been downloaded.
fn package_with(library: &str) -> Option<String> {
    let found = run("pacman", &["-Fq", "--", library]).ok()?;
    found.lines().next().map(|line| line.trim().rsplit('/').next().unwrap_or(line).to_string())
}

fn interpreter_check(program: &str) -> Check {
    if desktop::find_program(program).is_some() {
        check(Good, "code", format!("{program} is installed"), "The program this script needs.")
    } else {
        check(Problem, "code", format!("{program} isn’t installed"), format!("The script needs it. Look for it with: sudo pacman -S {}", format::file_name(program.as_ref())))
    }
}

fn check_script(head: &[u8]) -> Vec<Check> {
    let line = head.split(|byte| *byte == b'\n').next().unwrap_or_default();
    let line = String::from_utf8_lossy(&line[2..]).into_owned();
    if line.ends_with('\r') {
        return vec![check(Problem, "file-text", "It was saved on Windows", "Its lines end the Windows way, so Linux looks for a program with an invisible letter in its name. Fix it with: dos2unix, or save it again with Unix line endings.")];
    }
    let mut words = line.split_whitespace();
    let Some(program) = words.next() else { return vec![check(Problem, "code", "The first line names no program", "A script starts with #! and the program that runs it.")] };
    if format::file_name(program.as_ref()) == "env" {
        return match words.find(|word| !word.starts_with('-') && !word.contains('=')) {
            Some(program) => vec![interpreter_check(program)],
            None => vec![check(Problem, "code", "The first line names no program", "")],
        };
    }
    vec![interpreter_check(program)]
}

fn check_elf(path: &Path, elf: &Elf) -> Vec<Check> {
    if !runs_here(elf) {
        return vec![check(Problem, "cpu", "Made for another kind of computer", format!("It is for {}. This computer has {}. Look for a download that says {}.", readable_machine(&elf.machine), if std::env::consts::ARCH == "x86_64" { "a 64-bit Intel or AMD processor" } else { std::env::consts::ARCH }, std::env::consts::ARCH))];
    }
    let mut checks = vec![check(Good, "cpu", "Right kind of computer", readable_machine(&elf.machine))];
    if let Some(loader) = elf.interpreter.as_deref().filter(|loader| !Path::new(loader).exists()) {
        let why = if !elf.wide {
            "It is a 32-bit app. Install the 32-bit base with: sudo pacman -S lib32-glibc (this needs the multilib repository)".into()
        } else if loader.contains("musl") {
            "It was made for Alpine Linux. Install its base with: sudo pacman -S musl".into()
        } else {
            format!("It asks for {loader}, which this system doesn’t have. It was made for another Linux.")
        };
        checks.push(check(Problem, "layers", "Its base system is missing", why));
        return checks;
    }
    let missing = missing_libraries(path, elf);
    if missing.is_empty() {
        if !elf.needed.is_empty() {
            checks.push(check(Good, "package", "All shared libraries found", format!("It needs {}.", format::count(elf.needed.len(), "library").replace("librarys", "libraries"))));
        }
    } else {
        for name in missing {
            let how = match package_with(&name) {
                Some(package) => format!("Install it with: sudo pacman -S {package}"),
                None => format!("Find the package with: sudo pacman -Fy {name}"),
            };
            checks.push(check(Problem, "package-x", format!("{name} is missing"), how));
        }
    }
    checks
}

/// Where the AppImage's own program ends and its packed files begin.
fn payload_start(file: &mut std::fs::File) -> Option<u64> {
    let mut head = [0; 64];
    file.seek(SeekFrom::Start(0)).ok()?;
    file.read_exact(&mut head).ok()?;
    let number = |at: usize, len: usize| head[at..at + len].iter().rev().fold(0u64, |all, byte| all << 8 | u64::from(*byte));
    Some(if head[4] == 2 { number(0x28, 8) + number(0x3a, 2) * number(0x3c, 2) } else { number(0x20, 4) + number(0x2e, 2) * number(0x30, 2) })
}

fn check_appimage(path: &Path) -> Result<Vec<Check>> {
    let mut checks = Vec::new();
    let mut file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    let start = payload_start(&mut file).filter(|start| *start < len);
    let Some(start) = start else {
        return Ok(vec![check(Problem, "download", "The download is not complete", "The file ends before the app itself begins. Download it again.")]);
    };
    let mut inside = [0; 48];
    file.seek(SeekFrom::Start(start))?;
    let _ = file.read_exact(&mut inside);
    if inside.starts_with(b"hsqs") {
        let size = u64::from_le_bytes(inside[40..48].try_into().expect("eight bytes"));
        if start.saturating_add(size) > len {
            checks.push(check(Problem, "download", "The download is not complete", format!("It should be at least {} but is {}. Download it again.", format::size(start.saturating_add(size)), format::size(len))));
        } else {
            checks.push(check(Good, "download", "The download is complete", format::size(len)));
        }
    }
    // The starter loads FUSE by name while running, so it is not in its list of libraries.
    let mut starter = vec![0; start.min(16 << 20) as usize];
    file.seek(SeekFrom::Start(0))?;
    file.read_exact(&mut starter)?;
    let has = |text: &[u8]| starter.windows(text.len()).any(|window| window == text);
    let wide = starter.get(4) == Some(&2);
    if has(b"libfuse.so.2") && !system_libraries().contains(&("libfuse.so.2".into(), wide)) {
        checks.push(check(Problem, "package-x", "FUSE 2 is missing", "This AppImage opens itself with it. Install it with: sudo pacman -S fuse2"));
    } else if !Path::new("/dev/fuse").exists() {
        checks.push(check(Problem, "package-x", "FUSE is not available", "AppImages open themselves with it. Restart after a system update, or start it with --appimage-extract-and-run."));
    } else {
        checks.push(check(Good, "package", "FUSE is ready", "AppImages open themselves with it."));
    }
    Ok(checks)
}

fn executable(path: &Path) -> bool {
    rustix::fs::access(path, rustix::fs::Access::EXEC_OK).is_ok()
}

fn permission_check(path: &Path) -> Check {
    if on_noexec(path) {
        return check(Problem, "hard-drive", "This disk doesn’t allow running apps", "It is mounted with noexec. Copy the app to your home folder and open it from there.");
    }
    // Asking the system also says no for a disk that forbids it, so that comes first.
    if executable(path) {
        return check(Good, "lock-open", "Allowed to run", "It has permission to run as a program.");
    }
    let mut found = check(Problem, "lock-open", "Not allowed to run yet", "Downloads arrive without permission to run. Allow it only if you trust where this came from.");
    if path.metadata().is_ok_and(|meta| std::os::unix::fs::MetadataExt::uid(&meta) == rustix::process::getuid().as_raw()) {
        found.fix = Some(Action::new("allow", "Allow It to Run").confirm("Only do this for an app you trust.").main());
    } else {
        found.detail = "It belongs to another user, so only an administrator can allow it.".into();
    }
    found
}

fn on_noexec(path: &Path) -> bool {
    rustix::fs::statvfs(path).is_ok_and(|stat| stat.f_flag.contains(rustix::fs::StatVfsMountFlags::NOEXEC))
}

fn origin(path: &Path) -> Vec<Check> {
    let mut checks = Vec::new();
    let full = path.canonicalize().unwrap_or_else(|_| path.into());
    match run("pacman", &["-Qqo", "--", &full.to_string_lossy()]) {
        Ok(package) => {
            let package = package.trim();
            let info = run("pacman", &["-Qi", "--", package]).unwrap_or_default();
            let get = |key: &str| info.lines().find(|line| line.starts_with(key)).and_then(|line| line.split_once(" : ")).map(|(_, value)| value.trim().to_string());
            let maker = [get("URL"), get("Packager").map(|by| format!("packaged by {}", by.split(" <").next().unwrap_or(&by)))].into_iter().flatten().collect::<Vec<_>>().join(", ");
            checks.push(check(Fact, "fingerprint", format!("From the package {package}"), maker));
        }
        Err(_) => checks.push(match super::downloads::source(path) {
            Some(site) => check(Fact, "globe", format!("Downloaded from {site}"), "Your browser noted this on the file."),
            None => check(Fact, "fingerprint", "Nobody vouches for this file", "No package owns it, and it doesn’t say where it was downloaded."),
        }),
    }
    checks
}

/// Looks at a file and at what it starts. `depth` stops shortcuts that point at each other.
fn examine(path: &Path, depth: usize) -> Result<Vec<Check>> {
    if path.is_dir() {
        bail!("Choose the app’s own file, not its folder");
    }
    if path.exists() && !path.is_file() {
        bail!("{} is not a normal file", format::file_name(path));
    }
    let mut file = std::fs::File::open(path).with_context(|| format!("could not read {}", format::file_name(path)))?;
    let mut head = Vec::new();
    std::io::Read::by_ref(&mut file).take(4096).read_to_end(&mut head)?;
    let ext = format::extension(path);
    if head.is_empty() {
        return Ok(vec![check(Problem, "file-x", "The file is empty", "The download failed. Download it again.")]);
    }
    if ext == "desktop" {
        return check_shortcut(path, depth);
    }
    if head.starts_with(b"\x7fELF") {
        let elf = read_elf(path)?;
        let appimage = head.len() > 10 && head[8..10] == *b"AI";
        let mut checks = vec![check(Fact, "file", if appimage { "An AppImage" } else { "A Linux program" }, format::size(path.metadata()?.len())), permission_check(path)];
        checks.extend(check_elf(path, &elf));
        if appimage && runs_here(&elf) {
            checks.extend(check_appimage(path)?);
        }
        return Ok(checks);
    }
    if head.starts_with(b"#!") {
        let mut checks = vec![check(Fact, "file-text", "A script", format::size(path.metadata()?.len())), permission_check(path)];
        checks.extend(check_script(&head));
        return Ok(checks);
    }
    let start = String::from_utf8_lossy(&head[..head.len().min(512)]).to_lowercase();
    let wrong = |title: &str, detail: &str| Ok(vec![check(Problem, "file-x", title, detail)]);
    if start.contains("<html") || start.contains("<!doctype html") {
        return wrong("This is a web page, not an app", "The site sent a page instead of the file. Go back to it and download again.");
    }
    match ext.as_str() {
        "exe" | "msi" => wrong("A Windows app", "Linux can’t run it by itself. Bottles or Wine can run many of them."),
        "dmg" | "pkg" => wrong("A Mac app", "It can’t run on Linux. Look for a Linux download."),
        "deb" => wrong("A package for Debian and Ubuntu", "Look for the same app in the AUR, on Flathub, or as an AppImage."),
        "rpm" => wrong("A package for Fedora and openSUSE", "Look for the same app in the AUR, on Flathub, or as an AppImage."),
        "zst" | "xz" if format::file_name(path).contains(".pkg.tar.") => wrong("A pacman package", "It has to be installed first, with: sudo pacman -U and the file’s name."),
        "flatpak" | "flatpakref" => wrong("A Flatpak app", "It has to be installed first, with: flatpak install and the file’s name."),
        "jar" => Ok(vec![interpreter_check("java"), check(Fact, "file", "A Java app", "Open it with: java -jar and the file’s name.")]),
        "zip" | "tar" | "gz" | "xz" | "7z" | "bz2" | "zst" | "rar" => wrong("A packed folder", "Unpack it with Zip & Unzip first, then check the app inside."),
        _ if ext == "appimage" => wrong("Not a working AppImage", "The file does not start like one. The download is broken, so download it again."),
        _ => wrong("Not something that can be opened as an app", "It is not a program, a script or a shortcut."),
    }
}

fn check_shortcut(path: &Path, depth: usize) -> Result<Vec<Check>> {
    let entry = desktop::read(path).context("could not read the shortcut")?;
    let mut checks = vec![check(Fact, "app-window", if entry.name.is_empty() { "A shortcut".into() } else { format!("A shortcut to {}", entry.name) }, entry.comment.clone())];
    if entry.kind != "Application" {
        checks.push(check(if entry.kind.is_empty() { Problem } else { Fact }, "file-x", "It does not open an app", "Its Type line does not say Application."));
        return Ok(checks);
    }
    if entry.hidden {
        checks.push(check(Problem, "eye-off", "The shortcut is turned off", "It says Hidden=true, which menus treat as deleted."));
    }
    // The desktop trusts shortcuts in the menu folders, and asks about others.
    let trusted = path.starts_with("/usr") || path.components().any(|part| part.as_os_str() == "applications" || part.as_os_str() == "autostart");
    if !trusted && !executable(path) {
        let mut found = permission_check(path);
        found.verdict = if found.fix.is_some() { Maybe } else { found.verdict };
        found.title = "Not trusted yet".into();
        found.detail = "Outside the app menu, your desktop asks before it opens a shortcut without permission to run.".into();
        checks.push(found);
    }
    if !entry.try_exec.is_empty() && desktop::find_program(&entry.try_exec).is_none() {
        checks.push(check(Problem, "package-x", format!("{} isn’t installed", entry.try_exec), "The shortcut hides itself until it is."));
    }
    let Some(program) = entry.program() else {
        checks.push(check(Problem, "code", "It starts nothing", "Its Exec line is missing or empty."));
        return Ok(checks);
    };
    match desktop::find_program(&program) {
        None => checks.push(check(Problem, "package-x", format!("{program} is not there"), "The app was moved or removed. Install it again, or make a new shortcut.")),
        Some(target) => {
            checks.push(check(Good, "link-2", "The app it starts exists", format::tilde(&target)));
            if depth < 2 && target.extension().is_none_or(|ext| ext != "desktop") {
                // Only the bad news matters for a program that is part of the system.
                checks.extend(examine(&target, depth + 1)?.into_iter().filter(|check| check.verdict == Problem).map(|mut check| {
                    check.fix = None;
                    check.detail = format!("{}: {}", format::file_name(&target), check.detail);
                    check
                }));
            }
        }
    }
    Ok(checks)
}

impl Source for FixApp {
    fn page(&self) -> Page {
        Page {
            about_title: "What it looks for",
            about: "Permission to run, broken downloads, apps made for another kind of computer, missing shared libraries, missing FUSE for AppImages, missing script programs, and shortcuts to apps that are gone. The file is only read. Nothing in it is ever run, so checking an app you don’t trust is safe.",
            empty: ("hammer", "Drop an app here", "An AppImage, a shortcut, a script or any program that does nothing when you open it."),
            busy: "Checking…",
            search: None,
            choose: Some(Choose { label: "Choose File…", folder: false }),
        }
    }

    fn open(&self, paths: Vec<PathBuf>) {
        *self.0.lock().unwrap() = paths.into_iter().next();
    }

    fn load(&self) -> Result<Loaded> {
        let Some(path) = self.0.lock().unwrap().clone() else { return Ok(Loaded::default()) };
        let mut checks = examine(&path, 0)?;
        checks.extend(origin(&path));
        let problems = checks.iter().filter(|check| check.verdict == Problem).count();
        checks.sort_by_key(|check| [Problem, Maybe, Good, Fact].iter().position(|verdict| *verdict == check.verdict));
        let rows = checks
            .into_iter()
            .enumerate()
            .map(|(i, check)| {
                let (section, badge) = match check.verdict {
                    Problem => ("Stops it from opening", Some(("Problem", Tone::Bad))),
                    Maybe => ("Worth a look", Some(("Check", Tone::Warn))),
                    Good => ("Fine", Some(("OK", Tone::Good))),
                    Fact => ("About this file", None),
                };
                let mut row = Row::new(i.to_string(), check.icon, check.title, check.detail).section(section);
                row.badge = badge.map(|(text, tone)| (text.to_string(), tone));
                row.actions.extend(check.fix);
                row
            })
            .collect();
        let note = if problems == 0 { "Nothing here should stop it. If it still won’t open, start it from a terminal to read its own message." } else { "Fix these and try to open it again." };
        let totals = Totals { title: "Found".into(), number: problems.to_string(), unit: if problems == 1 { "problem" } else { "problems" }.into(), note: note.into(), actions: Vec::new() };
        Ok(Loaded { rows, totals, subject: Some(path), ..Loaded::default() })
    }

    fn act(&self, _: &str, act: Act) -> Result<Outcome> {
        let path = self.0.lock().unwrap().clone().context("Choose a file first")?;
        if let Act::Press("allow") = act {
            let mode = path.metadata()?.permissions().mode();
            // Whoever may read it may run it, and the owner always.
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode | 0o100 | (mode & 0o044) >> 2))?;
            if !executable(&path) {
                bail!("The disk this file is on doesn’t keep that permission. Copy the app to your home folder first.");
            }
            return Ok(Outcome::Done(format!("{} may run now", format::file_name(&path))));
        }
        Ok(Outcome::Quiet)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_readelf() {
        let text = "  Class:                             ELF64\n  Machine:                           Advanced Micro Devices X86-64\n      [Requesting program interpreter: /lib64/ld-linux-x86-64.so.2]\n 0x0000000000000001 (NEEDED)             Shared library: [libfoo.so.1]\n 0x000000000000001d (RUNPATH)            Library runpath: [$ORIGIN/lib:/opt/x]\n";
        let elf = parse_elf(text, Path::new("/app"));
        assert!(elf.wide && elf.machine.contains("X86-64"));
        assert_eq!(elf.interpreter.as_deref(), Some("/lib64/ld-linux-x86-64.so.2"));
        assert_eq!(elf.needed, ["libfoo.so.1"]);
        assert_eq!(elf.paths, [PathBuf::from("/app/lib"), PathBuf::from("/opt/x")]);
    }

    #[test]
    fn allows_a_script_to_run() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("-odd name.sh");
        std::fs::write(&path, "#!/bin/no-such-shell\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
        let problems = |path: &Path| examine(path, 0).unwrap().iter().filter(|check| check.verdict == Problem).count();
        assert_eq!(problems(&path), 2);
        let fix = FixApp(Mutex::new(Some(path.clone())));
        fix.act("0", Act::Press("allow")).unwrap();
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o750);
        assert_eq!(problems(&path), 1);
    }
}
