pub fn json_to_markdown(bytes: &[u8]) -> Result<String, String> {
    let value: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|e| format!("Invalid JSON: {e}"))?;
    Ok(render_json(&value))
}

fn scalar_text(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Number(n) => n.to_string(),
        serde_json::Value::Bool(b) => b.to_string(),
        serde_json::Value::Null => "null".to_string(),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

fn cell_text(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(_)
        | serde_json::Value::Number(_)
        | serde_json::Value::Bool(_)
        | serde_json::Value::Null => scalar_text(v).replace('|', "\\|").replace('`', "'"),
        other => format!(
            "`{}`",
            serde_json::to_string(other)
                .unwrap_or_default()
                .replace('`', "'")
        ),
    }
}

fn title_of(obj: &serde_json::Map<String, serde_json::Value>) -> String {
    for key in ["title", "name", "id"] {
        if let Some(serde_json::Value::String(t)) = obj.get(key) {
            if !t.is_empty() {
                return t.clone();
            }
        }
    }
    "JSON".to_string()
}

fn render_json(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::Object(obj) => {
            let mut out = format!("# {}\n\n| Key | Value |\n| --- | --- |\n", title_of(obj));
            for (k, v) in obj {
                out.push_str(&format!(
                    "| {} | {} |\n",
                    k.replace('|', "\\|"),
                    cell_text(v)
                ));
            }
            out
        }
        serde_json::Value::Array(rows) if !rows.is_empty() => {
            let flat_objects = rows.iter().all(|r| {
                r.as_object().is_some_and(|o| {
                    o.values().all(|v| {
                        !matches!(
                            v,
                            serde_json::Value::Array(_) | serde_json::Value::Object(_)
                        )
                    })
                })
            });
            if flat_objects {
                let mut keys: Vec<String> = Vec::new();
                for r in rows {
                    if let Some(o) = r.as_object() {
                        for k in o.keys() {
                            if !keys.contains(k) {
                                keys.push(k.clone());
                            }
                        }
                    }
                }
                keys.sort();
                let mut out = format!(
                    "# {}\n\n| {} |\n| {} |\n",
                    "JSON",
                    keys.join(" | "),
                    vec!["---"; keys.len()].join(" | ")
                );
                for r in rows {
                    let cells: Vec<String> = keys
                        .iter()
                        .map(|k| cell_text(r.get(k).unwrap_or(&serde_json::Value::Null)))
                        .collect();
                    out.push_str(&format!("| {} |\n", cells.join(" | ")));
                }
                out
            } else {
                let mut out = String::from("# JSON\n\n");
                for item in rows {
                    match item {
                        serde_json::Value::Array(cells) => {
                            let joined: Vec<String> = cells.iter().map(scalar_text).collect();
                            out.push_str(&format!("- {}\n", joined.join(", ")));
                        }
                        other => out.push_str(&format!("- {}\n", scalar_text(other))),
                    }
                }
                out
            }
        }
        serde_json::Value::Array(_) => "# JSON\n\n(empty array)\n".to_string(),
        other => format!("{}\n", scalar_text(other)),
    }
}

/// NDJSON/JSONL: one JSON value per line -> render as one JSON array
/// (flat objects become a table, matching json_to_markdown).
pub fn jsonl_to_markdown(bytes: &[u8]) -> Result<String, String> {
    let text = String::from_utf8_lossy(bytes);
    let mut values = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let v: serde_json::Value = serde_json::from_str(line)
            .map_err(|e| format!("Invalid JSON on line {}: {e}", i + 1))?;
        values.push(v);
    }
    Ok(render_json(&serde_json::Value::Array(values)))
}

fn cell_source(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Array(parts) => parts
            .iter()
            .filter_map(|p| p.as_str().map(|s| s.to_string()))
            .collect(),
        _ => String::new(),
    }
}

/// Jupyter notebook (.ipynb): markdown cells as-is, code cells fenced
/// (document language), stream/plain outputs appended as text.
pub fn ipynb_to_markdown(bytes: &[u8]) -> Result<String, String> {
    let doc: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|e| format!("Invalid notebook JSON: {e}"))?;
    let lang = doc
        .get("metadata")
        .and_then(|m| m.get("kernelspec"))
        .and_then(|k| k.get("language"))
        .and_then(|l| l.as_str())
        .unwrap_or("python")
        .to_string();
    let mut out = String::new();
    let cells = doc
        .get("cells")
        .and_then(|c| c.as_array())
        .cloned()
        .unwrap_or_default();
    for cell in &cells {
        let kind = cell.get("cell_type").and_then(|t| t.as_str()).unwrap_or("");
        let source = cell_source(cell.get("source").unwrap_or(&serde_json::Value::Null));
        match kind {
            "markdown" | "raw" => {
                out.push_str(source.trim_end());
                out.push_str("\n\n");
            }
            "code" => {
                let fence = if source.contains("```") {
                    "````"
                } else {
                    "```"
                };
                out.push_str(&format!(
                    "{fence}{lang}\n{}\n{fence}\n\n",
                    source.trim_end()
                ));
                if let Some(outputs) = cell.get("outputs").and_then(|o| o.as_array()) {
                    for output in outputs {
                        let text = output
                            .get("text")
                            .map(cell_source)
                            .filter(|t| !t.trim().is_empty())
                            .or_else(|| {
                                output
                                    .get("data")
                                    .and_then(|d| d.get("text/plain"))
                                    .map(cell_source)
                            });
                        if let Some(text) = text {
                            out.push_str(&format!("```text\n{}\n```\n\n", text.trim_end()));
                        }
                    }
                }
            }
            _ => {}
        }
    }
    let out = out.trim().to_string();
    if out.is_empty() {
        Ok("(empty notebook)\n".to_string())
    } else {
        Ok(out + "\n")
    }
}
