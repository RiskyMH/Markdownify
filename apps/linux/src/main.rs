//! Markdownify for Linux: GTK 4 + libadwaita over the Rust core crate,
//! called in-process. In-memory folder children, read-only highlighted
//! preview, inspector, INI-persisted settings, and a push-based core
//! event sink on the main loop.

mod chrome;
mod highlight;
mod ingest;
mod integration;
mod job;
mod lifecycle;
mod preview;
mod selection;
mod settings;
mod settings_ui;
mod state;

pub(crate) use chrome::*;
pub(crate) use highlight::*;
pub(crate) use ingest::*;
pub(crate) use job::*;
pub(crate) use lifecycle::*;
pub(crate) use preview::*;
pub(crate) use selection::*;
pub(crate) use settings::*;
pub(crate) use settings_ui::*;
pub(crate) use state::*;

use gtk::gdk::prelude::*;
use gtk::glib;
use gtk::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use markdownify_core::{JobEvent, JobState};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

// ---------------------------------------------------------------- limits

/// Bounded depth of the non-terminal snapshot lane. When it is full the
/// batch is dropped: a later one supersedes it and the terminal snapshot
/// carries the complete output (see the sink in build_ui).
const JOB_CHANNEL_CAPACITY: usize = 64;
/// Streaming UI sync cadence: preview appends and inspector rebuilds run
/// at most this often. Terminal/selection paths refresh immediately.
const STREAM_SYNC_INTERVAL: Duration = Duration::from_millis(250);
/// Per-job log retention: keep the newest lines, drop the oldest.
const JOB_LOG_LIMIT: usize = 200;

/// Shared paste handler (menu action and Ctrl+V): reads the clipboard and
/// ingests a texture, file URI, URL or text.
type PasteTry = dyn Fn(&Rc<UiRefs>, &Rc<RefCell<State>>) -> bool;

// ---------------------------------------------------------------- main / UI

fn main() -> glib::ExitCode {
    // Match the desktop entry / icon theme name so GNOME's dock shows
    // "Markdownify" (with our icon) instead of falling back to the app id.
    glib::set_application_name("Markdownify");
    glib::set_prgname(Some(integration::APP_ID));
    integration::ensure();
    let app = adw::Application::builder()
        .application_id(integration::APP_ID)
        .build();
    app.connect_activate(|app| {
        // Must run with GTK initialized (inside activate), not in main.
        gtk::Window::set_default_icon_name(integration::APP_ID);
        build_ui(app)
    });
    app.run()
}

/// Apply a ListBox selection change. Extracted so the row-selected
/// handler can defer to an idle callback when it is re-entered while
/// an outer `refresh_preview(&state.borrow())` is still on the stack
/// (switching the sidebar stack to the list emits row-selected
/// synchronously; a direct borrow_mut there panics).
fn apply_row_selection(
    ui: &Rc<UiRefs>,
    state: &Rc<RefCell<State>>,
    picked: Vec<usize>,
    row_idx: Option<usize>,
) {
    {
        let mut st = state.borrow_mut();
        st.selected = picked.iter().copied().min().or(row_idx);
    }
    refresh_preview(ui, &state.borrow());
    // A multi-pick (Ctrl/Shift or keyboard) must surface the combined preview
    // even when the user never plain-clicked a row: plain clicks push Detail
    // from the capture gesture, but modified clicks deliberately don't. Push
    // here when the selection expands to more than one detail job.
    let multi = {
        let st = state.borrow();
        detail_indices(&st, &picked).len() > 1
    };
    if multi {
        let _ = try_push_detail(ui, state);
    }
}

/// Apply a selection change now, or defer to idle when a `State` borrow is
/// held by an outer caller (e.g. `refresh_preview` switching the sidebar
/// stack emits row-selected synchronously; a direct borrow_mut there panics).
/// The deferred callback re-reads the live selection instead of using the
/// snapshot captured at emission time: a stale captured pick can clobber a
/// newer deliberate selection made before the idle callback runs (opening
/// the first batch of files auto-selects row 0 on stack switch, then
/// `select_indices` synchronously selects the opened files).
fn queue_or_apply_row_selection(
    ui: &Rc<UiRefs>,
    state: &Rc<RefCell<State>>,
    picked: Vec<usize>,
    row_idx: Option<usize>,
) {
    if state.try_borrow_mut().is_err() {
        let ui_idle = ui.clone();
        let state_idle = state.clone();
        glib::idle_add_local_once(move || {
            let picked: Vec<usize> = ui_idle
                .list_box
                .selected_rows()
                .iter()
                .map(|r| r.index() as usize)
                .collect();
            let row_idx = picked.first().copied();
            apply_row_selection(&ui_idle, &state_idle, picked, row_idx);
        });
    } else {
        apply_row_selection(ui, state, picked, row_idx);
    }
}

/// Route a mixed multi-pick (files and/or folders) from the Open dialog:
/// folders become folder-import jobs, files file jobs. The dialog is
/// GTK's FileDialog: Files mode uses open_multiple (directory entries a
/// chooser can still hand back are dropped by the caller), Folder mode
/// uses select_folder. Plain Open and Ctrl+O ask for files only;
/// Shift+click or the button's context menu selects a folder. The
/// empty-state button is files-only too.
fn handle_picked(ui: &Rc<UiRefs>, state: &Rc<RefCell<State>>, paths: Vec<PathBuf>) {
    let mut new_indices = Vec::new();
    for path in paths {
        if path.is_dir() {
            new_indices.push(start_folder_job(ui, state, path));
        } else {
            new_indices.push(start_file_job(ui, state, path, false, false));
        }
    }
    if !new_indices.is_empty() {
        // Select AND open the new files, like every other ingest path:
        // selecting alone leaves the detail pane on the previous document.
        select_indices(ui, &new_indices);
        let _ = try_push_detail(ui, state);
    }
    refresh_preview(ui, &state.borrow());
}

/// What the native chooser is allowed to return.
/// - `Files`: Open action, multi-select; directory entries are dropped
///   (a typed path or a portal can still hand one back) so this really
///   is files-only.
/// - `Folder`: SelectFolder action, single folder; handle_picked routes
///   it to start_folder_job.
#[derive(Clone, Copy)]
enum PickMode {
    Files,
    Folder,
}

/// Present the native chooser for `mode` and route an accepted selection
/// through handle_picked. GtkFileDialog is the GTK 4.10+ replacement for
/// the deprecated GtkFileChooserNative; its async open/select methods
/// deliver the accepted file(s) directly to the callback (a cancelled
/// dialog reports an error result instead of a response signal).
fn present_open_dialog(
    window: &adw::ApplicationWindow,
    ui: &Rc<UiRefs>,
    state: &Rc<RefCell<State>>,
    mode: PickMode,
) {
    let title = match mode {
        PickMode::Files => "Open Files",
        PickMode::Folder => "Open Folder",
    };
    let dialog = gtk::FileDialog::new();
    dialog.set_title(title);
    dialog.set_accept_label(Some("_Open"));
    dialog.set_modal(true);
    let ui_c = ui.clone();
    let state_c = state.clone();
    match mode {
        // Open mode is multi-pick; SelectFolder is single-folder by nature.
        PickMode::Files => {
            dialog.open_multiple(
                Some(window),
                None::<&gtk::gio::Cancellable>,
                move |result| {
                    let Ok(files) = result else { return };
                    let mut paths = Vec::new();
                    for i in 0..files.n_items() {
                        let Some(obj) = files.item(i) else { continue };
                        let Ok(file) = obj.downcast::<gtk::gio::File>() else {
                            continue;
                        };
                        let Some(path) = file.path() else { continue };
                        // Files mode is files-only: drop folders instead of
                        // silently starting a folder job from a "files" picker.
                        if path.is_dir() {
                            continue;
                        }
                        paths.push(path);
                    }
                    handle_picked(&ui_c, &state_c, paths);
                },
            );
        }
        PickMode::Folder => {
            dialog.select_folder(
                Some(window),
                None::<&gtk::gio::Cancellable>,
                move |result| {
                    let Ok(file) = result else { return };
                    let Some(path) = file.path() else { return };
                    handle_picked(&ui_c, &state_c, vec![path]);
                },
            );
        }
    }
}

fn widget_is_or_inside(w: Option<&gtk::Widget>, ancestor: &gtk::Widget) -> bool {
    // Focus widgets are often children (the GtkText inside a
    // GtkSearchEntry, a ListBoxRow inside the list), so identity
    // comparison against the container never matches; walk ancestors.
    let mut cur = w.cloned();
    while let Some(widget) = cur {
        if widget == *ancestor {
            return true;
        }
        cur = widget.parent();
    }
    false
}

/// The core's per-event log decision: engine milestones, terminal
/// markers and percent-bearing progress are logged; text deltas and
/// volatile speech/captions partials are not.
fn event_is_loggable(event: &JobEvent, view: &markdownify_core::JobView) -> bool {
    match event {
        JobEvent::OutputDelta { .. } => false,
        JobEvent::Progress { percent, .. } => {
            percent.is_some() || !phase_is_volatile(view.phase.code())
        }
        JobEvent::Engine { .. } | JobEvent::Completed | JobEvent::Failed { .. } => true,
        JobEvent::Cancelled => true,
    }
}

/// Milliseconds since a run's start mark, clamped to u32.
fn elapsed_ms(started: Instant) -> u32 {
    u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX)
}

/// Activity-log elapsed suffix: "0.4 s" under ten seconds (one decimal),
/// "12 s" up to a minute, then "1 m 05 s". Truncates so the threshold and
/// the printed value always agree.
fn format_elapsed(milliseconds: u32) -> String {
    if milliseconds < 10_000 {
        let tenths = milliseconds / 100;
        return format!("{}.{} s", tenths / 10, tenths % 10);
    }
    let seconds = milliseconds / 1000;
    if seconds < 60 {
        return format!("{seconds} s");
    }
    format!("{} m {:02} s", seconds / 60, seconds % 60)
}

/// Append one Activity line, dropping the oldest beyond the retention cap.
/// A repeat of the same message is skipped; `duration_ms` is shown only for
/// engine milestones that took at least a second.
fn push_log(job: &mut Job, message: String, duration_ms: u32) {
    if message.is_empty() {
        return;
    }
    let previous = job.log.last();
    if previous == Some(&message)
        || previous
            .and_then(|line| line.rsplit_once(" · "))
            .is_some_and(|(base, _)| base == message)
    {
        return;
    }
    let line = if duration_ms >= 1_000 {
        format!("{message} · {}", format_elapsed(duration_ms))
    } else {
        message
    };
    job.log.push(line);
    trim_log(job);
}

/// Keep only the newest `JOB_LOG_LIMIT` Activity lines.
fn trim_log(job: &mut Job) {
    if job.log.len() > JOB_LOG_LIMIT {
        let excess = job.log.len() - JOB_LOG_LIMIT;
        job.log.drain(..excess);
    }
}

/// Handle one core snapshot on the main thread: apply its events and
/// terminal state to the matching job. The job is resolved by core_id —
/// never by the index captured in the worker — so removals that shift
/// indices can't misroute a snapshot; unknown/finished jobs are dropped.
/// State is re-borrowed per message; the borrow_mut block drops
/// before the toast/refresh calls that can re-enter via GTK signals.
fn handle_job_snapshot(
    ui: &Rc<UiRefs>,
    state: &Rc<RefCell<State>>,
    toast_overlay: &adw::ToastOverlay,
    msg: JobSnapshot,
) {
    let JobSnapshot {
        core_id,
        state: job_state,
        events,
        output,
        view,
        word_count,
        is_terminal,
    } = msg;
    let mut finished_toast: Option<String> = None;
    let mut any_terminal = is_terminal;
    {
        let mut st = state.borrow_mut();
        let Some(idx) = st.jobs.iter().position(|j| j.core_id == Some(core_id)) else {
            return;
        };
        if st.jobs[idx].finished {
            return;
        }
        let started = st.jobs[idx].started.unwrap_or_else(Instant::now);
        st.jobs[idx].started = Some(started);
        // Authoritative machine state for this snapshot: lifecycle code
        // branches on it instead of the display `status` string.
        st.jobs[idx].core_state = Some(job_state);
        st.jobs[idx].phase_code = view.phase.code();
        st.jobs[idx].engine_kind_code = view.engine_kind.code();
        let was_selected = st.selected == Some(idx);
        let mut failed_error: Option<String> = None;
        let mut terminal_parent: Option<usize> = None;
        if !view.engine_label.is_empty() {
            st.jobs[idx].engine_label = view.engine_label.clone();
        }
        for event in events {
            let loggable = event_is_loggable(&event, &view);
            match event {
                JobEvent::Progress { percent, message } => {
                    if st.jobs[idx].is_paused {
                        break;
                    }
                    st.jobs[idx].percent = percent;
                    if st.jobs[idx].log.is_empty() {
                        let kind = st.jobs[idx].kind_label().to_ascii_lowercase();
                        st.jobs[idx].log.push(format!("Started · {kind}"));
                    }
                    // Volatile = a bare partial from the streaming
                    // speech/captions phase: show the phase label instead
                    // of the ever-changing partial text.
                    let volatile = percent.is_none() && phase_is_volatile(view.phase.code());
                    let detail = if message.is_empty() {
                        &view.status_detail
                    } else {
                        &message
                    };
                    st.jobs[idx].status = if volatile || detail.is_empty() {
                        phase_label_code(view.phase.code()).to_string()
                    } else {
                        detail.clone()
                    };
                    if loggable {
                        push_log(&mut st.jobs[idx], message, 0);
                    }
                }
                JobEvent::Engine {
                    label, duration_ms, ..
                } => {
                    if loggable && !label.eq_ignore_ascii_case("host engine") {
                        push_log(&mut st.jobs[idx], label, duration_ms);
                    }
                }
                JobEvent::OutputDelta { text } => {
                    // A paused job keeps its output frozen until resume.
                    if !st.jobs[idx].is_paused {
                        if st.jobs[idx].resume_clear {
                            st.jobs[idx].clear_raw();
                            // The buffer does not match this job:
                            // force a full reset on the next sync.
                            ui.buffer_job.set(None);
                            st.jobs[idx].resume_clear = false;
                        }
                        st.jobs[idx].append_raw(&text);
                        if was_selected && st.jobs[idx].last_sync.elapsed() > STREAM_SYNC_INTERVAL {
                            sync_streaming_preview(ui, &mut st.jobs[idx], idx);
                            st.jobs[idx].last_sync = Instant::now();
                        }
                    }
                }
                JobEvent::Completed => {
                    // Marker only: the final text arrives in the terminal
                    // snapshot's `output` field (applied under Succeeded).
                }
                JobEvent::Failed { error } => {
                    failed_error = Some(error);
                }
                JobEvent::Cancelled => {}
            }
        }
        match job_state {
            JobState::Queued => {
                if !st.jobs[idx].is_paused {
                    st.jobs[idx].status = "Queued".to_string();
                }
            }
            JobState::Running => {}
            JobState::Succeeded => {
                st.jobs[idx].is_paused = false;
                st.jobs[idx].is_running = false;
                st.jobs[idx].finished = true;
                st.jobs[idx].percent = Some(100.0);
                if let Some(out) = output {
                    st.jobs[idx].set_raw(out);
                }
                if st.jobs[idx].reflowed {
                    let raw_len = st.jobs[idx].raw_text().len();
                    let pretty = {
                        let raw = st.jobs[idx].raw_text();
                        markdownify_core::convert::reflow::reflow_markdown(raw)
                    };
                    st.jobs[idx].output = pretty;
                    st.jobs[idx].reflowed_raw_len = Some(raw_len);
                }
                // Terminal state: no "Done" summary in the row or the
                // inspector metadata; the Activity log gets one finished
                // line carrying the total time.
                st.jobs[idx].status.clear();
                let finished = format!("Finished in {}", format_elapsed(elapsed_ms(started)));
                push_log(&mut st.jobs[idx], finished, 0);
                cleanup_temp(&st.jobs[idx]);
                any_terminal = true;
                terminal_parent = st.jobs[idx].parent_idx;
            }
            JobState::Failed => {
                st.jobs[idx].is_running = false;
                st.jobs[idx].finished = true;
                st.jobs[idx].is_error = true;
                let err = failed_error.clone().unwrap_or_else(|| {
                    if st.jobs[idx].status.is_empty() {
                        "Conversion failed".to_string()
                    } else {
                        st.jobs[idx].status.clone()
                    }
                });
                st.jobs[idx].status = err.clone();
                st.jobs[idx]
                    .log
                    .push(format!("{err} · {}", format_elapsed(elapsed_ms(started))));
                trim_log(&mut st.jobs[idx]);
                cleanup_temp(&st.jobs[idx]);
                finished_toast = Some(err);
                any_terminal = true;
                terminal_parent = st.jobs[idx].parent_idx;
            }
            JobState::Cancelled => {
                st.jobs[idx].is_running = false;
                st.jobs[idx].finished = true;
                st.jobs[idx].status = if st.jobs[idx].is_paused {
                    if st.jobs[idx].is_checkpointable() {
                        "Paused".into()
                    } else {
                        "Stopped".into()
                    }
                } else {
                    "Cancelled".into()
                };
                cleanup_temp(&st.jobs[idx]);
                any_terminal = true;
                terminal_parent = st.jobs[idx].parent_idx;
            }
        }
        if is_terminal {
            st.jobs[idx].word_count = word_count as usize;
        }
        sync_row_subtitle(&st, idx);
        sync_row_badge(&st, idx);
        if let Some(p) = terminal_parent {
            update_folder_status(&mut st, p);
        }
    }
    if let Some(msg) = finished_toast {
        toast_overlay.add_toast(adw::Toast::new(&msg));
    }
    if any_terminal {
        refresh_preview(ui, &state.borrow());
    } else {
        refresh_status_bottom(ui, &state.borrow());
        refresh_inspector_throttled(ui, &state.borrow());
    }
}

/// Refresh the preview of the selected streaming job. With reflow off
/// the buffer already holds a prefix of the output, so append only the
/// new suffix instead of re-copying the whole growing text every tick;
/// reflow and any reset fall back to a full set_text.
fn sync_streaming_preview(ui: &UiRefs, job: &mut Job, idx: usize) {
    if job.reflowed {
        // Reflow is O(n) over the whole document; re-run it only when
        // the raw text actually changed since the last sync. The caller
        // already gates this on the job being selected and the stream-sync
        // cadence, so an unchanged text keeps the tick cheap.
        let raw_len = job.raw_text().len();
        if job.reflowed_raw_len != Some(raw_len) {
            job.output = markdownify_core::convert::reflow::reflow_markdown(job.raw_text());
            job.reflowed_raw_len = Some(raw_len);
        }
    }
    let synced = ui.buffer_synced.get();
    let can_append = !job.reflowed
        && ui.buffer_job.get() == Some(idx)
        && synced <= job.output.len()
        && job.output.is_char_boundary(synced);
    if can_append {
        let suffix = &job.output[synced..];
        if !suffix.is_empty() {
            let start_off = ui.buffer.char_count();
            let mut end = ui.buffer.end_iter();
            ui.buffer.insert(&mut end, suffix);
            let start = ui.buffer.iter_at_offset(start_off);
            ui.buffer.apply_tag(&ui.tags.body, &start, &end);
        }
        ui.buffer_synced.set(job.output.len());
    } else {
        ui.buffer.set_text(&job.output);
        apply_body_font(&ui.buffer, &ui.tags);
        ui.buffer_job.set(Some(idx));
        ui.buffer_synced.set(job.output.len());
    }
}

fn build_ui(app: &adw::Application) {
    let settings = load_settings();
    apply_settings_to_core(&settings);

    let state = Rc::new(RefCell::new(State {
        jobs: Vec::new(),
        status_labels: Vec::new(),
        row_badges: Vec::new(),
        selected: None,
        settings,
        search_text: String::new(),
        settings_windows: Vec::new(),
    }));

    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("Markdownify")
        .default_width(1280)
        .default_height(700)
        .build();
    let window_widget: gtk::Window = window.clone().upcast();

    // Accelerators for the win.* actions (shown in the primary menu).
    // Ctrl+A / Ctrl+V / Delete stay in the key controller below because
    // they are focus-sensitive (text entry vs. list).
    app.set_accels_for_action("win.open-files", &["<Primary>o"]);
    app.set_accels_for_action("win.search", &["<Primary>f"]);
    app.set_accels_for_action("win.save", &["<Primary>s"]);
    app.set_accels_for_action("win.copy", &["<Primary><Shift>c"]);
    app.set_accels_for_action("win.inspector", &["<Primary>i"]);
    app.set_accels_for_action("win.settings", &["<Primary>comma"]);

    let toast_overlay = adw::ToastOverlay::new();

    // Window actions backing the header icon buttons and the primary
    // menu; handlers are connected once UiRefs exists.
    let act_open_files = gtk::gio::SimpleAction::new("open-files", None);
    let act_choose_files = gtk::gio::SimpleAction::new("choose-files", None);
    let act_choose_folder = gtk::gio::SimpleAction::new("choose-folder", None);
    let act_search = gtk::gio::SimpleAction::new("search", None);
    let act_save = gtk::gio::SimpleAction::new("save", None);
    let act_copy = gtk::gio::SimpleAction::new("copy", None);
    let act_paste = gtk::gio::SimpleAction::new("paste", None);
    let act_reflow = gtk::gio::SimpleAction::new_stateful(
        "reflow",
        Some(glib::VariantTy::BOOLEAN),
        &false.to_variant(),
    );
    let act_inspector = gtk::gio::SimpleAction::new_stateful(
        "inspector",
        Some(glib::VariantTy::BOOLEAN),
        &true.to_variant(),
    );
    let act_settings = gtk::gio::SimpleAction::new("settings", None);
    let act_shortcuts = gtk::gio::SimpleAction::new("shortcuts", None);
    let act_about = gtk::gio::SimpleAction::new("about", None);
    let act_clear_completed = gtk::gio::SimpleAction::new("clear-completed", None);
    act_save.set_enabled(false);
    act_copy.set_enabled(false);
    act_reflow.set_enabled(false);

    // Sidebar header actions + detail Save (icon buttons per HIG).
    // Open is files-first: plain click (and Ctrl+O) picks files, while
    // Shift+click or the right-click menu picks a folder.
    let open_button = header_icon_button(
        "list-add-symbolic",
        "Open files (Ctrl+O); Shift+click or right-click for a folder",
        true,
    );

    let save_button = header_icon_button("document-save-symbolic", "Save Markdown (Ctrl+S)", false);
    save_button.set_sensitive(false);
    let copy_button =
        header_icon_button("edit-copy-symbolic", "Copy Markdown (Ctrl+Shift+C)", false);
    copy_button.set_sensitive(false);
    // Same action set as the Windows title bar: Reflow, Copy, Save,
    // Inspector. The toggles mirror their stateful actions both ways.
    let reflow_button = action_toggle_button(
        "format-justify-left-symbolic",
        "Reflow Markdown",
        &act_reflow,
    );
    let inspector_button = action_toggle_button(
        "sidebar-show-symbolic",
        "Inspector (Ctrl+I)",
        &act_inspector,
    );
    let cancel_button = header_icon_button("process-stop-symbolic", "Pause or stop", false);
    cancel_button.set_visible(false);

    // Sidebar page: own headerbar (Files-style dual-header pattern) with
    // the app's single search entry on a full-width row beneath it, then
    // the list / empty-state stack.
    let list_box = gtk::ListBox::new();
    list_box.set_selection_mode(gtk::SelectionMode::Multiple);
    // Multi-select lists must NOT activate on single click: with the
    // default (single-click activation on), GtkListBox's click-release
    // handler routes EVERY click — Ctrl/Shift included — through
    // select-and-activate, so modifier toggles can't work and every
    // click "navigates". With it off, plain clicks select, Ctrl+click
    // toggles, Shift+click ranges (all without row-activated), and
    // double-click/Enter are the activation paths. Plain-click
    // navigation is reintroduced deliberately below via a capture
    // gesture that ignores modified clicks.
    list_box.set_activate_on_single_click(false);
    // Stock sidebar-list styling (named class only, no custom CSS):
    // transparent rows over the sidebar surface, rounded inset
    // translucent-accent selection instead of a full-bleed band.
    list_box.add_css_class("navigation-sidebar");
    let sidebar_scroll = gtk::ScrolledWindow::builder()
        .child(&list_box)
        .vexpand(true)
        .build();
    // Panes stay fixed horizontally: long file names are ellipsized (with
    // the full name in a tooltip) instead of widening or side-scrolling the
    // list. Only vertical scrolling is allowed here.
    sidebar_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    // Don't let pane content min-widths force the split view collapsed
    // at desktop widths (see split sizing below).
    sidebar_scroll.set_min_content_width(0);
    sidebar_scroll.set_propagate_natural_width(false);
    let search_entry = gtk::SearchEntry::builder()
        .placeholder_text("Search files")
        .hexpand(true)
        .build();
    let sidebar_empty_page = adw::StatusPage::builder()
        .title("No files yet")
        .description("Open files to convert them to Markdown.")
        .icon_name("document-open-symbolic")
        .build();
    sidebar_empty_page.add_css_class("compact");
    let sidebar_empty_button = gtk::Button::with_label("Open Files…");
    sidebar_empty_button.add_css_class("suggested-action");
    sidebar_empty_page.set_child(Some(&sidebar_empty_button));
    let sidebar_stack = gtk::Stack::new();
    sidebar_stack.add_named(&sidebar_scroll, Some("list"));
    sidebar_stack.add_named(&sidebar_empty_page, Some("empty"));
    sidebar_stack.set_visible_child_name("empty");
    let sidebar_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    sidebar_box.append(&sidebar_stack);
    let sidebar_header = adw::HeaderBar::new();
    // Primary menu on the left (the app-level menu: Shortcuts, Settings,
    // About). The title names the app once, on the sidebar only; the detail
    // pane stays untitled when nothing is open.
    sidebar_header.pack_start(&primary_menu_button());
    // AdwWindowTitle is the stock header title: centered, with Adwaita's
    // own `.title` styling (bold at normal size), not a display-scale
    // title-* class.
    let sidebar_title = adw::WindowTitle::new("Markdownify", "");
    sidebar_header.set_title_widget(Some(&sidebar_title));
    // Add files lives on the sidebar header's trailing edge: it is a
    // sidebar/global action, and the search row below stays a clean
    // full-width entry with no icon buttons in it.
    sidebar_header.pack_end(&open_button);
    // A single full-width search entry under the header: no magnifier
    // toggle and no close (X) button. Search is always available (GNOME
    // Software pattern); Ctrl+F focuses it and Escape clears it.
    let search_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    search_row.set_margin_start(6);
    search_row.set_margin_end(6);
    search_row.set_margin_top(6);
    search_row.set_margin_bottom(6);
    search_row.append(&search_entry);
    let sidebar_toolbar = toolbar_page(&sidebar_header, &sidebar_box);
    sidebar_toolbar.add_top_bar(&search_row);
    let sidebar_page = adw::NavigationPage::new(&sidebar_toolbar, "Files");
    sidebar_page.set_tag(Some("sidebar"));

    // Editor (read-only preview). No inset frame: the scrolled window
    // fills the pane edge-to-edge with no frame class, and the 12dp
    // breathing room lives inside the text view's own margins.
    let text_view = gtk::TextView::builder()
        .monospace(true)
        .wrap_mode(gtk::WrapMode::Word)
        .editable(false)
        .cursor_visible(false)
        .left_margin(12)
        .right_margin(12)
        .top_margin(12)
        .bottom_margin(12)
        .build();
    let editor_scroll = gtk::ScrolledWindow::builder()
        .child(&text_view)
        .vexpand(true)
        .build();
    editor_scroll.remove_css_class("frame");
    // The preview text view's min-content width (longest token) must
    // not inflate the detail page's minimum width and thereby force
    // the split view into collapsed/mobile mode at desktop sizes.
    editor_scroll.set_min_content_width(0);
    let buffer = text_view.buffer();
    let tags = make_tags(&buffer);

    // Inspector
    let insp_title = gtk::Label::new(Some("No file selected"));
    // Fill (not Start) so a long name wraps at the pane width instead of
    // keeping its natural width and being clipped.
    insp_title.set_halign(gtk::Align::Fill);
    insp_title.set_xalign(0.0);
    // Adwaita's section-heading style, not a display-scale title class.
    insp_title.add_css_class("heading");
    insp_title.set_wrap(true);
    insp_title.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    let insp_caption = gtk::Label::new(Some(""));
    insp_caption.set_halign(gtk::Align::Fill);
    insp_caption.set_xalign(0.0);
    insp_caption.add_css_class("caption");
    let insp_preview_box = gtk::Box::new(gtk::Orientation::Vertical, 6);

    // Metadata as an Adwaita property list: AdwActionRow with the field
    // name as title and the value as subtitle, styled with `.property`
    // (the documented style for read-only properties: it emphasizes the
    // value and dims the title). Subtitle lines are unlimited so a long
    // engine name wraps inside the narrow inspector instead of being
    // ellipsized. Do not set a row child here: GtkListBoxRow's child is the
    // row's own header, so it would replace the title/subtitle layout.
    let insp_kind_row = adw::ActionRow::new();
    let insp_format_row = adw::ActionRow::new();
    let insp_engine_row = adw::ActionRow::new();
    let insp_chars_row = adw::ActionRow::new();
    let insp_words_row = adw::ActionRow::new();
    let insp_size_row = adw::ActionRow::new();
    let meta_group = adw::PreferencesGroup::new();
    meta_group.set_title("Metadata");
    for (name, row) in [
        ("Kind", &insp_kind_row),
        ("Format", &insp_format_row),
        ("Engine", &insp_engine_row),
        ("Characters", &insp_chars_row),
        ("Words", &insp_words_row),
        ("Size", &insp_size_row),
    ] {
        // Plain titles/subtitles: AdwPreferencesRow defaults to Pango
        // markup, so a bare "&" would be parsed as an entity.
        row.set_use_markup(false);
        row.set_title(name);
        row.set_subtitle("—");
        row.set_activatable(false);
        row.add_css_class("property");
        row.set_subtitle_lines(0);
        meta_group.add(row);
    }
    // The engine name is often long: keep the row one line tall and expose
    // the complete value in a tooltip instead of wrapping the inspector.
    insp_engine_row.set_subtitle_lines(1);
    insp_engine_row.set_visible(false);

    let insp_activity = gtk::Label::new(Some(""));
    // Fill the row and wrap at the row width: a start-aligned label keeps
    // its natural width and overflows once the log gets long.
    insp_activity.set_halign(gtk::Align::Fill);
    insp_activity.set_hexpand(true);
    insp_activity.set_wrap(true);
    insp_activity.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    insp_activity.set_xalign(0.0);
    insp_activity.set_margin_start(8);
    insp_activity.set_margin_end(8);
    insp_activity.set_margin_top(8);
    insp_activity.set_margin_bottom(8);
    // Explicit Pango size instead of relying on the theme's caption class:
    // inside the preferences row the Activity log otherwise renders at body
    // size. 9pt is ~12px at 96 dpi, monospace like the other platforms.
    let activity_attrs = gtk::pango::AttrList::new();
    activity_attrs.insert(gtk::pango::AttrString::new_family("Monospace"));
    activity_attrs.insert(gtk::pango::AttrSize::new(9 * gtk::pango::SCALE));
    insp_activity.set_attributes(Some(&activity_attrs));
    insp_activity.add_css_class("dim-label");
    let activity_group = adw::PreferencesGroup::new();
    activity_group.set_title("Activity");
    let activity_row = adw::ActionRow::new();
    activity_row.set_activatable(false);
    activity_row.set_child(Some(&insp_activity));
    activity_group.add(&activity_row);

    let inspector_box = gtk::Box::new(gtk::Orientation::Vertical, 12);
    inspector_box.set_margin_start(12);
    inspector_box.set_margin_end(12);
    inspector_box.set_margin_top(12);
    inspector_box.set_margin_bottom(12);
    inspector_box.append(&insp_preview_box);
    inspector_box.append(&insp_title);
    inspector_box.append(&insp_caption);
    inspector_box.append(&meta_group);
    inspector_box.append(&activity_group);
    let inspector_scroll = gtk::ScrolledWindow::builder()
        .child(&inspector_box)
        .vexpand(true)
        .build();
    // Neither sidebar scrolls horizontally: the inspector wraps its values
    // inside the pane instead of widening it.
    inspector_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    inspector_scroll.set_min_content_width(0);
    inspector_scroll.set_propagate_natural_width(false);

    // No status-bar footer (stock GNOME apps don't have one): progress is
    // the header spinner + per-row status text, failures surface as toasts.
    //
    // Inspector as a side panel, not a drawer: AdwOverlaySplitView is the
    // adaptive inspector pattern (pinned next to the preview at desktop
    // widths, overlaying it when the pane is narrow) and its
    // `show-sidebar` property is a plain boolean we can both drive from
    // the menu action and mirror back on user gestures, so the two stay in
    // sync at every width.
    // Failed jobs also surface their error here: the sidebar subtitle is
    // short and can be clipped, while this footer follows the selection.
    let error_banner = adw::Banner::new("");
    error_banner.set_revealed(false);
    // Many-file selection summary: shown instead of stacked previews when
    // more than eight detail jobs are selected. Same design as macOS: one
    // sentence, then every selected file as a light row (no full preview).
    // A GtkListView over a ListStore materializes only the visible rows.
    let summary_header = gtk::Label::new(None);
    summary_header.set_halign(gtk::Align::Fill);
    summary_header.set_xalign(0.0);
    summary_header.set_wrap(true);
    summary_header.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    summary_header.add_css_class("dim-label");
    summary_header.set_margin_bottom(8);
    let summary_store = gtk::gio::ListStore::new::<glib::BoxedAnyObject>();
    let summary_factory = gtk::SignalListItemFactory::new();
    summary_factory.connect_setup(|_, item| {
        let Some(list_item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        row.set_margin_top(3);
        row.set_margin_bottom(3);
        list_item.set_child(Some(&row));
    });
    summary_factory.connect_bind(|_, item| {
        let Some(list_item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let Some(row) = list_item
            .child()
            .and_then(|child| child.downcast::<gtk::Box>().ok())
        else {
            return;
        };
        while let Some(child) = row.first_child() {
            row.remove(&child);
        }
        let Some(item) = list_item.item() else {
            return;
        };
        let Ok(boxed) = item.downcast::<glib::BoxedAnyObject>() else {
            return;
        };
        let data = boxed.borrow::<SummaryItem>();
        let icon = gtk::Image::from_icon_name(data.icon);
        icon.set_pixel_size(16);
        icon.add_css_class("dim-label");
        let name = gtk::Label::new(Some(&data.name));
        name.set_halign(gtk::Align::Fill);
        name.set_xalign(0.0);
        name.set_hexpand(true);
        name.set_ellipsize(gtk::pango::EllipsizeMode::End);
        name.set_single_line_mode(true);
        name.set_tooltip_text(Some(&data.name));
        let subtitle = gtk::Label::new(Some(&data.subtitle));
        subtitle.set_halign(gtk::Align::Start);
        subtitle.set_ellipsize(gtk::pango::EllipsizeMode::End);
        subtitle.set_single_line_mode(true);
        subtitle.set_max_width_chars(24);
        subtitle.add_css_class("caption");
        subtitle.add_css_class("dim-label");
        subtitle.set_visible(!data.subtitle.is_empty());
        let chars = gtk::Label::new(Some(&data.chars));
        chars.set_xalign(1.0);
        chars.add_css_class("caption");
        chars.add_css_class("monospace");
        chars.add_css_class("dim-label");
        row.append(&icon);
        row.append(&name);
        row.append(&subtitle);
        row.append(&chars);
    });
    let summary_selection = gtk::NoSelection::new(Some(summary_store.clone()));
    let summary_view = gtk::ListView::new(Some(summary_selection), Some(summary_factory));
    let summary_scroll = gtk::ScrolledWindow::builder()
        .child(&summary_view)
        .vexpand(true)
        .build();
    summary_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    let summary_container = gtk::Box::new(gtk::Orientation::Vertical, 6);
    summary_container.set_margin_start(20);
    summary_container.set_margin_end(20);
    summary_container.set_margin_top(20);
    summary_container.set_margin_bottom(20);
    summary_container.append(&summary_header);
    summary_container.append(&summary_scroll);
    summary_container.set_visible(false);
    let detail_content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    detail_content.append(&editor_scroll);
    detail_content.append(&summary_container);
    detail_content.append(&error_banner);
    let inspector_split = adw::OverlaySplitView::new();
    inspector_split.set_content(Some(&detail_content));
    inspector_split.set_sidebar(Some(&inspector_scroll));
    inspector_split.set_sidebar_position(gtk::PackType::End);
    inspector_split.set_pin_sidebar(true);
    inspector_split.set_min_sidebar_width(260.0);
    inspector_split.set_max_sidebar_width(360.0);
    inspector_split.set_sidebar_width_fraction(0.24);
    inspector_split.set_show_sidebar(true);

    // Detail page: automatic back button (NavigationView), filename
    // title, and the Windows-style action group. The primary menu moves to
    // the start edge; the trailing edge carries Reflow, Copy, Save and
    // the Inspector toggle (plus the transient spinner/stop controls).
    let detail_title = adw::WindowTitle::new("", "");
    let spinner = gtk::Spinner::new();
    spinner.set_visible(false);
    let detail_header = adw::HeaderBar::new();
    detail_header.set_title_widget(Some(&detail_title));
    // The primary menu lives only on the sidebar's top-left; this header
    // carries the document actions on its trailing edge.
    // pack_end places each new widget center-ward, so pack in reverse
    // visual order: Inspector outermost, then Save, Copy, Reflow, Stop,
    // spinner innermost.
    detail_header.pack_end(&inspector_button);
    detail_header.pack_end(&save_button);
    detail_header.pack_end(&copy_button);
    detail_header.pack_end(&reflow_button);
    detail_header.pack_end(&cancel_button);
    detail_header.pack_end(&spinner);
    let detail_toolbar = toolbar_page(&detail_header, &inspector_split);
    let detail_page = adw::NavigationPage::new(&detail_toolbar, "Preview");
    detail_page.set_tag(Some("detail"));

    let home_status = adw::StatusPage::builder()
        .title("No file selected")
        .description("Open a file to convert it to Markdown.")
        .icon_name("document-open-symbolic")
        .build();
    let home_header = adw::HeaderBar::new();
    // Nothing is open: the right pane carries no title and no menu (the app
    // name and the primary menu are on the sidebar only).
    home_header.set_show_title(false);
    let home_toolbar = toolbar_page(&home_header, &home_status);
    let home_page = adw::NavigationPage::new(&home_toolbar, "Home");
    home_page.set_tag(Some("home"));

    let nav_view = adw::NavigationView::new();
    nav_view.add(&home_page);
    nav_view.add(&detail_page);
    let content_page = adw::NavigationPage::new(&nav_view, "Content");

    let split = adw::NavigationSplitView::new();
    split.set_sidebar(Some(&sidebar_page));
    split.set_content(Some(&content_page));
    split.set_min_sidebar_width(300.0);
    split.set_max_sidebar_width(380.0);

    // The detail back chevron is only useful in collapsed (single-pane)
    // mode; when expanded the sidebar is right there. NavigationView
    // only toggles the auto-created button's visibility (it shows
    // whenever Detail is pushed), so gate it on the split's collapsed
    // state: apply now, then follow notify::collapsed.
    detail_header.set_show_back_button(split.is_collapsed());
    {
        let header_c = detail_header.clone();
        split.connect_collapsed_notify(move |split| {
            header_c.set_show_back_button(split.is_collapsed());
        });
    }

    let root = split.clone().upcast::<gtk::Widget>();
    toast_overlay.set_child(Some(&split));
    window.set_content(Some(&toast_overlay));
    window.present();

    // Closing the main window: stop the core event sink and cancel core
    // jobs so detached conversion threads wind down, and close any
    // Settings windows (they are transient and would otherwise keep the
    // application alive). clear_event_sink joins the dispatcher, so this
    // runs on the main thread and never from inside the sink callback.
    window.connect_close_request({
        let state_c = state.clone();
        move |_| {
            markdownify_core::clear_event_sink();
            let (core_ids, settings_windows) = {
                let st = state_c.borrow();
                let core_ids: Vec<u64> = st.jobs.iter().filter_map(|j| j.core_id).collect();
                (core_ids, st.settings_windows.clone())
            };
            for cid in core_ids {
                markdownify_core::cancel_conversion(cid);
            }
            for win in settings_windows {
                win.close();
            }
            glib::Propagation::Proceed
        }
    });

    let text_view_widget: gtk::Widget = text_view.clone().upcast();
    let search_widget: gtk::Widget = search_entry.clone().upcast();

    // Job-snapshot channel: the core dispatcher's sink sends here and the
    // spawn_local receiver loop at the end of build_ui handles them on the
    // main thread. The bounded lane keeps a fast converter from queueing an
    // unbounded number of snapshots behind a busy UI (non-terminal ones are
    // coalesced away when full; the next batch has newer events and the
    // terminal one carries the complete output). Terminal snapshots use a
    // separate unbounded lane so they can never be dropped.
    let (job_tx, job_rx) = futures_channel::mpsc::channel::<JobSnapshot>(JOB_CHANNEL_CAPACITY);
    let (terminal_tx, terminal_rx) = futures_channel::mpsc::unbounded::<JobSnapshot>();
    {
        // Runs on the core dispatcher thread: it may ONLY send on these
        // channels. It never touches GTK or State.
        let mut tx = job_tx;
        markdownify_core::set_event_sink(Box::new(move |batch| {
            let terminal = matches!(
                batch.state,
                JobState::Succeeded | JobState::Failed | JobState::Cancelled
            );
            let msg = JobSnapshot {
                core_id: batch.job_id,
                state: batch.state,
                events: batch.events,
                output: batch.output,
                view: batch.view,
                word_count: batch.word_count,
                is_terminal: terminal,
            };
            if terminal {
                let _ = terminal_tx.unbounded_send(msg);
            } else {
                // Full or closed: drop. Coalescing is safe because a later
                // batch supersedes this one and the terminal batch carries
                // the complete output.
                let _ = tx.try_send(msg);
            }
        }));
    }

    let ui = Rc::new(UiRefs {
        list_box: list_box.clone(),
        editor_scroll: editor_scroll.clone(),
        summary_container: summary_container.clone(),
        summary_header: summary_header.clone(),
        summary_store: summary_store.clone(),
        summary_snapshot: RefCell::new(Vec::new()),
        buffer: buffer.clone(),
        text_view_widget,
        search_widget,
        sidebar_stack: sidebar_stack.clone(),
        spinner: spinner.clone(),
        save_button: save_button.clone(),
        cancel_button: cancel_button.clone(),
        tags,
        nav_view: nav_view.clone(),
        detail_page: detail_page.clone(),
        split_view: split.clone(),
        detail_title: detail_title.clone(),
        act_save: act_save.clone(),
        act_copy: act_copy.clone(),
        act_reflow: act_reflow.clone(),
        act_inspector: act_inspector.clone(),
        last_preview_key: RefCell::new(PreviewKey::None),
        insp_title,
        insp_caption,
        insp_kind_row,
        insp_format_row,
        insp_engine_row,
        insp_chars_row,
        insp_words_row,
        insp_size_row,
        insp_activity,
        insp_activity_group: activity_group.clone(),
        insp_preview_box,
        error_banner: error_banner.clone(),
        buffer_job: Cell::new(None),
        buffer_synced: Cell::new(0),
        toast_overlay: toast_overlay.clone(),
        last_inspector_sync: Cell::new(None),
    });

    // Reflow / inspector checkable actions (primary menu). Programmatic
    // sync uses set_state, which does not emit change-state.
    {
        // Long-lived signal closures hold a Weak UiRefs: the action (and
        // the widget tree) keeps the closure alive, and a strong Rc here
        // would keep UiRefs alive from inside the very objects it owns.
        let ui_w = Rc::downgrade(&ui);
        let state_c = state.clone();
        act_reflow.connect_change_state(move |action, value| {
            let on = value.and_then(|v| v.get::<bool>()).unwrap_or(false);
            action.set_state(&on.to_variant());
            let Some(ui_c) = ui_w.upgrade() else {
                return;
            };
            let targets: Vec<usize> = {
                let st = state_c.borrow();
                st.selected
                    .filter(|&i| i < st.jobs.len())
                    .into_iter()
                    .collect()
            };
            if !targets.is_empty() {
                set_reflowed(&ui_c, &state_c, &targets, on);
            }
        });
        let split = inspector_split.clone();
        act_inspector.connect_change_state(move |action, value| {
            let on = value.and_then(|v| v.get::<bool>()).unwrap_or(false);
            action.set_state(&on.to_variant());
            split.set_show_sidebar(on);
        });
        // A swipe/gesture closing the panel syncs the menu check back.
        let ui_w = Rc::downgrade(&ui);
        inspector_split.connect_show_sidebar_notify(move |split| {
            let on = split.shows_sidebar();
            let Some(ui_c) = ui_w.upgrade() else {
                return;
            };
            let current = ui_c
                .act_inspector
                .state()
                .and_then(|v| v.get::<bool>())
                .unwrap_or(false);
            if current != on {
                ui_c.act_inspector.set_state(&on.to_variant());
            }
        });
        // Collapsed-mode back button: popping the detail page returns
        // to the sidebar.
        let ui_w = Rc::downgrade(&ui);
        nav_view.connect_popped(move |_, page| {
            let Some(ui_c) = ui_w.upgrade() else {
                return;
            };
            if page == &ui_c.detail_page && ui_c.split_view.is_collapsed() {
                ui_c.split_view.set_show_content(false);
            }
        });
    }

    // Search
    {
        let ui_w = Rc::downgrade(&ui);
        let state_c = state.clone();
        search_entry.connect_search_changed(move |e| {
            let text = e.text().to_string();
            {
                let mut st = state_c.borrow_mut();
                st.search_text = text;
            }
            let Some(ui_c) = ui_w.upgrade() else {
                return;
            };
            apply_search(&ui_c, &state_c.borrow());
        });
    }

    // Escape clears the query (GtkSearchEntry emits stop-search for it).
    // The entry stays visible: there is no separate search mode to leave.
    {
        let entry_c = search_entry.clone();
        search_entry.connect_stop_search(move |_| {
            if !entry_c.text().is_empty() {
                entry_c.set_text("");
            }
        });
    }

    // Selection vs navigation (kept strictly separate):
    // - row-selected NEVER navigates: it only records the selection
    //   and refreshes preview content in place (Ctrl/Shift toggles,
    //   keyboard toggles, picker auto-select, back-pop re-selection).
    // - row-activated (double-click, Enter) is a navigation path:
    //   it applies the selection and pushes Detail.
    // - A plain (unmodified) single click is also activation: with
    //   activate_on_single_click off it emits no row-activated, so a
    //   capture-phase click gesture detects plain clicks (no
    //   Ctrl/Shift/Meta) and pushes Detail after the selection has
    //   settled (idle). Modified clicks never reach that path.
    // - Space / Ctrl+Space are toggles, never navigation: the
    //   toggle-cursor-row binding can also emit row-activated (when
    //   toggling ON), and plain Space activates the cursor row, so a
    //   capture-phase key observer suppresses the next activation
    //   for Space presses (cleared on idle, after the key resolves).
    {
        let suppress_activation = Rc::new(Cell::new(false));
        {
            let sup = suppress_activation.clone();
            let key_observer = gtk::EventControllerKey::new();
            key_observer.set_propagation_phase(gtk::PropagationPhase::Capture);
            key_observer.connect_key_pressed({
                let sup_c = sup.clone();
                move |_, keyval, _, _| {
                    if keyval == gtk::gdk::Key::space || keyval == gtk::gdk::Key::KP_Space {
                        sup_c.set(true);
                        let sup_idle = sup_c.clone();
                        glib::idle_add_local_once(move || sup_idle.set(false));
                    }
                    glib::Propagation::Proceed
                }
            });
            list_box.add_controller(key_observer);
        }
        {
            let ui_w = Rc::downgrade(&ui);
            let state_c = state.clone();
            let list_box_g = list_box.clone();
            let plain_click = gtk::GestureClick::new();
            plain_click.set_button(1);
            plain_click.set_propagation_phase(gtk::PropagationPhase::Capture);
            plain_click.connect_released(move |gesture, n_press, _x, y| {
                if n_press != 1 {
                    return;
                }
                let mods = gesture.current_event_state();
                let modified = mods.intersects(
                    gtk::gdk::ModifierType::CONTROL_MASK
                        | gtk::gdk::ModifierType::SHIFT_MASK
                        | gtk::gdk::ModifierType::META_MASK,
                );
                if modified {
                    return;
                }
                if list_box_g.row_at_y(y as i32).is_none() {
                    return;
                }
                let Some(ui_c) = ui_w.upgrade() else {
                    return;
                };
                // The idle callback is one-shot, so it may hold strong
                // refs; only the long-lived gesture closure must be weak.
                let ui_i = ui_c.clone();
                let state_i = state_c.clone();
                let ui_p2 = ui_c;
                let state_p2 = state_c.clone();
                glib::idle_add_local_once(move || {
                    let picked: Vec<usize> = ui_i
                        .list_box
                        .selected_rows()
                        .iter()
                        .map(|r| r.index() as usize)
                        .collect();
                    let row_idx = picked.first().copied();
                    apply_row_selection(&ui_i, &state_i, picked, row_idx);
                    let _ = try_push_detail(&ui_p2, &state_p2);
                });
            });
            list_box.add_controller(plain_click);
        }
        let ui_w = Rc::downgrade(&ui);
        let state_a = state.clone();
        let state_c = state.clone();
        // selected-rows-changed, not row-selected: GtkListBox documents that
        // row-selected does not give the full picture in MULTIPLE mode.
        // This signal fires after the whole selection set is updated.
        list_box.connect_selected_rows_changed(move |list| {
            let picked: Vec<usize> = list
                .selected_rows()
                .iter()
                .map(|r| r.index() as usize)
                .collect();
            let row_idx = picked.first().copied();
            let Some(ui_c) = ui_w.upgrade() else {
                return;
            };
            queue_or_apply_row_selection(&ui_c, &state_c, picked, row_idx);
        });
        let ui_w = Rc::downgrade(&ui);
        list_box.connect_row_activated({
            let sup = suppress_activation.clone();
            move |list, row| {
                if sup.get() {
                    sup.set(false);
                    return;
                }
                let picked: Vec<usize> = list
                    .selected_rows()
                    .iter()
                    .map(|r| r.index() as usize)
                    .collect();
                let Some(ui_a) = ui_w.upgrade() else {
                    return;
                };
                queue_or_apply_row_selection(&ui_a, &state_a, picked, Some(row.index() as usize));
                if !try_push_detail(&ui_a, &state_a) {
                    let ui_i = ui_a.clone();
                    let state_i = state_a.clone();
                    glib::idle_add_local_once(move || {
                        let _ = try_push_detail(&ui_i, &state_i);
                    });
                }
            }
        });
    }

    // Context menu
    let context_idx = Rc::new(Cell::new(None::<usize>));
    {
        let menu_model = gtk::gio::Menu::new();
        menu_model.append(Some("Copy Markdown"), Some("win.copy-sel"));
        menu_model.append(Some("Save Markdown…"), Some("win.save-sel"));
        // Label flips to "Restore Original" when the clicked job is already
        // reflowed (updated in the right-click handler below).
        let reflow_item = gtk::gio::MenuItem::new(Some("Reflow"), Some("win.reflow-sel"));
        menu_model.append_item(&reflow_item);
        // Shown only when the action applies to the clicked job/selection;
        // the label flips between Pause and Resume in the handler below.
        let pause_item = gtk::gio::MenuItem::new(Some("Pause"), Some("win.pause-sel"));
        {
            use gtk::glib::prelude::ToVariant;
            pause_item.set_attribute_value("hidden-when", Some(&"action-disabled".to_variant()));
        }
        menu_model.append_item(&pause_item);
        menu_model.append(Some("Open"), Some("win.open-sel"));
        menu_model.append(Some("Show in Files"), Some("win.reveal-sel"));
        menu_model.append(Some("Select All"), Some("win.select-all"));
        menu_model.append(Some("Remove"), Some("win.remove-sel"));
        // Actions that left the hamburger menu stay reachable here.
        let extras = gtk::gio::Menu::new();
        extras.append(Some("Paste Screenshot or File"), Some("win.paste"));
        extras.append(Some("Clear Completed"), Some("win.clear-completed"));
        menu_model.append_section(None, &extras);

        // Own action (not an ActionEntry) so the context handler can toggle
        // its enabled state per job state; the menu item hides when disabled.
        let act_pause_sel = gtk::gio::SimpleAction::new("pause-sel", None);
        let popover = gtk::PopoverMenu::from_model(Some(&menu_model));
        popover.set_parent(&list_box);
        let gesture = gtk::GestureClick::new();
        gesture.set_button(3);
        {
            let list_box_g = list_box.clone();
            let popover2 = popover.clone();
            let ctx = context_idx.clone();
            let reflow_item_g = reflow_item.clone();
            let pause_item_g = pause_item.clone();
            let pause_action_g = act_pause_sel.clone();
            let state_g = state.clone();
            gesture.connect_pressed(move |_g, _n, x, y| {
                let Some(row) = list_box_g.row_at_y(y as i32) else {
                    // Right-click on empty list area: no target row. Clear
                    // the index so a later menu activation has no stale
                    // target.
                    ctx.set(None);
                    return;
                };
                let idx = row.index() as usize;
                ctx.set(Some(idx));
                let in_selection = list_box_g
                    .selected_rows()
                    .iter()
                    .any(|r| r.index() as usize == idx);
                if !in_selection {
                    list_box_g.select_row(Some(&row));
                }
                // Work out what the pause entry would act on: the whole
                // selection when the clicked row is part of it, else this row.
                let targets: Vec<usize> = if in_selection && list_box_g.selected_rows().len() > 1 {
                    list_box_g
                        .selected_rows()
                        .iter()
                        .map(|r| r.index() as usize)
                        .collect()
                } else {
                    vec![idx]
                };
                let (reflowed, any_running, any_paused) = {
                    let st = state_g.borrow();
                    let get = |i: usize| st.jobs.get(i);
                    // Only actionable states: a finished job is never
                    // paused/resumable, even if a stop left is_paused set.
                    let active = |j: &&Job| !j.finished;
                    (
                        get(idx).map(|j| j.reflowed).unwrap_or(false),
                        targets
                            .iter()
                            .any(|&i| get(i).is_some_and(|j| j.is_pausable())),
                        targets
                            .iter()
                            .any(|&i| get(i).filter(active).map(|j| j.is_paused).unwrap_or(false)),
                    )
                };
                // Reflect the clicked job's state: the same item toggles
                // back to the untouched text.
                reflow_item_g.set_label(Some(if reflowed {
                    "Restore Original"
                } else {
                    "Reflow"
                }));
                // Pause/Resume only when it would do something, like Windows.
                pause_action_g.set_enabled(any_running || any_paused);
                pause_item_g.set_label(Some(if any_running {
                    "Pause"
                } else if any_paused {
                    "Resume"
                } else {
                    "Pause"
                }));
                popover2.set_pointing_to(Some(&gtk::gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
                popover2.popup();
            });
        }
        list_box.add_controller(gesture);

        let ui_w = Rc::downgrade(&ui);
        let state_c = state.clone();
        let ctx = context_idx.clone();
        let copy_action = move |_: &adw::ApplicationWindow,
                                _: &gtk::gio::SimpleAction,
                                _: Option<&glib::Variant>| {
            let Some(idx) = ctx.get() else {
                return;
            };
            let Some(ui_c) = ui_w.upgrade() else {
                return;
            };
            let st = state_c.borrow();
            let targets = context_targets(&ui_c, &st, idx);
            let detail = detail_indices(&st, &targets);
            let text = copy_text_for(&st, &detail);
            drop(st);
            if let Some(display) = gtk::gdk::Display::default() {
                display.clipboard().set_text(&text);
            }
        };

        let ui_w = Rc::downgrade(&ui);
        let state_c = state.clone();
        let ctx = context_idx.clone();
        let window_c = window_widget.downgrade();
        let save_action = move |_: &adw::ApplicationWindow,
                                _: &gtk::gio::SimpleAction,
                                _: Option<&glib::Variant>| {
            let Some(idx) = ctx.get() else {
                return;
            };
            let Some(ui_c) = ui_w.upgrade() else {
                return;
            };
            let Some(window_c) = window_c.upgrade() else {
                return;
            };
            let detail = {
                let st = state_c.borrow();
                let targets = context_targets(&ui_c, &st, idx);
                detail_indices(&st, &targets)
            };
            if detail.is_empty() {
                // fall back to primary selection
                let sel = state_c.borrow().selected;
                if let Some(sel) = sel {
                    save_for_targets(&window_c, &ui_c, &state_c, vec![sel]);
                }
                return;
            }
            save_for_targets(&window_c, &ui_c, &state_c, detail);
        };

        let ui_w = Rc::downgrade(&ui);
        let state_c = state.clone();
        let ctx = context_idx.clone();
        let reflow_action = move |_: &adw::ApplicationWindow,
                                  _: &gtk::gio::SimpleAction,
                                  _: Option<&glib::Variant>| {
            let Some(idx) = ctx.get() else {
                return;
            };
            let Some(ui_c) = ui_w.upgrade() else {
                return;
            };
            let (targets, on) = {
                let st = state_c.borrow();
                let targets = context_targets(&ui_c, &st, idx);
                let on = st.jobs.get(idx).map(|j| !j.reflowed).unwrap_or(false);
                (targets, on)
            };
            set_reflowed(&ui_c, &state_c, &targets, on);
        };

        let ui_w = Rc::downgrade(&ui);
        let state_c = state.clone();
        let ctx = context_idx.clone();
        let pause_action = move |_: &gtk::gio::SimpleAction, _: Option<&glib::Variant>| {
            let Some(idx) = ctx.get() else {
                return;
            };
            let Some(ui_c) = ui_w.upgrade() else {
                return;
            };
            let targets = {
                let st = state_c.borrow();
                context_targets(&ui_c, &st, idx)
            };
            // Snapshot decisions under one borrow; pause_job/resume_job
            // refresh the preview themselves. Finished jobs are excluded:
            // a stopped job keeps is_paused for its "Stopped" label, but
            // this menu does not resume it.
            let (any_running, flags): (bool, Vec<(usize, bool, bool)>) = {
                let st = state_c.borrow();
                let flags: Vec<(usize, bool, bool)> = targets
                    .iter()
                    .map(|&i| {
                        let j = st.jobs.get(i);
                        let active = j.map(|j| !j.finished).unwrap_or(false);
                        (
                            i,
                            active && j.map(|j| j.is_running || j.pending_start).unwrap_or(false),
                            active && j.map(|j| j.is_paused).unwrap_or(false),
                        )
                    })
                    .collect();
                let any_running = flags.iter().any(|&(_, r, _)| r);
                (any_running, flags)
            };
            for (i, running, paused) in flags {
                if any_running && running {
                    // pending children of a folder pause via folder cascade too
                    pause_job(&ui_c, &state_c, i);
                } else if !any_running && paused {
                    resume_job(&ui_c, &state_c, i);
                }
            }
        };
        // The menu item points at win.pause-sel: make the action whose
        // enabled state the context handler flips the actual window action,
        // so hidden-when=action-disabled really hides it for finished jobs.
        act_pause_sel.connect_activate(pause_action);
        window.add_action(&act_pause_sel);

        let ui_w = Rc::downgrade(&ui);
        let state_c = state.clone();
        let ctx = context_idx.clone();
        let open_action = move |_: &adw::ApplicationWindow,
                                _: &gtk::gio::SimpleAction,
                                _: Option<&glib::Variant>| {
            let Some(idx) = ctx.get() else {
                return;
            };
            let Some(ui_c) = ui_w.upgrade() else {
                return;
            };
            let path = state_c.borrow().jobs.get(idx).map(|j| j.path.clone());
            if let Some(path) = path {
                open_job_path(&ui_c, &path);
            }
        };

        let ui_w = Rc::downgrade(&ui);
        let state_c = state.clone();
        let ctx = context_idx.clone();
        let reveal_action = move |_: &adw::ApplicationWindow,
                                  _: &gtk::gio::SimpleAction,
                                  _: Option<&glib::Variant>| {
            let Some(idx) = ctx.get() else {
                return;
            };
            let Some(ui_c) = ui_w.upgrade() else {
                return;
            };
            let path = state_c.borrow().jobs.get(idx).map(|j| j.path.clone());
            if let Some(path) = path {
                reveal_job_path(&ui_c, &path);
            }
        };

        let ui_w = Rc::downgrade(&ui);
        let state_c = state.clone();
        let ctx = context_idx.clone();
        let remove_action = move |_: &adw::ApplicationWindow,
                                  _: &gtk::gio::SimpleAction,
                                  _: Option<&glib::Variant>| {
            let idx = ctx.get();
            let Some(ui_c) = ui_w.upgrade() else {
                return;
            };
            let targets = {
                let st = state_c.borrow();
                match idx {
                    Some(idx) => context_targets(&ui_c, &st, idx),
                    None => picked_indices(&ui_c, &st),
                }
            };
            if !targets.is_empty() {
                remove_indices(&ui_c, &state_c, &targets);
            }
        };

        let list_box_all = list_box.clone();
        let select_all_action = move |_: &adw::ApplicationWindow,
                                      _: &gtk::gio::SimpleAction,
                                      _: Option<&glib::Variant>| {
            list_box_all.select_all();
        };

        window.add_action_entries([
            gtk::gio::ActionEntry::<adw::ApplicationWindow>::builder("copy-sel")
                .activate(copy_action)
                .build(),
            gtk::gio::ActionEntry::<adw::ApplicationWindow>::builder("save-sel")
                .activate(save_action)
                .build(),
            gtk::gio::ActionEntry::<adw::ApplicationWindow>::builder("reflow-sel")
                .activate(reflow_action)
                .build(),
            gtk::gio::ActionEntry::<adw::ApplicationWindow>::builder("open-sel")
                .activate(open_action)
                .build(),
            gtk::gio::ActionEntry::<adw::ApplicationWindow>::builder("reveal-sel")
                .activate(reveal_action)
                .build(),
            gtk::gio::ActionEntry::<adw::ApplicationWindow>::builder("remove-sel")
                .activate(remove_action)
                .build(),
            gtk::gio::ActionEntry::<adw::ApplicationWindow>::builder("select-all")
                .activate(select_all_action)
                .build(),
        ]);
    }

    // Shared paste logic (menu action + Ctrl+V key controller).
    // Clipboard reads are async in gdk4: try texture first, then text,
    // in callbacks.
    let paste_try: Rc<PasteTry> = Rc::new(|ui_c, state_c| {
        let Some(display) = gtk::gdk::Display::default() else {
            return false;
        };
        let clipboard = display.clipboard();
        let ui_t = ui_c.clone();
        let state_t = state_c.clone();
        let clipboard2 = clipboard.clone();
        clipboard.read_texture_async(None::<&gtk::gio::Cancellable>, move |tex_result| {
            if let Ok(Some(tex)) = tex_result {
                handle_texture(&ui_t, &state_t, &tex);
                return;
            }
            let ui_t = ui_t.clone();
            let state_t = state_t.clone();
            clipboard2.read_text_async(None::<&gtk::gio::Cancellable>, move |text_result| {
                let Ok(Some(text)) = text_result else {
                    return;
                };
                let text_str = text.to_string();
                let has_file_uri = text_str.lines().any(|l| l.trim().starts_with("file://"));
                let trimmed = text_str.trim();
                let is_url = trimmed.starts_with("http://") || trimmed.starts_with("https://");
                if has_file_uri {
                    handle_string_ingest(&ui_t, &state_t, &text_str);
                } else if is_url {
                    download_and_handle(ui_t.clone(), state_t.clone(), trimmed.to_string());
                }
            });
        });
        true
    });

    // Picker actions: Ctrl+O (win.open-files) and the Open button's
    // popover choose-files ask for files; choose-folder asks for a
    // folder. All go through present_open_dialog, which owns the
    // Files/Folder split.
    for (action, mode) in [
        (act_open_files.clone(), PickMode::Files),
        (act_choose_files.clone(), PickMode::Files),
        (act_choose_folder.clone(), PickMode::Folder),
    ] {
        let window = window.downgrade();
        let ui_w = Rc::downgrade(&ui);
        let state_c = state.clone();
        action.connect_activate(move |_, _| {
            let (Some(window), Some(ui_c)) = (window.upgrade(), ui_w.upgrade()) else {
                return;
            };
            present_open_dialog(&window, &ui_c, &state_c, mode);
        });
    }

    act_search.connect_activate({
        let entry = search_entry.clone();
        move |_, _| {
            // Search is always visible: Ctrl+F selects the query so typing
            // replaces it.
            entry.grab_focus();
            entry.select_region(0, -1);
        }
    });

    act_save.connect_activate({
        let window = window_widget.downgrade();
        let ui_w = Rc::downgrade(&ui);
        let state_c = state.clone();
        move |_, _| {
            let (Some(window), Some(ui_c)) = (window.upgrade(), ui_w.upgrade()) else {
                return;
            };
            let detail = {
                let st = state_c.borrow();
                let picked = picked_indices(&ui_c, &st);
                detail_indices(&st, &picked)
            };
            save_for_targets(&window, &ui_c, &state_c, detail);
        }
    });

    cancel_button.connect_clicked({
        let ui_w = Rc::downgrade(&ui);
        let state_c = state.clone();
        move |_| {
            let Some(ui_c) = ui_w.upgrade() else {
                return;
            };
            let targets = {
                let st = state_c.borrow();
                let picked = picked_indices(&ui_c, &st);
                detail_indices(&st, &picked)
            };
            let running: Vec<usize> = {
                let st = state_c.borrow();
                targets
                    .iter()
                    .copied()
                    .filter(|&i| st.jobs.get(i).is_some_and(|j| j.is_pausable()))
                    .collect()
            };
            for i in running {
                pause_job(&ui_c, &state_c, i);
            }
        }
    });

    act_copy.connect_activate({
        let ui_w = Rc::downgrade(&ui);
        let state_c = state.clone();
        move |_, _| {
            let Some(ui_c) = ui_w.upgrade() else {
                return;
            };
            let st = state_c.borrow();
            let picked = picked_indices(&ui_c, &st);
            let detail = detail_indices(&st, &picked);
            let text = copy_text_for(&st, &detail);
            drop(st);
            if let Some(display) = gtk::gdk::Display::default() {
                display.clipboard().set_text(&text);
            }
        }
    });

    act_paste.connect_activate({
        let ui_w = Rc::downgrade(&ui);
        let state_c = state.clone();
        let paste_try = paste_try.clone();
        move |_, _| {
            let Some(ui_c) = ui_w.upgrade() else {
                return;
            };
            paste_try(&ui_c, &state_c);
        }
    });

    // These actions live on the window, so a strong window capture would
    // make the window own a closure that owns the window (a cycle that
    // survives close). Weak refs break it.
    act_settings.connect_activate({
        let window = window_widget.downgrade();
        let state_c = state.clone();
        move |_, _| {
            if let Some(window) = window.upgrade() {
                build_settings_window(&window, &state_c);
            }
        }
    });
    act_shortcuts.connect_activate({
        let window = window_widget.downgrade();
        move |_, _| {
            if let Some(window) = window.upgrade() {
                show_shortcuts_dialog(&window);
            }
        }
    });
    act_about.connect_activate({
        let window = window_widget.downgrade();
        move |_, _| {
            if let Some(window) = window.upgrade() {
                show_about_dialog(&window);
            }
        }
    });

    // Release finished rows (and their output) on demand. A finished
    // folder is only cleared when all its children are finished too:
    // remove_indices would otherwise take a running child with it.
    act_clear_completed.connect_activate({
        let ui_w = Rc::downgrade(&ui);
        let state_c = state.clone();
        move |_, _| {
            let targets: Vec<usize> = {
                let st = state_c.borrow();
                st.jobs
                    .iter()
                    .enumerate()
                    .filter(|(i, j)| {
                        j.finished
                            && !j.is_running
                            && (!j.is_folder
                                || children_indices(&st, *i)
                                    .iter()
                                    .all(|&k| st.jobs[k].finished))
                    })
                    .map(|(i, _)| i)
                    .collect()
            };
            if targets.is_empty() {
                return;
            }
            let Some(ui_c) = ui_w.upgrade() else {
                return;
            };
            remove_indices(&ui_c, &state_c, &targets);
        }
    });

    // Header icon buttons. Open is files-first, with the folder picker on
    // Shift+click or right click; the empty-state button is files-only
    // (the Open dialog cannot return folders in practice).
    {
        // Capture-phase modifier probe: GtkButton's own click gesture
        // must keep working, so this gesture only records the press
        // modifiers instead of claiming the sequence; connect_clicked
        // (which fires on release) reads the cell.
        let mods = Rc::new(Cell::new(gtk::gdk::ModifierType::empty()));
        {
            let mods_c = mods.clone();
            let press = gtk::GestureClick::new();
            press.set_button(1);
            press.set_propagation_phase(gtk::PropagationPhase::Capture);
            press.connect_pressed(move |gesture, _, _, _| {
                mods_c.set(gesture.current_event_state());
            });
            open_button.add_controller(press);
        }
        let window_c = window.downgrade();
        let ui_w = Rc::downgrade(&ui);
        let state_c = state.clone();
        open_button.connect_clicked(move |_| {
            let (Some(window_c), Some(ui_c)) = (window_c.upgrade(), ui_w.upgrade()) else {
                return;
            };
            let mode = if mods.get().contains(gtk::gdk::ModifierType::SHIFT_MASK) {
                PickMode::Folder
            } else {
                PickMode::Files
            };
            present_open_dialog(&window_c, &ui_c, &state_c, mode);
        });

        // Right click: the same two choices as plain / Shift+click, in a
        // popover anchored to the button at the pointer.
        let menu_model = gtk::gio::Menu::new();
        menu_model.append(Some("Choose Files…"), Some("win.choose-files"));
        menu_model.append(Some("Choose Folder…"), Some("win.choose-folder"));
        let popover = gtk::PopoverMenu::from_model(Some(&menu_model));
        popover.set_parent(&open_button);
        let right_click = gtk::GestureClick::new();
        right_click.set_button(3);
        let popover_c = popover.clone();
        right_click.connect_pressed(move |_, _, x, y| {
            popover_c.set_pointing_to(Some(&gtk::gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
            popover_c.popup();
        });
        open_button.add_controller(right_click);

        let a = act_save.clone();
        save_button.connect_clicked(move |_| a.activate(None::<&glib::Variant>));
        let a = act_copy.clone();
        copy_button.connect_clicked(move |_| a.activate(None::<&glib::Variant>));
        // Copy follows the same enabled state as the menu action.
        {
            let button = copy_button.downgrade();
            act_copy.connect_enabled_notify(move |action| {
                if let Some(button) = button.upgrade() {
                    button.set_sensitive(action.is_enabled());
                }
            });
        }
        let window_c = window.downgrade();
        let ui_w = Rc::downgrade(&ui);
        let state_c = state.clone();
        sidebar_empty_button.connect_clicked(move |_| {
            let (Some(window_c), Some(ui_c)) = (window_c.upgrade(), ui_w.upgrade()) else {
                return;
            };
            present_open_dialog(&window_c, &ui_c, &state_c, PickMode::Files);
        });
    }
    for action in [
        &act_open_files,
        &act_choose_files,
        &act_choose_folder,
        &act_search,
        &act_save,
        &act_copy,
        &act_paste,
        &act_reflow,
        &act_inspector,
        &act_settings,
        &act_shortcuts,
        &act_about,
        &act_clear_completed,
    ] {
        window.add_action(action);
    }

    // Drop ingest on the whole window content root. GtkDropTarget takes a
    // single GType, so register one target per accepted type.
    {
        let file_target =
            gtk::DropTarget::new(gtk::gio::File::static_type(), gtk::gdk::DragAction::COPY);
        let ui_w = Rc::downgrade(&ui);
        let state_c = state.clone();
        file_target.connect_drop(move |_, value, _, _| {
            let Ok(file) = value.get::<gtk::gio::File>() else {
                return false;
            };
            let Some(path) = file.path() else {
                return false;
            };
            let Some(ui_c) = ui_w.upgrade() else {
                return false;
            };
            if path.is_dir() {
                start_folder_job(&ui_c, &state_c, path);
            } else {
                start_file_job(&ui_c, &state_c, path, false, true);
            }
            true
        });
        root.add_controller(file_target);

        // A bare G_TYPE_STRING target only matches text/plain formats, so
        // file-manager drops (which offer text/uri-list, not GFile) would
        // never be accepted. Register the uri-list format explicitly; the
        // delivered value is still a string handled by handle_string_ingest.
        let text_target = gtk::DropTarget::builder()
            .actions(gtk::gdk::DragAction::COPY)
            .formats(&gtk::gdk::ContentFormats::new(&[
                "text/uri-list",
                "text/plain;charset=utf-8",
                "text/plain",
            ]))
            .build();
        let ui_w = Rc::downgrade(&ui);
        let state_c = state.clone();
        text_target.connect_drop(move |_, value, _, _| {
            let Ok(text) = value.get::<glib::GString>() else {
                return false;
            };
            let Some(ui_c) = ui_w.upgrade() else {
                return false;
            };
            handle_string_ingest(&ui_c, &state_c, &text);
            true
        });
        root.add_controller(text_target);

        let tex_target =
            gtk::DropTarget::new(gtk::gdk::Texture::static_type(), gtk::gdk::DragAction::COPY);
        let ui_w = Rc::downgrade(&ui);
        let state_c = state.clone();
        tex_target.connect_drop(move |_, value, _, _| {
            let Ok(tex) = value.get::<gtk::gdk::Texture>() else {
                return false;
            };
            let Some(ui_c) = ui_w.upgrade() else {
                return false;
            };
            handle_texture(&ui_c, &state_c, &tex);
            true
        });
        root.add_controller(tex_target);
    }

    // Keyboard shortcuts
    {
        let key_controller = gtk::EventControllerKey::new();
        let ui_w = Rc::downgrade(&ui);
        let state_c = state.clone();
        let paste_try = paste_try.clone();
        let window_c = window.downgrade();
        key_controller.connect_key_pressed(move |_, keyval, _, modifiers| {
            let (Some(ui_c), Some(window_c)) = (ui_w.upgrade(), window_c.upgrade()) else {
                return glib::Propagation::Proceed;
            };
            let ctrl = modifiers.contains(gtk::gdk::ModifierType::CONTROL_MASK);
            let ch = keyval.to_unicode().map(|c| c.to_ascii_lowercase());
            let focus = GtkWindowExt::focus(window_c.upcast_ref::<gtk::Window>());
            // The focus widget is usually a child (GtkText inside the
            // GtkSearchEntry, a row inside the list), not the container
            // itself, so walk ancestors instead of comparing identity.
            let focus_is_text = widget_is_or_inside(focus.as_ref(), &ui_c.search_widget)
                || widget_is_or_inside(focus.as_ref(), &ui_c.text_view_widget);

            // Ctrl+O/F/S/Shift+C/I/comma arrive via application accels
            // (win.open-files / win.search / win.save / win.copy /
            // win.inspector / win.settings); only focus-sensitive keys
            // remain here.
            if ctrl && ch == Some('a') && !focus_is_text {
                ui_c.list_box.select_all();
                return glib::Propagation::Stop;
            }
            if ctrl && ch == Some('v') && !focus_is_text {
                return if paste_try(&ui_c, &state_c) {
                    glib::Propagation::Stop
                } else {
                    glib::Propagation::Proceed
                };
            }
            if keyval == gtk::gdk::Key::Delete || keyval == gtk::gdk::Key::BackSpace {
                if focus_is_text {
                    return glib::Propagation::Proceed;
                }
                let focus_is_list =
                    widget_is_or_inside(focus.as_ref(), ui_c.list_box.upcast_ref::<gtk::Widget>());
                let focus_is_window = focus.is_none();
                if focus_is_list || focus_is_window {
                    let targets = {
                        let st = state_c.borrow();
                        picked_indices(&ui_c, &st)
                    };
                    if !targets.is_empty() {
                        remove_indices(&ui_c, &state_c, &targets);
                        return glib::Propagation::Stop;
                    }
                }
                return glib::Propagation::Proceed;
            }
            glib::Propagation::Proceed
        });
        window.add_controller(key_controller);
    }

    refresh_preview(&ui, &state.borrow());

    // Event-driven job updates: the core dispatcher's sink forwards
    // coalesced batches over the two channels and handle_job_snapshot runs
    // them on the main thread. The core delivers queued/running/terminal
    // state for every job by itself.
    {
        let ui_c = ui.clone();
        let state_c = state.clone();
        let toast_c = toast_overlay.clone();
        let mut rx = futures_util::stream::select(job_rx, terminal_rx);
        glib::MainContext::default().spawn_local(async move {
            use futures_util::StreamExt;
            while let Some(msg) = rx.next().await {
                handle_job_snapshot(&ui_c, &state_c, &toast_c, msg);
            }
        });
    }
}
