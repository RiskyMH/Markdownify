//! Markup and simple text formats: SVG text extraction, an XML outline
//! renderer, and pass-through code fences for YAML/TOML/INI/logs
//! (`fence(lang, text)`).

use std::path::Path;

use super::{read_text_lossy, xml_unescape_text};

pub fn fence(lang: &str, text: &str) -> String {
    let trimmed = text.trim_end();
    let ticks = if trimmed.contains("```") {
        "````"
    } else {
        "```"
    };
    format!("{ticks}{lang}\n{trimmed}\n{ticks}\n")
}

pub fn convert_svg(path: &Path) -> Result<String, String> {
    let text = read_text_lossy(path)?;
    convert_svg_text(&text)
}

pub fn convert_svgz(path: &Path) -> Result<String, String> {
    use std::io::Read;
    let file =
        std::fs::File::open(path).map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
    let mut text = String::new();
    flate2::read::GzDecoder::new(file)
        .read_to_string(&mut text)
        .map_err(|e| format!("Invalid gzipped SVG: {e}"))?;
    convert_svg_text(&text)
}

pub fn convert_svg_text(text: &str) -> Result<String, String> {
    let title_re = regex::Regex::new(r"(?is)<title[^>]*>(.*?)</title>").unwrap();
    let text_re = regex::Regex::new(r"(?is)<text[^>]*>(.*?)</text>").unwrap();
    let tag_re = regex::Regex::new(r"(?s)<[^>]+>").unwrap();
    let mut lines: Vec<String> = Vec::new();
    if let Some(cap) = title_re.captures(text) {
        let t = xml_unescape_text(&tag_re.replace_all(&cap[1], " "))
            .trim()
            .to_string();
        if !t.is_empty() {
            lines.push(format!("# {t}"));
            lines.push(String::new());
        }
    }
    for cap in text_re.captures_iter(text) {
        let t = xml_unescape_text(&tag_re.replace_all(&cap[1], " "))
            .trim()
            .to_string();
        if !t.is_empty() {
            lines.push(t);
        }
    }
    if lines.is_empty() {
        return Err("SVG contains no text elements".to_string());
    }
    Ok(lines.join("\n").trim().to_string() + "\n")
}

pub fn convert_markup(ext: &str, path: &Path) -> Result<String, String> {
    match ext {
        // The SVG readers open the file themselves (svgz must be gunzipped).
        "svg" => convert_svg(path),
        "svgz" => convert_svgz(path),
        _ => {
            let text = read_text_lossy(path)?;
            match ext {
                "xml" | "opml" | "rss" | "atom" | "kml" | "gpx" => Ok(convert_xml(&text)),
                "yml" | "yaml" | "toml" | "ini" | "properties" | "drawio" => Ok(fence(ext, &text)),
                "log" => Ok(fence("log", &text)),
                _ => Err(format!("Unsupported file type: .{ext}")),
            }
        }
    }
}

// --- XML: nested outline instead of a code fence ---

struct XmlNode {
    name: String,
    attrs: Vec<(String, String)>,
    text: String,
    children: Vec<XmlNode>,
}

fn parse_attrs(raw: &str) -> (Vec<(String, String)>, bool) {
    let self_closing = raw.trim_end().ends_with('/');
    // Compiled once per process: this runs for every XML tag.
    static ATTR_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = ATTR_RE.get_or_init(|| regex::Regex::new(r#"([\w:.-]+)="([^"]*)""#).unwrap());
    let attrs = re
        .captures_iter(raw)
        .map(|c| (c[1].to_string(), xml_unescape_text(&c[2])))
        .collect();
    (attrs, self_closing)
}

fn label_of(node: &XmlNode) -> String {
    let mut label = format!("**{}**", node.name);
    if !node.attrs.is_empty() {
        let parts: Vec<String> = node.attrs.iter().map(|(k, v)| format!("{k}={v}")).collect();
        label.push_str(&format!(" ({})", parts.join(", ")));
    }
    label
}

fn render_node(node: &XmlNode, depth: usize, out: &mut Vec<String>) {
    // Depth cap: pathological XML nesting must not overflow the stack.
    if depth > 256 {
        out.push(format!("{}- … (nested too deeply)", "  ".repeat(256)));
        return;
    }
    let indent = "  ".repeat(depth);
    let text = node.text.split_whitespace().collect::<Vec<_>>().join(" ");
    if node.children.is_empty() {
        if text.is_empty() {
            out.push(format!("{indent}- {}", label_of(node)));
        } else {
            out.push(format!("{indent}- {}: {text}", label_of(node)));
        }
        return;
    }
    out.push(format!("{indent}- {}", label_of(node)));
    if !text.is_empty() {
        out.push(format!("{}  {text}", "  ".repeat(depth + 1)));
    }
    for child in &node.children {
        render_node(child, depth + 1, out);
    }
}

pub fn convert_xml(text: &str) -> String {
    let token_re = regex::Regex::new(r"(?s)<!--.*?-->|<\?.*?\?>|<![^>]*>|</?[^>]*>").unwrap();
    let root = XmlNode {
        name: String::new(),
        attrs: Vec::new(),
        text: String::new(),
        children: Vec::new(),
    };
    let mut stack: Vec<XmlNode> = vec![root];
    let mut last_end = 0usize;
    for m in token_re.find_iter(text) {
        let between = &text[last_end..m.start()];
        if !between.trim().is_empty() {
            stack
                .last_mut()
                .unwrap()
                .text
                .push_str(&xml_unescape_text(between));
            stack.last_mut().unwrap().text.push(' ');
        }
        last_end = m.end();
        let tok = m.as_str();
        if tok.starts_with("<!--") || tok.starts_with("<?") || tok.starts_with("<!") {
            continue;
        }
        if let Some(close_name) = tok.strip_prefix("</").and_then(|t| t.strip_suffix('>')) {
            let close_name = close_name.trim();
            // Pop until the matching open element (tolerant of misnesting).
            while stack.len() > 1 {
                let done = stack.pop().unwrap();
                let matches = done.name == close_name;
                stack.last_mut().unwrap().children.push(done);
                if matches {
                    break;
                }
            }
            continue;
        }
        // Opening tag
        let inner = tok.trim_start_matches('<').trim_end_matches('>');
        let mut parts = inner.splitn(2, |c: char| c.is_whitespace());
        let name = parts.next().unwrap_or("").trim_end_matches('/').to_string();
        if name.is_empty() {
            continue;
        }
        let (attrs, self_closing) = parse_attrs(inner);
        let node = XmlNode {
            name,
            attrs,
            text: String::new(),
            children: Vec::new(),
        };
        if self_closing {
            stack.last_mut().unwrap().children.push(node);
        } else {
            stack.push(node);
        }
    }
    // Unclosed elements: fold back into root.
    while stack.len() > 1 {
        let done = stack.pop().unwrap();
        stack.last_mut().unwrap().children.push(done);
    }
    let root = stack.pop().unwrap();
    if root.children.is_empty() {
        return fence("xml", text);
    }
    let mut out: Vec<String> = Vec::new();
    for child in &root.children {
        out.push(format!("# {}", child.name));
        let text = child.text.split_whitespace().collect::<Vec<_>>().join(" ");
        if !text.is_empty() {
            out.push(String::new());
            out.push(text);
            out.push(String::new());
        }
        for grandchild in &child.children {
            render_node(grandchild, 0, &mut out);
        }
    }
    format!("{}\n", out.join("\n").trim())
}
