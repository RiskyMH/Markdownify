import SwiftUI
import UniformTypeIdentifiers

/// Unified drop handling for every drag payload: browser image
/// drags arrive as raw PNG/JPEG data or a remote URL, Finder drags as
/// file URLs, text drags as strings, HTML drags with an <img src>.
/// File URLs are referenced in place, raw-data and text drops become
/// temporary files, and remote URLs are downloaded by ContentView. One
/// provider = one dropped item.

/// Image extensions recognised by the sniffers in AppDropDelegate; one
/// list so a new format can't be known to one check and not the other.
private let imageExtensions: Set<String> = [
    "png", "jpg", "jpeg", "gif", "webp", "tiff", "tif", "heic", "heif", "avif", "bmp",
]

struct AppDropDelegate: DropDelegate {
    var onFiles: ([URL]) -> Void
    var onRemoteURLs: ([URL]) -> Void
    var onEntered: () -> Void
    var onExited: () -> Void

    func dropEntered(info: DropInfo) { onEntered() }
    func dropExited(info: DropInfo) { onExited() }

    /// Write dropped bytes to a temporary file, choosing the extension by
    /// magic bytes when recognisable (browsers often label WebP
    /// payloads as PNG and vice versa).
    nonisolated static func hasKnownImageMagic(_ data: Data) -> Bool {
        data.starts(with: [0x89, 0x50, 0x4e, 0x47])
            || data.starts(with: [0xff, 0xd8, 0xff])
            || data.starts(with: [0x47, 0x49, 0x46, 0x38])
            || data.starts(with: [0x49, 0x49, 0x2a, 0x00])
            || data.starts(with: [0x4d, 0x4d, 0x00, 0x2a])
            || (data.count >= 12 && data[8] == 0x57 && data[9] == 0x45 && data[10] == 0x42 && data[11] == 0x50)
    }

    nonisolated static func tempFile(data: Data, suggestedExt: String, suggestedName: String? = nil) -> URL? {
        // Image loads that actually vend bookmark/path data (some
        // drag sources) resolve to the real file instead of writing
        // bookmark bytes into a .png (the 0x0 Vision error).
        if imageExtensions.contains(suggestedExt.lowercased()), !hasKnownImageMagic(data),
           let url = parseFileURLData(data) {
            return url
        }
        var ext: String
        if data.starts(with: [0x89, 0x50, 0x4e, 0x47]) { ext = "png" }
        else if data.starts(with: [0xff, 0xd8, 0xff]) { ext = "jpg" }
        else if data.starts(with: [0x47, 0x49, 0x46, 0x38]) { ext = "gif" }
        else if data.count >= 12, data[8] == 0x57, data[9] == 0x45, data[10] == 0x42, data[11] == 0x50 { ext = "webp" }
        else if data.starts(with: [0x49, 0x49, 0x2a, 0x00]) || data.starts(with: [0x4d, 0x4d, 0x00, 0x2a]) { ext = "tiff" }
        else { ext = suggestedExt.isEmpty ? "data" : suggestedExt }
        // HTML bytes under an image name (error pages, drag HTML):
        // save as .html so the HTML converter handles them, instead
        // of feeding markup to OCR as a fake png.
        if imageExtensions.contains(ext.lowercased()), data.starts(with: [0x3c]) {
            ext = "html"
        }
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("MarkdownifyDrops", isDirectory: true)
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        // Preserve the source filename when the drag/download has
        // one (job shows honeypot-channel.png, not a UUID blob);
        // extension follows the sniffed magic, not the label.
        if let suggestedName, !suggestedName.isEmpty {
            let clean = suggestedName
                .components(separatedBy: "/").last?
                .trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            if !clean.isEmpty {
                var base = clean
                if let dot = base.lastIndex(of: "."), base.distance(from: base.startIndex, to: dot) > 0 {
                    base = String(base[..<dot])
                }
                let sub = dir.appendingPathComponent(UUID().uuidString, isDirectory: true)
                try? FileManager.default.createDirectory(at: sub, withIntermediateDirectories: true)
                let url = sub.appendingPathComponent("\(base).\(ext)")
                do {
                    try data.write(to: url)
                    return url
                } catch {
                    return nil
                }
            }
        }
        let url = dir.appendingPathComponent("\(UUID().uuidString).\(ext)")
        do {
            try data.write(to: url)
            return url
        } catch {
            return nil
        }
    }

    /// Parse a `public.file-url` data representation: Finder may vend
    /// it as a path/file:// string or as bookmark data depending on
    /// the source app and OS version.
    nonisolated static func parseFileURLData(_ data: Data) -> URL? {
        if let str = String(data: data, encoding: .utf8) {
            let trimmed = str.trimmingCharacters(in: .whitespacesAndNewlines)
            if trimmed.hasPrefix("file://"), let url = URL(string: trimmed) {
                return url
            }
            if trimmed.hasPrefix("/") {
                return URL(fileURLWithPath: trimmed)
            }
        }
        var stale = false
        return try? URL(
            resolvingBookmarkData: data, options: [], relativeTo: nil, bookmarkDataIsStale: &stale)
    }

    /// Best-effort image URL from dragged HTML (links wrapping
    /// images, gallery thumbnails, lazy-loaded pages): scan <img>
    /// tags preferring full-size attributes (data-imgsrc, largest
    /// srcset entry, data-src/data-lazy-src) over thumbnail src,
    /// resolve relative URLs against the wrapping anchor href, and
    /// fall back to a direct-image anchor href, then any candidate.
    nonisolated static func htmlImageCandidate(_ html: String) -> URL? {
        let capped = String(html.prefix(200_000))
        func attrs(of tag: String) -> [String: String] {
            var out: [String: String] = [:]
            guard let re = try? NSRegularExpression(
                pattern: "([a-zA-Z0-9_-]+)\\s*=\\s*[\"']([^\"']*)[\"']") else { return out }
            for m in re.matches(in: tag, range: NSRange(tag.startIndex..., in: tag)) {
                if let k = Range(m.range(at: 1), in: tag), let v = Range(m.range(at: 2), in: tag) {
                    out[String(tag[k]).lowercased()] = String(tag[v])
                }
            }
            return out
        }
        func firstTag(_ name: String) -> String? {
            guard let re = try? NSRegularExpression(
                pattern: "<\(name)\\b[^>]*>", options: [.caseInsensitive]) else { return nil }
            guard let m = re.firstMatch(in: capped, range: NSRange(capped.startIndex..., in: capped)),
                  let r = Range(m.range, in: capped) else { return nil }
            return String(capped[r])
        }
        let anchorHref = firstTag("a").flatMap { attrs(of: $0)["href"] }
        let base = anchorHref.flatMap { URL(string: $0) }
        func resolve(_ raw: String) -> URL? {
            let t = raw.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !t.isEmpty, !t.hasPrefix("data:") else { return nil }
            if let base, let u = URL(string: t, relativeTo: base) {
                return u.absoluteURL
            }
            return URL(string: t)
        }
        func isDirectImage(_ u: URL) -> Bool {
            ["jpg", "jpeg", "png", "gif", "webp", "avif", "bmp", "tif", "tiff", "ico", "svg"]
                .contains(u.pathExtension.lowercased())
        }
        func srcsetLargest(_ srcset: String) -> String? {
            var best: (String, Double)?
            for entry in srcset.split(separator: ",") {
                let parts = entry.split(separator: " ").map(String.init)
                guard let first = parts.first else { continue }
                var score = 0.0
                if parts.count > 1, let v = Double(parts[1].dropLast()) { score = v }
                if best == nil || score > best!.1 { best = (first, score) }
            }
            return best?.0
        }
        func tagCandidate(_ dict: [String: String]) -> String? {
            if let v = dict["data-imgsrc"], !v.isEmpty { return v }
            if let v = dict["srcset"], let u = srcsetLargest(v) { return u }
            for key in ["data-src", "data-lazy-src", "data-original", "src"] {
                if let v = dict[key], !v.isEmpty { return v }
            }
            return nil
        }
        var fallback: URL?
        if let re = try? NSRegularExpression(pattern: "<img\\b[^>]*>", options: [.caseInsensitive]) {
            for m in re.matches(in: capped, range: NSRange(capped.startIndex..., in: capped)) {
                guard let r = Range(m.range, in: capped) else { continue }
                guard let cand = tagCandidate(attrs(of: String(capped[r]))),
                      let url = resolve(cand) else { continue }
                if isDirectImage(url) { return url }
                if fallback == nil { fallback = url }
            }
        }
        if let href = anchorHref, let url = resolve(href), isDirectImage(url) {
            return url
        }
        if let fallback { return fallback }
        if let re = try? NSRegularExpression(
            pattern: "https?://[^\\s\"'<>]+\\.(?:png|jpe?g|webp|gif|avif)",
            options: [.caseInsensitive]
        ), let m = re.firstMatch(in: capped, range: NSRange(capped.startIndex..., in: capped)),
           let r = Range(m.range, in: capped), let url = URL(string: String(capped[r])) {
            return url
        }
        if let href = anchorHref { return resolve(href) }
        return nil
    }

    /// Load image data from a provider by every route browsers use:
    /// universal NSImage/UIImage object load (system converts any
    /// representation), then each conforming data representation
    /// in turn. Completion fires once with the first usable data.
    nonisolated static func loadProviderImage(
        _ provider: NSItemProvider,
        types: [UTType],
        index: Int = 0,
        completion: @escaping @Sendable (Data?) -> Void
    ) {
        // NSItemProvider is not Sendable; the completion closures
        // below only forward it to the next attempt, so carry it
        // in an unchecked-Sendable box to satisfy region isolation.
        let boxed = ProviderSendableBox(provider)
        if index == 0 {
            #if os(macOS)
            _ = provider.loadObject(ofClass: NSImage.self) { obj, _ in
                if let img = obj as? NSImage,
                   let tiff = img.tiffRepresentation,
                   let rep = NSBitmapImageRep(data: tiff),
                   let png = rep.representation(using: .png, properties: [:]) {
                    completion(png)
                    return
                }
                loadProviderImage(boxed.provider, types: types, index: 1, completion: completion)
            }
            #else
            _ = provider.loadObject(ofClass: UIImage.self) { obj, _ in
                if let img = obj as? UIImage, let png = img.pngData() {
                    completion(png)
                    return
                }
                loadProviderImage(boxed.provider, types: types, index: 1, completion: completion)
            }
            #endif
            return
        }
        guard index - 1 < types.count else {
            completion(nil)
            return
        }
        let type = types[index - 1]
        guard provider.hasItemConformingToTypeIdentifier(type.identifier) else {
            loadProviderImage(boxed.provider, types: types, index: index + 1, completion: completion)
            return
        }
        provider.loadDataRepresentation(forTypeIdentifier: type.identifier) { data, _ in
            if let data, !data.isEmpty {
                completion(data)
            } else {
                loadProviderImage(boxed.provider, types: types, index: index + 1, completion: completion)
            }
        }
    }

    /// Browser/app-minted temporary files may still be being written when
    /// the drop commits (reading then captures empty/truncated
    /// bytes — the "corrupt image" failure, while a later preview
    /// load sees the finished file). Wait until the size stops
    /// changing, then reference the file in place — no copy. Real
    /// user files pass through immediately, untouched.
    fileprivate nonisolated static func addResolvedFile(
        _ url: URL,
        acc: DropAccumulator,
        group: DispatchGroup
    ) {
        guard url.isFileURL else {
            acc.addFile(url)
            group.leave()
            return
        }
        let path = url.path
        let isTemp = path.hasPrefix(NSTemporaryDirectory())
            || path.hasPrefix("/tmp/")
            || path.contains("/var/folders/")
            || path.contains("/MarkdownifyDrops/")
        guard isTemp, !path.contains("/MarkdownifyDrops/") else {
            acc.addFile(url)
            group.leave()
            return
        }
        Task.detached(priority: .userInitiated) {
            var lastSize: Int64 = -1
            var stablePolls = 0
            for _ in 0..<100 {
                let size = ((try? FileManager.default.attributesOfItem(atPath: path))?[.size] as? NSNumber)?.int64Value ?? -1
                if size > 0, size == lastSize {
                    stablePolls += 1
                    if stablePolls >= 2 { break }
                } else {
                    stablePolls = 0
                }
                lastSize = size
                try? await Task.sleep(for: .milliseconds(100))
            }
            // No copy: wait only for the write to finish, then
            // reference the file in place; the URL stays valid after
            // the drop.
            acc.addFile(url)
            group.leave()
        }
    }

    /// Shared ingestion for drops and paste: loads each provider
    /// (file URL > image data > web URL > HTML > plain text) and
    /// calls completion once on the main queue with local files
    /// (real paths or temporary files) and remote URLs to download.
    static func ingest(
        _ providers: [NSItemProvider],
        acceptPlainText: Bool,
        completion: @escaping ([URL], [URL]) -> Void
    ) {
        let group = DispatchGroup()
        let acc = DropAccumulator()

        let imageTypes: [UTType] = [.png, .jpeg, .tiff, .gif, .heic, .webP]

        for provider in providers {
            group.enter()
            if provider.hasItemConformingToTypeIdentifier(UTType.fileURL.identifier) {
                // Real path first, several ways — a Finder file drag
                // must reference the actual file, never a temporary copy.
                // macOS 26: loadObject(NSURL) silently fails on some
                // drag providers, but the file-url data representation
                // (bookmark or path string) resolves reliably, so try
                // it before the object loads. Temporary image data is the
                // last resort only, if no path can be obtained.
                let boxed = ProviderSendableBox(provider)
                provider.loadDataRepresentation(
                    forTypeIdentifier: UTType.fileURL.identifier
                ) { data, _ in
                    if let data, let url = AppDropDelegate.parseFileURLData(data) {
                        AppDropDelegate.addResolvedFile(url, acc: acc, group: group)
                        return
                    }
                    boxed.provider.loadObject(ofClass: NSURL.self) { obj, _ in
                        if let url = obj as? URL {
                            AppDropDelegate.addResolvedFile(url, acc: acc, group: group)
                            return
                        }
                        _ = boxed.provider.loadObject(ofClass: URL.self) { obj2, _ in
                            if let url = obj2 {
                                AppDropDelegate.addResolvedFile(url, acc: acc, group: group)
                                return
                            }
                            boxed.provider.loadDataRepresentation(forTypeIdentifier: UTType.png.identifier) { png, _ in
                                if let png, !png.isEmpty,
                                   let url = AppDropDelegate.tempFile(data: png, suggestedExt: "png") {
                                    acc.addFile(url)
                                }
                                group.leave()
                            }
                        }
                    }
                }
            } else if provider.hasItemConformingToTypeIdentifier("com.apple.itemprovider.filepromise") {
                // File-promise drags (Photos, some browsers/apps):
                // materialize the promised file, keep its real name.
                _ = provider.loadFileRepresentation(forTypeIdentifier: UTType.fileURL.identifier) { url, _ in
                    if let url {
                        let dir = FileManager.default.temporaryDirectory
                            .appendingPathComponent("MarkdownifyDrops/\(UUID().uuidString)", isDirectory: true)
                        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
                        let dest = dir.appendingPathComponent(url.lastPathComponent)
                        // The representation URL is only readable inside
                        // this callback: hand over the copy, and nothing
                        // at all if the copy failed.
                        do {
                            try FileManager.default.copyItem(at: url, to: dest)
                            acc.addFile(dest)
                        } catch {
                            // Nothing durable to deliver.
                        }
                    }
                    group.leave()
                }
            } else if provider.hasItemConformingToTypeIdentifier(UTType.image.identifier) {
                let boxed = ProviderSendableBox(provider)
                AppDropDelegate.loadProviderImage(provider, types: imageTypes) { data in
                    if let data, !data.isEmpty {
                        if let url = AppDropDelegate.tempFile(
                            data: data, suggestedExt: "png", suggestedName: boxed.provider.suggestedName) {
                            acc.addFile(url)
                        }
                        group.leave()
                    } else {
                        boxed.provider.loadObject(ofClass: NSURL.self) { obj, _ in
                            if let url = obj as? URL { acc.addRemote(url) }
                            group.leave()
                        }
                    }
                }
            } else if provider.hasItemConformingToTypeIdentifier(UTType.html.identifier) {
                // HTML before bare URL: a link wrapping an image
                // drags as HTML+URL, and the <img> (full-size attrs,
                // srcset) is usually the better extraction target
                // than the wrapping page href.
                provider.loadDataRepresentation(forTypeIdentifier: UTType.html.identifier) { data, _ in
                    if let data {
                        let html = String(decoding: data, as: UTF8.self)
                        if let url = AppDropDelegate.htmlImageCandidate(html) {
                            acc.addRemote(url)
                        } else if let url = AppDropDelegate.tempFile(data: data, suggestedExt: "html") {
                            acc.addFile(url)
                        }
                    }
                    group.leave()
                }
            } else if provider.hasItemConformingToTypeIdentifier(UTType.url.identifier) {
                provider.loadObject(ofClass: NSURL.self) { obj, _ in
                    if let url = obj as? URL { acc.addRemote(url) }
                    group.leave()
                }
            } else if provider.hasItemConformingToTypeIdentifier(UTType.plainText.identifier) {
                provider.loadObject(ofClass: NSString.self) { obj, _ in
                    if let text = obj as? String {
                        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
                        if let url = URL(string: trimmed), url.scheme == "http" || url.scheme == "https" {
                            acc.addRemote(url)
                        } else if acceptPlainText && !trimmed.isEmpty,
                                  let url = AppDropDelegate.tempFile(
                                      data: Data(text.utf8), suggestedExt: "txt") {
                            acc.addFile(url)
                        }
                    }
                    group.leave()
                }
            } else {
                group.leave()
            }
        }

        // Bounded delivery: some providers (cancelled drags, odd
        // browser/file-promise payloads) never call their completion,
        // which would wedge this drop (and its highlight state)
        // forever. Deliver whatever arrived after 10s, exactly once.
        // The box nils its action after the first call, so a group that
        // never notifies doesn't pin the accumulator (and every URL in
        // it) and the completion closure forever.
        let delivery = OnceDelivery {
            completion(acc.takeFiles(), acc.takeRemotes())
        }
        group.notify(queue: .main) { delivery.deliver() }
        DispatchQueue.main.asyncAfter(deadline: .now() + 10) { delivery.deliver() }
    }

    func performDrop(info: DropInfo) -> Bool {
        let providers = info.itemProviders(for: [.fileURL, .url, .image, .html, .plainText, .text])
        let onFiles = self.onFiles
        let onRemoteURLs = self.onRemoteURLs
        let onExited = self.onExited
        Self.ingest(providers, acceptPlainText: true) { files, remotes in
            onExited()
            if !files.isEmpty { onFiles(files) }
            if !remotes.isEmpty { onRemoteURLs(remotes) }
        }
        return !providers.isEmpty
    }
}

/// Once-only delivery for ingest completion (group notify vs timeout).
/// Nils its action after the first call so the captured accumulator and
/// completion closure are released even if the group never notifies.
///
/// SAFETY: the only mutable state (`action`) is read and written under
/// `lock`, so concurrent `deliver()` calls are safe and the action runs
/// at most once.
private final class OnceDelivery: @unchecked Sendable {
    private let lock = NSLock()
    private var action: (() -> Void)?
    init(_ action: @escaping () -> Void) { self.action = action }
    func deliver() {
        lock.lock()
        let action = self.action
        self.action = nil
        lock.unlock()
        action?()
    }
}

/// Lock-protected collector for async drop/paste provider completions.
///
/// SAFETY: `files` and `remotes` are only touched while holding `lock`,
/// and every read returns a copied array, so the class can be shared
/// across provider completion queues.
private final class DropAccumulator: @unchecked Sendable {
    private let lock = NSLock()
    private var files: [URL] = []
    private var remotes: [URL] = []

    func addFile(_ url: URL) {
        lock.lock(); files.append(url); lock.unlock()
    }
    func addRemote(_ url: URL) {
        lock.lock(); remotes.append(url); lock.unlock()
    }
    var snapshotFiles: [URL] {
        lock.lock(); defer { lock.unlock() }; return files
    }
    /// Hand over and clear: after delivery the accumulator holds no
    /// URLs any more, even if a provider completes later.
    func takeFiles() -> [URL] {
        lock.lock(); defer { lock.unlock() }
        let out = files
        files = []
        return out
    }
    func takeRemotes() -> [URL] {
        lock.lock(); defer { lock.unlock() }
        let out = remotes
        remotes = []
        return out
    }
}

#if os(macOS)
/// Sole macOS drag destination: a frontmost overlay view registered
/// for all drag types, reading the dragging pasteboard directly.
/// (Two competing SwiftUI/AppKit destinations stall negotiation on
/// inactive windows — the alt-tab-to-activate symptom — so macOS
/// uses only this; iOS keeps the SwiftUI delegate below in the
/// modifier.)
private final class FileDragDestinationView: NSView {
    var onFiles: (([URL]) -> Void)?
    var onRemoteURLs: (([URL]) -> Void)?
    var onEntered: (() -> Void)?
    var onExited: (() -> Void)?

    /// One list for both inits: the pasteboard types this destination
    /// accepts (files, browser images, HTML and text).
    private static let draggedTypes: [NSPasteboard.PasteboardType] = [
        .fileURL, .URL, .png, NSPasteboard.PasteboardType("public.jpeg"), .tiff,
        NSPasteboard.PasteboardType("com.compuserve.gif"),
        NSPasteboard.PasteboardType("public.heic"),
        NSPasteboard.PasteboardType("org.webmproject.webp"), .html, .string,
    ]

    override init(frame: NSRect) {
        super.init(frame: frame)
        registerForDraggedTypes(Self.draggedTypes)
    }
    required init?(coder: NSCoder) {
        super.init(coder: coder)
        registerForDraggedTypes(Self.draggedTypes)
    }
    override func hitTest(_ point: NSPoint) -> NSView? { nil }

    override func draggingEntered(_ sender: NSDraggingInfo) -> NSDragOperation {
        onEntered?()
        return .copy
    }
    override func draggingExited(_ sender: NSDraggingInfo?) {
        onExited?()
    }
    override func prepareForDragOperation(_ sender: NSDraggingInfo) -> Bool { true }

    override func performDragOperation(_ sender: NSDraggingInfo) -> Bool {
        onExited?()
        let pb = sender.draggingPasteboard
        // Real paths / remote URLs first (Finder + browser links).
        if let urls = pb.readObjects(forClasses: [NSURL.self], options: nil) as? [URL], !urls.isEmpty {
            let files = urls.filter { $0.isFileURL }
            let remotes = urls.filter { !$0.isFileURL }
            // Files handed over through a temporary directory:
            // wait for the write to stabilize asynchronously
            // (source may still be writing them at commit time);
            // real user files pass through by reference.
            let group = DispatchGroup()
            let acc = DropAccumulator()
            for file in files {
                group.enter()
                AppDropDelegate.addResolvedFile(file, acc: acc, group: group)
            }
            if !remotes.isEmpty { onRemoteURLs?(remotes) }
            let deliverFiles = self.onFiles
            group.notify(queue: .main) {
                let owned = acc.snapshotFiles
                if !owned.isEmpty { deliverFiles?(owned) }
            }
            return true
        }
        // Raw image data (browser image drags): preserve the
        // source's suggested filename when it has one.
        for type in [NSPasteboard.PasteboardType.png, NSPasteboard.PasteboardType("public.jpeg"), .tiff, NSPasteboard.PasteboardType("com.compuserve.gif")] {
            if let data = pb.data(forType: type), !data.isEmpty,
               AppDropDelegate.hasKnownImageMagic(data) {
                let ext = type.rawValue.contains("jpeg") ? "jpg"
                    : type.rawValue.contains("gif") ? "gif"
                    : type.rawValue.contains("png") ? "png" : "tiff"
                if let url = AppDropDelegate.tempFile(data: data, suggestedExt: ext) {
                    onFiles?([url])
                }
                return true
            }
        }
        // HTML (wrapped links): extract the image, else the page.
        if let html = pb.string(forType: .html) {
            if let url = AppDropDelegate.htmlImageCandidate(html) {
                onRemoteURLs?([url])
            } else if let url = AppDropDelegate.tempFile(data: Data(html.utf8), suggestedExt: "html") {
                onFiles?([url])
            }
            return true
        }
        // Plain text: URL -> download, else text file.
        if let str = pb.string(forType: .string) {
            let trimmed = str.trimmingCharacters(in: .whitespacesAndNewlines)
            if let url = URL(string: trimmed), url.scheme == "http" || url.scheme == "https" {
                onRemoteURLs?([url])
            } else if !trimmed.isEmpty,
                      let url = AppDropDelegate.tempFile(data: Data(str.utf8), suggestedExt: "txt") {
                onFiles?([url])
            }
            return true
        }
        return false
    }
}

private struct FileDragDestinationRepresentable: NSViewRepresentable {
    var onFiles: ([URL]) -> Void
    var onRemoteURLs: ([URL]) -> Void
    var onEntered: () -> Void
    var onExited: () -> Void

    func makeNSView(context: Context) -> FileDragDestinationView {
        let view = FileDragDestinationView(frame: .zero)
        view.onFiles = onFiles
        view.onRemoteURLs = onRemoteURLs
        view.onEntered = onEntered
        view.onExited = onExited
        return view
    }
    func updateNSView(_ nsView: FileDragDestinationView, context: Context) {
        nsView.onFiles = onFiles
        nsView.onRemoteURLs = onRemoteURLs
        nsView.onEntered = onEntered
        nsView.onExited = onExited
    }
}
#endif

/// Drop ingress: AppKit destination overlay on macOS (single,
/// frontmost, pasteboard-based — activates correctly from inactive
/// windows), SwiftUI onDrop delegate elsewhere (iOS).
struct DropIngressModifier: ViewModifier {
    var onFiles: ([URL]) -> Void
    var onRemoteURLs: ([URL]) -> Void
    @Binding var isTargeted: Bool

    func body(content: Content) -> some View {
        #if os(macOS)
        content.overlay(
            FileDragDestinationRepresentable(
                onFiles: onFiles,
                onRemoteURLs: onRemoteURLs,
                onEntered: { isTargeted = true },
                onExited: { isDropTargetedReset() }
            )
            .allowsHitTesting(false)
        )
        #else
        content.onDrop(
            of: [.fileURL, .url, .image, .png, .jpeg, .tiff, .gif, .heic, .webP, .html, .plainText, .text],
            delegate: AppDropDelegate(
                onFiles: onFiles,
                onRemoteURLs: onRemoteURLs,
                onEntered: { isTargeted = true },
                onExited: { isDropTargetedReset() }
            )
        )
        #endif
    }

    private func isDropTargetedReset() { isTargeted = false }
}

/// Carries an NSItemProvider across @Sendable completion closures.
/// SAFETY: NSItemProvider is not Sendable, but it is only forwarded to
/// the next load attempt and never mutated, so sharing the reference is
/// safe.
private final class ProviderSendableBox: @unchecked Sendable {
    let provider: NSItemProvider
    init(_ provider: NSItemProvider) { self.provider = provider }
}
