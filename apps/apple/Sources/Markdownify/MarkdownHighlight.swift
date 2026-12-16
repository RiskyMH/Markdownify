import SwiftUI

/// Basic Markdown syntax highlighting for the read-only preview:
/// headings (size/weight by level), bold/italic/code spans, link text.
/// Markers stay visible (this previews the raw Markdown, not a rendered
/// document). Built by concatenating styled segments — no subrange
/// attribute surgery — so indices can never go out of sync.
enum MarkdownHighlight {

    /// Platform label color. SwiftUI's `.primary` does NOT survive
    /// conversion to NSAttributedString/NSAttributedString (it
    /// becomes a missing foreground attribute, which AppKit/UIKit
    /// render as black) — the large-document black-text bug. The
    /// platform label color is dynamic and converts correctly.
    static var primaryColor: Color {
        #if os(macOS)
        Color(nsColor: .labelColor)
        #else
        Color(uiColor: .label)
        #endif
    }

    private enum Kind {
        case plain, marker, code, bold, italic, linkText, linkURL, heading, fence
    }

    private struct Token {
        var range: Range<String.Index>
        var kind: Kind
    }

    // Compiled once: creating NSRegularExpression per line is a major
    // cost on large documents. try?: the patterns are constant literals,
    // but a bad one must only drop that style, never crash the preview.
    private static let codeRegex = try? NSRegularExpression(pattern: "`([^`]+)`")
    private static let boldRegex = try? NSRegularExpression(pattern: "\\*\\*([^*]+)\\*\\*")
    private static let italicRegex = try? NSRegularExpression(pattern: "(?<!\\*)\\*([^\\*\\n]+)\\*(?!\\*)")
    private static let linkRegex = try? NSRegularExpression(pattern: "\\[([^\\]]+)\\]\\(([^)]+)\\)")

    /// Highlighting is cosmetic — cap it so huge documents stay snappy
    /// (the remainder renders plain, still selectable/copyable).
    static let highlightCharCap = 30_000

    static func highlight(_ markdown: String) -> AttributedString {
        if markdown.count > highlightCharCap {
            let allLines = markdown.components(separatedBy: "\n")
            var headCount = 0
            var headLines: [String] = []
            var idx = 0
            for line in allLines {
                if headCount + line.count > highlightCharCap { break }
                headLines.append(line)
                headCount += line.count + 1
                idx += 1
            }
            var result = highlight(headLines.joined(separator: "\n"))
            let tailText = allLines[idx...].joined(separator: "\n")
            if !tailText.isEmpty {
                // The head is a complete line (no trailing newline): keep
                // the boundary with the first tail line.
                if !result.characters.isEmpty {
                    result += AttributedString("\n")
                }
                var tail = AttributedString(tailText)
                tail.font = .system(.body, design: .monospaced)
                tail.foregroundColor = primaryColor
                result.append(tail)
            }
            return result
        }
        var result = AttributedString()
        var inFence = false
        let lines = markdown.split(separator: "\n", omittingEmptySubsequences: false)
        for (i, rawLine) in lines.enumerated() {
            let line = String(rawLine)
            if line.trimmingCharacters(in: .whitespaces).hasPrefix("```") {
                inFence.toggle()
                result += piece(line, kind: .fence)
            } else if inFence {
                result += piece(line, kind: .fence)
            } else {
                result += styledLine(line)
            }
            if i < lines.count - 1 {
                result += AttributedString("\n")
            }
        }
        return result
    }

    /// Unstyled text (verbatim .txt/.log previews): same font, no
    /// Markdown tokenizing. Explicit .primary matters: runs with no
    /// foreground color convert to black in NSTextView/UITextView
    /// (AppKit defaults missing color to black, not label color),
    /// which is the "black text" bug on dark backgrounds.
    static func plain(_ text: String) -> AttributedString {
        var attr = AttributedString(text)
        attr.font = .system(.body, design: .monospaced)
        attr.foregroundColor = primaryColor
        return attr
    }

    private static func piece(_ text: String, kind: Kind) -> AttributedString {
        var attr = AttributedString(text)
        attr.foregroundColor = primaryColor
        switch kind {
        case .plain:
            break
        case .marker, .fence:
            attr.font = .system(.body, design: .monospaced)
            attr.foregroundColor = .secondary
        case .code:
            attr.font = .system(.body, design: .monospaced).weight(.semibold)
        case .bold:
            attr.font = .system(.body).weight(.bold)
        case .italic:
            attr.font = .system(.body).italic()
        case .linkText:
            attr.underlineStyle = .single
            attr.foregroundColor = .accentColor
        case .linkURL:
            attr.foregroundColor = .secondary
        case .heading:
            attr.font = .system(.body).weight(.bold)
        }
        return attr
    }

    private static func styledLine(_ line: String) -> AttributedString {
        // Headings: whole line bold/sized, # markers dimmed.
        let trimmed = line.drop(while: { $0 == " " })
        let hashes = trimmed.prefix(while: { $0 == "#" }).count
        if hashes >= 1, hashes <= 6, trimmed.dropFirst(hashes).first == " " {
            let leading = line.prefix(while: { $0 == " " }).count
            let markerEnd = line.index(line.startIndex, offsetBy: leading + hashes)
            let sizes: [CGFloat] = [22, 19, 17, 16, 15, 15]
            var head = AttributedString(String(line[..<markerEnd]))
            head.foregroundColor = .secondary
            head.font = .system(size: sizes[hashes - 1]).weight(.bold)
            var rest = AttributedString(String(line[markerEnd...]))
            rest.font = .system(size: sizes[hashes - 1]).weight(.bold)
            rest.foregroundColor = primaryColor
            return head + rest
        }

        // Collect styled tokens (inner ranges), priority: code > link > bold > italic.
        var tokens: [Token] = []
        var claimed: [Range<String.Index>] = []
        func overlaps(_ r: Range<String.Index>) -> Bool {
            claimed.contains { r.lowerBound < $0.upperBound && $0.lowerBound < r.upperBound }
        }
        func collect(regex: NSRegularExpression?, innerGroup: Int, kind: Kind, markerKind: Kind?) {
            guard let regex else { return }
            for match in regex.matches(in: line, range: NSRange(line.startIndex..., in: line)) {
                guard let whole = Range(match.range, in: line),
                      match.numberOfRanges > innerGroup + 1,
                      let inner = Range(match.range(at: innerGroup + 1), in: line),
                      !overlaps(whole) else { continue }
                claimed.append(whole)
                if let markerKind {
                    if whole.lowerBound < inner.lowerBound {
                        tokens.append(Token(range: whole.lowerBound..<inner.lowerBound, kind: markerKind))
                    }
                    if inner.upperBound < whole.upperBound {
                        tokens.append(Token(range: inner.upperBound..<whole.upperBound, kind: markerKind))
                    }
                }
                tokens.append(Token(range: inner, kind: kind))
            }
        }
        collect(regex: codeRegex, innerGroup: 0, kind: .code, markerKind: .marker)
        collect(regex: linkRegex, innerGroup: 0, kind: .linkText, markerKind: .marker)
        collect(regex: boldRegex, innerGroup: 0, kind: .bold, markerKind: .marker)
        collect(regex: italicRegex, innerGroup: 0, kind: .italic, markerKind: .marker)

        tokens.sort { $0.range.lowerBound < $1.range.lowerBound }
        var result = AttributedString()
        var pos = line.startIndex
        for token in tokens {
            if pos < token.range.lowerBound {
                result += piece(String(line[pos..<token.range.lowerBound]), kind: .plain)
            }
            result += piece(String(line[token.range]), kind: token.kind)
            pos = token.range.upperBound
        }
        if pos < line.endIndex {
            result += piece(String(line[pos...]), kind: .plain)
        }
        return result
    }
}

/// Highlighted markdown text with a result cache: recomputes only when
/// the input actually changes (detached, off the main thread), never on
/// mere re-renders (hover/resize/selection changes).
struct CachedHighlightText: View {
    let markdown: String
    /// False for verbatim plain-text sources (.txt/.log): their
    /// content is literal, so Markdown tokenizing would restyle
    /// `# comment` lines as headings, `*word*` as italic, etc.
    var applyHighlight: Bool = true
    /// True while the job is still streaming: render plain appended
    /// text only — no highlight recomputation per delta. The single
    /// highlight pass runs once streaming finishes.
    var isStreaming: Bool = false
    /// Cheap identity of the document (job id + output revision).
    /// Combined with the O(1) utf8 length it avoids hashing the whole
    /// string per body (measured 0.6 ms per MB) while keeping
    /// same-length documents apart.
    var identity: AnyHashable = 0
    @State private var cached: AttributedString?
    @State private var cachedHash: Int?

    private var cacheKey: Int {
        var hasher = Hasher()
        hasher.combine(identity)
        hasher.combine(markdown.utf8.count)
        hasher.combine(applyHighlight)
        hasher.combine(isStreaming)
        return hasher.finalize()
    }

    var body: some View {
        Group {
            if isStreaming {
                Text(markdown)
            } else if let cached, cachedHash == cacheKey {
                Text(cached)
            } else {
                Text(markdown)
            }
        }
        .font(.system(.body, design: .monospaced))
        .foregroundStyle(.primary)
        .textSelection(.enabled)
        .task(id: cacheKey) {
            if isStreaming { return } // highlight pass runs once, at the end
            let key = cacheKey
            if cachedHash != key {
                // Release the previous document's highlight while the
                // new pass runs: a stale full-document AttributedString
                // is the main memory cost of this view.
                cached = nil
                cachedHash = nil
            }
            let applyHighlight = applyHighlight
            let result = await Task.detached(priority: .utility) {
                applyHighlight
                    ? MarkdownHighlight.highlight(markdown)
                    : MarkdownHighlight.plain(markdown)
            }.value
            // The detached pass can't be cancelled once started, but a
            // superseded task must not publish its stale result.
            guard !Task.isCancelled else { return }
            cached = result
            cachedHash = key
        }
    }
}
