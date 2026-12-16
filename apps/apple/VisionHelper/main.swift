import Foundation

// markdownify-vision-helper <image-path>
// Prints RecognizeDocumentsRequest OCR (Markdown) to stdout.
// Used by the Rust CLI on macOS; the GUI links DocumentOCR
// in-process instead.
// Exit codes: 0 ok, 2 usage/OCR error (message on stderr).

guard CommandLine.arguments.count == 2 else {
    FileHandle.standardError.write(Data("usage: markdownify-vision-helper <image>\n".utf8))
    exit(2)
}
let url = URL(fileURLWithPath: CommandLine.arguments[1])

// The OCR task writes the exit code while the main thread reads it
// after the semaphore. A captured `var` is a data race; a lock-guarded
// box gives the mutation a stable location.
//
// SAFETY: all access goes through the lock, and the semaphore provides
// the happens-before between the write and the read.
final class ExitCodeBox: @unchecked Sendable {
    private let lock = NSLock()
    private var value: Int32 = 0
    func set(_ v: Int32) { lock.lock(); value = v; lock.unlock() }
    var get: Int32 { lock.lock(); defer { lock.unlock() }; return value }
}

let exitCode = ExitCodeBox()
let sem = DispatchSemaphore(value: 0)
Task.detached {
    do {
        let text = try await DocumentOCR.extract(from: url)
        FileHandle.standardOutput.write(Data(text.utf8))
    } catch {
        FileHandle.standardError.write(Data("\(error)\n".utf8))
        exitCode.set(2)
    }
    sem.signal()
}
sem.wait()
exit(exitCode.get)
