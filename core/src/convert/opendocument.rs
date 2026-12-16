//! OpenDocument (.odt text, .ods spreadsheets, .odp slides) → Markdown.
//! All three are zips with content.xml; structure differs by flavour.

use std::path::Path;

use super::{xml_unescape_text, AssetCollector, ConversionResult};

fn strip_tags(xml: &str) -> String {
    let re = regex::Regex::new(r"(?s)<[^>]+>").unwrap();
    xml_unescape_text(&re.replace_all(xml, " "))
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn convert_od(path: &Path, asset_prefix: &str) -> Result<ConversionResult, String> {
    let file =
        std::fs::File::open(path).map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|e| format!("Invalid OpenDocument (zip): {e}"))?;
    let xml = {
        let mut content_file = archive
            .by_name("content.xml")
            .map_err(|_| "Invalid OpenDocument: missing content.xml".to_string())?;
        super::zip_read_string(&mut content_file)
            .ok_or_else(|| "Invalid OpenDocument: cannot read content.xml".to_string())?
    };

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let markdown = if ext == "ods" {
        spreadsheet(&xml)
    } else {
        document(&xml)
    };

    // Pictures/* embedded images become assets (referenced generically),
    // size-capped like every other embedded media.
    let mut assets = AssetCollector::new();
    let names: Vec<String> = super::zip_entry_names(&archive)?;
    for entry in names.iter().filter(|n| n.starts_with("Pictures/")) {
        let Ok(mut f) = archive.by_name(entry) else {
            continue;
        };
        assets.push_zip_entry(entry.clone(), &mut f);
    }
    let mut out = markdown;
    let notes = assets.notes_markdown();
    let assets = assets.into_assets();
    for asset in &assets {
        out.push_str(&format!(
            "\n![{}]({}/{})\n",
            asset.name, asset_prefix, asset.name
        ));
    }
    out.push_str(&notes);

    Ok(ConversionResult {
        markdown: out.trim().to_string() + "\n",
        assets,
    })
}

fn document(xml: &str) -> String {
    // Sequential scan keeping document order: tables, headings, paragraphs.
    let token_re = regex::Regex::new(
        r#"(?s)(<table:table[\s>].*?</table:table>)|(<text:h\b[^>]*outline-level="([0-9]+)"[^>]*>(.*?)</text:h>)|(<text:p\b[^>]*>(.*?)</text:p>)"#,
    )
    .unwrap();
    let row_re = regex::Regex::new(r"(?s)<table:table-row\b[^>]*>(.*?)</table:table-row>").unwrap();
    let cell_re =
        regex::Regex::new(r"(?s)<table:table-cell\b[^>]*>(.*?)</table:table-cell>").unwrap();

    let mut out = String::new();
    for cap in token_re.captures_iter(xml) {
        if let Some(table) = cap.get(1) {
            let mut grid: Vec<Vec<String>> = Vec::new();
            for row in row_re.captures_iter(table.as_str()) {
                let cells: Vec<String> = cell_re
                    .captures_iter(&row[1])
                    .map(|c| strip_tags(&c[1]))
                    .collect();
                if cells.iter().any(|c| !c.is_empty()) {
                    grid.push(cells);
                }
            }
            if !grid.is_empty() {
                out.push_str(&super::excel::grid_to_markdown_table(&grid));
                out.push_str("\n\n");
            }
        } else if let Some(heading) = cap.get(4) {
            let level: usize = cap[3].parse().unwrap_or(1);
            out.push_str(&format!(
                "{} {}\n\n",
                "#".repeat(level.min(6)),
                strip_tags(heading.as_str())
            ));
        } else if let Some(para) = cap.get(6) {
            let text = strip_tags(para.as_str());
            if !text.is_empty() {
                out.push_str(&text);
                out.push_str("\n\n");
            }
        }
    }
    out
}

fn spreadsheet(xml: &str) -> String {
    let table_re = regex::Regex::new(
        r#"(?s)<table:table\b[^>]*table:name="([^"]+)"[^>]*>(.*?)</table:table>"#,
    )
    .unwrap();
    let row_re = regex::Regex::new(r"(?s)<table:table-row\b[^>]*>(.*?)</table:table-row>").unwrap();
    let cell_re =
        regex::Regex::new(r"(?s)<table:table-cell\b([^>]*)>(.*?)</table:table-cell>").unwrap();
    let rep_re = regex::Regex::new(r#"table:number-columns-repeated="(\d+)""#).unwrap();

    let mut out = String::new();
    for table in table_re.captures_iter(xml) {
        out.push_str(&format!("\n## {}\n\n", xml_unescape_text(&table[1])));
        let mut grid: Vec<Vec<String>> = Vec::new();
        for row in row_re.captures_iter(&table[2]) {
            let mut cells: Vec<String> = Vec::new();
            for cell in cell_re.captures_iter(&row[1]) {
                let text = strip_tags(&cell[2]);
                let repeated: usize = rep_re
                    .captures(&cell[1])
                    .map(|c| c[1].parse().unwrap_or(1))
                    .unwrap_or(1)
                    .min(100);
                for _ in 0..repeated {
                    cells.push(text.clone());
                }
            }
            while cells.last().is_some_and(|c| c.is_empty()) {
                cells.pop();
            }
            if !cells.is_empty() {
                grid.push(cells);
            }
        }
        out.push_str(&super::excel::grid_to_markdown_table(&grid));
        out.push('\n');
    }
    out
}

/// Flat ODF (.fodt/.fods/.fodp): the content.xml is the file itself.
pub fn convert_od_flat(path: &Path, _asset_prefix: &str) -> Result<ConversionResult, String> {
    let xml = super::read_text_lossy(path)?;
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let markdown = if ext == "fods" {
        spreadsheet(&xml)
    } else {
        document(&xml)
    };
    if markdown.trim().is_empty() {
        return Err("No readable content found in flat OpenDocument file".to_string());
    }
    Ok(ConversionResult {
        markdown: markdown.trim().to_string() + "\n",
        assets: Vec::new(),
    })
}
