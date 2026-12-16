use std::path::Path;

/// Swift helper binary (`markdownify-vision-helper`) implementing
/// document OCR for processes without a registered host engine (the
/// CLI). Located via $MARKDOWNIFY_VISION_HELPER or next to the current
/// executable; absent helper -> native fallback.
fn vision_helper_path() -> Option<std::path::PathBuf> {
    if let Ok(p) = std::env::var("MARKDOWNIFY_VISION_HELPER") {
        let pb = std::path::PathBuf::from(&p);
        if pb.exists() {
            return Some(pb);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let cand = dir.join("markdownify-vision-helper");
            if cand.exists() {
                return Some(cand);
            }
        }
    }
    None
}

/// In-process document OCR via the statically linked Swift shim
/// (build.rs compiles the app's DocumentOCR.swift into the core on
/// Apple targets). Returns None on non-Apple targets or failure.
fn run_static_document_ocr(path: &Path) -> Option<String> {
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    return run_static_document_ocr_inner(path);
    #[cfg(not(any(target_os = "macos", target_os = "ios")))]
    {
        let _ = path;
        None
    }
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
fn run_static_document_ocr_inner(path: &Path) -> Option<String> {
    use std::ffi::{CStr, CString};
    extern "C" {
        fn md_ocr_document(path: *const std::ffi::c_char) -> *mut std::ffi::c_char;
        fn md_ocr_document_free(ptr: *mut std::ffi::c_char);
    }
    let c_path = CString::new(path.to_string_lossy().as_bytes()).ok()?;
    let raw = unsafe { md_ocr_document(c_path.as_ptr()) };
    if raw.is_null() {
        return None;
    }
    let text = unsafe { CStr::from_ptr(raw) }
        .to_string_lossy()
        .into_owned();
    unsafe { md_ocr_document_free(raw) };
    if text.trim().is_empty() {
        None
    } else {
        Some(text)
    }
}

fn run_vision_helper(path: &Path) -> Option<String> {
    let helper = vision_helper_path()?;
    let out = std::process::Command::new(helper).arg(path).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    if text.trim().is_empty() {
        None
    } else {
        Some(text)
    }
}

/// TGA has no magic number: validate the 18-byte header fields
/// (colour-map type, image type, non-zero dimensions, known depth).
fn looks_like_tga(bytes: &[u8]) -> bool {
    if bytes.len() < 18 {
        return false;
    }
    let color_map_type = bytes[1];
    let image_type = bytes[2];
    if color_map_type > 1 || !matches!(image_type, 1 | 2 | 3 | 9 | 10 | 11) {
        return false;
    }
    let width = u16::from_le_bytes([bytes[12], bytes[13]]);
    let height = u16::from_le_bytes([bytes[14], bytes[15]]);
    let depth = bytes[16];
    width > 0 && height > 0 && matches!(depth, 8 | 15 | 16 | 24 | 32)
}

pub(crate) fn has_known_image_magic(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\x89PNG\r\n\x1a\n")
        || bytes.starts_with(b"\xff\xd8\xff")
        || bytes.starts_with(b"GIF87a")
        || bytes.starts_with(b"GIF89a")
        || (bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP")
        || bytes.starts_with(b"II*\x00")
        || bytes.starts_with(b"MM\x00*")
        || (bytes.len() >= 12
            && &bytes[4..8] == b"ftyp"
            && matches!(
                &bytes[8..12],
                b"heic"
                    | b"heix"
                    | b"hevc"
                    | b"hevx"
                    | b"heim"
                    | b"heis"
                    | b"hevm"
                    | b"hevs"
                    | b"heif"
                    | b"mif1"
                    | b"mif2"
                    | b"msf1"
                    | b"avif"
                    | b"avis"
            ))
        || bytes.starts_with(b"\x00\x00\x00\x0cjP  \r\n\x87\n")
        || bytes.starts_with(b"\xff\x0a")
        || bytes.starts_with(b"\x00\x00\x00\x0cJXL \x0d\x0a\x87\x0a")
        || looks_like_tga(bytes)
        || bytes.starts_with(b"BM")
}

/// Pixel dimensions from common raster headers (PNG/JPEG/GIF/WebP).
pub(crate) fn header_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let be32 = |b: &[u8], off: usize| -> Option<u32> {
        b.get(off..off + 4)
            .map(|s| u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
    };
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some((be32(bytes, 16)?, be32(bytes, 20)?));
    }
    if bytes.starts_with(b"GIF8") && bytes.len() >= 10 {
        let w = u16::from_le_bytes([bytes[6], bytes[7]]) as u32;
        let h = u16::from_le_bytes([bytes[8], bytes[9]]) as u32;
        return Some((w, h));
    }
    if bytes.starts_with(b"RIFF") && bytes.len() >= 30 {
        return match &bytes[12..16] {
            b"VP8X" => Some((
                1 + u32::from_le_bytes([bytes[24], bytes[25], bytes[26], 0]),
                1 + u32::from_le_bytes([bytes[27], bytes[28], bytes[29], 0]),
            )),
            b"VP8 " => {
                let w = u16::from_le_bytes([bytes[26], bytes[27]]) & 0x3fff;
                let h = u16::from_le_bytes([bytes[28], bytes[29]]) & 0x3fff;
                Some((w as u32, h as u32))
            }
            b"VP8L" => {
                let bits = u32::from_le_bytes([bytes[21], bytes[22], bytes[23], bytes[24]]);
                Some(((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1))
            }
            _ => None,
        };
    }
    if bytes.starts_with(b"\xff\xd8") {
        let mut i = 2usize;
        while i + 9 < bytes.len() {
            if bytes[i] != 0xff {
                break;
            }
            let marker = bytes[i + 1];
            if marker == 0xd8 || marker == 0x01 || (0xd0..=0xd7).contains(&marker) {
                i += 2;
                continue;
            }
            let len = u16::from_be_bytes([bytes[i + 2], bytes[i + 3]]) as usize;
            if len < 2 {
                break;
            }
            if matches!(marker, 0xc0..=0xc2) && i + 9 <= bytes.len() {
                let h = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]) as u32;
                let w = u16::from_be_bytes([bytes[i + 7], bytes[i + 8]]) as u32;
                return Some((w, h));
            }
            i += 2 + len;
        }
    }
    None
}

/// Reject non-image payloads and absurd dimensions before any OCR
/// engine runs (multi-megapixel inputs can hang Vision).
pub(crate) fn validate_image_bytes(bytes: &[u8]) -> Result<(), String> {
    if !has_known_image_magic(bytes) {
        return Err("Cannot decode image: unsupported or corrupt image data".to_string());
    }
    if let Some((w, h)) = header_dimensions(bytes) {
        if (w as u64) * (h as u64) > 60_000_000 {
            return Err(format!(
                "Image too large to OCR ({w}x{h}); downscale it first"
            ));
        }
    }
    Ok(())
}

/// In-memory document OCR on Apple: the Swift shim runs Vision's
/// `RecognizeDocumentsRequest` directly on the bytes (no temp file).
/// Returns None when the shim finds nothing. Non-Apple targets have no
/// in-memory document engine, so the function does not exist there.
#[cfg(any(target_os = "macos", target_os = "ios"))]
fn native_document_ocr_data(bytes: &[u8]) -> Option<String> {
    extern "C" {
        fn md_ocr_image_data(bytes: *const u8, len: usize) -> *mut std::ffi::c_char;
        fn md_ocr_document_free(ptr: *mut std::ffi::c_char);
    }
    let raw = unsafe { md_ocr_image_data(bytes.as_ptr(), bytes.len()) };
    if raw.is_null() {
        return None;
    }
    let text = unsafe { std::ffi::CStr::from_ptr(raw) }
        .to_string_lossy()
        .into_owned();
    unsafe { md_ocr_document_free(raw) };
    let text = text.trim().to_string();
    (!text.is_empty()).then_some(text)
}

/// Filename extension for a temp file, from the bytes' magic: the
/// path-based engines (tesseract especially) use it to pick a decoder.
fn temp_image_ext(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(b"\x89PNG") {
        "png"
    } else if bytes.starts_with(b"\xff\xd8") {
        "jpg"
    } else if bytes.starts_with(b"GIF8") {
        "gif"
    } else if bytes.starts_with(b"RIFF") {
        "webp"
    } else if bytes.starts_with(b"II*\x00") || bytes.starts_with(b"MM\x00*") {
        "tif"
    } else if bytes.starts_with(b"BM") {
        "bmp"
    } else if looks_like_tga(bytes) {
        "tga"
    } else if bytes.starts_with(b"\xff\x0a") || bytes.starts_with(b"\x00\x00\x00\x0cJXL ") {
        "jxl"
    } else {
        "img"
    }
}

/// OCR raw image bytes already held in memory (e.g. a PDF page the host
/// rasterized). In-memory where the engine supports it; otherwise the
/// bytes spill to an RAII temp file so the full path-based precedence
/// (host engine > document shim > helper > Vision/Tesseract) still runs.
pub fn ocr_image_data(
    bytes: &[u8],
    on_event: &mut (dyn FnMut(crate::JobEvent) + Send),
) -> Result<String, String> {
    validate_image_bytes(bytes)?;
    // Reject absurd payloads before any engine or temp file touches them.
    if bytes.len() > 64 * 1024 * 1024 {
        return Err(format!(
            "Image too large to OCR ({} MB)",
            bytes.len() / 1_000_000
        ));
    }
    // The in-memory document engine is only used when no host OCR is
    // registered: a host engine is the richest path and only accepts a
    // file, so it keeps precedence via the temp-file fallback below.
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    if !crate::engines::has_ocr()
        && crate::ocr_engine_mode() != crate::modes::OcrEngineMode::Classic
    {
        if let Some(text) = native_document_ocr_data(bytes) {
            on_event(crate::JobEvent::Engine {
                kind: crate::modes::EngineKind::Ocr,
                label: "Apple Vision (in-memory)".to_string(),
                duration_ms: 0,
            });
            return Ok(text);
        }
    }
    let tmp = super::TempPath::file("markdownify-ocr-data", temp_image_ext(bytes));
    std::fs::write(tmp.path(), bytes).map_err(|e| format!("Cannot write temp OCR image: {e}"))?;
    ocr_image(tmp.path(), on_event)
}

pub fn ocr_image(
    path: &Path,
    on_event: &mut (dyn FnMut(crate::JobEvent) + Send),
) -> Result<String, String> {
    let note = |on_event: &mut (dyn FnMut(crate::JobEvent) + Send), what: &str| {
        on_event(crate::JobEvent::Engine {
            kind: crate::modes::EngineKind::Ocr,
            label: what.to_string(),
            duration_ms: 0,
        });
    };
    {
        use std::io::Read;
        let mut head = vec![0u8; 65536];
        let n = std::fs::File::open(path)
            .and_then(|mut f| f.read(&mut head))
            .unwrap_or(0);
        validate_image_bytes(&head[..n])?;
    }
    if let Some(result) = crate::engines::host_ocr(path) {
        // The core only knows a host engine ran; each app substitutes its
        // own engine name (Android: ML Kit).
        note(on_event, "host engine");
        return result;
    }
    // Document engine: modes auto (0) and document (1) try the
    // statically linked Swift shim (Apple), then the helper
    // subprocess if present; classic (2) skips both to the native
    // line path. Absent/failing shim falls through gracefully.
    if crate::ocr_engine_mode() != crate::modes::OcrEngineMode::Classic {
        if let Some(text) = run_static_document_ocr(path) {
            note(on_event, "Apple Vision (document)");
            return Ok(text);
        }
        if let Some(text) = run_vision_helper(path) {
            note(on_event, "Apple Vision (helper)");
            return Ok(text);
        }
    }
    // Rust-side platform engines (shared by GUI + CLI, one FFI surface):
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        note(on_event, "Apple Vision (text lines)");
        super::native_apple::ocr(path)
    }
    #[cfg(target_os = "windows")]
    {
        note(on_event, "Windows.Media.Ocr");
        return super::native_windows::ocr(path);
    }
    #[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "windows")))]
    {
        // System-tesseract fallback (Linux/Android): tesseract is a
        // ubiquitous distro binary, deliberately NOT bundled or downloaded
        // by us — install the system package (e.g. `tesseract-ocr` on
        // Debian/Ubuntu, `tesseract` on Fedora/Arch) to enable OCR here.
        // Cancellation limitation: the child process runs to completion;
        // job cancel is only observed before/after this call by the
        // existing plumbing (same as in-flight native engine passes).
        match std::process::Command::new("tesseract")
            .arg(path)
            .arg("stdout")
            .output()
        {
            Ok(out) if out.status.success() => {
                let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
                if text.trim().is_empty() {
                    Err("Tesseract OCR found no text in image".to_string())
                } else {
                    note(on_event, "Tesseract (system)");
                    if !text.ends_with('\n') {
                        text.push('\n');
                    }
                    Ok(text)
                }
            }
            Ok(out) => Err(format!(
                "Tesseract OCR found no text in image for {} (exit {})",
                path.display(),
                out.status
            )),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(format!(
                "No OCR engine is available on this platform for {}. Install the system tesseract package (e.g. `tesseract-ocr`) to enable OCR on this platform.",
                path.display()
            )),
            Err(e) => Err(format!(
                "Failed to run tesseract for {}: {e}",
                path.display()
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A real uncompressed 2x2 true-colour TGA: 18-byte header + BGR pixels.
    fn tga_2x2() -> Vec<u8> {
        let mut tga = vec![
            0, // id length
            0, // no colour map
            2, // uncompressed true colour
            0, 0, 0, 0, 0, // colour map spec
            0, 0, // x origin
            0, 0, // y origin
            2, 0, // width = 2
            2, 0,    // height = 2
            24,   // pixel depth
            0x20, // top-left origin
        ];
        // Four pixels: red, green, blue, white (BGR order).
        tga.extend_from_slice(&[
            0, 0, 255, // red
            0, 255, 0, // green
            255, 0, 0, // blue
            255, 255, 255, // white
        ]);
        tga
    }

    #[test]
    fn image_magic_recognizes_tga_jxl_heif_and_rejects_junk() {
        // TGA has no signature: it is recognized by header validation.
        let tga = tga_2x2();
        assert!(has_known_image_magic(&tga));
        assert!(validate_image_bytes(&tga).is_ok());
        assert_eq!(temp_image_ext(&tga), "tga");

        // JXL: bare codestream (0xFF0A) and container brand.
        assert!(has_known_image_magic(b"\xff\x0a\x00\x00"));
        assert!(has_known_image_magic(
            b"\x00\x00\x00\x0cJXL \x0d\x0a\x87\x0a"
        ));
        assert_eq!(temp_image_ext(b"\xff\x0a"), "jxl");

        // HEIF/AVIF brands.
        for brand in [
            b"heic", b"heix", b"hevc", b"hevx", b"heim", b"heis", b"hevm", b"hevs", b"heif",
            b"mif1", b"mif2", b"msf1", b"avif", b"avis",
        ] {
            let mut bytes = vec![0, 0, 0, 24];
            bytes.extend_from_slice(b"ftyp");
            bytes.extend_from_slice(brand);
            assert!(
                has_known_image_magic(&bytes),
                "brand {} not recognized",
                String::from_utf8_lossy(brand)
            );
        }

        // Arbitrary data is neither magic nor a valid image.
        assert!(!has_known_image_magic(b"hello world"));
        assert!(!has_known_image_magic(&[0u8; 32]));
        assert!(validate_image_bytes(b"not an image").is_err());
    }
}
