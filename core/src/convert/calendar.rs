//! .ics (iCalendar) and .vcf (vCard) → Markdown.

use std::path::Path;

use super::read_text_lossy;

fn unfold(text: &str) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for raw in text.lines() {
        let line = raw.trim_end_matches('\r');
        if (line.starts_with(' ') || line.starts_with('\t')) && !lines.is_empty() {
            if let Some(last) = lines.last_mut() {
                last.push_str(line.trim_start());
                continue;
            }
        }
        lines.push(line.to_string());
    }
    lines
}

fn prop(block: &[String], name: &str) -> Option<String> {
    block.iter().find_map(|l| {
        let (key, value) = l.split_once(':')?;
        // Strip parameters: DTSTART;TZID=...:value
        let key = key.split(';').next().unwrap_or(key);
        (key.eq_ignore_ascii_case(name)).then(|| value.replace("\\n", "\n").replace("\\,", ","))
    })
}

pub fn convert_ics(path: &Path) -> Result<String, String> {
    let text = read_text_lossy(path)?;
    let lines = unfold(&text);
    let mut out = String::from("# Calendar\n");
    let mut in_event = false;
    let mut block: Vec<String> = Vec::new();
    let mut count = 0;
    for line in &lines {
        match line.as_str() {
            "BEGIN:VEVENT" => {
                in_event = true;
                block.clear();
            }
            "END:VEVENT" => {
                if in_event {
                    count += 1;
                    let title = prop(&block, "SUMMARY").unwrap_or_else(|| "(untitled)".into());
                    out.push_str(&format!("\n## {title}\n"));
                    if let Some(when) = prop(&block, "DTSTART") {
                        out.push_str(&format!("- **When:** {when}\n"));
                    }
                    if let Some(until) = prop(&block, "DTEND") {
                        out.push_str(&format!("- **Until:** {until}\n"));
                    }
                    if let Some(where_) = prop(&block, "LOCATION") {
                        out.push_str(&format!("- **Where:** {where_}\n"));
                    }
                    if let Some(desc) = prop(&block, "DESCRIPTION") {
                        out.push_str(&format!("\n{}\n", desc.trim()));
                    }
                }
                in_event = false;
            }
            _ => {
                if in_event {
                    block.push(line.clone());
                }
            }
        }
    }
    if count == 0 {
        return Err("No VEVENT entries found in .ics".to_string());
    }
    Ok(out.trim().to_string() + "\n")
}

pub fn convert_vcf(path: &Path) -> Result<String, String> {
    let text = read_text_lossy(path)?;
    let lines = unfold(&text);
    let mut out = String::new();
    let mut block: Vec<String> = Vec::new();
    let mut in_card = false;
    let mut count = 0;
    for line in &lines {
        match line.as_str() {
            "BEGIN:VCARD" => {
                in_card = true;
                block.clear();
            }
            "END:VCARD" => {
                if in_card {
                    count += 1;
                    let name = prop(&block, "FN")
                        .or_else(|| prop(&block, "N").map(|n| n.replace(';', " ")))
                        .unwrap_or_else(|| "(unnamed)".into());
                    out.push_str(&format!("# {}\n", name.trim()));
                    if let Some(org) = prop(&block, "ORG") {
                        out.push_str(&format!("- **Organization:** {}\n", org.replace(';', " ")));
                    }
                    for label in ["TEL", "EMAIL", "URL"] {
                        for l in block.iter() {
                            let (key, value) = l.split_once(':').unwrap_or(("", ""));
                            if key
                                .split(';')
                                .next()
                                .unwrap_or(key)
                                .eq_ignore_ascii_case(label)
                            {
                                out.push_str(&format!("- **{label}:** {value}\n"));
                            }
                        }
                    }
                    out.push('\n');
                }
                in_card = false;
            }
            _ => {
                if in_card {
                    block.push(line.clone());
                }
            }
        }
    }
    if count == 0 {
        return Err("No VCARD entries found in .vcf".to_string());
    }
    Ok(out.trim().to_string() + "\n")
}
