//! markdownify CLI — the terminal frontend over markdownify-core.
//!
//!   markdownify file.docx                 Markdown to stdout
//!   markdownify --stream audio.wav        live transcription deltas
//!   markdownify --reflow file.pdf        reflow raw extracted text
//!   markdownify --reflow=ai file.pdf     reflow with Apple Intelligence
//!   markdownify --json file.csv           NDJSON result per file
//!   markdownify -o out.md file.pdf        write .md (+ out.assets/ if any)
//!   markdownify folder/ -o outdir/        convert a whole tree (.md per file)
//!   cat data.csv | markdownify - --from csv
//!
//! Exit codes: 0 all succeeded, 1 any conversion failed, 2 usage error.

use markdownify_core::convert::{Asset, ConversionResult};
use markdownify_core::{
    clear_event_sink, convert_bytes_full, set_event_sink, EventBatch, JobEvent, JobState,
};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::str::FromStr;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{self, Receiver};

const USAGE: &str = "\
usage: markdownify [OPTIONS] <file>...
       markdownify -o <output-dir> <input-dir>
       markdownify -o <output.md> <file>

options:
      --stream            stream progress and output as they happen
      --json              one JSON result per file: {file, ok, output, assets|error}
      --reflow[=mode]     rejoin wrapped lines: bare or heuristic (built-in), ai (Apple Intelligence when available)
      --speech <mode>     speech engine: analyzer (default), classic, auto
      --ocr <mode>        OCR engine: document (default), classic, auto
      --rich-text <mode>  .doc/.rtf/.webarchive/.vcf: system APIs (tag: native; default on Apple), rust, auto
      --pdf-engine <mode> pdfkit: OCR pages with no usable text layer (default); text: text layer only; auto
      --video <mode>      captions: embedded caption track first (default); transcribe: always transcribe; auto
      --unknown <mode>    unknown files: spotlight (system index), preview (header dump), auto
      --from <ext>        extension to assume for stdin input, e.g. csv, html
      --no-attachments    don't OCR embedded files in Office documents
      --no-pdf-images     don't OCR images embedded in PDFs
      --no-pdf-metadata   don't include PDF title/author metadata
      --no-media-metadata don't include media title/artist metadata
      --no-detect         trust the filename extension only
      --disable <list>    disable categories: document,image,audio,archive,text,data
  -o, --output <path>     output file (single input) or directory (folder input)
      --version           print version
  -h, --help              this help
";

/// One typed value per engine switch. `tag` is exactly the string the
/// core parses, and `FromStr` accepts the same modes the core does
/// (including the shared `auto` alias), so an invalid mode is rejected
/// at the flag instead of being carried around as a `String`.
macro_rules! engine_mode {
    ($name:ident { $($variant:ident => $tag:literal),+ $(,)? }) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum $name {
            $($variant),+
        }

        impl $name {
            fn tag(self) -> &'static str {
                match self {
                    $(Self::$variant => $tag),+
                }
            }
        }

        impl FromStr for $name {
            type Err = ();

            fn from_str(value: &str) -> Result<Self, Self::Err> {
                match value {
                    $($tag => Ok(Self::$variant),)+
                    _ => Err(()),
                }
            }
        }
    };
}

engine_mode!(SpeechMode { Auto => "auto", Analyzer => "analyzer", Classic => "classic" });
engine_mode!(OcrMode { Auto => "auto", Document => "document", Classic => "classic" });
engine_mode!(RichTextMode { Native => "native", Rust => "rust", Auto => "auto" });
engine_mode!(PdfMode { Pdfkit => "pdfkit", Text => "text", Auto => "auto" });
engine_mode!(VideoMode { Captions => "captions", Transcribe => "transcribe", Auto => "auto" });
engine_mode!(UnknownMode { Spotlight => "spotlight", Preview => "preview", Auto => "auto" });

#[derive(Default)]
struct Opts {
    stream: bool,
    json: bool,
    reflow: bool,
    reflow_ai: bool,
    speech_engine: Option<SpeechMode>,
    from_ext: Option<String>,
    output: Option<PathBuf>,
    ocr_engine: Option<OcrMode>,
    rich_text_engine: Option<RichTextMode>,
    pdf_engine: Option<PdfMode>,
    video_engine: Option<VideoMode>,
    no_detect: bool,
    unknown_engine: Option<UnknownMode>,
    no_pdf_metadata: bool,
    no_media_metadata: bool,
    no_attachments: bool,
    no_pdf_images: bool,
    disable: Vec<String>,
}

/// Value of a flag in either accepted spelling (`--flag value` or
/// `--flag=value`). `expected` is appended to the missing-value error.
fn flag_value<'a>(
    args: &'a [String],
    i: &mut usize,
    flag: &str,
    expected: Option<&str>,
    inline: Option<&'a str>,
) -> Result<&'a str, ExitCode> {
    if let Some(value) = inline {
        return Ok(value);
    }
    *i += 1;
    args.get(*i).map(String::as_str).ok_or_else(|| {
        usage_error(&match expected {
            Some(expected) => format!("{flag} needs a value ({expected})"),
            None => format!("{flag} needs a value"),
        })
    })
}

/// Parse a typed engine mode, reporting the flag's own usage message.
fn parse_mode<T: FromStr>(value: &str, message: &str) -> Result<T, ExitCode> {
    value.parse().map_err(|_| usage_error(message))
}

fn main() -> ExitCode {
    // `Result`'s Termination impl always exits 1 on Err, so map the
    // carried exit code explicitly (usage errors are 2).
    match run() {
        Ok(code) | Err(code) => code,
    }
}

fn run() -> Result<ExitCode, ExitCode> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut opts = Opts::default();
    let mut files: Vec<PathBuf> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        // Long flags may carry an inline value. Splitting here (instead
        // of one match arm per `--flag=value`) keeps both spellings on
        // the same arm; a flag that never accepted `=` falls through to
        // the unknown-option arm because its arm requires `None`.
        let (flag, inline) = match arg.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => (flag, Some(value)),
            _ => (arg, None),
        };
        match (flag, inline) {
            ("--stream", None) => opts.stream = true,
            ("--json", None) => opts.json = true,
            ("--reflow", value) => {
                opts.reflow = true;
                // Bare --reflow is the heuristic; an inline value picks the
                // algorithm. Only the = form takes a value, so a following
                // filename is never swallowed as a mode.
                let mode = match value {
                    Some(value) => {
                        flag_value(&args, &mut i, flag, Some("heuristic|ai"), Some(value))?
                    }
                    None => "heuristic",
                };
                opts.reflow_ai = match mode {
                    "heuristic" => false,
                    "ai" => true,
                    _ => return Err(usage_error("--reflow expects heuristic or ai")),
                };
            }
            ("--speech", value) => {
                opts.speech_engine = Some(parse_mode(
                    flag_value(&args, &mut i, flag, Some("analyzer|classic|auto"), value)?,
                    "--speech expects analyzer, classic, or auto",
                )?);
            }
            ("--ocr", value) => {
                opts.ocr_engine = Some(parse_mode(
                    flag_value(&args, &mut i, flag, Some("document|classic|auto"), value)?,
                    "--ocr expects document, classic, or auto",
                )?);
            }
            ("--rich-text", value) => {
                opts.rich_text_engine = Some(parse_mode(
                    flag_value(&args, &mut i, flag, Some("native|rust|auto"), value)?,
                    "--rich-text expects native, rust, or auto",
                )?);
            }
            ("--pdf-engine", value) => {
                opts.pdf_engine = Some(parse_mode(
                    flag_value(&args, &mut i, flag, Some("pdfkit|text|auto"), value)?,
                    "--pdf-engine expects pdfkit, text, or auto",
                )?);
            }
            ("--video", value) => {
                opts.video_engine = Some(parse_mode(
                    flag_value(&args, &mut i, flag, Some("captions|transcribe|auto"), value)?,
                    "--video expects captions, transcribe, or auto",
                )?);
            }
            ("--unknown", value) => {
                opts.unknown_engine = Some(parse_mode(
                    flag_value(&args, &mut i, flag, Some("spotlight|preview|auto"), value)?,
                    "--unknown expects spotlight, preview, or auto",
                )?);
            }
            ("--disable", value) => {
                let value = flag_value(&args, &mut i, flag, None, value)?;
                opts.disable = value.split(',').map(|v| v.trim().to_string()).collect();
            }
            ("--from", None) => {
                let value = flag_value(&args, &mut i, flag, None, None)?;
                opts.from_ext = Some(value.trim_start_matches('.').to_string());
            }
            ("-o" | "--output", None) => {
                let value = flag_value(&args, &mut i, flag, None, None)?;
                opts.output = Some(PathBuf::from(value));
            }
            ("--no-attachments", None) => opts.no_attachments = true,
            ("--no-detect", None) => opts.no_detect = true,
            ("--no-pdf-metadata", None) => opts.no_pdf_metadata = true,
            ("--no-media-metadata", None) => opts.no_media_metadata = true,
            ("--no-pdf-images", None) => opts.no_pdf_images = true,
            ("--version", None) => {
                // Same composed product version as the core: VERSION at
                // the repo root plus the development commit suffix.
                println!("markdownify {}", markdownify_core::version());
                println!("by RiskyMH <https://riskymh.dev>");
                return Ok(ExitCode::SUCCESS);
            }
            ("-h" | "--help", None) => {
                print!("{USAGE}");
                return Ok(ExitCode::SUCCESS);
            }
            // Anything else that isn't a long option is an input path
            // (`-` included); unknown `--flags` are rejected below.
            (other, None) if !other.starts_with("--") => files.push(PathBuf::from(other)),
            _ => return Err(usage_error(&format!("unknown option {arg}"))),
        }
        i += 1;
    }

    if files.is_empty() {
        return Err(usage_error("no input files"));
    }
    if opts.stream && opts.json {
        return Err(usage_error("--stream and --json are mutually exclusive"));
    }
    // Engine / format switches (same core knobs as the GUI Settings).
    if let Some(mode) = opts.speech_engine {
        if !markdownify_core::set_speech_engine(mode.tag()) {
            return Err(usage_error("--speech expects analyzer, classic, or auto"));
        }
    }
    if let Some(mode) = opts.ocr_engine {
        if !markdownify_core::set_ocr_engine(mode.tag()) {
            return Err(usage_error("--ocr expects document, classic, or auto"));
        }
    }
    if let Some(mode) = opts.rich_text_engine {
        if !markdownify_core::set_parser_engine("richtext", mode.tag()) {
            return Err(usage_error("--rich-text expects native, rust, or auto"));
        }
    }
    if let Some(mode) = opts.pdf_engine {
        if !markdownify_core::set_parser_engine("pdf", mode.tag()) {
            return Err(usage_error("--pdf-engine expects pdfkit, text, or auto"));
        }
    }
    if let Some(mode) = opts.video_engine {
        if !markdownify_core::set_parser_engine("video", mode.tag()) {
            return Err(usage_error("--video expects captions, transcribe, or auto"));
        }
    }
    if let Some(mode) = opts.unknown_engine {
        if !markdownify_core::set_parser_engine("unknown", mode.tag()) {
            return Err(usage_error("--unknown expects spotlight, preview, or auto"));
        }
    }
    if opts.no_pdf_metadata {
        markdownify_core::set_format_enrichment("pdfmeta", false);
    }
    if opts.no_media_metadata {
        markdownify_core::set_format_enrichment("media", false);
    }
    if opts.no_detect {
        markdownify_core::set_parser_engine("detect", "extension");
    }
    if opts.no_attachments {
        markdownify_core::set_format_enrichment("office", false);
    }
    if opts.no_pdf_images {
        markdownify_core::set_format_enrichment("pdf", false);
    }
    for cat in &opts.disable {
        if !markdownify_core::set_category_enabled(cat, false) {
            return Err(usage_error(&format!(
                "unknown category {cat} (document,image,audio,archive,text,data)"
            )));
        }
    }
    if files.iter().any(|f| f.as_os_str() == "-") && files.len() != 1 {
        return Err(usage_error("stdin ('-') must be the only input"));
    }
    // Folder mode: single directory input + required -o output directory.
    if files.len() == 1 && files[0].is_dir() {
        let Some(out_dir) = &opts.output else {
            return Err(usage_error("folder input needs -o <output-dir>"));
        };
        return match run_folder(&files[0], out_dir, &opts) {
            Ok(()) => Ok(ExitCode::SUCCESS),
            Err(e) => {
                eprintln!("{}: {e}", files[0].display());
                Err(ExitCode::FAILURE)
            }
        };
    }
    if opts.output.is_some() && files.len() != 1 {
        return Err(usage_error(
            "--output with a file input requires exactly one input file",
        ));
    }

    // One sink for the whole stream run: files run one job at a time and
    // batches are routed by job id. Installed before the first job so no
    // early event lands in a job's poll queue instead.
    let stream_sink = opts.stream.then(SinkSession::install);
    let mut failed = false;
    for file in &files {
        // Streaming always has a sink by construction; stdin has no
        // streamed events, so it keeps the synchronous path.
        let result = match (&stream_sink, file.as_os_str() == "-") {
            (Some(sink), false) => run_streaming_file(file, &opts, sink),
            _ => run_one(file, &opts),
        };
        match &result {
            Ok(conversion) => {
                if let Some(out_path) = &opts.output {
                    if let Err(e) = write_output(out_path, conversion) {
                        failed = true;
                        eprintln!(
                            "{}: cannot write {}: {e}",
                            file.display(),
                            out_path.display()
                        );
                    }
                } else if opts.json {
                    println!(
                        "{}",
                        serde_json::json!({
                            "file": label(file),
                            "ok": true,
                            "output": conversion.markdown,
                            "assets": asset_names(&conversion.assets),
                        })
                    );
                } else if !opts.stream {
                    print!("{}", conversion.markdown);
                    if !conversion.assets.is_empty() {
                        eprintln!(
                            "\n[{} asset(s) extracted ({}); use -o to write them alongside]",
                            conversion.assets.len(),
                            asset_names(&conversion.assets).join(", ")
                        );
                    }
                }
                // --stream already printed deltas as they arrived.
            }
            Err(e) => {
                failed = true;
                if opts.json {
                    println!(
                        "{}",
                        serde_json::json!({ "file": label(file), "ok": false, "error": e })
                    );
                } else {
                    eprintln!("{}: {e}", file.display());
                }
            }
        }
    }

    // Drop (which clears the sink) before returning the exit code.
    drop(stream_sink);
    Ok(if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

fn label(file: &Path) -> String {
    if file.as_os_str() == "-" {
        "<stdin>".to_string()
    } else {
        file.display().to_string()
    }
}

fn asset_names(assets: &[Asset]) -> Vec<String> {
    assets.iter().map(|a| a.name.clone()).collect()
}

fn run_folder(input: &Path, output: &Path, opts: &Opts) -> Result<(), String> {
    if opts.stream {
        let sink = SinkSession::install();
        let job_id =
            markdownify_core::start_folder_conversion(input.to_path_buf(), output.to_path_buf());
        loop {
            let Some(batch) = sink.recv() else {
                return Err("job vanished".into());
            };
            // The sink is global: ignore batches replayed for other jobs.
            if batch.job_id != job_id {
                continue;
            }
            for event in batch.events {
                if let JobEvent::Progress { percent, message } = event {
                    eprint!(
                        "{} {message}\r",
                        percent
                            .map(|p| format!("[{p:.0}%]"))
                            .unwrap_or_else(|| "[…]".to_string())
                    );
                }
            }
            match batch.state {
                JobState::Running | JobState::Queued => {}
                JobState::Succeeded => return Ok(()),
                JobState::Failed | JobState::Cancelled => {
                    return Err("folder conversion failed".into())
                }
            }
        }
    }
    let report = markdownify_core::convert_folder_sync(input, output)?;
    let reflow_failures = if opts.reflow {
        reflow_tree(output, opts)
    } else {
        Vec::new()
    };
    if opts.json {
        println!(
            "{}",
            serde_json::json!({
                "folder": input.display().to_string(),
                "output": output.display().to_string(),
                "converted": report.converted,
                "failed": report.failed,
                "skipped": report.skipped,
            })
        );
    } else {
        print!("{}", report.summary());
    }
    if !reflow_failures.is_empty() {
        return Err(format!(
            "reflow failed for {} path(s): {}",
            reflow_failures.len(),
            reflow_failures.join("; ")
        ));
    }
    if report.failed.is_empty() {
        Ok(())
    } else {
        Err(format!("{} file(s) failed", report.failed.len()))
    }
}

fn reflow_text(text: &str, opts: &Opts) -> String {
    if opts.reflow_ai {
        markdownify_core::convert::reflow::reflow_markdown_ai(text)
    } else {
        markdownify_core::convert::reflow::reflow_markdown(text)
    }
}

/// Reflow every `.md` under `dir`. Returns every path that could not be
/// listed, read or rewritten: folder mode must not report success after
/// a partially applied reflow.
fn reflow_tree(dir: &Path, opts: &Opts) -> Vec<String> {
    let mut failures = Vec::new();
    reflow_dir(dir, opts, &mut failures);
    failures
}

fn reflow_dir(dir: &Path, opts: &Opts, failures: &mut Vec<String>) {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) => {
            failures.push(format!("{}: {e}", dir.display()));
            return;
        }
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                failures.push(format!("{}: {e}", dir.display()));
                continue;
            }
        };
        let path = entry.path();
        if path.is_dir() {
            reflow_dir(&path, opts, failures);
        } else if path.extension().and_then(|e| e.to_str()) == Some("md") {
            match std::fs::read_to_string(&path) {
                Ok(text) => {
                    if let Err(e) = std::fs::write(&path, reflow_text(&text, opts)) {
                        failures.push(format!("{}: {e}", path.display()));
                    }
                }
                Err(e) => failures.push(format!("{}: {e}", path.display())),
            }
        }
    }
}

fn write_output(out_path: &Path, conversion: &ConversionResult) -> Result<(), String> {
    if let Some(parent) = out_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
    }
    std::fs::write(out_path, &conversion.markdown).map_err(|e| e.to_string())?;
    if !conversion.assets.is_empty() {
        // NOTE: markdown refs were generated with the default "assets"
        // prefix; the sidecar dir matches it for a bare `out.md`, and for
        // folder mode the core already set `<stem>.assets` refs.
        let stem = out_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("output");
        let dir = out_path.with_file_name(format!("{stem}.assets"));
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        for asset in &conversion.assets {
            let dest = dir.join(&asset.name);
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            std::fs::write(&dest, &asset.data).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

/// Streaming path: the sink is a required parameter, so the
/// "stream mode owns a sink" invariant is expressed by the type instead
/// of an `expect` that could panic.
fn run_streaming_file(
    file: &Path,
    opts: &Opts,
    sink: &SinkSession,
) -> Result<ConversionResult, String> {
    let mut result = run_streaming(file, opts.reflow, sink)?;
    if opts.reflow {
        result.markdown = reflow_text(&result.markdown, opts);
        print!("{}", result.markdown);
    }
    Ok(result)
}

fn run_one(file: &Path, opts: &Opts) -> Result<ConversionResult, String> {
    if file.as_os_str() == "-" {
        let mut bytes = Vec::new();
        std::io::stdin()
            .read_to_end(&mut bytes)
            .map_err(|e| format!("cannot read stdin: {e}"))?;
        let name = format!("stdin.{}", opts.from_ext.as_deref().unwrap_or("txt"));
        let cancel = AtomicBool::new(false);
        let mut sink = |_e: JobEvent| {};
        let mut result = convert_bytes_full(&name, &bytes, &cancel, &mut sink)?;
        if opts.reflow {
            result.markdown = reflow_text(&result.markdown, opts);
        }
        return Ok(result);
    }
    // With -o, refs should point at the sidecar dir next to the output.
    let prefix = match &opts.output {
        Some(out) => {
            let stem = out.file_stem().and_then(|s| s.to_str()).unwrap_or("output");
            format!("{stem}.assets")
        }
        None => "assets".to_string(),
    };
    let cancel = AtomicBool::new(false);
    let mut sink = |event: JobEvent| {
        if let JobEvent::Progress { percent, message } = event {
            eprint!(
                "{} {message}\r",
                percent
                    .map(|p| format!("[{p:.0}%]"))
                    .unwrap_or_else(|| "[…]".to_string())
            );
        }
    };
    let paused = std::sync::Mutex::new(false);
    let pause_cv = std::sync::Condvar::new();
    let mut result = markdownify_core::convert::convert_path(
        file, &cancel, &paused, &pause_cv, &mut sink, &prefix,
    );
    if !opts.json {
        eprintln!();
    }
    if opts.reflow {
        if let Ok(r) = &mut result {
            r.markdown = reflow_text(&r.markdown, opts);
        }
    }
    result
}

fn run_streaming(path: &Path, quiet: bool, sink: &SinkSession) -> Result<ConversionResult, String> {
    use std::io::Write;
    let job_id = markdownify_core::start_conversion(path.to_path_buf());
    let mut printed_delta = false;
    let mut collected = String::new();
    let mut last_assets: Vec<Asset> = Vec::new();
    loop {
        let Some(batch) = sink.recv() else {
            return Err("job vanished".to_string());
        };
        // The sink is global: ignore batches replayed for other jobs.
        if batch.job_id != job_id {
            continue;
        }
        if !batch.assets.is_empty() {
            last_assets = batch.assets;
        }
        let mut failed_error: Option<String> = None;
        for event in batch.events {
            match event {
                JobEvent::Progress { percent, message } => eprint!(
                    "{} {message}\r",
                    percent
                        .map(|p| format!("[{p:.0}%]"))
                        .unwrap_or_else(|| "[…]".to_string())
                ),
                JobEvent::OutputDelta { text } => {
                    printed_delta = true;
                    if !quiet {
                        print!("{text}");
                        let _ = std::io::stdout().flush();
                    }
                    collected.push_str(&text);
                }
                JobEvent::Engine { .. } => {}
                JobEvent::Failed { error } => failed_error = Some(error),
                JobEvent::Completed | JobEvent::Cancelled => {}
            }
        }
        match batch.state {
            JobState::Running | JobState::Queued => {}
            JobState::Succeeded => {
                eprintln!();
                let _ = markdownify_core::forget_conversion(job_id);
                // The terminal snapshot is authoritative even when deltas
                // were streamed: deltas are for live display, the snapshot
                // is what -o writes and what callers (e.g. reflow) consume.
                let output = batch.output.filter(|s| !s.is_empty()).unwrap_or(collected);
                if !printed_delta && !quiet {
                    print!("{output}");
                }
                return Ok(ConversionResult {
                    markdown: output,
                    assets: last_assets,
                });
            }
            JobState::Failed => {
                let _ = markdownify_core::forget_conversion(job_id);
                // Report the converter's own error ("Vision found no text
                // in image"), not a generic failure: the terminal batch
                // carries it, and swallowing it is the "just says
                // loading" symptom.
                return Err(failed_error.unwrap_or_else(|| "conversion failed".to_string()));
            }
            JobState::Cancelled => {
                let _ = markdownify_core::forget_conversion(job_id);
                return Err("cancelled".to_string());
            }
        }
    }
}

/// Owns the process-wide push sink for a run. Batches are forwarded to
/// the main thread over an unbounded channel; the callback itself never
/// prints (the core dispatcher thread must stay non-blocking) and never
/// calls back into the core.
///
/// Why unbounded: the callback runs on the core dispatcher thread, which
/// must never block on the host. A bounded channel would either block it
/// (stalling every other job) or force a drop policy, and dropping a
/// batch can lose streamed text or the terminal state/snapshot. The core
/// already coalesces deliveries (8 ms window, one merged output delta per
/// batch, capped progress events), so this queue grows only with text the
/// conversion actually produced. The CLI accumulates that same text in
/// memory anyway (`collected` for --stream, the retained output snapshot
/// otherwise), so the queue adds no asymptotic memory. The main thread
/// drains it continuously; only a pathologically slow stdout can let it
/// lag, and backpressure is the wrong signal to send to a dispatcher
/// shared by every job.
struct SinkSession {
    batches: Receiver<EventBatch>,
}

impl SinkSession {
    fn install() -> Self {
        let (tx, batches) = mpsc::channel();
        set_event_sink(Box::new(move |batch| {
            let _ = tx.send(batch);
        }));
        Self { batches }
    }

    fn recv(&self) -> Option<EventBatch> {
        self.batches.recv().ok()
    }
}

impl Drop for SinkSession {
    fn drop(&mut self) {
        // Runs on the main thread (the callback only sends), never from
        // inside the dispatcher callback.
        clear_event_sink();
    }
}

fn usage_error(message: &str) -> ExitCode {
    eprintln!("markdownify: {message}\n\n{USAGE}");
    ExitCode::from(2)
}
