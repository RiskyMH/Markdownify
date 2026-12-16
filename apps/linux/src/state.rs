use libadwaita as adw;
use std::cell::{Cell, RefCell};
use std::time::Instant;

use crate::job::*;
use crate::settings::*;

/// One core event batch forwarded by the core dispatcher's sink to the
/// main thread. Plain data only — the sink holds no GTK objects. Assets
/// are intentionally dropped (markdown-only payload by design).
pub(crate) struct JobSnapshot {
    pub(crate) core_id: u64,
    pub(crate) state: markdownify_core::JobState,
    pub(crate) events: Vec<markdownify_core::JobEvent>,
    pub(crate) output: Option<String>,
    /// Core-derived phase/engine/status view: never re-derived from
    /// message strings by the frontend.
    pub(crate) view: markdownify_core::JobView,
    /// Word count of the terminal Markdown (0 for non-terminal batches).
    pub(crate) word_count: u32,
    pub(crate) is_terminal: bool,
}

// ---------------------------------------------------------------- State / UI refs

pub(crate) struct State {
    pub(crate) jobs: Vec<Job>,
    pub(crate) status_labels: Vec<gtk::Label>,
    /// Trailing badges: size for idle files, percent while running, and the
    /// file count for idle folders. Indexed like `jobs`/`status_labels`.
    pub(crate) row_badges: Vec<gtk::Label>,
    pub(crate) selected: Option<usize>,
    pub(crate) settings: Settings,
    pub(crate) search_text: String,
    /// Open Settings windows (their common GtkWindow base), so closing
    /// the main window can close them.
    pub(crate) settings_windows: Vec<gtk::Window>,
}

/// What the inspector preview area currently shows. An enum keeps the
/// three states explicit and can never collide with a real path.
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum PreviewKey {
    /// Nothing selected: the preview area is cleared.
    None,
    /// Multi-selection summary: one shared icon.
    Multi,
    /// A single job, keyed by its path so the preview rebuilds only when
    /// the target file changes.
    Job(String),
}

/// One lightweight row in the many-file selection summary (no full
/// preview). A plain value type so it can travel through the lazy
/// GtkListView model instead of being built as a widget up front.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct SummaryItem {
    pub(crate) icon: &'static str,
    pub(crate) name: String,
    pub(crate) subtitle: String,
    pub(crate) chars: String,
}

pub(crate) struct HighlightTags {
    pub(crate) body: gtk::TextTag,
    pub(crate) headings: Vec<gtk::TextTag>,
    pub(crate) bold: gtk::TextTag,
    pub(crate) italic: gtk::TextTag,
    pub(crate) code: gtk::TextTag,
    pub(crate) link: gtk::TextTag,
    pub(crate) dim: gtk::TextTag,
    pub(crate) fence: gtk::TextTag,
}

pub(crate) struct UiRefs {
    pub(crate) list_box: gtk::ListBox,
    // Detail pane switches between the text preview and the lightweight
    // many-file summary (more than eight selected jobs). The summary is a
    // lazy GtkListView over a ListStore of SummaryItem values.
    pub(crate) editor_scroll: gtk::ScrolledWindow,
    pub(crate) summary_container: gtk::Box,
    pub(crate) summary_header: gtk::Label,
    pub(crate) summary_store: gtk::gio::ListStore,
    // Last values pushed into the summary model: live updates splice only
    // the rows that actually changed instead of rebuilding every item.
    pub(crate) summary_snapshot: RefCell<Vec<SummaryItem>>,
    pub(crate) buffer: gtk::TextBuffer,
    pub(crate) text_view_widget: gtk::Widget,
    pub(crate) search_widget: gtk::Widget,
    pub(crate) sidebar_stack: gtk::Stack,
    pub(crate) spinner: gtk::Spinner,
    pub(crate) save_button: gtk::Button,
    pub(crate) cancel_button: gtk::Button,
    pub(crate) tags: HighlightTags,
    // Adaptive master-detail chrome (NavigationSplitView/NavigationView).
    pub(crate) nav_view: adw::NavigationView,
    pub(crate) detail_page: adw::NavigationPage,
    pub(crate) split_view: adw::NavigationSplitView,
    pub(crate) detail_title: adw::WindowTitle,
    // Primary-menu actions (mirrored by the header icon buttons).
    pub(crate) act_save: gtk::gio::SimpleAction,
    pub(crate) act_copy: gtk::gio::SimpleAction,
    pub(crate) act_reflow: gtk::gio::SimpleAction,
    pub(crate) act_inspector: gtk::gio::SimpleAction,
    pub(crate) last_preview_key: RefCell<PreviewKey>,
    // Inspector
    pub(crate) insp_title: gtk::Label,
    pub(crate) insp_caption: gtk::Label,
    // Metadata rows follow the AdwActionRow property pattern: the field
    // name is the title, the value is the subtitle (see `.property`).
    pub(crate) insp_kind_row: adw::ActionRow,
    pub(crate) insp_format_row: adw::ActionRow,
    pub(crate) insp_engine_row: adw::ActionRow,
    pub(crate) insp_chars_row: adw::ActionRow,
    pub(crate) insp_words_row: adw::ActionRow,
    pub(crate) insp_size_row: adw::ActionRow,
    pub(crate) insp_activity: gtk::Label,
    pub(crate) insp_activity_group: adw::PreferencesGroup,
    pub(crate) insp_preview_box: gtk::Box,
    /// Error footer under the preview (failed job message, not just the
    /// truncated sidebar subtitle).
    pub(crate) error_banner: adw::Banner,
    // Which job the preview buffer currently shows (None = no job or a
    // combined multi-selection) and the byte offset of its output
    // already copied into the buffer. Lets a streaming delta append just
    // the new suffix instead of re-copying the whole growing output.
    pub(crate) buffer_job: Cell<Option<usize>>,
    pub(crate) buffer_synced: Cell<usize>,
    // Toast surface shared with ingest/save/launch helpers, and the
    // streaming inspector's last rebuild time (throttled like the
    // preview sync so a long output does not make each batch O(n)).
    pub(crate) toast_overlay: adw::ToastOverlay,
    pub(crate) last_inspector_sync: Cell<Option<Instant>>,
}

impl UiRefs {
    /// Show a transient error/status message in the main window's overlay.
    pub(crate) fn toast(&self, message: &str) {
        self.toast_overlay.add_toast(adw::Toast::new(message));
    }
}
