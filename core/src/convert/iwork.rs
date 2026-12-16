//! Apple iWork (Pages/Numbers/Keynote .pages/.numbers/.key): these
//! are zip packages (or directories) containing a rendered preview
//! PDF (`preview.pdf`) and/or a QuickLook thumbnail. Extracting the
//! preview PDF and running it through the normal PDF converter is
//! the pragmatic approach (native/protobuf document parsing is out of
//! scope); thumbnail JPEGs fall back to OCR.

use std::path::{Path, PathBuf};

use super::{ConversionResult, TempPath};

fn find_preview_pdf_in_dir(dir: &Path, depth: usize) -> Option<PathBuf> {
    if depth > 4 {
        return None;
    }
    let mut shallowest: Option<(usize, PathBuf)> = None;
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() && path.file_name().is_some_and(|n| n == "preview.pdf") {
                return Some(path);
            }
            if path.is_dir() {
                if let Some(found) = find_preview_pdf_in_dir(&path, depth + 1) {
                    let d = found.components().count();
                    if shallowest.as_ref().is_none_or(|(bd, _)| d < *bd) {
                        shallowest = Some((d, found));
                    }
                }
            }
        }
    }
    shallowest.map(|(_, p)| p)
}

fn convert_pdf_path(path: &Path, cancel: &std::sync::atomic::AtomicBool) -> Result<String, String> {
    let paused = std::sync::Mutex::new(false);
    let pause_cv = std::sync::Condvar::new();
    let mut sink = |_e: crate::JobEvent| {};
    let result = super::pdf::pdf_to_text(path, cancel, &paused, &pause_cv, &mut sink)?;
    Ok(result.markdown)
}

pub fn convert_iwork(
    path: &Path,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<ConversionResult, String> {
    // Directory-package form (.pages can be a folder on macOS).
    if path.is_dir() {
        if let Some(pdf) = find_preview_pdf_in_dir(path, 0) {
            return convert_pdf_path(&pdf, cancel).map(ConversionResult::plain);
        }
        return Err("No preview.pdf found in iWork package".to_string());
    }

    let file =
        std::fs::File::open(path).map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|e| format!("Invalid iWork package (zip): {e}"))?;

    // Prefer preview.pdf (shallowest), else a QuickLook thumbnail.
    let names: Vec<String> = super::zip_entry_names(&archive)?;
    let preview_pdf = names
        .iter()
        .filter(|n| n.rsplit('/').next() == Some("preview.pdf"))
        .min_by_key(|n| n.matches('/').count());
    let thumb = names.iter().find(|n| {
        let lower = n.to_ascii_lowercase();
        lower.ends_with("thumbnail.jpg") || lower.ends_with("preview.jpg")
    });

    let (entry, is_pdf) = match (preview_pdf, thumb) {
        (Some(p), _) => (p.clone(), true),
        (None, Some(t)) => (t.clone(), false),
        (None, None) => {
            return Err("No preview.pdf or thumbnail found in iWork package".to_string())
        }
    };

    let mut file = archive.by_name(&entry).map_err(|e| e.to_string())?;
    let data = super::zip_read_bytes_capped(&mut file, super::MAX_EMBEDDED_ASSET_BYTES)?
        .ok_or_else(|| "iWork preview exceeds the embedded-media size cap".to_string())?;
    let ext = if is_pdf { "pdf" } else { "jpg" };
    // Unique per call + RAII: concurrent iWork conversions never share
    // (or delete) the same preview path.
    let tmp = TempPath::file("markdownify-iwork", ext);
    std::fs::write(tmp.path(), &data).map_err(|e| e.to_string())?;
    if is_pdf {
        convert_pdf_path(tmp.path(), cancel).map(ConversionResult::plain)
    } else {
        super::image::ocr_image(tmp.path(), &mut |_| {}).map(ConversionResult::plain)
    }
}
