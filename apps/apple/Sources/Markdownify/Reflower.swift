import Foundation
import FoundationModels

/// Reflow = rewrap extracted lines into readable paragraphs
/// WITHOUT changing content. Apple Intelligence (Foundation Models,
/// on-device) does the smart version when available; the Rust core's
/// deterministic heuristic (`CoreBridge.reflow`) is the instant
/// preview and the fallback on devices without Apple Intelligence.
enum Reflower {

    static var isAIAvailable: Bool {
        if case .available = SystemLanguageModel.default.availability {
            return true
        }
        return false
    }

    /// Why AI reflow isn't available right now, for Settings UI.
    static var unavailableReasonText: String? {
        switch SystemLanguageModel.default.availability {
        case .available:
            return nil
        case .unavailable(let reason):
            switch reason {
            case .deviceNotEligible:
                return "This device isn't eligible for Apple Intelligence."
            case .appleIntelligenceNotEnabled:
                return "Enable Apple Intelligence in System Settings to use AI reflow."
            case .modelNotReady:
                return "The Apple Intelligence model is still downloading."
            @unknown default:
                return "Apple Intelligence is unavailable."
            }
        }
    }

    /// AI reflow, or nil (caller falls back to the heuristic).
    /// Instructions demand word preservation: no adding, removing,
    /// rewording, or translating — only line-joining.
    static func aiReflow(_ raw: String) async -> String? {
        guard isAIAvailable, !raw.trimmingCharacters(in: CharacterSet.whitespacesAndNewlines).isEmpty else {
            return nil
        }
        let session = LanguageModelSession(instructions: """
            You fix line wrapping in extracted document text. Rules:
            - Preserve every blank line exactly as a paragraph or utterance \
              boundary. Never merge text across a blank line, and never \
              turn separate short utterances or sentences into one paragraph.
            - Only within a single paragraph (no blank lines inside), join \
              lines that were broken mid-sentence and remove end-of-line \
              hyphenation. If a line is already a complete short sentence \
              or utterance on its own line, leave it exactly as it is.
            - Forms, cover sheets, tables, and contents pages: preserve \
              every field/label/value on its own line. Never collapse a \
              page of short fields, labels, or table cells into one \
              paragraph — when in doubt, leave the line breaks untouched.
            - Do NOT add, remove, rephrase, summarize, translate, or correct \
              words — every word must be preserved exactly as given, in order.
            - Preserve markdown headings, lists, tables, and code fences \
              exactly as they are. Normalize stray bullet characters (•, ·) to "- ".
            - Return ONLY the reflowed text.
            """)
        session.prewarm()
        var pieces: [String] = []
        for chunk in chunks(of: raw, maxChars: 3500) {
            // A superseded pass must stop issuing model calls (and
            // release the raw string) instead of finishing the whole doc.
            if Task.isCancelled { return nil }
            do {
                // Greedy sampling keeps reflow deterministic: the same
                // input yields the same paragraph joins every run (the
                // default sampler wanders).
                let response = try await session.respond(
                    to: chunk,
                    options: GenerationOptions(sampling: .greedy))
                let text = response.content
                if Task.isCancelled { return nil }
                if text.trimmingCharacters(in: CharacterSet.whitespacesAndNewlines).isEmpty {
                    return nil
                }
                pieces.append(text)
            } catch {
                return nil
            }
        }
        let joined = pieces.joined(separator: "\n\n")
        // Sanity guard: if the model collapsed paragraphs or changed the
        // word count materially, reject it and keep the heuristic/raw.
        let rawParagraphs = raw.components(separatedBy: "\n\n").filter { !$0.trimmingCharacters(in: CharacterSet.whitespacesAndNewlines).isEmpty }.count
        let outParagraphs = joined.components(separatedBy: "\n\n").filter { !$0.trimmingCharacters(in: CharacterSet.whitespacesAndNewlines).isEmpty }.count
        if rawParagraphs >= 4 && outParagraphs < rawParagraphs / 2 {
            return nil
        }
        let rawWords = raw.split(whereSeparator: { $0.isWhitespace }).count
        let outWords = joined.split(whereSeparator: { $0.isWhitespace }).count
        if rawWords > 0 && abs(outWords - rawWords) > max(2, rawWords / 20) {
            return nil
        }
        // Form/table guard: label-heavy text (colon labels, dates, codes)
        // must keep most of its line breaks — a one-paragraph collapse
        // means the model ignored the layout, so reject and fall back.
        let rawLines = raw.components(separatedBy: "\n").filter { !$0.trimmingCharacters(in: CharacterSet.whitespacesAndNewlines).isEmpty }
        let colonLabels = rawLines.filter { $0.trimmingCharacters(in: CharacterSet.whitespacesAndNewlines).hasSuffix(":") }.count
        if colonLabels >= 3 {
            let outLines = joined.components(separatedBy: "\n").filter { !$0.trimmingCharacters(in: CharacterSet.whitespacesAndNewlines).isEmpty }.count
            if outLines < rawLines.count / 2 {
                return nil
            }
        }
        return joined.trimmingCharacters(in: CharacterSet.whitespacesAndNewlines).isEmpty ? nil : joined
    }

    /// Split on paragraph boundaries into <=maxChars pieces (the on-device
    /// model's context is limited; long PDFs are processed per section).
    static func chunks(of text: String, maxChars: Int) -> [String] {
        var result: [String] = []
        var current = ""
        for para in text.components(separatedBy: "\n\n") {
            if para.count > maxChars {
                if !current.isEmpty {
                    result.append(current)
                    current = ""
                }
                // Single oversized paragraph: hard-split on characters.
                var rest = para[...]
                while rest.count > maxChars {
                    let idx = rest.index(rest.startIndex, offsetBy: maxChars)
                    result.append(String(rest[..<idx]))
                    rest = rest[idx...]
                }
                current = String(rest)
            } else if current.count + para.count + 2 > maxChars {
                // Only flush a non-empty carry: an oversized first
                // paragraph must not emit an empty chunk.
                if !current.isEmpty {
                    result.append(current)
                }
                current = para
            } else {
                if !current.isEmpty {
                    current += "\n\n"
                }
                current += para
            }
        }
        if !current.isEmpty {
            result.append(current)
        }
        return result.isEmpty ? [text] : result
    }
}
