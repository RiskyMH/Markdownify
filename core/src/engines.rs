//! Host-provided native engines (OCR / speech-to-text / PDF rasterizing /
//! media metadata).
//!
//! The OSes already ship excellent on-device engines — Vision +
//! SpeechAnalyzer (Apple), Windows.Media.Ocr (Windows), ML Kit
//! (Android) — so frontends register theirs here instead of the app
//! bundling/downloading OCR/STT models. The core calls them
//! synchronously; results stream back through the same job events.
//! Where no host engine is registered and no Rust-side native engine
//! exists for the platform (Linux OCR, Linux speech), the converter
//! reports unsupported instead of downloading models.
//!
//! Wire protocol (typed, no JSON): every callback takes borrowed
//! [`MdStr`] inputs and writes host-allocated `(ptr, len)` outputs into
//! the provided out parameters. The core copies an output and then frees
//! it exactly once through the registered [`HostFree`]. Segment text is
//! borrowed for the call only: non-final (volatile) results become
//! Progress events, final ones become OutputDelta events. PDF renderers
//! are the one exception that returns raw bytes ([`MdBytes`], a PNG);
//! they never run OCR themselves.

use crate::ffi::{MdBytes, MdStr};
use crate::JobEvent;
use std::os::raw::c_void;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

/// Host allocator release for every `(ptr, len)` buffer the core receives
/// from an engine callback. Must free exactly the pointer the host
/// allocated (the length is informational, e.g. for sized allocators).
pub type HostFree = unsafe extern "C" fn(*mut c_void, usize);

/// Host OCR: (path, ctx, out_text, out_error) -> status.
pub type OcrCallback = unsafe extern "C" fn(MdStr, *mut c_void, *mut MdStr, *mut MdStr) -> i32;
/// Segment sink handed to the host transcriber. `text` is borrowed for
/// the call; `is_final` is nonzero for a final segment.
pub type SegmentCallback = unsafe extern "C" fn(*mut c_void, MdStr, i32);
/// Host transcriber: (path, ctx, segment_cb, seg_ctx, out_text, out_error)
/// -> status.
pub type TranscribeCallback = unsafe extern "C" fn(
    MdStr,
    *mut c_void,
    SegmentCallback,
    *mut c_void,
    *mut MdStr,
    *mut MdStr,
) -> i32;
/// Host PDF-page renderer: (path, page_index, ctx, out_png, out_error) ->
/// status. The host ONLY rasterizes the page (e.g. Android PdfRenderer,
/// PDFKit, Windows.Data.Pdf) and returns raw PNG bytes; OCR, caps and
/// caching stay in the Rust core.
pub type PdfRenderCallback =
    unsafe extern "C" fn(MdStr, i32, *mut c_void, *mut MdBytes, *mut MdStr) -> i32;
/// Host media metadata: (path, ctx, out_text, out_error) -> status whose
/// text is a ready-made Markdown section (the host renders it, like
/// Apple's AVAsset metadata). Used where the platform has no Rust-side
/// metadata reader (e.g. a GStreamer-backed Linux frontend).
pub type MediaMetadataCallback =
    unsafe extern "C" fn(MdStr, *mut c_void, *mut MdStr, *mut MdStr) -> i32;

struct HostOcr {
    cb: OcrCallback,
    free: HostFree,
    ctx: usize,
}
struct HostTranscriber {
    cb: TranscribeCallback,
    free: HostFree,
    ctx: usize,
}
struct HostPdfRenderer {
    cb: PdfRenderCallback,
    free: HostFree,
    ctx: usize,
}
struct HostMediaMetadata {
    cb: MediaMetadataCallback,
    free: HostFree,
    ctx: usize,
}
// SAFETY: registration happens once at startup from the host's main
// thread; callbacks are C function pointers (thread-safe by contract of
// the host implementations, which must be safe to call off-thread).
unsafe impl Send for HostOcr {}
unsafe impl Sync for HostOcr {}
unsafe impl Send for HostTranscriber {}
unsafe impl Sync for HostTranscriber {}
unsafe impl Send for HostPdfRenderer {}
unsafe impl Sync for HostPdfRenderer {}
unsafe impl Send for HostMediaMetadata {}
unsafe impl Sync for HostMediaMetadata {}

static HOST_OCR: OnceLock<Mutex<Option<HostOcr>>> = OnceLock::new();
static HOST_STT: OnceLock<Mutex<Option<HostTranscriber>>> = OnceLock::new();
static HOST_PDF_RENDERER: OnceLock<Mutex<Option<HostPdfRenderer>>> = OnceLock::new();
static HOST_MEDIA_METADATA: OnceLock<Mutex<Option<HostMediaMetadata>>> = OnceLock::new();

fn ocr_slot() -> &'static Mutex<Option<HostOcr>> {
    HOST_OCR.get_or_init(|| Mutex::new(None))
}

fn pdf_renderer_slot() -> &'static Mutex<Option<HostPdfRenderer>> {
    HOST_PDF_RENDERER.get_or_init(|| Mutex::new(None))
}

fn media_metadata_slot() -> &'static Mutex<Option<HostMediaMetadata>> {
    HOST_MEDIA_METADATA.get_or_init(|| Mutex::new(None))
}

/// Whether a host OCR engine is registered. Path-based host engines
/// make temp files necessary; native in-memory engines don't.
pub fn has_ocr() -> bool {
    ocr_slot().lock().unwrap().is_some()
}
fn stt_slot() -> &'static Mutex<Option<HostTranscriber>> {
    HOST_STT.get_or_init(|| Mutex::new(None))
}

pub fn register_ocr(cb: OcrCallback, free: HostFree, ctx: *mut c_void) {
    *ocr_slot().lock().unwrap() = Some(HostOcr {
        cb,
        free,
        ctx: ctx as usize,
    });
}

pub fn clear_ocr() {
    *ocr_slot().lock().unwrap() = None;
}

pub fn clear_transcriber() {
    *stt_slot().lock().unwrap() = None;
}

pub fn register_transcriber(cb: TranscribeCallback, free: HostFree, ctx: *mut c_void) {
    *stt_slot().lock().unwrap() = Some(HostTranscriber {
        cb,
        free,
        ctx: ctx as usize,
    });
}

pub fn register_pdf_renderer(cb: PdfRenderCallback, free: HostFree, ctx: *mut c_void) {
    *pdf_renderer_slot().lock().unwrap() = Some(HostPdfRenderer {
        cb,
        free,
        ctx: ctx as usize,
    });
}

pub fn clear_pdf_renderer() {
    *pdf_renderer_slot().lock().unwrap() = None;
}

pub fn register_media_metadata(cb: MediaMetadataCallback, free: HostFree, ctx: *mut c_void) {
    *media_metadata_slot().lock().unwrap() = Some(HostMediaMetadata {
        cb,
        free,
        ctx: ctx as usize,
    });
}

pub fn clear_media_metadata() {
    *media_metadata_slot().lock().unwrap() = None;
}

/// Whether a host media-metadata engine is registered.
pub fn has_media_metadata() -> bool {
    media_metadata_slot().lock().unwrap().is_some()
}

pub fn has_transcriber() -> bool {
    stt_slot().lock().unwrap().is_some()
}

/// Whether a host PDF-page renderer is registered.
pub fn has_pdf_renderer() -> bool {
    pdf_renderer_slot().lock().unwrap().is_some()
}

/// Platform facts a Settings UI needs, instead of hardcoding them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Capabilities {
    /// An OCR engine can run: a host engine is registered, the platform
    /// has a Rust-side system engine (Apple Vision, Windows.Media.Ocr),
    /// or the system `tesseract` binary is on PATH (the Linux/Android
    /// fallback, detected by a cheap PATH scan).
    pub has_ocr: bool,
    /// Speech-to-text can run: host transcriber or a Rust-side system
    /// engine (Apple Speech, Windows SAPI).
    pub has_speech: bool,
    /// Scanned PDF pages can be rasterized: host renderer or a
    /// Rust-side system renderer (PDFKit shim on Apple, Windows.Data.Pdf).
    pub has_pdf_renderer: bool,
    /// Media metadata can be read: host engine or a Rust-side system
    /// reader (AVFoundation on Apple, Windows media properties).
    pub has_media_metadata: bool,
    /// The Apple Foundation Models reflow shim is compiled in. The
    /// core can only know "shim compiled", not whether the model is
    /// available at runtime; 0 everywhere else.
    pub has_ai_reflow: bool,
}

/// Snapshot the current engine registrations plus compile-time
/// platform support. Cheap, no I/O, safe to call from a Settings UI.
pub fn capabilities() -> Capabilities {
    // Rust-side system engines compiled into this target. Every native
    // engine currently shares the same platform set; split this if one
    // ever becomes available on a different subset.
    let native_engine = cfg!(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "windows"
    ));
    let ai_reflow_shim = cfg!(any(target_os = "macos", target_os = "ios"));
    Capabilities {
        // System Tesseract is the OCR fallback on platforms without a
        // native engine (Linux/Android): report it as available when the
        // binary is actually installed, not just host registrations.
        has_ocr: native_engine || has_ocr() || tesseract_on_path(),
        has_speech: native_engine || has_transcriber(),
        has_pdf_renderer: native_engine || has_pdf_renderer(),
        has_media_metadata: native_engine || has_media_metadata(),
        has_ai_reflow: ai_reflow_shim,
    }
}

/// True when `name` is an existing file in any entry of `path`.
fn binary_in_paths(name: &str, path: &std::ffi::OsStr) -> bool {
    std::env::split_paths(path).any(|dir| dir.join(name).is_file())
}

/// Whether the system Tesseract binary is on PATH (the OCR fallback on
/// platforms without a native engine). A cheap PATH scan - no process
/// is spawned, and a missing binary simply reports OCR unavailable.
fn tesseract_on_path() -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    binary_in_paths("tesseract", &path)
        || (cfg!(windows) && binary_in_paths("tesseract.exe", &path))
}

/// Borrow a Rust string as the ABI's `MdStr` (valid for the call only).
fn borrowed_str(text: &str) -> MdStr {
    if text.is_empty() {
        MdStr {
            ptr: std::ptr::null(),
            len: 0,
        }
    } else {
        MdStr {
            ptr: text.as_ptr().cast(),
            len: text.len(),
        }
    }
}

/// Copy an ABI string into a Rust String (lossy on invalid UTF-8).
fn mdstr_to_string(s: MdStr) -> String {
    if s.ptr.is_null() || s.len == 0 {
        return String::new();
    }
    let bytes = unsafe { std::slice::from_raw_parts(s.ptr as *const u8, s.len) };
    String::from_utf8_lossy(bytes).into_owned()
}

/// Copy a host-allocated string and then release it exactly once. A null
/// pointer (the empty value) is never passed to the host free.
fn take_host_str(s: MdStr, free: HostFree) -> String {
    if s.ptr.is_null() {
        return String::new();
    }
    let text = mdstr_to_string(s);
    unsafe { free(s.ptr as *mut c_void, s.len) };
    text
}

/// Upper bound on a renderer's raw reply before it is copied: a
/// hostile/buggy host must not make the core allocate gigabytes for one
/// page. The page cap in `convert::pdf` is stricter still.
const MAX_RENDER_BYTES: usize = 128 * 1024 * 1024;

/// Copy a host-allocated byte buffer and release it exactly once.
fn take_host_bytes(b: MdBytes, free: HostFree) -> Result<Vec<u8>, String> {
    if b.ptr.is_null() {
        return Ok(Vec::new());
    }
    if b.len > MAX_RENDER_BYTES {
        unsafe { free(b.ptr as *mut c_void, b.len) };
        return Err(format!(
            "PDF renderer reply too large ({} MB)",
            b.len / 1_000_000
        ));
    }
    let bytes = unsafe { std::slice::from_raw_parts(b.ptr, b.len) }.to_vec();
    unsafe { free(b.ptr as *mut c_void, b.len) };
    Ok(bytes)
}

/// Status-0 check without importing the whole ffi constant table.
fn ok(status: i32) -> bool {
    status == 0
}

/// Run host OCR for a file, if registered. `None` = no host engine.
pub fn host_ocr(path: &Path) -> Option<Result<String, String>> {
    // Copy the callback triple out and DROP the lock before invoking:
    // holding it across the call would serialize every host engine
    // run no matter what the core scheduler allows.
    let (cb, free, ctx) = {
        let slot = ocr_slot().lock().unwrap();
        let host = slot.as_ref()?;
        (host.cb, host.free, host.ctx)
    };
    let path = path.to_string_lossy();
    let mut out_text = MdStr {
        ptr: std::ptr::null(),
        len: 0,
    };
    let mut out_error = MdStr {
        ptr: std::ptr::null(),
        len: 0,
    };
    let status = unsafe {
        cb(
            borrowed_str(&path),
            ctx as *mut c_void,
            &mut out_text,
            &mut out_error,
        )
    };
    if ok(status) {
        Some(Ok(take_host_str(out_text, free)))
    } else {
        let error = take_host_str(out_error, free);
        Some(Err(if error.is_empty() {
            "host OCR failed".to_string()
        } else {
            error
        }))
    }
}

/// Ask the host to rasterize one PDF page, if a renderer is registered.
/// `None` = no host renderer. `page_index` is 0-based. The bytes are the
/// rendered page image; OCR happens in the core's OCR path.
pub fn host_pdf_render(path: &Path, page_index: i32) -> Option<Result<Vec<u8>, String>> {
    // Copy the callback triple out and DROP the lock before invoking,
    // mirroring `host_ocr`.
    let (cb, free, ctx) = {
        let slot = pdf_renderer_slot().lock().unwrap();
        let host = slot.as_ref()?;
        (host.cb, host.free, host.ctx)
    };
    let path = path.to_string_lossy();
    let mut out_png = MdBytes {
        ptr: std::ptr::null_mut(),
        len: 0,
    };
    let mut out_error = MdStr {
        ptr: std::ptr::null(),
        len: 0,
    };
    let status = unsafe {
        cb(
            borrowed_str(&path),
            page_index,
            ctx as *mut c_void,
            &mut out_png,
            &mut out_error,
        )
    };
    if ok(status) {
        Some(take_host_bytes(out_png, free))
    } else {
        let error = take_host_str(out_error, free);
        Some(Err(if error.is_empty() {
            "PDF renderer failed".to_string()
        } else {
            error
        }))
    }
}

/// Run host media-metadata extraction for a file, if registered.
/// `None` = no host engine. The returned text is a Markdown section.
pub fn host_media_metadata(path: &Path) -> Option<Result<String, String>> {
    // Copy the callback triple out and DROP the lock before invoking,
    // mirroring `host_ocr`.
    let (cb, free, ctx) = {
        let slot = media_metadata_slot().lock().unwrap();
        let host = slot.as_ref()?;
        (host.cb, host.free, host.ctx)
    };
    let path = path.to_string_lossy();
    let mut out_text = MdStr {
        ptr: std::ptr::null(),
        len: 0,
    };
    let mut out_error = MdStr {
        ptr: std::ptr::null(),
        len: 0,
    };
    let status = unsafe {
        cb(
            borrowed_str(&path),
            ctx as *mut c_void,
            &mut out_text,
            &mut out_error,
        )
    };
    if ok(status) {
        Some(Ok(take_host_str(out_text, free)))
    } else {
        let error = take_host_str(out_error, free);
        Some(Err(if error.is_empty() {
            "host media metadata failed".to_string()
        } else {
            error
        }))
    }
}

struct SegmentCtx<'a> {
    sink: *mut (dyn FnMut(JobEvent) + Send),
    collected: *mut String,
    last_volatile: std::time::Instant,
    _marker: std::marker::PhantomData<&'a ()>,
}
// SAFETY: used only synchronously during the host transcribe call below.
unsafe impl Send for SegmentCtx<'_> {}

extern "C" fn segment_trampoline(ctx: *mut c_void, text: MdStr, is_final: i32) {
    if ctx.is_null() {
        return;
    }
    let seg = unsafe { &mut *(ctx as *mut SegmentCtx<'_>) };
    let text = mdstr_to_string(text);
    if is_final != 0 {
        let sink = unsafe { &mut *seg.sink };
        sink(JobEvent::OutputDelta {
            text: format!("{text}\n"),
        });
        unsafe { &mut *seg.collected }.push_str(&text);
        unsafe { &mut *seg.collected }.push('\n');
    } else if !text.is_empty()
        && seg.last_volatile.elapsed() >= std::time::Duration::from_millis(200)
    {
        // Volatile partials can arrive many times a second; the
        // status line doesn't need every one. Finals stream always.
        seg.last_volatile = std::time::Instant::now();
        let sink = unsafe { &mut *seg.sink };
        sink(JobEvent::Progress {
            percent: None,
            message: format!("Transcribing… {text}"),
        });
    }
}

/// Run host transcription (streaming segments into `on_event`), if
/// registered. `None` = no host engine. Falls back to the segments the
/// host streamed if it returns no final text.
pub fn host_transcribe(
    path: &Path,
    cancel: &std::sync::atomic::AtomicBool,
    on_event: &mut (dyn FnMut(JobEvent) + Send),
) -> Option<Result<String, String>> {
    use std::sync::atomic::Ordering;
    let (cb, free, ctx) = {
        let slot = stt_slot().lock().unwrap();
        let host = slot.as_ref()?;
        (host.cb, host.free, host.ctx)
    };
    // Announce the engine before the host streams its first partial, so
    // the core view (and volatile-progress classification) is already in
    // the speech phase when those partials arrive.
    on_event(JobEvent::Engine {
        kind: crate::modes::EngineKind::Speech,
        label: "host engine".to_string(),
        duration_ms: 0,
    });
    let path = path.to_string_lossy();
    let mut collected = String::new();
    let mut seg_ctx = SegmentCtx {
        // SAFETY: same vtable, lifetime erased; pointer only used
        // synchronously during the host call below.
        sink: unsafe {
            std::mem::transmute::<
                &mut (dyn FnMut(JobEvent) + Send),
                *mut (dyn FnMut(JobEvent) + Send),
            >(on_event)
        },
        collected: &mut collected as *mut String,
        last_volatile: std::time::Instant::now() - std::time::Duration::from_secs(1),
        _marker: std::marker::PhantomData,
    };
    let mut out_text = MdStr {
        ptr: std::ptr::null(),
        len: 0,
    };
    let mut out_error = MdStr {
        ptr: std::ptr::null(),
        len: 0,
    };
    let status = unsafe {
        cb(
            borrowed_str(&path),
            ctx as *mut c_void,
            segment_trampoline,
            &mut seg_ctx as *mut SegmentCtx<'_> as *mut c_void,
            &mut out_text,
            &mut out_error,
        )
    };
    if cancel.load(Ordering::Relaxed) {
        // The host may have allocated either field before we noticed
        // the cancellation; release both exactly once.
        let _ = take_host_str(out_text, free);
        let _ = take_host_str(out_error, free);
        return Some(Err("cancelled".to_string()));
    }
    if ok(status) {
        let text = take_host_str(out_text, free);
        Some(Ok(if text.is_empty() { collected } else { text }))
    } else {
        let error = take_host_str(out_error, free);
        Some(Err(if error.is_empty() {
            "host transcriber failed".to_string()
        } else {
            error
        }))
    }
}
