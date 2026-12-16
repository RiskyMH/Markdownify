use gtk::prelude::*;

use crate::job::*;
use crate::state::*;

// ---------------------------------------------------------------- Helpers on State

pub(crate) fn children_indices(state: &State, folder_idx: usize) -> Vec<usize> {
    state
        .jobs
        .iter()
        .enumerate()
        .filter(|(_, j)| j.parent_idx == Some(folder_idx) && !j.is_folder)
        .map(|(i, _)| i)
        .collect()
}

pub(crate) fn detail_indices(state: &State, picked: &[usize]) -> Vec<usize> {
    let mut out: Vec<usize> = Vec::new();
    for &i in picked {
        let Some(job) = state.jobs.get(i) else {
            continue;
        };
        if job.is_folder {
            let kids = children_indices(state, i);
            if kids.is_empty() {
                if !out.contains(&i) {
                    out.push(i);
                }
            } else {
                for k in kids {
                    if !out.contains(&k) {
                        out.push(k);
                    }
                }
            }
        } else if !out.contains(&i) {
            out.push(i);
        }
    }
    out
}

pub(crate) fn picked_indices(ui: &UiRefs, state: &State) -> Vec<usize> {
    let mut v: Vec<usize> = ui
        .list_box
        .selected_rows()
        .iter()
        .map(|r| r.index() as usize)
        .filter(|&i| i < state.jobs.len())
        .collect();
    v.sort_unstable();
    v.dedup();
    if v.is_empty() {
        if let Some(i) = state.selected {
            if i < state.jobs.len() {
                v.push(i);
            }
        }
    }
    v
}

pub(crate) fn combined_text(state: &State, indices: &[usize]) -> String {
    indices
        .iter()
        .filter_map(|&i| state.jobs.get(i))
        .map(|j| format!("## {}\n\n{}", j.display_name(), j.output))
        .collect::<Vec<_>>()
        .join("\n\n---\n\n")
}

pub(crate) fn copy_text_for(state: &State, indices: &[usize]) -> String {
    if indices.len() == 1 {
        state
            .jobs
            .get(indices[0])
            .map(|j| j.output.clone())
            .unwrap_or_default()
    } else {
        combined_text(state, indices)
    }
}

/// Re-render a row's subtitle from its current job state. The one place
/// that writes the sidebar status label, so the live-only policy in
/// `Job::row_subtitle` applies to every path (snapshots, pause/resume,
/// folder rollups) instead of each caller inventing its own text.
pub(crate) fn sync_row_subtitle(state: &State, idx: usize) {
    let Some(job) = state.jobs.get(idx) else {
        return;
    };
    let subtitle = job.row_subtitle();
    if let Some(label) = state.status_labels.get(idx) {
        label.set_text(&subtitle);
        // The row is single-line and ellipsized: the tooltip carries the
        // full status (e.g. an error message) when it does not fit.
        label.set_tooltip_text((!subtitle.is_empty()).then_some(subtitle.as_str()));
        // Collapse the subtitle line when there is nothing to say, so the
        // row shrinks back to one line instead of leaving a blank gap.
        label.set_visible(!subtitle.is_empty());
    }
}

/// Re-render a row's trailing badge: the size for an idle file, the percent
/// while running/paused, and the file count for an idle folder (folders have
/// no meaningful byte size). Terminal summaries never land here either.
pub(crate) fn sync_row_badge(state: &State, idx: usize) {
    let Some(job) = state.jobs.get(idx) else {
        return;
    };
    let Some(label) = state.row_badges.get(idx) else {
        return;
    };
    let percent = || {
        job.percent
            .map(|p| format!("{}%", p.clamp(0.0, 100.0) as i32))
            .unwrap_or_default()
    };
    let text = if job.is_folder {
        if job.is_running || job.is_paused {
            percent()
        } else {
            match children_indices(state, idx).len() {
                0 => String::new(),
                1 => "1 file".to_string(),
                n => format!("{} files", n),
            }
        }
    } else if job.is_running || job.is_paused {
        percent()
    } else if job.is_error {
        // The subtitle already carries the failure reason.
        String::new()
    } else {
        format_size(job.size_bytes)
    };
    label.set_text(&text);
    label.set_visible(!text.is_empty());
}

pub(crate) fn update_folder_status(state: &mut State, folder_idx: usize) {
    if folder_idx >= state.jobs.len() {
        return;
    }
    let kids = children_indices(state, folder_idx);
    let running = kids
        .iter()
        .filter(|&&i| state.jobs[i].is_running && !state.jobs[i].is_paused)
        .count();
    let pending = kids
        .iter()
        .filter(|&&i| state.jobs[i].pending_start && !state.jobs[i].is_paused)
        .count();
    let terminal = kids
        .iter()
        .filter(|&&i| {
            !state.jobs[i].is_running && !state.jobs[i].pending_start && !state.jobs[i].is_paused
        })
        .count();
    let total = kids.len();
    let percent = if total == 0 {
        None
    } else {
        Some(terminal as f32 / total as f32 * 100.0)
    };
    let is_running = running > 0 || pending > 0;
    // Live text only: a finished folder keeps an empty subtitle and shows
    // its file count in the trailing badge instead of a terminal summary.
    let status = if state.jobs[folder_idx].is_paused {
        "Paused".to_string()
    } else if is_running {
        format!("Converting… {terminal}/{total}")
    } else {
        String::new()
    };
    state.jobs[folder_idx].status = status;
    state.jobs[folder_idx].percent = percent;
    state.jobs[folder_idx].is_running = is_running;
    // A paused folder is not finished: hiding it from the pause/resume menu
    // would strand the resume. Only an idle, unpaused folder is terminal.
    let paused = state.jobs[folder_idx].is_paused;
    state.jobs[folder_idx].finished = (!is_running && !paused && total > 0) || total == 0;
    sync_row_subtitle(state, folder_idx);
    sync_row_badge(state, folder_idx);
}

pub(crate) fn cleanup_temp(job: &Job) {
    if !job.is_temp_source {
        return;
    }
    let _ = std::fs::remove_file(&job.path);
    // temp_drop_path() creates $TMP/MarkdownifyDrops/<pid>-<n>/ for each
    // drop; deleting only the file leaks one directory per ingest. Only
    // remove that per-drop directory (never a shared/system one), and
    // only when empty (remove_dir fails harmlessly otherwise).
    if let Some(dir) = job.path.parent() {
        let under_drops = dir
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            == Some("MarkdownifyDrops");
        if under_drops {
            let _ = std::fs::remove_dir(dir);
        }
    }
}
