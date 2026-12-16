//! .rtf → Markdown (subset parser).
//!
//! Handles the common authoring subset: paragraphs, bold/italic runs,
//! \'xx byte escapes, \uN unicode (with \ucN fallback skipping),
//! \tab/\line, and embedded \pngblip/\jpegblip pictures (extracted as
//! assets). Skips destination groups that never render as body text
//! (fonttbl, colortbl, stylesheet, info, ...). Complex RTF (fields,
//! tables) degrades to readable paragraphs rather than failing.

use super::{Asset, ConversionResult};
use std::path::Path;

#[derive(Clone, Copy, Default)]
struct State {
    bold: bool,
    italic: bool,
    skip: bool,
}

const SKIP_DESTINATIONS: &[&str] = &[
    "fonttbl",
    "colortbl",
    "stylesheet",
    "info",
    "header",
    "footer",
    "headerf",
    "footerf",
    "footnote",
    "annotation",
    "generator",
    "themedata",
    "colorschememapping",
    "latentstyles",
    "listtable",
    "listoverridetable",
    "rsidtbl",
    "datafield",
    "xmlnstbl",
    "datastore",
];

pub fn convert_rtf(path: &Path, asset_prefix: &str) -> Result<ConversionResult, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
    Ok(rtf_to_markdown(&bytes, asset_prefix))
}

struct Pict {
    kind: Option<&'static str>,
    hex: String,
}

impl Pict {
    fn finish(self) -> Option<Asset> {
        let kind = self.kind?;
        if self.hex.len() < 16 {
            return None;
        }
        let mut data = Vec::with_capacity(self.hex.len() / 2);
        let b = self.hex.as_bytes();
        let mut i = 0;
        while i + 1 < b.len() {
            let hi = (b[i] as char).to_digit(16)?;
            let lo = (b[i + 1] as char).to_digit(16)?;
            data.push((hi * 16 + lo) as u8);
            i += 2;
        }
        Some(Asset {
            name: format!("image.{kind}"),
            data,
        })
    }
}

pub fn rtf_to_markdown(bytes: &[u8], asset_prefix: &str) -> ConversionResult {
    let text = String::from_utf8_lossy(bytes);
    let chars: Vec<char> = text.chars().collect();

    let mut out = String::new();
    let mut assets: Vec<Asset> = Vec::new();
    let mut stack: Vec<State> = vec![State::default()];
    let mut run = String::new();
    let mut pict: Option<Pict> = None;
    let mut uc_skip: usize = 0;

    let flush = |run: &mut String, state: State, out: &mut String| {
        if run.is_empty() {
            return;
        }
        let piece = std::mem::take(run);
        match (state.bold, state.italic) {
            (true, true) => out.push_str(&format!("***{piece}***")),
            (true, false) => out.push_str(&format!("**{piece}**")),
            (false, true) => out.push_str(&format!("*{piece}*")),
            (false, false) => out.push_str(&piece),
        }
    };

    let cur = |stack: &Vec<State>| *stack.last().unwrap_or(&State::default());
    let skipping = |stack: &Vec<State>| stack.iter().any(|s| s.skip);

    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];

        // Inside a pict group: collect hex, watch for blip kind words.
        if pict.is_some() {
            if c == '\\' {
                if let Some((word, _, next)) = parse_control(&chars, i) {
                    if let Some(p) = &mut pict {
                        if word == "pngblip" {
                            p.kind = Some("png");
                        } else if word == "jpegblip" {
                            p.kind = Some("jpg");
                        }
                    }
                    i = next;
                    continue;
                }
                i += 1;
                continue;
            }
            if c == '}' {
                let done = pict.take().unwrap();
                flush(&mut run, cur(&stack), &mut out);
                if let Some(asset) = done.finish() {
                    let name = asset.name.clone();
                    out.push_str(&format!("\n![{name}]({asset_prefix}/{name})\n"));
                    assets.push(asset);
                }
                if stack.len() > 1 {
                    stack.pop();
                }
                i += 1;
                continue;
            }
            if c.is_ascii_hexdigit() {
                pict.as_mut().unwrap().hex.push(c);
            }
            i += 1;
            continue;
        }

        match c {
            '{' => {
                flush(&mut run, cur(&stack), &mut out);
                stack.push(cur(&stack));
                i += 1;
            }
            '}' => {
                flush(&mut run, cur(&stack), &mut out);
                if stack.len() > 1 {
                    stack.pop();
                }
                i += 1;
            }
            '\\' => match parse_control(&chars, i) {
                Some((word, param, next)) => {
                    flush(&mut run, cur(&stack), &mut out);
                    match word.as_str() {
                        "pict" => {
                            stack.last_mut().unwrap().skip = true;
                            pict = Some(Pict {
                                kind: None,
                                hex: String::new(),
                            });
                        }
                        w if SKIP_DESTINATIONS.contains(&w) => {
                            stack.last_mut().unwrap().skip = true;
                        }
                        "par" => {
                            if !skipping(&stack) {
                                out.push_str("\n\n");
                            }
                        }
                        "pard" => {
                            if !skipping(&stack) {
                                out.push_str("\n\n");
                            }
                            let s = stack.last_mut().unwrap();
                            s.bold = false;
                            s.italic = false;
                        }
                        "line" => {
                            if !skipping(&stack) {
                                run.push('\n');
                            }
                        }
                        "tab" => {
                            if !skipping(&stack) {
                                run.push('\t');
                            }
                        }
                        "b" => stack.last_mut().unwrap().bold = param != Some(0),
                        "i" => stack.last_mut().unwrap().italic = param != Some(0),
                        "uc" => uc_skip = param.unwrap_or(1).max(0) as usize,
                        "u" if !skipping(&stack) => {
                            if let Some(n) = param {
                                let code = if n < 0 { n + 65536 } else { n };
                                if let Some(ch) = char::from_u32(code as u32) {
                                    // Style runs flushed before control;
                                    // emit styled via run buffer.
                                    run.push(ch);
                                    flush(&mut run, cur(&stack), &mut out);
                                }
                            }
                        }
                        _ => {}
                    }
                    i = next;
                    // Skip \ucN fallback char units (each may be \', word-less).
                    let mut skipped = 0;
                    while skipped < uc_skip && i < chars.len() {
                        if chars[i] == '\\' {
                            i += 2; // \'xx fallback is 4 chars; approximate by 2 steps below
                            if i < chars.len() && chars[i - 1] == '\'' {
                                i += 2;
                            }
                            skipped += 1;
                        } else {
                            i += 1;
                            skipped += 1;
                        }
                    }
                    uc_skip = 0;
                }
                None => {
                    if i + 1 >= chars.len() {
                        break;
                    }
                    let n = chars[i + 1];
                    match n {
                        '\'' => {
                            let hex: String = chars.iter().skip(i + 2).take(2).collect();
                            if let Ok(b) = u8::from_str_radix(&hex, 16) {
                                if !skipping(&stack) {
                                    run.push(b as char); // latin1 approx of cp1252
                                }
                            }
                            i += 4;
                        }
                        '\\' | '{' | '}' => {
                            if !skipping(&stack) {
                                run.push(n);
                            }
                            i += 2;
                        }
                        '~' => {
                            if !skipping(&stack) {
                                run.push('\u{00A0}');
                            }
                            i += 2;
                        }
                        '-' => {
                            if !skipping(&stack) {
                                run.push('\u{00AD}');
                            }
                            i += 2;
                        }
                        '\n' | '\r' => i += 2,
                        _ => i += 2,
                    }
                }
            },
            _ => {
                if !skipping(&stack) {
                    run.push(c);
                }
                i += 1;
            }
        }
    }
    flush(&mut run, cur(&stack), &mut out);

    ConversionResult {
        markdown: cleanup(&out),
        assets,
    }
}

/// Parse `\word123 ` at backslash index → (word, param, next_index).
fn parse_control(chars: &[char], i: usize) -> Option<(String, Option<i32>, usize)> {
    if chars.get(i) != Some(&'\\') {
        return None;
    }
    let mut j = i + 1;
    let start = j;
    while j < chars.len() && chars[j].is_ascii_alphabetic() {
        j += 1;
    }
    if j == start {
        return None;
    }
    let word: String = chars[start..j].iter().collect();
    let mut sign = 1i32;
    if chars.get(j) == Some(&'-') {
        sign = -1;
        j += 1;
    }
    let mut value: i32 = 0;
    let mut any = false;
    while j < chars.len() && chars[j].is_ascii_digit() {
        value = value * 10 + (chars[j] as i32 - '0' as i32);
        any = true;
        j += 1;
    }
    let param = if any { Some(sign * value) } else { None };
    if chars.get(j) == Some(&' ') {
        j += 1; // single delimiter space after a control word
    }
    Some((word, param, j))
}

fn cleanup(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut blanks = 0;
    for line in text.lines() {
        let line = line.trim_end();
        if line.trim().is_empty() {
            blanks += 1;
            if blanks <= 1 {
                result.push('\n');
            }
        } else {
            blanks = 0;
            result.push_str(line);
            result.push('\n');
        }
    }
    format!("{}\n", result.trim())
}
