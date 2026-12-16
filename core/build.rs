//! Apple-only: compile the Swift shim sources (swift/ShimCABI.swift
//! and the parser/engine files listed below, C ABI `md_ocr_document`
//! etc.) into a static library and link it into the core, so every
//! consumer (CLI included) gets document OCR, speech and AI reflow
//! in-process with no helper subprocess. The Swift/link step is a
//! no-op on non-Apple targets; version emission runs everywhere.

use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The product version comes from the repo-root VERSION file (one source
/// for every platform). Development builds append `-dev.<sha7>` so a
/// binary can be traced back to its commit; `MARKDOWNIFY_RELEASE=1`
/// keeps the plain base version for a real release.
///
/// When VERSION is absent (e.g. the crate was consumed from crates.io),
/// nothing is emitted and `crate::version()` falls back to
/// CARGO_PKG_VERSION.
fn emit_version() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let root = manifest_dir.parent().unwrap_or(&manifest_dir);
    let version_file = root.join("VERSION");
    println!("cargo:rerun-if-changed={}", version_file.display());
    println!(
        "cargo:rerun-if-changed={}",
        manifest_dir.join("build.rs").display()
    );
    watch_git_head(root);
    println!("cargo:rerun-if-env-changed=MARKDOWNIFY_RELEASE");

    let Ok(text) = std::fs::read_to_string(&version_file) else {
        return;
    };
    let base = text.trim();
    if base.is_empty() {
        return;
    }

    let release = env::var("MARKDOWNIFY_RELEASE")
        .map(|v| v == "1")
        .unwrap_or(false);
    let version = if release {
        base.to_string()
    } else {
        let sha = git_sha7(root).unwrap_or_else(|| "unknown".to_string());
        format!("{base}-dev.{sha}")
    };
    println!("cargo:rustc-env=MARKDOWNIFY_VERSION={version}");
}

fn git_sha7(root: &Path) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["rev-parse", "--short=7", "HEAD"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let sha = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!sha.is_empty()).then_some(sha)
}

/// Watch HEAD and the branch it points at so a new commit re-runs the
/// build script and refreshes the embedded SHA.
fn watch_git_head(root: &Path) {
    let head = root.join(".git/HEAD");
    let Ok(text) = std::fs::read_to_string(&head) else {
        return;
    };
    println!("cargo:rerun-if-changed={}", head.display());
    if let Some(reference) = text.strip_prefix("ref: ") {
        let path = root.join(".git").join(reference.trim());
        if path.exists() {
            println!("cargo:rerun-if-changed={}", path.display());
        }
    }
}

fn main() {
    emit_version();

    let target = env::var("TARGET").unwrap_or_default();
    if !target.contains("apple") {
        return;
    }
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    // One C-ABI file + the app's own Swift engine sources, compiled
    // verbatim into the shim library (single implementation each).
    let app_swift = manifest_dir.join("../apps/apple/Sources/Markdownify");
    let sources = [
        manifest_dir.join("swift/ShimCABI.swift"),
        manifest_dir.join("swift/NativeParsers.swift"),
        app_swift.join("DocumentOCR.swift"),
        manifest_dir.join("swift/SpeechAnalyzerEngine.swift"),
        app_swift.join("Reflower.swift"),
    ];
    for src in &sources {
        println!("cargo:rerun-if-changed={}", src.display());
    }
    println!("cargo:rerun-if-changed=build.rs");

    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let (sdk_name, swift_target) = if target.contains("ios-sim") {
        let arch = if target.starts_with("x86_64") {
            "x86_64"
        } else {
            "arm64"
        };
        ("iphonesimulator", format!("{arch}-apple-ios26.0-simulator"))
    } else if target.contains("ios") {
        let arch = if target.starts_with("x86_64") {
            "x86_64"
        } else {
            "arm64"
        };
        ("iphoneos", format!("{arch}-apple-ios26.0"))
    } else {
        let arch = if target.starts_with("x86_64") {
            "x86_64"
        } else {
            "arm64"
        };
        ("macosx", format!("{arch}-apple-macosx26.0"))
    };

    let dev_dir = Command::new("xcode-select")
        .arg("-p")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/Applications/Xcode.app/Contents/Developer".to_string());

    let sdk_path = Command::new("xcrun")
        .args(["--sdk", sdk_name, "--show-sdk-path"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    if sdk_path.is_empty() {
        panic!("build.rs: xcrun could not locate SDK {sdk_name}");
    }

    let lib_path = out_dir.join("libMarkdownifyVision.a");
    let module_path = out_dir.join("MarkdownifyVision.swiftmodule");
    // Invoke swiftc through xcrun --sdk so the compiler always
    // matches the active toolchain/SDK selection (xcode-select),
    // never whatever `swiftc` happens to resolve to on PATH.
    let status = Command::new("xcrun")
        .args(["--sdk", sdk_name, "swiftc"])
        .args([
            "-parse-as-library",
            "-emit-library",
            "-static",
            "-O",
            // Swift stack-check probes (__chkstk_darwin) are absent
            // from iOS link environments; disable them.
            "-no-stack-check",
            "-target",
            &swift_target,
            "-sdk",
            &sdk_path,
            "-module-name",
            "MarkdownifyVision",
            "-emit-module",
            "-emit-module-path",
        ])
        .arg(&module_path)
        .arg("-o")
        .arg(&lib_path)
        .args(&sources)
        .status();
    match status {
        Ok(s) if s.success() => {}
        other => {
            panic!("build.rs: swiftc failed to build the Swift shim library (status: {other:?})")
        }
    }

    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-lib=static=MarkdownifyVision");
    println!("cargo:rustc-link-lib=framework=Vision");
    println!("cargo:rustc-link-lib=framework=Speech");
    println!("cargo:rustc-link-lib=framework=FoundationModels");
    println!("cargo:rustc-link-lib=framework=AVFoundation");
    println!("cargo:rustc-link-lib=framework=Foundation");
    println!("cargo:rustc-link-lib=framework=PDFKit");
    println!("cargo:rustc-link-lib=framework=Contacts");
    println!("cargo:rustc-link-lib=framework=UniformTypeIdentifiers");
    println!("cargo:rustc-link-lib=framework=CoreMedia");
    if target.contains("ios") {
        println!("cargo:rustc-link-lib=framework=UIKit");
    } else {
        println!("cargo:rustc-link-lib=framework=AppKit");
        println!("cargo:rustc-link-lib=framework=CoreServices");
    }
    // Swift standard/runtime dylibs are referenced via @rpath by the
    // static Swift objects; without an rpath the binary won't launch.
    println!("cargo:rustc-link-arg=-Wl,-rpath,/usr/lib/swift");
    println!(
        "cargo:rustc-link-arg=-Wl,-rpath,{dev_dir}/Toolchains/XcodeDefault.xctoolchain/usr/lib/swift/{sdk_name}"
    );
}
