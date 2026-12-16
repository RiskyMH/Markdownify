//! Rust side of the statically linked Swift `NativeParsers` shim
//! (Apple targets only): embedded captions, per-page scanned-PDF
//! text/OCR, AppKit rich-text documents, Contacts vCards, and
//! UTType-based type detection. Every function returns `None` on
//! any platform/engine failure so callers fall back to the
//! pure-Rust converters.

#![cfg(any(target_os = "macos", target_os = "ios"))]

use std::ffi::{CStr, CString};
use std::os::raw::c_char;
use std::path::Path;

extern "C" {
    fn md_extract_captions(path: *const c_char) -> *mut c_char;
    fn md_pdf_render_page(path: *const c_char, page_index: i32) -> *mut c_char;
    fn md_pdf_all_text(path: *const c_char) -> *mut c_char;
    fn md_rich_text(path: *const c_char, ext: *const c_char) -> *mut c_char;
    fn md_vcf_text(path: *const c_char) -> *mut c_char;
    fn md_detect_type_ext(path: *const c_char) -> *mut c_char;
    fn md_media_metadata(path: *const c_char) -> *mut c_char;
    fn md_spotlight_text(path: *const c_char) -> *mut c_char;
    fn md_ocr_document_free(ptr: *mut c_char);
}

fn take(raw: *mut c_char) -> Option<String> {
    if raw.is_null() {
        return None;
    }
    let s = unsafe { CStr::from_ptr(raw) }
        .to_string_lossy()
        .into_owned();
    unsafe { md_ocr_document_free(raw) };
    let s = s.trim().to_string();
    (!s.is_empty()).then_some(s)
}

fn c_path(path: &Path) -> Option<CString> {
    CString::new(path.to_string_lossy().as_bytes()).ok()
}

/// Embedded caption track (legible media selection) as timestamped
/// Markdown, without transcription. `None` = no caption track.
pub fn extract_captions(path: &Path) -> Option<String> {
    let p = c_path(path)?;
    take(unsafe { md_extract_captions(p.as_ptr()) })
}

/// PDFKit rasterization of one page (0-based), decoded from the shim's
/// base64 PNG. Render only: the core owns OCR, caps and page caching.
/// `None` on failure so callers fall back to any other renderer.
pub fn pdf_render_page(path: &Path, page_index: usize) -> Option<Vec<u8>> {
    use base64::Engine as _;
    let p = c_path(path)?;
    let raw = unsafe { md_pdf_render_page(p.as_ptr(), page_index as i32) };
    if raw.is_null() {
        return None;
    }
    let b64 = unsafe { CStr::from_ptr(raw) }
        .to_string_lossy()
        .into_owned();
    unsafe { md_ocr_document_free(raw) };
    base64::engine::general_purpose::STANDARD.decode(b64).ok()
}

/// NSAttributedString rich-text extraction (.doc/.docx/.rtf/.rtfd/
/// .webarchive on macOS; RTF family on iOS) with bold/italic/link
/// runs preserved as Markdown.
pub fn rich_text(path: &Path, ext: &str) -> Option<String> {
    let p = c_path(path)?;
    let e = CString::new(ext).ok()?;
    take(unsafe { md_rich_text(p.as_ptr(), e.as_ptr()) })
}

/// Contacts-framework vCard rendering.
pub fn vcf_text(path: &Path) -> Option<String> {
    let p = c_path(path)?;
    take(unsafe { md_vcf_text(p.as_ptr()) })
}

/// UTType-detected canonical extension (`""`/None when unknown).
pub fn detect_type_ext(path: &Path) -> Option<String> {
    let p = c_path(path)?;
    let s = take(unsafe { md_detect_type_ext(p.as_ptr()) })?;
    let s = s.trim_start_matches('.').to_ascii_lowercase();
    (!s.is_empty()).then_some(s)
}

/// AVAsset common metadata (title/artist/album/description) as a
/// Markdown section, or None when the file carries none.
pub fn media_metadata(path: &Path) -> Option<String> {
    let p = c_path(path)?;
    take(unsafe { md_media_metadata(p.as_ptr()) })
}

/// macOS Spotlight-indexed text content (kMDItemTextContent) for
/// files with no converter. None off macOS / when unindexed.
pub fn spotlight_text(path: &Path) -> Option<String> {
    let p = c_path(path)?;
    take(unsafe { md_spotlight_text(p.as_ptr()) })
}

/// Every page's PDFKit text (one document open), split back into
/// per-page strings. None on failure / non-Apple.
pub fn pdf_all_text(path: &Path) -> Option<Vec<String>> {
    let p = c_path(path)?;
    let joined = take(unsafe { md_pdf_all_text(p.as_ptr()) })?;
    Some(joined.split('\u{1e}').map(|s| s.to_string()).collect())
}
