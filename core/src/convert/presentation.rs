//! .pptx → Markdown: slide text in order, embedded media as assets.

use std::collections::HashMap;
use std::path::Path;

use super::{xml_unescape_text, AssetCollector, ConversionResult};

fn read_entry(archive: &mut zip::ZipArchive<std::fs::File>, name: &str) -> Option<String> {
    let mut f = archive.by_name(name).ok()?;
    super::zip_read_string(&mut f)
}

pub fn convert_pptx(path: &Path, asset_prefix: &str) -> Result<ConversionResult, String> {
    let file =
        std::fs::File::open(path).map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| format!("Invalid pptx (zip): {e}"))?;

    // Media entry NAMES first (no bytes yet): slide text is the main
    // extraction and happens before any media bytes are read.
    let mut media_by_target: HashMap<String, String> = HashMap::new();
    let names: Vec<String> = super::zip_entry_names(&archive)?;
    for entry in names.iter().filter(|n| n.starts_with("ppt/media/")) {
        media_by_target.insert(entry.clone(), entry.trim_start_matches("ppt/").to_string());
    }

    // Slide order from filenames slide1..slideN (presentation.xml order
    // reconstruction via rels is out of scope; numeric order matches
    // PowerPoint output in practice).
    let mut slide_names: Vec<(usize, String)> = names
        .iter()
        .filter_map(|n| {
            let rest = n.strip_prefix("ppt/slides/slide")?;
            let num: usize = rest.strip_suffix(".xml")?.parse().ok()?;
            Some((num, n.clone()))
        })
        .collect();
    slide_names.sort();
    if slide_names.is_empty() {
        return Err("Invalid pptx: no slides found".to_string());
    }

    let para_re = regex::Regex::new(r"(?s)<a:p>(.*?)</a:p>").unwrap();
    let t_re = regex::Regex::new(r"(?s)<a:t>(.*?)</a:t>").unwrap();
    let blip_re = regex::Regex::new(r#"<a:blip[^>]*r:embed="([^"]+)""#).unwrap();
    let rel_re = regex::Regex::new(r#"<Relationship\b([^>]*)/>"#).unwrap();

    let mut markdown = String::new();
    for (num, slide_name) in &slide_names {
        let Some(xml) = read_entry(&mut archive, slide_name) else {
            continue;
        };
        // Per-slide rels: rId -> ../media/imageN.ext
        let rels_name = format!("ppt/slides/_rels/slide{num}.xml.rels");
        let rels_xml = read_entry(&mut archive, &rels_name).unwrap_or_default();
        let mut rels: HashMap<String, String> = HashMap::new();
        for cap in rel_re.captures_iter(&rels_xml) {
            if let (Some(id), Some(target)) = (
                super::attr_value(&cap[1], "Id"),
                super::attr_value(&cap[1], "Target"),
            ) {
                let normalized = target.trim_start_matches("../").trim_start_matches("./");
                rels.insert(id, format!("ppt/{normalized}"));
            }
        }

        markdown.push_str(&format!("# Slide {num}\n\n"));
        for para in para_re.find_iter(&xml) {
            let line: String = t_re
                .captures_iter(para.as_str())
                .map(|c| xml_unescape_text(&c[1]))
                .collect::<Vec<_>>()
                .join("");
            let line = line.trim();
            if !line.is_empty() {
                markdown.push_str(line);
                markdown.push_str("\n\n");
            }
        }
        for cap in blip_re.captures_iter(&xml) {
            if let Some(target) = rels.get(&cap[1]) {
                if let Some(asset_name) = media_by_target.get(target) {
                    markdown.push_str(&format!("![{asset_name}]({asset_prefix}/{asset_name})\n\n"));
                }
            }
        }
    }

    // Media bytes are read only after every slide's text is done,
    // under the per-entry / per-document size caps.
    let mut assets = AssetCollector::new();
    for entry in names.iter().filter(|n| n.starts_with("ppt/media/")) {
        let Ok(mut f) = archive.by_name(entry) else {
            continue;
        };
        assets.push_zip_entry(entry.trim_start_matches("ppt/").to_string(), &mut f);
    }

    Ok(ConversionResult {
        markdown: markdown.trim().to_string() + "\n" + &assets.notes_markdown(),
        assets: assets.into_assets(),
    })
}
