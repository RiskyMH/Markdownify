//! .srt / .vtt subtitles → readable timestamped transcript lines.

use std::path::Path;

use super::read_text_lossy;

pub fn convert_subtitles(path: &Path) -> Result<String, String> {
    let text = read_text_lossy(path)?;
    Ok(subtitles_to_markdown(&text))
}

pub fn subtitles_to_markdown(text: &str) -> String {
    let normalized = text.replace("\r\n", "\n");
    let mut out = String::from("# Subtitles\n");
    let mut count = 0usize;
    // Compiled once: the loop below runs per subtitle line.
    let strip = regex::Regex::new(r"<[^>]+>").unwrap();
    for block in normalized.split("\n\n") {
        let mut timing: Option<String> = None;
        let mut body: Vec<String> = Vec::new();
        for line in block.lines() {
            let line = line.trim();
            if line.is_empty() || line == "WEBVTT" || line.starts_with("NOTE") {
                continue;
            }
            if line.contains("-->") {
                // "00:01:02,500 --> 00:01:04,000" -> "00:01:02"
                let start = line.split("-->").next().unwrap_or("").trim();
                timing = Some(start.split(['.', ',']).next().unwrap_or(start).to_string());
                continue;
            }
            // SRT sequence numbers are bare integers on their own line.
            if timing.is_none() && line.chars().all(|c| c.is_ascii_digit()) {
                continue;
            }
            // Strip inline VTT/SRT markup (<i>, <b>, <v Speaker>...)
            body.push(strip.replace_all(line, "").trim().to_string());
        }
        let joined = body.join(" ");
        let joined = joined.split_whitespace().collect::<Vec<_>>().join(" ");
        if joined.is_empty() {
            continue;
        }
        count += 1;
        match &timing {
            Some(ts) => out.push_str(&format!("- [{ts}] {joined}\n")),
            None => out.push_str(&format!("- {joined}\n")),
        }
    }
    if count == 0 {
        // Not really subtitles: treat as plain text transcript.
        return format!("{}\n", text.trim());
    }
    out
}

pub fn convert_ass(path: &Path) -> Result<String, String> {
    let text = read_text_lossy(path)?;
    Ok(ass_to_markdown(&text))
}

/// ASS/SSA dialogue lines -> timestamped transcript. Text is the
/// 10th comma-separated field (may itself contain commas); override
/// tags in {braces} and \N line breaks are flattened.
pub fn ass_to_markdown(text: &str) -> String {
    let mut out = String::from("# Subtitles\n");
    let mut count = 0usize;
    for line in text.lines() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix("Dialogue:") else {
            continue;
        };
        let fields: Vec<&str> = rest.splitn(10, ',').collect();
        if fields.len() < 10 {
            continue;
        }
        let start = fields[1].trim();
        let clock = start.split('.').next().unwrap_or(start);
        let mut body = fields[9].replace("\\N", " ").replace("\\n", " ");
        while let Some(open) = body.find('{') {
            match body[open..].find('}') {
                Some(end) => body.replace_range(open..=open + end, ""),
                None => break,
            }
        }
        let body = body.split_whitespace().collect::<Vec<_>>().join(" ");
        if body.is_empty() {
            continue;
        }
        count += 1;
        out.push_str(&format!("- [{clock}] {body}\n"));
    }
    if count == 0 {
        return format!("{}\n", text.trim());
    }
    out
}
