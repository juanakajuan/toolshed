//! Replaces the words in Word, OpenDocument and HTML files and leaves everything around them alone.

use std::io::{Cursor, Read, Write};
use std::path::Path;

use anyhow::{Context, Result, bail};

use crate::format;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Word,
    OpenDocument,
    Html,
}

/// A stretch of text inside a file, and which paragraph it belongs to.
struct Node {
    at: std::ops::Range<usize>,
    text: String,
    /// Text in the same paragraph with the same style is one piece to the reader.
    style: String,
}

pub struct Translated {
    pub bytes: Vec<u8>,
    pub text: String,
    pub blocks: usize,
    /// Paragraphs whose bold words or links could not be placed again.
    pub simplified: usize,
}

fn unescape(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out += &rest[..at];
        rest = &rest[at..];
        let end = rest.find(';').filter(|end| *end < 12);
        let known = end.and_then(|end| {
            let name = &rest[1..end];
            let c = match name {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                "apos" => '\'',
                "nbsp" => '\u{a0}',
                "ndash" => '–',
                "mdash" => '—',
                "hellip" => '…',
                "rsquo" => '’',
                "lsquo" => '‘',
                "ldquo" => '“',
                "rdquo" => '”',
                _ => {
                    let number = name.strip_prefix('#')?;
                    let code = match number.strip_prefix(['x', 'X']) {
                        Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                        None => number.parse().ok()?,
                    };
                    char::from_u32(code)?
                }
            };
            Some((c, end))
        });
        match known {
            Some((c, end)) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out + rest
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// HTML tags that sit inside a sentence. Any other tag ends the paragraph.
const INLINE: &[&str] = &["a", "abbr", "b", "bdi", "bdo", "big", "cite", "del", "dfn", "em", "font", "i", "ins", "label", "mark", "q", "s", "small", "span", "strike", "strong", "sub", "sup", "time", "u", "wbr"];
const UNTOUCHED: &[&str] = &["script", "style", "code", "pre", "kbd", "samp", "textarea", "svg", "math"];

/// Finds the paragraphs of a file, each as its stretches of text.
fn paragraphs(source: &str, kind: Kind) -> Vec<Vec<Node>> {
    let mut found: Vec<Vec<Node>> = vec![Vec::new()];
    let mut at = 0;
    let (mut in_text, mut depth, mut style) = (false, 0usize, String::new());
    // For Word: the open link, and how many tabs and line breaks came before.
    let (mut link, mut breaks) = (String::new(), 0);
    while at < source.len() {
        if !source[at..].starts_with('<') {
            let end = source[at..].find('<').map_or(source.len(), |n| at + n);
            let wanted = match kind {
                Kind::Word => in_text,
                Kind::OpenDocument => depth > 0,
                Kind::Html => true,
            };
            if wanted {
                found.last_mut().expect("never empty").push(Node { at: at..end, text: unescape(&source[at..end]), style: style.clone() });
            }
            at = end;
            continue;
        }
        let end = if source[at..].starts_with("<!--") {
            source[at..].find("-->").map_or(source.len(), |n| at + n + 3)
        } else {
            source[at..].find('>').map_or(source.len(), |n| at + n + 1)
        };
        let tag = &source[at..end];
        let closing = tag.starts_with("</");
        let name = tag.trim_start_matches(['<', '/']).split(|c: char| c.is_whitespace() || matches!(c, '>' | '/')).next().unwrap_or("").to_string();
        let empty = tag.ends_with("/>");
        match kind {
            Kind::Word => match name.as_str() {
                "w:p" => found.push(Vec::new()),
                "w:t" => in_text = !closing && !empty,
                "w:r" if !closing => style = format!("{link}|{breaks}|"),
                "w:rPr" if !closing && !empty => {
                    let close = source[end..].find("</w:rPr>").map_or(end, |n| end + n);
                    style = format!("{link}|{breaks}|{}", &source[end..close]);
                    at = close;
                    continue;
                }
                // Links and other fields keep their own words apart.
                "w:hyperlink" => link = if closing || empty { String::new() } else { tag.to_string() },
                "w:tab" | "w:br" | "w:cr" if !closing => {
                    breaks += 1;
                    style = format!("{breaks}{style}");
                }
                _ => {}
            },
            Kind::OpenDocument => match name.as_str() {
                "text:p" | "text:h" if !empty => {
                    found.push(Vec::new());
                    depth = if closing { depth.saturating_sub(1) } else { depth + 1 };
                }
                "text:note-citation" | "office:annotation" if !closing && !empty => {
                    let close = format!("</{name}>");
                    at = source[end..].find(&close).map_or(end, |n| end + n + close.len());
                    continue;
                }
                _ => style = at.to_string(),
            },
            Kind::Html => {
                let name = name.to_ascii_lowercase();
                if UNTOUCHED.contains(&name.as_str()) && !closing && !empty {
                    let close = format!("</{name}");
                    let lower = source[end..].to_ascii_lowercase();
                    at = lower.find(&close).map_or(source.len(), |n| end + n);
                    found.push(Vec::new());
                    continue;
                }
                if INLINE.contains(&name.as_str()) {
                    style = at.to_string();
                } else {
                    found.push(Vec::new());
                }
            }
        }
        at = end;
    }
    found.retain(|nodes| nodes.iter().any(|node| node.text.chars().any(char::is_alphabetic)));
    found
}

/// The words of an HTML file, a paragraph per block.
pub fn plain_text(html: &str) -> String {
    paragraphs(html, Kind::Html)
        .iter()
        .map(|nodes| nodes.iter().map(|node| node.text.as_str()).collect::<String>().split_whitespace().collect::<Vec<_>>().join(" "))
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Where each piece of a translated paragraph goes. `None` if the model lost or doubled a mark.
fn split_marks(line: &str, pieces: usize) -> Option<Vec<String>> {
    if pieces == 1 {
        return Some(vec![line.to_string()]);
    }
    let mut found = vec![None; pieces];
    let mut rest = line;
    while let Some(open) = rest.find("<g") {
        // Words the model put between marks go with the piece before.
        let (stray, tail) = rest.split_at(open);
        let (n, tail) = tail[2..].split_once('>')?;
        let n: usize = n.parse().ok()?;
        let (inside, tail) = tail.split_once(&format!("</g{n}>"))?;
        let slot = found.get_mut(n.checked_sub(1)?)?;
        if slot.is_some() || stray.chars().any(char::is_alphanumeric) {
            return None;
        }
        *slot = Some(format!("{stray}{inside}"));
        rest = tail;
    }
    if rest.chars().any(char::is_alphanumeric) {
        return None;
    }
    let mut found: Vec<String> = found.into_iter().collect::<Option<_>>()?;
    found.last_mut()?.push_str(rest);
    Some(found)
}

/// Turns lines into another language, and tells for each whether its tags survived.
type Translate<'a> = &'a mut dyn FnMut(&[String]) -> Result<Vec<(String, bool)>>;

fn translate_source(source: &str, kind: Kind, translate: Translate) -> Result<(String, Vec<String>, usize)> {
    let paragraphs = paragraphs(source, kind);
    // Neighbours with one style are one piece: Word splits sentences for its own reasons.
    let grouped: Vec<Vec<Vec<&Node>>> = paragraphs
        .iter()
        .map(|nodes| {
            let mut groups: Vec<Vec<&Node>> = Vec::new();
            for node in nodes {
                match groups.last_mut() {
                    Some(last) if last[0].style == node.style || node.text.trim().is_empty() && kind == Kind::Word => last.push(node),
                    _ => groups.push(vec![node]),
                }
            }
            groups
        })
        .collect();
    let words = |group: &[&Node]| group.iter().map(|node| node.text.as_str()).collect::<String>();
    let lines: Vec<String> = grouped
        .iter()
        .map(|groups| {
            let line = if groups.len() == 1 {
                words(&groups[0])
            } else {
                groups.iter().enumerate().map(|(i, group)| format!("<g{0}>{1}</g{0}>", i + 1, words(group))).collect()
            };
            line.split_whitespace().collect::<Vec<_>>().join(" ")
        })
        .collect();
    let translated = translate(&lines)?;
    let mut edits: Vec<(std::ops::Range<usize>, String)> = Vec::new();
    let (mut texts, mut simplified) = (Vec::new(), 0);
    let marks = regex::Regex::new(r"</?g\d+>").expect("a valid pattern");
    for (groups, (line, _)) in grouped.iter().zip(&translated) {
        let plain = marks.replace_all(line, "").trim().to_string();
        if plain.is_empty() {
            bail!("The model left a paragraph empty. Try again, or try a larger model");
        }
        let pieces = split_marks(line, groups.len()).unwrap_or_else(|| {
            simplified += 1;
            // Without the marks, everything takes the look of the longest piece.
            let longest = (0..groups.len()).max_by_key(|i| words(&groups[*i]).len()).unwrap_or(0);
            (0..groups.len()).map(|i| if i == longest { plain.clone() } else { String::new() }).collect()
        });
        for (group, piece) in groups.iter().zip(pieces) {
            let before = words(group);
            // The space around a piece holds sentences and indented HTML together.
            let lead = &before[..before.len() - before.trim_start().len()];
            let tail = if before.trim().is_empty() { "" } else { &before[before.trim_end().len()..] };
            let whole = if piece.is_empty() { String::new() } else { format!("{lead}{}{tail}", piece.trim()) };
            for (i, node) in group.iter().enumerate() {
                edits.push((node.at.clone(), if i == 0 { escape(&whole) } else { String::new() }));
            }
        }
        texts.push(plain);
    }
    let (mut out, mut at) = (String::new(), 0);
    for (range, new) in edits {
        out += &source[at..range.start];
        // Word drops spaces at the ends unless it is told to keep them.
        if kind == Kind::Word && out.ends_with("<w:t>") && new.trim() != new {
            out.truncate(out.len() - 1);
            out += " xml:space=\"preserve\">";
        }
        out += &new;
        at = range.end;
    }
    out += &source[at..];
    Ok((out, texts, simplified))
}

/// Translates a file in place. `translate` gets one line per paragraph.
pub fn translate(path: &Path, ext: &str, mut translate: impl FnMut(&[String]) -> Result<Vec<(String, bool)>>) -> Result<Translated> {
    let name = format::file_name(path);
    let kind = match ext {
        "docx" => Kind::Word,
        "odt" => Kind::OpenDocument,
        _ => Kind::Html,
    };
    let bytes = std::fs::read(path).with_context(|| format!("could not read {name}"))?;
    let nothing = || format!("{name} has no text in it");
    if kind == Kind::Html {
        let source = String::from_utf8(bytes).map_err(|_| anyhow::anyhow!("{name} isn’t UTF-8 text"))?;
        let (out, texts, simplified) = translate_source(&source, kind, &mut translate)?;
        if texts.is_empty() {
            bail!(nothing());
        }
        return Ok(Translated { bytes: out.into_bytes(), blocks: texts.len(), text: texts.join("\n\n"), simplified });
    }
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).with_context(|| format!("{name} is damaged or has a password"))?;
    let wanted = |part: &str| match kind {
        Kind::Word => {
            part == "word/document.xml"
                || ["word/header", "word/footer", "word/footnotes", "word/endnotes"].iter().any(|start| part.starts_with(start)) && part.ends_with(".xml")
        }
        _ => part == "content.xml",
    };
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let (mut texts, mut simplified) = (Vec::new(), 0);
    for ix in 0..archive.len() {
        let mut part = archive.by_index(ix)?;
        let part_name = part.name()?.into_owned();
        if !wanted(&part_name) {
            drop(part);
            writer.raw_copy_file(archive.by_index_raw(ix)?)?;
            continue;
        }
        let mut source = String::new();
        part.read_to_string(&mut source).with_context(|| format!("could not read the text of {name}"))?;
        drop(part);
        let (out, mut found, lost) = translate_source(&source, kind, &mut translate)?;
        texts.append(&mut found);
        simplified += lost;
        writer.start_file(part_name, zip::write::SimpleFileOptions::default())?;
        writer.write_all(out.as_bytes())?;
    }
    if texts.is_empty() {
        bail!(nothing());
    }
    let bytes = writer.finish()?.into_inner();
    Ok(Translated { bytes, blocks: texts.len(), text: texts.join("\n\n"), simplified })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn upper(source: &str, kind: Kind) -> String {
        let marks = regex::Regex::new(r"(</?g\d+>)|([^<]+)").unwrap();
        translate_source(source, kind, &mut |lines| {
            Ok(lines.iter().map(|line| (marks.replace_all(line, |c: &regex::Captures| c.get(1).map_or_else(|| c[0].to_uppercase(), |tag| tag.as_str().into())).into_owned(), true)).collect())
        })
        .unwrap()
        .0
    }

    #[test]
    fn word_keeps_runs() {
        let source = r#"<w:p w:x="1"><w:pPr><w:rPr><w:b/></w:rPr></w:pPr><w:r><w:t>Pay &amp; </w:t></w:r><w:r><w:t>go </w:t></w:r><w:r><w:rPr><w:b/></w:rPr><w:t>now</w:t></w:r></w:p>"#;
        let expected = r#"<w:p w:x="1"><w:pPr><w:rPr><w:b/></w:rPr></w:pPr><w:r><w:t xml:space="preserve">PAY &amp; GO </w:t></w:r><w:r><w:t></w:t></w:r><w:r><w:rPr><w:b/></w:rPr><w:t>NOW</w:t></w:r></w:p>"#;
        assert_eq!(upper(source, Kind::Word), expected);
    }

    #[test]
    fn html_leaves_code_alone() {
        let source = "<!-- hi --><p class=\"a\">See <a href=\"x\">this</a> page</p><script>let a = 1 < 2;</script><pre>keep</pre><h1>Top</h1>";
        assert_eq!(upper(source, Kind::Html), source.replace("See", "SEE").replace("this", "THIS").replace(" page", " PAGE").replace("Top", "TOP"));
    }

    #[test]
    fn marks_must_all_come_back() {
        assert_eq!(split_marks("<g2>b</g2> <g1>a</g1>.", 2), Some(vec![" a".into(), "b.".into()]));
        assert_eq!(split_marks("<g1>a</g1> b", 2), None);
    }
}
