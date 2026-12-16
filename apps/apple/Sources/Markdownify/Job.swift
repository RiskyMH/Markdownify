import Foundation

/// Cheap cache identity for the preview surfaces: the document (job) plus
/// a revision that changes on every replacement of its output.
struct OutputIdentity: Hashable, Sendable {
    var jobID: Job.ID
    var revision: Int
}

struct Job: Identifiable, Sendable {
    var id = UUID()
    var url: URL
    var coreJobID: UInt64?
    /// Hardlinked copy under Library/Application Support/Imported
    /// (iOS import of a security-scoped pick). Only this link is ever
    /// deleted after conversion/removal — the picked URL is not ours.
    var importedURL: URL?
    var output = ""
    /// Words in the final output; the core reports it on the terminal
    /// batch, so nothing is split per render or per streamed delta.
    var wordCount = 0
    var rawOutput = ""
    /// String.count of `output` / `rawOutput`, kept alongside the strings
    /// instead of recounted per render: String.count walks graphemes
    /// (measured ~1 ms per MB ASCII, ~3.5 ms per MB unicode) while these
    /// are O(1) reads. Appends add the delta's count; replacements set it.
    var outputCount = 0
    var rawCount = 0
    /// Bumped whenever `output` is replaced. View caches key on
    /// (id, revision, length) so a same-length replacement (reflow)
    /// can never serve stale text.
    var outputRevision = 0

    /// True while the text on screen is the live stream (running or
    /// paused mid-stream).
    var isStreamingDisplay: Bool { isRunning || isPaused }

    /// The text the UI shows. While streaming this is `rawOutput` itself:
    /// materializing it into `output` would leave two references to one
    /// buffer, so the next append would COW-copy the whole document
    /// (measured 16.8 ms vs 0.9 ms for an 8 MB append stream).
    var displayOutput: String { isStreamingDisplay ? rawOutput : output }

    /// Characters in `displayOutput`, from the stored counts.
    var displayCount: Int { isStreamingDisplay ? rawCount : outputCount }

    /// Status line under the file name in the sidebar: live states only.
    /// A successful terminal job is silent (its output and size speak for
    /// themselves), and a plain cancel is too; an error is always shown.
    var sidebarSubtitle: String? {
        if isSkipped { return "Skipped · unsupported type" }
        if isError { return statusDetail ?? status }
        if isPaused { return isCheckpointable ? "Paused" : "Stopped" }
        if let phase {
            switch phase {
            case .done, .cancelled:
                return nil
            case .failed:
                return statusDetail ?? status
            case .queued:
                return "Queued"
            default:
                break
            }
        }
        if pendingStart { return "Queued" }
        guard isRunning else { return nil }
        let label = phase?.label ?? status
        guard !label.isEmpty else { return nil }
        return withPercent(label)
    }

    /// Phase label plus percent when the core reports one ("Converting 42%",
    /// "Recognizing text 12%", "Transcribing"). Empty-safe.
    var progressLabel: String { withPercent(phase?.label ?? status) }

    /// One spelling for "label 42%" across the sidebar and the progress pill.
    private func withPercent(_ label: String) -> String {
        guard let percent else { return label }
        return "\(label) \(Int(percent))%"
    }

    /// Inspector engine row: only a label the core actually supplied.
    /// The default built-in Rust engine has no label, so nothing is shown
    /// (no placeholder). Apple engine shims report specific labels
    /// ("Apple SpeechAnalyzer", "Apple Vision (document)", …).
    var engineDisplayName: String? {
        guard let engineLabel, !engineLabel.isEmpty else { return nil }
        let kind = engineKind.label
        return kind.isEmpty ? engineLabel : "\(kind) · \(engineLabel)"
    }

    /// Cache identity for the preview views.
    var outputIdentity: OutputIdentity { OutputIdentity(jobID: id, revision: outputRevision) }
    var reflowed = false
    var status = "Ready"
    var percent: Float?
    var isError = false
    var isRunning = false
    /// Paused: core work parked (checkpointable) or cancelled, partial
    /// output kept, resumable.
    var isPaused = false
    /// Folder child created but not yet started (queued in folder pump).
    var pendingStart = false
    /// On resume-restart, clear raw output at the first new delta.
    var resumeClearOnDelta = false
    var isFolder = false
    /// Unsupported file kept as a folder child for the rollup.
    var isSkipped = false
    var parentID: Job.ID?
    var log: [String] = []
    /// When this run's elapsed clock started (set on its first event).
    var startedAt: Date?
    /// Latest job view from the core's batch.
    var phase: CoreJobPhase?
    /// Latest progress/error detail from the core. Never shown as a plain
    /// "Detail" row: the sidebar uses it only for errors.
    var statusDetail: String?
    /// Engine kind and human-readable label from the core's batch view.
    /// The label stays nil/empty when the default built-in Rust engine did
    /// the work, and an unnamed engine is not worth a row.
    var engineKind: CoreEngineKind = .none
    var engineLabel: String?

    var displayName: String?
    /// Core classification of this path (MdFileClass), taken once at
    /// creation. Kind/category, pause/resume, plain-text preview and
    /// media flags all come from the core's router, never a table here.
    let fileClass: CoreFileClass

    var name: String { displayName ?? url.lastPathComponent }
    var fileExtension: String { url.pathExtension.lowercased() }
    var isPDF: Bool { fileExtension == "pdf" }

    var iconName: String {
        // UI-only: PDFs keep the rich-text glyph; the core kind is
        // Document for every rich document.
        if isPDF { return "doc.richtext" }
        switch fileClass.kind {
        case .text: return "doc.plaintext"
        case .markup: return "globe"
        case .data: return "curlybraces"
        case .document: return "doc.text"
        case .spreadsheet: return "tablecells"
        case .slides: return "rectangle.on.rectangle.angled"
        case .image: return "photo"
        case .audio: return "waveform"
        case .video: return "film"
        case .archive: return "archivebox"
        case .database: return "cylinder"
        case .folder: return "folder"
        case .other: return "doc"
        }
    }

    var kindLabel: String {
        switch fileClass.kind {
        case .text: return "Text"
        case .markup: return "Markup"
        case .data: return "Data"
        case .document: return "Document"
        case .spreadsheet: return "Spreadsheet"
        case .slides: return "Slides"
        case .image: return "Image"
        case .audio: return "Audio"
        case .video: return "Video"
        case .archive: return "Archive"
        case .database: return "Database"
        case .folder: return "Folder"
        case .other: return "File"
        }
    }

    /// Converters that can genuinely pause between units in the core
    /// (PDF pages, archive entries, SQLite tables) come flagged from
    /// md_classify; everything else stops/restarts.
    var isCheckpointable: Bool { fileClass.checkpointable }

    /// Sources the core passes through verbatim: preview them plain,
    /// no Markdown highlighting (a `#` line in a .txt is not a heading).
    var isPlainTextSource: Bool { fileClass.plainText }

    var isVideo: Bool { fileClass.isVideo }

    var isAudio: Bool { fileClass.isAudio }

    var isImage: Bool { fileClass.isImage }

    // File size is stat'd ONCE at creation and cached: rows render
    // sizeString on every body evaluation, and a stat syscall (plus
    // a fresh ByteCountFormatter) per row per render is a major
    // Select-All/render cost with many files. Source files don't
    // change size after being picked/dropped in practice; temporary
    // drops are materialized before the Job is created.
    let sizeBytes: Int64
    let sizeString: String

    init(url: URL, status: String = "Ready", isRunning: Bool = false,
         fileClass: CoreFileClass? = nil) {
        self.url = url
        self.status = status
        self.isRunning = isRunning
        self.fileClass = fileClass ?? CoreBridge.classify(path: url.path)
        let size = ((try? FileManager.default.attributesOfItem(atPath: url.path))?[.size] as? NSNumber)?.int64Value ?? 0
        self.sizeBytes = size
        self.sizeString = size > 0
            ? ByteCountFormatter.string(fromByteCount: size, countStyle: .file)
            : ""
    }
}
