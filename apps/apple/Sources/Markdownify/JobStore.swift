import Combine
import UniformTypeIdentifiers
import Speech
import MarkdownifyCore
#if os(macOS)
import AppKit
#else
import UIKit
#endif

/// SFSpeechRecognizer authorization, requested only when an audio/video
/// file is actually converted with the classic speech engine.
/// SpeechAnalyzer does not use this authorization (Apple: the permission
/// flow applies only to SFSpeechRecognizer), so the analyzer path never
/// asks. Guarded by `canRequestSafely`: a bundled app is attributed to
/// itself by TCC, but a bare CLI executable inherits the launching
/// terminal's attribution (whose Info.plist lacks the usage key) and
/// aborts the request. For that CLI case, only a launchd-parented process
/// (ppid 1) is safe.
enum SpeechAuth {
    static var canRequestSafely: Bool {
        if Bundle.main.bundleURL.pathExtension == "app" { return true }
        return getppid() == 1
    }

    static func request() async -> SFSpeechRecognizerAuthorizationStatus {
        await withCheckedContinuation { continuation in
            SFSpeechRecognizer.requestAuthorization { status in
                continuation.resume(returning: status)
            }
        }
    }
}

/// Activity-log elapsed suffix: "0.4 s" under ten seconds (one decimal),
/// "12 s" up to a minute, then "1 m 05 s". Truncates, so the threshold and
/// the printed value always agree.
func formatElapsed(_ milliseconds: UInt32) -> String {
    if milliseconds < 10_000 {
        let tenths = milliseconds / 100
        return "\(tenths / 10).\(tenths % 10) s"
    }
    let seconds = milliseconds / 1000
    if seconds < 60 {
        return "\(seconds) s"
    }
    let remainder = seconds % 60
    let padded = remainder < 10 ? "0\(remainder)" : "\(remainder)"
    return "\(seconds / 60) m \(padded) s"
}

/// Milliseconds between a job's start mark and now, clamped to u32.
func elapsedMilliseconds(since start: Date) -> UInt32 {
    UInt32(clamping: Int64(Date().timeIntervalSince(start) * 1000))
}

/// Plain Swift snapshot of one MdEvent, copied out of the borrowed C
/// memory inside the callback. Holds no MdStr pointers.
struct CoreEventSnapshot: Sendable {
    var type: Int32
    var percent: Float?
    var message: String?
    var text: String?
    var error: String?
    var loggable: Bool
    var phase: CoreJobPhase?
    /// Milliseconds since the job's previous milestone for an engine
    /// event (0 for every other event, and when struct_size does not
    /// cover the field).
    var durationMs: UInt32
}

/// Plain Swift snapshot of one MdBatch. Every borrowed MdStr is copied
/// to a String before the callback returns, so this value can cross to
/// the MainActor safely.
struct CoreBatchSnapshot: Sendable {
    var jobID: UInt64
    var state: Int32
    var events: [CoreEventSnapshot]
    /// Terminal batches carry the final Markdown snapshot (possibly
    /// empty); non-terminal batches carry none.
    var output: String?
    var phase: CoreJobPhase
    var engineKind: CoreEngineKind
    var engineLabel: String?
    var statusDetail: String?
    var wordCount: Int
    var isTerminal: Bool

    init(_ batch: MdBatch) {
        let terminal = batch.is_terminal != 0
        jobID = batch.job_id
        state = batch.state
        isTerminal = terminal
        output = terminal ? CoreBridge.copy(batch.output) : nil
        phase = CoreJobPhase(rawValue: batch.phase) ?? .running
        engineKind = CoreEngineKind(rawValue: batch.engine_kind) ?? .other
        engineLabel = batch.engine_label.len > 0 ? CoreBridge.copy(batch.engine_label) : nil
        statusDetail = batch.status_detail.len > 0 ? CoreBridge.copy(batch.status_detail) : nil
        wordCount = Int(batch.word_count)
        var events: [CoreEventSnapshot] = []
        events.reserveCapacity(Int(batch.event_count))
        if let rawEvents = batch.events {
            for i in 0..<Int(batch.event_count) {
                let event = rawEvents[i]
                // duration_ms is the struct's last field: read it only
                // when struct_size covers it.
                let durationOffset = MemoryLayout<MdEvent>.offset(of: \.duration_ms) ?? 0
                let durationMs =
                    event.struct_size >= UInt32(durationOffset + MemoryLayout<UInt32>.size)
                    ? event.duration_ms : 0
                events.append(CoreEventSnapshot(
                    type: event.type,
                    percent: event.has_percent != 0 ? event.percent : nil,
                    // Only loggable events ever surface their message;
                    // copying it for the rest is wasted work per batch.
                    message: event.loggable != 0 && event.message.len > 0
                        ? CoreBridge.copy(event.message) : nil,
                    text: event.text.len > 0 ? CoreBridge.copy(event.text) : nil,
                    error: event.error.len > 0 ? CoreBridge.copy(event.error) : nil,
                    loggable: event.loggable != 0,
                    phase: CoreJobPhase(rawValue: event.phase),
                    durationMs: durationMs
                ))
            }
        }
        self.events = events
    }
}

/// Context carried through the C callback's opaque pointer. The callback
/// cannot capture Swift values, so the box holds the only thing it needs:
/// a sendable delivery closure that copies a batch onto the MainActor.
/// Retained exactly once by JobStore via Unmanaged.
///
/// SAFETY: the only stored value is an immutable @Sendable closure.
final class EventSinkBox: @unchecked Sendable {
    let deliver: @Sendable (CoreBatchSnapshot) -> Void

    init(deliver: @escaping @Sendable (CoreBatchSnapshot) -> Void) {
        self.deliver = deliver
    }
}

/// C trampoline for the push sink. Its signature must match
/// MdEventCallback, so it is a plain file-scope function (no captures).
/// Every MdStr in the batch is borrowed for this call only; the snapshot
/// copies them immediately. Never touch JobStore/@Published state here —
/// this runs on the core's dispatcher thread.
private func eventBatchTrampoline(
    _ context: UnsafeMutableRawPointer?,
    _ batch: UnsafePointer<MdBatch>?
) {
    guard let context, let batch else { return }
    let snapshot = CoreBatchSnapshot(batch.pointee)
    Unmanaged<EventSinkBox>.fromOpaque(context).takeUnretainedValue().deliver(snapshot)
}

@MainActor
final class JobStore: ObservableObject {
    /// Authoritative job storage, deliberately NOT @Published. A streaming
    /// batch mutates it several times, and @Published would invalidate every
    /// observing view on each of those (~100 batches/s under load).
    /// Views observe `renderTick` instead: it is coalesced to at most one
    /// update per `publishInterval` while work streams, and published
    /// immediately for discrete changes (selection, terminal batches,
    /// add/remove).
    var jobs: [Job] = []
    /// Coalesced UI invalidation. Views never read the value; publishing it
    /// is what makes SwiftUI re-evaluate them against the current `jobs`.
    @Published private(set) var renderTick = 0
    @Published var selectedID: Job.ID?
    /// Sidebar multi-selection (⌘/Shift-click on macOS). Detail always
    /// shows the first selected job in list order.
    @Published var selectedIDs: Set<Job.ID> = []
    @Published var searchText = ""
    @Published var showingInspector = false
    @Published var showingExporter = false
    @Published var exportName = "output.md"

    /// Minimum spacing between streaming-driven UI publications.
    static let publishInterval: TimeInterval = 0.15
    /// Activity log is capped: it is a status trail, not a transcript.
    private static let maxLogLines = 200
    private var lastPublish = Date.distantPast
    private var publishScheduled = false

    /// Structural indexes, maintained on add/remove and never rebuilt per
    /// render: id -> position, parent -> child ids (in insertion order),
    /// top-level ids (in order), core job id -> job id. They make selection
    /// and child lookups O(1)/O(children) instead of filtering every job.
    private var indexByID: [Job.ID: Int] = [:]
    private var childrenIDs: [Job.ID: [Job.ID]] = [:]
    private var topLevelIDs: [Job.ID] = []
    private var jobIDByCoreID: [UInt64: Job.ID] = [:]
    /// Bumped on every structural add/remove; keys the selection cache.
    private var structureGeneration = 0
    /// `selectedIDs` filtered over `jobs`, cached by (selection, structure).
    /// IDs only: caching Job values would keep their multi-MB output strings
    /// alive and force a COW copy on the next streamed append.
    private var pickedSelectionKey: (Set<Job.ID>, Int)?
    private var pickedSelectionIDs: [Job.ID] = []

    var selectedIndex: Int? { selectedID.flatMap { indexByID[$0] } }
    var selected: Job? { selectedIndex.map { jobs[$0] } }

    var selectedJobs: [Job] {
        // A folder stands for its children: copy/save/share act on the
        // files, never on the folder row (its own output is empty). Expand
        // every picked folder, dedupe, and keep list order.
        var expanded: [Job] = []
        var seen = Set<Job.ID>()
        for id in pickedSelectedIDs {
            guard let i = indexByID[id] else { continue }
            let job = jobs[i]
            for target in (job.isFolder ? children(of: job) : [job])
            where seen.insert(target.id).inserted {
                expanded.append(target)
            }
        }
        // No selection? Fall back to the single focused job, but never to
        // an unscanned folder: it has nothing to copy or save.
        if expanded.isEmpty, let sel = selected, !sel.isFolder { return [sel] }
        return expanded
    }
    /// Combined Markdown for the current selection (folders expanded).
    var selectedOutput: String {
        let picked = selectedJobs
        if picked.count == 1, let one = picked.first { return one.displayOutput }
        return picked.map { "## \($0.name)\n\n\($0.displayOutput)" }
            .joined(separator: "\n\n---\n\n")
    }
    var exportString: String { selectedOutput }

    private var pickedSelectedIDs: [Job.ID] {
        let key = (selectedIDs, structureGeneration)
        if let cached = pickedSelectionKey, cached == key { return pickedSelectionIDs }
        let picked = jobs.filter { selectedIDs.contains($0.id) }.map(\.id)
        pickedSelectionIDs = picked
        pickedSelectionKey = key
        return picked
    }

    @Published var expandedFolderIDs: Set<Job.ID> = []
    private var reflowTasks: [Job.ID: Task<Void, Never>] = [:]
    private var aiReflowTasks: [Job.ID: Task<Void, Never>] = [:]
    /// Generation of the latest reflow pass per job: a finishing
    /// task only clears/assigns its own entry, never a newer one.
    private var reflowGeneration: [Job.ID: Int] = [:]
    private var aiReflowGeneration: [Job.ID: Int] = [:]
    /// Folder walks in flight, cancelled when the folder is removed.
    private var folderScanTasks: [Job.ID: Task<Void, Never>] = [:]
    /// The one process-wide push sink. The box is retained exactly once
    /// (Unmanaged.passRetained); it is released only after
    /// md_clear_event_callback has joined the dispatcher.
    private var eventSinkBox: Unmanaged<EventSinkBox>?

    var topLevelJobs: [Job] {
        topLevelIDs.compactMap { indexByID[$0].map { jobs[$0] } }
    }

    /// Jobs doing work now (or queued to start): what an iOS background
    /// task must keep alive, and what gets parked when it expires.
    var activeJobIDs: [Job.ID] {
        jobs.filter { $0.isRunning || $0.pendingStart }.map(\.id)
    }

    func children(of parent: Job) -> [Job] {
        (childrenIDs[parent.id] ?? []).compactMap { indexByID[$0].map { jobs[$0] } }
    }

    func childCount(of parent: Job) -> Int {
        childrenIDs[parent.id]?.count ?? 0
    }

    func visibleTopLevelJobs() -> [Job] {
        let top = topLevelJobs
        guard !searchText.isEmpty else { return top }
        return top.filter { job in
            job.name.localizedCaseInsensitiveContains(searchText)
                || (childrenIDs[job.id] ?? []).contains { childID in
                    indexByID[childID].map { jobs[$0].name.localizedCaseInsensitiveContains(searchText) } ?? false
                }
        }
    }

    func childVisible(_ child: Job, parent: Job) -> Bool {
        if expandedFolderIDs.contains(parent.id) { return true }
        return !searchText.isEmpty && child.name.localizedCaseInsensitiveContains(searchText)
    }

    init() {
        // Fail fast if the linked core and the compiled header disagree
        // about struct layouts (checked against core/include/markdownify.h).
        CoreBridge.verifyLayout()
        applyPersistedSettings()
        #if !os(macOS)
        // Jobs don't survive a launch, so every hardlink left in
        // Imported is orphaned: prune at startup so the directory (and
        // the iCloud backup it is excluded from) doesn't grow forever.
        Self.pruneImportedLinks()
        #endif
        // Speech authorization is deferred to the first audio/video job
        // (see startCore): requesting it at launch would touch the Speech
        // framework for every idle launch.
        #if os(macOS)
        showingInspector = true
        #endif
    }

    /// What the detail pane shows: multiple selections combine;
    /// a selected folder expands to its children.
    var detailJobs: [Job] {
        let picked = selectedJobs
        if picked.count == 1, let f = picked.first, f.isFolder {
            let ch = children(of: f)
            return ch.isEmpty ? picked : ch
        }
        return picked
    }

    func select(_ id: Job.ID?) {
        selectedID = id
        selectedIDs = id.map { [$0] } ?? []
    }

    func setSelection(_ ids: Set<Job.ID>) {
        selectedIDs = ids
        selectedID = jobs.first(where: { ids.contains($0.id) })?.id
    }

    // MARK: - Coalesced publication & structural indexes

    /// Publish a UI update immediately: selection, terminal batches,
    /// adds/removes, anything the user must see without lag.
    func publishNow() {
        publishScheduled = false
        lastPublish = .now
        renderTick &+= 1
    }

    /// Publish at most once per `publishInterval`, with a guaranteed
    /// trailing update. Streaming batches call this, so conversion rate
    /// never drives render rate (100 batches/s -> <= ~7 renders/s).
    private func publishSoon() {
        let elapsed = Date.now.timeIntervalSince(lastPublish)
        if elapsed >= Self.publishInterval {
            publishNow()
            return
        }
        guard !publishScheduled else { return }
        publishScheduled = true
        Task { [weak self] in
            try? await Task.sleep(for: .seconds(Self.publishInterval - elapsed))
            guard let self, self.publishScheduled else { return }
            self.publishNow()
        }
    }

    /// Record one job in every structural index. Callers own the
    /// generation bump: a bulk rebuild bumps once, an append once.
    private func indexStructures(_ job: Job, at index: Int) {
        indexByID[job.id] = index
        if let parent = job.parentID {
            childrenIDs[parent, default: []].append(job.id)
        } else {
            topLevelIDs.append(job.id)
        }
        if let coreID = job.coreJobID { jobIDByCoreID[coreID] = job.id }
    }

    /// Append one job and keep every index in step. All additions go
    /// through here (folder scan, picked files, folders).
    private func indexJob(_ job: Job) {
        indexStructures(job, at: jobs.count)
        jobs.append(job)
        structureGeneration &+= 1
    }

    private func appendJobs(_ newJobs: [Job]) {
        jobs.reserveCapacity(jobs.count + newJobs.count)
        for job in newJobs { indexJob(job) }
    }

    /// Removal is rare; rebuilding the indexes once is cheaper and far
    /// less error-prone than patching every shifted position.
    private func rebuildIndexes() {
        indexByID.removeAll(keepingCapacity: true)
        childrenIDs.removeAll(keepingCapacity: true)
        topLevelIDs.removeAll(keepingCapacity: true)
        jobIDByCoreID.removeAll(keepingCapacity: true)
        for (i, job) in jobs.enumerated() {
            indexStructures(job, at: i)
        }
        structureGeneration &+= 1
    }

    /// Keep raw (as-converted) and displayed output in sync; reflow is
    /// a pure reformat of raw, toggled instantly in either direction.
    /// Runs only when streaming stops (terminal / toggle), never per delta:
    /// aliasing output to rawOutput while appends continue would make
    /// each append copy the whole document.
    private func syncOutput(at index: Int) {
        let showReflowed = jobs[index].reflowed && !jobs[index].isRunning
        jobs[index].output = jobs[index].rawOutput
        jobs[index].outputCount = jobs[index].rawCount
        jobs[index].outputRevision &+= 1
        if showReflowed {
            scheduleHeuristicReflow(jobID: jobs[index].id, raw: jobs[index].rawOutput)
        }
    }

    /// Heuristic reflow off the main actor; result lands only if
    /// the job is still reflowed, still has the same raw text,
    /// and nothing richer (AI) has already replaced the output.
    private func scheduleHeuristicReflow(jobID: Job.ID, raw: String) {
        reflowTasks[jobID]?.cancel()
        let generation = (reflowGeneration[jobID] ?? 0) + 1
        reflowGeneration[jobID] = generation
        reflowTasks[jobID] = Task { [weak self] in
            let result = await Task.detached(priority: .utility) {
                CoreBridge.reflow(raw)
            }.value
            guard let self else { return }
            // Finished (or superseded): drop our entry so a cancelled
            // pass doesn't keep its raw string alive forever. Only if
            // we're still the latest pass for this job.
            if self.reflowGeneration[jobID] == generation {
                self.reflowTasks[jobID] = nil
                self.reflowGeneration[jobID] = nil
            }
            guard !Task.isCancelled,
                  let i = self.indexByID[jobID],
                  self.jobs[i].reflowed,
                  self.jobs[i].rawOutput == raw,
                  self.jobs[i].output == raw
            else { return }
            self.jobs[i].output = result
            self.jobs[i].outputCount = result.count
            self.jobs[i].outputRevision &+= 1
            self.publishNow()
        }
    }

    /// The one post-streaming reflow pipeline: heuristic pass
    /// (detached) underneath, AI pass on top when the mode is AI.
    private func applyReflow(jobID: Job.ID, raw: String) {
        scheduleHeuristicReflow(jobID: jobID, raw: raw)
        applyAIReflow(jobID: jobID, raw: raw)
    }

    func setReflowed(_ on: Bool, jobID: Job.ID) {
        guard let index = indexByID[jobID] else { return }
        jobs[index].reflowed = on
        if on {
            // Show raw instantly; heuristic lands detached, Apple
            // Intelligence replaces it when it answers.
            jobs[index].output = jobs[index].rawOutput
            jobs[index].outputCount = jobs[index].rawCount
            jobs[index].outputRevision &+= 1
            applyReflow(jobID: jobID, raw: jobs[index].rawOutput)
        } else {
            syncOutput(at: index)
        }
        publishNow()
    }

    // Reflow has two independent axes (Settings):
    //  - reflowByDefault: apply to every newly added file?
    //  - reflowMode: which algorithm (heuristic | ai)?
    // Both read their current keys only; an absent key uses the default.
    var reflowByDefault: Bool {
        UserDefaults.standard.object(forKey: "reflowByDefault") as? Bool
            ?? AppDefaults.reflowByDefault
    }

    var reflowMode: String {
        UserDefaults.standard.string(forKey: "reflowMode")
            ?? AppDefaults.reflowMode
    }

    private func applyAIReflow(jobID: Job.ID, raw: String) {
        // The detached heuristic pass (applyReflow) is already queued
        // underneath, so a nil AI result simply leaves it standing.
        if reflowMode != "ai" { return }
        aiReflowTasks[jobID]?.cancel()
        let generation = (aiReflowGeneration[jobID] ?? 0) + 1
        aiReflowGeneration[jobID] = generation
        aiReflowTasks[jobID] = Task { [weak self] in
            let ai = await Reflower.aiReflow(raw)
            guard let self else { return }
            if self.aiReflowGeneration[jobID] == generation {
                self.aiReflowTasks[jobID] = nil
                self.aiReflowGeneration[jobID] = nil
            }
            guard !Task.isCancelled,
                  let i = self.indexByID[jobID],
                  self.jobs[i].reflowed,
                  self.jobs[i].rawOutput == raw else { return }
            if let ai {
                self.jobs[i].output = ai
                self.jobs[i].outputCount = ai.count
                self.jobs[i].outputRevision &+= 1
                self.publishNow()
            }
        }
    }

    /// Entry point that also handles lazy speech authorization: only for
    /// audio/video, only when the classic SFSpeechRecognizer engine is
    /// chosen, and only when TCC can attribute the request safely.
    private func startCore(jobID: Job.ID) {
        guard let i = indexByID[jobID] else { return }
        // SpeechAnalyzer needs no authorization; only the classic
        // SFSpeechRecognizer asks (and only when explicitly chosen).
        if (jobs[i].isAudio || jobs[i].isVideo),
           (UserDefaults.standard.string(forKey: "speechEngine") ?? AppDefaults.speechEngine) == "classic",
           SpeechAuth.canRequestSafely,
           SFSpeechRecognizer.authorizationStatus() == .notDetermined {
            jobs[i].status = "Waiting for speech permission…"
            Task {
                _ = await SpeechAuth.request()
                self.startCoreDirect(jobID: jobID)
            }
            return
        }
        startCoreDirect(jobID: jobID)
    }

    private func startCoreDirect(jobID: Job.ID) {
        // Register the push sink before the job exists so no early
        // event is dropped.
        ensureEventSink()
        guard let i = indexByID[jobID],
              let coreID = CoreBridge.startConversion(path: jobs[i].url.path) else {
            if let i = indexByID[jobID] {
                jobs[i].isRunning = false
                jobs[i].isError = true
                jobs[i].status = "Couldn't start conversion"
                // Nothing will consume this dropped temporary file now.
                cleanupDroppedSource(at: i)
                if let parent = jobs[i].parentID {
                    updateFolderStatus(parent)
                    pumpFolder(parent)
                }
                publishNow()
            }
            return
        }
        jobs[i].coreJobID = coreID
        jobs[i].startedAt = Date()
        jobIDByCoreID[coreID] = jobID
    }

    /// Register the single process-wide push sink once. The box is
    /// retained here (the only strong reference) and the core gets its
    /// opaque pointer; the callback itself only copies the batch into a
    /// Swift snapshot and hops to the MainActor.
    private func ensureEventSink() {
        guard eventSinkBox == nil else { return }
        let box = EventSinkBox { [weak self] batch in
            Task { @MainActor [weak self] in
                self?.applyBatch(batch)
            }
        }
        let retained = Unmanaged.passRetained(box)
        eventSinkBox = retained
        CoreBridge.setEventCallback(eventBatchTrampoline, context: retained.toOpaque())
    }

    /// Tear the sink down at app termination: the core joins its
    /// dispatcher (no callback can run afterwards), and only then is the
    /// context box released. Idempotent, so a second call is a no-op.
    func shutdownEventSink() {
        guard let box = eventSinkBox else { return }
        eventSinkBox = nil
        CoreBridge.clearEventCallback()
        box.release()
    }

    deinit {
        // Last-resort teardown if the termination notification never
        // arrives (JobStore normally lives as long as the app). Safe
        // from any thread: clear joins the dispatcher, and the box is
        // released exactly once because shutdown already nils it out.
        if let box = eventSinkBox {
            CoreBridge.clearEventCallback()
            box.release()
        }
    }

    /// Create a job and start it (top-level files).
    @discardableResult
    private func startOne(_ url: URL, parentID: Job.ID?) -> Job {
        var job = Job(url: url, status: "Starting…", isRunning: true)
        job.parentID = parentID
        job.reflowed = reflowByDefault
        job.importedURL = Self.importedLink(for: url)
        indexJob(job)
        startCore(jobID: job.id)
        return job
    }

    func convert(_ urls: [URL]) {
        var newIDs: [Job.ID] = []
        for url in urls {
            newIDs.append(startOne(url, parentID: nil).id)
        }
        // Batch adds (picker/multi-drop/paste) land fully selected.
        if !newIDs.isEmpty {
            setSelection(Set(newIDs))
        }
        // One publication for the whole batch, not one per file.
        publishNow()
    }

    /// Folder import = grouped in-memory children only. Nothing is
    /// written to disk here: files are walked off the main thread,
    /// become child jobs (converted by the core, text in memory), and
    /// at most 3 run at once (folder pump). Disk writes happen only
    /// at Export time.
    func convertFolder(input: URL) {
        var folderJob = Job(url: input, status: "Converting folder…", isRunning: true)
        folderJob.isFolder = true
        folderJob.importedURL = Self.importedLink(for: input)
        indexJob(folderJob)
        expandedFolderIDs.insert(folderJob.id)
        select(folderJob.id)
        publishNow()
        let folderID = folderJob.id
        let reflowOn = reflowByDefault
        // Snapshot the import root on the main actor; the detached walk
        // below only needs the path string.
        let importedRootPath = Self.importedRoot?.path

        folderScanTasks[folderID] = Task.detached(priority: .userInitiated) { [weak self] in
            #if !os(macOS)
            // A folder dragged in from another app is security-scoped:
            // it is only readable while the scope is held, so hold it
            // across the walk (importIntoDocuments already copies picks
            // into our sandbox, but drops don't go through that).
            let scoped = input.startAccessingSecurityScopedResource()
            defer { if scoped { input.stopAccessingSecurityScopedResource() } }
            #endif
            let files: [URL] = {
                let fm = FileManager.default
                // Packages (.app, .rtfd, …) are single documents, not
                // trees; and only regular files become jobs (a
                // directory whose name looks supported isn't a file).
                let enumerator = fm.enumerator(
                    at: input,
                    includingPropertiesForKeys: [.isRegularFileKey],
                    options: [.skipsHiddenFiles, .skipsPackageDescendants])
                var collected: [URL] = []
                while let url = enumerator?.nextObject() as? URL {
                    if Task.isCancelled { break }
                    let isFile = (try? url.resourceValues(forKeys: [.isRegularFileKey]))?.isRegularFile ?? false
                    if isFile { collected.append(url) }
                }
                collected.sort { $0.path < $1.path }
                return collected
            }()

            // The core owns classification (extension + magic bytes),
            // so the walk asks it per file instead of keeping a second
            // table here that drifts. md_scan_folder is deliberately
            // not used: this walk must stay cancellable (removeJob
            // cancels it) and skip package descendants (.rtfd, .app),
            // which the core walk does not.
            let scanned: [(url: URL, fileClass: CoreFileClass)] = files.map {
                ($0, CoreBridge.classify(path: $0.path))
            }

            let relName: @Sendable (URL) -> String = { file in
                file.path.hasPrefix(input.path)
                    ? String(file.path.dropFirst(input.path.count)).trimmingCharacters(in: CharacterSet(charactersIn: "/"))
                    : file.lastPathComponent
            }
            let importedLink: @Sendable (URL) -> URL? = { file in
                guard let root = importedRootPath, file.path.hasPrefix(root + "/") else { return nil }
                return file
            }
            #if !os(macOS)
            // The scope above is released when this walk ends, so a job
            // that keeps the picked path would later convert from an
            // unreadable URL. Materialize each supported file into
            // Imported now (hardlink, else copy); unsupported files become
            // skipped rows and never need their bytes.
            let materializeImport: @Sendable (URL) -> URL? = { file in
                Self.needsImport(file) ? Self.materializeImport(file) : nil
            }
            #endif
            // Build the complete Jobs here, on the detached walk (stat,
            // byte formatting and classification are the expensive part),
            // then hand the finished array to the main actor once.
            let children: [Job] = scanned.map { file, fileClass in
                var source = file
                #if !os(macOS)
                if fileClass.supported, let imported = materializeImport(file) {
                    source = imported
                }
                #endif
                var child: Job
                if fileClass.supported {
                    child = Job(url: source, status: "Queued", fileClass: fileClass)
                    child.reflowed = reflowOn
                    child.pendingStart = true
                } else {
                    child = Job(url: file, status: "Skipped · unsupported type", fileClass: fileClass)
                    child.isSkipped = true
                    child.output = "Skipped · unsupported type."
                    child.rawOutput = child.output
                    child.outputCount = child.output.count
                    child.rawCount = child.rawOutput.count
                }
                child.parentID = folderID
                child.importedURL = importedLink(source)
                child.displayName = relName(file)
                return child
            }
            #if !os(macOS)
            // A picker-copied folder is a throwaway tree we own. Drop it
            // once every supported child reads from Imported (a failed
            // materialization keeps its source, so keep the tree then).
            if Self.isOwnedPickerCopy(input),
               children.allSatisfy({ !$0.fileClass.supported || $0.importedURL != nil }) {
                try? FileManager.default.removeItem(at: input)
                Self.pruneEmptyPickerParents(of: input)
            }
            #endif
            await MainActor.run {
                guard let self, self.indexByID[folderID] != nil else { return }
                self.folderScanTasks[folderID] = nil
                self.appendJobs(children)
                self.updateFolderStatus(folderID)
                self.pumpFolder(folderID)
                self.publishNow()
            }
        }
    }

    /// Start every queued folder child; the CORE scheduler throttles
    /// by category+size (speech/OCR/PDF serialize when big, small
    /// files run in parallel up to the total cap). Excess jobs sit in
    /// the core queue and report "Queued" through their batch phase.
    private func pumpFolder(_ folderID: Job.ID) {
        guard let fi = indexByID[folderID], !jobs[fi].isPaused else { return }
        // Re-check live state per child: a failed start recurses back into
        // this function, so the snapshot taken above may already be stale
        // for later children (starting one twice would duplicate its job).
        for child in children(of: jobs[fi]) {
            guard let ci = indexByID[child.id],
                  jobs[ci].pendingStart, !jobs[ci].isPaused else { continue }
            jobs[ci].pendingStart = false
            jobs[ci].isRunning = true
            jobs[ci].status = "Starting…"
            startCore(jobID: child.id)
        }
        updateFolderStatus(folderID)
        publishSoon()
    }

    /// Pause: park the core (checkpointable) or cancel it, keeping the
    /// partial output; resumable.
    func pauseJob(_ id: Job.ID) {
        guard let i = indexByID[id] else { return }
        defer { publishSoon() }
        if jobs[i].isFolder {
            jobs[i].isPaused = true
            for child in children(of: jobs[i]) where child.isRunning {
                pauseJob(child.id)
            }
            updateFolderStatus(id)
            return
        }
        jobs[i].isPaused = true
        jobs[i].isRunning = false
        jobs[i].status = jobs[i].isCheckpointable ? "Paused" : "Stopped"
        // Speech cancel propagates via the core cancel flag (the
        // shim's watchdog calls md_speech_cancel in-process).
        if let cid = jobs[i].coreJobID {
            if jobs[i].isCheckpointable {
                CoreBridge.pause(jobID: cid)
            } else {
                CoreBridge.cancel(jobID: cid)
            }
        }
        if let parent = jobs[i].parentID {
            updateFolderStatus(parent)
        }
    }

    /// Resume: pending children start; interrupted jobs restart the
    /// conversion (streamed output replaces the partial at first delta).
    func resumeJob(_ id: Job.ID) {
        guard let i = indexByID[id] else { return }
        defer { publishSoon() }
        // Smart bulk resume: leave already-running and already-done
        // jobs alone; restarting a finished job would wipe its output
        // at the first new delta.
        if jobs[i].isRunning || jobs[i].phase == .done {
            jobs[i].isPaused = false
            return
        }
        if jobs[i].isFolder {
            jobs[i].isPaused = false
            // Paused children restart (already-started ones re-run from
            // the beginning; queued ones simply start via the pump).
            for child in children(of: jobs[i]) where child.isPaused {
                resumeJob(child.id)
            }
            pumpFolder(id)
            updateFolderStatus(id)
            return
        }
        jobs[i].isPaused = false
        jobs[i].isRunning = true
        if jobs[i].pendingStart {
            jobs[i].pendingStart = false
            jobs[i].status = "Starting…"
            startCore(jobID: id)
        } else if jobs[i].isCheckpointable, let cid = jobs[i].coreJobID {
            jobs[i].status = "Converting…"
            // The sink keeps delivering this job's batches; the core
            // resumes exactly where it parked.
            CoreBridge.resume(jobID: cid)
        } else {
            jobs[i].resumeClearOnDelta = true
            jobs[i].status = "Resuming…"
            // Retire the cancelled core job before starting a new one.
            // Any in-flight batch for it now fails the core-id lookup
            // instead of applying stale output or a stale terminal.
            if let retiredID = jobs[i].coreJobID { jobIDByCoreID[retiredID] = nil }
            jobs[i].coreJobID = nil
            startCore(jobID: id)
        }
        if let parent = jobs[i].parentID {
            updateFolderStatus(parent)
        }
    }

    func togglePause(_ id: Job.ID) {
        guard let index = indexByID[id] else { return }
        let job = jobs[index]
        if job.isRunning || job.pendingStart {
            pauseJob(id)
        } else if job.isPaused {
            resumeJob(id)
        }
    }

    private func updateFolderStatus(_ folderID: Job.ID) {
        guard let fi = indexByID[folderID] else { return }
        let kids = children(of: jobs[fi])
        // One pass: this runs on every child completion, so separate
        // filters over the same array would be a real O(n²).
        var running = 0, pending = 0, terminal = 0
        for kid in kids {
            if kid.isRunning && !kid.isPaused { running += 1 }
            if kid.pendingStart && !kid.isPaused { pending += 1 }
            if !kid.isRunning && !kid.pendingStart && !kid.isPaused { terminal += 1 }
        }
        let total = kids.count
        jobs[fi].percent = total == 0 ? nil : Float(terminal) / Float(total) * 100
        jobs[fi].isRunning = running > 0 || pending > 0
        if jobs[fi].isPaused {
            jobs[fi].status = "Paused"
        } else if running > 0 || pending > 0 {
            jobs[fi].status = "Converting… \(terminal)/\(total)"
        } else {
            // Idle: no terminal summary. The row shows the child count
            // in its trailing badge, and Copy/Save act on the children.
            jobs[fi].status = ""
        }
    }

    /// MainActor entry point for one sink batch. The sink is global, so
    /// the job is resolved by its core id (several jobs interleave).
    private func applyBatch(_ batch: CoreBatchSnapshot) {
        let coreID = batch.jobID
        guard let jobID = jobIDByCoreID[coreID], let index = indexByID[jobID] else {
            // Removed, or superseded by a restart (the job now carries a
            // newer core id). A terminal batch still frees core state.
            if batch.isTerminal {
                CoreBridge.forget(jobID: coreID)
            }
            return
        }
        // Streaming batches publish at the coalesced cadence; terminal
        // ones publish immediately (Done/Failed must be visible at once).
        defer {
            if batch.isTerminal { publishNow() } else { publishSoon() }
        }

        if jobs[index].startedAt == nil { jobs[index].startedAt = Date() }
        let startedAt = jobs[index].startedAt ?? Date()
        for event in batch.events {
            switch CoreEventKind(rawValue: event.type) {
            case .progress:
                if let phase = event.phase, jobs[index].phase != phase {
                    jobs[index].phase = phase
                }
                if jobs[index].isPaused {
                    // Frozen: keep "Paused" instead of flipping back
                    // to a running phase from a still-finishing engine.
                    break
                }
                // Equality guards: array-element mutation copies the
                // Job struct and re-diffs views even for identical
                // values, and volatile speech progress fires many
                // times a second.
                if jobs[index].percent != event.percent {
                    jobs[index].percent = event.percent
                }
                if jobs[index].log.isEmpty {
                    jobs[index].log.append("Started · \(jobs[index].kindLabel.lowercased())")
                }
                // The core decides what belongs in the Activity log;
                // the host only applies its display cap. Only engine
                // milestones carry a duration, and only a long one is
                // worth showing.
                if event.loggable, let message = event.message {
                    let line = event.durationMs >= 1000
                        ? "\(message) · \(formatElapsed(event.durationMs))"
                        : message
                    jobs[index].log.append(line)
                    if jobs[index].log.count > Self.maxLogLines {
                        jobs[index].log.removeFirst(jobs[index].log.count - Self.maxLogLines)
                    }
                }
            case .outputDelta:
                if let text = event.text {
                    if jobs[index].isPaused {
                        // Paused: preview stays frozen at pause point;
                        // late deltas from a finishing engine are dropped.
                        break
                    }
                    if jobs[index].resumeClearOnDelta {
                        jobs[index].rawOutput = ""
                        jobs[index].rawCount = 0
                        jobs[index].resumeClearOnDelta = false
                    }
                    // Append in place and keep the grapheme count
                    // incrementally. Never alias output to raw here:
                    // aliasing would make each append COW-copy the
                    // whole document. displayOutput shows raw directly.
                    jobs[index].rawOutput += text
                    jobs[index].rawCount += text.count
                }
            default:
                break
            }
        }

        // Per-job view from the core: phase label, detail, engine, words.
        if jobs[index].phase != batch.phase { jobs[index].phase = batch.phase }
        if !jobs[index].isPaused, jobs[index].status != batch.phase.label {
            jobs[index].status = batch.phase.label
        }
        if jobs[index].statusDetail != batch.statusDetail {
            jobs[index].statusDetail = batch.statusDetail
        }
        // Keep the core's engine identity as-is: the label is only shown
        // when the core supplied one (the default built-in engine supplies
        // none), and the kind gives it a stable prefix. Both arrive
        // together on the engine event, so an unlabeled batch is a no-op.
        if let label = batch.engineLabel {
            if jobs[index].engineKind != batch.engineKind {
                jobs[index].engineKind = batch.engineKind
            }
            if jobs[index].engineLabel != label {
                jobs[index].engineLabel = label
            }
        }

        switch CoreJobState(rawValue: batch.state) {
        case .queued, .running:
            break
        case .succeeded:
            // Core finished this job, even if the user paused it
            // while in flight. Accept the full output and
            // mark Done: freezing it as "Paused" would exit delivery
            // and make resume restart a completed job from scratch
            // (or hang checkpointable resume).
            jobs[index].isPaused = false
            jobs[index].isRunning = false
            jobs[index].pendingStart = false
            if let finalText = batch.output {
                // Length compare first (O(1)); the full compare only runs
                // when the lengths agree.
                if jobs[index].rawOutput.utf8.count != finalText.utf8.count
                    || jobs[index].rawOutput != finalText {
                    jobs[index].rawOutput = finalText
                }
            }
            // One exact count at terminal: the log prints characters and
            // incremental counts can drift at grapheme-cluster boundaries.
            jobs[index].rawCount = jobs[index].rawOutput.count
            if jobs[index].reflowed {
                // Single markdown pass after streaming ends: show raw
                // now, one reflow pass (AI, else heuristic) when it
                // answers.
                if jobs[index].output != jobs[index].rawOutput {
                    jobs[index].output = jobs[index].rawOutput
                    jobs[index].outputRevision &+= 1
                }
                jobs[index].outputCount = jobs[index].rawCount
                applyReflow(jobID: jobID, raw: jobs[index].rawOutput)
            } else if batch.output != nil {
                // Re-share raw into output once streaming is over. Doing
                // this while running is the COW trap; at terminal no
                // more appends follow (a resume clears raw first).
                syncOutput(at: index)
            }
            cleanupDroppedSource(at: index)
            jobs[index].percent = 100
            jobs[index].status = CoreJobPhase.done.label
            jobs[index].wordCount = batch.wordCount
            jobs[index].log.append(
                "Finished in \(formatElapsed(elapsedMilliseconds(since: startedAt)))"
            )
            if jobs[index].log.count > Self.maxLogLines {
                jobs[index].log.removeFirst(jobs[index].log.count - Self.maxLogLines)
            }
            if let parent = jobs[index].parentID {
                updateFolderStatus(parent)
                pumpFolder(parent)
            }
            jobs[index].coreJobID = nil
            jobIDByCoreID[coreID] = nil
            CoreBridge.forget(jobID: coreID)
            return
        case .failed:
            jobs[index].isRunning = false
            jobs[index].pendingStart = false
            jobs[index].isError = true
            jobs[index].status = CoreJobPhase.failed.label
            let detail = batch.statusDetail
                ?? batch.events.last(where: { $0.type == CoreEventKind.failed.rawValue })?.error
            // Assign even when nil: a failed job with no error detail must
            // not keep showing the last progress line as if it were one.
            if jobs[index].statusDetail != detail {
                jobs[index].statusDetail = detail
            }
            jobs[index].log.append(
                "\(detail ?? "Conversion failed") · \(formatElapsed(elapsedMilliseconds(since: startedAt)))"
            )
            if jobs[index].log.count > Self.maxLogLines {
                jobs[index].log.removeFirst(jobs[index].log.count - Self.maxLogLines)
            }
            // Show everything that streamed before the failure.
            jobs[index].rawCount = jobs[index].rawOutput.count
            jobs[index].output = jobs[index].rawOutput
            jobs[index].outputCount = jobs[index].rawCount
            jobs[index].outputRevision &+= 1
            cleanupDroppedSource(at: index)
            if let parent = jobs[index].parentID {
                updateFolderStatus(parent)
                pumpFolder(parent)
            }
            jobs[index].coreJobID = nil
            jobIDByCoreID[coreID] = nil
            CoreBridge.forget(jobID: coreID)
            return
        case .cancelled:
            jobs[index].isRunning = false
            jobs[index].pendingStart = false
            jobs[index].status = jobs[index].isPaused
                ? (jobs[index].isCheckpointable ? "Paused" : "Stopped")
                : CoreJobPhase.cancelled.label
            jobs[index].rawCount = jobs[index].rawOutput.count
            jobs[index].output = jobs[index].rawOutput
            jobs[index].outputCount = jobs[index].rawCount
            jobs[index].outputRevision &+= 1
            // Keep the imported source while the job can still resume:
            // a paused row (checkpointable resume, or a restart) converts
            // from the same URL again. Only a finished cancel owns cleanup.
            if !jobs[index].isPaused {
                cleanupDroppedSource(at: index)
            }
            if let parent = jobs[index].parentID {
                updateFolderStatus(parent)
                pumpFolder(parent)
            }
            // A paused checkpointable job keeps its core id so resume's
            // batches still resolve; the core must keep the job too, or
            // resume fails with MD_ERR_UNKNOWN_JOB (forget removes it and
            // unpauses it). Everything else is finished and can be forgotten.
            if jobs[index].isPaused && jobs[index].isCheckpointable {
                // Still parked in the core, resumable in place.
            } else {
                jobs[index].coreJobID = nil
                jobIDByCoreID[coreID] = nil
                CoreBridge.forget(jobID: coreID)
            }
            return
        default:
            break
        }
    }

    func beginSingleExport() {
        guard let selected else { return }
        exportName = selected.url.deletingPathExtension().lastPathComponent + ".md"
        showingExporter = true
    }

    /// File-exporter completion: a discrete status change that must be
    /// published even though `jobs` is deliberately not @Published.
    func markSaved() {
        guard let i = selectedIndex else { return }
        // A successful re-export clears an earlier export error so the
        // row stops showing a stale failure; a conversion error is kept.
        let wasExportFailure = jobs[i].status == "Export failed"
        jobs[i].status = "Saved"
        if wasExportFailure {
            jobs[i].isError = false
            jobs[i].statusDetail = nil
        }
        publishNow()
    }

    /// A write failed: the affected rows must not look saved, so surface
    /// the error on them instead of swallowing it.
    func markExportFailed(_ error: Error, jobIDs: [Job.ID]) {
        for id in jobIDs {
            guard let i = indexByID[id] else { continue }
            jobs[i].status = "Export failed"
            jobs[i].statusDetail = error.localizedDescription
            jobs[i].isError = true
        }
        publishNow()
    }

    func copySelectionToClipboard() { copyJobs(selectedJobs) }

    func exportSingle(_ job: Job) {
        select(job.id)
        beginSingleExport()
    }

    /// Right-click targets: the whole multi-selection if the clicked
    /// row belongs to it, otherwise just the clicked row.
    func contextTargets(for job: Job) -> [Job] {
        let picked = selectedJobs
        if selectedIDs.contains(job.id), picked.count > 1 {
            return picked
        }
        return [job]
    }

    func setReflowedForJobs(_ jobs: [Job], on: Bool) {
        for job in jobs {
            setReflowed(on, jobID: job.id)
        }
    }

    /// Pasted/dropped payloads live as temporary files with the full
    /// bytes — delete them once the job is done/removed so neither
    /// RAM nor disk accumulates raw copies. Real picked files
    /// (outside MarkdownifyDrops) are never touched.
    private func deleteTempDropFile(at url: URL) {
        guard url.path.contains("/MarkdownifyDrops/") else { return }
        let fm = FileManager.default
        try? fm.removeItem(at: url)
        // Each drop gets its own subdir; prune it (and any empty parent
        // below the root) so the temporary tree doesn't accumulate husks.
        var dir = url.deletingLastPathComponent()
        while dir.path.contains("/MarkdownifyDrops/"),
              (try? fm.contentsOfDirectory(atPath: dir.path))?.isEmpty == true {
            try? fm.removeItem(at: dir)
            dir = dir.deletingLastPathComponent()
        }
    }

    /// Root of the iOS import directory (hardlinked/copied picks).
    /// Only files under it may ever be deleted by this store.
    nonisolated private static let importedRoot: URL? = {
        FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first?
            .appendingPathComponent("Imported", isDirectory: true)
    }()

    /// The durable import link for `url`, if it is one.
    private static func importedLink(for url: URL) -> URL? {
        guard let root = importedRoot,
              url.path.hasPrefix(root.path + "/") else { return nil }
        return url
    }

    /// Delete an import link (never a real picked file). The link is
    /// ours and outlives conversion: the job still previews (and can
    /// restart) from it until it is removed, so only removeJob and the
    /// launch prune delete it.
    private func deleteImportedLink(at url: URL?) {
        guard let url, let root = Self.importedRoot,
              url.path.hasPrefix(root.path + "/") else { return }
        try? FileManager.default.removeItem(at: url)
    }

    private func cleanupDroppedSource(at index: Int) {
        // Only the throwaway drop copy is cleaned once conversion ends.
        // The Imported link is the job's durable source (the inspector
        // preview decodes job.url later): keep it until removeJob.
        deleteTempDropFile(at: jobs[index].url)
    }

    func removeJobs(_ ids: [Job.ID]) {
        for id in ids {
            removeJob(id)
        }
    }

    func removeJob(_ id: Job.ID) {
        // Closing a file stops its parsing: cancel core work (and any
        // in-flight reflow) for it and, for folders, every child.
        let targets = jobs.filter { $0.id == id || $0.parentID == id }
        for target in targets {
            if let cid = target.coreJobID {
                CoreBridge.cancel(jobID: cid)
                CoreBridge.forget(jobID: cid)
            }
            deleteTempDropFile(at: target.url)
            deleteImportedLink(at: target.importedURL)
            folderScanTasks[target.id]?.cancel()
            folderScanTasks[target.id] = nil
            reflowTasks[target.id]?.cancel()
            reflowTasks[target.id] = nil
            reflowGeneration[target.id] = nil
            aiReflowTasks[target.id]?.cancel()
            aiReflowTasks[target.id] = nil
            aiReflowGeneration[target.id] = nil
        }
        // Removing a folder removes its grouped children too.
        let removedIDs = Set(targets.map(\.id))
        jobs.removeAll { removedIDs.contains($0.id) }
        rebuildIndexes()
        selectedIDs.subtract(removedIDs)
        expandedFolderIDs.remove(id)
        if let selectedID, removedIDs.contains(selectedID) {
            self.selectedID = jobs.first(where: { selectedIDs.contains($0.id) })?.id
        }
        publishNow()
    }

    func toggleExpanded(_ id: Job.ID) {
        if expandedFolderIDs.contains(id) {
            expandedFolderIDs.remove(id)
        } else {
            expandedFolderIDs.insert(id)
        }
    }

    func selectAll() {
        setSelection(Set(jobs.filter { !$0.isFolder }.map(\.id)))
    }

    func reveal(_ job: Job) {
        #if os(macOS)
        NSWorkspace.shared.activateFileViewerSelecting([job.url])
        #endif
    }

    func exportJobs(_ picked: [Job], to folder: URL) {
        let ids = picked.map(\.id)
        Task.detached(priority: .userInitiated) { [weak self] in
            let fm = FileManager.default
            // The destination comes from a system picker (fileImporter /
            // NSOpenPanel): on iOS it is security-scoped and only writable
            // while access is held. Hold it across the whole write loop.
            let scoped = folder.startAccessingSecurityScopedResource()
            defer { if scoped { folder.stopAccessingSecurityScopedResource() } }
            // Case-insensitive: APFS is by default, so Foo.md and
            // foo.md are the same file on disk.
            var used = Set<String>()
            do {
                try fm.createDirectory(at: folder, withIntermediateDirectories: true)
                for job in picked {
                    // Keep each job's relative name (folder children
                    // carry their subpath), so same-stem siblings from
                    // different directories never collide.
                    let base = (job.name as NSString).deletingPathExtension
                    var name = "\(base).md"
                    var suffix = 2
                    // Same stem (a.txt + a.pdf, or a flattened walk):
                    // never silently overwrite an earlier export.
                    while !used.insert(name.lowercased()).inserted {
                        name = "\(base)-\(suffix).md"
                        suffix += 1
                    }
                    let mdURL = folder.appendingPathComponent(name)
                    try fm.createDirectory(
                        at: mdURL.deletingLastPathComponent(),
                        withIntermediateDirectories: true)
                    try job.displayOutput.write(to: mdURL, atomically: true, encoding: .utf8)
                }
            } catch {
                // A failed write must not look like success: report it
                // on the affected rows.
                await MainActor.run {
                    self?.markExportFailed(error, jobIDs: ids)
                }
            }
        }
    }

    /// Remote URLs (dropped/pasted links): download to a temporary file,
    /// then treat it exactly like a picked local file.
    func downloadAndHandle(_ urls: [URL]) {
        for url in urls {
            Task {
                do {
                    // Download to a file instead of buffering Data:
                    // remote files can be arbitrarily large and the
                    // converter only needs a path.
                    let (downloaded, _) = try await URLSession.shared.download(from: url)
                    let ext = url.pathExtension.isEmpty ? "html" : url.pathExtension.lowercased()
                    let dir = FileManager.default.temporaryDirectory
                        .appendingPathComponent("MarkdownifyDrops/\(UUID().uuidString)", isDirectory: true)
                    try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
                    let stem = url.deletingPathExtension().lastPathComponent
                        .replacingOccurrences(of: "/", with: "-")
                    let temporary = dir.appendingPathComponent("\(stem.isEmpty ? "download" : stem).\(ext)")
                    try FileManager.default.moveItem(at: downloaded, to: temporary)
                    handlePicked([temporary])
                } catch {
                    let note = "Could not download \(url.absoluteString): \(error.localizedDescription)"
                    if let temporary = AppDropDelegate.tempFile(
                        data: Data(note.utf8), suggestedExt: "txt") {
                        handlePicked([temporary])
                    }
                }
            }
        }
    }

    /// Menu-bar paste entry point (⌘V itself goes through
    /// onPasteCommand so text-field paste keeps working): reads the
    /// clipboard directly — copied files (real paths), screenshots
    /// (PNG/TIFF data), or a pasted URL.
    func pasteFromClipboard() {
        #if os(macOS)
        let pb = NSPasteboard.general
        if let urls = pb.readObjects(forClasses: [NSURL.self], options: nil) as? [URL], !urls.isEmpty {
            handlePicked(urls)
            return
        }
        if let data = pb.data(forType: .png),
           let temporary = AppDropDelegate.tempFile(data: data, suggestedExt: "png") {
            handlePicked([temporary])
            return
        }
        if let data = pb.data(forType: .tiff),
           let temporary = AppDropDelegate.tempFile(data: data, suggestedExt: "tiff") {
            handlePicked([temporary])
            return
        }
        if let str = pb.string(forType: .string) {
            let trimmed = str.trimmingCharacters(in: .whitespacesAndNewlines)
            if let url = URL(string: trimmed), url.scheme == "http" || url.scheme == "https" {
                downloadAndHandle([url])
            }
        }
        #else
        // Pasteboard bytes as-is; a UIImage round-trip re-encodes the
        // whole bitmap. Re-encode only when no encoded form exists, and
        // then cap the pixel size so a screenshot paste stays sane.
        func cappedPNG(_ image: UIImage, maxPixel: CGFloat = 2048) -> Data? {
            let size = image.size
            let longest = max(size.width, size.height)
            guard longest > maxPixel, longest > 0 else { return image.pngData() }
            let scale = maxPixel / longest
            let target = CGSize(width: size.width * scale, height: size.height * scale)
            let format = UIGraphicsImageRendererFormat.default()
            format.scale = 1
            return UIGraphicsImageRenderer(size: target, format: format).pngData { _ in
                image.draw(in: CGRect(origin: .zero, size: target))
            }
        }
        let pb = UIPasteboard.general
        if pb.hasURLs, let url = pb.url {
            downloadAndHandle([url])
        } else if pb.hasImages {
            if let data = pb.data(forPasteboardType: UTType.png.identifier)
                ?? pb.data(forPasteboardType: UTType.jpeg.identifier) {
                let ext = data.starts(with: [0xff, 0xd8, 0xff]) ? "jpg" : "png"
                if let temporary = AppDropDelegate.tempFile(data: data, suggestedExt: ext) {
                    handlePicked([temporary])
                }
            } else if let image = pb.image, let data = cappedPNG(image),
                      let temporary = AppDropDelegate.tempFile(data: data, suggestedExt: "png") {
                handlePicked([temporary])
            }
        } else if pb.hasStrings, let str = pb.string {
            let trimmed = str.trimmingCharacters(in: .whitespacesAndNewlines)
            if let url = URL(string: trimmed), url.scheme == "http" || url.scheme == "https" {
                downloadAndHandle([url])
            }
        }
        #endif
    }

    /// Keep one spelling for category keys: the core and Android read
    /// snake_case (cat_document…), so any camelCase value (catDocument…)
    /// is moved to the shared key and the camelCase entry dropped.
    private static func normalizeCategoryKeys() {
        let defaults = UserDefaults.standard
        for category in AppDefaults.categories {
            let camelCase = "cat" + category.capitalized
            guard let value = defaults.object(forKey: camelCase) else { continue }
            let key = "cat_" + category
            if defaults.object(forKey: key) == nil {
                defaults.set(value, forKey: key)
            }
            defaults.removeObject(forKey: camelCase)
        }
    }

    /// Push persisted Settings values into the core. Engine modes
    /// are core-side switches; category/enrichment switches apply
    /// immediately and at launch.
    func applyPersistedSettings() {
        Self.normalizeCategoryKeys()
        for category in AppDefaults.categories {
            let key = "cat_" + category
            let enabled = UserDefaults.standard.object(forKey: key) as? Bool ?? true
            CoreBridge.setCategoryEnabled(category, enabled)
        }
        let enrichPDF = UserDefaults.standard.object(forKey: "enrichPDF") as? Bool ?? true
        CoreBridge.setFormatEnrichment("pdf", enrichPDF)
        let enrichOffice = UserDefaults.standard.object(forKey: "enrichOffice") as? Bool ?? true
        CoreBridge.setFormatEnrichment("office", enrichOffice)
        CoreBridge.setFormatEnrichment("pdfmeta", UserDefaults.standard.object(forKey: "enrichPDFMeta") as? Bool ?? true)
        CoreBridge.setFormatEnrichment("media", UserDefaults.standard.object(forKey: "enrichMedia") as? Bool ?? true)
        CoreBridge.setOCREngineMode(
            UserDefaults.standard.string(forKey: "ocrEngine") ?? AppDefaults.ocrEngine)
        CoreBridge.setSpeechEngineMode(
            UserDefaults.standard.string(forKey: "speechEngine") ?? AppDefaults.speechEngine)
        CoreBridge.setParserEngine("richtext",
            UserDefaults.standard.string(forKey: "richTextEngine") ?? AppDefaults.richTextEngine)
        CoreBridge.setParserEngine("pdf",
            UserDefaults.standard.string(forKey: "pdfEngine") ?? AppDefaults.pdfEngine)
        CoreBridge.setParserEngine("video",
            UserDefaults.standard.string(forKey: "videoEngine") ?? AppDefaults.videoEngine)
        CoreBridge.setParserEngine("detect",
            UserDefaults.standard.string(forKey: "detectMode") ?? AppDefaults.detectMode)
        CoreBridge.setParserEngine("unknown",
            UserDefaults.standard.string(forKey: "unknownEngine") ?? AppDefaults.unknownEngine)
    }

    func setParserEngine(_ kind: String, _ mode: String) {
        CoreBridge.setParserEngine(kind, mode)
    }

    func setOCREngine(_ mode: String) {
        CoreBridge.setOCREngineMode(mode)
    }

    func setSpeechEngine(_ mode: String) {
        // Speech goes through the core's statically linked shim;
        // the mode switch is entirely core-side.
        CoreBridge.setSpeechEngineMode(mode)
    }

    func copyJobs(_ picked: [Job]) {
        guard !picked.isEmpty else { return }
        // Multi-file copies carry filename headers so the pasted
        // bundle stays attributable (LLM context, notes); a single
        // file copies as plain markdown, unchanged.
        let text = picked.count == 1
            ? picked[0].displayOutput
            : picked.map { "## \($0.name)\n\n\($0.displayOutput)" }
                .joined(separator: "\n\n---\n\n")
        #if os(macOS)
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(text, forType: .string)
        #else
        UIPasteboard.general.string = text
        #endif
    }

    #if !os(macOS)
    /// A picker copy is a throwaway file the system handed us in Inbox
    /// or our own temporary directory. We own it, so it may be deleted once
    /// its bytes live in Imported.
    nonisolated private static func isOwnedPickerCopy(_ url: URL) -> Bool {
        let path = url.path
        let tmp = NSTemporaryDirectory()
        if path.hasPrefix(tmp.hasSuffix("/") ? tmp : tmp + "/") { return true }
        if let docs = FileManager.default.urls(for: .documentDirectory, in: .userDomainMask).first {
            let inbox = docs.appendingPathComponent("Inbox", isDirectory: true).path + "/"
            if path.hasPrefix(inbox) { return true }
        }
        return false
    }

    /// Prune now-empty Inbox/tmp subdirectories left behind by a removed
    /// picker copy. The roots themselves are never removed.
    nonisolated private static func pruneEmptyPickerParents(of url: URL) {
        let fm = FileManager.default
        let tmp = NSTemporaryDirectory()
        var roots = [tmp.hasSuffix("/") ? tmp : tmp + "/"]
        if let docs = fm.urls(for: .documentDirectory, in: .userDomainMask).first {
            roots.append(docs.appendingPathComponent("Inbox", isDirectory: true).path + "/")
        }
        var dir = url.deletingLastPathComponent()
        while roots.contains(where: { dir.path.hasPrefix($0) }),
              (try? fm.contentsOfDirectory(atPath: dir.path))?.isEmpty == true {
            try? fm.removeItem(at: dir)
            dir = dir.deletingLastPathComponent()
        }
    }

    /// True when `url` must be materialized into Imported for its job to
    /// outlive the security scope: external files and picker copies, but
    /// not our own links or files already living in our sandbox.
    nonisolated private static func needsImport(_ url: URL) -> Bool {
        let path = url.path
        if let root = importedRoot, path.hasPrefix(root.path + "/") { return false }
        if isOwnedPickerCopy(url) { return true }
        let fm = FileManager.default
        if let docs = fm.urls(for: .documentDirectory, in: .userDomainMask).first,
           path.hasPrefix(docs.path) { return false }
        if let support = fm.urls(for: .applicationSupportDirectory, in: .userDomainMask).first,
           path.hasPrefix(support.path) { return false }
        return true
    }

    /// Materialize one file into Imported while its scope is held:
    /// hardlink first (same inode, no extra bytes), copy only when the
    /// source volume/provider cannot link.
    nonisolated private static func materializeImport(_ url: URL) -> URL? {
        let fm = FileManager.default
        guard let inbox = importedRoot else { return nil }
        try? fm.createDirectory(at: inbox, withIntermediateDirectories: true)
        var dest = inbox.appendingPathComponent(url.lastPathComponent)
        if fm.fileExists(atPath: dest.path) {
            let ext = url.pathExtension
            let stem = url.deletingPathExtension().lastPathComponent
            let unique = UUID().uuidString.prefix(8)
            let name = ext.isEmpty ? "\(stem)-\(unique)" : "\(stem)-\(unique).\(ext)"
            dest = inbox.appendingPathComponent(name)
        }
        do {
            try fm.linkItem(at: url, to: dest)
            return dest
        } catch {
            do {
                try fm.copyItem(at: url, to: dest)
                return dest
            } catch {
                print("Markdownify: import failed for \(url.path), using picked URL: \(error)")
                return nil
            }
        }
    }

    /// iOS document-picker URLs are security-scoped copies in a temporary
    /// import directory: readable only while access is started, and
    /// purgeable by the system. Give each picked FILE a durable path
    /// by HARDLINKING it (linkItem: same inode, zero extra data
    /// blocks on APFS — never a byte copy) into Library/Application
    /// Support/Imported — invisible in Files, unlike Documents.
    /// If linking fails (cross-volume/provider), copy it into the
    /// sandbox instead: the picked URL stops being readable the
    /// moment this function's security scope ends. Folders are left to
    /// convertFolder, which walks them under the same scope and only
    /// materializes the files that become jobs.
    private static func importIntoDocuments(_ urls: [URL]) -> [URL] {
        let fm = FileManager.default
        guard let appSupport = fm.urls(for: .applicationSupportDirectory, in: .userDomainMask).first,
              let docs = fm.urls(for: .documentDirectory, in: .userDomainMask).first else {
            return urls
        }
        let inbox = appSupport.appendingPathComponent("Imported", isDirectory: true)
        try? fm.createDirectory(at: inbox, withIntermediateDirectories: true)
        // Links are byte-free but still user data in Application
        // Support: keep them out of iCloud/iTunes backups (they can be
        // recreated from the picked file).
        var backupValues = URLResourceValues()
        backupValues.isExcludedFromBackup = true
        var inboxURL = inbox
        try? inboxURL.setResourceValues(backupValues)
        return urls.map { url in
            let scoped = url.startAccessingSecurityScopedResource()
            defer { if scoped { url.stopAccessingSecurityScopedResource() } }
            let isDir = (try? url.resourceValues(forKeys: [.isDirectoryKey]))?.isDirectory
                ?? url.hasDirectoryPath
            // Folders are walked by convertFolder under the same scope:
            // linking fails for a directory, and copying the whole tree
            // into Application Support before classification would be
            // wasteful.
            if isDir { return url }
            let pickerCopy = isOwnedPickerCopy(url)
            // Already a plain path inside our own sandbox (in-app
            // Markdownify-folder browser): convert in place.
            if !pickerCopy && (url.path.hasPrefix(docs.path) || url.path.hasPrefix(appSupport.path)) {
                return url
            }
            if let dest = materializeImport(url) {
                // A picker copy is ours: Imported now owns the bytes, so
                // drop the copy and prune the empty Inbox subdir.
                if pickerCopy {
                    try? fm.removeItem(at: url)
                    pruneEmptyPickerParents(of: url)
                }
                return dest
            }
            return url
        }
    }

    /// Imported links are per-session scratch space: jobs don't
    /// persist across launches, so every leftover link is orphaned.
    /// Snapshot the listing synchronously (before any new import can
    /// land) and delete it in the background.
    private static func pruneImportedLinks() {
        guard let root = importedRoot,
              let contents = try? FileManager.default.contentsOfDirectory(
                at: root, includingPropertiesForKeys: nil),
              !contents.isEmpty else { return }
        Task.detached(priority: .utility) {
            for url in contents {
                try? FileManager.default.removeItem(at: url)
            }
        }
    }
    #endif

    /// Single entry point for picked/dropped URLs: files convert now;
    /// folders become in-memory grouped children (nothing is written
    /// to disk until an explicit Export). Also used by the App menu
    /// bar (File ▸ Open…) so menu and buttons share one path.
    func handlePicked(_ urls: [URL]) {
        #if !os(macOS)
        let urls = Self.importIntoDocuments(urls)
        #endif
        let dirs = urls.filter { $0.hasDirectoryPath }
        let files = urls.filter { !$0.hasDirectoryPath }
        if !files.isEmpty {
            convert(files)
        }
        for dir in dirs {
            convertFolder(input: dir)
        }
    }

    /// ⌘S / File ▸ Save: single selection saves one file, multi saves
    /// to a chosen folder. Used by the toolbar button and the menu.
    func saveSelection() {
        let picked = selectedJobs
        if picked.count > 1 {
            #if os(macOS)
            presentExportFolderPanel(jobs: picked)
            #endif
        } else {
            beginSingleExport()
        }
    }

    #if os(macOS)
    /// NSOpenPanel entry point (sidebar Add button + File ▸ Open… ⌘O).
    func presentOpenPanel() {
        let panel = NSOpenPanel()
        panel.title = "Open Files"
        panel.prompt = "Open"
        panel.canChooseFiles = true
        panel.canChooseDirectories = true
        panel.allowsMultipleSelection = true
        panel.allowedContentTypes = supportedTypes
        if panel.runModal() == .OK {
            handlePicked(panel.urls)
        }
    }

    /// Folder-chosen write-out for one or many jobs (File ▸ Export to
    /// Folder… and the multi-selection context menu share this).
    func presentExportFolderPanel(jobs picked: [Job]) {
        let panel = NSOpenPanel()
        panel.title = "Export Folder"
        panel.prompt = "Export Here"
        panel.canChooseFiles = false
        panel.canChooseDirectories = true
        panel.canCreateDirectories = true
        panel.allowsMultipleSelection = false
        if panel.runModal() == .OK, let folder = panel.url {
            exportJobs(picked, to: folder)
        }
    }
    #endif
}

// Picker filter only: the UTType list the open panels accept, not a
// classification table. The core is the source of truth for what it can
// convert (md_supported_extensions / md_classify); this only maps those
// extensions to host UTTypes. .folder keeps folder picking and .data
// admits any other file (the core falls back to text or a header
// preview rather than rejecting it here). Deduplicated in stable order:
// several extensions can map to one UTType (htm/html, md/markdown, …).
let supportedTypes: [UTType] = {
    var types: [UTType] = CoreBridge.supportedExtensions()
        .compactMap { UTType(filenameExtension: $0) }
    types.append(.folder)
    types.append(.data)
    var seen = Set<UTType>()
    return types.filter { seen.insert($0).inserted }
}()
