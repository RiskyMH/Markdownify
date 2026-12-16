<h1 align="center">
  <a href="https://github.com/riskymh/markdownify/releases" target="_blank">
    <img src="images/logo.png" alt="Markdownify Logo" width="84">
  </a>
  <br>
  Markdownify
</h1>

Convert documents, images and audio into Markdown - a native app for
macOS, iOS, Windows, Android and Linux, plus a command-line tool.

Point it at PDFs, Word/Excel/PowerPoint, OpenDocument, EPUB, HTML, email,
archives, databases, images (OCR) or audio/video (speech) and get plain
Markdown back: readable, searchable, editable, ready to paste elsewhere.
Images embedded in a document are extracted, and their text is added to the
Markdown when an OCR engine is available.

## Platforms

| App | UI |
| --- | --- |
| macOS, iOS | SwiftUI |
| Windows | WinUI 3 |
| Android | Jetpack Compose (Material 3) |
| Linux | GTK 4 / libadwaita |
| Command line | Rust - macOS, Linux, Windows |

Every app uses its platform's native UI framework and shares one Rust core.
That keeps document conversion consistent across platforms while still taking
advantage of each operating system's own extraction engines. A WebAssembly
build of the core is planned for browser use.

### Screenshots

| macOS | Windows | Linux |
| :-: | :-: | :-: |
| <img src="images/screenshots/macos.png" width="260"> | <img src="images/screenshots/windows.png" width="260"> | <img src="images/screenshots/linux.png" width="260"> |

| Android | iOS |
| :-: | :-: |
| <img src="images/screenshots/android-home.png" width="110"> <img src="images/screenshots/android-file.png" width="110"> | <img src="images/screenshots/ios-home.png" width="110"> <img src="images/screenshots/ios-file.png" width="110"> |


## Supported formats

**On every platform:**

- **Documents:** Word, Excel, PowerPoint, OpenDocument, EPUB, RTF, PDF text
  layers.
- **Web and markup:** HTML, email, SVG, XML and similar markup.
- **Data:** CSV/TSV, JSON/JSONL, notebooks, YAML, TOML, INI, plists.
- **Archives:** ZIP, TAR, GZ, ZST, 7Z.
- **Text and code:** Markdown, plain text, logs, source code, TeX, Org,
  reStructuredText.
- **Other:** calendars, contacts, subtitles.

**Depends on the platform's engines:**

| Feature | Available on |
| --- | --- |
| Images (OCR) | macOS/iOS, Windows, Android; Linux only with Tesseract installed |
| Audio and video (speech, captions) | macOS/iOS, Windows, Android |
| Scanned PDF pages (OCR) | macOS/iOS, Windows, Android |
| SQLite databases | macOS/iOS, Windows, Linux |

`.doc`, RTFD and Safari web archives give the best result on Apple platforms;
`.xls` and unknown files fall back to a readable preview instead of failing.

Nothing is downloaded: if an engine is missing, the app tells you instead of
fetching hundreds of megabytes.

## Engines

Markdownify uses the OCR and speech engines your device already has - Vision
and Speech on Apple, Windows.Media.Ocr and SAPI on Windows, ML Kit on Android,
Tesseract on Linux when installed - and its own Rust parsers for documents. No
models are bundled. Settings lets you pick engines and turn extraction on or
off.

## Command line

```sh
markdownify report.pdf
markdownify notes/ -o markdown/
cat data.csv | markdownify - --from csv
```

`markdownify --help` lists every option (`--stream`, `--json`, `--reflow`,
engine choices, extraction switches). Without `-o` the Markdown goes to the
terminal; with `-o` a file writes one `.md` plus an assets folder, and a folder
input writes the same tree under the output folder.

## Apps

Drop or paste files, convert whole folders, pause/resume/cancel, search,
preview the Markdown, copy or export the result. Multi-select works, and
Settings remembers engine, extraction and reflow choices.

## Build and run

Prerequisites are listed at the top of each script.

```sh
cargo test
cargo run -p markdownify-cli -- testdata/sample.xlsx # CLI
```

Each script prints the artifacts it produced (path, architecture, size) and
takes a debug flag (`--debug`, `-Profile debug` on Windows, or
`CONFIGURATION=debug` on Apple). Release is the default.

**macOS / iOS**

```sh
scripts/build-apple.sh
open apps/apple/.build/bundler/apps/Markdownify/Markdownify.app # GUI
./target/release/markdownify report.pdf          # CLI
cd apps/apple && swift-bundler run --simulator "iPhone 17 Pro" -c release # iOS simulator
```

**Windows**

```powershell
.\scripts\build-windows.ps1
.\apps\windows\bin\x64\Release\net10.0-windows10.0.26100.0\Markdownify.exe   # GUI
.\build\windows\win-x64\markdownify.exe report.pdf                          # CLI
```

Use `-Arch ARM64` for ARM64 and `-Publish` for the single-file exe; the script
prints the exact paths for the architecture it built.

**Android**

```sh
scripts/build-android.sh
cd apps/android && ./gradlew installDebug   # with a device or emulator running
```

**Linux**

```sh
scripts/build-linux.sh
./target/release/markdownify-linux # GUI
./target/release/markdownify report.pdf # CLI
```
