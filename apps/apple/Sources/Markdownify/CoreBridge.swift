import Foundation
import MarkdownifyCore

// Thin Swift wrapper over the typed Rust C ABI declared in
// core/include/markdownify.h. Strings cross as MdStr (borrowed UTF-8
// pointer + length, never NUL-terminated); commands are typed functions
// returning real values or an MdStatus. The same ABI is implemented by
// the C# (P/Invoke) and Kotlin (JNA) bridges. Every value crosses as a
// typed struct or MdStr; there is no JSON on this boundary.

/// C callback for md_set_event_callback. It cannot capture, and every
/// MdStr inside the batch is borrowed for the duration of the call only.
typealias EventCallback = @convention(c) (
    UnsafeMutableRawPointer?, UnsafePointer<MdBatch>?
) -> Void

/// Mirrors MdEventType (frozen in the header) as a Swift enum.
enum CoreEventKind: Int32 {
    case progress = 0
    case outputDelta = 1
    case completed = 2
    case failed = 3
    case cancelled = 4
}

/// Mirrors MdState (frozen in the header) as a Swift enum.
enum CoreJobState: Int32 {
    case queued = 0
    case running = 1
    case succeeded = 2
    case failed = 3
    case cancelled = 4
}

/// Mirrors MdJobPhase (frozen in the header). The core derives the
/// phase; this short English label is the host-side mapping.
enum CoreJobPhase: Int32 {
    case queued = 0
    case running = 1
    case ocr = 2
    case speech = 3
    case captions = 4
    case reflow = 5
    case done = 6
    case failed = 7
    case cancelled = 8

    var label: String {
        switch self {
        case .queued: return "Queued"
        case .running: return "Converting"
        case .ocr: return "Recognizing text"
        case .speech: return "Transcribing"
        case .captions: return "Reading captions"
        case .reflow: return "Reflowing"
        case .done: return "Done"
        case .failed: return "Failed"
        case .cancelled: return "Cancelled"
        }
    }
}

/// Mirrors MdEngineKind (frozen in the header). The core's
/// engine_label is the human-readable adapter name; the kind is the
/// stable identity used when no label is present.
enum CoreEngineKind: Int32 {
    case none = 0
    case ocr = 1
    case speech = 2
    case captions = 3
    case richText = 4
    case contacts = 5
    case text = 6
    case pdfText = 7
    case pdfRender = 8
    case other = 9

    var label: String {
        switch self {
        case .none: return ""
        case .ocr: return "OCR"
        case .speech: return "Speech"
        case .captions: return "Captions"
        case .richText: return "Rich text"
        case .contacts: return "Contacts"
        case .text: return "Text"
        case .pdfText: return "PDF text"
        case .pdfRender: return "PDF render"
        case .other: return "Other"
        }
    }
}

/// Mirrors MdFileKind (frozen in the header) as a Swift enum.
enum CoreFileKind: Int32 {
    case text = 0
    case markup = 1
    case data = 2
    case document = 3
    case spreadsheet = 4
    case slides = 5
    case image = 6
    case audio = 7
    case video = 8
    case archive = 9
    case database = 10
    case folder = 11
    case other = 12
}

/// Plain Swift snapshot of one MdFileClass: the core classifies a path
/// once and frontends keep this value instead of their own tables.
struct CoreFileClass: Sendable, Equatable {
    var supported = false
    var kind: CoreFileKind = .other
    var checkpointable = false
    var plainText = false
    var isImage = false
    var isVideo = false
    var isAudio = false
    var isFolder = false

    init() {}

    init(_ raw: MdFileClass) {
        supported = raw.supported != 0
        kind = CoreFileKind(rawValue: raw.kind) ?? .other
        checkpointable = raw.checkpointable != 0
        plainText = raw.plain_text != 0
        isImage = raw.is_image != 0
        isVideo = raw.is_video != 0
        isAudio = raw.is_audio != 0
        isFolder = raw.is_folder != 0
    }
}

/// Platform/engine facts for Settings UIs (MdCapabilities).
struct CoreCapabilities: Sendable, Equatable {
    var hasOCR = false
    var hasSpeech = false
    var hasPDFRenderer = false
    var hasMediaMetadata = false
    var hasAIReflow = false
}

enum CoreBridge {
    // MARK: - MdStr helpers

    /// Run `body` with a borrowed MdStr view of `string`. The UTF-8
    /// buffer (NUL-terminated as a convenience, length excludes the
    /// terminator) stays alive for the whole call; empty is {NULL, 0}.
    static func withUTF8<T>(_ string: String, _ body: (MdStr) -> T) -> T {
        let utf8 = string.utf8CString
        return utf8.withUnsafeBufferPointer { buffer in
            let length = buffer.count - 1
            let str = MdStr(
                ptr: length == 0 ? nil : buffer.baseAddress,
                len: length
            )
            return body(str)
        }
    }

    /// Copy a borrowed MdStr into a Swift String immediately. Callers
    /// must never store the MdStr itself past the callback.
    static func copy(_ string: MdStr) -> String {
        guard let ptr = string.ptr, string.len > 0 else { return "" }
        let bytes = UnsafeRawBufferPointer(start: ptr, count: string.len)
        return String(decoding: bytes, as: UTF8.self)
    }

    /// Copy an owned MdStr and release it with md_str_free. Empty is a
    /// no-op free in the core, so this is always safe.
    static func takeOwned(_ string: MdStr) -> String {
        defer { md_str_free(string) }
        return copy(string)
    }

    // MARK: - Version / layout

    static var version: String {
        takeOwned(md_version())
    }

    /// Extensions the core's router accepts (bare, lowercase, no leading
    /// dot), in the core's own order. The core owns this list; frontends
    /// map it to their picker types instead of keeping a second table.
    static func supportedExtensions() -> [String] {
        takeOwned(md_supported_extensions())
            .split(whereSeparator: \.isNewline)
            .map(String.init)
            .filter { !$0.isEmpty }
    }

    /// Startup ABI probe: the core reports its real struct layouts and
    /// this checks them against the prefix the app reads. Structs are
    /// append-only, so a core struct must cover that prefix with the
    /// same alignment; the tail may grow.
    static func verifyLayout() {
        var layout = MdLayout()
        layout.struct_size = UInt32(MemoryLayout<MdLayout>.size)
        let status = md_layout(&layout)
        precondition(status == 0, "md_layout failed with status \(status)")
        // Compare against the header this app compiled with; the core's
        // own md_abi_version answer would trivially agree.
        precondition(layout.abi_version == UInt32(MD_ABI_VERSION),
                     "core ABI \(layout.abi_version) != header \(MD_ABI_VERSION)")

        // Last fields this app reads: MdEvent.duration_ms and
        // MdBatch.is_terminal.
        let eventPrefix = (MemoryLayout<MdEvent>.offset(of: \.duration_ms) ?? 0)
            + MemoryLayout<UInt32>.size
        let batchPrefix = (MemoryLayout<MdBatch>.offset(of: \.is_terminal) ?? 0)
            + MemoryLayout<Int32>.size

        precondition(layout.str_size >= UInt32(MemoryLayout<MdStr>.size),
                     "core MdStr \(layout.str_size) < Swift \(MemoryLayout<MdStr>.size)")
        precondition(layout.str_align >= UInt32(MemoryLayout<MdStr>.alignment),
                     "core MdStr align \(layout.str_align) < Swift \(MemoryLayout<MdStr>.alignment)")
        precondition(layout.event_size >= UInt32(eventPrefix),
                     "core MdEvent \(layout.event_size) < read prefix \(eventPrefix)")
        precondition(layout.event_align >= UInt32(MemoryLayout<MdEvent>.alignment),
                     "core MdEvent align \(layout.event_align) < Swift \(MemoryLayout<MdEvent>.alignment)")
        precondition(layout.batch_size >= UInt32(batchPrefix),
                     "core MdBatch \(layout.batch_size) < read prefix \(batchPrefix)")
        precondition(layout.batch_align >= UInt32(MemoryLayout<MdBatch>.alignment),
                     "core MdBatch align \(layout.batch_align) < Swift \(MemoryLayout<MdBatch>.alignment)")

        // Pin the exact offsets the header promises: a shifted field
        // would read garbage in a shipped build.
        precondition(eventPrefix == 92 && batchPrefix == 96,
                     "unexpected ABI prefix: MdEvent \(eventPrefix), MdBatch \(batchPrefix)")
    }

    // MARK: - Synchronous conversions

    static func reflow(_ markdown: String) -> String {
        var out = MdStr()
        let status = withUTF8(markdown) { md_reflow($0, &out) }
        let result = takeOwned(out)
        return status == 0 ? result : markdown
    }

    // MARK: - Jobs (0 = invalid input)

    static func startConversion(path: String) -> UInt64? {
        let jobID = withUTF8(path) { md_start_conversion($0) }
        return jobID == 0 ? nil : jobID
    }

    @discardableResult
    static func cancel(jobID: UInt64) -> Int32 {
        md_cancel_conversion(jobID)
    }

    @discardableResult
    static func pause(jobID: UInt64) -> Int32 {
        md_pause_conversion(jobID)
    }

    @discardableResult
    static func resume(jobID: UInt64) -> Int32 {
        md_resume_conversion(jobID)
    }

    /// Tell the core to drop this job's retained output entirely.
    @discardableResult
    static func forget(jobID: UInt64) -> Int32 {
        md_forget_conversion(jobID)
    }

    // MARK: - Event delivery

    /// Install the process-wide push sink. `context` is the opaque
    /// retained box pointer handed back to the callback.
    @discardableResult
    static func setEventCallback(_ callback: EventCallback,
                                 context: UnsafeMutableRawPointer?) -> Int32 {
        md_set_event_callback(callback, context)
    }

    /// Remove the push sink. Blocks in the core until the dispatcher has
    /// stopped and no callback is in flight.
    @discardableResult
    static func clearEventCallback() -> Int32 {
        md_clear_event_callback()
    }

    // MARK: - Settings

    /// Settings switches return a status (0 = applied). The core rejects
    /// unknown modes/values, so log the rejection: an invalid engine mode
    /// otherwise silently leaves the current engine in place.
    @discardableResult
    private static func checked(_ status: Int32, _ what: String) -> Int32 {
        if status != 0 {
            print("Markdownify: core rejected \(what) (status \(status))")
        }
        return status
    }

    @discardableResult
    static func setSpeechEngineMode(_ mode: String) -> Int32 {
        checked(withUTF8(mode) { md_set_speech_engine($0) }, "speech engine '\(mode)'")
    }

    @discardableResult
    static func setOCREngineMode(_ mode: String) -> Int32 {
        checked(withUTF8(mode) { md_set_ocr_engine($0) }, "OCR engine '\(mode)'")
    }

    /// Parser-engine switches (kind: richtext/pdf/video/detect) —
    /// same core knobs as the CLI flags.
    @discardableResult
    static func setParserEngine(_ kind: String, _ mode: String) -> Int32 {
        checked(
            withUTF8(kind) { kindStr in
                withUTF8(mode) { modeStr in
                    md_set_parser_engine(kindStr, modeStr)
                }
            },
            "parser engine '\(kind)' = '\(mode)'")
    }

    @discardableResult
    static func setCategoryEnabled(_ category: String, _ enabled: Bool) -> Int32 {
        checked(
            withUTF8(category) { md_set_category_enabled($0, enabled ? 1 : 0) },
            "category '\(category)'")
    }

    @discardableResult
    static func setFormatEnrichment(_ format: String, _ enabled: Bool) -> Int32 {
        checked(
            withUTF8(format) { md_set_format_enrichment($0, enabled ? 1 : 0) },
            "format enrichment '\(format)'")
    }

    // MARK: - Classification / capabilities

    /// Classify one path (MdFileClass): the core's kind, pause/resume,
    /// plain-text preview and media flags.
    static func classify(path: String) -> CoreFileClass {
        var out = MdFileClass()
        out.struct_size = UInt32(MemoryLayout<MdFileClass>.size)
        let status = withUTF8(path) { md_classify($0, &out) }
        return status == 0 ? CoreFileClass(out) : CoreFileClass()
    }

    /// Engine/platform facts (MdCapabilities) for the Settings UI.
    static func capabilities() -> CoreCapabilities {
        var out = MdCapabilities()
        out.struct_size = UInt32(MemoryLayout<MdCapabilities>.size)
        guard md_capabilities(&out) == 0 else { return CoreCapabilities() }
        var caps = CoreCapabilities()
        caps.hasOCR = out.has_ocr != 0
        caps.hasSpeech = out.has_speech != 0
        caps.hasPDFRenderer = out.has_pdf_renderer != 0
        caps.hasMediaMetadata = out.has_media_metadata != 0
        caps.hasAIReflow = out.has_ai_reflow != 0
        return caps
    }
}
