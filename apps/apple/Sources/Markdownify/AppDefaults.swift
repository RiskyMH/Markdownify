/// Shared UserDefaults defaults for keys read from more than one place.
/// SettingsView's @AppStorage defaults and JobStore's fallbacks must
/// agree: a mismatch shows one mode in the UI while conversion uses
/// another whenever the key has never been written.
enum AppDefaults {
    static let reflowMode = "heuristic"
    static let reflowByDefault = false

    static let ocrEngine = "classic"
    static let speechEngine = "analyzer"
    static let richTextEngine = "native"
    static let pdfEngine = "pdfkit"
    static let videoEngine = "captions"
    static let detectMode = "auto"
    static let unknownEngine = "spotlight"

    /// Category keys shared with Android and the core's category tags
    /// (snake_case, no prefix).
    static let categories = ["document", "image", "audio", "archive", "text", "data"]
}
