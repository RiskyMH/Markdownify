// swift-tools-version: 6.2
import PackageDescription

// The Rust core ships as an XCFramework (macOS + iOS device + iOS sim
// slices). Build it first — scripts/build-apple.sh at the repo root
// does this and then builds/bundles the macOS app.
let package = Package(
    name: "Markdownify",
    platforms: [.macOS(.v26), .iOS(.v26)],
    targets: [
        .binaryTarget(
            name: "MarkdownifyCore",
            path: "Frameworks/MarkdownifyCore.xcframework"
        ),
        .executableTarget(
            name: "Markdownify",
            dependencies: ["MarkdownifyCore"],
            linkerSettings: [
                // System libsqlite3 for convert/sqlite.rs (the Rust
                // #[link] doesn't propagate through the staticlib).
                .linkedLibrary("sqlite3")
            ]
        ),
    ]
)
