//! .epub → Markdown: XHTML chapters in path order, images as assets with
//! references rewritten to the asset prefix.

use std::collections::HashSet;
use std::path::Path;

use super::{AssetCollector, ConversionResult};

pub fn convert_epub(path: &Path, asset_prefix: &str) -> Result<ConversionResult, String> {
    let file =
        std::fs::File::open(path).map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| format!("Invalid epub (zip): {e}"))?;

    let names: Vec<String> = super::zip_entry_names(&archive)?;

    // Chapters: XHTML/HTML entries, sorted by path (spine order would need
    // container.xml + opf parsing; path order is right for most exports).
    let mut chapters: Vec<String> = names
        .iter()
        .filter(|n| {
            let l = n.to_ascii_lowercase();
            (l.ends_with(".xhtml") || l.ends_with(".html") || l.ends_with(".htm"))
                && !n.starts_with("META-INF")
        })
        .cloned()
        .collect();
    chapters.sort();
    if chapters.is_empty() {
        return Err("Invalid epub: no XHTML chapters found".to_string());
    }

    // Assets are keyed by their full archive path; refs are resolved
    // against the chapter's directory so both spell the same path.
    let image_names: HashSet<String> = names
        .iter()
        .filter(|n| is_image_entry(n))
        .cloned()
        .collect();

    let mut markdown = String::new();
    for chapter in &chapters {
        let Ok(mut f) = archive.by_name(chapter) else {
            continue;
        };
        let Some(xml) = super::zip_read_string(&mut f) else {
            continue;
        };
        let stem = Path::new(chapter)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("chapter");
        let mut md = super::html::html_to_markdown(&xml);
        md = rewrite_image_refs(&md, chapter, asset_prefix, &image_names);
        markdown.push_str(&format!("# {stem}\n\n{md}\n\n"));
    }

    // Assets: every image entry, keyed by its archive path (capped).
    let mut assets = AssetCollector::new();
    for entry in &names {
        if is_image_entry(entry) {
            let Ok(mut f) = archive.by_name(entry) else {
                continue;
            };
            assets.push_zip_entry(entry.clone(), &mut f);
        }
    }

    Ok(ConversionResult {
        markdown: markdown.trim().to_string() + "\n" + &assets.notes_markdown(),
        assets: assets.into_assets(),
    })
}

fn is_image_entry(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [".jpg", ".jpeg", ".png", ".gif", ".webp", ".svg"]
        .iter()
        .any(|ext| lower.ends_with(ext))
}

/// Resolve an image reference against the chapter's archive directory,
/// normalizing `.`/`..` and dropping query/fragment suffixes. Absolute
/// refs (`/OEBPS/images/a.png`) resolve from the archive root.
fn resolve_archive_path(chapter: &str, src: &str) -> String {
    let src = src.split(['?', '#']).next().unwrap_or(src);
    let mut parts: Vec<&str> = if src.starts_with('/') {
        Vec::new()
    } else {
        chapter
            .rsplit_once('/')
            .map(|(dir, _)| dir.split('/').filter(|s| !s.is_empty()).collect())
            .unwrap_or_default()
    };
    for seg in src.split('/') {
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

/// Rewrite relative image refs to `{asset_prefix}/{archive path}`.
///
/// The archive path is resolved from the chapter's directory (matching
/// how assets are keyed). If the resolved path is not an asset, a unique
/// basename match is used as a fallback; otherwise the ref is left alone
/// rather than pointing at a file that does not exist.
fn rewrite_image_refs(
    md: &str,
    chapter: &str,
    asset_prefix: &str,
    asset_names: &HashSet<String>,
) -> String {
    // Compiled once: this runs for every chapter.
    static IMAGE_REF_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = IMAGE_REF_RE.get_or_init(|| regex::Regex::new(r"!\[([^\]]*)\]\(([^)]+)\)").unwrap());
    re.replace_all(md, |caps: &regex::Captures| {
        let alt = &caps[1];
        let src = &caps[2];
        if src.starts_with("http://") || src.starts_with("https://") || src.starts_with("data:") {
            return format!("![{alt}]({src})");
        }
        let resolved = resolve_archive_path(chapter, src);
        let target = if asset_names.contains(&resolved) {
            Some(resolved)
        } else {
            let base = resolved.rsplit('/').next().unwrap_or(&resolved);
            let mut matches = asset_names
                .iter()
                .filter(|n| n.rsplit('/').next() == Some(base));
            match (matches.next(), matches.next()) {
                (Some(only), None) => Some(only.clone()),
                _ => None,
            }
        };
        match target {
            Some(target) => format!("![{alt}]({asset_prefix}/{target})"),
            None => format!("![{alt}]({src})"),
        }
    })
    .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assets(names: &[&str]) -> HashSet<String> {
        names.iter().map(|n| n.to_string()).collect()
    }

    #[test]
    fn image_refs_resolve_against_archive_paths() {
        // Chapter-relative refs resolve to full archive paths.
        let names = assets(&["OEBPS/images/a.png", "OEBPS/text/pic.jpg"]);
        let md = "![a](../images/a.png)\n![b](pic.jpg)";
        let out = rewrite_image_refs(md, "OEBPS/text/ch1.xhtml", "assets", &names);
        assert_eq!(
            out,
            "![a](assets/OEBPS/images/a.png)\n![b](assets/OEBPS/text/pic.jpg)"
        );

        // Root and absolute refs match archive paths.
        let names = assets(&["images/a.png"]);
        assert_eq!(
            rewrite_image_refs("![a](images/a.png)", "ch1.xhtml", "assets", &names),
            "![a](assets/images/a.png)"
        );
        assert_eq!(
            rewrite_image_refs("![a](/images/a.png)", "text/ch1.xhtml", "assets", &names),
            "![a](assets/images/a.png)"
        );

        // Dot segments and query strings are normalized.
        let names = assets(&["OEBPS/images/a.png"]);
        let out = rewrite_image_refs(
            "![a](./x/../images/a.png?raw=1#frag)",
            "OEBPS/text/c.xhtml",
            "assets",
            &names,
        );
        assert_eq!(out, "![a](assets/OEBPS/images/a.png)");

        // Unique basename fallback handles sloppy refs.
        let out = rewrite_image_refs("![a](images/a.png)", "OEBPS/text/c.xhtml", "assets", &names);
        assert_eq!(out, "![a](assets/OEBPS/images/a.png)");

        // Unresolved/ambiguous refs are left alone.
        let names = assets(&["OEBPS/images/a.png", "OEBPS/other/a.png"]);
        let out = rewrite_image_refs(
            "![a](../missing/a.png)",
            "OEBPS/text/c.xhtml",
            "assets",
            &names,
        );
        assert_eq!(out, "![a](../missing/a.png)");
    }
}
