//! Typed C ABI (ABI v1) for non-Rust frontends (Swift / C# / Kotlin-JNA / C).
//!
//! The canonical header is `core/include/markdownify.h`; this module is
//! its Rust implementation. The ABI is built from plain C structs
//! (`MdStr`, `MdEvent`, `MdBatch`, `MdFolderReport`, `MdLayout`) and
//! integer status codes — no JSON crosses the boundary.
//!
//! Ownership: every `MdStr` passed *in* is borrowed for the call only
//! (UTF-8, not NUL-terminated, may contain embedded NULs). Every `MdStr`
//! handed *out* is owned by the caller and must be released with
//! [`md_str_free`] (empty is `{NULL, 0}`). Event batches are borrowed
//! for the duration of the callback.

use std::ffi::c_void;
use std::os::raw::c_char;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use crate::modes::JobPhase;
use crate::{EventBatch, JobEvent, JobState, JobView};

/// Current ABI major version reported by [`md_abi_version`] and
/// `MdBatch`.
pub const MD_ABI_VERSION: u32 = 1;

// Status codes (frozen).
pub const MD_OK: i32 = 0;
pub const MD_ERR_INVALID_ARGUMENT: i32 = 1;
pub const MD_ERR_UNKNOWN_JOB: i32 = 2;
pub const MD_ERR_UNSUPPORTED: i32 = 3;
pub const MD_ERR_ABI_MISMATCH: i32 = 4;
pub const MD_ERR_CONVERSION: i32 = 5;
pub const MD_ERR_IO: i32 = 6;

// Event tags (frozen).
pub const MD_EVENT_PROGRESS: i32 = 0;
pub const MD_EVENT_OUTPUT_DELTA: i32 = 1;
pub const MD_EVENT_COMPLETED: i32 = 2;
pub const MD_EVENT_FAILED: i32 = 3;
pub const MD_EVENT_CANCELLED: i32 = 4;

// Job states (frozen).
pub const MD_STATE_QUEUED: i32 = 0;
pub const MD_STATE_RUNNING: i32 = 1;
pub const MD_STATE_SUCCEEDED: i32 = 2;
pub const MD_STATE_FAILED: i32 = 3;
pub const MD_STATE_CANCELLED: i32 = 4;

// File kinds (frozen; mirrors modes::FileKind).
pub const MD_KIND_TEXT: i32 = 0;
pub const MD_KIND_MARKUP: i32 = 1;
pub const MD_KIND_DATA: i32 = 2;
pub const MD_KIND_DOCUMENT: i32 = 3;
pub const MD_KIND_SPREADSHEET: i32 = 4;
pub const MD_KIND_SLIDES: i32 = 5;
pub const MD_KIND_IMAGE: i32 = 6;
pub const MD_KIND_AUDIO: i32 = 7;
pub const MD_KIND_VIDEO: i32 = 8;
pub const MD_KIND_ARCHIVE: i32 = 9;
pub const MD_KIND_DATABASE: i32 = 10;
pub const MD_KIND_FOLDER: i32 = 11;
pub const MD_KIND_OTHER: i32 = 12;

// Settings categories (frozen; mirrors modes::Category).
pub const MD_CAT_DOCUMENT: i32 = 0;
pub const MD_CAT_IMAGE: i32 = 1;
pub const MD_CAT_AUDIO: i32 = 2;
pub const MD_CAT_ARCHIVE: i32 = 3;
pub const MD_CAT_TEXT: i32 = 4;
pub const MD_CAT_DATA: i32 = 5;

// Engine kinds (mirrors modes::EngineKind).
pub const MD_ENGINE_NONE: i32 = 0;
pub const MD_ENGINE_OCR: i32 = 1;
pub const MD_ENGINE_SPEECH: i32 = 2;
pub const MD_ENGINE_CAPTIONS: i32 = 3;
pub const MD_ENGINE_RICH_TEXT: i32 = 4;
pub const MD_ENGINE_CONTACTS: i32 = 5;
pub const MD_ENGINE_TEXT: i32 = 6;
pub const MD_ENGINE_PDF_TEXT: i32 = 7;
pub const MD_ENGINE_PDF_RENDER: i32 = 8;
pub const MD_ENGINE_OTHER: i32 = 9;

// Job phases (mirrors modes::JobPhase). MD_PHASE_REFLOW is
// host-only/reserved: the core never emits it.
pub const MD_PHASE_QUEUED: i32 = 0;
pub const MD_PHASE_RUNNING: i32 = 1;
pub const MD_PHASE_OCR: i32 = 2;
pub const MD_PHASE_SPEECH: i32 = 3;
pub const MD_PHASE_CAPTIONS: i32 = 4;
pub const MD_PHASE_REFLOW: i32 = 5;
pub const MD_PHASE_DONE: i32 = 6;
pub const MD_PHASE_FAILED: i32 = 7;
pub const MD_PHASE_CANCELLED: i32 = 8;

fn category_code(category: crate::Category) -> i32 {
    use crate::Category;
    match category {
        Category::Document => MD_CAT_DOCUMENT,
        Category::Image => MD_CAT_IMAGE,
        Category::Audio => MD_CAT_AUDIO,
        Category::Archive => MD_CAT_ARCHIVE,
        Category::Text => MD_CAT_TEXT,
        Category::Data => MD_CAT_DATA,
    }
}

fn kind_code(kind: crate::FileKind) -> i32 {
    use crate::FileKind;
    match kind {
        FileKind::Text => MD_KIND_TEXT,
        FileKind::Markup => MD_KIND_MARKUP,
        FileKind::Data => MD_KIND_DATA,
        FileKind::Document => MD_KIND_DOCUMENT,
        FileKind::Spreadsheet => MD_KIND_SPREADSHEET,
        FileKind::Slides => MD_KIND_SLIDES,
        FileKind::Image => MD_KIND_IMAGE,
        FileKind::Audio => MD_KIND_AUDIO,
        FileKind::Video => MD_KIND_VIDEO,
        FileKind::Archive => MD_KIND_ARCHIVE,
        FileKind::Database => MD_KIND_DATABASE,
        FileKind::Folder => MD_KIND_FOLDER,
        FileKind::Other => MD_KIND_OTHER,
    }
}

/// Borrowed UTF-8 string: `ptr` is not NUL-terminated and `len` bytes are
/// valid. Empty is `{NULL, 0}`. May contain embedded NULs.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct MdStr {
    pub ptr: *const c_char,
    pub len: usize,
}

/// Host-owned byte buffer: raw bytes plus length. Returned by the PDF
/// renderer (PNG) and released through the registered `MdHostFree`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct MdBytes {
    pub ptr: *mut u8,
    pub len: usize,
}

/// One event in an [`MdBatch`]. `struct_size` makes the struct
/// append-only. `has_percent` is 1 when `percent` is meaningful.
#[repr(C)]
pub struct MdEvent {
    pub struct_size: u32,
    pub r#type: i32,
    pub has_percent: i32,
    pub percent: f32,
    pub message: MdStr,
    pub text: MdStr,
    pub output: MdStr,
    pub error: MdStr,
    /// 1 when this event belongs in the Activity log.
    pub loggable: i32,
    /// The `MD_PHASE_*` tag at delivery time.
    pub phase: i32,
    /// Milliseconds since the job's previous milestone for an engine
    /// event (saturates at `u32::MAX`); 0 for every other event.
    /// Guarded by `struct_size` for forward compatibility.
    pub duration_ms: u32,
}

/// One coalesced delivery unit. `events` points at `event_count` entries;
/// every string is borrowed for the callback only.
#[repr(C)]
pub struct MdBatch {
    pub struct_size: u32,
    pub abi_version: u32,
    pub job_id: u64,
    pub state: i32,
    pub event_count: u32,
    pub events: *const MdEvent,
    pub output: MdStr,
    /// `MD_PHASE_*` of the job view.
    pub phase: i32,
    /// `MD_ENGINE_*` of the winning engine.
    pub engine_kind: i32,
    /// Human-readable engine name; the host localizes.
    pub engine_label: MdStr,
    /// Latest status detail (progress text).
    pub status_detail: MdStr,
    /// Words in `output`, terminal batches only (else 0).
    pub word_count: u32,
    /// 1 when `state` is terminal.
    pub is_terminal: i32,
}

/// Folder-conversion summary. `summary` and `error` are owned by the
/// caller (free with [`md_str_free`]).
#[repr(C)]
pub struct MdFolderReport {
    pub struct_size: u32,
    pub converted: u32,
    pub failed: u32,
    pub skipped: u32,
    pub summary: MdStr,
    pub error: MdStr,
}

/// Classification of one path. `category` is an `MD_CAT_*` tag, `kind`
/// an `MD_KIND_*` tag; the boolean fields are 0/1.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct MdFileClass {
    pub struct_size: u32,
    pub supported: i32,
    pub category: i32,
    pub kind: i32,
    pub checkpointable: i32,
    pub plain_text: i32,
    pub is_image: i32,
    pub is_video: i32,
    pub is_audio: i32,
    pub is_folder: i32,
}

/// Platform/engine capabilities for Settings UIs. Booleans are 0/1.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct MdCapabilities {
    pub struct_size: u32,
    pub abi_version: u32,
    pub has_ocr: i32,
    pub has_speech: i32,
    pub has_pdf_renderer: i32,
    pub has_media_metadata: i32,
    pub has_ai_reflow: i32,
}

/// ABI probe: sizes/alignments of every public struct. Generated from
/// `size_of`/`align_of` so the C header's static asserts and this report
/// can never drift from the Rust layout.
#[repr(C)]
pub struct MdLayout {
    pub struct_size: u32,
    pub abi_version: u32,
    pub str_size: u32,
    pub str_align: u32,
    pub event_size: u32,
    pub event_align: u32,
    pub batch_size: u32,
    pub batch_align: u32,
    pub folder_report_size: u32,
    pub folder_report_align: u32,
}

/// Host event callback. Runs on the core's single dispatcher thread,
/// one batch at a time, never under a core lock. `batch` is valid only
/// for the duration of the call; the callback must not re-enter the core.
pub type MdEventCallback = extern "C" fn(ctx: *mut c_void, batch: *const MdBatch);

/// Folder-scan visitor: called once per file on the caller's thread,
/// with a path relative to the scanned root. `relative_path` and
/// `class` are borrowed for the call only.
pub type MdFileClassVisitor =
    extern "C" fn(ctx: *mut c_void, relative_path: MdStr, class: *const MdFileClass);

fn empty_str() -> MdStr {
    MdStr {
        ptr: std::ptr::null(),
        len: 0,
    }
}

fn borrowed_str(text: &str) -> MdStr {
    if text.is_empty() {
        empty_str()
    } else {
        MdStr {
            ptr: text.as_ptr().cast::<c_char>(),
            len: text.len(),
        }
    }
}

fn owned_str(text: String) -> MdStr {
    if text.is_empty() {
        return empty_str();
    }
    let boxed: Box<str> = text.into_boxed_str();
    let len = boxed.len();
    let ptr = Box::into_raw(boxed) as *mut u8;
    MdStr {
        ptr: ptr.cast::<c_char>(),
        len,
    }
}

/// SAFETY: `s` must either be empty or point at `s.len` readable bytes.
unsafe fn md_str_bytes<'a>(s: MdStr) -> Option<&'a [u8]> {
    if s.len == 0 {
        return Some(&[]);
    }
    if s.ptr.is_null() {
        return None;
    }
    Some(std::slice::from_raw_parts(s.ptr as *const u8, s.len))
}

/// Borrow an ABI string as UTF-8 for the duration of `f`.
fn with_str<T>(s: MdStr, f: impl FnOnce(&str) -> T) -> Option<T> {
    let bytes = unsafe { md_str_bytes(s) }?;
    let text = std::str::from_utf8(bytes).ok()?;
    Some(f(text))
}

fn input_string(s: MdStr) -> Option<String> {
    with_str(s, str::to_owned)
}

fn write_out(out: *mut MdStr, value: MdStr) {
    if !out.is_null() {
        unsafe { *out = value };
    }
}

fn fail(err: *mut MdStr, code: i32, message: &str) -> i32 {
    write_out(err, owned_str(message.to_string()));
    code
}

#[no_mangle]
pub extern "C" fn md_abi_version() -> u32 {
    MD_ABI_VERSION
}

/// Library version as an owned string (free with [`md_str_free`]).
#[no_mangle]
pub extern "C" fn md_version() -> MdStr {
    owned_str(crate::version().to_string())
}

/// Newline-separated extensions the router accepts, as an owned string
/// (free with [`md_str_free`]). Pickers derive their filter/UTType lists
/// from it instead of duplicating the core's table.
#[no_mangle]
pub extern "C" fn md_supported_extensions() -> MdStr {
    owned_str(crate::supported_extensions())
}

/// Free a string returned by the ABI. Reconstructs the original
/// `Box<str>` from pointer + length (the length is sufficient; no NUL
/// terminator is involved). `{NULL, 0}` is a no-op.
#[no_mangle]
pub extern "C" fn md_str_free(s: MdStr) {
    unsafe { free_owned(s) }
}

unsafe fn free_owned(s: MdStr) {
    if s.ptr.is_null() {
        return;
    }
    let slice = std::ptr::slice_from_raw_parts_mut(s.ptr as *mut u8, s.len);
    drop(Box::from_raw(slice as *mut str));
}

/// Fill the caller's ABI probe. Honors forward-compatible growth: the caller
/// sets `struct_size` to the storage it knows (0 means "a full
/// `MdLayout`") and only that many bytes are written.
// C ABI: the caller guarantees raw-pointer validity, so these entry
// points stay safe `extern "C"` functions for C/Swift/Rust callers.
#[allow(clippy::not_unsafe_ptr_arg_deref)]
#[no_mangle]
pub extern "C" fn md_layout(out: *mut MdLayout) -> i32 {
    if out.is_null() {
        return MD_ERR_INVALID_ARGUMENT;
    }
    let layout = MdLayout {
        struct_size: std::mem::size_of::<MdLayout>() as u32,
        abi_version: MD_ABI_VERSION,
        str_size: std::mem::size_of::<MdStr>() as u32,
        str_align: std::mem::align_of::<MdStr>() as u32,
        event_size: std::mem::size_of::<MdEvent>() as u32,
        event_align: std::mem::align_of::<MdEvent>() as u32,
        batch_size: std::mem::size_of::<MdBatch>() as u32,
        batch_align: std::mem::align_of::<MdBatch>() as u32,
        folder_report_size: std::mem::size_of::<MdFolderReport>() as u32,
        folder_report_align: std::mem::align_of::<MdFolderReport>() as u32,
    };
    unsafe { write_layout(out, &layout) };
    MD_OK
}

/// SAFETY: `out` points at a writable `MdLayout` (or at least at the
/// `struct_size` prefix the caller advertised).
unsafe fn write_layout(out: *mut MdLayout, layout: &MdLayout) {
    let full = std::mem::size_of::<MdLayout>();
    let requested = (*out).struct_size as usize;
    let written = if requested == 0 {
        full
    } else {
        requested.min(full)
    };
    std::ptr::copy_nonoverlapping(
        layout as *const MdLayout as *const u8,
        out as *mut u8,
        written,
    );
}

// ---- Jobs ----

/// Start a conversion; returns the job id, or 0 on invalid input.
#[no_mangle]
pub extern "C" fn md_start_conversion(path: MdStr) -> u64 {
    match input_string(path) {
        Some(path) if !path.is_empty() => crate::start_conversion(PathBuf::from(path)),
        _ => 0,
    }
}

/// Start a folder conversion; returns the job id, or 0 on invalid input.
#[no_mangle]
pub extern "C" fn md_start_folder_conversion(input: MdStr, output: MdStr) -> u64 {
    match (input_string(input), input_string(output)) {
        (Some(input), Some(output)) if !input.is_empty() && !output.is_empty() => {
            crate::start_folder_conversion(PathBuf::from(input), PathBuf::from(output))
        }
        _ => 0,
    }
}

fn job_result(changed: bool) -> i32 {
    if changed {
        MD_OK
    } else {
        MD_ERR_UNKNOWN_JOB
    }
}

#[no_mangle]
pub extern "C" fn md_cancel_conversion(job_id: u64) -> i32 {
    job_result(crate::cancel_conversion(job_id))
}

#[no_mangle]
pub extern "C" fn md_pause_conversion(job_id: u64) -> i32 {
    job_result(crate::pause_conversion(job_id))
}

#[no_mangle]
pub extern "C" fn md_resume_conversion(job_id: u64) -> i32 {
    job_result(crate::resume_conversion(job_id))
}

#[no_mangle]
pub extern "C" fn md_forget_conversion(job_id: u64) -> i32 {
    job_result(crate::forget_conversion(job_id))
}

// ---- Event delivery ----

fn state_code(state: JobState) -> i32 {
    match state {
        JobState::Queued => MD_STATE_QUEUED,
        JobState::Running => MD_STATE_RUNNING,
        JobState::Succeeded => MD_STATE_SUCCEEDED,
        JobState::Failed => MD_STATE_FAILED,
        JobState::Cancelled => MD_STATE_CANCELLED,
    }
}

/// The one place the core decides whether an event belongs in the
/// Activity log: milestones (engine/terminal events) and percent-bearing
/// progress yes; volatile transcription partials and text deltas no.
/// Frontends only apply their display cap.
fn is_loggable(event: &JobEvent, phase: JobPhase) -> bool {
    match event {
        JobEvent::OutputDelta { .. } => false,
        JobEvent::Progress { percent, .. } => {
            percent.is_some() || !matches!(phase, JobPhase::Speech | JobPhase::Captions)
        }
        JobEvent::Engine { .. } | JobEvent::Completed | JobEvent::Failed { .. } => true,
        JobEvent::Cancelled => true,
    }
}

fn event_to_c(event: &JobEvent, view: &JobView) -> MdEvent {
    let mut out = MdEvent {
        struct_size: std::mem::size_of::<MdEvent>() as u32,
        r#type: MD_EVENT_PROGRESS,
        has_percent: 0,
        percent: 0.0,
        message: empty_str(),
        text: empty_str(),
        output: empty_str(),
        error: empty_str(),
        loggable: i32::from(is_loggable(event, view.phase)),
        phase: view.phase.code(),
        duration_ms: 0,
    };
    match event {
        JobEvent::Progress { percent, message } => {
            out.r#type = MD_EVENT_PROGRESS;
            out.message = borrowed_str(message);
            if let Some(percent) = percent {
                out.has_percent = 1;
                out.percent = *percent;
            }
        }
        JobEvent::Engine {
            label, duration_ms, ..
        } => {
            // Structured fields ride on MdBatch; the event itself keeps a
            // human-readable milestone message for simple loggers.
            out.r#type = MD_EVENT_PROGRESS;
            out.message = borrowed_str(label);
            out.duration_ms = *duration_ms;
        }
        JobEvent::OutputDelta { text } => {
            out.r#type = MD_EVENT_OUTPUT_DELTA;
            out.text = borrowed_str(text);
        }
        JobEvent::Completed => out.r#type = MD_EVENT_COMPLETED,
        JobEvent::Failed { error } => {
            out.r#type = MD_EVENT_FAILED;
            out.error = borrowed_str(error);
        }
        JobEvent::Cancelled => out.r#type = MD_EVENT_CANCELLED,
    }
    out
}

/// Borrow a byte buffer as an ABI string (empty stays `{NULL, 0}`).
fn borrowed_bytes(bytes: &[u8]) -> MdStr {
    if bytes.is_empty() {
        empty_str()
    } else {
        MdStr {
            ptr: bytes.as_ptr().cast::<c_char>(),
            len: bytes.len(),
        }
    }
}

/// Map an owned [`EventBatch`] onto the C structs and call the host.
/// Everything the host sees borrows from `batch`, which lives until the
/// callback returns; no core lock is held here (the dispatcher owns
/// delivery).
fn deliver_batch(cb: MdEventCallback, ctx: *mut c_void, batch: &EventBatch) {
    let events: Vec<MdEvent> = batch
        .events
        .iter()
        .map(|event| event_to_c(event, &batch.view))
        .collect();
    let c_batch = MdBatch {
        struct_size: std::mem::size_of::<MdBatch>() as u32,
        abi_version: MD_ABI_VERSION,
        job_id: batch.job_id,
        state: state_code(batch.state),
        event_count: u32::try_from(events.len()).unwrap_or(u32::MAX),
        events: if events.is_empty() {
            std::ptr::null()
        } else {
            events.as_ptr()
        },
        output: batch
            .output
            .as_deref()
            .map(borrowed_str)
            .unwrap_or_else(empty_str),
        phase: batch.view.phase.code(),
        engine_kind: batch.view.engine_kind.code(),
        // These point into EventBatch's own Vec<u8> copies, not into the
        // JobInner view mutex: valid for the whole callback.
        engine_label: borrowed_bytes(&batch.engine_label),
        status_detail: borrowed_bytes(&batch.status_detail),
        word_count: batch.word_count,
        is_terminal: i32::from(matches!(
            batch.state,
            JobState::Succeeded | JobState::Failed | JobState::Cancelled
        )),
    };
    cb(ctx, &c_batch);
    // `events` and `batch` stay alive until here, so every MdStr the
    // callback could read is still valid for the whole call.
}

/// Install the push callback (replacing any previous one). The callback
/// receives typed batches for every job; it must not re-enter the core.
#[no_mangle]
pub extern "C" fn md_set_event_callback(cb: Option<MdEventCallback>, ctx: *mut c_void) -> i32 {
    let Some(cb) = cb else {
        return MD_ERR_INVALID_ARGUMENT;
    };
    // The context is opaque host data: carry it as an integer and never
    // dereference it in core (same rule as host engines).
    let ctx = ctx as usize;
    crate::set_event_sink(Box::new(move |batch: EventBatch| {
        deliver_batch(cb, ctx as *mut c_void, &batch);
    }));
    MD_OK
}

/// Remove the push callback and wait until no callback is running.
#[no_mangle]
pub extern "C" fn md_clear_event_callback() -> i32 {
    crate::clear_event_sink();
    MD_OK
}

// ---- Settings ----

#[no_mangle]
pub extern "C" fn md_set_speech_engine(mode: MdStr) -> i32 {
    match with_str(mode, crate::set_speech_engine) {
        Some(true) => MD_OK,
        _ => MD_ERR_INVALID_ARGUMENT,
    }
}

#[no_mangle]
pub extern "C" fn md_set_ocr_engine(mode: MdStr) -> i32 {
    match with_str(mode, crate::set_ocr_engine) {
        Some(true) => MD_OK,
        _ => MD_ERR_INVALID_ARGUMENT,
    }
}

#[no_mangle]
pub extern "C" fn md_set_parser_engine(kind: MdStr, mode: MdStr) -> i32 {
    match (input_string(kind), input_string(mode)) {
        (Some(kind), Some(mode)) if crate::set_parser_engine(&kind, &mode) => MD_OK,
        _ => MD_ERR_INVALID_ARGUMENT,
    }
}

#[no_mangle]
pub extern "C" fn md_set_category_enabled(category: MdStr, enabled: i32) -> i32 {
    match with_str(category, |category| {
        crate::set_category_enabled(category, enabled != 0)
    }) {
        Some(true) => MD_OK,
        _ => MD_ERR_INVALID_ARGUMENT,
    }
}

#[no_mangle]
pub extern "C" fn md_set_format_enrichment(format: MdStr, enabled: i32) -> i32 {
    match with_str(format, |format| {
        crate::set_format_enrichment(format, enabled != 0)
    }) {
        Some(true) => MD_OK,
        _ => MD_ERR_INVALID_ARGUMENT,
    }
}

/// Whether the router accepts this path (extension or magic bytes).
#[no_mangle]
pub extern "C" fn md_is_supported(path: MdStr) -> i32 {
    match with_str(path, |path| {
        !path.is_empty() && crate::convert::is_supported(Path::new(path))
    }) {
        Some(true) => 1,
        _ => 0,
    }
}

fn flag(value: bool) -> i32 {
    if value {
        1
    } else {
        0
    }
}

fn file_class_to_c(class: &crate::FileClass) -> MdFileClass {
    MdFileClass {
        struct_size: std::mem::size_of::<MdFileClass>() as u32,
        supported: flag(class.supported),
        category: category_code(class.category),
        kind: kind_code(class.kind),
        checkpointable: flag(class.checkpointable),
        plain_text: flag(class.plain_text),
        is_image: flag(class.is_image),
        is_video: flag(class.is_video),
        is_audio: flag(class.is_audio),
        is_folder: flag(class.is_folder),
    }
}

/// Classify a path into the frozen kind/category tags plus the
/// preview/pause flags. `out.struct_size` is honored append-only
/// (0 means "a full MdFileClass").
#[allow(clippy::not_unsafe_ptr_arg_deref)]
#[no_mangle]
pub extern "C" fn md_classify(path: MdStr, out: *mut MdFileClass) -> i32 {
    if out.is_null() {
        return MD_ERR_INVALID_ARGUMENT;
    }
    let Some(path) = input_string(path) else {
        return MD_ERR_INVALID_ARGUMENT;
    };
    if path.is_empty() {
        return MD_ERR_INVALID_ARGUMENT;
    }
    let class = crate::classify_path(Path::new(&path));
    let value = file_class_to_c(&class);
    unsafe { write_file_class(out, &value) };
    MD_OK
}

/// SAFETY: `out` points at a writable MdFileClass (or at least at the
/// `struct_size` prefix the caller advertised).
unsafe fn write_file_class(out: *mut MdFileClass, value: &MdFileClass) {
    let full = std::mem::size_of::<MdFileClass>();
    let requested = (*out).struct_size as usize;
    let written = if requested == 0 {
        full
    } else {
        requested.min(full)
    };
    std::ptr::copy_nonoverlapping(
        value as *const MdFileClass as *const u8,
        out as *mut u8,
        written,
    );
}

/// Report OCR/speech/PDF/media/AI availability from the registered
/// host engines plus compile-time platform support.
#[allow(clippy::not_unsafe_ptr_arg_deref)]
#[no_mangle]
pub extern "C" fn md_capabilities(out: *mut MdCapabilities) -> i32 {
    if out.is_null() {
        return MD_ERR_INVALID_ARGUMENT;
    }
    let caps = crate::engines::capabilities();
    let value = MdCapabilities {
        struct_size: std::mem::size_of::<MdCapabilities>() as u32,
        abi_version: MD_ABI_VERSION,
        has_ocr: flag(caps.has_ocr),
        has_speech: flag(caps.has_speech),
        has_pdf_renderer: flag(caps.has_pdf_renderer),
        has_media_metadata: flag(caps.has_media_metadata),
        has_ai_reflow: flag(caps.has_ai_reflow),
    };
    unsafe { write_capabilities(out, &value) };
    MD_OK
}

/// SAFETY: `out` points at a writable MdCapabilities (or at least at
/// the `struct_size` prefix the caller advertised).
unsafe fn write_capabilities(out: *mut MdCapabilities, value: &MdCapabilities) {
    let full = std::mem::size_of::<MdCapabilities>();
    let requested = (*out).struct_size as usize;
    let written = if requested == 0 {
        full
    } else {
        requested.min(full)
    };
    std::ptr::copy_nonoverlapping(
        value as *const MdCapabilities as *const u8,
        out as *mut u8,
        written,
    );
}

/// Walk a folder and report every file (hidden entries skipped,
/// symlink cycles broken) through `visit`. The visitor runs on the
/// caller's thread; it must not recursively scan the same tree.
#[no_mangle]
pub extern "C" fn md_scan_folder(
    path: MdStr,
    visit: Option<MdFileClassVisitor>,
    ctx: *mut c_void,
) -> i32 {
    let Some(visit) = visit else {
        return MD_ERR_INVALID_ARGUMENT;
    };
    let Some(path) = input_string(path) else {
        return MD_ERR_INVALID_ARGUMENT;
    };
    if path.is_empty() {
        return MD_ERR_INVALID_ARGUMENT;
    }
    let result = crate::scan_folder(Path::new(&path), &mut |relative, class| {
        let relative = relative.to_string_lossy();
        let c_class = file_class_to_c(class);
        visit(ctx, borrowed_str(relative.as_ref()), &c_class);
    });
    match result {
        Ok(_) => MD_OK,
        Err(_) => MD_ERR_INVALID_ARGUMENT,
    }
}

// ---- Synchronous conversions ----

#[no_mangle]
pub extern "C" fn md_convert_sync(path: MdStr, out: *mut MdStr, err: *mut MdStr) -> i32 {
    if out.is_null() {
        return fail(err, MD_ERR_INVALID_ARGUMENT, "null output");
    }
    write_out(out, empty_str());
    write_out(err, empty_str());
    let Some(path) = input_string(path) else {
        return fail(err, MD_ERR_INVALID_ARGUMENT, "invalid UTF-8 path");
    };
    if path.is_empty() {
        return fail(err, MD_ERR_INVALID_ARGUMENT, "empty path");
    }
    let cancel = AtomicBool::new(false);
    let mut sink = |_event: JobEvent| {};
    match crate::convert_sync(Path::new(&path), &cancel, &mut sink) {
        Ok(markdown) => {
            write_out(out, owned_str(markdown));
            MD_OK
        }
        Err(error) => fail(err, MD_ERR_CONVERSION, &error),
    }
}

#[allow(clippy::not_unsafe_ptr_arg_deref)]
#[no_mangle]
pub extern "C" fn md_convert_bytes(
    name: MdStr,
    data: *const u8,
    len: usize,
    out: *mut MdStr,
    err: *mut MdStr,
) -> i32 {
    if out.is_null() {
        return fail(err, MD_ERR_INVALID_ARGUMENT, "null output");
    }
    write_out(out, empty_str());
    write_out(err, empty_str());
    if data.is_null() || len == 0 {
        return fail(err, MD_ERR_INVALID_ARGUMENT, "null/empty input");
    }
    let Some(name) = input_string(name) else {
        return fail(err, MD_ERR_INVALID_ARGUMENT, "invalid UTF-8 name");
    };
    let bytes = unsafe { bytes_from_raw(data, len) };
    let cancel = AtomicBool::new(false);
    let mut sink = |_event: JobEvent| {};
    match crate::convert_bytes(&name, bytes, &cancel, &mut sink) {
        Ok(markdown) => {
            write_out(out, owned_str(markdown));
            MD_OK
        }
        Err(error) => fail(err, MD_ERR_CONVERSION, &error),
    }
}

/// SAFETY: `data` points at `len` readable bytes.
unsafe fn bytes_from_raw<'a>(data: *const u8, len: usize) -> &'a [u8] {
    std::slice::from_raw_parts(data, len)
}

/// Reflow Markdown: `out` receives the transformed text.
#[no_mangle]
pub extern "C" fn md_reflow(text: MdStr, out: *mut MdStr) -> i32 {
    if out.is_null() {
        return MD_ERR_INVALID_ARGUMENT;
    }
    write_out(out, empty_str());
    match with_str(text, crate::convert::reflow::reflow_markdown) {
        Some(markdown) => {
            write_out(out, owned_str(markdown));
            MD_OK
        }
        None => MD_ERR_INVALID_ARGUMENT,
    }
}

#[allow(clippy::not_unsafe_ptr_arg_deref)]
#[no_mangle]
pub extern "C" fn md_convert_folder_sync(
    input: MdStr,
    output: MdStr,
    report: *mut MdFolderReport,
) -> i32 {
    if report.is_null() {
        return MD_ERR_INVALID_ARGUMENT;
    }
    // Zero the owned fields first: every early return leaves a valid,
    // freeable report behind.
    unsafe { init_folder_report(report) };
    let (Some(input), Some(output)) = (input_string(input), input_string(output)) else {
        unsafe { set_folder_error(report, "invalid UTF-8 path".to_string()) };
        return MD_ERR_INVALID_ARGUMENT;
    };
    if input.is_empty() || output.is_empty() {
        unsafe { set_folder_error(report, "empty path".to_string()) };
        return MD_ERR_INVALID_ARGUMENT;
    }
    match crate::convert_folder_sync(Path::new(&input), Path::new(&output)) {
        Ok(folder) => {
            unsafe { fill_folder_report(report, &folder) };
            MD_OK
        }
        Err(error) => {
            unsafe { set_folder_error(report, error) };
            MD_ERR_CONVERSION
        }
    }
}

/// SAFETY: `report` points at a writable `MdFolderReport`.
unsafe fn init_folder_report(report: *mut MdFolderReport) {
    (*report).struct_size = std::mem::size_of::<MdFolderReport>() as u32;
    (*report).converted = 0;
    (*report).failed = 0;
    (*report).skipped = 0;
    (*report).summary = empty_str();
    (*report).error = empty_str();
}

/// SAFETY: `report` points at a writable `MdFolderReport` initialized
/// by `init_folder_report`.
unsafe fn set_folder_error(report: *mut MdFolderReport, error: String) {
    (*report).error = owned_str(error);
}

/// SAFETY: `report` points at a writable `MdFolderReport` initialized
/// by `init_folder_report`.
unsafe fn fill_folder_report(report: *mut MdFolderReport, folder: &crate::FolderReport) {
    (*report).converted = u32::try_from(folder.converted.len()).unwrap_or(u32::MAX);
    (*report).failed = u32::try_from(folder.failed.len()).unwrap_or(u32::MAX);
    (*report).skipped = u32::try_from(folder.skipped).unwrap_or(u32::MAX);
    (*report).summary = owned_str(folder.summary());
}

// ---- Host engine registration (typed callbacks) ----

#[no_mangle]
pub extern "C" fn md_register_transcriber(
    cb: Option<crate::engines::TranscribeCallback>,
    free: Option<crate::engines::HostFree>,
    ctx: *mut c_void,
) -> i32 {
    match (cb, free) {
        (Some(cb), Some(free)) => {
            crate::engines::register_transcriber(cb, free, ctx);
            MD_OK
        }
        _ => MD_ERR_INVALID_ARGUMENT,
    }
}

#[no_mangle]
pub extern "C" fn md_register_ocr(
    cb: Option<crate::engines::OcrCallback>,
    free: Option<crate::engines::HostFree>,
    ctx: *mut c_void,
) -> i32 {
    match (cb, free) {
        (Some(cb), Some(free)) => {
            crate::engines::register_ocr(cb, free, ctx);
            MD_OK
        }
        _ => MD_ERR_INVALID_ARGUMENT,
    }
}

#[no_mangle]
pub extern "C" fn md_register_pdf_renderer(
    cb: Option<crate::engines::PdfRenderCallback>,
    free: Option<crate::engines::HostFree>,
    ctx: *mut c_void,
) -> i32 {
    match (cb, free) {
        (Some(cb), Some(free)) => {
            crate::engines::register_pdf_renderer(cb, free, ctx);
            MD_OK
        }
        _ => MD_ERR_INVALID_ARGUMENT,
    }
}

#[no_mangle]
pub extern "C" fn md_register_media_metadata(
    cb: Option<crate::engines::MediaMetadataCallback>,
    free: Option<crate::engines::HostFree>,
    ctx: *mut c_void,
) -> i32 {
    match (cb, free) {
        (Some(cb), Some(free)) => {
            crate::engines::register_media_metadata(cb, free, ctx);
            MD_OK
        }
        _ => MD_ERR_INVALID_ARGUMENT,
    }
}

#[no_mangle]
pub extern "C" fn md_unregister_ocr() -> i32 {
    crate::engines::clear_ocr();
    MD_OK
}

#[no_mangle]
pub extern "C" fn md_unregister_transcriber() -> i32 {
    crate::engines::clear_transcriber();
    MD_OK
}

#[no_mangle]
pub extern "C" fn md_unregister_pdf_renderer() -> i32 {
    crate::engines::clear_pdf_renderer();
    MD_OK
}

#[no_mangle]
pub extern "C" fn md_unregister_media_metadata() -> i32 {
    crate::engines::clear_media_metadata();
    MD_OK
}
