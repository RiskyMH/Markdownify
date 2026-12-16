use super::{cancelled, EventSink};
use crate::{Asset, ConversionResult, JobEvent};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

/// A rendered page beyond these bounds is skipped for OCR (the text
/// layer, if any, is kept). Hosts cap their own render DPI; this is the
/// core's hard limit so a buggy/hostile renderer cannot feed OCR
/// unbounded pixels.
const MAX_PDF_RENDER_BYTES: usize = 64 * 1024 * 1024;
const MAX_PDF_RENDER_PIXELS: u64 = 40_000_000;
const MAX_PDF_RENDER_SIDE: u32 = 10_000;

/// Rasterize one page: host renderer first (a frontend that registered
/// one knows the platform), then a Rust-side renderer when the tree has
/// one (PDFKit shim on Apple, Windows.Data.Pdf on Windows). `None` means
/// no renderer at all (e.g. Linux), which the caller reports as skipped.
fn render_pdf_page(path: &Path, page_index: usize) -> Option<Result<Vec<u8>, String>> {
    if let Some(result) = crate::engines::host_pdf_render(path, page_index as i32) {
        return Some(result);
    }
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    if let Some(bytes) = super::native_parsers::pdf_render_page(path, page_index) {
        return Some(Ok(bytes));
    }
    #[cfg(target_os = "windows")]
    if let Some(bytes) = super::native_windows::pdf_page_render(path, page_index) {
        return Some(Ok(bytes));
    }
    None
}

/// Content hash for the per-document OCR cache: identical rendered
/// pages (repeated scans, blanks) map to the same OCR result.
fn page_hash(bytes: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
}

/// PDF → Markdown via lopdf (text layer), plus embedded raster images
/// as assets (page<N>-image<M>.*). Main text is extracted first;
/// images after, via lopdf's predictor-aware stream decoding:
/// DCTDecode/JPXDecode pass through raw, other decodable filters are
/// re-encoded as PNG. The dispatcher then streams OCR/text of those
/// assets into the markdown like every other office format.
pub fn pdf_to_text(
    path: &Path,
    cancel: &AtomicBool,
    paused: &std::sync::Mutex<bool>,
    pause_cv: &std::sync::Condvar,
    on_event: EventSink,
) -> Result<ConversionResult, String> {
    let doc = lopdf::Document::load(path).map_err(|e| format!("Cannot open PDF: {e}"))?;
    let metadata_section = if crate::enrichment_enabled_for("pdfmeta") {
        pdf_metadata_section(&doc)
    } else {
        None
    };
    let pages = doc.get_pages();
    let total = pages.len().max(1);
    let mut out: Vec<String> = Vec::new();
    let mut assets: Vec<Asset> = Vec::new();
    let mut asset_bytes: u64 = 0;
    let mut seen_images: HashSet<lopdf::ObjectId> = HashSet::new();
    // Rendered-page OCR results, keyed by rendered bytes (duplicate pages).
    let mut page_ocr_cache: HashMap<u64, Option<String>> = HashMap::new();

    // Pass 1: main text, every page. lopdf is primary (embedded-image
    // pass below needs it, and it handles some CMaps PDFKit misses),
    // but some PDFs use custom subset font encodings where lopdf
    // emits glyph-code garbage (`!"#$%&&'&(...`) while PDFKit, applying
    // the font's own encoding, reads correctly. Per page: if lopdf
    // text is empty or looks like encoding garbage, consult the
    // PDFKit batch text (fetched lazily, once) and prefer it when it
    // is clean; if both fail, OCR the rendered page as last resort.
    // Per-page provenance for pass 2: whether the page yielded a
    // text layer (lopdf/PDFKit) or needed OCR rescue. Full-page
    // scan images on such pages are skipped in pass 2 — OCR'ing
    // them again in enrichment is the over-use this avoids.
    let mut page_layer_text: Vec<bool> = Vec::with_capacity(pages.len());
    let mut page_ocr_used: Vec<bool> = Vec::with_capacity(pages.len());
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    let mut pdfkit_batch: Option<Vec<String>> = None;
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    let mut pdfkit_tried = false;
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    let mut pdfkit_reported = false;
    for (i, (page_no, _page_id)) in pages.iter().enumerate() {
        super::wait_if_paused(cancel, paused, pause_cv);
        cancelled(cancel)?;
        let percent = 10.0 + 40.0 * (i as f32 / total as f32);
        on_event(JobEvent::Progress {
            percent: Some(percent),
            message: format!("Extracting page {}/{total}", i + 1),
        });
        let mut page_text = String::new();
        if let Ok(text) = doc.extract_text(&[*page_no]) {
            page_text = text.trim().to_string();
        }
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        let mut pdfkit_page: Option<String> = None;
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        if crate::pdf_native_enabled()
            && (page_text.is_empty() || looks_like_encoding_garbage(&page_text))
        {
            if !pdfkit_tried {
                pdfkit_tried = true;
                pdfkit_batch = super::native_parsers::pdf_all_text(path);
            }
            if let Some(batch) = &pdfkit_batch {
                pdfkit_page = batch.get(i).cloned();
            }
            if let Some(pk) = &pdfkit_page {
                let pk = pk.trim();
                if !pk.is_empty() && !looks_like_encoding_garbage(pk) {
                    if !page_text.is_empty() {
                        on_event(JobEvent::Progress {
                            percent: Some(percent),
                            message: format!(
                                "Page {}/{}: garbled text layer (font encoding) — using PDFKit",
                                i + 1,
                                total
                            ),
                        });
                    }
                    page_text = pk.to_string();
                    if !pdfkit_reported {
                        pdfkit_reported = true;
                        on_event(JobEvent::Engine {
                            kind: crate::modes::EngineKind::PdfText,
                            label: "Apple PDFKit (text layer)".to_string(),
                            duration_ms: 0,
                        });
                    }
                }
            }
        }
        let layer_text = !page_text.is_empty();
        page_layer_text.push(layer_text);
        let mut ocr_used = false;
        let need_ocr = page_text.is_empty() || looks_like_encoding_garbage(&page_text);
        // PDFKit saw genuine low-letter content (parts lists, tables):
        // OCR would only add noise, so keep the text layer. Shadowing
        // (not `mut`) keeps non-Apple builds free of an unused_mut.
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        let need_ocr = if need_ocr && !page_text.is_empty() {
            pdfkit_page.as_deref().is_none_or(|pk| pk.trim().is_empty())
        } else {
            need_ocr
        };
        // Scanned page: the host (or a Rust-side renderer) ONLY
        // rasterizes; the core then applies caps, caches duplicate pages
        // and runs its normal OCR path on the rendered bytes. Gated by
        // the same native-engine switch, so the frontend's PDF engine
        // setting ("text") disables this rescue too.
        if need_ocr && crate::pdf_native_enabled() {
            super::wait_if_paused(cancel, paused, pause_cv);
            cancelled(cancel)?;
            on_event(JobEvent::Progress {
                percent: Some(percent),
                message: format!("OCR scanned page {}/{}", i + 1, total),
            });
            // The renderer only rasterizes; OCR of the bytes stays in the
            // core and reports its own Ocr engine milestone. Name the
            // platform renderer when it is compiled in; a host renderer is
            // only known generically and each app names its own.
            let renderer = if crate::engines::has_pdf_renderer() {
                "host engine"
            } else if cfg!(any(target_os = "macos", target_os = "ios")) {
                "Apple PDFKit (page render)"
            } else if cfg!(target_os = "windows") {
                "Windows.Data.Pdf (page render)"
            } else {
                "PDF renderer"
            };
            on_event(JobEvent::Engine {
                kind: crate::modes::EngineKind::PdfRender,
                label: renderer.to_string(),
                duration_ms: 0,
            });
            match render_pdf_page(path, i) {
                Some(Ok(bytes)) => {
                    // Hard cap: hosts choose the render DPI, so the core
                    // refuses anything beyond what OCR can handle rather
                    // than trusting the host. The text layer is kept.
                    let dims = super::image::header_dimensions(&bytes);
                    let too_big = bytes.len() > MAX_PDF_RENDER_BYTES
                        || dims.is_some_and(|(w, h)| {
                            w as u64 * h as u64 > MAX_PDF_RENDER_PIXELS
                                || w > MAX_PDF_RENDER_SIDE
                                || h > MAX_PDF_RENDER_SIDE
                        });
                    if too_big {
                        let size = dims
                            .map(|(w, h)| format!("{w}x{h}"))
                            .unwrap_or_else(|| format!("{} MB", bytes.len() / 1_000_000));
                        on_event(JobEvent::Progress {
                            percent: Some(percent),
                            message: format!(
                                "Skipping OCR for page {}/{}: rendered page {size} is over the cap",
                                i + 1,
                                total
                            ),
                        });
                    } else {
                        // Duplicate-page detection: identical rendered
                        // bytes (repeated scans, blank pages) reuse the
                        // earlier OCR result instead of running again.
                        let key = page_hash(&bytes);
                        if let Some(cached) = page_ocr_cache.get(&key) {
                            on_event(JobEvent::Progress {
                                percent: Some(percent),
                                message: format!(
                                    "Reusing OCR for duplicate page {}/{}",
                                    i + 1,
                                    total
                                ),
                            });
                            if let Some(text) = cached {
                                page_text = text.clone();
                                ocr_used = true;
                            }
                        } else {
                            let outcome = super::image::ocr_image_data(&bytes, on_event);
                            match outcome {
                                Ok(text) => {
                                    let text = text.trim().to_string();
                                    let hit = (!text.is_empty()).then(|| text.clone());
                                    page_ocr_cache.insert(key, hit);
                                    if !text.is_empty() {
                                        page_text = text;
                                        ocr_used = true;
                                    }
                                }
                                Err(e) => {
                                    on_event(JobEvent::Progress {
                                        percent: Some(percent),
                                        message: format!(
                                            "OCR failed for page {}/{}: {}",
                                            i + 1,
                                            total,
                                            e.chars().take(120).collect::<String>()
                                        ),
                                    });
                                    page_ocr_cache.insert(key, None);
                                }
                            }
                        }
                    }
                }
                Some(Err(e)) => on_event(JobEvent::Progress {
                    percent: Some(percent),
                    message: format!(
                        "PDF render failed for page {}/{}: {}",
                        i + 1,
                        total,
                        e.chars().take(120).collect::<String>()
                    ),
                }),
                None => on_event(JobEvent::Progress {
                    percent: Some(percent),
                    message: format!(
                        "No PDF renderer for scanned page {}/{} (text layer only)",
                        i + 1,
                        total
                    ),
                }),
            }
        }
        page_ocr_used.push(ocr_used);
        if !page_text.is_empty() {
            out.push(page_text);
        }
    }

    // Pass 2: embedded images, only after the main text is complete.
    // Full-page scans on pages that already produced text (layer or
    // rescue OCR) are skipped: they are the page itself, and the
    // enrichment pass would only OCR them a second time.
    for (i, (_page_no, page_id)) in pages.iter().enumerate() {
        super::wait_if_paused(cancel, paused, pause_cv);
        cancelled(cancel)?;
        let percent = 50.0 + 40.0 * (i as f32 / total as f32);
        if let Ok(images) = doc.get_page_images(*page_id) {
            let mut counter = 0usize;
            for image in images {
                if !seen_images.insert(image.id) {
                    continue;
                }
                counter += 1;
                if cancel.load(Ordering::Relaxed) {
                    cancelled(cancel)?;
                }
                on_event(JobEvent::Progress {
                    percent: Some(percent),
                    message: format!("Extracting image page {} ({counter})", i + 1),
                });
                let already_read = page_layer_text.get(i).copied().unwrap_or(false)
                    || page_ocr_used.get(i).copied().unwrap_or(false);
                if already_read && is_full_page_image(&doc, *page_id, &image) {
                    on_event(JobEvent::Progress {
                        percent: None,
                        message: format!("Skipping full-page scan image on page {}", i + 1),
                    });
                    continue;
                }
                if let Some(asset) = extract_pdf_image(&doc, &image, i + 1, counter) {
                    // Same per-entry / per-document caps as zip-office
                    // media: one giant image or a scan-heavy PDF must
                    // not retain unbounded bytes until the terminal poll.
                    let len = asset.data.len() as u64;
                    if len > super::MAX_EMBEDDED_ASSET_BYTES
                        || asset_bytes.saturating_add(len) > super::MAX_TOTAL_ASSET_BYTES
                    {
                        on_event(JobEvent::Progress {
                            percent: None,
                            message: format!(
                                "Skipping embedded image {} ({} MB over the asset budget)",
                                asset.name,
                                len / 1_000_000
                            ),
                        });
                        continue;
                    }
                    asset_bytes += len;
                    assets.push(asset);
                }
            }
        }
    }
    let mut markdown = match metadata_section {
        Some(section) => {
            let mut parts = vec![section];
            parts.extend(out);
            parts.join("\n\n")
        }
        None => out.join("\n\n"),
    };
    if !markdown.ends_with('\n') && !markdown.is_empty() {
        markdown.push('\n');
    }
    Ok(ConversionResult { markdown, assets })
}

#[derive(Clone, Debug)]
enum ColorSpace {
    Gray,
    Rgb,
    Cmyk,
    Indexed(Box<ColorSpace>, Vec<u8>),
}

impl ColorSpace {
    fn components(&self) -> usize {
        match self {
            ColorSpace::Gray | ColorSpace::Indexed(_, _) => 1,
            ColorSpace::Rgb => 3,
            ColorSpace::Cmyk => 4,
        }
    }
    fn base_components(&self) -> usize {
        match self {
            ColorSpace::Indexed(base, _) => base.base_components(),
            _ => self.components(),
        }
    }
}

fn deref<'a>(doc: &'a lopdf::Document, obj: &'a lopdf::Object) -> Option<&'a lopdf::Object> {
    match obj {
        lopdf::Object::Reference(id) => doc.get_object(*id).ok(),
        other => Some(other),
    }
}

fn base_color_space(name: &[u8]) -> Option<ColorSpace> {
    match name {
        b"DeviceGray" | b"G" | b"CalGray" => Some(ColorSpace::Gray),
        b"DeviceRGB" | b"RGB" | b"CalRGB" => Some(ColorSpace::Rgb),
        b"DeviceCMYK" | b"CMYK" => Some(ColorSpace::Cmyk),
        _ => None,
    }
}

fn resolve_color_space(doc: &lopdf::Document, dict: &lopdf::Dictionary) -> Option<ColorSpace> {
    use lopdf::Object;
    let cs = deref(doc, dict.get(b"ColorSpace").ok()?)?;
    match cs {
        Object::Name(name) => base_color_space(name),
        Object::Array(items) => {
            let first = items.first()?;
            let name = first.as_name().ok()?;
            match name {
                b"Indexed" | b"I" => {
                    let base_obj = deref(doc, items.get(1)?)?;
                    let base = match base_obj {
                        Object::Name(n) => base_color_space(n)?,
                        _ => return None,
                    };
                    let palette_obj = deref(doc, items.get(3)?)?;
                    let palette: Vec<u8> = match palette_obj {
                        Object::String(bytes, _) => bytes.clone(),
                        Object::Stream(stream) => stream.decompressed_content().ok()?,
                        _ => return None,
                    };
                    Some(ColorSpace::Indexed(Box::new(base), palette))
                }
                b"ICCBased" => {
                    // Profile dict may carry an /Alternate for component count.
                    let profile = deref(doc, items.get(1)?)?;
                    let alt = profile.as_dict().ok()?.get(b"Alternate").ok()?;
                    match deref(doc, alt)? {
                        Object::Name(n) => base_color_space(n),
                        _ => None,
                    }
                }
                _ => base_color_space(name),
            }
        }
        _ => None,
    }
}

/// Unpack samples (any BitsPerComponent) into 8-bit values, MSB-first
/// per row. With `raw_values`, sub-8-bit samples keep their index
/// value instead of being scaled (Indexed colour spaces).
fn unpack_samples(
    raw: &[u8],
    width: usize,
    height: usize,
    components: usize,
    bpc: usize,
    raw_values: bool,
) -> Option<Vec<u8>> {
    if !(1..=16).contains(&bpc) || width == 0 || height == 0 {
        return None;
    }
    let bits_per_row = width.checked_mul(components)?.checked_mul(bpc)?;
    let stride = bits_per_row.div_ceil(8);
    if raw.len() < stride.checked_mul(height)? {
        return None;
    }
    let maxv: u32 = if bpc >= 16 { 0xffff } else { (1u32 << bpc) - 1 };
    let mut out = Vec::with_capacity(width * height * components);
    for y in 0..height {
        let row = &raw[y * stride..(y + 1) * stride];
        let mut bitpos = 0usize;
        for _ in 0..width * components {
            // MSB-first bit reader: works for every bpc in 1..=16, including
            // the non-byte-aligned widths (9-15 bits).
            let mut v: u32 = 0;
            for _ in 0..bpc {
                let byte = row[bitpos / 8];
                let bit = (byte >> (7 - (bitpos % 8))) & 1;
                v = (v << 1) | bit as u32;
                bitpos += 1;
            }
            let scaled = if raw_values || bpc == 8 {
                v
            } else if bpc == 16 {
                v >> 8
            } else {
                v * 255 / maxv.max(1)
            };
            out.push(scaled.min(255) as u8);
        }
    }
    Some(out)
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc: u32 = 0xffff_ffff;
    for &b in bytes {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc_data = Vec::with_capacity(kind.len() + data.len());
    crc_data.extend_from_slice(kind);
    crc_data.extend_from_slice(data);
    out.extend_from_slice(&crc32(&crc_data).to_be_bytes());
}

/// Encode 8-bit rows (already in PNG colour layout) as PNG via zlib.
fn encode_png(width: usize, height: usize, color_type: u8, rows: &[u8]) -> Option<Vec<u8>> {
    use std::io::Write;
    let components = match color_type {
        0 => 1,
        2 => 3,
        _ => return None,
    };
    let stride = width.checked_mul(components)?;
    if rows.len() < stride.checked_mul(height)? {
        return None;
    }
    let mut filtered = Vec::with_capacity((stride + 1) * height);
    for y in 0..height {
        filtered.push(0u8);
        filtered.extend_from_slice(&rows[y * stride..(y + 1) * stride]);
    }
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(&filtered).ok()?;
    let compressed = encoder.finish().ok()?;

    let mut out = Vec::new();
    out.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&(width as u32).to_be_bytes());
    ihdr.extend_from_slice(&(height as u32).to_be_bytes());
    ihdr.push(8); // bit depth
    ihdr.push(color_type);
    ihdr.extend_from_slice(&[0, 0, 0]); // compression, filter, interlace
    png_chunk(&mut out, b"IHDR", &ihdr);
    png_chunk(&mut out, b"IDAT", &compressed);
    png_chunk(&mut out, b"IEND", &[]);
    Some(out)
}

fn extract_pdf_image(
    doc: &lopdf::Document,
    image: &lopdf::xobject::PdfImage<'_>,
    page: usize,
    index: usize,
) -> Option<Asset> {
    let width = usize::try_from(image.width).ok()?;
    let height = usize::try_from(image.height).ok()?;
    if width == 0 || height == 0 || width > 20_000 || height > 20_000 || width * height > 50_000_000
    {
        return None;
    }
    let stem = format!("page{page}-image{index}");
    let filters: Vec<String> = image.filters.clone().unwrap_or_default();

    // Pass-through formats keep their encoded bytes as-is.
    if filters.len() == 1 && filters[0] == "DCTDecode" {
        return Some(Asset {
            name: format!("{stem}.jpg"),
            data: image.content.to_vec(),
        });
    }
    if filters.len() == 1 && filters[0] == "JPXDecode" {
        return Some(Asset {
            name: format!("{stem}.jp2"),
            data: image.content.to_vec(),
        });
    }
    if filters.iter().any(|f| f == "DCTDecode" || f == "JPXDecode") {
        return None; // chained filters: not worth untangling
    }

    let cs = resolve_color_space(doc, image.origin_dict)?;
    let bpc = usize::try_from(image.bits_per_component?).ok()?;
    let stream = doc.get_object(image.id).ok()?.as_stream().ok()?;
    let bits_per_row = width.checked_mul(cs.components())?.checked_mul(bpc)?;
    let expected = bits_per_row.div_ceil(8).checked_mul(height)?;
    let limit = expected.saturating_mul(2).saturating_add(1024 * 1024);
    let raw = stream.decompressed_content_with_limit(limit).ok()?;

    let indexed = matches!(cs, ColorSpace::Indexed(_, _));
    let samples = unpack_samples(&raw, width, height, cs.components(), bpc, indexed)?;
    let (rows, color_type): (Vec<u8>, u8) = match &cs {
        ColorSpace::Gray => (samples, 0),
        ColorSpace::Rgb => (samples, 2),
        ColorSpace::Cmyk => {
            let mut rgb = Vec::with_capacity(width * height * 3);
            for px in samples.as_chunks::<4>().0 {
                let (c, m, y, k) = (px[0] as u32, px[1] as u32, px[2] as u32, px[3] as u32);
                rgb.push((255 - (c + k).min(255)) as u8);
                rgb.push((255 - (m + k).min(255)) as u8);
                rgb.push((255 - (y + k).min(255)) as u8);
            }
            (rgb, 2)
        }
        ColorSpace::Indexed(base, palette) => {
            let base_n = base.base_components();
            let mut rgb = Vec::with_capacity(width * height * base_n);
            for &idx in &samples {
                let off = idx as usize * base_n;
                if off + base_n <= palette.len() {
                    // Palette entries for CMYK bases store 4 samples;
                    // PNG carries the first 3 (colour) — good enough
                    // for OCR/preview purposes.
                    let take = base_n.min(3);
                    rgb.extend_from_slice(&palette[off..off + take]);
                } else {
                    rgb.extend(std::iter::repeat_n(0u8, base_n.min(3)));
                }
            }
            let ct = if base_n == 1 { 0 } else { 2 };
            (rgb, ct)
        }
    };
    let png = encode_png(width, height, color_type, &rows)?;
    Some(Asset {
        name: format!("{stem}.png"),
        data: png,
    })
}

/// PDF Info-dictionary metadata (Title/Author/Subject/…) as a
/// Markdown section — the document-level analogue of EXIF. Strings
/// may be PDFDocEncoding or UTF-16BE; both are decoded tolerantly.
fn pdf_metadata_section(doc: &lopdf::Document) -> Option<String> {
    use lopdf::Object;
    let info_ref = doc.trailer.get(b"Info").ok()?;
    let info = deref(doc, info_ref)?.as_dict().ok()?;
    // Only fields that tell an LLM what the document IS. Producer,
    // creator app and timestamps are noise for downstream consumers.
    const FIELDS: &[(&[u8], &str)] = &[
        (b"Title", "Title"),
        (b"Author", "Author"),
        (b"Subject", "Subject"),
        (b"Keywords", "Keywords"),
    ];
    let mut lines: Vec<String> = Vec::new();
    for (key, label) in FIELDS {
        let Some(obj) = info.get(key).ok().and_then(|o| deref(doc, o)) else {
            continue;
        };
        let bytes = match obj {
            Object::String(b, _) => b.clone(),
            Object::Stream(_) => continue,
            _ => continue,
        };
        let text = decode_pdf_string(&bytes);
        let text = text.trim();
        if !text.is_empty() {
            lines.push(format!("- **{label}:** {text}"));
        }
    }
    if lines.is_empty() {
        None
    } else {
        Some(format!("## Document metadata\n\n{}", lines.join("\n")))
    }
}

fn decode_pdf_string(bytes: &[u8]) -> String {
    if bytes.len() >= 2 && bytes[0] == 0xfe && bytes[1] == 0xff {
        let units: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if bytes.len() >= 3 && bytes[0] == 0xef && bytes[1] == 0xbb && bytes[2] == 0xbf {
        return String::from_utf8_lossy(&bytes[3..]).into_owned();
    }
    // PDFDocEncoding is ASCII-superset for the printable range we
    // surface here; lossy UTF-8 is the pragmatic decode.
    String::from_utf8_lossy(bytes).into_owned()
}

/// Heuristic for custom-encoding garbage: lopdf maps glyph codes
/// through the wrong encoding, producing mostly ASCII punctuation
/// and digits with few letters (`!"#$%&&'&(` ...). Genuine text is
/// ~75%+ letters among non-whitespace characters; garbled pages
/// fall well under half. Only decides whether to consult (and
/// possibly prefer) the PDFKit text layer — never to drop text.
fn looks_like_encoding_garbage(text: &str) -> bool {
    fn letter_ratio(s: &str) -> (usize, usize) {
        let mut letters = 0usize;
        let mut counted = 0usize;
        for ch in s.chars() {
            if ch.is_whitespace() {
                continue;
            }
            counted += 1;
            if ch.is_alphabetic() {
                letters += 1;
            }
        }
        (letters, counted)
    }
    let (letters, counted) = letter_ratio(text);
    if counted >= 40 && letters * 2 < counted {
        return true;
    }
    // Mixed pages: body text clean but a second font (custom
    // encoding) garbles individual lines. One long, letter-poor
    // line is enough to suspect the page — substitution still
    // requires the alternative extractor to look clean, so genuine
    // numeric/symbol lines (parts lists, tables) are kept as-is.
    text.lines().any(|line| {
        let (l, c) = letter_ratio(line);
        c >= 24 && l * 3 < c
    })
}

/// Page MediaBox aspect (width/height in points), following the
/// Parent chain for inherited boxes. None when unavailable.
fn page_aspect(doc: &lopdf::Document, mut page_id: lopdf::ObjectId) -> Option<f64> {
    for _ in 0..8 {
        let dict = doc.get_dictionary(page_id).ok()?;
        if let Ok(mediabox) = dict.get(b"MediaBox") {
            let resolved = deref(doc, mediabox)?;
            let arr = resolved.as_array().ok()?;
            if arr.len() >= 4 {
                let num = |o: &lopdf::Object| -> Option<f64> {
                    match o {
                        lopdf::Object::Integer(v) => Some(*v as f64),
                        lopdf::Object::Real(v) => Some(*v),
                        _ => None,
                    }
                };
                let (x1, y1, x2, y2) = (num(&arr[0])?, num(&arr[1])?, num(&arr[2])?, num(&arr[3])?);
                let (w, h) = ((x2 - x1).abs(), (y2 - y1).abs());
                if w > 0.0 && h > 0.0 {
                    return Some(w / h);
                }
            }
            return None;
        }
        {
            let parent = dict.get(b"Parent").ok().and_then(|o| deref(doc, o))?;
            page_id = match parent {
                lopdf::Object::Reference(id) => *id,
                _ => return None,
            };
        }
    }
    None
}

/// Heuristic page-scan detection: large image (≥0.75MP) whose
/// aspect matches the page's within 20%. Figures/charts on a text
/// page are typically smaller or differently proportioned and are
/// kept (their OCR is the enrichment toggle's whole point).
fn is_full_page_image(
    doc: &lopdf::Document,
    page_id: lopdf::ObjectId,
    image: &lopdf::xobject::PdfImage<'_>,
) -> bool {
    let (Ok(w), Ok(h)) = (usize::try_from(image.width), usize::try_from(image.height)) else {
        return false;
    };
    if w.checked_mul(h).is_none_or(|area| area < 750_000) {
        return false;
    }
    let Some(aspect) = page_aspect(doc, page_id) else {
        return false;
    };
    let img_aspect = w as f64 / h as f64;
    (img_aspect / aspect).ln().abs() < 0.2
}

#[cfg(test)]
mod tests {
    use super::unpack_samples;

    /// Bit-depth unpacking is the part of PDF image handling most likely
    /// to regress silently: every depth packs MSB-first across byte
    /// boundaries.
    #[test]
    fn unpack_samples_handles_every_bit_depth() {
        // Two 12-bit samples: 0xABC, 0x123 (24 bits = 3 bytes).
        let raw = [0xAB, 0xC1, 0x23];
        let out = unpack_samples(&raw, 2, 1, 1, 12, false).unwrap();
        assert_eq!(
            out,
            vec![(0xABCu32 * 255 / 4095) as u8, (0x123 * 255 / 4095) as u8]
        );
        assert_eq!(out, vec![171, 18]);

        // 10-bit samples crossing byte boundaries: 0x3FF, 0x000, 0x200
        // packed MSB-first (30 bits + 2 pad bits).
        let raw = [0xFF, 0xC0, 0x08, 0x00];
        let out = unpack_samples(&raw, 3, 1, 1, 10, false).unwrap();
        assert_eq!(out, vec![255, 0, 127]);

        // 16-bit samples keep the high byte.
        let raw = [0x12, 0x34, 0xFF, 0xFF];
        let out = unpack_samples(&raw, 2, 1, 1, 16, false).unwrap();
        assert_eq!(out, vec![0x12, 0xFF]);

        // 4-bit raw values are not scaled.
        let raw = [0x12, 0x34];
        let out = unpack_samples(&raw, 4, 1, 1, 4, true).unwrap();
        assert_eq!(out, vec![1, 2, 3, 4]);

        // Short rows and zero bit depth are rejected.
        assert!(unpack_samples(&[0xAB, 0xC1], 2, 1, 1, 12, false).is_none());
        assert!(unpack_samples(&[0x00], 1, 1, 1, 0, false).is_none());
    }
}
