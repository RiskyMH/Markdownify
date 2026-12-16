import Foundation
import ImageIO
import SwiftUI
import QuickLookThumbnailing

/// Capped image decoding from a file URL via ImageIO. Decoding a
/// full-resolution photo (e.g. SwiftUI `AsyncImage`) retains a
/// 12 MP bitmap (~48 MB) no matter how small the display frame is;
/// here the decode+resize happens detached and the retained bitmap
/// never exceeds `maxPixel`. Used by the inspector preview popover.
enum ThumbnailLoader {

    /// Thumbnail decoded straight from the file URL (ImageIO reads the
    /// source itself; no full-file Data is loaded or retained), plus the
    /// source pixel size read from that same source: one open, one decode.
    static func thumbnail(from url: URL, maxPixel: Int) -> (image: Image?, pixelSize: CGSize?) {
        guard let source = CGImageSourceCreateWithURL(url as CFURL, nil) else {
            return (nil, nil)
        }
        var pixelSize: CGSize?
        if let props = CGImageSourceCopyPropertiesAtIndex(source, 0, nil) as? [CFString: Any],
           let w = props[kCGImagePropertyPixelWidth] as? NSNumber,
           let h = props[kCGImagePropertyPixelHeight] as? NSNumber {
            pixelSize = CGSize(width: w.doubleValue, height: h.doubleValue)
        }
        let options: [CFString: Any] = [
            kCGImageSourceThumbnailMaxPixelSize: maxPixel,
            kCGImageSourceCreateThumbnailFromImageAlways: true,
            kCGImageSourceCreateThumbnailWithTransform: true,
        ]
        guard let thumb = CGImageSourceCreateThumbnailAtIndex(source, 0, options as CFDictionary) else {
            return (nil, pixelSize)
        }
        #if os(macOS)
        return (Image(nsImage: NSImage(cgImage: thumb, size: NSSize(width: thumb.width, height: thumb.height))), pixelSize)
        #else
        return (Image(uiImage: UIImage(cgImage: thumb)), pixelSize)
        #endif
    }
}

/// Latest-request token: tasks can't be cancelled mid-decode, so a
/// finishing task must check it is still the newest before assigning.
private final class LoadToken {
    var value = ""
}

/// Source-image preview at a capped pixel size (inspector popover).
struct AsyncURLImage: View {
    let url: URL
    var identity: String = ""
    var maxWidth: CGFloat = 1200
    var maxHeight: CGFloat = 320
    var maxPixel: Int = 1024

    @State private var image: Image?
    @State private var failed = false
    @State private var frameSize = CGSize(width: 44, height: 44)
    @State private var token = LoadToken()

    private var requestKey: String { "\(identity)-\(url.path)-\(maxPixel)" }

    var body: some View {
        Group {
            if let image {
                image.resizable().frame(width: frameSize.width, height: frameSize.height)
            } else if failed {
                Image(systemName: "photo.badge.exclamationmark")
                    .font(.system(size: 40))
                    .foregroundStyle(.secondary)
                    .frame(width: frameSize.width, height: frameSize.height)
            } else {
                ProgressView().frame(width: frameSize.width, height: frameSize.height)
            }
        }
        .task(id: requestKey) {
            let key = requestKey
            token.value = key
            image = nil
            failed = false
            let decoded = await Task.detached(priority: .utility) { () -> (Image?, CGSize?) in
                let result = ThumbnailLoader.thumbnail(from: url, maxPixel: maxPixel)
                return (result.image, result.pixelSize)
            }.value
            // A newer request superseded this decode while it ran.
            guard !Task.isCancelled, token.value == key else { return }
            if let px = decoded.1, px.width > 0, px.height > 0 {
                // Never upscale: a small image keeps its real size
                // instead of being stretched to the popover box.
                let scale = min(1, min(maxWidth / px.width, maxHeight / px.height))
                frameSize = CGSize(width: px.width * scale, height: px.height * scale)
            }
            if let img = decoded.0 {
                image = img
            } else {
                failed = true
            }
        }
    }
}

/// Generic file preview via QuickLook thumbnailing: the system
/// renders a thumbnail for almost any file type (documents,
/// archives, unknown formats). Used by the inspector popover for
/// everything that isn't image/PDF/media.
struct AsyncQuickLookThumbnail: View {
    let url: URL

    @State private var image: Image?
    @State private var failed = false
    @State private var frameSize = CGSize(width: 360, height: 240)
    @State private var token = LoadToken()

    var body: some View {
        Group {
            if let image {
                image.resizable().frame(width: frameSize.width, height: frameSize.height)
            } else if failed {
                Image(systemName: "doc")
                    .font(.system(size: 40))
                    .foregroundStyle(.secondary)
                    .frame(width: frameSize.width, height: frameSize.height)
            } else {
                ProgressView().frame(width: frameSize.width, height: frameSize.height)
            }
        }
        .task(id: url.path) {
            let key = url.path
            token.value = key
            image = nil
            failed = false
            let request = QLThumbnailGenerator.Request(
                fileAt: url,
                size: CGSize(width: 840, height: 640),
                scale: 2,
                representationTypes: [.thumbnail, .icon])
            let extracted: (CGImage, CGRect)? = await withCheckedContinuation { cont in
                QLThumbnailGenerator.shared.generateBestRepresentation(for: request) { rep, _ in
                    if let rep {
                        cont.resume(returning: (rep.cgImage, rep.contentRect))
                    } else {
                        cont.resume(returning: nil)
                    }
                }
            }
            // QuickLook can't be cancelled: drop the result if a newer
            // request superseded this one while it ran.
            guard !Task.isCancelled, token.value == key else { return }
            guard let (cg, rect) = extracted else {
                failed = true
                return
            }
            let aspect: CGFloat = (rect.width > 0 && rect.height > 0)
                ? rect.width / rect.height
                : CGFloat(max(1, cg.width)) / CGFloat(max(1, cg.height))
            let boxW: CGFloat = 420, boxH: CGFloat = 320
            frameSize = CGSize(width: min(boxW, boxH * aspect), height: min(boxH, boxW / aspect))
            #if os(macOS)
            image = Image(nsImage: NSImage(cgImage: cg, size: rect.size))
            #else
            image = Image(uiImage: UIImage(cgImage: cg))
            #endif
        }
    }
}
