//! Format converters, one module per format family: text, csv, json,
//! html, docx, excel, presentation (pptx), ebook (epub), opendocument
//! (odt/ods/odp), pdf, rtf, email (eml/mbox), markup (svg/xml/yaml/...),
//! image (OCR), audio, archive, calendar, plist, sqlite, subtitle,
//! textmarkup, iwork, and the native platform parsers.
//!
//! Zip-based formats (docx/xlsx/pptx/epub/od*) extract embedded media as
//! `assets` and reference them from the Markdown via `asset_prefix`
//! (e.g. `assets/media/image1.png`, or `<stem>.assets/...` in folder mode).

pub mod archive;
pub mod audio;
pub mod calendar;
pub mod csv;
pub mod docx;
pub mod ebook;
pub mod email;
pub mod excel;
pub mod html;
pub mod image;
pub mod iwork;
pub mod json;
pub mod markup;
#[cfg(any(target_os = "macos", target_os = "ios"))]
pub mod native_apple;
#[cfg(any(target_os = "macos", target_os = "ios"))]
pub mod native_parsers;
#[cfg(target_os = "windows")]
pub mod native_windows;
pub mod opendocument;
pub mod pdf;
pub mod plist;
pub mod presentation;
pub mod reflow;
pub mod rtf;
pub mod sqlite;
pub mod subtitle;
pub mod textmarkup;

pub use csv::csv_to_markdown;
pub use docx::docx_xml_to_markdown;
pub use html::html_to_markdown;
pub use json::json_to_markdown;

use crate::JobEvent;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::OnceLock;

pub type EventSink<'a> = &'a mut (dyn FnMut(JobEvent) + Send);

#[derive(Clone, Debug)]
pub struct Asset {
    /// Path relative to the asset root, e.g. `media/image1.png`.
    pub name: String,
    pub data: Vec<u8>,
}

#[derive(Clone, Debug, Default)]
pub struct ConversionResult {
    pub markdown: String,
    pub assets: Vec<Asset>,
}

impl ConversionResult {
    pub fn plain(markdown: String) -> Self {
        Self {
            markdown,
            assets: Vec::new(),
        }
    }
}

/// Block while paused (checkpointable loops call this between units).
/// Wakes at least every 200ms so cancellation stays responsive.
pub fn wait_if_paused(
    cancel: &AtomicBool,
    paused: &std::sync::Mutex<bool>,
    pause_cv: &std::sync::Condvar,
) {
    let mut guard = paused.lock().unwrap();
    while *guard && !cancel.load(Ordering::Relaxed) {
        let (g, _) = pause_cv
            .wait_timeout(guard, std::time::Duration::from_millis(200))
            .unwrap();
        guard = g;
    }
}

pub fn cancelled(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        Err("cancelled".to_string())
    } else {
        Ok(())
    }
}

pub fn read_text_lossy(path: &Path) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
    // Valid UTF-8 (the common case) moves the buffer instead of
    // copying it through from_utf8_lossy(...).into_owned().
    match String::from_utf8(bytes) {
        Ok(text) => Ok(text),
        Err(e) => Ok(String::from_utf8_lossy(e.as_bytes()).into_owned()),
    }
}

/// Read a zip entry to bytes, salvaging the decompressed data when
/// the reader only fails its final CRC check ("Invalid checksum").
/// Many PPTX/Office producers (streaming zip writers, template and
/// export pipelines) write entries whose recorded CRC-32 is stale
/// while the data itself is intact — PowerPoint ignores the
/// mismatch, so we do too, rather than failing the whole file over
/// one entry. Genuine failures (nothing decompressed) still error.
pub fn zip_read_bytes<R: std::io::Read>(r: &mut R) -> Result<Vec<u8>, String> {
    let mut buf = Vec::new();
    match r.read_to_end(&mut buf) {
        Ok(_) => Ok(buf),
        Err(_) if !buf.is_empty() => Ok(buf),
        Err(e) => Err(e.to_string()),
    }
}

/// String variant of `zip_read_bytes` (same CRC-salvage semantics).
pub fn zip_read_string<R: std::io::Read>(r: &mut R) -> Option<String> {
    let mut s = String::new();
    match r.read_to_string(&mut s) {
        Ok(_) => Some(s),
        Err(_) if !s.is_empty() => Some(s),
        Err(_) => None,
    }
}

/// Entry names for the zip-based document converters.
///
/// Policy: a malformed entry name is an archive-integrity error and is
/// propagated, never silently dropped. Skipping it could silently lose a
/// chapter or an embedded asset; callers that only need media can still
/// ignore the error explicitly, but no converter hides content by default.
pub fn zip_entry_names<R: Read + std::io::Seek>(
    archive: &zip::ZipArchive<R>,
) -> Result<Vec<String>, String> {
    archive
        .file_names()
        .map(|name| {
            name.map(|n| n.into_owned())
                .map_err(|e| format!("Invalid zip entry name: {e}"))
        })
        .collect()
}

/// Per-entry cap for embedded media extracted from zip-office files.
pub const MAX_EMBEDDED_ASSET_BYTES: u64 = 64 * 1024 * 1024;
/// Cumulative asset budget for one converted document.
pub const MAX_TOTAL_ASSET_BYTES: u64 = 256 * 1024 * 1024;

/// `zip_read_bytes` with a hard size cap: reads at most `cap + 1`
/// bytes and returns `Ok(None)` when the entry exceeds it (same
/// CRC-salvage semantics as the uncapped reader).
pub fn zip_read_bytes_capped<R: Read>(r: &mut R, cap: u64) -> Result<Option<Vec<u8>>, String> {
    let mut buf = Vec::new();
    match r.take(cap.saturating_add(1)).read_to_end(&mut buf) {
        Ok(_) if buf.len() as u64 > cap => Ok(None),
        Ok(_) => Ok(Some(buf)),
        Err(_) if !buf.is_empty() && buf.len() as u64 <= cap => Ok(Some(buf)),
        Err(e) => Err(e.to_string()),
    }
}

/// Collects embedded media for one document under both the per-entry
/// cap and the cumulative per-document budget. Skipped entries are
/// reported in the document itself (the converters run without an
/// event sink) so the user sees why media is missing.
#[derive(Default)]
pub struct AssetCollector {
    assets: Vec<Asset>,
    total: u64,
    skipped: Vec<String>,
    skipped_overflow: bool,
}

impl AssetCollector {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn total(&self) -> u64 {
        self.total
    }

    pub fn len(&self) -> usize {
        self.assets.len()
    }

    pub fn is_empty(&self) -> bool {
        self.assets.is_empty()
    }

    pub fn push_zip_entry<R: Read>(&mut self, name: String, file: &mut zip::read::ZipFile<'_, R>) {
        let declared = file.size();
        if declared > MAX_EMBEDDED_ASSET_BYTES {
            self.skip(&name, declared);
            return;
        }
        let remaining = MAX_TOTAL_ASSET_BYTES.saturating_sub(self.total);
        if remaining == 0 {
            self.skip(&name, declared);
            return;
        }
        let cap = MAX_EMBEDDED_ASSET_BYTES.min(remaining);
        match zip_read_bytes_capped(file, cap) {
            Ok(Some(data)) => self.push_data(name, data),
            Ok(None) => self.skip(&name, declared.max(cap)),
            Err(_) => self.skip(&name, declared),
        }
    }

    /// Enforce the per-entry and cumulative caps before retaining data.
    fn push_data(&mut self, name: String, data: Vec<u8>) {
        let len = data.len() as u64;
        if len > MAX_EMBEDDED_ASSET_BYTES || self.total.saturating_add(len) > MAX_TOTAL_ASSET_BYTES
        {
            self.skip(&name, len);
            return;
        }
        self.total += len;
        self.assets.push(Asset { name, data });
    }

    fn skip(&mut self, name: &str, size: u64) {
        const MAX_NOTES: usize = 20;
        if self.skipped.len() < MAX_NOTES {
            self.skipped
                .push(format!("{name} ({} MB)", size / 1_000_000));
        } else {
            self.skipped_overflow = true;
        }
    }

    /// Markdown note to append when entries are skipped (empty otherwise).
    pub fn notes_markdown(&self) -> String {
        if self.skipped.is_empty() {
            return String::new();
        }
        let mut out = String::from("\n> Skipped embedded media over the size budget:\n");
        for note in &self.skipped {
            out.push_str(&format!("> - {note}\n"));
        }
        if self.skipped_overflow {
            out.push_str("> - …\n");
        }
        out
    }

    pub fn into_assets(self) -> Vec<Asset> {
        self.assets
    }
}

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// RAII temporary path: removed on drop, including when a converter
/// unwinds. The atomic counter keeps concurrent conversions on distinct
/// paths, so one job's cleanup can never delete another job's files.
pub struct TempPath {
    path: PathBuf,
    is_dir: bool,
    armed: bool,
}

impl TempPath {
    pub fn file(prefix: &str, ext: &str) -> Self {
        let n = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let ext = ext.trim_start_matches('.');
        let name = if ext.is_empty() {
            format!("{prefix}-{}-{n}", std::process::id())
        } else {
            format!("{prefix}-{}-{n}.{ext}", std::process::id())
        };
        Self {
            path: std::env::temp_dir().join(name),
            is_dir: false,
            armed: true,
        }
    }

    /// Wrap a path owned elsewhere (e.g. a native helper's output) so it
    /// is cleaned up on every exit path unless `keep` is called.
    pub fn from_file(path: PathBuf) -> Self {
        Self {
            path,
            is_dir: false,
            armed: true,
        }
    }

    pub fn dir(prefix: &str) -> Result<Self, String> {
        let n = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("{prefix}-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&path).map_err(|e| e.to_string())?;
        Ok(Self {
            path,
            is_dir: true,
            armed: true,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Disarm cleanup and hand the path to the caller.
    pub fn keep(mut self) -> PathBuf {
        self.armed = false;
        std::mem::take(&mut self.path)
    }
}

impl Drop for TempPath {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if self.is_dir {
            let _ = std::fs::remove_dir_all(&self.path);
        } else {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Look up one attribute value in a tag's attribute string. One shared
/// compiled regex instead of building a `Regex` per lookup, which would
/// happen inside the hot parsing loops of docx/excel/presentation/html.
pub fn attr_value(attrs: &str, name: &str) -> Option<String> {
    static ATTR_RE: OnceLock<regex::Regex> = OnceLock::new();
    let re = ATTR_RE.get_or_init(|| regex::Regex::new(r#"([\w:.-]+)="([^"]*)""#).unwrap());
    re.captures_iter(attrs)
        .find(|c| &c[1] == name)
        .map(|c| c[2].to_string())
}

/// Single-pass XML entity unescape: each text node is scanned once
/// instead of once per entity.
pub fn xml_unescape_text(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(pos) = rest.find('&') {
        out.push_str(&rest[..pos]);
        let after = &rest[pos..];
        let (decoded, consumed) = if after.starts_with("&lt;") {
            ("<", 4)
        } else if after.starts_with("&gt;") {
            (">", 4)
        } else if after.starts_with("&quot;") {
            ("\"", 6)
        } else if after.starts_with("&#39;") {
            ("'", 5)
        } else if after.starts_with("&apos;") {
            ("'", 6)
        } else if after.starts_with("&amp;") {
            ("&", 5)
        } else {
            ("&", 1)
        };
        out.push_str(decoded);
        rest = &after[consumed..];
    }
    out.push_str(rest);
    out
}

/// Extensions the dispatcher accepts (folder mode skips the rest).
pub const SUPPORTED_EXTENSIONS: &[&str] = &[
    "txt",
    "md",
    "markdown",
    "csv",
    "tsv",
    "json",
    "html",
    "htm",
    "docx",
    "xlsx",
    "pptx",
    "epub",
    "pdf",
    "rtf",
    "odt",
    "ods",
    "odp",
    "eml",
    "mbox",
    "svg",
    "xml",
    "yaml",
    "yml",
    "toml",
    "ini",
    "properties",
    "log",
    "zip",
    "tar",
    "gz",
    "tgz",
    "ics",
    "ifb",
    "vcf",
    "tex",
    "ltx",
    "org",
    "rst",
    "drawio",
    "avif",
    "heic",
    "heif",
    "jxl",
    "tga",
    "caf",
    "m4b",
    "cbz",
    "opml",
    "rss",
    "atom",
    "kml",
    "gpx",
    "svgz",
    "xhtml",
    "jp2",
    "j2k",
    "avi",
    "zst",
    "7z",
    "mht",
    "mhtml",
    "mobileprovision",
    "entitlements",
    "db",
    "sqlite",
    "sqlite3",
    "db3",
    "plist",
    "fodt",
    "fods",
    "fodp",
    "srt",
    "vtt",
    "mp4",
    "mov",
    "m4v",
    "pages",
    "numbers",
    "key",
    "ipynb",
    "ndjson",
    "jsonl",
    "psv",
    "har",
    "doc",
    "rtfd",
    "webarchive",
    "xls",
    "geojson",
    "webmanifest",
    "text",
    "conf",
    "cfg",
    "env",
    "bib",
    "diff",
    "patch",
    "m3u",
    "m3u8",
    "ass",
    "ssa",
    "json5",
    "sh",
    "bash",
    "zsh",
    "fish",
    "py",
    "pyw",
    "js",
    "mjs",
    "cjs",
    "ts",
    "tsx",
    "jsx",
    "rs",
    "swift",
    "c",
    "h",
    "cc",
    "cpp",
    "cxx",
    "hpp",
    "java",
    "kt",
    "kts",
    "scala",
    "go",
    "rb",
    "php",
    "pl",
    "pm",
    "lua",
    "r",
    "jl",
    "sql",
    "css",
    "scss",
    "sass",
    "less",
    "vue",
    "groovy",
    "gradle",
    "dart",
    "ex",
    "exs",
    "erl",
    "hrl",
    "hs",
    "lhs",
    "ml",
    "mli",
    "fs",
    "fsx",
    "clj",
    "cljs",
    "elm",
    "nim",
    "zig",
    "v",
    "d",
    "pas",
    "asm",
    "s",
    "webm",
    "mkv",
    "png",
    "jpg",
    "jpeg",
    "tiff",
    "tif",
    "webp",
    "gif",
    "bmp",
    "mp3",
    "wav",
    "m4a",
    "aac",
    "flac",
    "ogg",
    "aiff",
    "aif",
    "opus",
];

pub fn is_supported(path: &Path) -> bool {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    if SUPPORTED_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()) {
        return true;
    }
    // Extensionless/misnamed files the router can identify by
    // magic bytes are supported too (folder mode parity with
    // single-file drops). Sniffing reads only the first 512 bytes.
    sniff_extension(path).is_some()
}

/// Magic-byte sniffing for the router: strong signatures only.
/// Returns a canonical extension for misnamed/extensionless files
/// (renamed downloads, browser `file.download`, dragged blobs whose
/// temp name lost the real extension).
pub(crate) fn sniff_extension(path: &Path) -> Option<&'static str> {
    use std::io::Read;
    let mut head = [0u8; 512];
    let n = std::fs::File::open(path).ok()?.read(&mut head).ok()?;
    let b = &head[..n];
    let starts = |sig: &[u8]| b.len() >= sig.len() && &b[..sig.len()] == sig;
    if starts(b"%PDF-") {
        Some("pdf")
    } else if starts(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if starts(b"\xff\xd8\xff") {
        Some("jpg")
    } else if starts(b"GIF87a") || starts(b"GIF89a") {
        Some("gif")
    } else if starts(b"II*\x00") || starts(b"MM\x00*") {
        Some("tiff")
    } else if b.len() >= 12 && &b[..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        Some("webp")
    } else if b.len() >= 12 && &b[..4] == b"RIFF" && &b[8..12] == b"WAVE" {
        Some("wav")
    } else if b.len() >= 12 && &b[..4] == b"RIFF" && &b[8..12] == b"AVI " {
        Some("avi")
    } else if starts(b"{\\rtf") {
        Some("rtf")
    } else if starts(b"bplist00") {
        Some("plist")
    } else if starts(b"SQLite format 3\x00") {
        Some("sqlite")
    } else if starts(b"\x28\xb5\x2f\xfd") {
        Some("zst")
    } else if starts(b"7z\xbc\xaf\x27\x1c") {
        Some("7z")
    } else if starts(b"\x1f\x8b") {
        Some("gz")
    } else if starts(b"PK\x03\x04") {
        Some("zip")
    } else if starts(b"ID3") || (b.len() >= 2 && b[0] == 0xff && (b[1] & 0xe0) == 0xe0) {
        Some("mp3")
    } else if b.len() >= 8 && &b[4..8] == b"ftyp" {
        Some("mp4")
    } else if starts(b"\x00\x00\x00\x0cjP  \r\n\x87\n") {
        Some("jp2")
    } else {
        None
    }
}

/// Router extension: trust a supported filename extension, except
/// for weak/generic names (`file.txt`, `download`, extensionless)
/// where magic bytes win; then Apple UTType detection; then the
/// raw extension (which falls through to the text preview).
fn routed_extension(path: &Path, ext: &str) -> String {
    const WEAK: &[&str] = &[
        "",
        "txt",
        "text",
        "md",
        "markdown",
        "log",
        "dat",
        "bin",
        "data",
        "download",
        "crdownload",
        "part",
    ];
    if !crate::detect_enabled() {
        return ext.to_string();
    }
    if !WEAK.contains(&ext) && SUPPORTED_EXTENSIONS.contains(&ext) {
        return ext.to_string();
    }
    if let Some(sniffed) = sniff_extension(path) {
        // A weak name that is actually a rarer format: trust magic.
        return sniffed.to_string();
    }
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    if let Some(detected) = native_parsers::detect_type_ext(path) {
        if SUPPORTED_EXTENSIONS.contains(&detected.as_str()) {
            return detected;
        }
    }
    ext.to_string()
}

/// .webarchive (Safari) fallback when AppKit is unavailable:
/// the file is a plist whose WebMainResource/WebData holds the
/// page HTML. Walk the plist for that data blob and convert it.
fn webarchive_to_markdown(path: &Path) -> Result<String, String> {
    fn find_web_data(v: &::plist::Value) -> Option<Vec<u8>> {
        match v {
            ::plist::Value::Dictionary(map) => {
                if let Some(::plist::Value::Data(d)) = map.get("WebData") {
                    return Some(d.clone());
                }
                map.values().find_map(find_web_data)
            }
            ::plist::Value::Array(items) => items.iter().find_map(find_web_data),
            _ => None,
        }
    }
    let value = ::plist::Value::from_file(path).map_err(|e| format!("Invalid webarchive: {e}"))?;
    let data = find_web_data(&value).ok_or("No WebData in webarchive")?;
    let html = String::from_utf8_lossy(&data).into_owned();
    Ok(html::html_to_markdown(&html))
}

/// Last-resort readable preview for file types with no converter
/// (unknown extensions, binary .xls): if the bytes look like
/// text, return them as text; otherwise return a small header dump
/// (size + first bytes as hex/ASCII) instead of a harsh unsupported
/// error. Heuristic: NUL bytes or many control bytes in the first
/// 8 KiB mean binary.
/// Unknown/binary fallback chain: macOS Spotlight-indexed text
/// (MDItem kMDItemTextContent, when the `unknown` engine switch
/// allows) → readable preview/header dump. Never hard-errors on
/// unindexed files — Spotlight returning nothing just falls through.
pub fn unknown_text_fallback(path: &Path, on_event: EventSink) -> Result<String, String> {
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    if crate::unknown_spotlight_enabled() {
        if let Some(text) = native_parsers::spotlight_text(path) {
            on_event(JobEvent::Engine {
                kind: crate::modes::EngineKind::Text,
                label: "Apple Spotlight".to_string(),
                duration_ms: 0,
            });
            return Ok(text);
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "ios")))]
    let _ = on_event;
    text_preview_fallback(path)
}

pub fn text_preview_fallback(path: &Path) -> Result<String, String> {
    use std::io::Read;
    let mut file =
        std::fs::File::open(path).map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
    let size = file.metadata().map(|m| m.len()).unwrap_or(0);
    if size == 0 {
        return Ok("(empty file)\n".to_string());
    }
    // Sample first: binary files never load beyond the header we
    // actually display, so a multi-GB unknown binary is not pulled
    // fully into RAM just to dump its first 64 bytes.
    let mut sample = vec![0u8; 8192];
    let n = file.read(&mut sample).map_err(|e| e.to_string())?;
    sample.truncate(n);
    let control = sample
        .iter()
        .filter(|&&b| (b < 0x20 && !matches!(b, 0x09 | 0x0a | 0x0d)) || b == 0x7f)
        .count();
    let looks_binary = sample.contains(&0) || control * 10 > sample.len();
    if looks_binary {
        let head = &sample[..sample.len().min(64)];
        let mut dump = String::new();
        for (i, chunk) in head.chunks(16).enumerate() {
            let hex: Vec<String> = chunk.iter().map(|b| format!("{b:02x}")).collect();
            let ascii: String = chunk
                .iter()
                .map(|&b| {
                    if (0x20..0x7f).contains(&b) {
                        b as char
                    } else {
                        '.'
                    }
                })
                .collect();
            dump.push_str(&format!(
                "{:08x}  {:<47}  {}\n",
                i * 16,
                hex.join(" "),
                ascii
            ));
        }
        return Ok(format!(
            "Binary file — showing its header instead of failing.\n\nSize: {} bytes\n\n```\n{}```\n",
            size, dump
        ));
    }
    // Text: stream the remainder after the sample already read, but
    // never more than the preview cap in total (an unknown multi-GB
    // text file would otherwise be pulled fully into RAM).
    const MAX_TEXT_PREVIEW: u64 = 64 * 1024 * 1024;
    let mut bytes = sample;
    let remaining = MAX_TEXT_PREVIEW.saturating_sub(bytes.len() as u64);
    file.by_ref()
        .take(remaining)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    if size > bytes.len() as u64 {
        text.push_str(&format!(
            "\n\n[preview truncated at {} MB of {size} bytes]\n",
            MAX_TEXT_PREVIEW / (1024 * 1024)
        ));
    }
    Ok(text)
}

/// Stream embedded-file text into the document during conversion:
/// image attachments are OCR'd one at a time (in-memory where the
/// engine supports it; temp file only as fallback for path-based engines),
/// text attachments are pasted verbatim. Each step emits Progress
/// (frontends log these to Activity) and the extracted section as an
/// OutputDelta, so it streams into the preview as it is produced and
/// is also part of the final markdown. Non-image/text attachments
/// (video, audio, fonts) are skipped — noted in progress only.
fn enrich_assets_with_text(
    result: &mut ConversionResult,
    cancel: &AtomicBool,
    paused: &std::sync::Mutex<bool>,
    pause_cv: &std::sync::Condvar,
    on_event: EventSink,
) {
    let total = result.assets.len();
    let mut md = std::mem::take(&mut result.markdown);
    // Attachment families handled here; anything else is skipped.
    let image_exts = [
        "png", "jpg", "jpeg", "tiff", "tif", "webp", "gif", "bmp", "avif", "heic", "heif", "jxl",
        "tga",
    ];
    let text_exts = [
        "txt",
        "md",
        "markdown",
        "json",
        "xml",
        "html",
        "htm",
        "csv",
        "tsv",
        "log",
        "yaml",
        "yml",
        "toml",
        "ini",
        "properties",
        "srt",
        "vtt",
        "ics",
        "vcf",
        "tex",
        "org",
        "rst",
        "plist",
    ];
    // Whitespace-stripped main text, for duplicate-OCR detection:
    // a scanned PDF page is OCR'd by the PDFKit-render rescue AND
    // again here as an embedded image asset — appending both
    // duplicates a whole page. Computed once from the main text.
    let main_compact: String = md.chars().filter(|c| !c.is_whitespace()).collect();
    // Duplicate-OCR detection only needs the tail: a duplicated page
    // sits next to the text it came from, and scanning the whole
    // document for every asset is quadratic on big PDFs. Slice on a
    // char boundary (the string is UTF-8).
    let main_tail: &str = {
        const TAIL_CHARS: usize = 1_000_000;
        let start = main_compact
            .char_indices()
            .rev()
            .nth(TAIL_CHARS)
            .map(|(i, _)| i)
            .unwrap_or(0);
        &main_compact[start..]
    };
    for (i, asset) in result.assets.iter().enumerate() {
        wait_if_paused(cancel, paused, pause_cv);
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let percent = Some(90.0 + 9.0 * (i as f32 / total.max(1) as f32));
        let ext = Path::new(&asset.name)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let section: Option<String> = if image_exts.contains(&ext.as_str()) {
            on_event(JobEvent::Progress {
                percent,
                message: format!("Extracting text from {} ({}/{total})", asset.name, i + 1),
            });
            if asset.data.len() > 32 * 1024 * 1024 {
                on_event(JobEvent::Progress {
                    percent,
                    message: format!(
                        "Skipping large image {} ({} MB)",
                        asset.name,
                        asset.data.len() / 1_000_000
                    ),
                });
                None
            } else {
                // Same precedence as direct image jobs (ocr_image):
                // host document engine > static shim > helper >
                // classic native — so DOCX/PDF attachments get the
                // fancy structured OCR whenever the setting allows.
                // Unique per call + RAII: concurrent jobs never share
                // (or race to delete) one process-wide dir, and a
                // panicking OCR engine can't leak the temp file.
                let dir = TempPath::dir("markdownify-ocr-assets");
                let flat: String = asset
                    .name
                    .chars()
                    .map(|c| if c == '/' || c == '\\' { '_' } else { c })
                    .collect();
                let text = match &dir {
                    Ok(dir) => {
                        let tmp = dir.path().join(flat);
                        std::fs::write(&tmp, &asset.data)
                            .map_err(|e| e.to_string())
                            .and_then(|_| image::ocr_image(&tmp, on_event))
                    }
                    Err(e) => Err(e.clone()),
                };
                match text {
                    Ok(t) if !t.trim().is_empty() => {
                        // Same text already in the main extraction
                        // (e.g. scanned-page rescue OCR'd this exact
                        // image): skip, don't append a duplicate.
                        let needle: String =
                            t.chars().filter(|c| !c.is_whitespace()).take(200).collect();
                        if needle.len() >= 40 && main_tail.contains(&needle) {
                            on_event(JobEvent::Progress {
                                percent,
                                message: format!(
                                    "Skipping {} (already extracted from main text)",
                                    asset.name
                                ),
                            });
                            None
                        } else {
                            Some(format!("\n\n## {}\n\n{}\n", asset.name, t.trim()))
                        }
                    }
                    Ok(_) => None,
                    Err(e) => {
                        on_event(JobEvent::Progress {
                            percent,
                            message: format!(
                                "OCR failed for {}: {}",
                                asset.name,
                                e.chars().take(120).collect::<String>()
                            ),
                        });
                        None
                    }
                }
            }
        } else if text_exts.contains(&ext.as_str()) {
            on_event(JobEvent::Progress {
                percent,
                message: format!("Reading {} ({}/{total})", asset.name, i + 1),
            });
            let text = String::from_utf8_lossy(&asset.data).into_owned();
            let trimmed = text.trim();
            if trimmed.is_empty() {
                None
            } else {
                let capped: String = trimmed.chars().take(200_000).collect();
                Some(format!("\n\n## {}\n\n{}\n", asset.name, capped))
            }
        } else {
            on_event(JobEvent::Progress {
                percent,
                message: format!("Skipping attachment {} (not image/text)", asset.name),
            });
            None
        };
        if let Some(section) = section {
            md.push_str(&section);
            on_event(JobEvent::OutputDelta { text: section });
        }
    }
    result.markdown = md;
}

/// Convert one file. `asset_prefix` is prepended to extracted-asset
/// references in the Markdown (frontends use "assets"; folder mode uses
/// "<stem>.assets" so refs resolve next to the output file).
pub fn convert_path(
    path: &Path,
    cancel: &AtomicBool,
    paused: &std::sync::Mutex<bool>,
    pause_cv: &std::sync::Condvar,
    on_event: EventSink,
    asset_prefix: &str,
) -> Result<ConversionResult, String> {
    cancelled(cancel)?;
    let raw_ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    // UTType/magic router: misnamed or extensionless inputs (dragged
    // browser blobs, temp files) dispatch on their real type.
    let ext = routed_extension(path, &raw_ext);

    // Settings switches: disabled categories fail with a clear,
    // user-facing message instead of converting.
    let category = crate::category_for_path(path);
    if !crate::category_enabled(category) {
        return Err(format!(
            "{} conversions are disabled in Settings",
            crate::category_label(category)
        ));
    }

    on_event(JobEvent::Progress {
        percent: None,
        message: format!("Opening .{ext}"),
    });
    if ext != raw_ext {
        on_event(JobEvent::Progress {
            percent: None,
            message: format!("Detected as .{ext} from file content (filename says .{raw_ext})"),
        });
    }

    let result: Result<ConversionResult, String> = match ext.as_str() {
        "txt" | "md" | "markdown" | "text" | "conf" | "cfg" | "env" | "bib" | "diff" | "patch"
        | "m3u" | "m3u8" | "json5" => read_text_lossy(path).map(ConversionResult::plain),
        // Source code reads as a fenced block in its language.
        "sh" | "bash" | "zsh" | "fish" | "py" | "pyw" | "js" | "mjs" | "cjs" | "ts" | "tsx"
        | "jsx" | "rs" | "swift" | "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "java" | "kt"
        | "kts" | "scala" | "go" | "rb" | "php" | "pl" | "pm" | "lua" | "r" | "jl" | "sql"
        | "css" | "scss" | "sass" | "less" | "vue" | "groovy" | "gradle" | "dart" | "ex"
        | "exs" | "erl" | "hrl" | "hs" | "lhs" | "ml" | "mli" | "fs" | "fsx" | "clj" | "cljs"
        | "elm" | "nim" | "zig" | "v" | "d" | "pas" | "asm" | "s" => {
            read_text_lossy(path).map(|t| ConversionResult::plain(markup::fence(&ext, &t)))
        }
        "csv" => {
            read_text_lossy(path).map(|t| ConversionResult::plain(csv::csv_to_markdown(&t, ',')))
        }
        "tsv" => {
            read_text_lossy(path).map(|t| ConversionResult::plain(csv::csv_to_markdown(&t, '\t')))
        }
        "psv" => {
            read_text_lossy(path).map(|t| ConversionResult::plain(csv::csv_to_markdown(&t, '|')))
        }
        "json" | "geojson" | "har" | "webmanifest" => std::fs::read(path)
            .map_err(|e| e.to_string())
            .and_then(|b| json::json_to_markdown(&b))
            .map(ConversionResult::plain),
        "ndjson" | "jsonl" => std::fs::read(path)
            .map_err(|e| e.to_string())
            .and_then(|b| json::jsonl_to_markdown(&b))
            .map(ConversionResult::plain),
        "ipynb" => std::fs::read(path)
            .map_err(|e| e.to_string())
            .and_then(|b| json::ipynb_to_markdown(&b))
            .map(ConversionResult::plain),
        "html" | "htm" | "xhtml" => {
            let text = read_text_lossy(path)?;
            let base = path.parent().unwrap_or(Path::new("."));
            let md = html::html_to_markdown(&text);
            let (md, assets) = html::extract_local_images(&md, base, asset_prefix);
            Ok(ConversionResult {
                markdown: md,
                assets,
            })
        }
        "docx" => docx::convert_docx(path, asset_prefix),
        "xlsx" => excel::convert_xlsx(path, asset_prefix),
        "pages" | "numbers" | "key" => match iwork::convert_iwork(path, cancel) {
            Ok(r) => Ok(r),
            Err(_) => text_preview_fallback(path).map(ConversionResult::plain),
        },
        // Binary .xls has no converter; fall back to the readable
        // preview (text if it happens to be text, else a header dump)
        // rather than a hard error.
        "xls" => unknown_text_fallback(path, on_event).map(ConversionResult::plain),
        "pptx" => presentation::convert_pptx(path, asset_prefix),
        "epub" => ebook::convert_epub(path, asset_prefix),
        "pdf" => pdf::pdf_to_text(path, cancel, paused, pause_cv, on_event),
        "doc" => {
            // Binary Word: no pure-Rust parser — AppKit's
            // NSAttributedString (.docFormat) on Apple, else preview.
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            if crate::rich_text_native_enabled() {
                if let Some(md) = native_parsers::rich_text(path, "doc") {
                    on_event(JobEvent::Engine {
                        kind: crate::modes::EngineKind::RichText,
                        label: "Apple AppKit (rich text)".to_string(),
                        duration_ms: 0,
                    });
                    return Ok(ConversionResult::plain(md));
                }
            }
            text_preview_fallback(path).map(ConversionResult::plain)
        }
        "rtfd" => {
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            if crate::rich_text_native_enabled() {
                if let Some(md) = native_parsers::rich_text(path, "rtfd") {
                    on_event(JobEvent::Engine {
                        kind: crate::modes::EngineKind::RichText,
                        label: "Apple AppKit (rich text)".to_string(),
                        duration_ms: 0,
                    });
                    return Ok(ConversionResult::plain(md));
                }
            }
            text_preview_fallback(path).map(ConversionResult::plain)
        }
        "webarchive" => {
            // AppKit WKWebArchive reader first (macOS/iOS), Rust
            // plist+HTML walk as the cross-platform fallback.
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            if crate::rich_text_native_enabled() {
                if let Some(md) = native_parsers::rich_text(path, "webarchive") {
                    on_event(JobEvent::Engine {
                        kind: crate::modes::EngineKind::RichText,
                        label: "Apple AppKit (web archive)".to_string(),
                        duration_ms: 0,
                    });
                    return Ok(ConversionResult::plain(md));
                }
            }
            webarchive_to_markdown(path).map(ConversionResult::plain)
        }
        "rtf" => {
            // Rust RTF parser keeps embedded pictures as assets;
            // AppKit is the fallback when it extracts nothing.
            let rust_result = rtf::convert_rtf(path, asset_prefix)?;
            if rust_result.markdown.trim().is_empty() || rust_result.markdown.trim() == "(empty)" {
                #[cfg(any(target_os = "macos", target_os = "ios"))]
                if crate::rich_text_native_enabled() {
                    if let Some(md) = native_parsers::rich_text(path, "rtf") {
                        on_event(JobEvent::Engine {
                            kind: crate::modes::EngineKind::RichText,
                            label: "Apple AppKit (rich text fallback)".to_string(),
                            duration_ms: 0,
                        });
                        return Ok(ConversionResult::plain(md));
                    }
                }
            }
            Ok(rust_result)
        }
        "odt" | "ods" | "odp" => opendocument::convert_od(path, asset_prefix),
        "eml" | "mbox" | "mht" | "mhtml" => email::convert_eml(path).map(ConversionResult::plain),
        "plist" | "mobileprovision" | "entitlements" => {
            plist::convert_plist(path).map(ConversionResult::plain)
        }
        "svg" | "svgz" | "xml" | "opml" | "rss" | "atom" | "kml" | "gpx" | "yaml" | "yml"
        | "toml" | "ini" | "properties" | "log" | "drawio" => {
            markup::convert_markup(&ext, path).map(ConversionResult::plain)
        }
        "zip" | "tar" | "gz" | "tgz" | "cbz" | "zst" | "7z" => {
            archive::convert_archive(path, cancel, paused, pause_cv, on_event, asset_prefix)
        }
        "fodt" | "fods" | "fodp" => opendocument::convert_od_flat(path, asset_prefix),
        "db" | "sqlite" | "sqlite3" | "db3" => {
            // Surface the real reason (no platform SQLite, corrupt or
            // non-database file) instead of dumping a binary header
            // preview, which reads as a mysterious "Binary file" result.
            sqlite::convert_sqlite(path, cancel, paused, pause_cv).map(ConversionResult::plain)
        }
        "srt" | "vtt" => subtitle::convert_subtitles(path).map(ConversionResult::plain),
        "ass" | "ssa" => subtitle::convert_ass(path).map(ConversionResult::plain),
        "ics" | "ifb" => calendar::convert_ics(path).map(ConversionResult::plain),
        "vcf" => {
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            if crate::rich_text_native_enabled() {
                if let Some(md) = native_parsers::vcf_text(path) {
                    on_event(JobEvent::Engine {
                        kind: crate::modes::EngineKind::Contacts,
                        label: "Apple Contacts".to_string(),
                        duration_ms: 0,
                    });
                    return Ok(ConversionResult::plain(md));
                }
            }
            calendar::convert_vcf(path).map(ConversionResult::plain)
        }
        "tex" | "ltx" => textmarkup::convert_tex(path).map(ConversionResult::plain),
        "org" => textmarkup::convert_org(path).map(ConversionResult::plain),
        "rst" => textmarkup::convert_rst(path).map(ConversionResult::plain),
        "png" | "jpg" | "jpeg" | "tiff" | "tif" | "webp" | "gif" | "bmp" | "avif" | "heic"
        | "heif" | "jxl" | "tga" | "jp2" | "j2k" => {
            image::ocr_image(path, on_event).map(ConversionResult::plain)
        }
        "mp3" | "wav" | "m4a" | "aac" | "flac" | "ogg" | "aiff" | "aif" | "opus" | "caf"
        | "m4b" => audio::transcribe_audio(path, cancel, on_event).map(ConversionResult::plain),
        "mp4" | "mov" | "m4v" | "webm" | "mkv" | "avi" => {
            audio::transcribe_video(path, cancel, on_event).map(ConversionResult::plain)
        }
        // Unknown extension: Spotlight text, else readable preview
        // (text if it happens to be text, else a header dump).
        _ => unknown_text_fallback(path, on_event).map(ConversionResult::plain),
    };
    cancelled(cancel)?;
    // If magic/UTType routing picked a different converter than the
    // filename promised and that converter fails (e.g. a truncated
    // PNG header), degrade to the readable preview instead of a
    // hard error — routing is a hint, not a trap.
    let mut result = match result {
        Ok(r) => r,
        Err(e) => {
            if ext != raw_ext {
                match text_preview_fallback(path) {
                    Ok(md) => ConversionResult::plain(md),
                    Err(_) => return Err(e),
                }
            } else {
                return Err(e);
            }
        }
    };
    // Zip-office formats: stream embedded-file text (OCR/text) into
    // the same document automatically — no separate step in the UI.
    if crate::enrichment_enabled_for(&ext) && !result.assets.is_empty() {
        // Stream the main document first; asset text appends after
        // it as deltas, so frontends append instead of replacing.
        on_event(JobEvent::OutputDelta {
            text: result.markdown.clone(),
        });
        enrich_assets_with_text(&mut result, cancel, paused, pause_cv, on_event);
        cancelled(cancel)?;
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asset_collector_enforces_the_document_budget() {
        let mut collector = AssetCollector::new();
        collector.total = MAX_TOTAL_ASSET_BYTES - 4;
        collector.push_data("a.png".to_string(), vec![0u8; 4]);
        assert_eq!(collector.len(), 1);
        // One more byte would exceed the cumulative budget.
        collector.push_data("b.png".to_string(), vec![0u8; 1]);
        assert_eq!(collector.len(), 1);
        assert!(collector.notes_markdown().contains("b.png"));
    }
}
