//! Lightweight text-markup → Markdown: TeX, Org-mode, reStructuredText.
//! Pragmatic subset converters (headings, emphasis, lists, links, code);
//! anything unrecognized passes through as readable text.

use std::path::Path;

use super::read_text_lossy;

macro_rules! rep {
    ($text:expr, $pat:expr, $repl:expr) => {{
        let re = regex::Regex::new($pat).unwrap();
        re.replace_all($text, $repl).into_owned()
    }};
}

pub fn convert_tex(path: &Path) -> Result<String, String> {
    let mut text = read_text_lossy(path)?;
    // Comments (keep escaped \% as literal % via placeholder swap).
    text = text.replace("\\%", "\u{0001}");
    text = rep!(&text, r"(?m)%.*$", "");
    text = text.replace('\u{0001}', "%");
    for (cmds, hashes) in [
        (vec!["chapter", "part"], "#"),
        (vec!["section"], "##"),
        (vec!["subsection"], "###"),
        (vec!["subsubsection", "paragraph"], "####"),
    ] {
        for cmd in cmds {
            text = rep!(
                &text,
                &format!(r"\\{cmd}\*?\{{([^}}]*)\}}"),
                &format!("\n{hashes} $1\n")
            );
        }
    }
    text = rep!(&text, r"\\textbf\{([^}]*)\}", "**$1**");
    text = rep!(&text, r"\\textit\{([^}]*)\}", "*$1*");
    text = rep!(&text, r"\\emph\{([^}]*)\}", "*$1*");
    text = rep!(&text, r"\\texttt\{([^}]*)\}", "`$1`");
    text = rep!(&text, r"\\begin\{(itemize|enumerate)\}", "");
    text = rep!(
        &text,
        r"\\end\{(itemize|enumerate|quote|center|document)\}",
        "\n"
    );
    text = rep!(&text, r"\\item\b", "-");
    text = rep!(
        &text,
        r"\\(section|subsection|subsubsection|chapter|part|label|ref|cite|usepackage|documentclass|begin|end|newcommand|renewcommand|setlength|title|author|date)\*?(\[[^\]]*\])?(\{[^}]*\})?",
        ""
    );
    text = rep!(&text, r"\\[a-zA-Z]+\*?(\[[^\]]*\])?(\{([^}]*)\})?", "$3");
    text = text
        .replace("\\,", " ")
        .replace("\\ ", " ")
        .replace("\\\\", "\n");
    Ok(collapse(&text))
}

pub fn convert_org(path: &Path) -> Result<String, String> {
    let text = read_text_lossy(path)?;
    // Compiled once: every pattern below runs for every line.
    let link_desc_re = regex::Regex::new(r"\[\[([^\]]+)\]\[([^\]]+)\]\]").unwrap();
    let link_re = regex::Regex::new(r"\[\[([^\]]+)\]\]").unwrap();
    let bold_re = regex::Regex::new(r"(^|\s)\*([^*\n]+)\*").unwrap();
    let italic_re = regex::Regex::new(r"(^|\s)/([^/\n]+)/").unwrap();
    let underline_re = regex::Regex::new(r"(^|\s)_([^_\n]+)_").unwrap();
    let mut lines_seen: Vec<String> = Vec::new();
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("#+begin_src") {
            let lang = rest.split_whitespace().next().unwrap_or("");
            lines_seen.push(format!("```{lang}"));
            continue;
        }
        if line.trim().eq_ignore_ascii_case("#+end_src") {
            lines_seen.push("```".to_string());
            continue;
        }
        if line.starts_with("#+") {
            continue; // directives (title/export options are metadata)
        }
        // Headings: * Title / ** Sub
        let mut converted = line.to_string();
        if let Some(stripped) = line.trim_start_matches('*').strip_prefix(' ') {
            let level = line.len() - line.trim_start_matches('*').len();
            if (1..=6).contains(&level) {
                converted = format!("{} {}", "#".repeat(level), stripped);
            }
        }
        // Links: [[url][desc]] / [[url]]
        converted = link_desc_re
            .replace_all(&converted, "[$2]($1)")
            .into_owned();
        converted = link_re.replace_all(&converted, "[$1]($1)").into_owned();
        // Bold *x* (word-boundary-ish), italic /x/
        converted = bold_re.replace_all(&converted, "$1**$2**").into_owned();
        converted = italic_re.replace_all(&converted, "$1*$2*").into_owned();
        converted = underline_re.replace_all(&converted, "$1*$2*").into_owned();
        lines_seen.push(converted);
    }
    Ok(collapse(&lines_seen.join("\n")))
}

pub fn convert_rst(path: &Path) -> Result<String, String> {
    let text = read_text_lossy(path)?;
    let lines: Vec<&str> = text.lines().collect();
    // Compiled once: these run for every line.
    let link_re = regex::Regex::new(r"`([^`<]+) <([^>]+)>`__?").unwrap();
    let code_re = regex::Regex::new(r"``([^`]+)``").unwrap();
    let mut out: Vec<String> = Vec::new();
    let mut heading_chars: Vec<char> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        // Heading: text line followed by punctuation underline of >= length.
        if i + 1 < lines.len() {
            let under = lines[i + 1].trim();
            let ch = under.chars().next();
            if let Some(c) = ch {
                if under.len() >= 2
                    && under.chars().all(|u| u == c)
                    && "= - ~ ^ \" ' # * +".contains(c)
                {
                    if !heading_chars.contains(&c) {
                        heading_chars.push(c);
                    }
                    let level = heading_chars.iter().position(|&x| x == c).unwrap() + 1;
                    out.push(format!("{} {}", "#".repeat(level.min(6)), line.trim()));
                    out.push(String::new());
                    i += 2;
                    continue;
                }
            }
        }
        let mut converted = line.to_string();
        converted = link_re.replace_all(&converted, "[$1]($2)").into_owned();
        converted = code_re.replace_all(&converted, "`$1`").into_owned();
        out.push(converted);
        i += 1;
    }
    Ok(collapse(&out.join("\n")))
}

fn collapse(text: &str) -> String {
    let re = regex::Regex::new(r"\n{3,}").unwrap();
    format!("{}\n", re.replace_all(text.trim(), "\n\n").trim())
}
