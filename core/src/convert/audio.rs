//! Audio → Markdown via system speech engines only.
//!
//! Deliberately no bundled/downloaded whisper model: on Apple the
//! SpeechAnalyzer shim runs first (falling back to SFSpeechRecognizer
//! from Rust via objc2), Android frontends register ML Kit GenAI Speech
//! as a host engine, and Windows uses the SAPI 5 recognizer
//! (unpackaged, no model download). Linux has no system
//! file-transcription API, so audio there reports unsupported instead
//! of downloading models.

use std::path::Path;
use std::sync::atomic::AtomicBool;

use super::EventSink;

pub fn transcribe_audio(
    path: &Path,
    cancel: &AtomicBool,
    on_event: EventSink,
) -> Result<String, String> {
    // Media metadata streams FIRST (before any segment deltas) so
    // the streamed preview and final text join identically.
    let prefix = media_metadata_prefix(path, on_event);
    // Host-registered engine first (Android ML Kit; GUI can override).
    if let Some(result) = crate::engines::host_transcribe(path, cancel, on_event) {
        // host_transcribe emits the Speech engine milestone itself,
        // before the host streams its first partial.
        return result.map(|t| format!("{prefix}{t}"));
    }
    // Rust-side native engines on Apple (shared by GUI + CLI):
    // statically linked SpeechAnalyzer shim first (unless classic
    // is selected), then the SFSpeechRecognizer fallback.
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        if crate::speech_engine_mode() != crate::modes::SpeechEngineMode::Classic {
            on_event(crate::JobEvent::Engine {
                kind: crate::modes::EngineKind::Speech,
                label: "Apple SpeechAnalyzer".to_string(),
                duration_ms: 0,
            });
            if let Some(result) = transcribe_via_shim(path, cancel, on_event) {
                return result.map(|t| format!("{prefix}{t}"));
            }
            // Shim declined before any segment. Only fall through
            // to the classic engine when it can actually run here:
            // SFSpeechRecognizer needs per-process authorization
            // and cannot prompt from a terminal-owned process, so
            // falling through would mask the real (analyzer) reason
            // — e.g. model assets still downloading — behind a
            // misleading permission error.
            if !super::native_apple::speech_authorized() {
                let reason = shim_last_error().unwrap_or_else(|| "unavailable".to_string());
                return Err(format!(
                    "SpeechAnalyzer unavailable ({reason}), and classic speech isn't authorized here. Grant Speech Recognition in System Settings, or retry if the model is still downloading."
                ));
            }
        }
        on_event(crate::JobEvent::Engine {
            kind: crate::modes::EngineKind::Speech,
            label: "Apple SFSpeechRecognizer".to_string(),
            duration_ms: 0,
        });
        super::native_apple::transcribe(path, cancel, on_event).map(|t| format!("{prefix}{t}"))
    }
    #[cfg(target_os = "windows")]
    {
        on_event(crate::JobEvent::Engine {
            kind: crate::modes::EngineKind::Speech,
            label: "Windows SAPI (speech)".to_string(),
            duration_ms: 0,
        });
        super::native_windows::transcribe(path, cancel, on_event).map(|t| format!("{prefix}{t}"))
    }
    #[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "windows")))]
    Err(format!(
        "No native speech-to-text engine for audio files on this platform ({}). \
         Apple (Speech), Android (ML Kit) and Windows (SAPI) transcribe on-device; \
         Linux has no file-based native STT API, so audio is skipped there by design.",
        path.display()
    ))
}

/// Video → transcript: on Apple, prefer embedded captions, else extract
/// the audio track and transcribe it. Elsewhere a registered host engine
/// or the Windows SAPI path handles it; platforms without a file-based
/// STT report unsupported instead of downloading whisper models.
pub fn transcribe_video(
    path: &Path,
    cancel: &AtomicBool,
    on_event: EventSink,
) -> Result<String, String> {
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        // Embedded captions first (legible track): exact text, no
        // transcription cost, when the video engine switch allows.
        if crate::video_captions_first() {
            if let Some(captions) = super::native_parsers::extract_captions(path) {
                on_event(crate::JobEvent::Engine {
                    kind: crate::modes::EngineKind::Captions,
                    label: "Apple AVFoundation (embedded track)".to_string(),
                    duration_ms: 0,
                });
                let prefix = media_metadata_prefix(path, on_event);
                let full = format!("{prefix}{captions}");
                on_event(crate::JobEvent::OutputDelta { text: full.clone() });
                return Ok(full);
            }
        }
        let extracted = super::native_apple::extract_audio_to_m4a(path, cancel)?;
        // Guard: the extracted track is removed even if transcription
        // panics or is cancelled, not only on the normal return path.
        let _track_guard = super::TempPath::from_file(extracted.clone());
        transcribe_audio(&extracted, cancel, on_event)
    }
    #[cfg(not(any(target_os = "macos", target_os = "ios")))]
    {
        // A registered host engine may supply video text directly:
        // caption-track extraction (e.g. a GStreamer-backed Linux
        // frontend) or file speech recognition (Android ML Kit).
        // The host decides; its error replaces the generic one.
        let prefix = media_metadata_prefix(path, on_event);
        if let Some(result) = crate::engines::host_transcribe(path, cancel, on_event) {
            return result.map(|t| format!("{prefix}{t}"));
        }
        // Windows: MediaTranscoder extracts the audio track into the PCM
        // WAV SAPI consumes, so video files transcribe like audio ones.
        #[cfg(target_os = "windows")]
        {
            on_event(crate::JobEvent::Engine {
                kind: crate::modes::EngineKind::Speech,
                label: "Windows SAPI (speech)".to_string(),
                duration_ms: 0,
            });
            super::native_windows::transcribe(path, cancel, on_event)
                .map(|t| format!("{prefix}{t}"))
        }
        #[cfg(not(target_os = "windows"))]
        {
            Err(format!(
                "Video transcription needs a system media/speech engine for files (Apple here, Android via ML Kit host engine); unsupported for {} on this platform by design.",
                path.display()
            ))
        }
    }
}

/// SpeechAnalyzer via the statically linked Swift shim.
/// Streams final segments as OutputDelta and volatile results as
/// Progress, mirroring the host-engine contract. None = shim
/// unavailable/failed before any segment (caller falls back).
#[cfg(any(target_os = "macos", target_os = "ios"))]
fn transcribe_via_shim(
    path: &Path,
    cancel: &AtomicBool,
    on_event: EventSink,
) -> Option<Result<String, String>> {
    use std::ffi::{CStr, CString};
    use std::os::raw::{c_char, c_int, c_void};

    extern "C" {
        fn md_speech_transcribe(
            path: *const c_char,
            segment: unsafe extern "C" fn(*const c_char, c_int, *mut c_void),
            ctx: *mut c_void,
        ) -> *mut c_char;
        fn md_speech_cancel();
        fn md_ocr_document_free(ptr: *mut c_char);
    }

    struct Ctx<'a> {
        on_event: &'a mut (dyn FnMut(crate::JobEvent) + Send),
        accumulated: String,
        last_volatile: std::time::Instant,
    }

    unsafe extern "C" fn trampoline(text: *const c_char, is_final: c_int, ctx: *mut c_void) {
        if text.is_null() || ctx.is_null() {
            return;
        }
        let s = CStr::from_ptr(text).to_string_lossy().into_owned();
        let ctx = &mut *(ctx as *mut Ctx<'_>);
        if is_final != 0 {
            ctx.accumulated.push_str(&s);
            ctx.accumulated.push('\n');
            // Match the host-engine contract: each final segment
            // streams with its trailing newline, so the streamed
            // preview and the final text join identically.
            (ctx.on_event)(crate::JobEvent::OutputDelta {
                text: format!("{s}\n"),
            });
        } else if ctx.last_volatile.elapsed() >= std::time::Duration::from_millis(200) {
            ctx.last_volatile = std::time::Instant::now();
            (ctx.on_event)(crate::JobEvent::Progress {
                percent: None,
                message: format!("Transcribing: {s}"),
            });
        }
    }

    let c_path = CString::new(path.to_string_lossy().as_bytes()).ok()?;
    let mut ctx = Ctx {
        on_event,
        accumulated: String::new(),
        last_volatile: std::time::Instant::now() - std::time::Duration::from_secs(1),
    };
    // Watchdog: the shim call blocks until transcription ends, so
    // poll the core cancel flag from a side thread and ask the
    // analyzer to finish now when cancellation lands.
    //
    // Known limitation: if the native engine itself hangs (never
    // returns from md_speech_transcribe), this watcher can only
    // request cancellation; the join below still waits. A timeout
    // watchdog would need the shim to be abandonable, which it is
    // not (process-wide analyzer session), so the hang is documented
    // rather than papered over with a thread that cannot be killed.
    let done = std::sync::Arc::new(AtomicBool::new(false));
    let cancel_addr = cancel as *const AtomicBool as usize;
    let done_addr = std::sync::Arc::as_ptr(&done) as usize;
    let watcher = std::thread::spawn(move || {
        while !unsafe { &*(done_addr as *const AtomicBool) }
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            if unsafe { &*(cancel_addr as *const AtomicBool) }
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                unsafe { md_speech_cancel() };
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    });
    let raw = unsafe {
        md_speech_transcribe(
            c_path.as_ptr(),
            trampoline,
            &mut ctx as *mut Ctx<'_> as *mut c_void,
        )
    };
    done.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = watcher.join();
    if raw.is_null() {
        if ctx.accumulated.trim().is_empty() {
            // Explicit analyzer mode: surface the real error
            // instead of silently falling back to classic.
            if crate::speech_engine_mode() == crate::modes::SpeechEngineMode::Analyzer {
                let reason =
                    shim_last_error().unwrap_or_else(|| "SpeechAnalyzer unavailable".to_string());
                return Some(Err(reason));
            }
            return None;
        }
        return Some(Ok(ctx.accumulated));
    }
    let text = unsafe { CStr::from_ptr(raw) }
        .to_string_lossy()
        .into_owned();
    unsafe { md_ocr_document_free(raw) };
    Some(Ok(text))
}

/// Last SpeechAnalyzer failure reason recorded by the shim
/// (e.g. "Speech model is still downloading — try again shortly").
#[cfg(any(target_os = "macos", target_os = "ios"))]
fn shim_last_error() -> Option<String> {
    use std::ffi::CStr;
    use std::os::raw::c_char;
    extern "C" {
        fn md_speech_last_error() -> *mut c_char;
        fn md_ocr_document_free(ptr: *mut c_char);
    }
    let raw = unsafe { md_speech_last_error() };
    if raw.is_null() {
        return None;
    }
    let text = unsafe { CStr::from_ptr(raw) }
        .to_string_lossy()
        .trim()
        .to_string();
    unsafe { md_ocr_document_free(raw) };
    (!text.is_empty()).then_some(text)
}

/// Common-metadata section, streamed ahead of transcript deltas
/// (Apple AVAsset, Windows Storage properties, or a registered host
/// engine; empty when disabled or none).
fn media_metadata_prefix(path: &Path, on_event: EventSink) -> String {
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        if crate::enrichment_enabled_for("media") {
            if let Some(section) = super::native_parsers::media_metadata(path) {
                let text = format!("{section}\n");
                on_event(crate::JobEvent::OutputDelta { text: text.clone() });
                return text;
            }
        }
    }
    #[cfg(target_os = "windows")]
    {
        if crate::enrichment_enabled_for("media") {
            if let Some(section) = super::native_windows::media_metadata(path) {
                let text = format!("{section}\n");
                on_event(crate::JobEvent::OutputDelta { text: text.clone() });
                return text;
            }
        }
    }
    // Host-registered metadata (e.g. GStreamer discoverer in a Linux
    // frontend): the host returns a ready-made Markdown section.
    if crate::enrichment_enabled_for("media") {
        if let Some(Ok(section)) = crate::engines::host_media_metadata(path) {
            let section = section.trim();
            if !section.is_empty() {
                let text = format!("{section}\n");
                on_event(crate::JobEvent::OutputDelta { text: text.clone() });
                return text;
            }
        }
    }
    let _ = (path, on_event);
    String::new()
}
