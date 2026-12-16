import Foundation

/// C-ABI surface of the static Swift shim library
/// (libMarkdownifyVision.a, built by core/build.rs).
///
/// The implementations live in DocumentOCR.swift and Reflower.swift
/// (the app's sources) plus SpeechAnalyzerEngine.swift (core/swift),
/// compiled verbatim into this library by build.rs — one
/// implementation per API, no drift. Rust calls
/// these from any process (CLI parity); the GUI registers its
/// in-process host engines on top of the same code.
///
/// Contract: blocking calls returning malloc'd UTF-8 strings
/// (free with md_ocr_document_free) or nil on failure.
/// @_cdecl pointers are non-optional; Rust always passes valid
/// C strings / function pointers.

@_cdecl("md_ocr_document")
public func mdOcrDocument(_ pathPtr: UnsafePointer<CChar>) -> UnsafeMutablePointer<CChar>? {
    let url = URL(fileURLWithPath: String(cString: pathPtr))
    // SAFETY: @unchecked Sendable because `text` has one writer (the
    // detached task) and one reader (this thread): the task stores it
    // before semaphore.signal(), and this thread reads it only after
    // semaphore.wait(), so the semaphore provides the happens-before.
    final class Box: @unchecked Sendable {
        var text: String?
    }
    let box = Box()
    let semaphore = DispatchSemaphore(value: 0)
    Task.detached(priority: .userInitiated) {
        box.text = try? await DocumentOCR.extract(from: url)
        semaphore.signal()
    }
    semaphore.wait()
    guard let text = box.text, !text.isEmpty else { return nil }
    return strdup(text)
}

@_cdecl("md_ocr_document_free")
public func mdOcrDocumentFree(_ ptr: UnsafeMutablePointer<CChar>) {
    free(ptr)
}

// SAFETY: @unchecked Sendable because speech jobs are serialized by the
// core scheduler: `message` is written by the md_speech_transcribe caller
// thread after its worker signalled, and read by md_speech_last_error on
// that same Rust thread once the blocking call has returned.
// md_speech_cancel (the watcher thread) never touches it, so there is no
// concurrent access.
private final class SpeechErrorBox: @unchecked Sendable {
    var message: String?
}
private let speechLastError = SpeechErrorBox()

@_cdecl("md_speech_last_error")
public func mdSpeechLastError() -> UnsafeMutablePointer<CChar>? {
    return strdup(speechLastError.message ?? "")
}

public typealias MdSegmentCallback = @convention(c) (UnsafePointer<CChar>?, Int32, UnsafeMutableRawPointer?) -> Void

// SAFETY: @unchecked Sendable because `ctx` is an immutable `let`
// (a raw Rust pointer) captured by the segment trampoline; it is never
// written after init, so sharing the box across threads is safe. The
// pointee is only dereferenced synchronously inside the callback while
// Rust still owns it (md_speech_transcribe blocks until the callback ends).
private final class SpeechCtxBox: @unchecked Sendable {
    let ctx: UnsafeMutableRawPointer?
    init(_ ctx: UnsafeMutableRawPointer?) { self.ctx = ctx }
}

@_cdecl("md_speech_transcribe")
public func mdSpeechTranscribe(
    _ pathPtr: UnsafePointer<CChar>,
    _ segment: MdSegmentCallback,
    _ ctx: UnsafeMutableRawPointer?
) -> UnsafeMutablePointer<CChar>? {
    let url = URL(fileURLWithPath: String(cString: pathPtr))
    // SAFETY: @unchecked Sendable because both fields have one writer
    // (the detached task) and one reader (this thread): they are stored
    // before semaphore.signal(), and read only after semaphore.wait(),
    // so the semaphore provides the happens-before.
    final class Box: @unchecked Sendable {
        var text: String?
        var error: String?
    }
    let box = Box()
    let ctxBox = SpeechCtxBox(ctx)
    let semaphore = DispatchSemaphore(value: 0)
    Task.detached(priority: .userInitiated) {
        do {
            box.text = try await SpeechAnalyzerEngine.transcribe(url: url) { segText, isFinal in
                segText.withCString { segment($0, isFinal ? 1 : 0, ctxBox.ctx) }
            }
        } catch {
            box.error = (error as? LocalizedError)?.errorDescription ?? "\(error)"
        }
        semaphore.signal()
    }
    semaphore.wait()
    speechLastError.message = box.error
    guard let text = box.text else { return nil }
    return strdup(text)
}

@_cdecl("md_speech_cancel")
public func mdSpeechCancel() {
    SpeechAnalyzerEngine.cancelActive()
}

@_cdecl("md_ai_reflow")
public func mdAiReflow(_ textPtr: UnsafePointer<CChar>) -> UnsafeMutablePointer<CChar>? {
    let raw = String(cString: textPtr)
    // SAFETY: @unchecked Sendable because `text` has one writer (the
    // detached task) and one reader (this thread): the task stores it
    // before semaphore.signal(), and this thread reads it only after
    // semaphore.wait(), so the semaphore provides the happens-before.
    final class Box: @unchecked Sendable {
        var text: String?
    }
    let box = Box()
    let semaphore = DispatchSemaphore(value: 0)
    Task.detached(priority: .userInitiated) {
        box.text = await Reflower.aiReflow(raw)
        semaphore.signal()
    }
    semaphore.wait()
    guard let text = box.text else { return nil }
    return strdup(text)
}
