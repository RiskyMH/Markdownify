import SwiftUI

/// Native text view for large outputs. A single SwiftUI `Text` lays out
/// the *entire* document up front, which freezes the UI on multi-MB
/// conversions; NSTextView/UITextView lay out lazily (like TextEdit),
/// so scrolling a 1.6 MB document stays smooth. Used past a length
/// threshold; smaller outputs keep the SwiftUI highlighted Text.
struct PreviewTextView: View {
    let markdown: String
    /// False for verbatim plain-text sources (.txt/.log).
    var applyHighlight: Bool = true
    /// True while the job streams: the text only grows, so updates can
    /// be appended by length instead of re-checked/replaced.
    var isStreaming: Bool = false
    /// Cheap document identity (job id + output revision) for change
    /// detection.
    var identity: AnyHashable = 0

    /// Length above which SwiftUI Text layout starts to hurt.
    static let largeTextThreshold = 60_000
    /// While streaming the small-document path re-lays-out the whole
    /// `Text` on every sync; hand it to the native (append-friendly)
    /// view much earlier.
    static let streamingTextThreshold = 12_000

    static func threshold(isStreaming: Bool) -> Int {
        isStreaming ? streamingTextThreshold : largeTextThreshold
    }

    var body: some View {
        PlatformPreviewTextView(
            markdown: markdown,
            applyHighlight: applyHighlight,
            isStreaming: isStreaming,
            identity: identity)
    }
}

#if os(macOS)
import AppKit

private struct PlatformPreviewTextView: NSViewRepresentable {
    let markdown: String
    let applyHighlight: Bool
    let isStreaming: Bool
    let identity: AnyHashable

    /// What we last wrote. Reading it back via textView.string bridges
    /// the whole document into a fresh Swift String on every update
    /// (several times a second while streaming), so track only the UTF-8
    /// length: keeping the full string here would alias the store's
    /// buffer and make its next append COW-copy the document.
    final class Coordinator {
        var identity: AnyHashable?
        var appliedCount = 0
        /// A full-document highlight is in flight; appends wait for it
        /// so they can't race ahead of the text they extend.
        var pendingCount: Int?
        var generation = 0
    }

    func makeCoordinator() -> Coordinator { Coordinator() }

    func makeNSView(context: Context) -> NSScrollView {
        let scroll = NSScrollView()
        scroll.drawsBackground = false
        scroll.borderType = .noBorder
        scroll.hasVerticalScroller = true

        let textView = NSTextView()
        textView.isEditable = false
        textView.isSelectable = true
        textView.textColor = .labelColor
        textView.font = NSFont.monospacedSystemFont(ofSize: 13, weight: .regular)
        textView.textContainerInset = NSSize(width: 20, height: 20)
        textView.backgroundColor = .clear
        textView.drawsBackground = false
        textView.isVerticallyResizable = true
        textView.isHorizontallyResizable = false
        textView.autoresizingMask = [.width]
        textView.textContainer?.widthTracksTextView = true
        scroll.documentView = textView
        apply(textView, context.coordinator)
        return scroll
    }

    func updateNSView(_ scrollView: NSScrollView, context: Context) {
        guard let textView = scrollView.documentView as? NSTextView else { return }
        apply(textView, context.coordinator)
    }

    /// SwiftUI AttributedString conversion drops foreground colors
    /// (runs arrive with nil foreground, which AppKit renders black).
    private func fixedColors(_ s: NSAttributedString) -> NSAttributedString {
        let out = NSMutableAttributedString(attributedString: s)
        var missing: [NSRange] = []
        out.enumerateAttributes(in: NSRange(location: 0, length: out.length)) { attrs, range, _ in
            if attrs[.foregroundColor] == nil { missing.append(range) }
        }
        for r in missing {
            out.addAttribute(.foregroundColor, value: NSColor.labelColor, range: r)
        }
        return out
    }

    private func apply(_ textView: NSTextView, _ coordinator: Coordinator) {
        let text = markdown
        let count = text.utf8.count
        // A full apply is in flight. Appends wait for it (they would race
        // the text they extend), but a newer document must still be
        // scheduled: superseding bumps the generation below, so the old
        // result is dropped instead of leaving its document on screen.
        if coordinator.pendingCount != nil {
            if isStreaming, coordinator.identity == identity { return }
            if coordinator.identity == identity, coordinator.pendingCount == count { return }
        }

        // Streaming append: a running job only grows its text, so trust
        // the tracked length instead of an O(n) hasPrefix check.
        if isStreaming, coordinator.identity == identity, count > coordinator.appliedCount {
            let suffix = String(decoding: text.utf8.dropFirst(coordinator.appliedCount), as: UTF8.self)
            coordinator.appliedCount = count
            let attr = applyHighlight
                ? MarkdownHighlight.highlight(suffix)
                : MarkdownHighlight.plain(suffix)
            textView.textStorage?.append(fixedColors(NSAttributedString(attr)))
            return
        }

        // Same identity and length: assume unchanged (the store only
        // replaces output at terminal/reflow, which changes length or
        // arrives with a new identity key).
        guard coordinator.identity != identity || coordinator.appliedCount != count else { return }

        coordinator.identity = identity
        coordinator.pendingCount = count
        coordinator.generation &+= 1
        let generation = coordinator.generation
        let highlight = applyHighlight
        Task { @MainActor in
            // Tokenizing/attributing the whole document is the expensive
            // part: run it off the main thread, apply only if current.
            let attr = await Task.detached(priority: .userInitiated) {
                highlight ? MarkdownHighlight.highlight(text) : MarkdownHighlight.plain(text)
            }.value
            guard coordinator.generation == generation else { return }
            textView.textStorage?.setAttributedString(fixedColors(NSAttributedString(attr)))
            coordinator.appliedCount = count
            coordinator.pendingCount = nil
        }
    }
}
#else
import UIKit

private struct PlatformPreviewTextView: UIViewRepresentable {
    let markdown: String
    let applyHighlight: Bool
    let isStreaming: Bool
    let identity: AnyHashable

    /// What we last wrote (see the AppKit coordinator): track the UTF-8
    /// length, not the string, to avoid aliasing the store's buffer.
    final class Coordinator {
        var identity: AnyHashable?
        var appliedCount = 0
        var pendingCount: Int?
        var generation = 0
    }

    func makeCoordinator() -> Coordinator { Coordinator() }

    func makeUIView(context: Context) -> UITextView {
        let textView = UITextView()
        textView.isEditable = false
        textView.isSelectable = true
        textView.textColor = .label
        textView.font = UIFont.monospacedSystemFont(ofSize: 13, weight: .regular)
        textView.textContainerInset = UIEdgeInsets(top: 20, left: 20, bottom: 20, right: 20)
        textView.backgroundColor = .clear
        apply(textView, context.coordinator)
        return textView
    }

    func updateUIView(_ uiView: UITextView, context: Context) {
        apply(uiView, context.coordinator)
    }

    private func fixedColors(_ s: NSAttributedString) -> NSAttributedString {
        let out = NSMutableAttributedString(attributedString: s)
        var missing: [NSRange] = []
        out.enumerateAttributes(in: NSRange(location: 0, length: out.length)) { attrs, range, _ in
            if attrs[.foregroundColor] == nil { missing.append(range) }
        }
        for r in missing {
            out.addAttribute(.foregroundColor, value: UIColor.label, range: r)
        }
        return out
    }

    private func apply(_ textView: UITextView, _ coordinator: Coordinator) {
        let text = markdown
        let count = text.utf8.count
        // See the AppKit path: appends wait for an in-flight full apply,
        // but a newer document supersedes it instead of being dropped.
        if coordinator.pendingCount != nil {
            if isStreaming, coordinator.identity == identity { return }
            if coordinator.identity == identity, coordinator.pendingCount == count { return }
        }

        if isStreaming, coordinator.identity == identity, count > coordinator.appliedCount {
            let suffix = String(decoding: text.utf8.dropFirst(coordinator.appliedCount), as: UTF8.self)
            coordinator.appliedCount = count
            let attr = applyHighlight
                ? MarkdownHighlight.highlight(suffix)
                : MarkdownHighlight.plain(suffix)
            textView.textStorage.append(fixedColors(NSAttributedString(attr)))
            return
        }

        guard coordinator.identity != identity || coordinator.appliedCount != count else { return }

        coordinator.identity = identity
        coordinator.pendingCount = count
        coordinator.generation &+= 1
        let generation = coordinator.generation
        let highlight = applyHighlight
        Task { @MainActor in
            let attr = await Task.detached(priority: .userInitiated) {
                highlight ? MarkdownHighlight.highlight(text) : MarkdownHighlight.plain(text)
            }.value
            guard coordinator.generation == generation else { return }
            textView.attributedText = fixedColors(NSAttributedString(attr))
            coordinator.appliedCount = count
            coordinator.pendingCount = nil
        }
    }
}
#endif
