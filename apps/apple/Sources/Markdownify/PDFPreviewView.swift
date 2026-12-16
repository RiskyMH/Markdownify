import SwiftUI
import PDFKit

/// Small embedded PDF preview (inspector click popover): PDFKit's
/// native PDFView at popover size, page-scrolling inside the frame.
/// The document itself stays on disk — PDFKit references the file,
/// nothing is loaded into job state.
struct PDFPreviewView: View {
    let url: URL

    var body: some View {
        PlatformPDFView(url: url)
    }
}

#if os(macOS)
private struct PlatformPDFView: NSViewRepresentable {
    let url: URL

    func makeNSView(context: Context) -> PDFView {
        let view = PDFView()
        view.document = PDFDocument(url: url)
        view.autoScales = true
        view.displayMode = .singlePageContinuous
        view.backgroundColor = .clear
        return view
    }

    func updateNSView(_ nsView: PDFView, context: Context) {
        if nsView.document?.documentURL != url {
            nsView.document = PDFDocument(url: url)
        }
    }
}
#else
private struct PlatformPDFView: UIViewRepresentable {
    let url: URL

    func makeUIView(context: Context) -> PDFView {
        let view = PDFView()
        view.document = PDFDocument(url: url)
        view.autoScales = true
        view.displayMode = .singlePageContinuous
        view.backgroundColor = .clear
        return view
    }

    func updateUIView(_ uiView: PDFView, context: Context) {
        if uiView.document?.documentURL != url {
            uiView.document = PDFDocument(url: url)
        }
    }
}
#endif
