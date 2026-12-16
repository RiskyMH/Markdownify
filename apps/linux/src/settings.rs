use std::collections::HashMap;
use std::path::PathBuf;

// ---------------------------------------------------------------- Settings

#[derive(Clone)]
pub(crate) struct Settings {
    pub(crate) pdf_engine: String,
    pub(crate) video_engine: String,
    pub(crate) detect_mode: String,
    pub(crate) reflow_by_default: bool,
    pub(crate) enrich_pdf: bool,
    pub(crate) enrich_office: bool,
    pub(crate) enrich_pdfmeta: bool,
    pub(crate) enrich_media: bool,
    pub(crate) cat_document: bool,
    pub(crate) cat_image: bool,
    pub(crate) cat_audio: bool,
    pub(crate) cat_archive: bool,
    pub(crate) cat_text: bool,
    pub(crate) cat_data: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            pdf_engine: "text".into(),
            video_engine: "captions".into(),
            detect_mode: "auto".into(),
            reflow_by_default: false,
            enrich_pdf: true,
            enrich_office: true,
            enrich_pdfmeta: true,
            enrich_media: true,
            cat_document: true,
            cat_image: true,
            cat_audio: true,
            cat_archive: true,
            cat_text: true,
            cat_data: true,
        }
    }
}

pub(crate) fn settings_path() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("markdownify").join("settings.ini")
}

pub(crate) fn parse_bool(v: &str) -> bool {
    matches!(v.trim(), "true" | "1" | "yes")
}

pub(crate) fn load_settings() -> Settings {
    let mut s = Settings::default();
    let Ok(text) = std::fs::read_to_string(settings_path()) else {
        return s;
    };
    let mut map: HashMap<String, String> = HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty()
            || line.starts_with('#')
            || line.starts_with(';')
            || line.starts_with('[')
        {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            map.insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    let get = |k: &str| map.get(k).cloned();
    if let Some(v) = get("pdfEngine") {
        s.pdf_engine = v;
    }
    if let Some(v) = get("videoEngine") {
        s.video_engine = v;
    }
    if let Some(v) = get("detectMode") {
        s.detect_mode = v;
    }
    if let Some(v) = get("reflowByDefault") {
        s.reflow_by_default = parse_bool(&v);
    }
    if let Some(v) = get("enrichPDF") {
        s.enrich_pdf = parse_bool(&v);
    }
    if let Some(v) = get("enrichOffice") {
        s.enrich_office = parse_bool(&v);
    }
    if let Some(v) = get("enrichPDFMeta") {
        s.enrich_pdfmeta = parse_bool(&v);
    }
    if let Some(v) = get("enrichMedia") {
        s.enrich_media = parse_bool(&v);
    }
    // Category toggles are read from either camelCase or snake_case keys.
    let cat = |s: &mut bool, camel: &str, snake: &str| {
        if let Some(v) = get(camel).or_else(|| get(snake)) {
            *s = parse_bool(&v);
        }
    };
    cat(&mut s.cat_document, "catDocument", "cat_document");
    cat(&mut s.cat_image, "catImage", "cat_image");
    cat(&mut s.cat_audio, "catAudio", "cat_audio");
    cat(&mut s.cat_archive, "catArchive", "cat_archive");
    cat(&mut s.cat_text, "catText", "cat_text");
    cat(&mut s.cat_data, "catData", "cat_data");
    s
}

pub(crate) fn save_settings(s: &Settings) {
    let path = settings_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let b = |v: bool| if v { "true" } else { "false" };
    // Only persist keys load_settings reads back; reflow is
    // heuristic-only, so there is no mode key.
    let text = format!(
        "pdfEngine={}\nvideoEngine={}\ndetectMode={}\nreflowByDefault={}\nenrichPDF={}\nenrichOffice={}\nenrichPDFMeta={}\nenrichMedia={}\ncatDocument={}\ncatImage={}\ncatAudio={}\ncatArchive={}\ncatText={}\ncatData={}\n",
        s.pdf_engine,
        s.video_engine,
        s.detect_mode,
        b(s.reflow_by_default),
        b(s.enrich_pdf),
        b(s.enrich_office),
        b(s.enrich_pdfmeta),
        b(s.enrich_media),
        b(s.cat_document),
        b(s.cat_image),
        b(s.cat_audio),
        b(s.cat_archive),
        b(s.cat_text),
        b(s.cat_data),
    );
    if let Err(e) = std::fs::write(&path, text) {
        eprintln!(
            "markdownify: could not save settings to {}: {e}",
            path.display()
        );
    }
}

pub(crate) fn apply_settings_to_core(s: &Settings) {
    let caps = markdownify_core::engines::capabilities();
    // Fixed Linux engines: system Tesseract OCR, the Rust rich-text
    // parser and the header-preview fallback for unknown files. Only the
    // engines a Linux build can actually switch are read from settings.
    markdownify_core::set_ocr_engine("auto");
    markdownify_core::set_speech_engine("auto");
    markdownify_core::set_parser_engine("richtext", "rust");
    markdownify_core::set_parser_engine("unknown", "preview");
    markdownify_core::set_parser_engine(
        "pdf",
        if caps.has_pdf_renderer {
            &s.pdf_engine
        } else {
            "text"
        },
    );
    markdownify_core::set_parser_engine(
        "video",
        if caps.has_speech {
            &s.video_engine
        } else {
            "captions"
        },
    );
    markdownify_core::set_parser_engine("detect", &s.detect_mode);
    markdownify_core::set_format_enrichment("pdf", s.enrich_pdf);
    markdownify_core::set_format_enrichment("office", s.enrich_office);
    markdownify_core::set_format_enrichment("pdfmeta", s.enrich_pdfmeta);
    markdownify_core::set_format_enrichment("media", s.enrich_media);
    markdownify_core::set_category_enabled("document", s.cat_document);
    markdownify_core::set_category_enabled("image", s.cat_image);
    markdownify_core::set_category_enabled("audio", s.cat_audio);
    markdownify_core::set_category_enabled("archive", s.cat_archive);
    markdownify_core::set_category_enabled("text", s.cat_text);
    markdownify_core::set_category_enabled("data", s.cat_data);
}
