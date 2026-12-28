//! The list of tools. Adding a tool here puts it on the home screen, in search and in its category.

use crate::jobs::BatchSpec;
use crate::tools::text::TextSpec;
use crate::tools::{docs, images, media, text};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Category {
    Video,
    Audio,
    Images,
    Docs,
    Text,
    Files,
    Linux,
    Developer,
}

impl Category {
    pub const ALL: [Self; 8] = [Self::Video, Self::Audio, Self::Images, Self::Docs, Self::Text, Self::Files, Self::Linux, Self::Developer];

    pub fn name(self) -> &'static str {
        match self {
            Self::Video => "Video",
            Self::Audio => "Audio",
            Self::Images => "Images",
            Self::Docs => "Docs",
            Self::Text => "Text",
            Self::Files => "Files",
            Self::Linux => "Linux",
            Self::Developer => "Developer",
        }
    }

    pub fn blurb(self) -> &'static str {
        match self {
            Self::Video => "Trim, convert and shrink video",
            Self::Audio => "Clean up, trim and convert audio",
            Self::Images => "Convert, resize and clean up photos",
            Self::Docs => "Merge, split and convert docs",
            Self::Text => "Read, count and reshape text",
            Self::Files => "Unzip, find duplicates and rename in bulk",
            Self::Linux => "See what fills your disk and keep it awake",
            Self::Developer => "Format, decode, hash and compare, offline",
        }
    }

    pub fn tools(self) -> impl Iterator<Item = &'static Tool> {
        TOOLS.iter().filter(move |tool| tool.category == self)
    }
}

/// The small picture on a tool's card.
pub enum Art {
    Icon,
    /// A file turning into another kind.
    Convert(&'static str, &'static [&'static str]),
    Shrink { from: (&'static str, &'static str), to: (&'static str, &'static str), percent: &'static str },
    Speed,
    Frames,
    Resize(&'static str, &'static str),
    Trim,
    Join,
    Muted,
    Wave,
    WaveTrim,
    Rename,
    Photo(&'static str),
    Code(&'static [(&'static str, bool)]),
    Rows(&'static [(&'static str, &'static str)]),
    Pages { from: usize, to: usize, label: &'static str },
    Pills(&'static [&'static str]),
    Qr,
}

#[derive(Clone, Copy)]
pub enum Screen {
    Rename,
    Duplicates,
    QrCode,
    WordCounter,
    Storage,
    KeepAwake,
    Wifi,
}

pub enum Kind {
    Batch(&'static BatchSpec),
    Text(&'static TextSpec),
    Screen(Screen),
}

pub struct Tool {
    pub id: &'static str,
    pub name: &'static str,
    /// The name inside its own category's card, where "Video" is already said.
    pub short: &'static str,
    pub blurb: &'static str,
    pub category: Category,
    pub icon: &'static str,
    pub art: Art,
    pub kind: Kind,
}

#[allow(clippy::too_many_arguments)] // Keeps the table below to one line per tool.
const fn tool(id: &'static str, name: &'static str, short: &'static str, category: Category, icon: &'static str, kind: Kind, art: Art, blurb: &'static str) -> Tool {
    Tool { id, name, short, blurb, category, icon, art, kind }
}

use Category::*;
use Kind::{Batch, Text as TextTool};

pub static TOOLS: &[Tool] = &[
    tool("compress-video", "Compress Video", "Compress", Video, "minimize-2", Batch(&media::COMPRESS_VIDEO), Art::Shrink { from: ("MOV", "1.4 GB"), to: ("MP4", "186 MB"), percent: "−87%" }, "Shrink video files while keeping them looking great."),
    tool("convert-video", "Convert Video", "Convert", Video, "repeat", Batch(&media::CONVERT_VIDEO), Art::Convert("MOV", &["MP4", "WebM", "MKV"]), "Change videos to MP4, MOV, WebM or MKV."),
    tool("resize-video", "Resize Video", "Resize", Video, "scaling", Batch(&media::RESIZE_VIDEO), Art::Resize("3840 × 2160", "1920 × 1080"), "Change the dimensions of videos to a preset or exact size."),
    tool("trim-video", "Trim Video", "Trim", Video, "scissors", Batch(&media::TRIM_VIDEO), Art::Trim, "Cut the start and end of a clip without re-encoding."),
    tool("merge-videos", "Merge Videos", "Merge", Video, "combine", Batch(&media::MERGE_VIDEOS), Art::Join, "Join several clips into one video, in the order you choose."),
    tool("mute-video", "Mute Video", "Mute", Video, "volume-x", Batch(&media::MUTE_VIDEO), Art::Muted, "Remove the soundtrack from videos without re-encoding."),
    tool("change-speed", "Change Speed", "Change Speed", Video, "gauge", Batch(&media::CHANGE_SPEED), Art::Speed, "Speed up or slow down videos without chipmunk voices."),
    tool("extract-frames", "Extract Frames", "Extract Frames", Video, "images", Batch(&media::EXTRACT_FRAMES), Art::Frames, "Save stills from videos as PNG, JPEG or WebP images."),
    tool("video-to-gif", "Video to GIF", "Video to GIF", Video, "film", Batch(&media::VIDEO_TO_GIF), Art::Convert("MP4", &["GIF"]), "Turn clips into high-quality animated GIFs."),
    tool("extract-audio", "Extract Audio", "Extract", Audio, "file-audio", Batch(&media::EXTRACT_AUDIO), Art::Convert("MP4", &["MP3", "WAV", "FLAC"]), "Save the soundtrack of a video as an audio file."),
    tool("convert-audio", "Convert Audio", "Convert", Audio, "music", Batch(&media::CONVERT_AUDIO), Art::Convert("WAV", &["MP3", "M4A", "Opus"]), "Change audio files to MP3, M4A, Opus, WAV, FLAC or AIFF."),
    tool("trim-audio", "Trim Audio", "Trim", Audio, "scissors", Batch(&media::TRIM_AUDIO), Art::WaveTrim, "Cut a song or recording down to the part you want."),
    tool("clean-audio", "Clean Up Audio", "Clean Up", Audio, "wand-sparkles", Batch(&media::CLEAN_AUDIO), Art::Wave, "Reduce background noise and hum in voice recordings and videos."),
    tool("convert-images", "Convert Images", "Convert", Images, "repeat", Batch(&images::CONVERT_IMAGES), Art::Convert("HEIC", &["JPEG", "PNG", "WebP"]), "Save photos as JPEG, PNG, WebP, AVIF, HEIC or TIFF."),
    tool("compress-images", "Compress Images", "Compress", Images, "image-down", Batch(&images::COMPRESS_IMAGES), Art::Shrink { from: ("PNG", "8.2 MB"), to: ("JPG", "1.1 MB"), percent: "−86%" }, "Make photos smaller without visible loss in quality."),
    tool("resize-images", "Resize Images", "Resize", Images, "image-upscale", Batch(&images::RESIZE_IMAGES), Art::Resize("6000 × 4000", "1920 × 1280"), "Scale photos by percentage, longest side or exact size."),
    tool("rotate-images", "Rotate Images", "Rotate", Images, "rotate-cw", Batch(&images::ROTATE_IMAGES), Art::Photo("90°"), "Rotate or flip many photos at once."),
    tool("remove-metadata", "Remove Metadata", "Remove Metadata", Images, "eraser", Batch(&images::REMOVE_METADATA), Art::Rows(&[("Location", "Removed"), ("Camera", "Removed"), ("Date", "Removed")]), "Strip location, camera and date info from photos."),
    tool("watermark", "Watermark", "Watermark", Images, "stamp", Batch(&images::WATERMARK), Art::Photo("© You"), "Add your name to many photos in one go."),
    tool("merge-pdfs", "Merge PDFs", "Merge", Docs, "file-stack", Batch(&docs::MERGE_PDFS), Art::Pages { from: 3, to: 1, label: "12 pages" }, "Combine several PDFs and images into one document."),
    tool("split-pdf", "Split PDF", "Split", Docs, "split", Batch(&docs::SPLIT_PDF), Art::Pages { from: 1, to: 3, label: "3 files" }, "Break a PDF into single pages or page ranges."),
    tool("extract-pages", "Extract Pages", "Extract Pages", Docs, "file-output", Batch(&docs::EXTRACT_PAGES), Art::Pages { from: 3, to: 1, label: "Page 2" }, "Save selected pages as a new PDF."),
    tool("delete-pages", "Delete Pages", "Delete Pages", Docs, "file-x", Batch(&docs::DELETE_PAGES), Art::Pages { from: 3, to: 2, label: "−1 page" }, "Remove the pages you don’t need from a PDF."),
    tool("compress-pdf", "Compress PDF", "Compress", Docs, "file-down", Batch(&docs::COMPRESS_PDF), Art::Shrink { from: ("PDF", "24 MB"), to: ("PDF", "3.1 MB"), percent: "−87%" }, "Make PDFs smaller by recompressing their images."),
    tool("images-to-pdf", "Images to PDF", "Images to PDF", Docs, "file-image", Batch(&docs::IMAGES_TO_PDF), Art::Convert("JPG", &["PDF"]), "Turn photos and scans into a single PDF document."),
    tool("pdf-to-images", "PDF to Images", "PDF to Images", Docs, "images", Batch(&docs::PDF_TO_IMAGES), Art::Convert("PDF", &["PNG", "JPEG"]), "Save every page of a PDF as a PNG or JPEG image."),
    tool("searchable-pdf", "Make PDF Searchable", "Make Searchable", Docs, "scan-search", Batch(&docs::SEARCHABLE_PDF), Art::Icon, "Add an invisible text layer to scanned PDFs so you can search and copy."),
    tool("remove-password", "Remove Password", "Remove Password", Docs, "lock-open", Batch(&docs::REMOVE_PASSWORD), Art::Icon, "Save an unlocked copy of a password-protected PDF you own."),
    tool("word-to-pdf", "Word to PDF", "Word to PDF", Docs, "file-type", Batch(&docs::WORD_TO_PDF), Art::Convert("DOCX", &["PDF"]), "Turn Word, OpenDocument and text files into PDFs."),
    tool("slides-to-pdf", "PowerPoint to PDF", "PowerPoint to PDF", Docs, "presentation", Batch(&docs::SLIDES_TO_PDF), Art::Convert("PPTX", &["PDF"]), "Turn slide decks into PDFs with LibreOffice."),
    tool("sheets-to-pdf", "Excel to PDF", "Excel to PDF", Docs, "table", Batch(&docs::SHEETS_TO_PDF), Art::Convert("XLSX", &["PDF"]), "Turn spreadsheets into PDFs with LibreOffice."),
    tool("convert-documents", "Convert Documents", "Convert", Docs, "file-text", Batch(&docs::CONVERT_DOCUMENTS), Art::Convert("DOCX", &["ODT", "HTML", "TXT"]), "Switch documents between Word, OpenDocument, RTF, HTML and plain text."),
    tool("extract-text", "Extract Text", "Extract Text", Text, "scan-text", Batch(&docs::EXTRACT_TEXT), Art::Convert("PNG", &["Text"]), "Recognize text in images, screenshots and scanned PDFs."),
    tool("word-counter", "Word Counter", "Word Counter", Text, "list-ordered", Kind::Screen(Screen::WordCounter), Art::Rows(&[("Words", "1,204"), ("Sentences", "68"), ("Reading time", "5 min")]), "Count words, characters, sentences and paragraphs as you type, with reading time and the words you use most."),
    tool("case-converter", "Case Converter", "Case Converter", Text, "case-sensitive", TextTool(&text::CASE_CONVERTER), Art::Pills(&["Title Case", "camelCase", "snake_case", "kebab-case"]), "Switch text between UPPERCASE, lowercase, Title Case, camelCase, snake_case and more."),
    tool("qr-code", "QR Code", "QR Code", Files, "qr-code", Kind::Screen(Screen::QrCode), Art::Qr, "Make QR codes for links, text and Wi-Fi."),
    tool("batch-rename", "Batch Rename", "Batch Rename", Files, "text-cursor-input", Kind::Screen(Screen::Rename), Art::Rename, "Rename many files at once with find and replace, numbering, dates or case changes."),
    tool("find-duplicates", "Find Duplicates", "Find Duplicates", Files, "copy", Kind::Screen(Screen::Duplicates), Art::Rows(&[("IMG_4821.jpg", "Keep"), ("IMG_4821 (2).jpg", "Trash"), ("copy of IMG.jpg", "Trash")]), "Find identical files across folders and move the extras to the Trash."),
    tool("zip", "Zip & Unzip", "Zip & Unzip", Files, "archive", Batch(&docs::ZIP), Art::Convert("7z", &["Folder"]), "Open ZIP, RAR, 7z and TAR files, or make one, with a password if you like."),
    tool("storage", "Storage Explorer", "Storage Explorer", Linux, "hard-drive", Kind::Screen(Screen::Storage), Art::Rows(&[("App Caches", "14.2 GB"), ("Docker", "9.8 GB"), ("Trash", "2.1 GB")]), "See what’s filling your disk and find the usual space hogs."),
    tool("keep-awake", "Keep Awake", "Keep Awake", Linux, "coffee", Kind::Screen(Screen::KeepAwake), Art::Icon, "Stop your computer from sleeping during downloads, renders or talks, for as long as you choose."),
    tool("wifi", "Wi-Fi Password & QR", "Wi-Fi Password & QR", Linux, "wifi", Kind::Screen(Screen::Wifi), Art::Icon, "Show the password of a saved Wi-Fi network and make a QR code guests can scan to join."),
    tool("json", "JSON Formatter", "JSON Formatter", Developer, "braces", TextTool(&text::JSON), Art::Code(&[("{", false), ("  \"id\": 7,", true), ("  \"ok\": true,", true), ("  \"tags\": [\"api\"]", true), ("}", false)]), "Pretty-print, minify and validate JSON, with the line and column of any mistake."),
    tool("base64", "Base64", "Base64", Developer, "binary", TextTool(&text::BASE64), Art::Code(&[("Hello", false), ("↓", false), ("SGVsbG8=", true)]), "Encode and decode Base64 text and files, with URL-safe and line-wrap options."),
    tool("hash", "Hash Generator", "Hash Generator", Developer, "hash", TextTool(&text::HASH), Art::Rows(&[("MD5", "9e107d9d37…"), ("SHA-1", "2fd4e1c67a…"), ("SHA-256", "d7a8fbb307…")]), "MD5, SHA-1 and SHA-2 checksums of text or files of any size, and check them against an expected hash."),
    tool("uuid", "UUID Generator", "UUID Generator", Developer, "fingerprint", TextTool(&text::UUID), Art::Code(&[("017f22e2-79b0-7cc3", true), ("017f22e2-79b0-7cc4", true), ("017f22e2-79b0-7cc5", true)]), "Make random v4 or time-ordered v7 UUIDs in bulk, and inspect any UUID’s version and timestamp."),
    tool("jwt", "JWT Decoder", "JWT Decoder", Developer, "key-round", TextTool(&text::JWT), Art::Rows(&[("sub", "1234567890"), ("name", "Ana Silva"), ("exp", "in 58 minutes")]), "Read a JSON Web Token’s header and claims, and see when it expires."),
    tool("timestamp", "Timestamp Converter", "Timestamp", Developer, "clock", TextTool(&text::TIMESTAMP), Art::Rows(&[("Unix", "1714564800"), ("UTC", "1 May, 12:00"), ("Relative", "2 years ago")]), "Turn Unix timestamps into dates and back, in seconds, milliseconds or microseconds."),
    tool("regex", "Regex Tester", "Regex Tester", Developer, "regex", TextTool(&text::REGEX), Art::Pills(&["(\\d{4})-(\\d{2})", "2 matches", "$1 2026"]), "Try a regular expression on your text, with live highlights, capture groups and a replace preview."),
    tool("clean-links", "Clean Links", "Clean Links", Developer, "link-2", TextTool(&text::CLEAN_LINKS), Art::Code(&[("shop.com/item?utm_source=ig", false), ("↓", false), ("shop.com/item", true)]), "Strip tracking parameters like utm_source and fbclid from links, and unwrap redirects."),
    tool("unicode", "Unicode Inspector", "Unicode Inspector", Developer, "languages", TextTool(&text::UNICODE), Art::Rows(&[("U+0430", "Cyrillic a"), ("U+200B", "Zero-width space")]), "See every character in a piece of text, and find hidden ones and look-alike letters."),
    tool("lorem-ipsum", "Lorem Ipsum", "Lorem Ipsum", Developer, "pilcrow", TextTool(&text::LOREM_IPSUM), Art::Pills(&["3 paragraphs", "HTML", "152 words"]), "Make placeholder text by the word, sentence or paragraph."),
    tool("password", "Password Generator", "Passwords", Developer, "asterisk", TextTool(&text::PASSWORD), Art::Code(&[("k7#Vq2!mZx", true), ("acorn-tulip-raft", true)]), "Make strong passwords and easy-to-type passphrases, with a strength meter."),
    tool("csv-json", "CSV ↔ JSON", "CSV ↔ JSON", Developer, "arrow-left-right", TextTool(&text::CSV_JSON), Art::Convert("CSV", &["JSON", "Markdown"]), "Turn CSV into JSON or a Markdown table, and JSON back into CSV."),
];

pub fn find(id: &str) -> Option<&'static Tool> {
    TOOLS.iter().find(|tool| tool.id == id)
}

/// Tools matching every word typed, best first.
pub fn search(query: &str) -> Vec<&'static Tool> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return Vec::new();
    }
    let words: Vec<&str> = query.split_whitespace().collect();
    let mut found: Vec<(usize, &Tool)> = TOOLS
        .iter()
        .filter_map(|tool| {
            let name = tool.name.to_lowercase();
            let all = format!("{name} {} {}", tool.category.name().to_lowercase(), tool.blurb.to_lowercase());
            let rank = if name.starts_with(&query) {
                0
            } else if name.split(' ').any(|word| word.starts_with(&query)) {
                1
            } else if words.iter().all(|word| name.contains(word)) {
                2
            } else if words.iter().all(|word| all.contains(word)) {
                3
            } else {
                return None;
            };
            Some((rank, tool))
        })
        .collect();
    found.sort_by_key(|(rank, _)| *rank);
    found.into_iter().map(|(_, tool)| tool).collect()
}
