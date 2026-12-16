use gtk::prelude::*;

use crate::state::*;

pub(crate) fn make_tag(
    buffer: &gtk::TextBuffer,
    name: &str,
    font: Option<&str>,
    underline: bool,
) -> gtk::TextTag {
    let tag = buffer.create_tag(Some(name), &[]).expect("fresh tag name");
    if let Some(f) = font {
        tag.set_property("font", f);
    }
    if underline {
        tag.set_property("underline", gtk::pango::Underline::Single);
    }
    tag
}

pub(crate) fn make_tags(buffer: &gtk::TextBuffer) -> HighlightTags {
    // Lowest-priority body font: monospace at a readable size (the theme
    // default text size is smaller). Span tags created after this layer
    // their family/style/size on top.
    let body = make_tag(buffer, "body", Some("Monospace 11"), false);
    // Scaled to the 11pt body: H1 ~1.5x, H2 ~1.3x, H3 ~1.15x, then
    // decreasing, so every heading stays proportionate to the body text.
    let sizes = [16, 14, 13, 12, 11, 11];
    let mut headings = Vec::new();
    for (i, sz) in sizes.iter().enumerate() {
        let name = format!("heading{}", i + 1);
        let font = format!("Sans Bold {}", sz);
        headings.push(make_tag(buffer, &name, Some(&font), false));
    }
    HighlightTags {
        body,
        headings,
        bold: make_tag(buffer, "bold", Some("Sans Bold"), false),
        italic: make_tag(buffer, "italic", Some("Sans Italic"), false),
        code: make_tag(buffer, "code", Some("Monospace Bold"), false),
        link: make_tag(buffer, "linktext", Some("Sans Bold"), true),
        dim: make_tag(buffer, "dim", Some("Monospace"), false),
        fence: make_tag(buffer, "fence", Some("Monospace"), false),
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum TokKind {
    Code,
    LinkText,
    Bold,
    Italic,
    Dim,
}

pub(crate) fn apply_span(
    buffer: &gtk::TextBuffer,
    tag: &gtk::TextTag,
    start_char: i32,
    len_chars: i32,
) {
    if len_chars <= 0 {
        return;
    }
    let start = buffer.iter_at_offset(start_char);
    let end = buffer.iter_at_offset(start_char + len_chars);
    buffer.apply_tag(tag, &start, &end);
}

/// Apply the body-font tag to the whole buffer (after a `set_text`).
pub(crate) fn apply_body_font(buffer: &gtk::TextBuffer, tags: &HighlightTags) {
    let (start, end) = buffer.bounds();
    buffer.apply_tag(&tags.body, &start, &end);
}

// Character budgets for preview highlighting (counts, not bytes). The
// scanner stops applying tags past HIGHLIGHT_SCAN_CHARS; callers skip
// highlighting entirely above the larger HIGHLIGHT_SKIP_CHARS, where
// tagging a huge buffer costs more than the partial highlight is worth.
pub(crate) const HIGHLIGHT_SCAN_CHARS: i32 = 30_000;
pub(crate) const HIGHLIGHT_SKIP_CHARS: usize = 60_000;

/// Hand scanner (priority code > link > bold > italic), no regex.
pub(crate) fn apply_highlight(buffer: &gtk::TextBuffer, tags: &HighlightTags, text: &str) {
    let mut in_fence = false;
    let mut char_pos: i32 = 0;
    for line in text.split('\n') {
        if char_pos > HIGHLIGHT_SCAN_CHARS {
            break;
        }
        // Byte offset -> character offset for this line, built once.
        // Per-token char_len(&line[..bs]) is O(line) each, which makes a
        // token-dense line quadratic; the map is one linear pass.
        // Only char boundaries (ASCII pattern hits, leading spaces) are
        // ever queried, so entries inside a multi-byte char can stay 0.
        let mut char_at = vec![0usize; line.len() + 1];
        let mut chars = 0usize;
        for (b, _) in line.char_indices() {
            char_at[b] = chars;
            chars += 1;
        }
        char_at[line.len()] = chars;
        let line_chars = chars as i32;
        let trimmed_start = line.trim_start_matches(' ');
        let leading = line.len() - trimmed_start.len();
        let leading_chars = char_at[leading] as i32;
        if trimmed_start.starts_with("```") {
            in_fence = !in_fence;
            apply_span(buffer, &tags.fence, char_pos, line_chars);
            char_pos += line_chars + 1;
            continue;
        }
        if in_fence {
            apply_span(buffer, &tags.fence, char_pos, line_chars);
            char_pos += line_chars + 1;
            continue;
        }
        // Heading?
        let hashes = trimmed_start.chars().take_while(|c| *c == '#').count();
        if (1..=6).contains(&hashes) && trimmed_start[hashes..].starts_with(' ') {
            apply_span(buffer, &tags.dim, char_pos, leading_chars + hashes as i32);
            apply_span(
                buffer,
                &tags.headings[hashes - 1],
                char_pos + leading_chars + hashes as i32,
                line_chars - leading_chars - hashes as i32,
            );
            char_pos += line_chars + 1;
            continue;
        }
        // Collect non-overlapping tokens: (byte_start, byte_end, kind)
        let mut claimed: Vec<(usize, usize)> = Vec::new();
        let mut tokens: Vec<(usize, usize, TokKind)> = Vec::new();
        let overlaps = |claimed: &Vec<(usize, usize)>, s: usize, e: usize| {
            claimed.iter().any(|&(cs, ce)| s < ce && cs < e)
        };
        let bytes_len = line.len();
        // code spans
        {
            let mut pos = 0usize;
            while pos < bytes_len {
                let Some(open) = line[pos..].find('`').map(|i| pos + i) else {
                    break;
                };
                let Some(close_rel) = line[open + 1..].find('`') else {
                    break;
                };
                let close = open + 1 + close_rel;
                if close > open + 1 && !overlaps(&claimed, open, close + 1) {
                    claimed.push((open, close + 1));
                    tokens.push((open, open + 1, TokKind::Dim));
                    tokens.push((open + 1, close, TokKind::Code));
                    tokens.push((close, close + 1, TokKind::Dim));
                    pos = close + 1;
                } else {
                    pos = open + 1;
                }
            }
        }
        // links [text](url)
        {
            let mut pos = 0usize;
            while pos < bytes_len {
                let Some(open) = line[pos..].find('[').map(|i| pos + i) else {
                    break;
                };
                let Some(mid_rel) = line[open..].find("](") else {
                    break;
                };
                let mid = open + mid_rel;
                let Some(close_rel) = line[mid + 2..].find(')') else {
                    break;
                };
                let close = mid + 2 + close_rel;
                if close > mid && !overlaps(&claimed, open, close + 1) {
                    claimed.push((open, close + 1));
                    tokens.push((open, open + 1, TokKind::Dim));
                    tokens.push((open + 1, mid, TokKind::LinkText));
                    tokens.push((mid, close + 1, TokKind::Dim));
                    pos = close + 1;
                } else {
                    pos = open + 1;
                }
            }
        }
        // bold **text**
        {
            let mut pos = 0usize;
            while pos < bytes_len {
                let Some(open) = line[pos..].find("**").map(|i| pos + i) else {
                    break;
                };
                let Some(close_rel) = line[open + 2..].find("**") else {
                    break;
                };
                let close = open + 2 + close_rel;
                if close > open + 2 && !overlaps(&claimed, open, close + 2) {
                    claimed.push((open, close + 2));
                    tokens.push((open, open + 2, TokKind::Dim));
                    tokens.push((open + 2, close, TokKind::Bold));
                    tokens.push((close, close + 2, TokKind::Dim));
                    pos = close + 2;
                } else {
                    pos = open + 2;
                }
            }
        }
        // italic *text* (single stars only)
        {
            let mut pos = 0usize;
            while pos < bytes_len {
                let Some(rel) = line[pos..].find('*') else {
                    break;
                };
                let open = pos + rel;
                let prev_ok = open == 0 || !line[..open].ends_with('*');
                let next_ok = !line[open + 1..].starts_with('*');
                if !prev_ok || !next_ok || open + 1 >= bytes_len {
                    pos = open + 1;
                    continue;
                }
                // find closing single *
                let mut search = open + 1;
                let mut found: Option<usize> = None;
                while search < bytes_len {
                    let Some(r2) = line[search..].find('*') else {
                        break;
                    };
                    let cand = search + r2;
                    let prev_star = line[..cand].ends_with('*') && cand > open + 1;
                    let next_star = line[cand + 1..].starts_with('*');
                    if !next_star && !prev_star {
                        found = Some(cand);
                        break;
                    }
                    search = cand + 1;
                }
                let Some(close) = found else { break };
                if close > open + 1 && !overlaps(&claimed, open, close + 1) {
                    claimed.push((open, close + 1));
                    tokens.push((open, open + 1, TokKind::Dim));
                    tokens.push((open + 1, close, TokKind::Italic));
                    tokens.push((close, close + 1, TokKind::Dim));
                    pos = close + 1;
                } else {
                    pos = open + 1;
                }
            }
        }
        tokens.sort_by_key(|t| t.0);
        for (bs, be, kind) in tokens {
            let start_c = char_pos + char_at[bs] as i32;
            let len_c = (char_at[be] - char_at[bs]) as i32;
            let tag = match kind {
                TokKind::Code => &tags.code,
                TokKind::LinkText => &tags.link,
                TokKind::Bold => &tags.bold,
                TokKind::Italic => &tags.italic,
                TokKind::Dim => &tags.dim,
            };
            apply_span(buffer, tag, start_c, len_c);
        }
        char_pos += line_chars + 1;
    }
}
