import Foundation
import Vision

/// Document OCR via Apple Vision's `RecognizeDocumentsRequest`
/// (macOS/iOS 26+, the deployment target): structured paragraphs,
/// lists, tables and barcodes in one async call. Compiled into the
/// core's static Swift shim (core/build.rs) and exposed as
/// `md_ocr_document`; when it yields nothing the core falls through to
/// Apple Vision text-line recognition.
enum DocumentOCR {

    static func extract(from url: URL) async throws -> String {
        var request = RecognizeDocumentsRequest()
        request.textRecognitionOptions.useLanguageCorrection = true
        let observations = try await request.perform(on: url)
        guard let document = observations.first?.document else { return "" }
        return render(document)
    }

    static func render(_ doc: DocumentObservation.Container) -> String {
        func trimmed(_ s: String) -> String {
            s.trimmingCharacters(in: .whitespacesAndNewlines)
        }
        func topEdge(_ box: NormalizedRect) -> CGFloat { box.origin.y + box.height }
        func center(_ box: NormalizedRect) -> CGPoint {
            CGPoint(x: box.origin.x + box.width / 2, y: box.origin.y + box.height / 2)
        }

        let structuredBoxes = (doc.tables.map { $0.boundingRegion.boundingBox }
            + doc.lists.map { $0.boundingRegion.boundingBox })

        struct Block { var top: CGFloat; var order: Int; var text: String }
        var blocks: [Block] = []
        var serial = 0
        func push(_ box: NormalizedRect, _ text: String) {
            let t = trimmed(text)
            guard !t.isEmpty else { return }
            blocks.append(Block(top: topEdge(box), order: serial, text: t))
            serial += 1
        }

        for paragraph in doc.paragraphs {
            let box = paragraph.boundingRegion.boundingBox
            let c = center(box)
            // Lists and tables are rendered below; skip their paragraphs.
            if structuredBoxes.contains(where: { $0.cgRect.contains(c) }) { continue }
            push(box, paragraph.transcript)
        }
        for list in doc.lists {
            var lines: [String] = []
            for item in list.items {
                var text = trimmed(item.itemString)
                if text.isEmpty {
                    text = trimmed(item.content.text.transcript)
                }
                if text.isEmpty { continue }
                let marker = trimmed(item.markerString)
                if !marker.isEmpty, !text.hasPrefix(marker) {
                    lines.append(text.first?.isNumber == true ? text : "- \(text)")
                } else {
                    lines.append(text.hasPrefix("-") || text.first?.isNumber == true ? text : "- \(text)")
                }
            }
            if !lines.isEmpty {
                push(list.boundingRegion.boundingBox, lines.joined(separator: "\n"))
            }
        }
        for table in doc.tables where !table.rows.isEmpty {
            func cellText(_ cell: DocumentObservation.Container.Table.Cell) -> String {
                trimmed(cell.content.text.transcript)
                    .split(whereSeparator: { $0.isNewline })
                    .joined(separator: " ")
                    .replacingOccurrences(of: "|", with: "\\|")
            }
            let header = table.rows[0].map(cellText)
            var lines = ["| \(header.joined(separator: " | ")) |",
                         "| \(header.map { _ in "---" }.joined(separator: " | ")) |"]
            for row in table.rows.dropFirst() {
                lines.append("| \(row.map(cellText).joined(separator: " | ")) |")
            }
            push(table.boundingRegion.boundingBox, lines.joined(separator: "\n"))
        }

        // Vision boxes use a bottom-left origin, so the larger top edge
        // comes first in reading order; ties keep Vision's own sequence.
        blocks.sort {
            if $0.top != $1.top { return $0.top > $1.top }
            return $0.order < $1.order
        }

        var parts: [String] = []
        if let title = doc.title.map({ trimmed($0.transcript) }), !title.isEmpty {
            parts.append("# \(title)")
            if let dup = blocks.firstIndex(where: { $0.text == title }) {
                blocks.remove(at: dup)
            }
        }
        parts.append(contentsOf: blocks.map(\.text))
        for barcode in doc.barcodes {
            if let payload = barcode.payloadString, !payload.isEmpty {
                parts.append("- Barcode (\(barcode.symbology)): \(payload)")
            }
        }

        let joined = parts.joined(separator: "\n\n")
        if !joined.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            return joined + "\n"
        }
        let all = trimmed(doc.text.transcript)
        return all.isEmpty ? "" : all + "\n"
    }
}
