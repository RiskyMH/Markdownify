//! Apple plist (.plist, XML or binary) → Markdown outline/table via
//! the `plist` crate, which parses both formats.

use std::path::Path;

pub fn convert_plist(path: &Path) -> Result<String, String> {
    let value = plist::Value::from_file(path).map_err(|e| format!("Invalid plist: {e}"))?;
    let mut out = String::from("# Plist\n");
    render(&value, 0, &mut out);
    Ok(out)
}

fn scalar(v: &plist::Value) -> String {
    match v {
        plist::Value::Boolean(b) => b.to_string(),
        plist::Value::Data(d) => format!("[data: {} bytes]", d.len()),
        plist::Value::Date(d) => d.to_xml_format(),
        plist::Value::Real(r) => r.to_string(),
        plist::Value::Integer(i) => i.to_string(),
        plist::Value::String(s) => s.clone(),
        // Future plist variants (e.g. Uid) still render something
        // readable instead of panicking.
        other => format!("{other:?}"),
    }
}

fn render(v: &plist::Value, depth: usize, out: &mut String) {
    // Depth cap: a hostile plist with deep nesting must not overflow
    // the stack.
    if depth > 256 {
        out.push_str(&format!("{}- … (nested too deeply)\n", "  ".repeat(256)));
        return;
    }
    let indent = "  ".repeat(depth);
    match v {
        plist::Value::Dictionary(map) => {
            if depth == 0 && map.is_empty() {
                out.push_str("\n(empty)\n");
                return;
            }
            for (k, val) in map {
                let key = k.replace('|', "\\|");
                match val {
                    plist::Value::Dictionary(_) | plist::Value::Array(_) => {
                        out.push_str(&format!("{indent}- **{key}**\n"));
                        render(val, depth + 1, out);
                    }
                    other => {
                        out.push_str(&format!("{indent}- **{key}**: {}\n", scalar(other)));
                    }
                }
            }
        }
        plist::Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                match item {
                    plist::Value::Dictionary(_) | plist::Value::Array(_) => {
                        out.push_str(&format!("{indent}- **[{i}]**\n"));
                        render(item, depth + 1, out);
                    }
                    other => {
                        out.push_str(&format!("{indent}- [{i}]: {}\n", scalar(other)));
                    }
                }
            }
        }
        other => {
            out.push_str(&format!("{indent}{}\n", scalar(other)));
        }
    }
}
