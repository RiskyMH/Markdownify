use gtk::glib;
use gtk::prelude::*;
use libadwaita as adw;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use markdownify_core::{FileClass, JobState};

use crate::job::*;
use crate::preview::*;
use crate::selection::*;
use crate::state::*;

pub(crate) fn add_job_row(
    state: &Rc<RefCell<State>>,
    list_box: &gtk::ListBox,
    name: &str,
    icon_name: &str,
    indent: bool,
) -> usize {
    // Fixed icon gutter: a 24px slot holding the centered 20px icon.
    // Folder children indent the WHOLE row content by one uniform
    // 24px step (same base padding), so icons form a straight column
    // per depth and both text lines share that depth's text start.
    let hbox = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    // Compact single/two-line rows, vertically centered like the macOS
    // sidebar (the icon and text share the row's middle, not its top).
    hbox.set_margin_top(4);
    hbox.set_margin_bottom(4);
    hbox.set_valign(gtk::Align::Center);
    if indent {
        hbox.set_margin_start(24);
    }
    let icon_slot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    icon_slot.set_size_request(24, -1);
    let img = gtk::Image::from_icon_name(icon_name);
    img.set_pixel_size(20);
    img.set_halign(gtk::Align::Center);
    img.set_valign(gtk::Align::Center);
    icon_slot.append(&img);
    hbox.append(&icon_slot);
    let row_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
    row_box.set_valign(gtk::Align::Center);
    row_box.set_hexpand(true);
    let name_label = gtk::Label::new(Some(name));
    // Fill + ellipsize (not Start): a Start-aligned label keeps its natural
    // width, which is exactly what widened the pane. One fixed-width line
    // per row instead; the tooltip keeps the full name readable.
    name_label.set_halign(gtk::Align::Fill);
    name_label.set_xalign(0.0);
    name_label.set_hexpand(true);
    name_label.set_ellipsize(gtk::pango::EllipsizeMode::End);
    name_label.set_wrap(false);
    name_label.set_single_line_mode(true);
    name_label.set_tooltip_text(Some(name));
    let status_label = gtk::Label::new(None);
    status_label.set_halign(gtk::Align::Fill);
    status_label.set_xalign(0.0);
    status_label.set_ellipsize(gtk::pango::EllipsizeMode::End);
    status_label.set_wrap(false);
    status_label.set_single_line_mode(true);
    status_label.add_css_class("caption");
    row_box.append(&name_label);
    row_box.append(&status_label);
    hbox.append(&row_box);
    // Trailing badge on the right: size for files, percent while running,
    // and the file count for idle folders. Fixed-content label so the
    // expanding text column never squeezes it.
    let badge_label = gtk::Label::new(None);
    badge_label.set_halign(gtk::Align::End);
    badge_label.set_valign(gtk::Align::Center);
    badge_label.set_ellipsize(gtk::pango::EllipsizeMode::End);
    badge_label.set_single_line_mode(true);
    badge_label.add_css_class("caption");
    badge_label.add_css_class("dim-label");
    hbox.append(&badge_label);
    let row = gtk::ListBoxRow::new();
    row.set_child(Some(&hbox));
    list_box.append(&row);
    let mut st = state.borrow_mut();
    let idx = st.jobs.len() - 1;
    let subtitle = st.jobs[idx].row_subtitle();
    status_label.set_text(&subtitle);
    // An empty subtitle must not reserve a second line: collapse it so a
    // one-line row stays one line and the name is centered.
    status_label.set_visible(!subtitle.is_empty());
    st.status_labels.push(status_label);
    st.row_badges.push(badge_label);
    sync_row_badge(&st, idx);
    idx
}

pub(crate) fn start_file_job(
    ui: &Rc<UiRefs>,
    state: &Rc<RefCell<State>>,
    path: PathBuf,
    is_temp_source: bool,
    select: bool,
) -> usize {
    let reflow_default = state.borrow().settings.reflow_by_default;
    let job = new_job(
        path.clone(),
        None,
        None,
        false,
        "Starting…",
        true,
        false,
        is_temp_source,
        reflow_default,
    );
    let name = job.display_name();
    let icon = job.icon_name().to_string();
    state.borrow_mut().jobs.push(job);
    let idx = add_job_row(state, &ui.list_box, &name, &icon, false);
    let core_id = markdownify_core::start_conversion(path);
    state.borrow_mut().jobs[idx].core_id = Some(core_id);
    if select {
        select_indices(ui, &[idx]);
        // A newly added file should be the visible one, not just a selected
        // row: open it in the detail pane like the other platforms.
        let _ = try_push_detail(ui, state);
    } else {
        refresh_preview(ui, &state.borrow());
    }
    idx
}

pub(crate) fn start_folder_job(
    ui: &Rc<UiRefs>,
    state: &Rc<RefCell<State>>,
    folder: PathBuf,
) -> usize {
    let folder_job = new_job(
        folder.clone(),
        None,
        None,
        true,
        "Converting folder…",
        true,
        false,
        false,
        false,
    );
    let fname = folder_job.display_name();
    // The scan reports back later, after removals may have shifted indices
    // or a second import of the same folder added another row: resolve the
    // result by this stable id, never by path.
    let folder_uid = folder_job.uid;
    state.borrow_mut().jobs.push(folder_job);
    let folder_idx = add_job_row(state, &ui.list_box, &fname, "folder", false);

    // Walk the tree on a background thread: a deep folder is thousands
    // of read_dir/stat calls and would freeze the GTK main loop. Rows are
    // added on the main thread when the scan reports. The core walk skips
    // hidden entries, breaks symlink cycles and returns each path already
    // classified. It has no cancel flag: removing the folder row while the
    // scan runs drops the result in add_folder_children, which is the
    // intended cancellation of effects.
    let (tx, mut rx) =
        futures_channel::mpsc::unbounded::<Result<Vec<(PathBuf, FileClass)>, String>>();
    let scan_root = folder.clone();
    std::thread::spawn(move || {
        let mut files: Vec<(PathBuf, FileClass)> = Vec::new();
        let scanned = markdownify_core::scan_folder(&scan_root, &mut |relative, class| {
            files.push((relative.to_path_buf(), *class));
        });
        if scanned.is_ok() {
            files.sort_by(|a, b| a.0.cmp(&b.0));
        }
        let _ = tx.unbounded_send(scanned.map(|_| files));
    });
    let ui_c = ui.clone();
    let state_c = state.clone();
    glib::MainContext::default().spawn_local(async move {
        use futures_util::StreamExt;
        match rx.next().await {
            Some(Ok(files)) => add_folder_children(&ui_c, &state_c, &folder, folder_uid, files),
            Some(Err(error)) => {
                ui_c.toast(&format!("Could not read {}: {}", folder.display(), error));
                // Drop the folder row: an empty folder that looks finished
                // would misrepresent a scan that failed.
                let idx = state_c
                    .borrow()
                    .jobs
                    .iter()
                    .position(|j| j.uid == folder_uid);
                if let Some(idx) = idx {
                    remove_indices(&ui_c, &state_c, &[idx]);
                }
            }
            None => {}
        }
    });
    select_indices(ui, &[folder_idx]);
    let _ = try_push_detail(ui, state);
    folder_idx
}

/// Add the scanned children of a folder job. Runs on the main thread
/// after the background walk; if the folder row is gone (or replaced) by
/// then, the scan is dropped instead of resurrecting children with a
/// stale parent index.
fn add_folder_children(
    ui: &Rc<UiRefs>,
    state: &Rc<RefCell<State>>,
    folder: &Path,
    folder_uid: u64,
    files: Vec<(PathBuf, FileClass)>,
) {
    // Re-resolve the row by its stable id: removals during the scan shift
    // indices, and the same folder may have been imported again, so neither
    // the captured index nor the path identifies this scan's parent.
    let (folder_idx, reflow_default, folder_paused) = {
        let st = state.borrow();
        let Some(found) = st.jobs.iter().position(|j| j.uid == folder_uid) else {
            return;
        };
        (
            found,
            st.settings.reflow_by_default,
            st.jobs[found].is_paused,
        )
    };
    let mut to_start: Vec<usize> = Vec::new();
    for (relative, class) in files {
        let path = folder.join(&relative);
        let rel = relative.to_string_lossy().replace('\\', "/");
        if class.supported {
            let child = new_job(
                path,
                Some(rel.clone()),
                Some(folder_idx),
                false,
                "Queued",
                false,
                true,
                false,
                reflow_default,
            );
            let icon = child.icon_name().to_string();
            state.borrow_mut().jobs.push(child);
            let idx = add_job_row(state, &ui.list_box, &rel, &icon, true);
            to_start.push(idx);
        } else {
            let mut child = new_job(
                path,
                Some(rel.clone()),
                Some(folder_idx),
                false,
                "Skipped - unsupported type",
                false,
                false,
                false,
                false,
            );
            child.output = "Skipped - unsupported file type.".to_string();
            child.finished = true;
            child.is_skipped = true;
            let icon = child.icon_name().to_string();
            state.borrow_mut().jobs.push(child);
            let _ = add_job_row(state, &ui.list_box, &rel, &icon, true);
        }
    }
    // Start all queued children; the core scheduler throttles. A folder
    // paused while the scan is in flight leaves them pending so a resume
    // pumps them instead of running children under a pause; the same holds
    // for a child paused individually.
    if !folder_paused {
        let mut st = state.borrow_mut();
        let paths: Vec<PathBuf> = to_start.iter().map(|&i| st.jobs[i].path.clone()).collect();
        for (k, &idx) in to_start.iter().enumerate() {
            if st.jobs[idx].is_paused {
                continue;
            }
            st.jobs[idx].pending_start = false;
            st.jobs[idx].is_running = true;
            st.jobs[idx].status = "Starting…".to_string();
            sync_row_subtitle(&st, idx);
            sync_row_badge(&st, idx);
            let cid = markdownify_core::start_conversion(paths[k].clone());
            st.jobs[idx].core_id = Some(cid);
        }
    }
    {
        let mut st = state.borrow_mut();
        update_folder_status(&mut st, folder_idx);
    }
    apply_search(ui, &state.borrow());
    refresh_preview(ui, &state.borrow());
}

// Pause / resume (folder cascades)

pub(crate) fn pause_job(ui: &UiRefs, state: &Rc<RefCell<State>>, idx: usize) {
    let mut st = state.borrow_mut();
    if idx >= st.jobs.len() {
        return;
    }
    if st.jobs[idx].is_folder {
        st.jobs[idx].is_paused = true;
        let kids = children_indices(&st, idx);
        drop(st);
        for k in kids {
            let running = state
                .borrow()
                .jobs
                .get(k)
                .map(|j| j.is_running || j.pending_start)
                .unwrap_or(false);
            if running {
                pause_job(ui, state, k);
            }
        }
        let mut st = state.borrow_mut();
        update_folder_status(&mut st, idx);
        drop(st);
        refresh_preview(ui, &state.borrow());
        return;
    }
    let checkpointable = st.jobs[idx].is_checkpointable();
    st.jobs[idx].is_paused = true;
    st.jobs[idx].is_running = false;
    st.jobs[idx].status = if checkpointable {
        "Paused".into()
    } else {
        "Stopped".into()
    };
    let core_id = st.jobs[idx].core_id;
    let parent = st.jobs[idx].parent_idx;
    sync_row_subtitle(&st, idx);
    sync_row_badge(&st, idx);
    drop(st);
    if let Some(cid) = core_id {
        if checkpointable {
            markdownify_core::pause_conversion(cid);
        } else {
            markdownify_core::cancel_conversion(cid);
        }
    }
    if let Some(p) = parent {
        let mut st = state.borrow_mut();
        update_folder_status(&mut st, p);
    }
    refresh_preview(ui, &state.borrow());
}

pub(crate) fn resume_job(ui: &UiRefs, state: &Rc<RefCell<State>>, idx: usize) {
    let mut st = state.borrow_mut();
    if idx >= st.jobs.len() {
        return;
    }
    // Succeeded is a terminal state: un-pausing it must not restart the
    // conversion. `status` is display text (a phase label can also read
    // "Done"), so branch on the core's enum instead.
    if st.jobs[idx].is_running || st.jobs[idx].core_state == Some(JobState::Succeeded) {
        st.jobs[idx].is_paused = false;
        drop(st);
        refresh_preview(ui, &state.borrow());
        return;
    }
    if st.jobs[idx].is_folder {
        st.jobs[idx].is_paused = false;
        let kids = children_indices(&st, idx);
        drop(st);
        for k in kids {
            let paused = state
                .borrow()
                .jobs
                .get(k)
                .map(|j| j.is_paused)
                .unwrap_or(false);
            if paused {
                resume_job(ui, state, k);
            }
        }
        // start any still-pending children
        pump_folder(ui, state, idx);
        refresh_preview(ui, &state.borrow());
        return;
    }
    let checkpointable = st.jobs[idx].is_checkpointable();
    let pending = st.jobs[idx].pending_start;
    let core_id = st.jobs[idx].core_id;
    let path = st.jobs[idx].path.clone();
    let parent = st.jobs[idx].parent_idx;
    st.jobs[idx].is_paused = false;
    st.jobs[idx].is_running = true;
    st.jobs[idx].finished = false;
    if pending {
        st.jobs[idx].pending_start = false;
        st.jobs[idx].status = "Starting…".into();
        drop(st);
        let cid = markdownify_core::start_conversion(path);
        let mut st = state.borrow_mut();
        st.jobs[idx].core_id = Some(cid);
    } else if checkpointable {
        if let Some(cid) = core_id {
            st.jobs[idx].status = "Converting…".into();
            drop(st);
            markdownify_core::resume_conversion(cid);
            let mut st = state.borrow_mut();
            sync_row_subtitle(&st, idx);
            sync_row_badge(&st, idx);
            if let Some(p) = parent {
                update_folder_status(&mut st, p);
            }
            drop(st);
            refresh_preview(ui, &state.borrow());
            return;
        } else {
            st.jobs[idx].status = "Resuming…".into();
            drop(st);
            let cid = markdownify_core::start_conversion(path);
            state.borrow_mut().jobs[idx].core_id = Some(cid);
        }
    } else {
        st.jobs[idx].resume_clear = true;
        st.jobs[idx].status = "Resuming…".into();
        drop(st);
        let cid = markdownify_core::start_conversion(path);
        state.borrow_mut().jobs[idx].core_id = Some(cid);
    }
    {
        let mut st = state.borrow_mut();
        sync_row_subtitle(&st, idx);
        sync_row_badge(&st, idx);
        if let Some(p) = parent {
            update_folder_status(&mut st, p);
        }
    }
    refresh_preview(ui, &state.borrow());
}

pub(crate) fn pump_folder(ui: &UiRefs, state: &Rc<RefCell<State>>, folder_idx: usize) {
    let (folder_paused, kids) = {
        let st = state.borrow();
        if folder_idx >= st.jobs.len() {
            return;
        }
        (
            st.jobs[folder_idx].is_paused,
            children_indices(&st, folder_idx),
        )
    };
    if folder_paused {
        return;
    }
    for k in kids {
        let (pending, paused) = {
            let st = state.borrow();
            (st.jobs[k].pending_start, st.jobs[k].is_paused)
        };
        if pending && !paused {
            resume_job(ui, state, k);
        }
    }
    let mut st = state.borrow_mut();
    update_folder_status(&mut st, folder_idx);
}

pub(crate) fn remove_indices(ui: &Rc<UiRefs>, state: &Rc<RefCell<State>>, raw: &[usize]) {
    let old_selected = state.borrow().selected;
    // Expand folders to children, dedupe, sort descending.
    let mut all: Vec<usize> = Vec::new();
    {
        let st = state.borrow();
        for &i in raw {
            if let Some(job) = st.jobs.get(i) {
                if job.is_folder {
                    for k in children_indices(&st, i) {
                        if !all.contains(&k) {
                            all.push(k);
                        }
                    }
                }
                if !all.contains(&i) {
                    all.push(i);
                }
            }
        }
    }
    all.sort_unstable();
    all.dedup();
    let removed_asc = all.clone();
    all.reverse();
    for idx in &all {
        let idx = *idx;
        let removed = {
            let mut st = state.borrow_mut();
            if idx >= st.jobs.len() {
                continue;
            }
            let job = &st.jobs[idx];
            // The core drives state: cancel (terminal transition) and
            // forget (drop the retained output) for this conversion. Any
            // terminal batch still in flight finds no job by core_id and
            // is dropped by handle_job_snapshot.
            if let Some(cid) = job.core_id {
                markdownify_core::cancel_conversion(cid);
                markdownify_core::forget_conversion(cid);
            }
            cleanup_temp(job);
            st.jobs.remove(idx);
            if idx < st.status_labels.len() {
                st.status_labels.remove(idx);
            }
            if idx < st.row_badges.len() {
                st.row_badges.remove(idx);
            }
            true
        };
        if removed {
            if let Some(row) = ui.list_box.row_at_index(idx as i32) {
                ui.list_box.remove(&row);
            }
        }
    }
    {
        // Removing jobs shifts every later index: remap the surviving
        // jobs' parent_idx (still pre-removal values) and the selection
        // through the removed set, otherwise folder children orphan onto
        // the wrong parent and the inspector/status point at the job that
        // slid into the stale index. Prefer the list's live selection
        // (GTK tracks the selected row object across removals).
        let remap = |old: usize| -> Option<usize> {
            if removed_asc.contains(&old) {
                None
            } else {
                Some(old - removed_asc.iter().take_while(|&&r| r < old).count())
            }
        };
        let mut st = state.borrow_mut();
        for job in st.jobs.iter_mut() {
            job.parent_idx = job.parent_idx.and_then(remap);
        }
        let list_sel = ui
            .list_box
            .selected_rows()
            .first()
            .map(|r| r.index() as usize)
            .filter(|&i| i < st.jobs.len());
        st.selected = list_sel.or_else(|| match old_selected {
            Some(sel) => match remap(sel) {
                Some(n) => Some(n),
                None if st.jobs.is_empty() => None,
                None => Some(st.jobs.len() - 1),
            },
            None => None,
        });
    }
    apply_search(ui, &state.borrow());
    refresh_preview(ui, &state.borrow());
}

pub(crate) fn context_targets(ui: &UiRefs, state: &State, clicked: usize) -> Vec<usize> {
    let picked = picked_indices(ui, state);
    if picked.contains(&clicked) && picked.len() > 1 {
        picked
    } else {
        vec![clicked]
    }
}

pub(crate) fn set_reflowed(ui: &UiRefs, state: &Rc<RefCell<State>>, targets: &[usize], on: bool) {
    let mut st = state.borrow_mut();
    for &i in targets {
        if let Some(job) = st.jobs.get_mut(i) {
            if job.is_folder {
                continue;
            }
            job.reflowed = on;
            if on {
                if job.raw_output.is_none() {
                    // The current output is the un-reflowed text: keep
                    // it as the source once instead of storing a second
                    // identical copy. This is what lets the toggle restore
                    // the original text later.
                    job.raw_output = Some(std::mem::take(&mut job.output));
                }
                let raw_len = job.raw_text().len();
                if raw_len == 0 {
                    // Nothing converted yet: leave the preview empty rather
                    // than storing whatever the reflower makes of "".
                    job.output.clear();
                } else {
                    let pretty = {
                        let raw = job.raw_text();
                        markdownify_core::convert::reflow::reflow_markdown(raw)
                    };
                    job.output = pretty;
                }
                job.reflowed_raw_len = Some(raw_len);
            } else if let Some(raw) = job.raw_output.take() {
                job.output = raw;
            }
        }
    }
    drop(st);
    refresh_preview(ui, &state.borrow());
}

pub(crate) fn open_job_path(ui: &UiRefs, path: &Path) {
    let file = gtk::gio::File::for_path(path);
    let uri = file.uri();
    let toast = ui.toast_overlay.clone();
    let path = path.to_path_buf();
    gtk::gio::AppInfo::launch_default_for_uri_async(
        &uri,
        None::<&gtk::gio::AppLaunchContext>,
        None::<&gtk::gio::Cancellable>,
        move |result| {
            if let Err(err) = result {
                toast.add_toast(adw::Toast::new(&format!(
                    "Could not open {}: {}",
                    path.display(),
                    err.message()
                )));
            }
        },
    );
}

pub(crate) fn reveal_job_path(ui: &UiRefs, path: &Path) {
    let file = gtk::gio::File::for_path(path);
    if let Some(parent) = file.parent() {
        let uri = parent.uri();
        let toast = ui.toast_overlay.clone();
        let path = path.to_path_buf();
        gtk::gio::AppInfo::launch_default_for_uri_async(
            &uri,
            None::<&gtk::gio::AppLaunchContext>,
            None::<&gtk::gio::Cancellable>,
            move |result| {
                if let Err(err) = result {
                    toast.add_toast(adw::Toast::new(&format!(
                        "Could not reveal {}: {}",
                        path.display(),
                        err.message()
                    )));
                }
            },
        );
    }
}
