//! Apple-only: the statically linked Swift document-OCR shim (built
//! by markdownify-core's build.rs) references Swift runtime dylibs
//! via @rpath. Link args only apply to this package's own binary, so
//! the rpaths are declared here (library build scripts cannot
//! propagate them to dependents).

fn main() {
    let target = std::env::var("TARGET").unwrap_or_default();
    if !target.contains("apple") {
        return;
    }
    let sdk_name = if target.contains("ios-sim") {
        "iphonesimulator"
    } else if target.contains("ios") {
        "iphoneos"
    } else {
        "macosx"
    };
    let dev_dir = std::process::Command::new("xcode-select")
        .arg("-p")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/Applications/Xcode.app/Contents/Developer".to_string());
    let toolchain_lib =
        format!("{dev_dir}/Toolchains/XcodeDefault.xctoolchain/usr/lib/swift/{sdk_name}");
    println!("cargo:rustc-link-search=native={toolchain_lib}");
    println!("cargo:rustc-link-arg=-Wl,-rpath,/usr/lib/swift");
    println!("cargo:rustc-link-arg=-Wl,-rpath,{toolchain_lib}");
}
