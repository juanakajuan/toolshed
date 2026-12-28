use std::borrow::Cow;

use gpui::{App, AssetSource, Result, SharedString};
use include_dir::{Dir, include_dir};

static ASSETS: Dir = include_dir!("$CARGO_MANIFEST_DIR/assets");

pub const WORDS: &str = include_str!("../assets/words.txt");

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(ASSETS.get_file(path).map(|file| Cow::Borrowed(file.contents())))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Ok(ASSETS
            .get_dir(path)
            .into_iter()
            .flat_map(|dir| dir.files())
            .filter_map(|file| file.path().to_str())
            .map(|path| SharedString::from(path.to_string()))
            .collect())
    }
}

pub fn load_fonts(cx: &App) -> Result<()> {
    let fonts = ASSETS
        .get_dir("fonts")
        .expect("fonts are embedded")
        .files()
        .filter(|file| file.path().extension().is_some_and(|ext| ext == "ttf"))
        .map(|file| Cow::Borrowed(file.contents()))
        .collect();
    cx.text_system().add_fonts(fonts)
}
