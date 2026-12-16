//! Reflow raw converted text (mainly PDF extraction): de-hyphenate
//! split words, rejoin wrapped lines into paragraphs, normalize bullet
//! markers. Conservative by design — headings, tables, lists, quotes
//! and fenced code pass through untouched; no title guessing (that's
//! where PDF reflow usually goes cursed). Pure function of the
//! raw text, so frontends can toggle it instantly both ways.

/// AI reflow via the statically linked Foundation Models shim
/// (Apple only; None when unavailable or the model rejects the
/// rewrite — callers fall back to the heuristic below).
pub fn ai_reflow(md: &str) -> Option<String> {
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        use std::ffi::{CStr, CString};
        extern "C" {
            fn md_ai_reflow(text: *const std::ffi::c_char) -> *mut std::ffi::c_char;
            fn md_ocr_document_free(ptr: *mut std::ffi::c_char);
        }
        let c_text = CString::new(md).ok()?;
        let raw = unsafe { md_ai_reflow(c_text.as_ptr()) };
        if raw.is_null() {
            return None;
        }
        let text = unsafe { CStr::from_ptr(raw) }
            .to_string_lossy()
            .into_owned();
        unsafe { md_ocr_document_free(raw) };
        if text.trim().is_empty() {
            None
        } else {
            Some(text)
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "ios")))]
    {
        let _ = md;
        None
    }
}

/// AI reflow when available, heuristic otherwise.
pub fn reflow_markdown_ai(md: &str) -> String {
    ai_reflow(md).unwrap_or_else(|| reflow_markdown(md))
}

pub fn reflow_markdown(md: &str) -> String {
    if md.trim().is_empty() {
        return String::new();
    }
    let lines: Vec<&str> = md.lines().collect();
    let fragment_mode = detect_fragment_mode(&lines);
    let form_like = detect_form_like(&lines);
    let sentence_per_line = detect_sentence_per_line(&lines);
    let mut out: Vec<String> = Vec::new();
    let mut para = String::new();
    let mut last_plain_line = String::new();
    let mut fence = false;
    for (idx, line) in lines.iter().enumerate() {
        let line = *line;
        let t = line.trim();
        if t.starts_with("```") {
            fence = !fence;
            last_plain_line.clear();
            out.push(line.to_string());
            continue;
        }
        if fence || t.is_empty() || is_structural(t) {
            // Double-spaced extraction (a blank line after almost every
            // line): a blank between two plain fragments of one sentence
            // is a wrap, not a paragraph break — keep joining.
            if t.is_empty() && !fence && !para.is_empty() {
                // Genuine wraps cross the blank: hyphenated end, comma /
                // unterminated line into a lowercase continuation — or,
                // in fragment-dominated text (shredded references where
                // most lines are 1-3 word fragments), any continuation
                // that isn't a new entry/sentence. Complete utterances
                // keep their break: transcripts stay transcripts.
                let next_idx = (idx + 1..lines.len()).find(|&i| !lines[i].trim().is_empty());
                let join = match next_idx {
                    Some(ni) => {
                        let nt = lines[ni].trim();
                        !is_structural(nt)
                            && (is_wrap_like(&last_plain_line, nt)
                                || (fragment_mode
                                    && !form_like
                                    && !last_plain_line.trim().starts_with("http")
                                    && !last_plain_line.contains("doi.org")
                                    && !is_reference_start(nt, &lines[ni + 1..], &last_plain_line)
                                    && fragment_run_ahead(&lines, ni) >= 2))
                    }
                    None => false,
                };
                if join {
                    continue;
                }
            }
            if !para.is_empty() {
                out.push(std::mem::take(&mut para));
            }
            last_plain_line.clear();
            out.push(if fence || t.is_empty() {
                line.to_string()
            } else {
                normalize_bullet(t)
            });
            continue;
        }
        // Sentence-per-line text (transcripts/subtitles): each finished
        // utterance is its own paragraph — never glue them together.
        if sentence_per_line && !para.is_empty() && ends_sentence(&last_plain_line) {
            out.push(std::mem::take(&mut para));
        }
        if para.ends_with('-') && t.chars().next().is_some_and(|c| c.is_lowercase()) {
            para.pop();
            para.push_str(t);
        } else {
            if !para.is_empty() {
                para.push(' ');
            }
            para.push_str(t);
        }
        last_plain_line = t.to_string();
    }
    if !para.is_empty() {
        out.push(para);
    }
    let joined = out.join("\n");
    let re = regex::Regex::new(r"\n{3,}").unwrap();
    format!("{}\n", re.replace_all(joined.trim(), "\n\n").trim())
}

fn is_structural(line: &str) -> bool {
    line.contains("....")
        || line.starts_with('#')
        || line.starts_with('|')
        || line.starts_with("> ")
        || line.starts_with("- ")
        || line.starts_with("* ")
        || line.starts_with(['•', '·', '▪', '◦'])
        || is_numbered_item(line)
}

fn normalize_bullet(line: &str) -> String {
    for marker in ["•", "·", "▪", "◦"] {
        if let Some(rest) = line.strip_prefix(marker) {
            return format!("- {}", rest.trim_start());
        }
    }
    line.to_string()
}

fn is_numbered_item(line: &str) -> bool {
    let digits: usize = line.chars().take_while(|c| c.is_ascii_digit()).count();
    digits > 0 && (line[digits..].starts_with(". ") || line[digits..].starts_with(") "))
}

/// True when `next` looks like a wrapped continuation of `prev`: a
/// hyphenated or comma-terminated break, or an unterminated line
/// followed by lowercase text.
fn is_wrap_like(prev: &str, next: &str) -> bool {
    let p = prev.trim_end();
    if p.ends_with('-') {
        return true;
    }
    let next_lower = next.chars().next().is_some_and(|c| c.is_lowercase());
    if p.ends_with(',') {
        return next_lower;
    }
    !ends_sentence(p) && next_lower
}

fn ends_sentence(line: &str) -> bool {
    let tail = line.trim_end().trim_end_matches(['"', '\'', ')', ']']);
    if !tail.ends_with(['.', '!', '?']) {
        return false;
    }
    if tail.ends_with('!') || tail.ends_with('?') {
        return true;
    }
    // Period-final tokens that are NOT sentence ends: abbreviations
    // (vol. pp. no. ed. al.), initials (J.), and bare numbers (1.).
    let last_word = tail.split_whitespace().last().unwrap_or("");
    let core = last_word.trim_matches(|c: char| !c.is_alphabetic() && !c.is_ascii_digit());
    let lower = core.to_ascii_lowercase();
    const ABBREV: &[&str] = &[
        "vol", "pp", "no", "ed", "eds", "al", "fig", "eq", "dr", "mr", "mrs", "prof", "sr", "jr",
        "st", "vs", "etc", "jan", "feb", "mar", "apr", "jun", "jul", "aug", "sep", "sept", "oct",
        "nov", "dec",
    ];
    if ABBREV.contains(&lower.as_str()) {
        return false;
    }
    if core.len() == 1 {
        return false; // initial (J.) or single digit (1.)
    }
    if core.chars().all(|c| c.is_ascii_digit()) {
        return false; // volume/issue number (2023). handled above via trim
    }
    true
}

/// True when most plain lines end a sentence (transcripts, subtitles):
/// line breaks are utterance boundaries to preserve, not wraps to join.
fn detect_sentence_per_line(lines: &[&str]) -> bool {
    let plain: Vec<&str> = lines
        .iter()
        .map(|l| l.trim())
        .filter(|t| !t.is_empty() && !is_structural(t) && !t.starts_with("```"))
        .collect();
    if plain.len() < 4 {
        return false;
    }
    let terminated = plain.iter().filter(|l| ends_sentence(l)).count();
    terminated * 5 >= plain.len() * 3 // >= 60% of lines end a sentence
}

/// True when most plain lines are fragments (no terminal punctuation) —
/// shredded references, narrow-column extraction — as opposed to
/// wrapped prose (few complete lines per paragraph) or transcripts
/// (almost every line completes a sentence).
fn detect_fragment_mode(lines: &[&str]) -> bool {
    let plain: Vec<&str> = lines
        .iter()
        .map(|l| l.trim())
        .filter(|t| !t.is_empty() && !is_structural(t) && !t.starts_with("```"))
        .collect();
    if plain.len() < 4 {
        return false;
    }
    let fragments = plain.iter().filter(|l| !ends_sentence(l)).count();
    fragments * 5 >= plain.len() * 3 // >= 60% fragments
}

fn fragment_run_ahead(lines: &[&str], from: usize) -> usize {
    let mut count = 0;
    for line in &lines[from..] {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        if is_structural(t) || t.starts_with("```") {
            break;
        }
        if !ends_sentence(t) {
            count += 1;
        }
        if count >= 3 {
            break;
        }
    }
    count
}

/// A line that starts a new bibliography entry: a lone surname
/// (`Papagiannidis,`) after an entry-final line, or a lone acronym
/// followed by a `(year)` line. Author lists (surname, initials,
/// surname after &) are continuations, not new entries.
fn is_reference_start(line: &str, following: &[&str], prev: &str) -> bool {
    let t = line.trim();
    let prev_t = prev.trim();
    if prev_t == "&" {
        return false;
    }
    let prev_entry_final =
        ends_sentence(prev_t) || prev_t.starts_with("http") || prev_t.contains("doi.org");
    if prev_entry_final
        && t.ends_with(',')
        && t.split_whitespace().count() == 1
        && t.len() >= 4
        && t.len() < 32
        && t.chars().next().is_some_and(|c| c.is_uppercase())
        && t.chars().filter(|c| c.is_alphabetic()).count() >= 4
    {
        return true;
    }
    if t.len() >= 2 && t.len() <= 8 && t.chars().all(|c| c.is_ascii_uppercase()) {
        if let Some(next) = following.iter().find(|l| !l.trim().is_empty()) {
            if next.trim().starts_with('(') {
                return true;
            }
        }
    }
    false
}

/// True for form/cover-sheet/table-like extraction: many short lines,
/// several colon-terminated label fragments (Unit / name: / code:),
/// values and dates on their own lines. Such text must be left alone —
/// joining across its blanks glues the whole page into one paragraph.
/// (References also fragment, but have ~no colon labels.)
fn detect_form_like(lines: &[&str]) -> bool {
    let plain: Vec<&str> = lines
        .iter()
        .map(|l| l.trim())
        .filter(|t| !t.is_empty() && !is_structural(t) && !t.starts_with("```"))
        .collect();
    if plain.len() < 8 {
        return false;
    }
    let colon_labels = plain
        .iter()
        .filter(|l| l.ends_with(':') && l.split_whitespace().count() <= 3 && !l.starts_with("http"))
        .count();
    let digit_lines = plain
        .iter()
        .filter(|l| l.chars().next().is_some_and(|c| c.is_ascii_digit()))
        .count();
    colon_labels >= 3 || (colon_labels >= 2 && digit_lines >= 3)
}
