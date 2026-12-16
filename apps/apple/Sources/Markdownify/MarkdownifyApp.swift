import SwiftUI
import UniformTypeIdentifiers
#if os(macOS)
import AppKit
#else
import UIKit
import QuickLook
#endif

// Layout (macOS and iOS):
//   full-height flush sidebar | flat editor plane | trailing inspector
// Native components throughout; the only custom glass is one floating
// progress pill while a job runs (transient chrome — where glass belongs).
// No inset cards, no gradients, no framed panels.

/// One import flow for everything: stacked SwiftUI fileImporter
/// modifiers on a single view interfere with each other (the folder
/// flow hung), so a single enum drives whichever presenter is needed:
/// the UIKit document picker for files, the SwiftUI importer for a
/// folder to export into.
enum ImporterKind {
    case files
    case exportFolder
}

#if !os(macOS)
/// UIKit copy-mode document picker (`asCopy: true`): the system
/// materializes a copy of each pick into our Inbox and returns a
/// plain readable URL. Presented from a transparent host VC driven
/// by `isPresented`; callbacks clear the presentation state.
struct DocumentPickerHost: UIViewControllerRepresentable {
    var isPresented: Bool
    var contentTypes: [UTType]
    var onPick: ([URL]) -> Void
    var onCancel: () -> Void

    func makeUIViewController(context: Context) -> UIViewController {
        let vc = UIViewController()
        vc.view.backgroundColor = .clear
        return vc
    }

    func updateUIViewController(_ uiViewController: UIViewController, context: Context) {
        if isPresented {
            DispatchQueue.main.async {
                guard uiViewController.view.window != nil,
                      uiViewController.presentedViewController == nil else { return }
                uiViewController.present(context.coordinator.picker, animated: true)
            }
        } else if uiViewController.presentedViewController != nil {
            uiViewController.dismiss(animated: true)
        }
    }

    func makeCoordinator() -> Coordinator { Coordinator(parent: self) }

    final class Coordinator: NSObject, UIDocumentPickerDelegate {
        private let parent: DocumentPickerHost
        lazy var picker: UIDocumentPickerViewController = {
            let picker = UIDocumentPickerViewController(
                forOpeningContentTypes: parent.contentTypes, asCopy: true)
            picker.allowsMultipleSelection = true
            picker.delegate = self
            return picker
        }()

        init(parent: DocumentPickerHost) { self.parent = parent }

        func documentPicker(
            _ controller: UIDocumentPickerViewController,
            didPickDocumentsAt urls: [URL]
        ) {
            parent.onPick(urls)
        }

        func documentPickerWasCancelled(_ controller: UIDocumentPickerViewController) {
            parent.onCancel()
        }
    }
}
#endif

#if !os(macOS)
/// Quick Look for local files on iOS: UIApplication.open cannot open a
/// file URL, so a double-clicked job previews its source instead.
struct QuickLookPreview: UIViewControllerRepresentable {
    let url: URL

    func makeUIViewController(context: Context) -> QLPreviewController {
        let controller = QLPreviewController()
        controller.dataSource = context.coordinator
        return controller
    }

    func updateUIViewController(_ controller: QLPreviewController, context: Context) {
        context.coordinator.url = url
        controller.reloadData()
    }

    func makeCoordinator() -> Coordinator { Coordinator(url: url) }

    final class Coordinator: NSObject, QLPreviewControllerDataSource {
        var url: URL
        init(url: URL) { self.url = url }
        func numberOfPreviewItems(in controller: QLPreviewController) -> Int { 1 }
        func previewController(_ controller: QLPreviewController, previewItemAt index: Int) -> any QLPreviewItem {
            url as NSURL
        }
    }
}
#endif

struct ContentView: View {
    /// Owned by the App so the system menu bar (⌘O/⌘S/…) and this
    /// window always act on the same store.
    @ObservedObject var store: JobStore
    @State private var importerKind: ImporterKind?
    @State private var exportingJobs: [Job] = []
    @State private var showMainPreview = false
    @State private var isDropTargeted = false
    @State private var showingSettings = false
    #if !os(macOS)
    /// Local file being Quick Looked (openExternal cannot open file URLs
    /// through UIApplication).
    @State private var quickLookURL: URL?
    #endif
    /// Debounces the follow-the-new-row scroll while a batch streams in.
    @State private var followScrollTask: Task<Void, Never>?
    @Environment(\.horizontalSizeClass) private var horizontalSizeClass
    @Namespace private var glassNamespace
    #if !os(macOS)
    @Environment(\.scenePhase) private var scenePhase
    /// Background task keeping conversions alive while the app is not
    /// frontmost; .invalid when none is held.
    @State private var backgroundTask: UIBackgroundTaskIdentifier = .invalid
    /// Jobs parked because the background task expired: resumed when
    /// the app is active again.
    @State private var backgroundPausedIDs: [Job.ID] = []
    #endif

    // macOS uses NSOpenPanel directly (the native, reliable path);
    // iOS presents the copy-mode UIKit document picker below. Folder
    // export on macOS is a synchronous panel too.
    private func openFiles() {
        #if os(macOS)
        store.presentOpenPanel()
        #else
        importerKind = .files
        #endif
    }

    private func openExternal(_ url: URL) {
        #if os(macOS)
        NSWorkspace.shared.open(url)
        #else
        if url.isFileURL {
            // UIApplication.open ignores file URLs; Quick Look is the
            // native preview for them.
            quickLookURL = url
        } else {
            UIApplication.shared.open(url)
        }
        #endif
    }

    /// Single entry point for picked/dropped URLs: files convert now;
    /// folders become in-memory grouped children (nothing is written
    /// to disk until an explicit Export).
    private func handlePicked(_ urls: [URL]) {
        store.handlePicked(urls)
    }

    private func downloadAndHandle(_ urls: [URL]) {
        store.downloadAndHandle(urls)
    }

    private func exportFolderFlow(jobs: [Job]) {
        #if os(macOS)
        // The panel is synchronous: hand it the jobs and don't keep
        // a copy (which would retain every full output) afterwards.
        store.presentExportFolderPanel(jobs: jobs)
        #else
        exportingJobs = jobs
        importerKind = .exportFolder
        #endif
    }

    /// What the selection-wide copy/export actions are called on this
    /// platform (macOS saves a file, iOS shares one).
    private var copySaveActionName: String {
        #if os(macOS)
        "Copy and Save"
        #else
        "Copy and Share"
        #endif
    }

    var body: some View {
        NavigationSplitView {
            sidebar
                .navigationSplitViewColumnWidth(min: 220, ideal: 260, max: 340)
        } detail: {
            detail
        }
        .inspector(isPresented: $store.showingInspector) {
            inspector
        }
        #if os(macOS)
        .onAppear {
            // SwiftUI makes the sidebar List first responder at
            // window activation, which paints a phantom "selected"
            // first row before anything is ever chosen. Hand focus
            // back to the window; clicking the list refocuses it.
            if let window = NSApp.keyWindow, window.firstResponder !== window.contentView {
                window.makeFirstResponder(window.contentView)
            }
        }
        .onPasteCommand(
            of: [.fileURL, .url, .image, .png, .jpeg, .tiff, .gif, .heic, .webP, .plainText]
        ) { providers in
            // ⌘V with no text field focused: screenshots, copied
            // files, and pasted URLs become conversions. Plain
            // sentences are not turned into files here (paste into a
            // focused field still behaves normally).
            AppDropDelegate.ingest(providers, acceptPlainText: false) { files, remotes in
                if !files.isEmpty { handlePicked(files) }
                if !remotes.isEmpty { downloadAndHandle(remotes) }
            }
        }
        #endif
        .modifier(DropIngressModifier(
            onFiles: { urls in handlePicked(urls) },
            onRemoteURLs: { urls in downloadAndHandle(urls) },
            isTargeted: $isDropTargeted
        ))
        .overlay {
            if isDropTargeted {
                RoundedRectangle(cornerRadius: 18, style: .continuous)
                    .strokeBorder(Color.accentColor, lineWidth: 2)
                    .padding(8)
                    .allowsHitTesting(false)
            }
        }
        #if !os(macOS)
        // Files are picked with an explicit copy-mode UIKit picker
        // (below), NOT SwiftUI's fileImporter: on iOS 26 the SwiftUI
        // importer runs as an in-place document browser whose picks
        // fail bookmark resolution (Cocoa 257, empty URL list, Open
        // does nothing) for this ad-hoc-signed app, while copy-mode
        // import materializes a copy into our Inbox and succeeds.
        .background(
            DocumentPickerHost(
                isPresented: importerKind == .files,
                contentTypes: supportedTypes,
                onPick: { urls in
                    importerKind = nil
                    if !urls.isEmpty { handlePicked(urls) }
                },
                onCancel: { importerKind = nil }
            )
        )
        .sheet(isPresented: $showingSettings) {
            NavigationStack {
                SettingsView(store: store)
                    .navigationTitle("Settings")
                    .toolbar {
                        ToolbarItem(placement: .confirmationAction) {
                            Button("Done") { showingSettings = false }
                        }
                    }
            }
        }
        .sheet(isPresented: Binding(
            get: { quickLookURL != nil },
            set: { if !$0 { quickLookURL = nil } }
        )) {
            if let quickLookURL {
                QuickLookPreview(url: quickLookURL)
            }
        }
        #endif
        .fileImporter(
            isPresented: Binding(
                get: { importerKind == .exportFolder },
                set: { if !$0 && importerKind == .exportFolder { importerKind = nil } }
            ),
            allowedContentTypes: [.folder],
            allowsMultipleSelection: false
        ) { result in
            importerKind = nil
            // Take and clear the pending jobs: the importer is done,
            // and keeping the array would retain every full output.
            let jobs = exportingJobs
            exportingJobs = []
            switch result {
            case .success(let urls):
                if let first = urls.first {
                    store.exportJobs(jobs, to: first)
                }
            case .failure(let error):
                print("Markdownify: folder importer failed: \(error)")
            }
        }
        #if os(macOS)
        .fileExporter(
            isPresented: $store.showingExporter,
            document: MarkdownDocument(text: store.exportString),
            contentType: .plainText,
            defaultFilename: store.exportName
        ) { result in
            switch result {
            case .success:
                store.markSaved()
            case .failure(let error):
                // Nothing written: keep the job dirty and show why
                // instead of claiming success.
                if let id = store.selectedID {
                    store.markExportFailed(error, jobIDs: [id])
                }
            }
        }
        #endif
        .onReceive(NotificationCenter.default.publisher(for: terminationNotification)) { _ in
            // Real termination only (not backgrounding), delivered on the
            // main thread: join the core dispatcher synchronously, then
            // release the sink box. An async hop could outlive the process.
            MainActor.assumeIsolated { store.shutdownEventSink() }
        }
        #if !os(macOS)
        // iOS suspends the whole process shortly after backgrounding:
        // ask for background time while conversions run, park them if
        // that time expires, and resume them on return to the foreground.
        .onChange(of: scenePhase) { _, phase in
            switch phase {
            case .background:
                beginBackgroundConversion()
            case .active:
                endBackgroundConversion(resume: true)
            default:
                break
            }
        }
        #endif
    }

    #if !os(macOS)
    private func beginBackgroundConversion() {
        guard backgroundTask == .invalid, !store.activeJobIDs.isEmpty else { return }
        backgroundTask = UIApplication.shared.beginBackgroundTask(withName: "Markdownify conversion") {
            // Expiration runs on the main thread, but hop explicitly so
            // the @MainActor state access is checked by the compiler.
            Task { @MainActor in
                let ids = store.activeJobIDs
                backgroundPausedIDs = ids
                for id in ids { store.pauseJob(id) }
                endBackgroundConversion(resume: false)
            }
        }
    }

    private func endBackgroundConversion(resume: Bool) {
        if backgroundTask != .invalid {
            UIApplication.shared.endBackgroundTask(backgroundTask)
            backgroundTask = .invalid
        }
        guard resume else { return }
        let ids = backgroundPausedIDs
        backgroundPausedIDs = []
        for id in ids where store.jobs.contains(where: { $0.id == id && $0.isPaused }) {
            store.resumeJob(id)
        }
    }
    #endif

    /// Posted once when the process is actually terminating.
    private var terminationNotification: Notification.Name {
        #if os(macOS)
        NSApplication.willTerminateNotification
        #else
        UIApplication.willTerminateNotification
        #endif
    }

    @ViewBuilder
    private func sidebarRow(_ job: Job, depth: Int, childCount: Int = 0) -> some View {
        if job.isFolder {
            HStack(spacing: 8) {
                Button {
                    store.toggleExpanded(job.id)
                } label: {
                    Image(systemName: store.expandedFolderIDs.contains(job.id) ? "chevron.down" : "chevron.right")
                        .font(.caption2)
                        .foregroundStyle(.tertiary)
                        .frame(width: 12)
                }
                .buttonStyle(.borderless)
                Image(systemName: "folder.fill")
                    .foregroundStyle(.blue)
                    .frame(width: 22)
                VStack(alignment: .leading, spacing: 2) {
                    Text(job.name)
                        .fontWeight(.medium)
                        .lineLimit(1)
                        .help(job.url.path)
                    // Live subtitle only while converting. A terminal
                    // summary ("Done · …") is noise on an idle folder row:
                    // the count lives in the trailing badge instead.
                    if job.isRunning, !job.status.isEmpty {
                        Text(job.status)
                            .font(.caption)
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                    }
                }
                // The text column owns the flexible width (a Spacer would
                // compete with it and truncate the name far too early in
                // the 220-340 pt sidebar); trailing badges stay fixed.
                .frame(maxWidth: .infinity, alignment: .leading)
                .layoutPriority(1)
                if job.isRunning {
                    if let percent = job.percent {
                        Text("\(Int(percent))%")
                            .font(.caption2)
                            .foregroundStyle(.tertiary)
                            // Without a fixed size the text column's
                            // layout priority squeezes the badge to one
                            // glyph and it wraps into stacked lines
                            // (iPadOS rows measured 91.5 pt vs 58).
                            .lineLimit(1)
                            .fixedSize()
                    } else {
                        ProgressView().controlSize(.small)
                    }
                } else if job.isError {
                    Image(systemName: "exclamationmark.triangle.fill")
                        .foregroundStyle(.red)
                } else {
                    Text("\(childCount) files")
                        .font(.caption2)
                        .foregroundStyle(.tertiary)
                        .lineLimit(1)
                        .fixedSize()
                }
            }
            .padding(.vertical, 2)
            .contextMenu { folderMenu(job) }
        } else {
            HStack(spacing: 8) {
                Image(systemName: job.iconName)
                    .foregroundStyle(.secondary)
                    .frame(width: 22)
                VStack(alignment: .leading, spacing: 2) {
                    Text(job.name)
                        .fontWeight(.medium)
                        .lineLimit(1)
                        .help(job.url.path)
                    // Live status only: a finished job shows nothing
                    // here, not "Done" or a character count.
                    if let subtitle = job.sidebarSubtitle {
                        Text(subtitle)
                            .font(.caption)
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                    }
                }
                // Same as the folder row: priority over the
                // trailing badge so the name gets the full width.
                .frame(maxWidth: .infinity, alignment: .leading)
                .layoutPriority(1)
                if job.isRunning {
                    if let percent = job.percent {
                        Text("\(Int(percent))%")
                            .font(.caption2)
                            .foregroundStyle(.tertiary)
                            .lineLimit(1)
                            .fixedSize()
                    } else {
                        ProgressView()
                            .controlSize(.small)
                    }
                } else if job.isError {
                    Image(systemName: "exclamationmark.triangle.fill")
                        .foregroundStyle(.red)
                } else if !job.sizeString.isEmpty {
                    Text(job.sizeString)
                        .font(.caption2)
                        .foregroundStyle(.tertiary)
                        .lineLimit(1)
                        .fixedSize()
                }
            }
            .padding(.vertical, 2)
            .padding(.leading, depth == 0 ? 0 : 20)
            .tag(job.id)
            .contextMenu { jobMenu(job) }
            .onTapGesture(count: 2) { openExternal(job.url) }
        }
    }

    @ViewBuilder
    private func folderMenu(_ job: Job) -> some View {
        let children = store.children(of: job)
        Button {
            store.copyJobs(children)
        } label: {
            Label("Copy All Markdown", systemImage: "doc.on.doc")
        }
        Button {
            exportFolderFlow(jobs: children)
        } label: {
            Label("Export to Folder…", systemImage: "square.and.arrow.down")
        }
        #if os(macOS)
        Button {
            store.reveal(job)
        } label: {
            Label("Reveal in Finder", systemImage: "magnifyingglass")
        }
        #endif
        Button {
            store.toggleExpanded(job.id)
        } label: {
            Label(store.expandedFolderIDs.contains(job.id) ? "Collapse" : "Expand", systemImage: "chevron.right")
        }
        if job.isPaused || job.isRunning
            || children.contains(where: { $0.isRunning || $0.pendingStart || $0.isPaused }) {
            Button {
                store.togglePause(job.id)
            } label: {
                Label(job.isPaused ? "Resume Folder" : "Pause Folder", systemImage: job.isPaused ? "play" : "pause")
            }
        }
        Divider()
        Button(role: .destructive) {
            store.removeJob(job.id)
        } label: {
            Label("Remove Folder", systemImage: "trash")
        }
    }

    @ViewBuilder
    private func jobMenu(_ job: Job) -> some View {
        let targets = store.contextTargets(for: job)
        Button {
            store.copyJobs(targets)
        } label: {
            Label(targets.count > 1 ? "Copy \(targets.count) Markdown Files" : "Copy Markdown", systemImage: "doc.on.doc")
        }
        #if os(macOS)
        Button {
            store.reveal(job)
        } label: {
            Label("Reveal in Finder", systemImage: "magnifyingglass")
        }
        Button {
            if targets.count > 1 {
                exportFolderFlow(jobs: targets)
            } else {
                store.exportSingle(job)
            }
        } label: {
            Label(targets.count > 1 ? "Export to Folder…" : "Save Markdown…", systemImage: "square.and.arrow.down")
        }
        #else
        if targets.count == 1 {
            ShareLink(
                item: job.displayOutput,
                subject: Text(job.name),
                preview: SharePreview(job.name, image: Image(systemName: "doc.text"))
            ) {
                Label("Share Markdown…", systemImage: "square.and.arrow.up")
            }
        } else {
            Button {
                exportFolderFlow(jobs: targets)
            } label: {
                Label("Export to Folder…", systemImage: "square.and.arrow.down")
            }
        }
        #endif
        Button {
            store.setReflowedForJobs(targets, on: !job.reflowed)
        } label: {
            Label(job.reflowed ? "Restore Original" : "Reflow", systemImage: "text.alignleft")
        }
        if targets.contains(where: { $0.isRunning || $0.isPaused }) {
            // One direction for the whole selection: pause everything
            // running, or resume everything paused, never both in one
            // click.
            let anyRunning = targets.contains(where: \.isRunning)
            Button {
                if anyRunning {
                    for target in targets where target.isRunning {
                        store.togglePause(target.id)
                    }
                } else {
                    for target in targets where target.isPaused {
                        store.togglePause(target.id)
                    }
                }
            } label: {
                if targets.count == 1 {
                    Label(
                        job.isRunning
                            ? (job.isCheckpointable ? "Pause" : "Stop")
                            : (job.isCheckpointable ? "Resume" : "Restart"),
                        systemImage: job.isRunning ? "pause" : "play"
                    )
                } else {
                    Label(
                        anyRunning ? "Pause All" : "Resume All",
                        systemImage: anyRunning ? "pause" : "play"
                    )
                }
            }
        }
        Divider()
        Button {
            store.selectAll()
        } label: {
            Label("Select All", systemImage: "checkmark.circle")
        }
        Button(role: .destructive) {
            store.removeJobs(targets.map(\.id))
        } label: {
            Label(targets.count > 1 ? "Remove \(targets.count) Items" : "Remove", systemImage: "trash")
        }
    }

    // MARK: - Sidebar: single-line native rows, status as trailing glyph

    @ViewBuilder
    private var sidebar: some View {
        Group {
        if store.jobs.isEmpty && horizontalSizeClass == .compact {
            // Compact (iPhone): sidebar is the first screen, so it owns
            // the CTA. Wide layouts keep the sidebar clean/empty and put
            // the single empty state in the detail pane (no duplicates).
            ContentUnavailableView {
                Label("No files yet", systemImage: "doc.badge.plus")
            } description: {
                Text("Open files or a folder to convert them to Markdown.")
            } actions: {
                Button("Open Files…") { openFiles() }
                    .buttonStyle(.glassProminent)
                    .controlSize(.large)
            }
        } else {
            ScrollViewReader { proxy in
                List(selection: Binding(
                    get: { store.selectedIDs },
                    set: { store.setSelection($0) }
                )) {
                    ForEach(store.visibleTopLevelJobs()) { job in
                        sidebarRow(job, depth: 0, childCount: store.childCount(of: job))
                        if job.isFolder {
                            ForEach(store.children(of: job).filter { store.childVisible($0, parent: job) }) { child in
                                sidebarRow(child, depth: 1)
                            }
                        }
                    }
                }
                .listStyle(.sidebar)
                .focusable(false)
                .onChange(of: store.jobs.count) { _, _ in
                    // New files land at the bottom. Debounce: a batch
                    // insert fires this once per file, and animating a
                    // scroll for each of them fights the user. Deferred
                    // past layout so the new rows exist.
                    followScrollTask?.cancel()
                    followScrollTask = Task { @MainActor in
                        try? await Task.sleep(for: .milliseconds(150))
                        guard !Task.isCancelled,
                              let last = store.visibleTopLevelJobs().last else { return }
                        proxy.scrollTo(last.id, anchor: .bottom)
                    }
                }
            }
            .searchable(text: $store.searchText, placement: .sidebar, prompt: "Search files")
        }
        }
        .toolbar {
            // Plus is on the sidebar segment's trailing edge
            // (.primaryAction attached to the sidebar) — immediately
            // LEFT of the system's close-sidebar toggle, which lives
            // in the detail segment. (.navigation lands in the detail
            // segment, right of that toggle.)
            // ⌘O itself is owned by File ▸ Open… in the menu bar.
            #if !os(macOS)
            ToolbarItem(placement: .primaryAction) {
                Button {
                    showingSettings = true
                } label: {
                    Image(systemName: "gearshape")
                }
                .accessibilityLabel("Settings")
            }
            #endif
            ToolbarItem(placement: .primaryAction) {
                Button {
                    openFiles()
                } label: {
                    Label("Open", systemImage: "plus")
                }
                .help("Open files or folders to convert (⌘O)")
            }
        }
        // No auto-focus on appear: a focused List with empty
        // selection renders a phantom highlighted first row.
        .onKeyPress(keys: ["a"]) { press in
            guard press.modifiers.contains(.command) else { return .ignored }
            store.selectAll()
            return .handled
        }
    }

    // MARK: - Detail: flush editor plane; floating glass pill while running

    @ViewBuilder
    private var detail: some View {
        // Once per body: every access is a selection filter, so the
        // branch, overlay and animation share one value.
        let detailJobs = store.detailJobs
        Group {
            if detailJobs.count == 1, let job = detailJobs.first {
                VStack(spacing: 0) {
                    // Read-only preview surface (Preview/Photos style):
                    // selectable text, generous padding, no editor chrome.
                    // Copy/Save actions live in the toolbar + context menu.
                    // Large outputs use the native text view (lazy layout,
                    // like TextEdit) instead of one giant SwiftUI Text,
                    // which lays out the whole document up front and freezes.
                    if job.displayCount > PreviewTextView.threshold(isStreaming: job.isRunning) {
                        VStack(spacing: 0) {
                            PreviewTextView(
                                markdown: job.displayOutput,
                                applyHighlight: !job.isPlainTextSource,
                                isStreaming: job.isRunning,
                                identity: job.outputIdentity)
                        }
                    } else {
                        ScrollView {
                            VStack(alignment: .leading, spacing: 16) {
                                CachedHighlightText(
                                    markdown: job.displayOutput,
                                    applyHighlight: !job.isPlainTextSource,
                                    isStreaming: job.isRunning,
                                    identity: job.outputIdentity)
                                    .frame(maxWidth: .infinity, alignment: .leading)
                            }
                            .padding(20)
                        }
                    }

                    if job.isError {
                        Divider()
                        Text(job.statusDetail ?? job.status)
                            .font(.caption)
                            .foregroundStyle(.red)
                            .lineLimit(3)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .padding(.horizontal, 12)
                            .padding(.vertical, 6)
                    }
                }
                .navigationTitle(job.name)
            } else if !detailJobs.isEmpty {
                combinedPreview(detailJobs)
            } else if store.jobs.isEmpty && horizontalSizeClass != .compact {
                // Wide layouts keep the sidebar list clean: the single
                // empty state lives here instead of being duplicated.
                ContentUnavailableView {
                    Label("No files yet", systemImage: "doc.badge.plus")
                } description: {
                    Text("Open files or a folder to convert them to Markdown.")
                } actions: {
                    Button("Open Files…") { openFiles() }
                        .buttonStyle(.glassProminent)
                        .controlSize(.large)
                }
            } else {
                // Files exist (or compact layout owns the CTA): the
                // detail pane just has nothing selected.
                ContentUnavailableView {
                    Label("No file selected", systemImage: "doc.text")
                } description: {
                    Text("Open a file to convert it to Markdown.")
                }
            }
        }
        .toolbar { toolbarItems }
        .overlay(alignment: .bottom) {
            GlassEffectContainer {
                // Aggregate over the whole selection (folders expand
                // to their children via detailJobs): counts by state
                // plus an overall percent when every active job
                // reports one — otherwise honestly indeterminate.
                let jobs = detailJobs
                let active = jobs.filter { $0.isRunning || $0.isPaused || $0.pendingStart }
                if !active.isEmpty {
                    let running = jobs.filter(\.isRunning).count
                    let paused = jobs.filter { $0.isPaused && !$0.isRunning }.count
                    let pending = jobs.filter(\.pendingStart).count
                    let doneCount = jobs.count - active.count
                    let overallPercent: Float? = {
                        var sum: Float = 0
                        for job in jobs {
                            if job.isRunning || job.isPaused || job.pendingStart {
                                guard let percent = job.percent else { return nil }
                                sum += percent
                            } else {
                                sum += 100
                            }
                        }
                        return jobs.isEmpty ? nil : sum / Float(jobs.count)
                    }()
                    HStack(spacing: 10) {
                        if jobs.count == 1, let job = jobs.first {
                            if job.isPaused {
                                Image(systemName: "pause.circle.fill")
                                    .foregroundStyle(.secondary)
                                Text(job.isCheckpointable ? "Paused" : "Stopped")
                                    .font(.caption)
                            } else if let percent = job.percent {
                                ProgressView(value: Double(percent), total: 100)
                                    .frame(width: 130)
                                Text(job.progressLabel)
                                    .font(.caption)
                            } else {
                                ProgressView()
                                Text(job.status)
                                    .font(.caption)
                            }
                        } else if paused > 0, running == 0 {
                            Image(systemName: "pause.circle.fill")
                                .foregroundStyle(.secondary)
                            Text("\(paused) paused · \(doneCount)/\(jobs.count) done")
                                .font(.caption)
                        } else if let overallPercent {
                            ProgressView(value: Double(overallPercent), total: 100)
                                .frame(width: 130)
                            Text("\(Int(overallPercent))% overall · \(doneCount)/\(jobs.count) done")
                                .font(.caption)
                        } else {
                            ProgressView()
                            // Active with no collective percent (e.g.
                            // speech): counts are the honest summary.
                            let parts = [
                                running > 0 ? "\(running) converting" : nil,
                                paused > 0 ? "\(paused) paused" : nil,
                                pending > 0 ? "\(pending) queued" : nil,
                            ].compactMap { $0 }
                            Text(parts.joined(separator: " · ") + " · \(doneCount)/\(jobs.count) done")
                                .font(.caption)
                        }
                        Button {
                            if jobs.count == 1, let job = jobs.first {
                                store.togglePause(job.id)
                            } else if running > 0 {
                                for job in jobs where job.isRunning {
                                    store.togglePause(job.id)
                                }
                            } else {
                                for job in jobs where job.isPaused {
                                    store.togglePause(job.id)
                                }
                            }
                        } label: {
                            if jobs.count == 1, let job = jobs.first {
                                if job.isRunning {
                                    Image(systemName: "pause")
                                } else if job.phase == .speech || job.phase == .captions {
                                    Label("Restart", systemImage: "play").font(.caption)
                                } else {
                                    Image(systemName: "play")
                                }
                            } else {
                                Image(systemName: running > 0 ? "pause" : "play")
                            }
                        }
                        .buttonStyle(.borderless)
                        .help(jobs.count == 1
                            ? (jobs.first?.isRunning == true
                                ? (jobs.first?.isCheckpointable == true ? "Pause — resumable, keeps current work" : "Stop — keeps partial output; restart redoes it")
                                : (jobs.first?.isCheckpointable == true ? "Resume where it stopped" : "Restart from the beginning"))
                            : (running > 0 ? "Pause all" : "Resume all"))
                    }
                    .padding(.horizontal, 16)
                    .padding(.vertical, 8)
                    .glassEffect(.regular, in: .capsule)
                    .glassEffectID("status-pill", in: glassNamespace)
                }
            }
            .padding(.bottom, 16)
            .animation(.smooth, value: detailJobs.contains { $0.isRunning || $0.isPaused || $0.pendingStart })
        }
    }

    /// Multi-selection view: every selected file under its own name
    /// header, contents stacked — the detail pane actually follows
    /// the selection instead of showing only the first item.
    @ViewBuilder
    private func combinedPreview(_ jobs: [Job]) -> some View {
        // Many files: full stacked text would lay out every
        // selected document up front. Summarize instead —
        // Copy/Save still act on the whole selection.
        if jobs.count > 8 {
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 6) {
                    Text("\(jobs.count) files selected.")
                        .font(.callout)
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                        .padding(.bottom, 8)
                    ForEach(jobs) { job in
                        HStack(spacing: 8) {
                            Image(systemName: job.iconName).foregroundStyle(.secondary)
                            Text(job.name).lineLimit(1)
                            Spacer()
                            if let subtitle = job.sidebarSubtitle {
                                Text(subtitle)
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                                    .lineLimit(1)
                            }
                            Text("\(job.displayCount) characters")
                                .font(.caption.monospaced())
                                .foregroundStyle(.tertiary)
                        }
                    }
                }
                .padding(20)
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            .navigationTitle("\(jobs.count) files")
        } else {
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 28) {
                    ForEach(Array(jobs.enumerated()), id: \.offset) { idx, job in
                        VStack(alignment: .leading, spacing: 8) {
                            Text(job.name)
                                .font(.headline)
                            if job.displayCount > PreviewTextView.threshold(isStreaming: job.isRunning) {
                                // Same lazy native text view as the single-
                                // job detail: one giant Text per selected
                                // document freezes. Fixed height because a
                                // scroll view can't size itself inside the
                                // outer stack.
                                PreviewTextView(
                                    markdown: job.displayOutput,
                                    applyHighlight: !job.isPlainTextSource,
                                    isStreaming: job.isRunning,
                                    identity: job.outputIdentity)
                                    .frame(height: 400)
                            } else {
                                CachedHighlightText(
                                    markdown: job.displayOutput,
                                    applyHighlight: !job.isPlainTextSource,
                                    isStreaming: job.isRunning,
                                    identity: job.outputIdentity)
                                    .fixedSize(horizontal: false, vertical: true)
                            }
                        }
                        if idx < jobs.count - 1 {
                            Divider()
                        }
                    }
                }
                .padding(20)
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            .navigationTitle("\(jobs.count) files")
        }
    }

    @ToolbarContentBuilder
    private var toolbarItems: some ToolbarContent {
        ToolbarItemGroup(placement: .primaryAction) {
            if let job = store.selected {
                Toggle(isOn: Binding(
                    get: { job.reflowed },
                    set: { store.setReflowed($0, jobID: job.id) }
                )) {
                    // Static label: querying Foundation Models
                    // availability here would instantiate
                    // SystemLanguageModel on every selection render.
                    // Availability is still checked inside aiReflow
                    // when Reflow is actually toggled on.
                    Label("Reflow", systemImage: "text.alignleft")
                }
                .help("Rejoin wrapped lines (AI when available, otherwise the Rust heuristic). Off shows the raw extraction.")
            }

            Button {
                store.copySelectionToClipboard()
            } label: {
                Label("Copy Markdown", systemImage: "doc.on.doc")
            }
            .disabled(store.selectedID == nil)
            // Deliberately NO ⌘C shortcut here: it would hijack the
            // keystroke from highlighted preview text. With a selection,
            // ⌘C copies just the highlight (standard macOS behaviour);
            // this button copies whole selected job(s) on click.
            .help("Copy all selected Markdown. ⌘C copies only highlighted text.")

            Group {
                #if os(macOS)
                Button {
                    let picked = store.selectedJobs
                    if picked.count > 1 {
                        exportFolderFlow(jobs: picked)
                    } else {
                        store.beginSingleExport()
                    }
                } label: {
                    Label("Save Markdown…", systemImage: "square.and.arrow.down")
                }
                // No ⌘S here: File ▸ Save Markdown… in the system
                // menu bar owns that shortcut (avoids double-firing).
                #else
                ShareLink(
                    item: store.selectedOutput,
                    subject: Text(store.selected?.name ?? store.exportName),
                    message: Text("Markdown file"),
                    preview: SharePreview(store.selected?.name ?? store.exportName, image: Image(systemName: "doc.text"))
                ) {
                    Label("Share Markdown…", systemImage: "square.and.arrow.up")
                }
                #endif
            }
            .disabled(store.selectedID == nil)
            .help("Save or share the selected output")

            Button {
                store.showingInspector.toggle()
            } label: {
                Label("Inspector", systemImage: "info.circle")
            }
            .help("Toggle inspector")

        }
    }

    // MARK: - Inspector (native tabs)

    private var inspector: some View {
        // Once for the whole inspector: each access re-filters the
        // selection.
        let picked = store.selectedJobs
        return ScrollView {
            VStack(alignment: .leading, spacing: 22) {
                if picked.count > 1 {
                    VStack(alignment: .leading, spacing: 4) {
                        Text("\(picked.count) files selected")
                            .font(.headline)
                        Text("\(copySaveActionName) act on the whole selection.")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                    inspectorSection("Selection") {
                        Grid(alignment: .leading, horizontalSpacing: 16, verticalSpacing: 6) {
                            GridRow {
                                Text("Files").foregroundStyle(.secondary)
                                Text("\(picked.count)")
                            }
                            GridRow {
                                Text("Total size").foregroundStyle(.secondary)
                                Text(ByteCountFormatter.string(
                                    fromByteCount: picked.reduce(Int64(0)) { $0 + $1.sizeBytes },
                                    countStyle: .file))
                            }
                            GridRow {
                                Text("Words").foregroundStyle(.secondary)
                                Text("\(picked.reduce(0) { $0 + $1.wordCount })")
                            }
                            GridRow {
                                Text("Characters").foregroundStyle(.secondary)
                                Text("\(picked.reduce(0) { $0 + $1.displayCount })")
                            }
                        }
                    }
                } else if let job = store.selected {
                    HStack(spacing: 12) {
                        Image(systemName: job.iconName)
                            .font(.system(size: 28))
                            .foregroundStyle(.secondary)
                        VStack(alignment: .leading, spacing: 2) {
                            Text(job.name)
                                .font(.headline)
                                .lineLimit(2)
                                // Exclusive double-before-single: a plain
                                // count:1 tap's popover would eat the
                                // second click.
                                .gesture(
                                    TapGesture(count: 2)
                                        .onEnded {
                                            openExternal(job.url)
                                        }
                                        .exclusively(before: TapGesture(count: 1)
                                            .onEnded {
                                                showMainPreview = true
                                            })
                                )
                                .popover(isPresented: $showMainPreview) {
                                    Group {
                                        if job.isVideo || job.isAudio {
                                            MediaPreviewView(url: job.url, isVideo: job.isVideo)
                                                .frame(width: 420)
                                        } else if job.isPDF {
                                            PDFPreviewView(url: job.url)
                                                .frame(width: 420, height: 320)
                                        } else if job.isImage || job.fileExtension == "svg" {
                                            AsyncURLImage(url: job.url, identity: job.id.uuidString, maxWidth: 420, maxHeight: 420, maxPixel: 1024)
                                        } else {
                                            AsyncQuickLookThumbnail(url: job.url)
                                        }
                                    }
                                    .padding(8)
                                }
                            Text(job.sizeString.isEmpty ? job.kindLabel : "\(job.kindLabel) · \(job.sizeString)")
                                .font(.caption)
                                .foregroundStyle(.secondary)
                        }
                    }

                    inspectorSection("Metadata") {
                        Grid(alignment: .leading, horizontalSpacing: 16, verticalSpacing: 6) {
                            GridRow {
                                Text("Kind").foregroundStyle(.secondary)
                                Text(job.kindLabel)
                            }
                            GridRow {
                                Text("Format").foregroundStyle(.secondary)
                                Text(job.fileExtension.isEmpty ? "—" : job.fileExtension.uppercased())
                            }
                            if let engine = job.engineDisplayName {
                                GridRow {
                                    Text("Engine").foregroundStyle(.secondary)
                                    Text(engine)
                                }
                            }
                            GridRow {
                                Text("Characters").foregroundStyle(.secondary)
                                Text("\(job.displayCount)")
                            }
                            GridRow {
                                Text("Words").foregroundStyle(.secondary)
                                Text("\(job.wordCount)")
                            }
                            GridRow {
                                Text("Size").foregroundStyle(.secondary)
                                Text(job.sizeString.isEmpty ? "—" : job.sizeString)
                            }
                        }
                    }

                    if !job.log.isEmpty {
                        inspectorSection("Activity") {
                            ForEach(Array(job.log.enumerated()), id: \.offset) { _, line in
                                Text(line)
                                    .font(.caption.monospaced())
                                    .foregroundStyle(.secondary)
                                    .textSelection(.enabled)
                                    .fixedSize(horizontal: false, vertical: true)
                            }
                        }
                    }
                } else {
                    Text("No file selected")
                        .foregroundStyle(.secondary)
                }
            }
            .padding(16)
        }
        .inspectorColumnWidth(min: 240, ideal: 270, max: 320)
    }

    @ViewBuilder
    private func inspectorSection(_ title: String, @ViewBuilder content: () -> some View) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(title)
                .font(.caption.weight(.semibold))
                .foregroundStyle(.secondary)
                .textCase(.uppercase)
            Divider()
            content()
        }
    }
}

struct MarkdownDocument: FileDocument {
    static var readableContentTypes: [UTType] { [.plainText] }
    var text: String
    init(text: String) { self.text = text }
    init(configuration: ReadConfiguration) throws {
        text = String(decoding: configuration.file.regularFileContents ?? Data(), as: UTF8.self)
    }
    func fileWrapper(configuration: WriteConfiguration) throws -> FileWrapper {
        FileWrapper(regularFileWithContents: Data(text.utf8))
    }
}

@main
struct MarkdownifyApp: App {
    @StateObject private var store = JobStore()

    var body: some Scene {
        WindowGroup("Markdownify") {
            ContentView(store: store)
        }
        .defaultSize(width: 1100, height: 700)
        // System menu bar (top of screen, beside the Apple logo) —
        // this is the "very top bar", distinct from window toolbars.
        // Commands act on the shared store, i.e. the same selection
        // the sidebar/context menus act on.
        .commands {
            CommandGroup(after: .newItem) {
                Button("Open…") {
                    #if os(macOS)
                    store.presentOpenPanel()
                    #endif
                }
                .keyboardShortcut("o", modifiers: .command)

                Button("Paste Screenshot or File") {
                    store.pasteFromClipboard()
                }

                #if os(macOS)
                // The file exporter / folder panel are macOS-only; the
                // iOS toolbar and context menu already offer ShareLink and
                // a folder importer, so these commands would be no-ops there.
                Button("Save Markdown…") {
                    store.saveSelection()
                }
                .keyboardShortcut("s", modifiers: .command)
                .disabled(store.selectedID == nil)

                Button("Export to Folder…") {
                    store.presentExportFolderPanel(jobs: store.selectedJobs)
                }
                .keyboardShortcut("s", modifiers: [.command, .shift])
                .disabled(store.selectedID == nil)
                #endif

                Divider()

                Button("Remove") {
                    store.removeJobs(store.selectedJobs.map(\.id))
                }
                .keyboardShortcut(.delete, modifiers: .command)
                .disabled(store.selectedID == nil)
            }

            CommandGroup(after: .textEditing) {
                Button("Select All") {
                    store.selectAll()
                }
                .keyboardShortcut("a", modifiers: .command)

                // Whole-selection copy; plain ⌘C still copies only
                // highlighted preview text (handled by the text views).
                Button("Copy Markdown") {
                    store.copySelectionToClipboard()
                }
                .keyboardShortcut("c", modifiers: [.command, .shift])
                .disabled(store.selectedID == nil)
            }

            CommandMenu("View") {
                Button(store.selected?.reflowed == true ? "Restore Original" : "Reflow") {
                    if let job = store.selected {
                        store.setReflowed(!job.reflowed, jobID: job.id)
                    }
                }
                .disabled(store.selectedID == nil)

                Button("Toggle Inspector") {
                    store.showingInspector.toggle()
                }
                .keyboardShortcut("i", modifiers: [.command, .option])
            }
        }

        #if os(macOS)
        Settings {
            SettingsView(store: store)
        }
        #endif
    }
}
