//! .eml / .mbox → Markdown: subject heading, headers table (From/To/Date),
//! body with quoted-printable and base64 transfer decoding. Multipart
//! messages pick the text/plain part (text/html parts fall back to the
//! HTML converter). Attachments are not extracted.

use base64::{engine::general_purpose::STANDARD, Engine as _};
use std::path::Path;

pub fn convert_eml(path: &Path) -> Result<String, String> {
    let raw = std::fs::read(path).map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
    let text = String::from_utf8_lossy(&raw).into_owned();
    let messages: Vec<&str> = if path.extension().and_then(|e| e.to_str()) == Some("mbox") {
        split_mbox(&text)
    } else {
        vec![text.as_str()]
    };
    let mut out = String::new();
    for msg in &messages {
        let msg = msg.trim_start_matches("From ");
        if msg.trim().is_empty() {
            continue;
        }
        out.push_str(&message_to_markdown(msg));
        out.push_str("\n\n---\n\n");
    }
    Ok(out.trim().to_string() + "\n")
}

fn parse_headers(head: &str) -> Vec<(String, String)> {
    let mut headers: Vec<(String, String)> = Vec::new();
    for line in head.lines() {
        if (line.starts_with(' ') || line.starts_with('\t')) && !headers.is_empty() {
            headers.last_mut().unwrap().1.push(' ');
            headers.last_mut().unwrap().1.push_str(line.trim());
            continue;
        }
        if let Some((k, v)) = line.split_once(':') {
            headers.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    headers
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

/// Split an mbox into messages at real `From ` envelope lines.
///
/// A bare `\nFrom ` split truncates any body that happens to start a line
/// with "From ". An envelope line is only accepted at the start of the
/// file or after a blank line, and only when the following lines form a
/// header block (`Name: value` until the blank separator). Body prose such
/// as "From the archives" therefore stays inside its message.
fn split_mbox(text: &str) -> Vec<&str> {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let mut starts = Vec::new();
    let mut offset = 0usize;
    for (i, line) in lines.iter().enumerate() {
        let start = offset;
        offset += line.len();
        if is_mbox_separator(&lines, i) {
            starts.push(start);
        }
    }
    if starts.is_empty() {
        return vec![text];
    }
    starts
        .iter()
        .enumerate()
        .map(|(n, &start)| {
            let end = starts.get(n + 1).copied().unwrap_or(text.len());
            &text[start..end]
        })
        .collect()
}

fn is_mbox_separator(lines: &[&str], i: usize) -> bool {
    let line = lines[i].trim_end_matches(['\r', '\n']);
    if !line.starts_with("From ") {
        return false;
    }
    if i > 0 && !lines[i - 1].trim().is_empty() {
        return false;
    }
    let mut saw_header = false;
    for next in &lines[i + 1..] {
        let next = next.trim_end_matches(['\r', '\n']);
        if next.trim().is_empty() {
            break;
        }
        if next.starts_with([' ', '\t']) {
            continue; // folded header continuation
        }
        match next.split_once(':') {
            Some((key, _))
                if !key.is_empty()
                    && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') =>
            {
                saw_header = true;
            }
            _ => return false,
        }
    }
    saw_header
}

fn message_to_markdown(msg: &str) -> String {
    let normalized = msg.replace("\r\n", "\n");
    let (head, body) = match normalized.split_once("\n\n") {
        Some((h, b)) => (h, b),
        None => (normalized.as_str(), ""),
    };
    let headers = parse_headers(head);
    let mut out = String::new();
    let subject = header(&headers, "Subject").unwrap_or("(no subject)");
    out.push_str(&format!("# {subject}\n\n"));

    let mut meta = String::new();
    for key in ["From", "To", "Cc", "Date"] {
        if let Some(v) = header(&headers, key) {
            meta.push_str(&format!("| {key} | {} |\n", v.replace('|', "\\|")));
        }
    }
    if !meta.is_empty() {
        out.push_str(&format!("| Field | Value |\n| --- | --- |\n{meta}\n"));
    }

    let ctype = header(&headers, "Content-Type")
        .unwrap_or("text/plain")
        .to_string();
    let transfer = header(&headers, "Content-Transfer-Encoding")
        .unwrap_or("")
        .to_ascii_lowercase();

    let decoded_body = decode_body(body, &ctype, &transfer);
    out.push_str(&decoded_body);
    out
}

fn decode_body(body: &str, ctype: &str, transfer: &str) -> String {
    if let Some(boundary) = ctype
        .split("boundary=")
        .nth(1)
        .map(|b| b.trim().trim_matches('"'))
    {
        // Multipart: prefer the first text/plain part, else text/html.
        let mut plain: Option<String> = None;
        let mut html_fallback: Option<String> = None;
        for part in body.split(&format!("--{boundary}")) {
            let part = part.trim();
            if part.is_empty() || part == "--" {
                continue;
            }
            let Some((phead, pbody)) = part.split_once("\n\n") else {
                continue;
            };
            let pheaders = parse_headers(phead);
            let ptype = header(&pheaders, "Content-Type")
                .unwrap_or("text/plain")
                .to_string();
            let ptransfer = header(&pheaders, "Content-Transfer-Encoding")
                .unwrap_or("")
                .to_ascii_lowercase();
            let decoded = decode_transfer(pbody.trim(), &ptransfer);
            if ptype.starts_with("text/plain") && plain.is_none() {
                plain = Some(decoded);
            } else if ptype.starts_with("text/html") && html_fallback.is_none() {
                html_fallback = Some(super::html::html_to_markdown(&decoded));
            }
        }
        return plain
            .or(html_fallback)
            .unwrap_or_default()
            .trim()
            .to_string()
            + "\n";
    }

    let decoded = decode_transfer(body.trim(), transfer);
    if ctype.starts_with("text/html") {
        super::html::html_to_markdown(&decoded)
    } else {
        decoded.trim().to_string() + "\n"
    }
}

fn decode_transfer(body: &str, transfer: &str) -> String {
    match transfer {
        "base64" => {
            let compact: String = body.chars().filter(|c| !c.is_whitespace()).collect();
            STANDARD
                .decode(&compact)
                .map(|b| String::from_utf8_lossy(&b).into_owned())
                .unwrap_or_else(|_| body.to_string())
        }
        "quoted-printable" => decode_quoted_printable(body),
        _ => body.to_string(),
    }
}

fn decode_quoted_printable(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'=' {
            match bytes.get(i + 1) {
                // Soft line break, including one at the very end of input.
                Some(b'\n') => {
                    i += 2;
                    continue;
                }
                Some(b'\r') if bytes.get(i + 2) == Some(&b'\n') => {
                    i += 3;
                    continue;
                }
                // A trailing '=' is a truncated soft break: drop it rather
                // than emitting a stray '='.
                None => break,
                _ if i + 2 < bytes.len() => {
                    let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                    if let Ok(b) = u8::from_str_radix(hex, 16) {
                        out.push(b);
                        i += 3;
                        continue;
                    }
                }
                _ => {}
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}
