pub fn html_to_markdown(html: &str) -> String {
    // In-place substitution: reuses the buffer and skips the pass
    // entirely when the literal needle is absent, instead of allocating
    // a fresh String for each of ~20 full-document regex passes.
    fn contains_ci(hay: &str, needle: &str) -> bool {
        hay.as_bytes()
            .windows(needle.len())
            .any(|w| w.eq_ignore_ascii_case(needle.as_bytes()))
    }
    fn rep(needle: &str, pattern: &str, replacement: &str, target: &mut String) {
        if !contains_ci(target, needle) {
            return;
        }
        let re = regex::Regex::new(&format!("(?is){pattern}")).unwrap();
        if let std::borrow::Cow::Owned(replaced) = re.replace_all(target, replacement) {
            *target = replaced;
        }
    }
    let mut text = html.to_string();
    // Rust's regex crate has no backreferences: strip script/style separately.
    rep("<script", r"<script[^>]*>.*?</script>", "", &mut text);
    rep("<style", r"<style[^>]*>.*?</style>", "", &mut text);
    // Tables first (before tag stripping loses the structure):
    // <table> -> Markdown table via the shared grid renderer.
    if text.contains("<table") {
        let table_re = regex::Regex::new(r"(?is)<table[^>]*>(.*?)</table>").unwrap();
        let row_re = regex::Regex::new(r"(?is)<tr[^>]*>(.*?)</tr>").unwrap();
        let cell_re = regex::Regex::new(r"(?is)<t[dh][^>]*>(.*?)</t[dh]>").unwrap();
        let strip = regex::Regex::new(r"(?s)<[^>]+>").unwrap();
        text = table_re
            .replace_all(&text, |caps: &regex::Captures| {
                let inner = &caps[1];
                let mut grid: Vec<Vec<String>> = Vec::new();
                for row in row_re.captures_iter(inner) {
                    let cells: Vec<String> = cell_re
                        .captures_iter(&row[1])
                        .map(|c| {
                            strip
                                .replace_all(&c[1], " ")
                                .split_whitespace()
                                .collect::<Vec<_>>()
                                .join(" ")
                        })
                        .collect();
                    if !cells.is_empty() {
                        grid.push(cells);
                    }
                }
                if grid.is_empty() {
                    String::new()
                } else {
                    format!("\n{}\n", super::excel::grid_to_markdown_table(&grid))
                }
            })
            .into_owned();
    }
    for level in (1..=6).rev() {
        let hashes = "#".repeat(level);
        rep(
            &format!("<h{level}"),
            &format!(r"<h{level}[^>]*>(.*?)</h{level}>"),
            &format!("\n{hashes} $1\n"),
            &mut text,
        );
    }
    rep(
        "<strong",
        r"<strong(?:\s[^>]*)?>(.*?)</strong>",
        "**$1**",
        &mut text,
    );
    rep("<b", r"<b(?:\s[^>]*)?>(.*?)</b>", "**$1**", &mut text);
    rep("<em", r"<em(?:\s[^>]*)?>(.*?)</em>", "*$1*", &mut text);
    rep("<i", r"<i(?:\s[^>]*)?>(.*?)</i>", "*$1*", &mut text);
    rep(
        "<code",
        r"<code(?:\s[^>]*)?>(.*?)</code>",
        "`$1`",
        &mut text,
    );
    rep(
        "<pre",
        r"<pre(?:\s[^>]*)?>(.*?)</pre>",
        "\n```\n$1\n```\n",
        &mut text,
    );
    rep("<li", r"<li(?:\s[^>]*)?>(.*?)</li>", "\n- $1", &mut text);
    rep(
        "<a",
        r#"<a[^>]*href="([^"]+)"[^>]*>(.*?)</a>"#,
        "[$2]($1)",
        &mut text,
    );
    // Images before tag-stripping: ![alt](src) on its own line.
    if text.contains("<img") {
        let img_re = regex::Regex::new(r"(?is)<img\b[^>]*>").unwrap();
        text = img_re
            .replace_all(&text, |caps: &regex::Captures| {
                let tag = &caps[0];
                let grab = |attr: &str| super::attr_value(tag, attr).unwrap_or_default();
                let src = grab("src");
                if src.is_empty() {
                    String::new()
                } else {
                    format!("\n![{}]({src})\n", grab("alt"))
                }
            })
            .into_owned();
    }
    rep("<br", r"<br[^>]*>", "\n", &mut text);
    rep("</p", r"</p\s*>", "\n\n", &mut text);
    rep("<", r"<[^>]+>", "", &mut text);
    text = text
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ");
    rep("\n\n\n", r"\n{3,}", "\n\n", &mut text);
    format!("{}\n", text.trim())
}

/// Extract images referenced by relative paths from an HTML file on disk:
/// reads them as assets and rewrites refs to `{asset_prefix}/{path}`.
/// Remote (http/https/data:) refs are left untouched, and so is any ref
/// whose file cannot be read (no dangling rewrite to a missing asset).
/// Asset names keep their relative directory, so same-named files in
/// different directories do not collapse into one.
pub fn extract_local_images(
    markdown: &str,
    base_dir: &std::path::Path,
    asset_prefix: &str,
) -> (String, Vec<super::Asset>) {
    let re = regex::Regex::new(r"!\[([^\]]*)\]\(([^)]+)\)").unwrap();
    let mut assets = Vec::new();
    // Normalized ref -> asset name, so a repeated ref is only stored once.
    let mut seen = std::collections::HashMap::new();
    let out = re.replace_all(markdown, |caps: &regex::Captures| {
        let alt = &caps[1];
        let src = &caps[2];
        if src.starts_with("http://") || src.starts_with("https://") || src.starts_with("data:") {
            return format!("![{alt}]({src})");
        }
        let normalized = normalize_relative_ref(src);
        let name = if normalized.is_empty() {
            std::path::Path::new(src)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("image")
                .to_string()
        } else {
            normalized
        };
        if let Some(existing) = seen.get(&name) {
            return format!("![{alt}]({asset_prefix}/{existing})");
        }
        match std::fs::read(base_dir.join(src)) {
            Ok(data) => {
                seen.insert(name.clone(), name.clone());
                assets.push(super::Asset {
                    name: name.clone(),
                    data,
                });
                format!("![{alt}]({asset_prefix}/{name})")
            }
            Err(_) => format!("![{alt}]({src})"),
        }
    });
    (out.into_owned(), assets)
}

/// Normalize a relative ref: drop query/fragment, `.` and empty segments,
/// and resolve `..` against the preceding segment.
fn normalize_relative_ref(src: &str) -> String {
    let src = src.split(['?', '#']).next().unwrap_or(src);
    let mut parts: Vec<&str> = Vec::new();
    for seg in src.trim_start_matches('/').split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            seg => parts.push(seg),
        }
    }
    parts.join("/")
}
