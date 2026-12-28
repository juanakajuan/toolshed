//! Translates the fixed texts of the app. The English text is the key, and a missing one stays English.
//!
//! Only `&'static str` is looked up, never a `String`: file names and typed text can't be
//! mistaken for a label that way.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui::SharedString;

use crate::store::Language;

static SPANISH: LazyLock<HashMap<String, String>> = LazyLock::new(|| serde_json::from_str(include_str!("../assets/i18n/es.json")).expect("the Spanish table is valid JSON"));

static IN_SPANISH: AtomicBool = AtomicBool::new(false);

/// Sets the language, following the locale unless one is picked.
pub fn choose(language: Language) {
    let spanish = match language {
        Language::Spanish => true,
        Language::English => false,
        Language::System => ["LC_ALL", "LC_MESSAGES", "LANG"].iter().find_map(|name| std::env::var(name).ok().filter(|value| !value.is_empty())).is_some_and(|locale| locale.starts_with("es")),
    };
    IN_SPANISH.store(spanish, Ordering::Relaxed);
}

/// The text in the current language.
pub fn tr(text: &'static str) -> SharedString {
    let found = if IN_SPANISH.load(Ordering::Relaxed) { SPANISH.get(text).map(String::as_str) } else { None };
    SharedString::new_static(found.unwrap_or(text))
}

/// Translates a sentence and then fills each `{}` in it.
pub fn trf(text: &'static str, values: &[&dyn std::fmt::Display]) -> String {
    let text = tr(text);
    let mut parts = text.split("{}");
    let mut out = parts.next().unwrap_or("").to_string();
    for (i, part) in parts.enumerate() {
        if let Some(value) = values.get(i) {
            out += &value.to_string();
        }
        out += part;
    }
    out
}

/// "3 files" in the current language, if it isn't English. The table has both forms, as "# file": "archivo|archivos".
pub fn count(n: usize, noun: &str) -> Option<String> {
    if !IN_SPANISH.load(Ordering::Relaxed) {
        return None;
    }
    let (one, many) = SPANISH.get(&format!("# {noun}"))?.split_once('|')?;
    Some(if n == 1 { format!("1 {one}") } else { format!("{} {many}", crate::format::thousands(n as u64)) })
}

/// A text in every other language, with the language's code.
pub fn all(text: &str) -> impl Iterator<Item = (&'static str, &'static str)> {
    SPANISH.get(text).map(|text| ("es", text.as_str())).into_iter()
}

/// A text for a widget to show.
pub trait Label {
    fn label(self) -> SharedString;
}

impl Label for &'static str {
    fn label(self) -> SharedString {
        tr(self)
    }
}

impl Label for String {
    fn label(self) -> SharedString {
        self.into()
    }
}

impl Label for SharedString {
    fn label(self) -> SharedString {
        self
    }
}

impl Label for &SharedString {
    fn label(self) -> SharedString {
        self.clone()
    }
}

impl Label for Cow<'static, str> {
    fn label(self) -> SharedString {
        match self {
            Cow::Borrowed(text) => tr(text),
            Cow::Owned(text) => text.into(),
        }
    }
}
