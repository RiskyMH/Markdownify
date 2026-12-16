//! Apple native engines, called from Rust (one FFI surface for every
//! frontend, and the CLI gets them for free):
//! - OCR: Vision `VNRecognizeTextRequest` (on-device, no download)
//! - Speech: `SFSpeechRecognizer` file transcription, on-device when
//!   supported (system-managed assets; may prompt for authorization
//!   where the host app lacks NSSpeechRecognitionUsageDescription)
//!
//! Compiled only on macOS/iOS targets. SpeechAnalyzer is tried before this
//! module's SFSpeechRecognizer path, through the statically linked shim in
//! `audio.rs`; a frontend-registered host engine runs before both.

#![cfg(any(target_os = "macos", target_os = "ios"))]

use crate::JobEvent;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use objc2::rc::Retained;
use objc2::AnyThread;
use objc2_foundation::{NSArray, NSDictionary, NSString, NSURL};
use objc2_speech::{
    SFSpeechRecognitionRequest, SFSpeechRecognizer, SFSpeechRecognizerAuthorizationStatus,
    SFSpeechURLRecognitionRequest,
};
use objc2_vision::{
    VNImageRequestHandler, VNRecognizeTextRequest, VNRequest, VNRequestTextRecognitionLevel,
};

pub fn ocr(path: &Path) -> Result<String, String> {
    {
        use std::io::Read;
        let mut head = vec![0u8; 65536];
        let n = std::fs::File::open(path)
            .and_then(|mut f| f.read(&mut head))
            .unwrap_or(0);
        super::image::validate_image_bytes(&head[..n])?;
    }
    let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
    let handler = unsafe {
        VNImageRequestHandler::initWithURL_options(
            VNImageRequestHandler::alloc(),
            &url,
            &NSDictionary::new(),
        )
    };
    recognize(&handler)
}

fn recognize(handler: &VNImageRequestHandler) -> Result<String, String> {
    let request = VNRecognizeTextRequest::new();
    request.setRecognitionLevel(VNRequestTextRecognitionLevel::Accurate);
    request.setUsesLanguageCorrection(true);

    let request_super: Retained<VNRequest> = request.clone().into_super().into_super();
    let requests = NSArray::from_retained_slice(&[request_super]);
    handler
        .performRequests_error(&requests)
        .map_err(|e| format!("Vision OCR failed: {e}"))?;

    let mut lines: Vec<String> = Vec::new();
    if let Some(results) = request.results() {
        for observation in results.iter() {
            if let Some(candidate) = observation.topCandidates(1).firstObject() {
                let line = candidate.string().to_string();
                if !line.trim().is_empty() {
                    lines.push(line);
                }
            }
        }
    }
    if lines.is_empty() {
        return Err("Vision found no text in image".to_string());
    }
    Ok(lines.join("\n") + "\n")
}

enum SpeechMsg {
    /// A stable segment (all but the last in a partial result) —
    /// streamed to the editor immediately.
    Segment(String),
    Partial {
        text: String,
    },
    Final {
        text: String,
        segments: Vec<String>,
    },
    Error(String),
}

/// Whether SFSpeechRecognizer is authorized for THIS process.
/// The classic engine needs it (and must never prompt from a
/// terminal-responsible process); SpeechAnalyzer does not.
pub fn speech_authorized() -> bool {
    let status = unsafe { SFSpeechRecognizer::authorizationStatus() };
    status == SFSpeechRecognizerAuthorizationStatus::Authorized
}

pub fn transcribe(
    path: &Path,
    cancel: &AtomicBool,
    on_event: &mut (dyn FnMut(JobEvent) + Send),
) -> Result<String, String> {
    // Authorization (prompts once; host app should ship the usage
    // description string for a friendly prompt).
    let status = unsafe { SFSpeechRecognizer::authorizationStatus() };
    if status != SFSpeechRecognizerAuthorizationStatus::Authorized {
        // Never call requestAuthorization from here: TCC attributes the
        // request to the responsible process, and a mismatch (e.g. a CLI
        // launched from Terminal, whose bundle has no usage-description
        // key) aborts the process with a privacy-violation crash.
        // The GUI host requests authorization lazily on first audio
        // conversion (its own process + bundle usage key); until then,
        // fail cleanly instead of crashing.
        return Err(
            "Speech recognition isn't authorized for this app. Grant access in System Settings > Privacy & Security > Speech Recognition, or use SpeechAnalyzer (no permission needed)."
                .to_string(),
        );
    }
    let recognizer = unsafe {
        SFSpeechRecognizer::init(SFSpeechRecognizer::alloc())
            .ok_or("Speech recognizer unavailable for locale")?
    };
    if !unsafe { recognizer.isAvailable() } {
        return Err("Speech recognition services unavailable".to_string());
    }
    let on_device = unsafe { recognizer.supportsOnDeviceRecognition() };
    // Result handlers must not run on the main queue: park them on a
    // dedicated background OperationQueue (max 1 concurrent).
    let queue = objc2_foundation::NSOperationQueue::new();
    queue.setMaxConcurrentOperationCount(1);
    let queue_name = NSString::from_str("markdownify.speech");
    queue.setName(Some(&queue_name));
    unsafe { recognizer.setQueue(&queue) };

    let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
    let request = unsafe {
        SFSpeechURLRecognitionRequest::initWithURL(SFSpeechURLRecognitionRequest::alloc(), &url)
    };
    unsafe { request.setShouldReportPartialResults(true) };
    if on_device {
        unsafe { request.setRequiresOnDeviceRecognition(true) };
    }
    let request_super: Retained<SFSpeechRecognitionRequest> = request.clone().into_super();

    let (tx, rx) = mpsc::channel::<SpeechMsg>();
    let sent_stable = std::sync::Arc::new(std::sync::Mutex::new(0usize));
    let block = block2::RcBlock::new(
        move |result: *mut objc2_speech::SFSpeechRecognitionResult,
              error: *mut objc2_foundation::NSError| {
            if !error.is_null() {
                let err = unsafe { &*error }.localizedDescription().to_string();
                let _ = tx.send(SpeechMsg::Error(err));
                return;
            }
            if result.is_null() {
                return;
            }
            let result = unsafe { &*result };
            let transcription = unsafe { result.bestTranscription() };
            let segments: Vec<String> = unsafe { transcription.segments() }
                .iter()
                .map(|s| unsafe { s.substring() }.to_string())
                .filter(|s| !s.trim().is_empty())
                .collect();
            let text = unsafe { transcription.formattedString() }.to_string();
            // Emit newly-stable segments right away: in a partial result all
            // but the last segment are final; the last one is still volatile.
            let is_final = unsafe { result.isFinal() };
            let stable = if is_final {
                segments.len()
            } else {
                segments.len().saturating_sub(1)
            };
            {
                // Speech revises segment counts between callbacks (segments
                // merge/split), so `sent` can exceed this result's stable
                // count. Clamp instead of panicking on the slice: a panic
                // in an Objective-C-invoked block aborts the whole app.
                let mut sent = sent_stable.lock().unwrap();
                let start = (*sent).min(stable);
                for seg in segments[start..stable].iter() {
                    let _ = tx.send(SpeechMsg::Segment(seg.clone()));
                }
                *sent = stable;
            }
            let msg = if is_final {
                SpeechMsg::Final { text, segments }
            } else {
                SpeechMsg::Partial { text }
            };
            let _ = tx.send(msg);
        },
    );

    let task =
        unsafe { recognizer.recognitionTaskWithRequest_resultHandler(&request_super, &block) };

    let mut sent_final_segments: usize = 0;
    loop {
        if cancel.load(Ordering::Relaxed) {
            unsafe { task.cancel() };
            return Err("cancelled".to_string());
        }
        match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(SpeechMsg::Segment(seg)) => {
                sent_final_segments += 1;
                on_event(JobEvent::OutputDelta {
                    text: format!("{seg}\n"),
                });
            }
            Ok(SpeechMsg::Partial { text }) => {
                if !text.is_empty() {
                    on_event(JobEvent::Progress {
                        percent: None,
                        message: format!("Transcribing… {text}"),
                    });
                }
            }
            Ok(SpeechMsg::Final { text, segments }) => {
                for seg in segments.iter().skip(sent_final_segments) {
                    on_event(JobEvent::OutputDelta {
                        text: format!("{seg}\n"),
                    });
                }
                let joined = if text.is_empty() {
                    collected(&segments)
                } else {
                    text
                };
                return Ok(ensure_newline(&joined));
            }
            Ok(SpeechMsg::Error(e)) => return Err(format!("Speech recognition failed: {e}")),
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err("Speech recognition ended unexpectedly".to_string())
            }
        }
    }
}

fn collected(segments: &[String]) -> String {
    segments.join("\n")
}

fn ensure_newline(s: &str) -> String {
    if s.ends_with('\n') {
        s.to_string()
    } else {
        format!("{s}\n")
    }
}

/// Extract a video file's audio track to a temporary .m4a via
/// AVAssetExportSession (raw ObjC messaging — there is no published
/// objc2 AVFoundation crate). The preset comes from AVFoundation's own
/// exported constant (with a string fallback), not a guess.
pub fn extract_audio_to_m4a(
    path: &Path,
    cancel: &AtomicBool,
) -> Result<std::path::PathBuf, String> {
    use objc2::runtime::{AnyClass, AnyObject};

    let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
    let asset_cls =
        AnyClass::get(c"AVURLAsset").ok_or_else(|| "AVURLAsset class unavailable".to_string())?;
    let session_cls = AnyClass::get(c"AVAssetExportSession")
        .ok_or_else(|| "AVAssetExportSession class unavailable".to_string())?;

    let asset: Retained<AnyObject> = unsafe {
        objc2::msg_send![asset_cls, URLAssetWithURL: &*url, options: std::ptr::null::<AnyObject>()]
    };

    // No audio track (e.g. silent screen recordings): fail clearly
    // before the export session gets involved.
    let audio_tracks: Retained<AnyObject> =
        unsafe { objc2::msg_send![&*asset, tracksWithMediaType: &*NSString::from_str("soun")] };
    let audio_count: usize = unsafe { objc2::msg_send![&*audio_tracks, count] };
    if audio_count == 0 {
        return Err("Video file has no audio track to transcribe".to_string());
    }

    // Preset string comes from AVFoundation's own exported constant
    // (no guessing, no discovery API): AVAssetExportPresetAppleM4A.
    #[link(name = "AVFoundation", kind = "framework")]
    unsafe extern "C" {
        static AVAssetExportPresetAppleM4A: *const NSString;
        static AVFileTypeAppleM4A: *const NSString;
    }
    let preset: Retained<NSString> = {
        let ptr = unsafe { AVAssetExportPresetAppleM4A };
        if ptr.is_null() {
            NSString::from_str("com.apple.video.exportPresetAppleM4A")
        } else {
            // Borrowed constant: duplicate via Retained clone semantics
            // by round-tripping through its string value.
            NSString::from_str(&unsafe { &*ptr }.to_string())
        }
    };

    // RAII temp file: every early return (cancel, export error,
    // disconnected handler) removes the partial .m4a; only the
    // successful path disarms the guard and hands the path back.
    let out = super::TempPath::file("markdownify-video", "m4a");
    let out_path = out.path().to_path_buf();
    let _ = std::fs::remove_file(&out_path);
    let out_url = NSURL::fileURLWithPath(&NSString::from_str(&out_path.to_string_lossy()));

    let session_ptr: *mut AnyObject = unsafe {
        let alloc: *mut AnyObject = objc2::msg_send![session_cls, alloc];
        objc2::msg_send![alloc, initWithAsset: &*asset, presetName: &*preset]
    };
    if session_ptr.is_null() {
        return Err("Could not create AVAssetExportSession".to_string());
    }
    let session: Retained<AnyObject> = unsafe { Retained::from_raw(session_ptr).unwrap() };
    unsafe {
        let _: () = objc2::msg_send![&*session, setOutputURL: &*out_url];
        let file_type_ptr = AVFileTypeAppleM4A;
        let file_type: Retained<NSString> = if file_type_ptr.is_null() {
            NSString::from_str("mp4f")
        } else {
            NSString::from_str(&(*file_type_ptr).to_string())
        };
        let _: () = objc2::msg_send![&*session, setOutputFileType: &*file_type];
    }

    let (tx, rx) = mpsc::channel::<()>();
    let done = block2::RcBlock::new(move || {
        let _ = tx.send(());
    });
    unsafe {
        let _: () = objc2::msg_send![&*session, exportAsynchronouslyWithCompletionHandler: &*done];
    }

    loop {
        if cancel.load(Ordering::Relaxed) {
            unsafe {
                let _: () = objc2::msg_send![&*session, cancelExport];
            };
            return Err("cancelled".to_string());
        }
        match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(()) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err("Video export ended unexpectedly".to_string())
            }
        }
    }
    // AVAssetExportSessionStatus: 3 = completed, 4 = failed, 5 = cancelled.
    let status: isize = unsafe { objc2::msg_send![&*session, status] };
    if status != 3 {
        let err_ptr: *mut AnyObject = unsafe { objc2::msg_send![&*session, error] };
        let detail = if err_ptr.is_null() {
            format!("export status {status}")
        } else {
            let err = unsafe { &*(err_ptr as *const objc2_foundation::NSError) };
            err.localizedDescription().to_string()
        };
        return Err(format!("Audio extraction failed: {detail}"));
    }
    Ok(out.keep())
}
