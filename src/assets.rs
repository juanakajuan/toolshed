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

/// A model for recognizing things in pictures.
pub fn model(name: &str) -> &'static [u8] {
    ASSETS.get_file(format!("models/{name}")).expect("models are embedded").contents()
}

pub fn fonts() -> impl Iterator<Item = &'static [u8]> {
    let fonts = ASSETS.get_dir("fonts").expect("fonts are embedded");
    fonts.files().filter(|file| file.path().extension().is_some_and(|ext| ext == "ttf")).map(|file| file.contents())
}

pub fn load_fonts(cx: &App) -> Result<()> {
    cx.text_system().add_fonts(fonts().map(Cow::Borrowed).collect())
}
