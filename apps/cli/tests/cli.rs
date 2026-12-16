use std::path::PathBuf;
use std::process::{Command, Stdio};

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_markdownify"))
}

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata")
        .join(name)
}

fn run(args: &[&str]) -> (bool, String, String) {
    let out = Command::new(bin())
        .args(args)
        .output()
        .expect("run markdownify");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn converts_fixtures() {
    for (file, needle) in [
        ("sample.csv", "| Ada | engineer |"),
        ("sample.json", "| Ada | 1843 |"),
        ("sample.html", "# Title"),
        ("sample.xlsx", "## People"),
    ] {
        let (ok, stdout, _) = run(&[fixture(file).to_string_lossy().as_ref()]);
        assert!(ok, "{file} failed");
        assert!(
            stdout.contains(needle),
            "{file}: output missing {needle:?}:\n{stdout}"
        );
    }
}

#[test]
fn json_mode_and_exit_codes() {
    let (ok, stdout, _) = run(&["--json", fixture("sample.csv").to_string_lossy().as_ref()]);
    assert!(ok);
    let v: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(v["ok"], true);
    assert!(v["output"].as_str().unwrap().contains("Ada"));

    let (ok, _, stderr) = run(&[fixture("does-not-exist.csv").to_string_lossy().as_ref()]);
    assert!(!ok);
    assert!(stderr.contains("does-not-exist"), "stderr: {stderr}");
}

#[test]
fn stdin_mode() {
    let mut child = Command::new(bin())
        .args(["-", "--from", "csv"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn");
    use std::io::Write;
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"a,b\n1,2")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("| 1 | 2 |"), "got: {stdout}");
}

#[test]
fn folder_mode_and_output_file() {
    let base = std::env::temp_dir().join(format!("mdtest-cli-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let input = base.join("in");
    std::fs::create_dir_all(&input).unwrap();
    std::fs::copy(fixture("sample.csv"), input.join("a.csv")).unwrap();
    let output = base.join("out");

    let (ok, stdout, _) = run(&[
        input.to_string_lossy().as_ref(),
        "-o",
        output.to_string_lossy().as_ref(),
    ]);
    assert!(ok, "folder run failed: {stdout}");
    assert!(stdout.contains("Converted 1 file(s)"));
    let md = std::fs::read_to_string(output.join("a.md")).unwrap();
    assert!(md.contains("| Ada |"));

    // Single-file -o with asset sidecar (docx fixture with embedded PNG).
    let single_out = base.join("doc.md");
    let (ok, _, _) = run(&[
        "-o",
        single_out.to_string_lossy().as_ref(),
        fixture("sample.docx").to_string_lossy().as_ref(),
    ]);
    assert!(ok);
    let md = std::fs::read_to_string(&single_out).unwrap();
    assert!(md.contains("doc.assets/media/image1.png"), "got: {md}");
    assert!(single_out
        .with_file_name("doc.assets")
        .join("media/image1.png")
        .exists());

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn usage_errors_exit_2() {
    let (ok, _, _) = run(&[]);
    assert!(!ok);
    let out = Command::new(bin()).output().unwrap();
    assert_eq!(out.status.code(), Some(2));

    // --reflow takes only an inline heuristic|ai value.
    let file = fixture("sample.csv");
    let (ok, _, stderr) = run(&["--reflow=bogus", file.to_string_lossy().as_ref()]);
    assert!(!ok);
    assert!(
        stderr.contains("--reflow expects heuristic or ai"),
        "stderr: {stderr}"
    );
    let out = Command::new(bin())
        .args(["--reflow=bogus", file.to_string_lossy().as_ref()])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn reflow_flag_forms() {
    let file = fixture("sample.csv").to_string_lossy().into_owned();
    for args in [
        vec!["--reflow", file.as_str()],
        vec!["--reflow=heuristic", file.as_str()],
    ] {
        let (ok, stdout, _) = run(&args);
        assert!(ok, "{args:?} failed");
        assert!(stdout.contains("Ada"), "{args:?}: {stdout}");
    }
    // The ai spelling parses; --version exits before any model call.
    let (ok, stdout, _) = run(&["--reflow=ai", "--version"]);
    assert!(ok && stdout.contains("markdownify"));
}

#[test]
fn version_flag() {
    let (ok, stdout, _) = run(&["--version"]);
    assert!(ok && stdout.contains("markdownify"));
}
