import Foundation
import AVFoundation
import CoreMedia
import PDFKit
import Contacts
import UniformTypeIdentifiers
import Vision
#if os(macOS)
import CoreServices
#endif
#if os(macOS)
import AppKit
#else
import UIKit
#endif

/// Swift-only native parsers exposed to the Rust core over C ABI:
/// embedded captions, scanned-PDF page rasterization (OCR stays in
/// Rust), in-memory document OCR, rich-text documents, and vCard
/// contacts. Each returns nil on failure so Rust falls
/// back to its pure-Rust paths. All are synchronous wrappers
/// (semaphore-bridged) matching the document-OCR shim contract:
/// malloc'd UTF-8 string out (free with md_ocr_document_free),
/// or nil.
enum NativeParsers {

    // MARK: - Embedded captions (AVAsset legible track)

    static func extractCaptions(url: URL) async -> String? {
        let asset = AVURLAsset(url: url)
        guard let tracks = try? await asset.load(.tracks) else { return nil }
        var track: AVAssetTrack?
        for candidate in tracks {
            let characteristics = try? await candidate.load(.mediaCharacteristics)
            if characteristics?.contains(.legible) == true {
                track = candidate
                break
            }
        }
        guard let track else { return nil }

        guard let reader = try? AVAssetReader(asset: asset) else { return nil }
        let output = AVAssetReaderTrackOutput(track: track, outputSettings: nil)
        reader.add(output)
        guard reader.startReading() else { return nil }

        var lines: [String] = []
        var lastText = ""
        while reader.status == .reading {
            guard let sample = output.copyNextSampleBuffer() else { break }
            let seconds = CMTimeGetSeconds(CMSampleBufferGetPresentationTimeStamp(sample))
            guard let block = CMSampleBufferGetDataBuffer(sample) else { continue }
            let length = CMBlockBufferGetDataLength(block)
            guard length > 0 else { continue }
            var bytes = [UInt8](repeating: 0, count: length)
            guard CMBlockBufferCopyDataBytes(block, atOffset: 0, dataLength: length, destination: &bytes) == kCMBlockBufferNoErr else { continue }
            let data = Data(bytes)
            let text = parseCaptionSample(data)
            if text.isEmpty {
                lastText = ""
                continue
            }
            if text != lastText {
                lines.append("- [\(timestamp(seconds))] \(text)")
                lastText = text
            }
        }
        if lines.isEmpty { return nil }
        return "# Captions\n\n" + lines.joined(separator: "\n") + "\n"
    }

    static func parseCaptionSample(_ data: Data) -> String {
        func clean(_ s: String) -> String {
            // Drop NUL/control bytes (empty tx3g samples are 00 00):
            // a NUL would truncate the C string returned to Rust.
            let stripped = s.unicodeScalars.filter { scalar in
                scalar.value >= 0x20 || scalar == "\n" || scalar == "\t" || scalar == "\r"
            }
            let s = String(String.UnicodeScalarView(stripped))
            return s.split(whereSeparator: { $0.isNewline })
                .joined(separator: " ")
                .trimmingCharacters(in: .whitespacesAndNewlines)
        }
        if let s = String(data: data, encoding: .utf8), s.contains("-->") {
            // WebVTT sample: drop timing/header lines.
            let body = s.split(separator: "\n")
                .filter { !$0.contains("-->") && $0 != "WEBVTT" }
                .joined(separator: " ")
            return clean(body)
        }
        // tx3g: 2-byte big-endian length prefix + UTF-8 text.
        if data.count >= 2 {
            let len = (Int(data[0]) << 8) | Int(data[1])
            if len > 0 && len <= data.count - 2,
               let s = String(data: data.subdata(in: 2..<(2 + len)), encoding: .utf8) {
                return clean(s)
            }
        }
        return String(data: data, encoding: .utf8).map(clean) ?? ""
    }

    static func timestamp(_ seconds: Double) -> String {
        guard seconds.isFinite && seconds >= 0 else { return "00:00:00" }
        let t = Int(seconds)
        return String(format: "%02d:%02d:%02d", t / 3600, (t % 3600) / 60, t % 60)
    }

    // MARK: - Scanned PDF page rasterization (render only)

    /// Encode a rendered page as PNG. AppKit/UIKit are already imported
    /// for their PDFKit thumbnail types on each platform.
    static func pngData(from cgImage: CGImage) -> Data? {
        #if os(macOS)
        return NSBitmapImageRep(cgImage: cgImage).representation(using: .png, properties: [:])
        #else
        return UIImage(cgImage: cgImage).pngData()
        #endif
    }

    /// Rasterize one page with PDFKit and return base64 PNG. The host's
    /// ONLY job is rendering: OCR, DPI caps, caching and duplicate-page
    /// detection all live in the Rust core. The text layer is extracted
    /// separately by `pdfAllText`, so this never reads `page.string`.
    static func pdfRenderPage(url: URL, pageIndex: Int) -> String? {
        guard let doc = PDFDocument(url: url),
              pageIndex >= 0, pageIndex < doc.pageCount,
              let page = doc.page(at: pageIndex)
        else { return nil }
        let bounds = page.bounds(for: .mediaBox)
        guard bounds.width > 0, bounds.height > 0 else { return nil }
        // ~2000px on the longest side keeps OCR legible without huge
        // payloads; the core enforces its own hard cap on top.
        let scale = min(2000 / bounds.width, 2000 / bounds.height)
        let size = CGSize(width: max(1, bounds.width * scale),
                          height: max(1, bounds.height * scale))
        let cgImage: CGImage?
        #if os(macOS)
        cgImage = page.thumbnail(of: size, for: .mediaBox)
            .cgImage(forProposedRect: nil, context: nil, hints: nil)
        #else
        cgImage = page.thumbnail(of: size, for: .mediaBox).cgImage
        #endif
        guard let cgImage, let png = pngData(from: cgImage) else { return nil }
        return png.base64EncodedString()
    }

    // MARK: - In-memory document OCR (scanned page bytes)

    /// Vision document OCR directly on image bytes (Data overload), so a
    /// rasterized page never needs a temp file when the core is on Apple.
    static func ocrImageData(data: Data) async -> String? {
        var request = RecognizeDocumentsRequest()
        request.textRecognitionOptions.useLanguageCorrection = true
        guard let observations = try? await request.perform(on: data),
              let document = observations.first?.document
        else { return nil }
        let rendered = DocumentOCR.render(document)
        return rendered.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? nil : rendered
    }

    /// All pages' PDFKit text joined by U+001E (record separator):
    /// some PDFs (custom subset font encodings) extract as glyph-code
    /// garbage through other extractors while PDFKit, which applies
    /// the font's own encoding/ToUnicode, reads them correctly.
    static func pdfAllText(url: URL) -> String? {
        guard let doc = PDFDocument(url: url) else { return nil }
        var parts: [String] = []
        parts.reserveCapacity(doc.pageCount)
        for i in 0..<doc.pageCount {
            parts.append(doc.page(at: i)?.string ?? "")
        }
        return parts.joined(separator: "\u{1e}")
    }

    // MARK: - Rich text (.doc/.docx/.rtf/.rtfd/.webarchive via AppKit)

    static func richText(url: URL, ext: String) -> String? {
        let options: [NSAttributedString.DocumentReadingOptionKey: Any]
        #if os(macOS)
        switch ext {
        case "doc":
            options = [.documentType: NSAttributedString.DocumentType.docFormat]
        case "docx":
            options = [.documentType: NSAttributedString.DocumentType.officeOpenXML]
        case "rtfd":
            options = [.documentType: NSAttributedString.DocumentType.rtfd]
        case "webarchive":
            options = [.documentType: NSAttributedString.DocumentType.webArchive]
        default:
            options = [.documentType: NSAttributedString.DocumentType.rtf]
        }
        #else
        switch ext {
        case "rtfd":
            options = [.documentType: NSAttributedString.DocumentType.rtfd]
        case "rtf":
            options = [.documentType: NSAttributedString.DocumentType.rtf]
        default:
            return nil
        }
        #endif
        guard let attr = try? NSAttributedString(url: url, options: options, documentAttributes: nil) else {
            return nil
        }
        let s = Self.attributedStringToMarkdown(attr)
        return s.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? nil : s
    }

    /// Preserve bold/italic/links from the attributed runs instead of
    /// flattening to plain text. Paragraph breaks (\n) pass through.
    static func attributedStringToMarkdown(_ attr: NSAttributedString) -> String {
        var markdown = ""
        let fullRange = NSRange(location: 0, length: attr.length)
        attr.enumerateAttributes(in: fullRange, options: []) { attrs, range, _ in
            var chunk = attr.attributedSubstring(from: range).string
            if chunk.isEmpty { return }
            var bold = false
            var italic = false
            #if os(macOS)
            if let font = attrs[.font] as? NSFont {
                let traits = font.fontDescriptor.symbolicTraits
                bold = traits.contains(.bold)
                italic = traits.contains(.italic)
            }
            #else
            if let font = attrs[.font] as? UIFont {
                let traits = font.fontDescriptor.symbolicTraits
                bold = traits.contains(.traitBold)
                italic = traits.contains(.traitItalic)
            }
            #endif
            if bold && italic {
                chunk = "***\(chunk)***"
            } else if bold {
                chunk = "**\(chunk)**"
            } else if italic {
                chunk = "*\(chunk)*"
            }
            if let link = attrs[.link] as? URL {
                chunk = "[\(chunk)](\(link.absoluteString))"
            } else if let linkStr = attrs[.link] as? String, !linkStr.isEmpty {
                chunk = "[\(chunk)](\(linkStr))"
            }
            markdown += chunk
        }
        return markdown
    }

    // MARK: - Media metadata (AVAsset common metadata)

    static func mediaMetadata(url: URL) async -> String? {
        let asset = AVURLAsset(url: url)
        var lines: [String] = []
        if let items = try? await asset.load(.commonMetadata), !items.isEmpty {
            // Content-bearing fields only (what the recording IS);
            // duration/type/copyright are noise for LLM consumers.
            let wanted: [AVMetadataKey: String] = [
                .commonKeyTitle: "Title", .commonKeyArtist: "Artist",
                .commonKeyAlbumName: "Album", .commonKeyDescription: "Description",
            ]
            var seen: Set<String> = []
            for item in items {
                guard let key = item.commonKey, let label = wanted[key] else { continue }
                if seen.contains(label) { continue }
                let value: String
                if let str = item.stringValue, !str.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                    value = str
                } else { continue }
                seen.insert(label)
                lines.append("- \(label): \(value)")
            }
        }
        guard !lines.isEmpty else { return nil }
        return "## Media metadata\n\n" + lines.joined(separator: "\n") + "\n"
    }

    // MARK: - Spotlight text (macOS MDItem, unknown binaries)

    static func spotlightText(url: URL) -> String? {
        #if os(macOS)
        guard let item = MDItemCreateWithURL(kCFAllocatorDefault, url as CFURL) else { return nil }
        guard let text = MDItemCopyAttribute(item, kMDItemTextContent) as? String else { return nil }
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.isEmpty ? nil : trimmed
        #else
        return nil
        #endif
    }

    // MARK: - vCard contacts (Contacts framework)

    static func vcfText(url: URL) -> String? {
        guard let data = try? Data(contentsOf: url),
              let contacts = try? CNContactVCardSerialization.contacts(with: data),
              !contacts.isEmpty
        else { return nil }
        // Contacts drops FN-only vCards (no N field): keep the raw
        // FN values as a name fallback, in order.
        let rawText = String(data: data, encoding: .utf8) ?? ""
        let fnNames: [String] = rawText.components(separatedBy: .newlines).compactMap { line in
            guard line.uppercased().hasPrefix("FN:") || line.uppercased().hasPrefix("FN;") else { return nil }
            let v = line.split(separator: ":", maxSplits: 1).last.map(String.init) ?? ""
            return v.isEmpty ? nil : v
        }
        var parts: [String] = ["# Contacts"]
        for (index, contact) in contacts.enumerated() {
            let name = [contact.givenName, contact.familyName]
                .filter { !$0.isEmpty }
                .joined(separator: " ")
            let formatted = CNContactFormatter.string(from: contact, style: .fullName) ?? ""
            var title = formatted
            if title.isEmpty { title = name }
            if title.isEmpty, index < fnNames.count { title = fnNames[index] }
            if title.isEmpty { title = contact.organizationName }
            if title.isEmpty { title = "Contact" }
            parts.append("## \(title)")
            if !contact.organizationName.isEmpty, contact.organizationName != title {
                parts.append("- Organization: \(contact.organizationName)")
            }
            for phone in contact.phoneNumbers {
                parts.append("- Phone: \(phone.value.stringValue)")
            }
            for email in contact.emailAddresses {
                parts.append("- Email: \(email.value as String)")
            }
            if !contact.note.isEmpty {
                parts.append("\n\(contact.note)")
            }
        }
        return parts.joined(separator: "\n\n") + "\n"
    }
}

// MARK: - UTType detection

extension NativeParsers {
    /// Content type from UniformTypeIdentifiers: extension-based
    /// (LaunchServices), returned as a canonical filename extension
    /// so the Rust router can dispatch extensionless files. Magic-byte
    /// sniffing in Rust still wins for misnamed files, since UTType
    /// trusts the filename.
    static func detectTypeExtension(url: URL) -> String? {
        guard let contentType = try? url.resourceValues(forKeys: [.contentTypeKey]).contentType else {
            return nil
        }
        if let ext = contentType.preferredFilenameExtension, !ext.isEmpty {
            return ext.lowercased()
        }
        // Conformance fallbacks for types with no preferred extension.
        if contentType.conforms(to: .pdf) { return "pdf" }
        if contentType.conforms(to: .image) { return "png" }
        if contentType.conforms(to: .movie) { return "mp4" }
        if contentType.conforms(to: .audio) { return "mp3" }
        if contentType.conforms(to: .archive) { return "zip" }
        if contentType.conforms(to: .plainText) { return "txt" }
        if contentType.conforms(to: .sourceCode) { return "txt" }
        if contentType.conforms(to: .html) { return "html" }
        if contentType.conforms(to: .rtf) { return "rtf" }
        return nil
    }
}

// MARK: - C ABI

// SAFETY: @unchecked Sendable because `value` has one writer (the
// detached task, which stores it before semaphore.signal()) and one
// reader (the caller, only after semaphore.wait()); the semaphore
// provides the happens-before for the handoff. The box never escapes
// blockingCall, so no other thread can observe `value`.
private final class BlockingBox<Value>: @unchecked Sendable {
    var value: Value?
}

private func blockingCall<Value>(_ work: @escaping () async throws -> Value) -> Value? {
    let box = BlockingBox<Value>()
    let semaphore = DispatchSemaphore(value: 0)
    Task.detached(priority: .userInitiated) {
        box.value = try? await work()
        semaphore.signal()
    }
    semaphore.wait()
    return box.value
}

@_cdecl("md_extract_captions")
public func mdExtractCaptions(_ pathPtr: UnsafePointer<CChar>) -> UnsafeMutablePointer<CChar>? {
    let url = URL(fileURLWithPath: String(cString: pathPtr))
    guard let text = blockingCall({ try await NativeParsers.extractCaptions(url: url) }),
          let text else { return nil }
    return strdup(text)
}

@_cdecl("md_pdf_render_page")
public func mdPdfRenderPage(_ pathPtr: UnsafePointer<CChar>, _ pageIndex: Int32) -> UnsafeMutablePointer<CChar>? {
    let url = URL(fileURLWithPath: String(cString: pathPtr))
    guard let b64 = NativeParsers.pdfRenderPage(url: url, pageIndex: Int(pageIndex)) else { return nil }
    return strdup(b64)
}

@_cdecl("md_ocr_image_data")
public func mdOcrImageData(_ bytes: UnsafePointer<UInt8>, _ len: Int) -> UnsafeMutablePointer<CChar>? {
    let data = Data(bytes: bytes, count: len)
    guard let text = blockingCall({ await NativeParsers.ocrImageData(data: data) }),
          let text else { return nil }
    return strdup(text)
}

@_cdecl("md_pdf_all_text")
public func mdPdfAllText(_ pathPtr: UnsafePointer<CChar>) -> UnsafeMutablePointer<CChar>? {
    let url = URL(fileURLWithPath: String(cString: pathPtr))
    guard let text = NativeParsers.pdfAllText(url: url) else { return nil }
    return strdup(text)
}

@_cdecl("md_rich_text")
public func mdRichText(_ pathPtr: UnsafePointer<CChar>, _ extPtr: UnsafePointer<CChar>) -> UnsafeMutablePointer<CChar>? {
    let url = URL(fileURLWithPath: String(cString: pathPtr))
    guard let text = NativeParsers.richText(url: url, ext: String(cString: extPtr)) else { return nil }
    return strdup(text)
}

@_cdecl("md_vcf_text")
public func mdVcfText(_ pathPtr: UnsafePointer<CChar>) -> UnsafeMutablePointer<CChar>? {
    let url = URL(fileURLWithPath: String(cString: pathPtr))
    guard let text = NativeParsers.vcfText(url: url) else { return nil }
    return strdup(text)
}

@_cdecl("md_media_metadata")
public func mdMediaMetadata(_ pathPtr: UnsafePointer<CChar>) -> UnsafeMutablePointer<CChar>? {
    let url = URL(fileURLWithPath: String(cString: pathPtr))
    guard let text = blockingCall({ await NativeParsers.mediaMetadata(url: url) }),
          let text else { return nil }
    return strdup(text)
}

@_cdecl("md_spotlight_text")
public func mdSpotlightText(_ pathPtr: UnsafePointer<CChar>) -> UnsafeMutablePointer<CChar>? {
    let url = URL(fileURLWithPath: String(cString: pathPtr))
    guard let text = NativeParsers.spotlightText(url: url) else { return nil }
    return strdup(text)
}

@_cdecl("md_detect_type_ext")
public func mdDetectTypeExt(_ pathPtr: UnsafePointer<CChar>) -> UnsafeMutablePointer<CChar>? {
    let url = URL(fileURLWithPath: String(cString: pathPtr))
    guard let ext = NativeParsers.detectTypeExtension(url: url), !ext.isEmpty else {
        return strdup("")
    }
    return strdup(ext)
}
