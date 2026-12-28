//! Reads the parts of .desktop files the tools need.

use std::path::{Path, PathBuf};

#[derive(Clone, Default)]
pub struct Entry {
    pub name: String,
    pub comment: String,
    pub icon: String,
    pub exec: String,
    pub try_exec: String,
    pub kind: String,
    pub wm_class: String,
    pub hidden: bool,
    pub no_display: bool,
    pub only_in: Vec<String>,
    pub not_in: Vec<String>,
    /// X-GNOME-Autostart-enabled, on unless the file says otherwise.
    pub autostart: bool,
}

pub fn parse(text: &str) -> Entry {
    let mut entry = Entry { autostart: true, ..Entry::default() };
    let mut inside = false;
    let list = |value: &str| value.split(';').filter(|part| !part.is_empty()).map(String::from).collect();
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            inside = line == "[Desktop Entry]";
            continue;
        }
        let Some((key, value)) = line.split_once('=').filter(|_| inside && !line.starts_with('#')) else { continue };
        let value = value.trim();
        match key.trim() {
            "Name" => entry.name = value.into(),
            "Comment" => entry.comment = value.into(),
            "Icon" => entry.icon = value.into(),
            "Exec" => entry.exec = value.into(),
            "TryExec" => entry.try_exec = value.into(),
            "Type" => entry.kind = value.into(),
            "StartupWMClass" => entry.wm_class = value.into(),
            "Hidden" => entry.hidden = value == "true",
            "NoDisplay" => entry.no_display = value == "true",
            "OnlyShowIn" => entry.only_in = list(value),
            "NotShowIn" => entry.not_in = list(value),
            "X-GNOME-Autostart-enabled" => entry.autostart = value != "false",
            _ => {}
        }
    }
    entry
}

pub fn read(path: &Path) -> Option<Entry> {
    Some(parse(&String::from_utf8_lossy(&std::fs::read(path).ok()?)))
}

impl Entry {
    /// Splits the command into words the way the desktop does, without running it.
    pub fn words(&self) -> Vec<String> {
        let (mut words, mut word, mut quoted, mut started) = (Vec::new(), String::new(), false, false);
        // `\\` is one backslash in the file itself, before quoting is looked at.
        let text = self.exec.replace("\\\\", "\\");
        let mut chars = text.chars();
        while let Some(c) = chars.next() {
            match c {
                '"' => (quoted, started) = (!quoted, true),
                '\\' if quoted => word.extend(chars.next()),
                ' ' | '\t' if !quoted => {
                    if started || !word.is_empty() {
                        words.push(std::mem::take(&mut word));
                    }
                    started = false;
                }
                c => word.push(c),
            }
        }
        if started || !word.is_empty() {
            words.push(word);
        }
        words
    }

    /// The program itself, past `env` and its settings.
    pub fn program(&self) -> Option<String> {
        let words = self.words();
        let mut words = words.into_iter().peekable();
        if words.peek().is_some_and(|word| word == "env" || word == "/usr/bin/env") {
            words.next();
            while words.peek().is_some_and(|word| word.contains('=') || word.starts_with('-')) {
                words.next();
            }
        }
        words.next()
    }

    pub fn for_this_desktop(&self) -> bool {
        let current = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
        let here = |names: &[String]| current.split(':').any(|desktop| names.iter().any(|name| name.eq_ignore_ascii_case(desktop)));
        (self.only_in.is_empty() || here(&self.only_in)) && !here(&self.not_in)
    }
}

/// The picture of an app's icon, from the usual places.
pub fn icon(name: &str) -> Option<PathBuf> {
    if name.is_empty() {
        return None;
    }
    if name.starts_with('/') {
        let path = PathBuf::from(name);
        return (path.is_file() && !name.ends_with(".xpm")).then_some(path);
    }
    let data = dirs::data_dir().unwrap_or_default();
    let roots = [data.join("icons"), data.join("flatpak/exports/share/icons"), "/var/lib/flatpak/exports/share/icons".into(), "/usr/share/icons".into()];
    let sizes = ["128x128", "64x64", "256x256", "48x48", "scalable", "512x512", "32x32"];
    let themed = roots.iter().flat_map(|root| sizes.iter().map(move |size| root.join("hicolor").join(size).join("apps").join(name)));
    themed
        .chain([PathBuf::from("/usr/share/pixmaps").join(name)])
        .flat_map(|base| ["png", "svg"].map(|ext| PathBuf::from(format!("{}.{ext}", base.display()))))
        .find(|path| path.is_file())
}

/// Finds a program on the PATH, or checks a full path.
pub fn find_program(name: &str) -> Option<PathBuf> {
    if name.contains('/') {
        return Some(PathBuf::from(name)).filter(|path| path.is_file());
    }
    std::env::split_paths(&std::env::var_os("PATH")?).map(|dir| dir.join(name)).find(|path| path.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_program_in_a_command() {
        let program = |exec: &str| Entry { exec: exec.into(), ..Entry::default() }.program();
        assert_eq!(program("env A=1 B=2 /opt/app/run --x %U").as_deref(), Some("/opt/app/run"));
        assert_eq!(program(r#""/home/ana/My Apps/a \"b\".AppImage" %f"#).as_deref(), Some(r#"/home/ana/My Apps/a "b".AppImage"#));
        assert_eq!(program(""), None);
    }

    #[test]
    fn reads_only_the_main_group() {
        let entry = parse("[Desktop Entry]\nName=App\nHidden=true\n[Desktop Action new]\nName=New Window\nHidden=false\n");
        assert_eq!((entry.name.as_str(), entry.hidden), ("App", true));
    }
}
