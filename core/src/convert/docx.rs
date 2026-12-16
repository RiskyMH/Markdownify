use super::{xml_unescape_text, AssetCollector, ConversionResult};
use std::collections::HashMap;
use std::path::Path;

fn read_entry(archive: &mut zip::ZipArchive<std::fs::File>, name: &str) -> Option<String> {
    let mut f = archive.by_name(name).ok()?;
    super::zip_read_string(&mut f)
}

/// DOCX → Markdown with embedded images extracted as assets and referenced
/// inline (`![..]({asset_prefix}/media/image1.png)` where the picture sits).
/// Tables are lifted out and rendered as Markdown tables.
pub fn convert_docx(path: &Path, asset_prefix: &str) -> Result<ConversionResult, String> {
    // Stream from the file instead of copying the whole archive into RAM.
    let file =
        std::fs::File::open(path).map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| format!("Invalid docx (zip): {e}"))?;
    let xml = read_entry(&mut archive, "word/document.xml")
        .ok_or("Invalid docx: missing word/document.xml".to_string())?;

    // rId -> media/... via word/_rels/document.xml.rels
    let rels_xml = read_entry(&mut archive, "word/_rels/document.xml.rels").unwrap_or_default();
    let mut rels: HashMap<String, String> = HashMap::new();
    let rel_re = regex::Regex::new(r#"<Relationship\b([^>]*)/>"#).unwrap();
    for cap in rel_re.captures_iter(&rels_xml) {
        if let (Some(id), Some(target)) = (
            super::attr_value(&cap[1], "Id"),
            super::attr_value(&cap[1], "Target"),
        ) {
            let target = target.trim_start_matches('/').trim_start_matches("word/");
            rels.insert(id, target.to_string());
        }
    }

    let markdown = docx_xml_to_markdown_with_images(&xml, &rels, asset_prefix);

    // Media bytes after the document text (size-capped).
    let mut assets = AssetCollector::new();
    let names: Vec<String> = super::zip_entry_names(&archive)?;
    for entry in names.iter().filter(|n| n.starts_with("word/media/")) {
        let Ok(mut f) = archive.by_name(entry) else {
            continue;
        };
        assets.push_zip_entry(entry.trim_start_matches("word/").to_string(), &mut f);
    }

    Ok(ConversionResult {
        markdown: format!("{markdown}{}", assets.notes_markdown()),
        assets: assets.into_assets(),
    })
}

pub fn docx_xml_to_markdown(xml: &str) -> String {
    docx_xml_to_markdown_with_images(xml, &HashMap::new(), "assets")
}

fn docx_xml_to_markdown_with_images(
    xml: &str,
    rels: &HashMap<String, String>,
    asset_prefix: &str,
) -> String {
    // Walk the document in order, alternating loose paragraphs and tables
    // (tbl blocks are lifted out first so their cell paragraphs are not
    // emitted as loose lines).
    let tbl_re = regex::Regex::new(r"(?s)<w:tbl>.*?</w:tbl>|<w:tbl[\s>].*?</w:tbl>").unwrap();
    let mut out: Vec<String> = Vec::new();
    let mut cursor = 0usize;
    for m in tbl_re.find_iter(xml) {
        push_paragraph_lines(&xml[cursor..m.start()], rels, asset_prefix, &mut out);
        let grid = tbl_to_grid(m.as_str());
        if !grid.is_empty() {
            out.push(super::excel::grid_to_markdown_table(&grid));
            out.push(String::new());
        }
        cursor = m.end();
    }
    push_paragraph_lines(&xml[cursor..], rels, asset_prefix, &mut out);
    out.join("\n").trim().to_string() + "\n"
}

fn tbl_to_grid(tbl_xml: &str) -> Vec<Vec<String>> {
    let row_re = regex::Regex::new(r"(?s)<w:tr[\s>].*?</w:tr>|<w:tr>.*?</w:tr>").unwrap();
    let cell_re = regex::Regex::new(r"(?s)<w:tc>.*?</w:tc>|<w:tc[\s>].*?</w:tc>").unwrap();
    // `\s` or `>` right after `w:t` — plain `<w:t[^>]*>` also matches `<w:tc>`.
    let text_re = regex::Regex::new(r"(?s)<w:t(?:\s[^>]*)?>(.*?)</w:t>").unwrap();
    let mut grid: Vec<Vec<String>> = Vec::new();
    for row in row_re.find_iter(tbl_xml) {
        let mut cells: Vec<String> = Vec::new();
        for cell in cell_re.find_iter(row.as_str()) {
            let text: String = text_re
                .captures_iter(cell.as_str())
                .map(|c| xml_unescape_text(&c[1]))
                .collect::<Vec<_>>()
                .join(" ");
            cells.push(text.split_whitespace().collect::<Vec<_>>().join(" "));
        }
        if cells.iter().any(|c| !c.is_empty()) {
            grid.push(cells);
        }
    }
    grid
}

fn push_paragraph_lines(
    xml: &str,
    rels: &HashMap<String, String>,
    asset_prefix: &str,
    out: &mut Vec<String>,
) {
    let para_re = regex::Regex::new(r"(?s)<w:p[\s>].*?</w:p>").unwrap();
    let style_re = regex::Regex::new(r#"<w:pStyle[^>]*w:val="([^"]+)""#).unwrap();
    let run_re = regex::Regex::new(r"(?s)<w:r[\s>].*?</w:r>").unwrap();
    let text_re = regex::Regex::new(r"(?s)<w:t[^>]*>(.*?)</w:t>").unwrap();
    let bold_re = regex::Regex::new(r"<w:b[/\s>]").unwrap();
    let italic_re = regex::Regex::new(r"<w:i[/\s>]").unwrap();
    let blip_re = regex::Regex::new(r#"<a:blip[^>]*r:embed="([^"]+)""#).unwrap();

    for para in para_re.find_iter(xml) {
        let p = para.as_str();
        let style = style_re
            .captures(p)
            .map(|c| c[1].to_string())
            .unwrap_or_default();
        let is_list = p.contains("<w:numPr");
        let mut line = String::new();
        for run in run_re.find_iter(p) {
            let r = run.as_str();
            let bold = bold_re.is_match(r);
            let italic = italic_re.is_match(r);
            for cap in text_re.captures_iter(r) {
                let piece = xml_unescape_text(&cap[1]);
                if piece.is_empty() {
                    continue;
                }
                match (bold, italic) {
                    (true, true) => line.push_str(&format!("***{piece}***")),
                    (true, false) => line.push_str(&format!("**{piece}**")),
                    (false, true) => line.push_str(&format!("*{piece}*")),
                    (false, false) => line.push_str(&piece),
                }
            }
            // Embedded picture in this run -> inline asset reference.
            if let Some(cap) = blip_re.captures(r) {
                if let Some(target) = rels.get(&cap[1]) {
                    if !line.is_empty() && !line.ends_with(' ') && !line.ends_with('\n') {
                        line.push(' ');
                    }
                    line.push_str(&format!("![{target}]({asset_prefix}/{target})"));
                }
            }
            if r.contains("<w:tab") {
                line.push('\t');
            }
            if r.contains("<w:br") {
                line.push(' ');
            }
        }
        let line = line.trim_end().to_string();
        let heading = heading_level(&style);
        if line.is_empty() {
            continue;
        }
        if heading > 0 {
            out.push(format!("{} {}", "#".repeat(heading), line));
        } else if is_list {
            out.push(format!("- {line}"));
        } else {
            out.push(line);
        }
        out.push(String::new());
    }
}

fn heading_level(style: &str) -> usize {
    let lower = style.to_ascii_lowercase();
    if lower == "title" {
        return 1;
    }
    for level in 1..=6 {
        if lower.contains(&format!("heading{level}")) {
            return level;
        }
    }
    0
}
