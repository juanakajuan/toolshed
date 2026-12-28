pub mod vision;
pub mod scan;
pub mod convert;
pub mod browser;
pub mod capture;
pub mod crop_video;
pub mod diff;
pub mod docs;
pub mod geo;
pub mod draw;
pub mod images;
pub mod llm;
pub mod markup;
pub mod media;
pub mod pdf_edit;
pub mod pdf_form;
pub mod rename;
pub mod speech;
pub mod system;
pub mod text;
pub mod watermark;

use anyhow::Result;

use crate::jobs::{Job, Output};

fn image_ext(format: &str) -> String {
    match format {
        "JPEG" => "jpg".into(),
        "TIFF" => "tif".into(),
        other => other.to_lowercase(),
    }
}

fn name_or(name: &str, fallback: &str) -> String {
    let name = name.trim().replace('/', "_");
    if name.is_empty() || name.starts_with('.') { fallback.into() } else { name }
}

/// Collects the numbered files a program wrote, in order, named after the input.
fn numbered(job: &Job, prefix: &str, ext: &str) -> Result<Vec<Output>> {
    let mut paths: Vec<_> = std::fs::read_dir(job.work(""))?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            let name = crate::format::file_name(path);
            name.starts_with(prefix) && name.ends_with(&format!(".{ext}"))
        })
        .collect();
    // Programs pad to different widths, so order by number.
    paths.sort_by_key(|path| {
        let digits: String = crate::format::file_name(path)[prefix.len()..].chars().take_while(char::is_ascii_digit).collect();
        digits.parse::<u32>().unwrap_or(0)
    });
    let width = paths.len().to_string().len().max(2);
    Ok(paths
        .into_iter()
        .enumerate()
        .map(|(i, path)| Output { path, name: format!("{} {:0width$}.{ext}", job.stem(), i + 1) })
        .collect())
}
