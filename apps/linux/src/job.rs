use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use markdownify_core::{FileClass, FileKind, JobState};

// ---------------------------------------------------------------- Job

pub(crate) struct Job {
    /// Stable identity of this row, independent of its index or path.
    /// Background work (a folder scan) resolves its job by this id, so a
    /// removed/re-added row or a duplicate path can never receive another
    /// job's result.
    pub(crate) uid: u64,
    pub(crate) path: PathBuf,
    pub(crate) display_name_opt: Option<String>,
    pub(crate) parent_idx: Option<usize>,
    pub(crate) is_folder: bool,
    /// The core's classification of `path`, kept so kind/icon/preview
    /// questions never re-sniff the file or drift from the converter.
    pub(crate) class: FileClass,
    pub(crate) core_id: Option<u64>,
    pub(crate) output: String,
    /// Original text retained only while `reflowed` is on. Keeping it
    /// optional (instead of a second always-populated String) means the
    /// common reflow-off case stores the markdown once, not twice.
    pub(crate) raw_output: Option<String>,
    pub(crate) reflowed: bool,
    /// Length of the raw text that produced the current `output`. Re-running
    /// the O(n) reflower for an unchanged document is wasted main-thread
    /// work, so syncs compare against this; None means "must re-reflow"
    /// (after a clear/replace, where equal lengths can still be different
    /// text).
    pub(crate) reflowed_raw_len: Option<usize>,
    pub(crate) status: String,
    /// The core's last reported state. `status` is display text (it can
    /// be an error message or a phase label like "Done"), so lifecycle
    /// decisions branch on this enum instead of comparing that string.
    pub(crate) core_state: Option<JobState>,
    /// Phase code of the latest batch (see `phase_label_code`). The row
    /// subtitle renders it instead of parsing the display `status`.
    pub(crate) phase_code: i32,
    pub(crate) percent: Option<f32>,
    pub(crate) is_error: bool,
    pub(crate) is_running: bool,
    pub(crate) is_paused: bool,
    pub(crate) pending_start: bool,
    pub(crate) resume_clear: bool,
    pub(crate) finished: bool,
    /// Set when the folder scan added this child as an unsupported entry:
    /// it never starts a conversion, so the folder rollup counts it as
    /// skipped instead of inferring it from the file class.
    pub(crate) is_skipped: bool,
    pub(crate) is_temp_source: bool,
    pub(crate) word_count: usize,
    pub(crate) size_bytes: u64,
    pub(crate) log: Vec<String>,
    /// Monotonic start mark for Activity-log elapsed suffixes (set on the
    /// first event of a run).
    pub(crate) started: Option<Instant>,
    pub(crate) engine_label: String,
    /// Engine-kind code of the winning engine (see `engine_kind_label`),
    /// paired with `engine_label` in the inspector.
    pub(crate) engine_kind_code: i32,
    pub(crate) last_sync: Instant,
}

impl Job {
    /// The un-reflowed text: the retained original when reflowed,
    /// otherwise `output` itself (no duplicate storage).
    pub(crate) fn raw_text(&self) -> &str {
        self.raw_output.as_deref().unwrap_or(&self.output)
    }
    /// Append a streamed delta to the raw text in place.
    pub(crate) fn append_raw(&mut self, text: &str) {
        match self.raw_output.as_mut() {
            Some(raw) => raw.push_str(text),
            None => self.output.push_str(text),
        }
    }
    pub(crate) fn clear_raw(&mut self) {
        match self.raw_output.as_mut() {
            Some(raw) => raw.clear(),
            None => self.output.clear(),
        }
        // Clear the length key so the next reflow sync runs even if the
        // new text matches the previous length.
        self.reflowed_raw_len = None;
    }
    /// Replace the raw text (terminal output snapshot). When
    /// reflowed, `output` is re-derived by the caller.
    pub(crate) fn set_raw(&mut self, text: String) {
        match self.raw_output.as_mut() {
            Some(raw) => *raw = text,
            None => self.output = text,
        }
        self.reflowed_raw_len = None;
    }
    pub(crate) fn display_name(&self) -> String {
        if let Some(d) = &self.display_name_opt {
            return d.clone();
        }
        self.path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.path.to_string_lossy().into_owned())
    }
    pub(crate) fn extension(&self) -> String {
        self.path
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default()
    }
    pub(crate) fn is_checkpointable(&self) -> bool {
        self.class.checkpointable
    }
    /// Work the pause/stop control can act on: not finished, and either
    /// running or queued to start.
    pub(crate) fn is_pausable(&self) -> bool {
        !self.finished && (self.is_running || self.pending_start)
    }
    pub(crate) fn is_plain_text_source(&self) -> bool {
        self.class.plain_text
    }
    pub(crate) fn is_video(&self) -> bool {
        self.class.is_video
    }
    pub(crate) fn is_audio(&self) -> bool {
        self.class.is_audio
    }
    pub(crate) fn is_image(&self) -> bool {
        self.class.is_image
    }
    pub(crate) fn is_pdf(&self) -> bool {
        self.extension() == "pdf"
    }
    /// Sidebar row subtitle: live/useful text only. Finished rows show
    /// nothing (the preview and inspector carry the result), a plain
    /// cancel is silent too, skipped and failed rows keep their one-line
    /// reason, and folders keep their rollup summary.
    pub(crate) fn row_subtitle(&self) -> String {
        if self.is_folder {
            // Live rollup only while the folder is working. An idle folder
            // is one clean line: its file count is the trailing badge.
            return if self.is_running || self.is_paused {
                self.status.clone()
            } else {
                String::new()
            };
        }
        if self.is_skipped {
            return "Skipped - unsupported type".to_string();
        }
        if self.is_error {
            return self.status.clone();
        }
        if self.is_paused {
            return if self.is_checkpointable() {
                "Paused"
            } else {
                "Stopped"
            }
            .to_string();
        }
        match self.core_state {
            Some(JobState::Succeeded) | Some(JobState::Cancelled) => return String::new(),
            Some(JobState::Failed) => return self.status.clone(),
            _ => {}
        }
        match self.phase_code {
            // Failed: keep the reason even before `is_error` is set.
            PHASE_FAILED => return self.status.clone(),
            // Done / Cancelled: nothing left to act on.
            PHASE_DONE | PHASE_CANCELLED => return String::new(),
            _ => {}
        }
        if self.pending_start || self.phase_code == PHASE_QUEUED {
            return "Queued".to_string();
        }
        if !self.is_running {
            return String::new();
        }
        let label = phase_label_code(self.phase_code);
        match self.percent {
            Some(p) => format!("{} {}%", label, p.clamp(0.0, 100.0) as i32),
            None => label.to_string(),
        }
    }
    /// Inspector Engine value ("<Kind> · <label>"), or None when the core
    /// supplied no label. The core's generic "host engine" label is hidden
    /// on Linux: no host engine is registered here.
    pub(crate) fn engine_display(&self) -> Option<String> {
        let label = self.engine_label.trim();
        if label.is_empty() || label.eq_ignore_ascii_case("host engine") {
            return None;
        }
        let kind = engine_kind_label(self.engine_kind_code);
        Some(if kind.is_empty() {
            label.to_string()
        } else {
            format!("{} · {}", kind, label)
        })
    }
    pub(crate) fn kind_label(&self) -> &'static str {
        if self.is_folder {
            return "Folder";
        }
        match self.class.kind {
            FileKind::Text | FileKind::Other => "Text",
            FileKind::Markup => "Markup",
            FileKind::Data => "Data",
            FileKind::Document => "Document",
            FileKind::Spreadsheet => "Spreadsheet",
            FileKind::Slides => "Slides",
            FileKind::Image => "Image",
            FileKind::Audio => "Audio",
            FileKind::Video => "Video",
            FileKind::Archive => "Archive",
            FileKind::Database => "Database",
            FileKind::Folder => "Folder",
        }
    }
    pub(crate) fn icon_name(&self) -> &'static str {
        if self.is_folder {
            return "folder";
        }
        // Media flags first: the icon is a UI choice, but which family a
        // path belongs to comes from the core class, never a local list.
        if self.class.is_image {
            return "image-x-generic";
        }
        if self.class.is_video {
            return "video-x-generic";
        }
        if self.class.is_audio {
            return "audio-x-generic";
        }
        match self.class.kind {
            FileKind::Spreadsheet => "x-office-spreadsheet",
            FileKind::Slides => "x-office-presentation",
            FileKind::Document => "x-office-document",
            FileKind::Markup => "text-html",
            // Adwaita has no application-json/application-zip; these are the
            // stock generic data/archive mimetype icons.
            FileKind::Data => "text-x-generic",
            FileKind::Archive => "package-x-generic",
            FileKind::Database => "drive-harddisk-symbolic",
            FileKind::Text => "text-x-generic",
            FileKind::Folder => "folder",
            FileKind::Image => "image-x-generic",
            FileKind::Audio => "audio-x-generic",
            FileKind::Video => "video-x-generic",
            FileKind::Other => "text-x-generic",
        }
    }
}

// JobPhase codes (`MD_PHASE_*`, mirrored from
// `markdownify_core::modes::JobPhase`): named so branches read as phases
// instead of bare numbers.
const PHASE_QUEUED: i32 = 0;
const PHASE_RUNNING: i32 = 1;
const PHASE_OCR: i32 = 2;
const PHASE_SPEECH: i32 = 3;
const PHASE_CAPTIONS: i32 = 4;
const PHASE_REFLOW: i32 = 5;
const PHASE_DONE: i32 = 6;
const PHASE_FAILED: i32 = 7;
const PHASE_CANCELLED: i32 = 8;

/// Speech and caption phases stream volatile partial text: the UI shows the
/// phase label instead of the ever-changing partial.
pub(crate) fn phase_is_volatile(code: i32) -> bool {
    matches!(code, PHASE_SPEECH | PHASE_CAPTIONS)
}

/// Short English label for a phase code. Shared by the row subtitle and
/// the status detail, so every surface names a phase the same way.
pub(crate) fn phase_label_code(code: i32) -> &'static str {
    match code {
        PHASE_QUEUED => "Queued",
        PHASE_RUNNING => "Converting",
        PHASE_OCR => "Recognizing text",
        PHASE_SPEECH => "Transcribing",
        PHASE_CAPTIONS => "Reading captions",
        PHASE_REFLOW => "Reflowing",
        PHASE_DONE => "Done",
        PHASE_FAILED => "Failed",
        PHASE_CANCELLED => "Cancelled",
        _ => "Converting",
    }
}

/// Short name of an engine-kind code for the inspector's Engine row.
/// Empty for `None`/unknown: the core label then stands alone.
pub(crate) fn engine_kind_label(code: i32) -> &'static str {
    match code {
        1 => "OCR",
        2 => "Speech",
        3 => "Captions",
        4 => "Rich text",
        5 => "Contacts",
        6 => "Text",
        7 => "PDF text",
        8 => "PDF render",
        9 => "Other",
        _ => "",
    }
}

pub(crate) fn format_size(bytes: u64) -> String {
    if bytes == 0 {
        return String::new();
    }
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{} B", bytes)
    } else if v >= 100.0 {
        format!("{:.0} {}", v, UNITS[i])
    } else {
        format!("{:.1} {}", v, UNITS[i])
    }
}

pub(crate) fn new_job(
    path: PathBuf,
    display_name_opt: Option<String>,
    parent_idx: Option<usize>,
    is_folder: bool,
    status: &str,
    is_running: bool,
    pending_start: bool,
    is_temp_source: bool,
    reflowed: bool,
) -> Job {
    let size_bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    let class = markdownify_core::classify_path(&path);
    static NEXT_UID: AtomicU64 = AtomicU64::new(1);
    Job {
        uid: NEXT_UID.fetch_add(1, Ordering::Relaxed),
        path,
        display_name_opt,
        parent_idx,
        is_folder,
        class,
        core_id: None,
        output: String::new(),
        raw_output: None,
        reflowed,
        reflowed_raw_len: None,
        status: status.to_string(),
        core_state: None,
        phase_code: 0,
        percent: None,
        is_error: false,
        is_running,
        is_paused: false,
        pending_start,
        resume_clear: false,
        finished: false,
        is_skipped: false,
        is_temp_source,
        word_count: 0,
        size_bytes,
        log: Vec::new(),
        started: None,
        engine_label: String::new(),
        engine_kind_code: 0,
        last_sync: Instant::now(),
    }
}
