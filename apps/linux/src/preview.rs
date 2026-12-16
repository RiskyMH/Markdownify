use gtk::gio::prelude::*;
use gtk::prelude::*;
use libadwaita::prelude::*;
use std::path::Path;
use std::time::Instant;

use crate::highlight::*;
use crate::job::*;
use crate::selection::*;
use crate::state::*;

pub(crate) fn set_toolbar_for_selection(ui: &UiRefs, state: &State) {
    let has = state
        .selected
        .map(|i| i < state.jobs.len())
        .unwrap_or(false);
    ui.save_button.set_sensitive(has);
    ui.act_save.set_enabled(has);
    ui.act_copy.set_enabled(has);
    let job = state.selected.and_then(|i| state.jobs.get(i));
    let reflow_sensitive = job.map(|j| !j.is_folder).unwrap_or(false);
    ui.act_reflow.set_enabled(reflow_sensitive);
    // Sync the checkable menu item: SimpleAction::set_state does not emit
    // change-state, so this cannot retrigger the reflow handler.
    let on = reflow_sensitive && job.map(|j| j.reflowed).unwrap_or(false);
    let current = ui
        .act_reflow
        .state()
        .and_then(|v| v.get::<bool>())
        .unwrap_or(false);
    if current != on {
        ui.act_reflow.set_state(&on.to_variant());
    }
}

/// Sync the detail-header running indicators: spinner while any selected
/// job is converting, Stop button while there is something to stop.
/// (No status-bar footer: per-row status text and failure toasts cover
/// the rest.)
pub(crate) fn refresh_status_bottom(ui: &UiRefs, state: &State) {
    let picked = picked_indices(ui, state);
    let detail = detail_indices(state, &picked);
    let spinning = detail
        .iter()
        .any(|&i| state.jobs[i].is_running || state.jobs[i].pending_start);
    ui.spinner.set_visible(spinning);
    if spinning {
        ui.spinner.start();
    } else {
        ui.spinner.stop();
    }
    // Stop follows the context menu's pause rule: only unfinished work that
    // is running or queued to start. Paused jobs resume from the menu.
    let show_stop = detail.iter().any(|&i| state.jobs[i].is_pausable());
    ui.cancel_button.set_visible(show_stop);
    set_toolbar_for_selection(ui, state);
}

pub(crate) fn pdf_thumbnail_pixbuf(path: &Path) -> Option<gtk::gdk_pixbuf::Pixbuf> {
    let file = gtk::gio::File::for_path(path);
    let info = file
        .query_info(
            "thumbnail::path",
            gtk::gio::FileQueryInfoFlags::NONE,
            None::<&gtk::gio::Cancellable>,
        )
        .ok()?;
    let thumb = info.attribute_string("thumbnail::path")?;
    if thumb.is_empty() {
        return None;
    }
    gtk::gdk_pixbuf::Pixbuf::from_file_at_size(thumb.as_str(), 420, -1).ok()
}

pub(crate) fn clear_box(b: &gtk::Box) {
    while let Some(child) = b.first_child() {
        b.remove(&child);
    }
}

/// Engine row: show it only when the core named a real engine (an OS or
/// third-party adapter). The default built-in Rust parsers report no label,
/// so the row is hidden for them instead of inventing a placeholder.
fn set_engine_row(ui: &UiRefs, value: Option<&str>) {
    // Hide the row instead of removing it from the group: the metadata list
    // keeps a stable identity and order.
    let Some(text) = value else {
        ui.insp_engine_row.set_subtitle("");
        ui.insp_engine_row.set_tooltip_text(None);
        ui.insp_engine_row.set_visible(false);
        return;
    };
    ui.insp_engine_row.set_subtitle(text);
    // The row is capped to one line; keep the full value reachable.
    ui.insp_engine_row.set_tooltip_text(Some(text));
    ui.insp_engine_row.set_visible(true);
}

/// "1 file selected" / "N files selected": the count is user-facing, so the
/// singular must not read "1 files".
fn selected_files_label(n: usize) -> String {
    if n == 1 {
        "1 file selected".to_string()
    } else {
        format!("{n} files selected")
    }
}

pub(crate) fn refresh_inspector(ui: &UiRefs, state: &State) {
    let picked = picked_indices(ui, state);
    let detail = detail_indices(state, &picked);
    let primary = state.selected.and_then(|i| state.jobs.get(i));

    // Multi-selection summary (but a single folder shows the folder).
    if picked.len() > 1 {
        ui.insp_title.set_text(&selected_files_label(detail.len()));
        ui.insp_caption
            .set_text("Copy and Save act on the whole selection.");
        ui.insp_caption.set_visible(true);
        let size_text = |bytes: u64| {
            let text = format_size(bytes);
            if text.is_empty() {
                "—".to_string()
            } else {
                text
            }
        };
        let first_kind = state.jobs[detail[0]].kind_label();
        ui.insp_kind_row.set_subtitle(
            if detail
                .iter()
                .all(|&i| state.jobs[i].kind_label() == first_kind)
            {
                first_kind
            } else {
                "Mixed"
            },
        );
        let mut exts: Vec<String> = detail
            .iter()
            .filter_map(|&i| {
                let ext = state.jobs[i].extension().to_uppercase();
                (!ext.is_empty()).then_some(ext)
            })
            .collect();
        exts.sort();
        exts.dedup();
        ui.insp_format_row.set_subtitle(match exts.as_slice() {
            [one] => one.as_str(),
            _ => "Mixed",
        });
        let total_size: u64 = detail.iter().map(|&i| state.jobs[i].size_bytes).sum();
        // Size/Format fall back to an em dash. The Engine row appears only
        // when every selected job reported a real engine; otherwise it is
        // hidden (the default Rust parser has no label to show).
        let mut engines: Vec<Option<String>> = detail
            .iter()
            .map(|&i| state.jobs[i].engine_display())
            .collect();
        let engine_text = if engines.iter().any(Option::is_none) {
            None
        } else {
            let first = engines[0].take();
            match first {
                Some(first)
                    if engines[1..]
                        .iter()
                        .all(|e| e.as_deref() == Some(first.as_str())) =>
                {
                    Some(first)
                }
                Some(_) => Some("Mixed".to_string()),
                None => None,
            }
        };
        set_engine_row(ui, engine_text.as_deref());
        let chars: usize = detail
            .iter()
            .map(|&i| state.jobs[i].output.chars().count())
            .sum();
        let words: usize = detail.iter().map(|&i| state.jobs[i].word_count).sum();
        ui.insp_chars_row.set_subtitle(&chars.to_string());
        ui.insp_words_row.set_subtitle(&words.to_string());
        ui.insp_size_row.set_subtitle(&size_text(total_size));
        ui.insp_activity.set_text("");
        ui.insp_activity_group.set_visible(false);
        // Rebuild the preview area only when entering this state; this fn
        // runs on every streaming snapshot.
        if *ui.last_preview_key.borrow() != PreviewKey::Multi {
            *ui.last_preview_key.borrow_mut() = PreviewKey::Multi;
            clear_box(&ui.insp_preview_box);
            let img = gtk::Image::from_icon_name("document-open-symbolic");
            img.set_pixel_size(48);
            ui.insp_preview_box.append(&img);
        }
        return;
    }

    let Some(job) = primary else {
        ui.insp_title.set_text("No file selected");
        ui.insp_caption.set_text("");
        ui.insp_caption.set_visible(false);
        ui.insp_kind_row.set_subtitle("—");
        ui.insp_format_row.set_subtitle("—");
        set_engine_row(ui, None);
        ui.insp_chars_row.set_subtitle("—");
        ui.insp_words_row.set_subtitle("—");
        ui.insp_size_row.set_subtitle("—");
        ui.insp_activity.set_text("");
        ui.insp_activity_group.set_visible(false);
        if *ui.last_preview_key.borrow() != PreviewKey::None {
            *ui.last_preview_key.borrow_mut() = PreviewKey::None;
            clear_box(&ui.insp_preview_box);
        }
        return;
    };

    ui.insp_title.set_text(&job.display_name());
    let size_str = format_size(job.size_bytes);
    let caption = if size_str.is_empty() {
        job.kind_label().to_string()
    } else {
        format!("{} · {}", job.kind_label(), size_str)
    };
    ui.insp_caption.set_text(&caption);
    ui.insp_caption.set_visible(!caption.is_empty());
    ui.insp_kind_row.set_subtitle(job.kind_label());
    let ext = job.extension();
    let format_text = if ext.is_empty() {
        "—".to_string()
    } else {
        ext.to_uppercase()
    };
    ui.insp_format_row.set_subtitle(&format_text);
    set_engine_row(ui, job.engine_display().as_deref());
    ui.insp_chars_row
        .set_subtitle(&job.output.chars().count().to_string());
    ui.insp_words_row.set_subtitle(&job.word_count.to_string());
    ui.insp_size_row.set_subtitle(if size_str.is_empty() {
        "—"
    } else {
        &size_str
    });
    if job.log.is_empty() {
        ui.insp_activity.set_text("");
        ui.insp_activity_group.set_visible(false);
    } else {
        let start = job.log.len().saturating_sub(30);
        ui.insp_activity.set_text(&job.log[start..].join("\n"));
        ui.insp_activity_group.set_visible(true);
    }
    // Preview area: rebuild only when the target file changes.
    let key = PreviewKey::Job(job.path.to_string_lossy().into_owned());
    if *ui.last_preview_key.borrow() != key {
        *ui.last_preview_key.borrow_mut() = key;
        clear_box(&ui.insp_preview_box);
        if job.is_folder {
            let img = gtk::Image::from_icon_name("folder");
            img.set_pixel_size(48);
            ui.insp_preview_box.append(&img);
        } else if job.is_video() || job.is_audio() {
            let file = gtk::gio::File::for_path(&job.path);
            let media = gtk::MediaFile::for_file(&file);
            if job.is_video() {
                let pic = gtk::Picture::new();
                pic.set_paintable(Some(&media));
                pic.set_size_request(-1, 180);
                ui.insp_preview_box.append(&pic);
            }
            let controls = gtk::MediaControls::new(Some(&media));
            ui.insp_preview_box.append(&controls);
        } else if job.is_image() {
            match gtk::gdk_pixbuf::Pixbuf::from_file_at_size(&job.path, 420, -1) {
                Ok(pix) => {
                    let pic = gtk::Picture::for_paintable(&gtk::gdk::Texture::for_pixbuf(&pix));
                    ui.insp_preview_box.append(&pic);
                }
                Err(_) => {
                    let img = gtk::Image::from_icon_name(job.icon_name());
                    img.set_pixel_size(48);
                    ui.insp_preview_box.append(&img);
                }
            }
        } else if job.is_pdf() {
            match pdf_thumbnail_pixbuf(&job.path) {
                Some(pix) => {
                    let pic = gtk::Picture::for_paintable(&gtk::gdk::Texture::for_pixbuf(&pix));
                    ui.insp_preview_box.append(&pic);
                }
                None => {
                    let img = gtk::Image::from_icon_name(job.icon_name());
                    img.set_pixel_size(48);
                    ui.insp_preview_box.append(&img);
                }
            }
        } else {
            let img = gtk::Image::from_icon_name(job.icon_name());
            img.set_pixel_size(48);
            ui.insp_preview_box.append(&img);
        }
    }
}

/// Streaming snapshots arrive per batch and call this instead of
/// refresh_inspector directly: rebuilding the inspector is O(n) in the
/// output length (char count, log joins), so doing it for every batch
/// would make a long conversion O(n²). Throttle to the same cadence as
/// the preview sync; selection/terminal paths call refresh_inspector
/// directly so they stay immediate.
pub(crate) fn refresh_inspector_throttled(ui: &UiRefs, state: &State) {
    if let Some(last) = ui.last_inspector_sync.get() {
        if last.elapsed() < crate::STREAM_SYNC_INTERVAL {
            return;
        }
    }
    ui.last_inspector_sync.set(Some(Instant::now()));
    // The summary rows show live subtitles/counts: refresh their values on
    // the same throttled cadence as the inspector while it is visible.
    if ui.summary_container.is_visible() {
        let picked = picked_indices(ui, state);
        let detail = detail_indices(state, &picked);
        if detail.len() > MULTI_SUMMARY_THRESHOLD {
            update_multi_summary(ui, state, &detail);
        }
    }
    refresh_inspector(ui, state);
}

/// More than this many detail jobs: the macOS multi-selection design
/// switches from stacked previews to a summary list. Copy/Save still act on
/// every selected job (they never read this view).
const MULTI_SUMMARY_THRESHOLD: usize = 8;

/// Fill the summary list for a many-file selection. Items are lightweight
/// values (icon, name, live subtitle, character count), not full previews;
/// the lazy GtkListView only builds widgets for the rows on screen.
fn update_multi_summary(ui: &UiRefs, state: &State, detail: &[usize]) {
    let n = detail.len();
    ui.summary_header
        .set_text(&format!("{}.", selected_files_label(n)));
    let items: Vec<SummaryItem> = detail
        .iter()
        .filter_map(|&idx| {
            let job = state.jobs.get(idx)?;
            Some(SummaryItem {
                icon: job.icon_name(),
                name: job.display_name(),
                subtitle: job.row_subtitle(),
                chars: format!("{} characters", job.output.chars().count()),
            })
        })
        .collect();
    // Take the previous values out (no clone) and release the borrow before
    // touching the ListStore: splicing emits GTK signals, and a re-entrant
    // refresh must never hit a held RefCell borrow.
    let previous = std::mem::take(&mut *ui.summary_snapshot.borrow_mut());
    if previous.len() != items.len() {
        let objects: Vec<gtk::glib::BoxedAnyObject> = items
            .iter()
            .cloned()
            .map(gtk::glib::BoxedAnyObject::new)
            .collect();
        ui.summary_store
            .splice(0, ui.summary_store.n_items(), &objects);
    } else {
        // Replace only the changed runs: the ListView rebinds just those
        // rows, so a percent tick does not churn the whole selection.
        let mut i = 0;
        while i < items.len() {
            if previous[i] == items[i] {
                i += 1;
                continue;
            }
            let start = i;
            while i < items.len() && previous[i] != items[i] {
                i += 1;
            }
            let objects: Vec<gtk::glib::BoxedAnyObject> = items[start..i]
                .iter()
                .cloned()
                .map(gtk::glib::BoxedAnyObject::new)
                .collect();
            ui.summary_store
                .splice(start as u32, (i - start) as u32, &objects);
        }
    }
    *ui.summary_snapshot.borrow_mut() = items;
}

pub(crate) fn refresh_preview(ui: &UiRefs, state: &State) {
    ui.sidebar_stack
        .set_visible_child_name(if state.jobs.is_empty() {
            "empty"
        } else {
            "list"
        });
    let picked = picked_indices(ui, state);
    let detail = detail_indices(state, &picked);
    // Error footer under the preview: a failed job's message must not be
    // visible only as a (possibly clipped) sidebar subtitle.
    let error_text = {
        let errors: Vec<&str> = detail
            .iter()
            .filter_map(|&i| {
                let job = &state.jobs[i];
                (job.is_error && !job.status.is_empty()).then_some(job.status.as_str())
            })
            .collect();
        match errors.len() {
            0 => None,
            1 if detail.len() == 1 => Some(errors[0].to_string()),
            n => Some(format!(
                "{} of {} files failed · {}",
                n,
                detail.len(),
                errors[0]
            )),
        }
    };
    match error_text {
        Some(text) => {
            ui.error_banner.set_title(&text);
            ui.error_banner.set_revealed(true);
        }
        None => ui.error_banner.set_revealed(false),
    }
    // Detail header title follows the selection (GNOME split-view pattern).
    if detail.len() > 1 {
        ui.detail_title
            .set_title(&selected_files_label(detail.len()));
    } else if let Some(&i) = detail.first() {
        ui.detail_title.set_title(&state.jobs[i].display_name());
    } else {
        // Nothing selected: keep the detail header untitled instead of
        // repeating the app name already shown on the sidebar.
        ui.detail_title.set_title("");
    }
    let on_detail = ui
        .nav_view
        .visible_page()
        .map(|p| p == ui.detail_page)
        .unwrap_or(false);
    if detail.is_empty() {
        ui.summary_container.set_visible(false);
        ui.editor_scroll.set_visible(true);
        // Don't keep the last removed job's text in the buffer.
        ui.buffer.set_text("");
        ui.buffer_job.set(None);
        ui.buffer_synced.set(0);
        if on_detail {
            ui.nav_view.pop_to_tag("home");
        }
        if ui.split_view.is_collapsed() {
            ui.split_view.set_show_content(false);
        }
        refresh_status_bottom(ui, state);
        refresh_inspector(ui, state);
        return;
    }
    // NOTE: refresh_preview NEVER pushes the detail page. Navigation
    // to Detail happens only via try_push_detail (row activation /
    // plain click), so selection changes (Ctrl/Shift toggles,
    // streaming updates, picker auto-select) update content in place
    // without fighting the user's current page, and startup stays on Home.
    if detail.len() > 1 {
        if detail.len() > MULTI_SUMMARY_THRESHOLD {
            // More than eight: ONLY the summary view (macOS design).
            // Stacking every document here would lay out all of them.
            ui.editor_scroll.set_visible(false);
            ui.summary_container.set_visible(true);
            update_multi_summary(ui, state, &detail);
            ui.buffer_job.set(None);
        } else {
            ui.summary_container.set_visible(false);
            ui.editor_scroll.set_visible(true);
            // Combined preview, plain (no highlight).
            ui.buffer.set_text(&combined_text(state, &detail));
            apply_body_font(&ui.buffer, &ui.tags);
            ui.buffer_job.set(None);
        }
    } else {
        ui.summary_container.set_visible(false);
        ui.editor_scroll.set_visible(true);
        let job = &state.jobs[detail[0]];
        ui.buffer.set_text(&job.output);
        apply_body_font(&ui.buffer, &ui.tags);
        // Record what the buffer now holds so streaming deltas can
        // append only the suffix instead of re-copying everything.
        ui.buffer_job.set(Some(detail[0]));
        ui.buffer_synced.set(job.output.len());
        if !(job.is_running
            || job.pending_start
            || job.is_plain_text_source()
            || job.output.chars().count() > HIGHLIGHT_SKIP_CHARS)
        {
            apply_highlight(&ui.buffer, &ui.tags, &job.output);
        }
    }
    refresh_status_bottom(ui, state);
    refresh_inspector(ui, state);
}

/// Push the detail page (the ONLY navigation path to it) and refresh
/// its content. Returns false without doing anything if `state` is
/// mutably borrowed right now (e.g. re-entered from a refresh on the
/// stack); callers should retry from an idle callback.
pub(crate) fn try_push_detail(
    ui: &std::rc::Rc<UiRefs>,
    state: &std::rc::Rc<std::cell::RefCell<State>>,
) -> bool {
    let Ok(st) = state.try_borrow() else {
        return false;
    };
    let picked = picked_indices(ui, &st);
    if detail_indices(&st, &picked).is_empty() {
        return true;
    }
    drop(st);
    let on_detail = ui
        .nav_view
        .visible_page()
        .map(|p| p == ui.detail_page)
        .unwrap_or(false);
    if !on_detail {
        ui.nav_view.push(&ui.detail_page);
    }
    if ui.split_view.is_collapsed() {
        ui.split_view.set_show_content(true);
    }
    refresh_preview(ui, &state.borrow());
    true
}

pub(crate) fn apply_search(ui: &UiRefs, state: &State) {
    let q = state.search_text.trim().to_ascii_lowercase();
    if q.is_empty() {
        for i in 0..state.jobs.len() {
            if let Some(row) = ui.list_box.row_at_index(i as i32) {
                row.set_visible(true);
            }
        }
        return;
    }
    // One pass over the jobs instead of rescanning every folder's children
    // for each row: lower-case each name once, then propagate a child's
    // match up to its folder and a folder's match down to its children
    // while deciding visibility.
    let name_match: Vec<bool> = state
        .jobs
        .iter()
        .map(|j| j.display_name().to_ascii_lowercase().contains(&q))
        .collect();
    let mut folder_has_match = vec![false; state.jobs.len()];
    for (i, job) in state.jobs.iter().enumerate() {
        // Only leaf children count, matching children_indices: a folder
        // row is not a "child match" for its parent folder.
        if name_match[i] && !job.is_folder {
            if let Some(p) = job.parent_idx {
                if let Some(slot) = folder_has_match.get_mut(p) {
                    *slot = true;
                }
            }
        }
    }
    for (i, job) in state.jobs.iter().enumerate() {
        let Some(row) = ui.list_box.row_at_index(i as i32) else {
            continue;
        };
        let parent_match = job
            .parent_idx
            .and_then(|p| name_match.get(p))
            .copied()
            .unwrap_or(false);
        let visible = name_match[i] || (job.is_folder && folder_has_match[i]) || parent_match;
        row.set_visible(visible);
    }
}

pub(crate) fn select_indices(ui: &UiRefs, indices: &[usize]) {
    ui.list_box.unselect_all();
    for &i in indices {
        if let Some(row) = ui.list_box.row_at_index(i as i32) {
            ui.list_box.select_row(Some(&row));
        }
    }
}
