import SwiftUI

/// Settings window (macOS menu bar: Markdownify ▸ Settings…).
/// Every switch here maps to a core switch (FFI) or a per-job
/// default; CLI parity via matching flags
/// (--ocr, --no-attachments, --no-pdf-images, --disable).
struct SettingsView: View {
    @ObservedObject var store: JobStore

    // Classic line OCR is the default: the document recognizer proved less
    // reliable (it can fail and poison the engine for later images).
    @AppStorage("ocrEngine") private var ocrEngine = AppDefaults.ocrEngine
    @AppStorage("speechEngine") private var speechEngine = AppDefaults.speechEngine
    @AppStorage("richTextEngine") private var richTextEngine = AppDefaults.richTextEngine
    @AppStorage("pdfEngine") private var pdfEngine = AppDefaults.pdfEngine
    @AppStorage("videoEngine") private var videoEngine = AppDefaults.videoEngine
    @AppStorage("detectMode") private var detectMode = AppDefaults.detectMode
    @AppStorage("unknownEngine") private var unknownEngine = AppDefaults.unknownEngine
    @AppStorage("enrichPDFMeta") private var enrichPDFMeta = true
    @AppStorage("enrichMedia") private var enrichMedia = true
    @AppStorage("reflowByDefault") private var reflowByDefault = AppDefaults.reflowByDefault
    @AppStorage("reflowMode") private var reflowMode = AppDefaults.reflowMode
    @AppStorage("enrichPDF") private var enrichPDF = true
    @AppStorage("enrichOffice") private var enrichOffice = true
    // snake_case, shared with Android and the core's category tags;
    // JobStore normalizes any camelCase keys once at launch.
    @AppStorage("cat_document") private var catDocument = true
    @AppStorage("cat_image") private var catImage = true
    @AppStorage("cat_audio") private var catAudio = true
    @AppStorage("cat_archive") private var catArchive = true
    @AppStorage("cat_text") private var catText = true
    @AppStorage("cat_data") private var catData = true

    /// Engine/platform facts from the core (md_capabilities), not
    /// hardcoded per-platform assumptions. Cheap: no I/O.
    private var capabilities: CoreCapabilities { CoreBridge.capabilities() }

    var body: some View {
        // One FFI call per render: every switch below reads this value.
        let caps = capabilities
        Form {
            Section("Engines") {
                if caps.hasOCR {
                    Picker("Image OCR", selection: $ocrEngine) {
                        Text("Apple Vision (document)").tag("document")
                        Text("Apple Vision (text lines)").tag("classic")
                    }
                    .onChange(of: ocrEngine) { _, new in
                        store.setOCREngine(new)
                    }
                } else {
                    LabeledContent("Image OCR", value: "Unavailable on this platform")
                }
                if caps.hasSpeech {
                    Picker("Speech", selection: $speechEngine) {
                        Text("SpeechAnalyzer").tag("analyzer")
                        Text("SFSpeechRecognizer").tag("classic")
                    }
                    .onChange(of: speechEngine) { _, new in
                        store.setSpeechEngine(new)
                    }
                } else {
                    LabeledContent("Speech", value: "Unavailable on this platform")
                }
                Picker("Documents & contacts (.doc, .rtf, .webarchive, .vcf)", selection: $richTextEngine) {
                    Text("Apple AppKit/Contacts").tag("native")
                    Text("Rust parser").tag("rust")
                }
                .onChange(of: richTextEngine) { _, new in store.setParserEngine("richtext", new) }
                Picker("PDF engine", selection: $pdfEngine) {
                    if caps.hasPDFRenderer {
                        Text("OCR scanned pages").tag("pdfkit")
                    }
                    Text("Text layer only").tag("text")
                }
                .onChange(of: pdfEngine) { _, new in store.setParserEngine("pdf", new) }
                if !caps.hasPDFRenderer {
                    Text("Scanned-page OCR needs a PDF renderer, which this platform does not provide.")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
                Picker("Video", selection: $videoEngine) {
                    Text("Embedded captions first").tag("captions")
                    if caps.hasSpeech {
                        Text("Always transcribe audio").tag("transcribe")
                    }
                }
                .onChange(of: videoEngine) { _, new in store.setParserEngine("video", new) }
                Picker("File type detection", selection: $detectMode) {
                    Text("Automatic (content + file type)").tag("auto")
                    Text("Filename extension only").tag("extension")
                }
                .onChange(of: detectMode) { _, new in store.setParserEngine("detect", new) }
                Picker("Unknown files", selection: $unknownEngine) {
                    Text("Apple Spotlight").tag("spotlight")
                    Text("Header preview").tag("preview")
                }
                .onChange(of: unknownEngine) { _, new in store.setParserEngine("unknown", new) }
            }

            Section("Reflow") {
                Toggle("Reflow new files by default", isOn: $reflowByDefault)
                Picker("Mode", selection: $reflowMode) {
                    Text("Heuristic").tag("heuristic")
                    if caps.hasAIReflow {
                        Text("AI (Apple Intelligence)").tag("ai")
                    }
                }
                .pickerStyle(.segmented)
                Text("Applies to new files when enabled above, and to any file you reflow from the toolbar.")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                if reflowMode == "ai", let reason = Reflower.unavailableReasonText {
                    Text(reason)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
            }

            Section("Extraction") {
                Toggle("OCR images embedded in PDFs", isOn: $enrichPDF)
                    .disabled(!caps.hasPDFRenderer)
                    .onChange(of: enrichPDF) { _, new in
                        CoreBridge.setFormatEnrichment("pdf", new)
                    }
                Toggle("OCR attachments in Office documents", isOn: $enrichOffice)
                    .disabled(!caps.hasOCR)
                    .onChange(of: enrichOffice) { _, new in
                        CoreBridge.setFormatEnrichment("office", new)
                    }
                Toggle("Include PDF document metadata (Title/Author/…)", isOn: $enrichPDFMeta)
                    .onChange(of: enrichPDFMeta) { _, new in
                        CoreBridge.setFormatEnrichment("pdfmeta", new)
                    }
                Toggle("Include media metadata (title/artist/album)", isOn: $enrichMedia)
                    .disabled(!caps.hasMediaMetadata)
                    .onChange(of: enrichMedia) { _, new in
                        CoreBridge.setFormatEnrichment("media", new)
                    }
            }

            Section("Formats") {
                categoryRow(icon: "doc.richtext", title: "Documents (PDF, DOCX, EPUB…)", key: "document", isOn: $catDocument)
                categoryRow(icon: "photo", title: "Images (OCR)", key: "image", isOn: $catImage)
                categoryRow(icon: "waveform", title: "Audio & Video (transcription)", key: "audio", isOn: $catAudio)
                categoryRow(icon: "archivebox", title: "Archives (ZIP/TAR…)", key: "archive", isOn: $catArchive)
                categoryRow(icon: "doc.text", title: "Text & Code", key: "text", isOn: $catText)
                categoryRow(icon: "cylinder", title: "Data (JSON, CSV, SQLite…)", key: "data", isOn: $catData)
            }

            Section("About") {
                LabeledContent("Markdownify", value: CoreBridge.version)
                HStack(spacing: 4) {
                    Text("by")
                    Link("RiskyMH", destination: URL(string: "https://riskymh.dev")!)
                }
            }
        }
        .formStyle(.grouped)
        .onAppear { normalizeUnavailableEngines() }
        #if os(macOS)
        .frame(width: 520)
        #endif
    }

    /// A stored selection whose option the core says is unavailable
    /// would leave the picker blank; move it to the remaining choice.
    private func normalizeUnavailableEngines() {
        let caps = capabilities
        if !caps.hasPDFRenderer && pdfEngine == "pdfkit" { pdfEngine = "text" }
        if !caps.hasSpeech && videoEngine == "transcribe" { videoEngine = "captions" }
        if !caps.hasAIReflow && reflowMode == "ai" { reflowMode = "heuristic" }
    }

    private func categoryRow(icon: String, title: String, key: String, isOn: Binding<Bool>) -> some View {
        HStack(spacing: 10) {
            Image(systemName: icon)
                .foregroundStyle(.secondary)
                .frame(width: 20)
            Text(title)
            Spacer()
            Toggle("", isOn: isOn)
                .labelsHidden()
                .onChange(of: isOn.wrappedValue) { _, new in
                    CoreBridge.setCategoryEnabled(key, new)
                }
        }
    }
}
