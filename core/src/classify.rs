//! One classification of a path for every frontend.
//!
//! Frontends must not keep their own extension tables (icon, kind label,
//! checkpointable, plain-text preview, video/audio): they drift apart.
//! The core answers those questions from the same knowledge the
//! converter router uses: [`convert::is_supported`],
//! [`convert::sniff_extension`], [`crate::category_for_path`] and the
//! extension families in `convert_path`'s dispatch.
//!
//! [`FileClass::category`] is the user-facing Settings toggle category
//! (document/image/audio/archive/text/data), not the scheduler's
//! internal category string. [`FileClass::kind`] is the finer icon/label
//! kind. Both are frozen into the C ABI (`MD_CAT_*` / `MD_KIND_*`).

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::convert::{self, sqlite};
use crate::modes::{Category, FileKind};

/// Everything a frontend needs to know about one path.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FileClass {
    /// The router accepts this path (extension or magic bytes); folders
    /// are supported because folder conversion is.
    pub supported: bool,
    /// Settings-toggle category.
    pub category: Category,
    /// Icon/label kind.
    pub kind: FileKind,
    /// Pause/resume can park the job between units (PDF pages, archive
    /// entries, SQLite tables, folder files).
    pub checkpointable: bool,
    /// The converter passes the source through verbatim, so previews
    /// should render plain text instead of Markdown.
    pub plain_text: bool,
    pub is_image: bool,
    pub is_video: bool,
    pub is_audio: bool,
    pub is_folder: bool,
}

/// Classify a path without touching the filesystem beyond a cheap
/// `is_dir` and, for unknown/extensionless names, the router's 512-byte
/// magic sniff.
pub fn classify_path(path: &Path) -> FileClass {
    if path.is_dir() {
        return FileClass {
            supported: true,
            category: Category::Document,
            kind: FileKind::Folder,
            is_folder: true,
            ..FileClass::default()
        };
    }
    let ext = effective_extension(path);
    let kind = kind_for_extension(&ext);
    let category = category_for_kind(kind, path);
    FileClass {
        supported: convert::is_supported(path)
            && (kind != FileKind::Database || sqlite::available()),
        category,
        kind,
        checkpointable: is_checkpointable(&ext),
        plain_text: is_plain_text(&ext),
        is_image: kind == FileKind::Image,
        is_video: kind == FileKind::Video,
        is_audio: kind == FileKind::Audio,
        is_folder: false,
    }
}

/// Walk a folder iteratively and symlink-cycle safe, like
/// `collect_files` in folder conversion, and report every file,
/// supported or not. Hidden entries are skipped because the GUIs treat
/// them as metadata (folder conversion itself converts them). Returns
/// the number of files visited.
pub fn scan_folder(path: &Path, visit: &mut dyn FnMut(&Path, &FileClass)) -> Result<usize, String> {
    if !path.is_dir() {
        return Err(format!("Input is not a directory: {}", path.display()));
    }
    let mut stack = vec![path.to_path_buf()];
    let mut visited: HashSet<PathBuf> = HashSet::new();
    let mut count = 0usize;
    while let Some(current) = stack.pop() {
        // Canonicalize to break symlink cycles, exactly like
        // `collect_files`; fall back to the raw path on failure.
        let key = current.canonicalize().unwrap_or_else(|_| current.clone());
        if !visited.insert(key) {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            // GUIs treat dot-files and dot-directories as metadata.
            if name.to_string_lossy().starts_with('.') {
                continue;
            }
            let entry_path = entry.path();
            match std::fs::metadata(&entry_path) {
                Ok(meta) if meta.is_dir() => stack.push(entry_path),
                Ok(meta) if meta.is_file() => {
                    let relative = entry_path
                        .strip_prefix(path)
                        .unwrap_or(&entry_path)
                        .to_path_buf();
                    let class = classify_path(&entry_path);
                    visit(&relative, &class);
                    count += 1;
                }
                _ => {}
            }
        }
    }
    Ok(count)
}

/// Router extension: the filename's extension, or the magic-sniffed
/// canonical extension when the name is missing/unknown.
fn effective_extension(path: &Path) -> String {
    let raw = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if raw.is_empty() || !convert::SUPPORTED_EXTENSIONS.contains(&raw.as_str()) {
        if let Some(sniffed) = convert::sniff_extension(path) {
            return sniffed.to_string();
        }
    }
    raw
}

/// Extension families mirror `convert_path`'s dispatch arms.
fn kind_for_extension(ext: &str) -> FileKind {
    match ext {
        // image::ocr_image
        "png" | "jpg" | "jpeg" | "tiff" | "tif" | "webp" | "gif" | "bmp" | "avif" | "heic"
        | "heif" | "jxl" | "tga" | "jp2" | "j2k" => FileKind::Image,
        // audio::transcribe_audio
        "mp3" | "wav" | "m4a" | "aac" | "flac" | "ogg" | "aiff" | "aif" | "opus" | "caf"
        | "m4b" => FileKind::Audio,
        // audio::transcribe_video
        "mp4" | "mov" | "m4v" | "webm" | "mkv" | "avi" => FileKind::Video,
        // archive::convert_archive
        "zip" | "tar" | "gz" | "tgz" | "cbz" | "zst" | "7z" => FileKind::Archive,
        // sqlite::convert_sqlite
        "db" | "sqlite" | "sqlite3" | "db3" => FileKind::Database,
        // csv/excel/iwork/opendocument tables
        "csv" | "tsv" | "psv" | "xlsx" | "xls" | "ods" | "fods" | "numbers" => {
            FileKind::Spreadsheet
        }
        // presentation/iwork/opendocument slides
        "pptx" | "odp" | "fodp" | "key" => FileKind::Slides,
        // markup::convert_markup and the XML-ish readers
        "html" | "htm" | "xhtml" | "xml" | "svg" | "svgz" | "drawio" | "opml" | "rss" | "atom"
        | "kml" | "gpx" => FileKind::Markup,
        // rich documents
        "pdf" | "docx" | "doc" | "odt" | "fodt" | "epub" | "rtf" | "rtfd" | "tex" | "ltx"
        | "org" | "rst" | "pages" | "webarchive" => FileKind::Document,
        // structured data / metadata / contacts / subtitles / notebooks
        "json" | "ndjson" | "jsonl" | "geojson" | "har" | "webmanifest" | "yaml" | "yml"
        | "toml" | "ini" | "properties" | "plist" | "mobileprovision" | "entitlements" | "ics"
        | "ifb" | "vcf" | "eml" | "mbox" | "mht" | "mhtml" | "srt" | "vtt" | "ass" | "ssa"
        | "ipynb" | "json5" => FileKind::Data,
        // source code is still text
        "sh" | "bash" | "zsh" | "fish" | "py" | "pyw" | "js" | "mjs" | "cjs" | "ts" | "tsx"
        | "jsx" | "rs" | "swift" | "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "java" | "kt"
        | "kts" | "scala" | "go" | "rb" | "php" | "pl" | "pm" | "lua" | "r" | "jl" | "sql"
        | "css" | "scss" | "sass" | "less" | "vue" | "groovy" | "gradle" | "dart" | "ex"
        | "exs" | "erl" | "hrl" | "hs" | "lhs" | "ml" | "mli" | "fs" | "fsx" | "clj" | "cljs"
        | "elm" | "nim" | "zig" | "v" | "d" | "pas" | "asm" | "s" => FileKind::Text,
        // plain text and already-Markdown sources
        "txt" | "md" | "markdown" | "text" | "log" | "conf" | "cfg" | "env" | "bib" | "diff"
        | "patch" | "m3u" | "m3u8" => FileKind::Text,
        _ => FileKind::Other,
    }
}

/// Settings category for a kind. Other falls back to the router's own
/// category so unknown paths stay grouped like the converter groups them.
fn category_for_kind(kind: FileKind, path: &Path) -> Category {
    match kind {
        FileKind::Text | FileKind::Markup => Category::Text,
        FileKind::Data | FileKind::Spreadsheet | FileKind::Database => Category::Data,
        FileKind::Document | FileKind::Slides | FileKind::Folder => Category::Document,
        FileKind::Image => Category::Image,
        FileKind::Audio | FileKind::Video => Category::Audio,
        FileKind::Archive => Category::Archive,
        FileKind::Other => router_category(crate::category_for_path(path)),
    }
}

fn router_category(category: &str) -> Category {
    match category {
        "speech" => Category::Audio,
        "ocr" => Category::Image,
        "pdf" | "document" => Category::Document,
        "archive" => Category::Archive,
        "text" => Category::Text,
        _ => Category::Data,
    }
}

/// Converters that pause between units: PDF pages, archive entries and
/// SQLite tables (`pause_conversion`).
fn is_checkpointable(ext: &str) -> bool {
    matches!(
        ext,
        "pdf"
            | "zip"
            | "tar"
            | "gz"
            | "tgz"
            | "cbz"
            | "zst"
            | "7z"
            | "db"
            | "sqlite"
            | "sqlite3"
            | "db3"
    )
}

/// Sources the core passes through verbatim (preview plain, not Markdown).
fn is_plain_text(ext: &str) -> bool {
    matches!(
        ext,
        "txt"
            | "log"
            | "text"
            | "conf"
            | "cfg"
            | "env"
            | "bib"
            | "diff"
            | "patch"
            | "m3u"
            | "m3u8"
            | "json5"
    )
}
