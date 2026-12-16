import Foundation
import AVFoundation
import Speech

/// Speech-to-text via SpeechAnalyzer/SpeechTranscriber (macOS 26+/iOS 26+):
/// on-device file transcription with NO authorization prompt and no
/// NSSpeechRecognitionUsageDescription requirement (that's the
/// SFSpeechRecognizer path, which can abort via TCC when the process is
/// launched from a terminal). Compiled into the core's Swift shim
/// (core/build.rs), so every Apple process - CLI and GUI - tries this
/// first; the Rust SFSpeechRecognizer path is the fallback when it is
/// unavailable.
enum SpeechAnalyzerEngine {

    /// The one in-flight analyzer (core scheduler serializes speech
    /// jobs to one at a time), so Pause can actually stop it instead
    /// of waiting for a whole-file transcription to finish.
    ///
    /// SAFETY: `@unchecked Sendable` is sound because `analyzer` is only
    /// touched while holding `lock`. `cancelActive()` runs on the Rust
    /// watcher thread (through md_speech_cancel) concurrently with the
    /// transcribe task on a Swift concurrency thread, so the NSLock is
    /// the happens-before edge between install / clear / take. The
    /// SpeechAnalyzer *object* is deliberately not protected: asking it
    /// to cancel while analyzeSequence runs is exactly what its API is
    /// for (and a synchronous C callback cannot await an actor hop).
    private final class AnalyzerBox: @unchecked Sendable {
        private let lock = NSLock()
        private var analyzer: SpeechAnalyzer?

        /// Install the analyzer for the in-flight transcription.
        func install(_ analyzer: SpeechAnalyzer) {
            lock.lock()
            defer { lock.unlock() }
            self.analyzer = analyzer
        }

        /// Clear the slot only if it still holds `analyzer` (check and
        /// clear must be atomic so a concurrent cancel can't be lost).
        func clear(ifCurrent analyzer: SpeechAnalyzer) {
            lock.lock()
            defer { lock.unlock() }
            if self.analyzer === analyzer {
                self.analyzer = nil
            }
        }

        /// Atomically take the in-flight analyzer and empty the slot.
        func take() -> SpeechAnalyzer? {
            lock.lock()
            defer { lock.unlock() }
            let analyzer = self.analyzer
            self.analyzer = nil
            return analyzer
        }
    }
    private static let activeBox = AnalyzerBox()

    static func cancelActive() {
        if let analyzer = activeBox.take() {
            Task { await analyzer.cancelAndFinishNow() }
        }
    }

    enum EngineError: LocalizedError {
        case unavailable(String)
        var errorDescription: String? {
            if case .unavailable(let message) = self { return message }
            return nil
        }
    }

    static func transcribe(url: URL, segment: @escaping @Sendable (String, Bool) -> Void) async throws -> String {
        guard SpeechTranscriber.isAvailable else {
            throw EngineError.unavailable("SpeechTranscriber is not available on this device")
        }
        guard let locale = await SpeechTranscriber.supportedLocale(equivalentTo: Locale.current) else {
            throw EngineError.unavailable("No supported speech locale for \(Locale.current.identifier)")
        }
        let transcriber = SpeechTranscriber(
            locale: locale,
            transcriptionOptions: [],
            reportingOptions: [.volatileResults],
            attributeOptions: [.audioTimeRange]
        )

        // Model assets: installed, installable (download via system,
        // user-consented by the OS), downloading (retry), or unsupported.
        switch await AssetInventory.status(forModules: [transcriber]) {
        case .installed:
            break
        case .supported:
            if let request = try await AssetInventory.assetInstallationRequest(supporting: [transcriber]) {
                try await request.downloadAndInstall()
            }
            guard await AssetInventory.status(forModules: [transcriber]) == .installed else {
                throw EngineError.unavailable("Speech model assets failed to install")
            }
        case .downloading:
            throw EngineError.unavailable("Speech model is still downloading — try again shortly")
        case .unsupported:
            throw EngineError.unavailable("Speech model assets unsupported for locale \(locale.identifier)")
        @unknown default:
            throw EngineError.unavailable("Unknown speech asset status")
        }

        let analyzer = SpeechAnalyzer(modules: [transcriber])
        activeBox.install(analyzer)
        defer {
            activeBox.clear(ifCurrent: analyzer)
        }
        let audioFile = try AVAudioFile(forReading: url)

        let collector = Task { () throws -> String in
            var finalText = ""
            for try await result in transcriber.results {
                let text = String(result.text.characters)
                if result.isFinal {
                    segment(text, true)
                    finalText += text + "\n"
                } else {
                    segment(text, false)
                }
            }
            return finalText
        }

        do {
            if let lastSample = try await analyzer.analyzeSequence(from: audioFile) {
                try await analyzer.finalizeAndFinish(through: lastSample)
            } else {
                await analyzer.cancelAndFinishNow()
            }
            return try await collector.value
        } catch {
            collector.cancel()
            await analyzer.cancelAndFinishNow()
            throw error
        }
    }
}
