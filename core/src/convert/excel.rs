//! .xlsx → Markdown tables (one per sheet).
//! Binary .xls is deliberately unsupported (it needs a BIFF parser);
//! save as .xlsx in any spreadsheet app and it converts.

use std::collections::HashMap;
use std::path::Path;

use super::{xml_unescape_text, ConversionResult};

fn read_entry(archive: &mut zip::ZipArchive<std::fs::File>, name: &str) -> Option<String> {
    let mut f = archive.by_name(name).ok()?;
    super::zip_read_string(&mut f)
}

fn attr(tag_attrs: &str, name: &str) -> Option<String> {
    super::attr_value(tag_attrs, name)
}

fn col_index(cell_ref: &str) -> usize {
    let mut idx: i64 = 0;
    for c in cell_ref.chars().take_while(|c| c.is_ascii_alphabetic()) {
        idx = idx * 26 + (c.to_ascii_uppercase() as i64 - 'A' as i64 + 1);
    }
    (idx - 1).max(0) as usize
}

pub fn convert_xlsx(path: &Path, asset_prefix: &str) -> Result<ConversionResult, String> {
    let file =
        std::fs::File::open(path).map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| format!("Invalid xlsx (zip): {e}"))?;

    // Shared strings
    let mut shared: Vec<String> = Vec::new();
    if let Some(ss_xml) = read_entry(&mut archive, "xl/sharedStrings.xml") {
        let si_re = regex::Regex::new(r"(?s)<si>(.*?)</si>").unwrap();
        let t_re = regex::Regex::new(r"(?s)<t[^>]*>(.*?)</t>").unwrap();
        for si in si_re.find_iter(&ss_xml) {
            let text: String = t_re
                .captures_iter(si.as_str())
                .map(|c| xml_unescape_text(&c[1]))
                .collect::<Vec<_>>()
                .join("");
            shared.push(text);
        }
    }

    // Workbook: sheet names + rIds, rels: rId -> worksheet path
    let workbook = read_entry(&mut archive, "xl/workbook.xml")
        .ok_or("Invalid xlsx: missing xl/workbook.xml")?;
    let rels_xml = read_entry(&mut archive, "xl/_rels/workbook.xml.rels").unwrap_or_default();
    let mut rels: HashMap<String, String> = HashMap::new();
    let rel_re = regex::Regex::new(r#"<Relationship\b([^>]*)/>"#).unwrap();
    for cap in rel_re.captures_iter(&rels_xml) {
        if let (Some(id), Some(target)) = (attr(&cap[1], "Id"), attr(&cap[1], "Target")) {
            let target = target.trim_start_matches('/');
            let full = if target.starts_with("xl/") {
                target.to_string()
            } else {
                format!("xl/{target}")
            };
            rels.insert(id, full);
        }
    }

    let sheet_re = regex::Regex::new(r"(?s)<sheet\b([^>]*)/>").unwrap();
    let mut sheets: Vec<(String, String)> = Vec::new();
    for cap in sheet_re.captures_iter(&workbook) {
        let name = attr(&cap[1], "name").unwrap_or_else(|| "Sheet".to_string());
        if let Some(rid) = attr(&cap[1], "r:id").or_else(|| attr(&cap[1], "id")) {
            if let Some(target) = rels.get(&rid) {
                sheets.push((name, target.clone()));
            }
        }
    }
    if sheets.is_empty() {
        return Err("Invalid xlsx: no sheets found".to_string());
    }

    let mut markdown = String::new();
    let mut assets = super::AssetCollector::new();
    for (sheet_name, target) in &sheets {
        let Some(sheet_xml) = read_entry(&mut archive, target) else {
            continue;
        };
        let grid = sheet_to_grid(&sheet_xml, &shared);
        markdown.push_str(&format!("\n## {sheet_name}\n\n"));
        markdown.push_str(&grid_to_markdown_table(&grid));
        markdown.push('\n');
    }

    // Embedded images (xl/media/*) become assets, referenced from an
    // appendix (drawing→cell anchoring is not reconstructed).
    let names: Vec<String> = super::zip_entry_names(&archive)?;
    for entry in names.iter().filter(|n| n.starts_with("xl/media/")) {
        let Ok(mut f) = archive.by_name(entry) else {
            continue;
        };
        let asset_name = entry.trim_start_matches("xl/").to_string();
        let before = assets.len();
        assets.push_zip_entry(asset_name.clone(), &mut f);
        // Reference only media the collector actually kept.
        if assets.len() != before {
            markdown.push_str(&format!("\n![{asset_name}]({asset_prefix}/{asset_name})\n"));
        }
    }

    Ok(ConversionResult {
        markdown: markdown.trim().to_string() + "\n" + &assets.notes_markdown(),
        assets: assets.into_assets(),
    })
}

fn sheet_to_grid(sheet_xml: &str, shared: &[String]) -> Vec<Vec<String>> {
    let row_re = regex::Regex::new(r"(?s)<row\b[^>]*>(.*?)</row>|<row\b[^>]*/>").unwrap();
    let cell_re = regex::Regex::new(r"(?s)<c\b([^>]*)>(.*?)</c>").unwrap();
    let v_re = regex::Regex::new(r"(?s)<v>(.*?)</v>").unwrap();
    let t_re = regex::Regex::new(r"(?s)<t[^>]*>(.*?)</t>").unwrap();

    let mut grid: Vec<Vec<String>> = Vec::new();
    for row_match in row_re.find_iter(sheet_xml) {
        let row_xml = row_match.as_str();
        let mut row: Vec<String> = Vec::new();
        for cap in cell_re.captures_iter(row_xml) {
            let attrs = &cap[1];
            let inner = &cap[2];
            let cell_ref = attr(attrs, "r").unwrap_or_default();
            let col = if cell_ref.is_empty() {
                row.len()
            } else {
                col_index(&cell_ref)
            };
            let ctype = attr(attrs, "t").unwrap_or_default();
            let value = match ctype.as_str() {
                "s" => v_re
                    .captures(inner)
                    .and_then(|c| c[1].trim().parse::<usize>().ok())
                    .and_then(|i| shared.get(i).cloned())
                    .unwrap_or_default(),
                "inlineStr" => t_re
                    .captures_iter(inner)
                    .map(|c| xml_unescape_text(&c[1]))
                    .collect::<Vec<_>>()
                    .join(""),
                "str" => v_re
                    .captures(inner)
                    .map(|c| xml_unescape_text(&c[1]))
                    .unwrap_or_default(),
                _ => v_re
                    .captures(inner)
                    .map(|c| xml_unescape_text(&c[1]))
                    .unwrap_or_default(),
            };
            while row.len() <= col {
                row.push(String::new());
            }
            row[col] = value.replace('\n', " ");
        }
        // Trim trailing empty cells, skip blank rows.
        while row.last().is_some_and(|c| c.is_empty()) {
            row.pop();
        }
        if !row.is_empty() {
            grid.push(row);
        }
    }
    grid
}

pub fn grid_to_markdown_table(grid: &[Vec<String>]) -> String {
    if grid.is_empty() {
        return String::new();
    }
    let width = grid.iter().map(|r| r.len()).max().unwrap_or(0);
    if width == 0 {
        return String::new();
    }
    let cell = |row: &[String], i: usize| -> String {
        row.get(i)
            .map(|c| c.replace('|', "\\|"))
            .unwrap_or_default()
    };
    let mut lines = vec![
        format!(
            "| {} |",
            (0..width)
                .map(|i| cell(&grid[0], i))
                .collect::<Vec<_>>()
                .join(" | ")
        ),
        format!("| {} |", vec!["---"; width].join(" | ")),
    ];
    for row in &grid[1..] {
        lines.push(format!(
            "| {} |",
            (0..width)
                .map(|i| cell(row, i))
                .collect::<Vec<_>>()
                .join(" | ")
        ));
    }
    lines.join("\n")
}
