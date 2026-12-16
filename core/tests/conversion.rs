//! Integration tests for the public `markdownify-core` API surface.
//!
//! Only tests that pin real behaviour belong here: host-engine plumbing,
//! scheduler edge cases, conversion quirks and the C ABI contract. Unit
//! tests for private helpers live in their own modules.

use std::path::PathBuf;

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../testdata")
        .join(name)
}

/// Serializes tests that touch process-global state: host engine slots,
/// the push event sink, or parser-mode overrides.
static ENGINE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn engine_lock() -> std::sync::MutexGuard<'static, ()> {
    ENGINE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------------------
// Host-engine ABI helpers
// ---------------------------------------------------------------------------

fn mdstr(text: &str) -> markdownify_core::ffi::MdStr {
    markdownify_core::ffi::MdStr {
        ptr: text.as_ptr().cast(),
        len: text.len(),
    }
}

fn mdstr_string(s: markdownify_core::ffi::MdStr) -> String {
    if s.ptr.is_null() || s.len == 0 {
        return String::new();
    }
    let bytes = unsafe { std::slice::from_raw_parts(s.ptr as *const u8, s.len) };
    String::from_utf8_lossy(bytes).into_owned()
}

/// Host-allocated string the core releases through `fake_free`.
fn host_str(text: &str) -> markdownify_core::ffi::MdStr {
    let boxed = text.as_bytes().to_vec().into_boxed_slice();
    let len = boxed.len();
    markdownify_core::ffi::MdStr {
        ptr: Box::into_raw(boxed) as *const std::ffi::c_char,
        len,
    }
}

/// Host-allocated byte buffer the core releases through `fake_free`.
fn host_bytes(bytes: &[u8]) -> markdownify_core::ffi::MdBytes {
    let boxed = bytes.to_vec().into_boxed_slice();
    let len = boxed.len();
    markdownify_core::ffi::MdBytes {
        ptr: Box::into_raw(boxed) as *mut u8,
        len,
    }
}

unsafe extern "C" fn fake_free(ptr: *mut std::ffi::c_void, len: usize) {
    if ptr.is_null() {
        return;
    }
    unsafe {
        drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(
            ptr as *mut u8,
            len,
        )));
    }
}

// ===========================================================================
// Core conversion helpers
// ===========================================================================

#[test]
fn wait_if_paused_exits_on_cancel_or_resume() {
    use markdownify_core::convert::wait_if_paused;
    use std::sync::atomic::AtomicBool;
    // Forget-while-paused sets cancel: the park loop must exit.
    let paused = std::sync::Mutex::new(true);
    let cv = std::sync::Condvar::new();
    let cancel = AtomicBool::new(true);
    wait_if_paused(&cancel, &paused, &cv);

    // Resume (paused=false + notify) also wakes a parked worker.
    let paused = std::sync::Arc::new(std::sync::Mutex::new(true));
    let cv = std::sync::Arc::new(std::sync::Condvar::new());
    let cancel = std::sync::Arc::new(AtomicBool::new(false));
    let (p2, c2, cancel2) = (paused.clone(), cv.clone(), cancel.clone());
    let worker = std::thread::spawn(move || wait_if_paused(&cancel2, &p2, &c2));
    std::thread::sleep(std::time::Duration::from_millis(20));
    *paused.lock().unwrap() = false;
    cv.notify_all();
    worker.join().unwrap();
}

#[test]
fn capped_zip_read_stops_at_the_cap() {
    use markdownify_core::convert::zip_read_bytes_capped;
    let mut small = std::io::Cursor::new(vec![7u8; 100]);
    assert_eq!(
        zip_read_bytes_capped(&mut small, 100)
            .unwrap()
            .unwrap()
            .len(),
        100
    );
    let mut big = std::io::Cursor::new(vec![7u8; 101]);
    assert!(zip_read_bytes_capped(&mut big, 100).unwrap().is_none());
}

// ===========================================================================
// Classification and folder scanning
// ===========================================================================

#[test]
fn classify_and_scan_public_api() {
    use markdownify_core::convert::{sqlite, SUPPORTED_EXTENSIONS};
    use markdownify_core::{classify_path, scan_folder, Category, FileClass, FileKind};

    let class = |name: &str| classify_path(std::path::Path::new(name));

    let csv = class("sample.csv");
    assert!(csv.supported);
    assert_eq!(
        (csv.category, csv.kind),
        (Category::Data, FileKind::Spreadsheet)
    );
    assert!(!csv.checkpointable && !csv.plain_text);

    let pdf = class("paper.pdf");
    assert_eq!(
        (pdf.category, pdf.kind),
        (Category::Document, FileKind::Document)
    );
    assert!(pdf.checkpointable);

    let png = class("image.png");
    assert_eq!((png.category, png.kind), (Category::Image, FileKind::Image));
    assert!(png.is_image && !png.is_video && !png.is_audio);
    let mp3 = class("clip.mp3");
    assert_eq!(mp3.kind, FileKind::Audio);
    assert!(mp3.is_audio && !mp3.is_video);
    let mp4 = class("clip.mp4");
    assert_eq!(mp4.kind, FileKind::Video);
    assert!(mp4.is_video && !mp4.is_audio);

    assert!(class("bundle.zip").checkpointable);
    assert_eq!(class("notes.db").kind, FileKind::Database);
    assert_eq!(class("notes.db").supported, sqlite::available());
    assert!(class("notes.txt").plain_text);
    assert!(!class("notes.md").plain_text);
    assert!(classify_path(std::path::Path::new(".")).is_folder);
    assert_eq!(class("mystery.unknownxyz").kind, FileKind::Other);
    assert!(!class("mystery.unknownxyz").supported);

    // Every advertised extension maps to a real kind (database
    // extensions only convert where system SQLite is linked).
    for ext in SUPPORTED_EXTENSIONS {
        let c = classify_path(std::path::Path::new(&format!("file.{ext}")));
        assert_ne!(c.kind, FileKind::Other, "{ext} has no kind");
        assert_eq!(
            c.supported,
            sqlite::available() || c.kind != FileKind::Database,
            "{ext} support mismatch"
        );
    }

    // Folder scan sees visible files, recurses, and reports classifications.
    let dir = std::env::temp_dir().join(format!(
        "md-classify-scan-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(dir.join("nested")).unwrap();
    std::fs::write(dir.join("a.pdf"), b"x").unwrap();
    std::fs::write(dir.join("nested/b.txt"), b"x").unwrap();
    std::fs::write(dir.join(".hidden"), b"x").unwrap();
    std::fs::write(dir.join("c.unknownxyz"), b"x").unwrap();
    let mut seen: Vec<(String, FileClass)> = Vec::new();
    let count = scan_folder(&dir, &mut |relative, class| {
        seen.push((relative.display().to_string(), *class))
    })
    .unwrap();
    assert_eq!(count, 3);
    let mut names: Vec<String> = seen.iter().map(|(n, _)| n.clone()).collect();
    names.sort();
    assert_eq!(names, ["a.pdf", "c.unknownxyz", "nested/b.txt"]);
    assert!(seen.iter().any(|(n, c)| n == "a.pdf" && c.checkpointable));
    assert!(seen
        .iter()
        .any(|(n, c)| n == "c.unknownxyz" && !c.supported));
    assert!(!names.iter().any(|n| n.contains("hidden")));
    let _ = std::fs::remove_dir_all(&dir);
}

// ===========================================================================
// C ABI
// ===========================================================================

#[test]
fn abi_struct_layouts() {
    use markdownify_core::ffi::{
        MdBatch, MdBytes, MdCapabilities, MdEvent, MdFileClass, MdFolderReport, MdLayout, MdStr,
        MD_ABI_VERSION, MD_ERR_INVALID_ARGUMENT, MD_OK,
    };
    use std::mem::{align_of, offset_of, size_of};

    // MdStr / MdBytes.
    assert_eq!(offset_of!(MdStr, ptr), 0);
    assert_eq!(offset_of!(MdStr, len), size_of::<usize>());
    assert_eq!(size_of::<MdStr>(), 2 * size_of::<usize>());
    assert_eq!(align_of::<MdStr>(), align_of::<usize>());
    assert_eq!(offset_of!(MdBytes, ptr), 0);
    assert_eq!(offset_of!(MdBytes, len), size_of::<usize>());
    assert_eq!(size_of::<MdBytes>(), 2 * size_of::<usize>());
    assert_eq!(align_of::<MdBytes>(), align_of::<usize>());
    assert_eq!(MD_ABI_VERSION, 1);

    // MdEvent.
    assert_eq!(offset_of!(MdEvent, struct_size), 0);
    assert_eq!(offset_of!(MdEvent, r#type), 4);
    assert_eq!(offset_of!(MdEvent, has_percent), 8);
    assert_eq!(offset_of!(MdEvent, percent), 12);
    assert_eq!(offset_of!(MdEvent, message), 16);
    assert_eq!(offset_of!(MdEvent, text), 16 + size_of::<MdStr>());
    assert_eq!(offset_of!(MdEvent, output), 16 + 2 * size_of::<MdStr>());
    assert_eq!(offset_of!(MdEvent, error), 16 + 3 * size_of::<MdStr>());
    assert_eq!(offset_of!(MdEvent, loggable), 16 + 4 * size_of::<MdStr>());
    assert_eq!(
        offset_of!(MdEvent, phase),
        offset_of!(MdEvent, loggable) + 4
    );
    assert_eq!(
        offset_of!(MdEvent, duration_ms),
        offset_of!(MdEvent, phase) + 4
    );
    assert!(size_of::<MdEvent>() >= offset_of!(MdEvent, duration_ms) + 4);
    assert_eq!(size_of::<MdEvent>() % align_of::<MdEvent>(), 0);
    assert_eq!(align_of::<MdEvent>(), align_of::<MdStr>());

    // MdBatch.
    assert_eq!(offset_of!(MdBatch, struct_size), 0);
    assert_eq!(offset_of!(MdBatch, abi_version), 4);
    assert_eq!(offset_of!(MdBatch, job_id), 8);
    assert_eq!(offset_of!(MdBatch, state), 16);
    assert_eq!(offset_of!(MdBatch, event_count), 20);
    assert_eq!(offset_of!(MdBatch, events), 24);
    assert_eq!(
        offset_of!(MdBatch, output),
        24 + size_of::<*const MdEvent>()
    );
    assert_eq!(
        offset_of!(MdBatch, phase),
        offset_of!(MdBatch, output) + size_of::<MdStr>()
    );
    assert_eq!(
        offset_of!(MdBatch, engine_kind),
        offset_of!(MdBatch, phase) + 4
    );
    assert_eq!(
        offset_of!(MdBatch, engine_label),
        offset_of!(MdBatch, engine_kind) + 4
    );
    assert_eq!(
        offset_of!(MdBatch, status_detail),
        offset_of!(MdBatch, engine_label) + size_of::<MdStr>()
    );
    assert_eq!(
        offset_of!(MdBatch, word_count),
        offset_of!(MdBatch, status_detail) + size_of::<MdStr>()
    );
    assert_eq!(
        offset_of!(MdBatch, is_terminal),
        offset_of!(MdBatch, word_count) + 4
    );
    assert_eq!(size_of::<MdBatch>(), offset_of!(MdBatch, is_terminal) + 4);
    assert_eq!(align_of::<MdBatch>(), align_of::<u64>());

    // MdFolderReport.
    assert_eq!(offset_of!(MdFolderReport, struct_size), 0);
    assert_eq!(offset_of!(MdFolderReport, converted), 4);
    assert_eq!(offset_of!(MdFolderReport, failed), 8);
    assert_eq!(offset_of!(MdFolderReport, skipped), 12);
    assert_eq!(offset_of!(MdFolderReport, summary), 16);
    assert_eq!(offset_of!(MdFolderReport, error), 16 + size_of::<MdStr>());
    assert_eq!(size_of::<MdFolderReport>(), 16 + 2 * size_of::<MdStr>());

    // MdFileClass.
    assert_eq!(offset_of!(MdFileClass, struct_size), 0);
    assert_eq!(offset_of!(MdFileClass, supported), 4);
    assert_eq!(offset_of!(MdFileClass, category), 8);
    assert_eq!(offset_of!(MdFileClass, kind), 12);
    assert_eq!(offset_of!(MdFileClass, checkpointable), 16);
    assert_eq!(offset_of!(MdFileClass, plain_text), 20);
    assert_eq!(offset_of!(MdFileClass, is_image), 24);
    assert_eq!(offset_of!(MdFileClass, is_video), 28);
    assert_eq!(offset_of!(MdFileClass, is_audio), 32);
    assert_eq!(offset_of!(MdFileClass, is_folder), 36);
    assert_eq!(size_of::<MdFileClass>(), 40);
    assert_eq!(align_of::<MdFileClass>(), 4);

    // MdCapabilities.
    assert_eq!(offset_of!(MdCapabilities, struct_size), 0);
    assert_eq!(offset_of!(MdCapabilities, abi_version), 4);
    assert_eq!(offset_of!(MdCapabilities, has_ocr), 8);
    assert_eq!(offset_of!(MdCapabilities, has_speech), 12);
    assert_eq!(offset_of!(MdCapabilities, has_pdf_renderer), 16);
    assert_eq!(offset_of!(MdCapabilities, has_media_metadata), 20);
    assert_eq!(offset_of!(MdCapabilities, has_ai_reflow), 24);
    assert_eq!(size_of::<MdCapabilities>(), 28);
    assert_eq!(align_of::<MdCapabilities>(), 4);

    // The layout probe reports the Rust truth.
    let mut layout = MdLayout {
        struct_size: size_of::<MdLayout>() as u32,
        abi_version: 0,
        str_size: 0,
        str_align: 0,
        event_size: 0,
        event_align: 0,
        batch_size: 0,
        batch_align: 0,
        folder_report_size: 0,
        folder_report_align: 0,
    };
    assert_eq!(markdownify_core::ffi::md_layout(&mut layout), MD_OK);
    assert_eq!(layout.struct_size as usize, size_of::<MdLayout>());
    assert_eq!(layout.abi_version, MD_ABI_VERSION);
    assert_eq!(layout.str_size as usize, size_of::<MdStr>());
    assert_eq!(layout.str_align as usize, align_of::<MdStr>());
    assert_eq!(layout.event_size as usize, size_of::<MdEvent>());
    assert_eq!(layout.event_align as usize, align_of::<MdEvent>());
    assert_eq!(layout.batch_size as usize, size_of::<MdBatch>());
    assert_eq!(layout.batch_align as usize, align_of::<MdBatch>());
    assert_eq!(
        layout.folder_report_size as usize,
        size_of::<MdFolderReport>()
    );
    assert_eq!(
        layout.folder_report_align as usize,
        align_of::<MdFolderReport>()
    );
    assert_eq!(
        markdownify_core::ffi::md_layout(std::ptr::null_mut()),
        MD_ERR_INVALID_ARGUMENT
    );

    // Fixed offsets on 64-bit targets.
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(offset_of!(MdEvent, loggable), 80);
        assert_eq!(offset_of!(MdEvent, phase), 84);
        assert_eq!(offset_of!(MdEvent, duration_ms), 88);
        assert_eq!(size_of::<MdEvent>(), 96);
        assert_eq!(align_of::<MdEvent>(), 8);
        assert_eq!(offset_of!(MdBatch, phase), 48);
        assert_eq!(offset_of!(MdBatch, engine_kind), 52);
        assert_eq!(offset_of!(MdBatch, engine_label), 56);
        assert_eq!(offset_of!(MdBatch, status_detail), 72);
        assert_eq!(offset_of!(MdBatch, word_count), 88);
        assert_eq!(offset_of!(MdBatch, is_terminal), 92);
        assert_eq!(size_of::<MdBatch>(), 96);
        assert_eq!(align_of::<MdBatch>(), 8);
        assert_eq!(size_of::<MdFolderReport>(), 48);
    }
}

#[test]
fn ffi_callback_receives_typed_batch() {
    use markdownify_core::ffi::{
        MdBatch, MdEvent, MD_EVENT_COMPLETED, MD_EVENT_PROGRESS, MD_OK, MD_STATE_SUCCEEDED,
    };
    use std::sync::Mutex;

    #[derive(Clone, Debug)]
    struct Event {
        kind: i32,
        message: Vec<u8>,
        text: Vec<u8>,
        output: Vec<u8>,
        error: Vec<u8>,
        percent: Option<f32>,
    }

    #[derive(Clone, Debug)]
    struct Batch {
        job_id: u64,
        state: i32,
        output: Vec<u8>,
        events: Vec<Event>,
    }

    // The C-style callback only borrows the batch for the duration of
    // the call: every MdStr is copied out here.
    static RECEIVED: Mutex<Vec<Batch>> = Mutex::new(Vec::new());

    fn copy_str(s: markdownify_core::ffi::MdStr) -> Vec<u8> {
        if s.ptr.is_null() || s.len == 0 {
            return Vec::new();
        }
        unsafe { std::slice::from_raw_parts(s.ptr as *const u8, s.len) }.to_vec()
    }

    extern "C" fn on_batch(_ctx: *mut std::ffi::c_void, batch: *const MdBatch) {
        if batch.is_null() {
            return;
        }
        let batch = unsafe { &*batch };
        assert_eq!(batch.struct_size as usize, std::mem::size_of::<MdBatch>());
        assert_eq!(batch.abi_version, markdownify_core::ffi::MD_ABI_VERSION);
        let events: &[MdEvent] = if batch.event_count == 0 {
            &[]
        } else {
            assert!(!batch.events.is_null());
            unsafe { std::slice::from_raw_parts(batch.events, batch.event_count as usize) }
        };
        RECEIVED.lock().unwrap().push(Batch {
            job_id: batch.job_id,
            state: batch.state,
            output: copy_str(batch.output),
            events: events
                .iter()
                .map(|e| Event {
                    kind: e.r#type,
                    message: copy_str(e.message),
                    text: copy_str(e.text),
                    output: copy_str(e.output),
                    error: copy_str(e.error),
                    percent: (e.has_percent != 0).then_some(e.percent),
                })
                .collect(),
        });
    }

    let _guard = engine_lock();
    RECEIVED.lock().unwrap().clear();
    assert_eq!(
        markdownify_core::ffi::md_set_event_callback(Some(on_batch), std::ptr::null_mut()),
        MD_OK
    );
    let id = markdownify_core::start_conversion(temp_file("txt", "ffi"));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut terminal = None;
    while std::time::Instant::now() < deadline && terminal.is_none() {
        std::thread::sleep(std::time::Duration::from_millis(10));
        terminal = RECEIVED
            .lock()
            .unwrap()
            .iter()
            .find(|b| b.job_id == id && b.state == MD_STATE_SUCCEEDED)
            .cloned();
    }
    assert_eq!(markdownify_core::ffi::md_clear_event_callback(), MD_OK);
    let _ = markdownify_core::forget_conversion(id);
    let terminal = terminal.expect("callback should deliver this job's terminal batch");
    // The output is delivered exactly once, on the batch itself: the
    // Completed event is a bare marker with no output field.
    assert!(
        !terminal.output.is_empty(),
        "terminal batch must carry the output"
    );
    assert!(
        terminal
            .events
            .iter()
            .any(|e| e.kind == MD_EVENT_PROGRESS && !e.message.is_empty()),
        "progress events must map to MD_EVENT_PROGRESS with a message"
    );
    let completed = terminal
        .events
        .iter()
        .find(|e| e.kind == MD_EVENT_COMPLETED)
        .expect("completed marker");
    assert!(
        completed.output.is_empty() && completed.text.is_empty(),
        "completed event must not duplicate the output"
    );
    assert!(completed.error.is_empty());
    assert!(completed.percent.is_none());
}

fn temp_file(ext: &str, name: &str) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!("md-ffi-{}-{name}.{ext}", std::process::id()));
    std::fs::write(&path, b"x").unwrap();
    path
}

// ===========================================================================
// SQLite
// ===========================================================================

/// SQLite: tables and views become Markdown tables, read-only.
/// Blobs render as byte counts, pipes/newlines in cells are escaped,
/// and a non-database file is a clean error (not a panic).
#[cfg(any(target_os = "macos", target_os = "ios"))]
#[test]
fn sqlite_db_converts_tables_and_views() {
    let _guard = engine_lock();
    let path = std::env::temp_dir().join("markdownify-test.sqlite3");
    let _ = std::fs::remove_file(&path);
    // Fixture built with the OS sqlite3 CLI (ships with macOS); the
    // converter itself links the same system libsqlite3 via FFI.
    let status = std::process::Command::new("sqlite3")
        .arg(&path)
        .arg(
            "CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT, note TEXT, data BLOB); \
             INSERT INTO users VALUES (1, 'Ada', 'a|b', x'deadbeef'); \
             CREATE VIEW v_users AS SELECT id, name FROM users;",
        )
        .status()
        .expect("sqlite3 CLI available (ships with macOS)");
    assert!(status.success());
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let mut sink = |_e: markdownify_core::JobEvent| {};
    let md = markdownify_core::convert_sync(&path, &cancel, &mut sink).unwrap();
    assert!(md.contains("# users"), "md:\n{md}");
    assert!(md.contains("| id | name | note | data |"), "md:\n{md}");
    assert!(md.contains("a\\|b"), "pipe must be escaped, md:\n{md}");
    assert!(md.contains("[blob: 4 bytes]"), "md:\n{md}");
    assert!(md.contains("# v_users"), "view missing, md:\n{md}");

    // Non-database .db/.sqlite content reports the real database
    // error instead of a binary header preview.
    let bogus = std::env::temp_dir().join("markdownify-bogus.sqlite3");
    std::fs::write(&bogus, b"not a database at all").unwrap();
    let err = markdownify_core::convert_sync(&bogus, &cancel, &mut sink)
        .expect_err("bogus db must report the database error");
    assert!(err.contains("not a database"), "err: {err}");
}

// ===========================================================================
// PDF: text extraction, embedded images, and host rendering
// ===========================================================================

/// Typst-generated PDFs: their ToUnicode CMaps carry a PS-Adobe header
/// plus /CMapVersion and /WMode lines. The CMap parser must accept them
/// instead of swallowing the per-page error and yielding an empty
/// document for a PDF with a perfectly good text layer.
#[test]
fn pdf_typst_style_tounicode_cmap_extracts_text() {
    let _guard = engine_lock();
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let mut sink = |_e: markdownify_core::JobEvent| {};
    let md = markdownify_core::convert_sync(&fixture("typst-cmap.pdf"), &cancel, &mut sink)
        .expect("Typst-style ToUnicode CMap should parse");
    assert!(md.contains("Hello"), "expected extracted text, got: {md:?}");
}

/// PDF embedded images become assets: FlateDecode rasters are
/// re-encoded as PNG, DCTDecode JPEGs pass through raw. Deduped by
/// XObject id; main text extraction happens first.
#[test]
fn pdf_embedded_images_extracted() {
    let _guard = engine_lock();
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let mut sink = |_e: markdownify_core::JobEvent| {};
    let result =
        markdownify_core::convert_sync_full(&fixture("pdf-images.pdf"), &cancel, &mut sink)
            .expect("pdf with images should convert");
    assert!(
        result.markdown.contains("BodyText"),
        "md: {:?}",
        result.markdown
    );
    assert_eq!(
        result.assets.len(),
        2,
        "assets: {:?}",
        result.assets.iter().map(|a| &a.name).collect::<Vec<_>>()
    );
    let png = result
        .assets
        .iter()
        .find(|a| a.name.ends_with(".png"))
        .expect("png asset");
    assert!(
        png.data.starts_with(b"\x89PNG\r\n\x1a\n"),
        "expected PNG signature"
    );
    let jpg = result
        .assets
        .iter()
        .find(|a| a.name.ends_with(".jpg"))
        .expect("jpg asset");
    assert_eq!(
        &jpg.data[..8],
        b"\xff\xd8\xff\xe0FAKE",
        "jpeg bytes pass through raw"
    );
}

// A valid 1x1 RGBA PNG: the renderer's only job is producing image bytes.
const TINY_PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0b, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x60, 0x00, 0x02, 0x00,
    0x00, 0x05, 0x00, 0x01, 0x7a, 0x5e, 0xab, 0x3f, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44,
    0xae, 0x42, 0x60, 0x82,
];

static RENDER_CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static OCR_CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static OCR_SAW_PNG: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Render-only: returns the page as raw PNG bytes and nothing else.
unsafe extern "C" fn fake_render(
    path: markdownify_core::ffi::MdStr,
    page: i32,
    _ctx: *mut std::ffi::c_void,
    out_png: *mut markdownify_core::ffi::MdBytes,
    _out_error: *mut markdownify_core::ffi::MdStr,
) -> i32 {
    assert!(!path.ptr.is_null());
    assert!(page >= 0);
    RENDER_CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    *out_png = host_bytes(TINY_PNG);
    0
}

/// The core's normal OCR entry: it must receive the *rendered* bytes.
unsafe extern "C" fn fake_render_ocr(
    path: markdownify_core::ffi::MdStr,
    _ctx: *mut std::ffi::c_void,
    out_text: *mut markdownify_core::ffi::MdStr,
    _out_error: *mut markdownify_core::ffi::MdStr,
) -> i32 {
    OCR_CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let path = mdstr_string(path);
    if let Ok(bytes) = std::fs::read(&path) {
        if bytes.starts_with(b"\x89PNG") {
            OCR_SAW_PNG.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }
    *out_text = host_str("rendered page text");
    0
}

fn write_blank_pdf(path: &std::path::Path, pages: usize) {
    use lopdf::{dictionary, Document, Object, Stream};
    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let mut kids = Vec::new();
    for _ in 0..pages {
        let content_id = doc.add_object(Stream::new(dictionary! {}, b"q\nQ\n".to_vec()));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Contents" => content_id,
        });
        kids.push(Object::Reference(page_id));
    }
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => kids,
            "Count" => pages as i64,
        }),
    );
    let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog_id);
    doc.save(path).unwrap();
}

/// A host PDF engine only rasterizes: the fake renderer returns PNG
/// bytes and the core (not the host) runs OCR on them through the
/// normal OCR callback, reusing the result for a duplicate page.
#[test]
fn host_renders_and_core_ocrs_with_duplicate_page_cache() {
    let _guard = engine_lock();
    markdownify_core::engines::register_pdf_renderer(fake_render, fake_free, std::ptr::null_mut());
    markdownify_core::engines::register_ocr(fake_render_ocr, fake_free, std::ptr::null_mut());

    let pdf = std::env::temp_dir().join("markdownify-render-test.pdf");
    write_blank_pdf(&pdf, 2);

    let cancel = std::sync::atomic::AtomicBool::new(false);
    let mut sink = |_e: markdownify_core::JobEvent| {};
    let md = markdownify_core::convert_sync(&pdf, &cancel, &mut sink).unwrap();
    let _ = std::fs::remove_file(&pdf);

    // Both pages rasterized by the host...
    assert_eq!(
        RENDER_CALLS.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "md: {md}"
    );
    // ...but OCR ran once: the second page is byte-identical.
    assert_eq!(
        OCR_CALLS.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "md: {md}"
    );
    // And the OCR engine saw the renderer's PNG, not a host-side text blob.
    assert!(
        OCR_SAW_PNG.load(std::sync::atomic::Ordering::SeqCst),
        "md: {md}"
    );
    assert_eq!(md.matches("rendered page text").count(), 2, "md: {md}");

    markdownify_core::engines::clear_pdf_renderer();
    markdownify_core::engines::clear_ocr();
}

// ===========================================================================
// PPTX: CRC salvage and attachment streaming
// ===========================================================================

/// PPTX producers that write stale/zero CRC-32s in the central
/// directory (data itself intact) must still convert: the reader
/// salvages decompressed bytes on a CRC-only failure instead of failing
/// the whole file with "Invalid checksum".
#[test]
fn pptx_with_wrong_central_crc_still_converts() {
    use std::io::Write;
    let _guard = engine_lock();
    let mut buf: Vec<u8> = Vec::new();
    {
        let mut zw = zip::ZipWriter::new(std::io::Cursor::new(&mut buf));
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::DEFLATE);
        zw.start_file("ppt/slides/slide1.xml", opts).unwrap();
        zw.write_all(
            br#"<?xml version="1.0"?><p:sld xmlns:a="urn:x"><p:txBody><a:p><a:r><a:t>ChecksumSalvage</a:t></a:r></a:p></p:txBody></p:sld>"#,
        )
        .unwrap();
        zw.start_file("ppt/media/image1.png", opts).unwrap();
        zw.write_all(b"\x89PNG fake").unwrap();
        zw.finish().unwrap();
    }
    // Corrupt every central-directory CRC (data + local headers intact).
    let mut patched = 0;
    let mut i = 0;
    while i + 20 < buf.len() {
        if &buf[i..i + 4] == b"PK\x01\x02" {
            buf[i + 16..i + 20].copy_from_slice(&0xEFBE_ADDEu32.to_le_bytes());
            patched += 1;
            i += 4;
        } else {
            i += 1;
        }
    }
    assert_eq!(patched, 2);

    let path = std::env::temp_dir().join("badcrc-test.pptx");
    std::fs::write(&path, &buf).unwrap();
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let mut sink = |_e: markdownify_core::JobEvent| {};
    let result = markdownify_core::convert_sync_full(&path, &cancel, &mut sink).unwrap();
    assert!(
        result.markdown.contains("ChecksumSalvage"),
        "md: {}",
        result.markdown
    );
    assert_eq!(result.assets.len(), 1);
    assert_eq!(result.assets[0].data, b"\x89PNG fake");
}

/// Attachments stream into the document automatically during
/// conversion (no separate UI step): text attachments are pasted in,
/// image attachments OCR'd (engine permitting), other media skipped.
/// Assets are still returned for sidecar export.
#[test]
fn pptx_attachments_stream_into_document() {
    use std::io::Write;
    let _guard = engine_lock();
    let mut buf: Vec<u8> = Vec::new();
    {
        let mut zw = zip::ZipWriter::new(std::io::Cursor::new(&mut buf));
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::DEFLATE);
        zw.start_file("ppt/slides/slide1.xml", opts).unwrap();
        zw.write_all(
            br#"<?xml version="1.0"?><p:sld xmlns:a="urn:x"><p:txBody><a:p><a:r><a:t>SlideBody</a:t></a:r></a:p></p:txBody></p:sld>"#,
        )
        .unwrap();
        zw.start_file("ppt/media/notes.txt", opts).unwrap();
        zw.write_all(b"plain attachment notes").unwrap();
        zw.start_file("ppt/media/clip.mp4", opts).unwrap();
        zw.write_all(b"\x00\x00\x00\x18ftypmp42fake").unwrap();
        zw.finish().unwrap();
    }
    let path = std::env::temp_dir().join("attach-stream-test.pptx");
    std::fs::write(&path, &buf).unwrap();
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let mut deltas = String::new();
    let mut progress: Vec<String> = Vec::new();
    let result = {
        let mut sink = |e: markdownify_core::JobEvent| match e {
            markdownify_core::JobEvent::OutputDelta { text } => deltas.push_str(&text),
            markdownify_core::JobEvent::Progress { message, .. } => progress.push(message),
            _ => {}
        };
        markdownify_core::convert_sync_full(&path, &cancel, &mut sink).unwrap()
    };
    assert!(
        result.markdown.contains("SlideBody"),
        "md:\n{}",
        result.markdown
    );
    assert!(
        result
            .markdown
            .contains("## media/notes.txt\n\nplain attachment notes"),
        "text attachment should stream in, md:\n{}",
        result.markdown
    );
    assert!(
        deltas.contains("plain attachment notes"),
        "delta stream: {deltas}"
    );
    assert!(
        progress
            .iter()
            .any(|m| m.contains("Skipping attachment media/clip.mp4")),
        "skip should be progress-logged: {progress:?}"
    );
    assert_eq!(result.assets.len(), 2, "assets still returned for sidecars");
}

// ===========================================================================
// Folder conversion
// ===========================================================================

/// Folder walking must not follow a symlink back into an ancestor
/// (which would recurse infinitely).
#[cfg(unix)]
#[test]
fn folder_walk_does_not_follow_symlink_cycles() {
    use std::os::unix::fs::symlink;
    let base = std::env::temp_dir().join(format!("mdtest-cycle-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let input = base.join("in");
    std::fs::create_dir_all(input.join("sub")).unwrap();
    std::fs::write(input.join("sub/a.csv"), "x,y\n1,2").unwrap();
    // Cycles: direct self-link and a link from a child back to the root.
    symlink(&input, input.join("self")).unwrap();
    symlink(&input, input.join("sub/loop")).unwrap();
    let output = base.join("out");
    let report = markdownify_core::convert_folder_sync(&input, &output).unwrap();
    assert_eq!(report.converted.len(), 1, "report: {:?}", report.converted);
    let _ = std::fs::remove_dir_all(&base);
}

// ===========================================================================
// Jobs, polling and the scheduler
// ===========================================================================

/// Blocking poll: wakes promptly when events land (no busy-wait
/// latency), and a quiet job's wait actually waits ~the timeout
/// instead of returning instantly empty.
#[test]
fn poll_events_wait_blocks_until_event_or_timeout() {
    let _guard = engine_lock();
    let tmp = std::env::temp_dir().join("waittest-input.csv");
    std::fs::write(&tmp, "a,b\n1,2\n").unwrap();
    let id = markdownify_core::start_conversion(&tmp);

    // Whatever the job does, the wait must return with events or a
    // terminal state well inside the timeout once work lands.
    let start = std::time::Instant::now();
    let (state, events, _out, _assets) =
        markdownify_core::poll_events_wait(id, std::time::Duration::from_secs(5))
            .expect("job exists");
    assert!(start.elapsed() < std::time::Duration::from_secs(5));
    assert!(
        !events.is_empty()
            || matches!(
                state,
                markdownify_core::JobState::Succeeded
                    | markdownify_core::JobState::Failed
                    | markdownify_core::JobState::Cancelled
            )
    );

    // Drain to terminal (non-blocking polls fine here).
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let (st, _, _, _) = markdownify_core::poll_events(id).expect("job exists");
        if matches!(
            st,
            markdownify_core::JobState::Succeeded
                | markdownify_core::JobState::Failed
                | markdownify_core::JobState::Cancelled
        ) {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "job never finished");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    // Terminal + drained: a wait must still return promptly (the
    // terminal check), not burn the whole timeout.
    let start = std::time::Instant::now();
    let (st, _, out, _) =
        markdownify_core::poll_events_wait(id, std::time::Duration::from_secs(10))
            .expect("job exists");
    assert!(matches!(st, markdownify_core::JobState::Succeeded));
    let _ = out;
    assert!(
        start.elapsed() < std::time::Duration::from_secs(2),
        "terminal wait burned {:?}",
        start.elapsed()
    );
}

/// Removing a job that is still queued (speech jobs serialize, so a
/// second one waits behind the first) must not leave a stale dispatch
/// in the scheduler queue: unwrapping the missing job while holding the
/// scheduler lock would panic. After forgetting the queued job, later
/// jobs must still run normally.
#[test]
fn forget_queued_job_does_not_wedge_scheduler() {
    use markdownify_core::JobState;
    let _guard = engine_lock();

    let wav = std::env::temp_dir().join(format!("md-forget-queued-{}.wav", std::process::id()));
    // Minimal 16-bit mono PCM WAV header + a second of silence.
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36u32 + 32_000).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes()); // PCM
    bytes.extend_from_slice(&1u16.to_le_bytes()); // mono
    bytes.extend_from_slice(&16_000u32.to_le_bytes()); // rate
    bytes.extend_from_slice(&32_000u32.to_le_bytes()); // byte rate
    bytes.extend_from_slice(&2u16.to_le_bytes()); // block align
    bytes.extend_from_slice(&16u16.to_le_bytes()); // bits
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&32_000u32.to_le_bytes());
    bytes.extend(std::iter::repeat_n(0u8, 32_000));
    std::fs::write(&wav, &bytes).unwrap();

    // Speech converts one at a time: the second job stays queued.
    let running = markdownify_core::start_conversion(&wav);
    let queued = markdownify_core::start_conversion(&wav);
    markdownify_core::cancel_conversion(queued);
    assert!(markdownify_core::forget_conversion(queued));

    // The scheduler must keep dispatching: the running job finishes
    // and a fresh text job converts (a wedged scheduler would hang).
    let fresh = markdownify_core::start_conversion(fixture("sample.csv"));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let (state, _, _, _) = markdownify_core::poll_events(fresh).expect("fresh job exists");
        if matches!(
            state,
            JobState::Succeeded | JobState::Failed | JobState::Cancelled
        ) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "scheduler should still dispatch"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    markdownify_core::cancel_conversion(running);
    markdownify_core::forget_conversion(running);
    markdownify_core::forget_conversion(fresh);
    let _ = std::fs::remove_file(&wav);
}

// --- Scheduler: at most one speech job at a time (fake host engine
// records concurrency; three jobs must serialize, not run in parallel).
static FAKE_ACTIVE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static FAKE_MAX: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

unsafe extern "C" fn fake_transcribe_slow(
    path: markdownify_core::ffi::MdStr,
    _ctx: *mut std::ffi::c_void,
    seg: markdownify_core::engines::SegmentCallback,
    seg_ctx: *mut std::ffi::c_void,
    out_text: *mut markdownify_core::ffi::MdStr,
    out_error: *mut markdownify_core::ffi::MdStr,
) -> i32 {
    use std::sync::atomic::Ordering;
    let path_str = mdstr_string(path);
    if !path_str.contains("streamtest") {
        *out_error = host_str("Cannot decode fake file");
        return 5;
    }
    let now = FAKE_ACTIVE.fetch_add(1, Ordering::SeqCst) + 1;
    FAKE_MAX.fetch_max(now, Ordering::SeqCst);
    std::thread::sleep(std::time::Duration::from_millis(200));
    unsafe { seg(seg_ctx, mdstr("word"), 1) };
    FAKE_ACTIVE.fetch_sub(1, Ordering::SeqCst);
    *out_text = host_str("word");
    0
}

#[test]
fn speech_jobs_are_limited_to_one_at_a_time() {
    let _guard = engine_lock();
    markdownify_core::engines::register_transcriber(
        fake_transcribe_slow,
        fake_free,
        std::ptr::null_mut(),
    );
    FAKE_ACTIVE.store(0, std::sync::atomic::Ordering::SeqCst);
    FAKE_MAX.store(0, std::sync::atomic::Ordering::SeqCst);

    let start = std::time::Instant::now();
    let mut ids = Vec::new();
    for i in 0..3 {
        let tmp = std::env::temp_dir().join(format!("streamtest-sched{i}.mp3"));
        std::fs::write(&tmp, b"x").unwrap();
        ids.push(markdownify_core::start_conversion(&tmp));
    }
    // All three must eventually succeed (serialized through the queue).
    let deadline = start + std::time::Duration::from_secs(15);
    let mut done = std::collections::HashSet::new();
    while done.len() < ids.len() && std::time::Instant::now() < deadline {
        for id in &ids {
            if done.contains(id) {
                continue;
            }
            if let Some((state, _, _, _)) = markdownify_core::poll_events(*id) {
                if matches!(
                    state,
                    markdownify_core::JobState::Succeeded
                        | markdownify_core::JobState::Failed
                        | markdownify_core::JobState::Cancelled
                ) {
                    assert_eq!(
                        state,
                        markdownify_core::JobState::Succeeded,
                        "job {id} state {state:?}"
                    );
                    done.insert(*id);
                }
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(done.len(), 3, "all speech jobs should complete");
    let max_seen = FAKE_MAX.load(std::sync::atomic::Ordering::SeqCst);
    assert!(
        max_seen <= 1,
        "speech jobs must not overlap, saw {max_seen} concurrent"
    );
    // Serialized: 3 x 200ms sleeps cannot overlap (>= ~500ms elapsed).
    assert!(
        start.elapsed() >= std::time::Duration::from_millis(450),
        "jobs overlapped: {:?}",
        start.elapsed()
    );
    markdownify_core::engines::clear_transcriber();
}

// --- Size-aware scheduling: small images parallelize, big ones serialize.
static OCR_ACTIVE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static OCR_MAX: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

unsafe extern "C" fn fake_ocr(
    path: markdownify_core::ffi::MdStr,
    _ctx: *mut std::ffi::c_void,
    out_text: *mut markdownify_core::ffi::MdStr,
    out_error: *mut markdownify_core::ffi::MdStr,
) -> i32 {
    use std::sync::atomic::Ordering;
    let path_str = mdstr_string(path);
    if !(path_str.contains("ocr-small-") || path_str.contains("ocr-big-")) {
        *out_error = host_str("Cannot decode fake file");
        return 5;
    }
    let now = OCR_ACTIVE.fetch_add(1, Ordering::SeqCst) + 1;
    OCR_MAX.fetch_max(now, Ordering::SeqCst);
    std::thread::sleep(std::time::Duration::from_millis(200));
    OCR_ACTIVE.fetch_sub(1, Ordering::SeqCst);
    *out_text = host_str("ocr text");
    0
}

fn wait_all_succeed(ids: &[u64], timeout: std::time::Duration) {
    let deadline = std::time::Instant::now() + timeout;
    let mut done = std::collections::HashSet::new();
    while done.len() < ids.len() && std::time::Instant::now() < deadline {
        for id in ids {
            if done.contains(id) {
                continue;
            }
            if let Some((state, _, _, _)) = markdownify_core::poll_events(*id) {
                if matches!(
                    state,
                    markdownify_core::JobState::Succeeded
                        | markdownify_core::JobState::Failed
                        | markdownify_core::JobState::Cancelled
                ) {
                    assert_eq!(
                        state,
                        markdownify_core::JobState::Succeeded,
                        "job {id} state {state:?}"
                    );
                    done.insert(*id);
                }
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
    assert_eq!(done.len(), ids.len(), "all jobs should complete");
}

#[test]
fn ocr_concurrency_scales_with_file_size() {
    let _guard = engine_lock();
    markdownify_core::engines::register_ocr(fake_ocr, fake_free, std::ptr::null_mut());

    // Header-valid tiny PNGs (the dimension/magic guard in ocr_image
    // runs before the fake host engine; scheduling keys on file size).
    let png_with_dims = |w: u32, h: u32, total: usize| -> Vec<u8> {
        let mut v = b"\x89PNG\r\n\x1a\n".to_vec();
        v.extend_from_slice(&13u32.to_be_bytes());
        v.extend_from_slice(b"IHDR");
        v.extend_from_slice(&w.to_be_bytes());
        v.extend_from_slice(&h.to_be_bytes());
        v.extend_from_slice(&[8, 2, 0, 0, 0]);
        v.extend_from_slice(&[0u8; 4]); // CRC (unused by guard/host)
        v.resize(total.max(v.len()), 0);
        v
    };

    // Small images: free to run in parallel.
    OCR_ACTIVE.store(0, std::sync::atomic::Ordering::SeqCst);
    OCR_MAX.store(0, std::sync::atomic::Ordering::SeqCst);
    let mut small_ids = Vec::new();
    for i in 0..3 {
        let p = std::env::temp_dir().join(format!("ocr-small-{i}.png"));
        std::fs::write(&p, png_with_dims(64, 64, 64)).unwrap();
        small_ids.push(markdownify_core::start_conversion(&p));
    }
    let t0 = std::time::Instant::now();
    wait_all_succeed(&small_ids, std::time::Duration::from_secs(10));
    let small_elapsed = t0.elapsed();
    let small_max = OCR_MAX.load(std::sync::atomic::Ordering::SeqCst);
    assert!(
        small_max >= 2,
        "small images should overlap, saw max {small_max}"
    );
    assert!(
        small_elapsed < std::time::Duration::from_millis(550),
        "small batch should parallelize, took {small_elapsed:?}"
    );

    // Big images (>=2MB): serialize to one at a time.
    OCR_ACTIVE.store(0, std::sync::atomic::Ordering::SeqCst);
    OCR_MAX.store(0, std::sync::atomic::Ordering::SeqCst);
    let mut big_ids = Vec::new();
    for i in 0..3 {
        let p = std::env::temp_dir().join(format!("ocr-big-{i}.png"));
        std::fs::write(&p, png_with_dims(64, 64, 2_500_000)).unwrap();
        big_ids.push(markdownify_core::start_conversion(&p));
    }
    let t1 = std::time::Instant::now();
    wait_all_succeed(&big_ids, std::time::Duration::from_secs(15));
    let big_max = OCR_MAX.load(std::sync::atomic::Ordering::SeqCst);
    assert!(big_max <= 1, "big images must serialize, saw max {big_max}");
    assert!(
        t1.elapsed() >= std::time::Duration::from_millis(450),
        "big batch should serialize, took {:?}",
        t1.elapsed()
    );
    markdownify_core::engines::clear_ocr();
}

// ===========================================================================
// Host engine streaming
// ===========================================================================

unsafe extern "C" fn fake_transcribe(
    path: markdownify_core::ffi::MdStr,
    _ctx: *mut std::ffi::c_void,
    seg: markdownify_core::engines::SegmentCallback,
    seg_ctx: *mut std::ffi::c_void,
    out_text: *mut markdownify_core::ffi::MdStr,
    out_error: *mut markdownify_core::ffi::MdStr,
) -> i32 {
    let path_str = mdstr_string(path);
    if !path_str.contains("streamtest") {
        *out_error = host_str("Cannot decode fake file");
        return 5;
    }
    for word in ["Hello", "streamed", "world"] {
        unsafe { seg(seg_ctx, mdstr(word), 1) };
    }
    *out_text = host_str("Hello streamed world");
    0
}

#[test]
fn host_transcriber_streams_deltas_before_completion() {
    let _guard = engine_lock();
    markdownify_core::engines::register_transcriber(
        fake_transcribe,
        fake_free,
        std::ptr::null_mut(),
    );
    let tmp = std::env::temp_dir().join("streamtest-input.mp3");
    std::fs::write(&tmp, b"not really audio").unwrap();

    let id = markdownify_core::start_conversion(&tmp);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut deltas: Vec<String> = Vec::new();
    let mut saw_delta_before_completed = false;
    let mut completed = false;
    while std::time::Instant::now() < deadline {
        let (state, events, output, _assets) =
            markdownify_core::poll_events(id).expect("job exists");
        for e in &events {
            match e {
                markdownify_core::JobEvent::OutputDelta { text } => {
                    if !completed {
                        saw_delta_before_completed = true;
                    }
                    deltas.push(text.trim().to_string());
                }
                markdownify_core::JobEvent::Completed => completed = true,
                _ => {}
            }
        }
        if matches!(
            state,
            markdownify_core::JobState::Succeeded
                | markdownify_core::JobState::Failed
                | markdownify_core::JobState::Cancelled
        ) {
            assert_eq!(state, markdownify_core::JobState::Succeeded);
            assert_eq!(output.as_deref(), Some("Hello streamed world"));
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(
        saw_delta_before_completed,
        "expected OutputDelta events before completion, got deltas={deltas:?} completed={completed}"
    );
    assert_eq!(deltas, vec!["Hello", "streamed", "world"]);
    markdownify_core::engines::clear_transcriber();
    let _ = std::fs::remove_file(&tmp);
}

unsafe extern "C" fn fake_transcribe_many(
    path: markdownify_core::ffi::MdStr,
    _ctx: *mut std::ffi::c_void,
    seg: markdownify_core::engines::SegmentCallback,
    seg_ctx: *mut std::ffi::c_void,
    out_text: *mut markdownify_core::ffi::MdStr,
    out_error: *mut markdownify_core::ffi::MdStr,
) -> i32 {
    let path_str = mdstr_string(path);
    if !path_str.contains("eventcaptest") {
        *out_error = host_str("Cannot decode fake file");
        return 5;
    }
    for i in 0..3000 {
        let text = format!("seg{i}");
        unsafe { seg(seg_ctx, mdstr(&text), 1) };
    }
    *out_text = host_str("many segments");
    0
}

/// The retained event queue is capped, but the cap must never lose
/// streamed text: merged deltas still concatenate to every segment.
#[test]
fn event_queue_caps_without_losing_stream_text() {
    let _guard = engine_lock();
    markdownify_core::engines::register_transcriber(
        fake_transcribe_many,
        fake_free,
        std::ptr::null_mut(),
    );
    let tmp = std::env::temp_dir().join("eventcaptest-input.mp3");
    std::fs::write(&tmp, b"x").unwrap();
    let id = markdownify_core::start_conversion(&tmp);

    let expected: String = (0..3000).map(|i| format!("seg{i}\n")).collect();
    let mut streamed = String::new();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let (state, events, _out, _assets) = markdownify_core::poll_events(id).expect("job exists");
        for e in events {
            if let markdownify_core::JobEvent::OutputDelta { text } = e {
                streamed.push_str(&text);
            }
        }
        if matches!(
            state,
            markdownify_core::JobState::Succeeded
                | markdownify_core::JobState::Failed
                | markdownify_core::JobState::Cancelled
        ) {
            assert_eq!(state, markdownify_core::JobState::Succeeded);
            break;
        }
        assert!(std::time::Instant::now() < deadline, "job never finished");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(streamed, expected, "stream text must survive the event cap");
    markdownify_core::forget_conversion(id);
    markdownify_core::engines::clear_transcriber();
    let _ = std::fs::remove_file(&tmp);
}

// ===========================================================================
// Webarchive and extensionless routing
// ===========================================================================

/// Webarchive via the Rust plist+HTML fallback, the `<b>` vs `<body>`
/// regex boundary, and extensionless routing by magic bytes (a PDF
/// with no filename extension converts as a PDF).
#[test]
fn webarchive_body_bold_and_extensionless_routing() {
    let _guard = engine_lock();
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let mut sink = |_e: markdownify_core::JobEvent| {};

    // <b> must not match <body>.
    let md = markdownify_core::convert::html_to_markdown(
        "<html><body><h1>Title</h1><p>Hello <b>bold</b> world.</p></body></html>",
    );
    assert!(md.starts_with("# Title"), "md: {md}");
    assert!(md.contains("Hello **bold** world."), "md: {md}");
    assert!(!md.starts_with("**"), "bold must not swallow <body>: {md}");

    // Safari .webarchive: plist with WebMainResource/WebData. Force the
    // Rust rich-text path: it is the fallback when the native reader
    // declines, and the only path off Apple platforms.
    markdownify_core::set_parser_engine("richtext", "rust");
    let wa = std::env::temp_dir().join("markdownify-test.webarchive");
    {
        use std::io::Write;
        // Build a minimal binary-plist webarchive via the plist crate
        // in dict form through XML plist (same parser path).
        let xml = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\"><dict><key>WebMainResource</key><dict><key>MIMEType</key><string>text/html</string><key>WebData</key><data>{}</data></dict></dict></plist>",
            {
                use base64::Engine;
                base64::engine::general_purpose::STANDARD.encode(
                    b"<html><body><h1>Archived</h1><p>Hello <b>webarchive</b></p></body></html>",
                )
            }
        );
        std::fs::File::create(&wa)
            .unwrap()
            .write_all(xml.as_bytes())
            .unwrap();
    }
    let md = markdownify_core::convert_sync(&wa, &cancel, &mut sink).unwrap();
    assert!(
        md.contains("# Archived") && md.contains("**webarchive**"),
        "md: {md}"
    );
    markdownify_core::set_parser_engine("richtext", "native");

    // Extensionless PDF (copied fixture, no extension): magic routing.
    let noext = std::env::temp_dir().join("markdownify-noext-pdf");
    std::fs::copy(fixture("typst-cmap.pdf"), &noext).unwrap();
    let md = markdownify_core::convert_sync(&noext, &cancel, &mut sink).unwrap();
    let expected_start =
        markdownify_core::convert_sync(&fixture("typst-cmap.pdf"), &cancel, &mut sink).unwrap();
    assert_eq!(md.trim(), expected_start.trim());
}

// ===========================================================================
// Fallbacks
// ===========================================================================

#[test]
fn unknown_extension_text_fallback_and_binary_header() {
    let _guard = engine_lock();
    // Text content under an unknown extension reads as text.
    let text_path = std::env::temp_dir().join("markdownify-fallback.conf");
    std::fs::write(&text_path, "key = value\n# a config-ish text file\n").unwrap();
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let mut sink = |_e: markdownify_core::JobEvent| {};
    let md = markdownify_core::convert_sync(&text_path, &cancel, &mut sink)
        .expect("unknown-extension text file should read as text");
    assert!(md.contains("key = value"), "md: {md:?}");

    // Binary content gets a header dump, not an error.
    let bin_path = std::env::temp_dir().join("markdownify-fallback.xyz");
    let mut bin = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    bin.extend(std::iter::repeat_n(0u8, 64));
    std::fs::write(&bin_path, &bin).unwrap();
    let md = markdownify_core::convert_sync(&bin_path, &cancel, &mut sink)
        .expect("binary file should produce a header preview, not an error");
    assert!(md.contains("Binary file"), "md: {md:?}");
    assert!(
        md.contains("89 50 4e 47"),
        "hex header expected, md: {md:?}"
    );
}

// ===========================================================================
// Images and OCR guards
// ===========================================================================

/// Absurd-dimension images are rejected before Vision instead of
/// hanging/OOMing the OCR request (which wedged later drops).
#[cfg(any(target_os = "macos", target_os = "ios"))]
#[test]
fn ocr_rejects_absurd_dimensions() {
    let _guard = engine_lock();
    fn chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut out = (data.len() as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        // CRC not validated by the dimension guard; zeroes are fine here.
        out.extend_from_slice(&[0u8; 4]);
        out
    }
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&20000u32.to_be_bytes());
    ihdr.extend_from_slice(&20000u32.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    png.extend(chunk(b"IHDR", &ihdr));
    png.extend(chunk(b"IEND", b""));
    let path = std::env::temp_dir().join("markdownify-huge.png");
    std::fs::write(&path, &png).unwrap();
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let mut sink = |_e: markdownify_core::JobEvent| {};
    let err = markdownify_core::convert_sync(&path, &cancel, &mut sink).unwrap_err();
    assert!(err.contains("too large"), "err: {err}");
}

// ===========================================================================
// Reflow
// ===========================================================================

#[test]
fn reflow_leaves_transcripts_alone() {
    use markdownify_core::convert::reflow::reflow_markdown;

    // Speech-to-text output: blank line between every utterance.
    // Reflow must NOT collapse this into one paragraph.
    let raw = "How you?\n\nWho's coming in the morning?\n\nHi, everyone, just a minute and I'll just fix this last slide for our guest presenter and then we'll start.\n\nWhen it comes, we'll do it.\n\nYep.\n\nOkay, good morning, everyone.\n\nLet me just fix these lights.\n\nOkay, that's great.\n";
    let out = reflow_markdown(raw);
    // Every utterance boundary preserved.
    assert!(out.contains("How you?\n\nWho's coming"), "got: {out}");
    assert!(out.contains("Yep.\n\nOkay, good morning"), "got: {out}");
    assert!(
        out.contains("just fix these lights.\n\nOkay, that's great."),
        "got: {out}"
    );
    // And it is left essentially unchanged.
    assert_eq!(out.trim(), raw.trim());

    // Utterances on consecutive lines (no blank separators): still
    // must not collapse into one paragraph.
    let raw = "How you?\nWho's coming in the morning?\nHi, everyone, just a minute and I'll just fix this last slide for our guest presenter and then we'll start.\nYep.\nOkay, good morning, everyone.\n";
    let out = reflow_markdown(raw);
    assert!(out.contains("How you?\n"), "got: {out}");
    assert!(out.contains("Yep.\n"), "got: {out}");
    assert!(out.contains("morning?\nHi, everyone"), "got: {out}");
}

#[test]
fn reflow_merges_shredded_reference_fragments() {
    use markdownify_core::convert::reflow::reflow_markdown;
    let raw = "M\n\n2022,\n\n‘Defining organizational\n\nAI governance’,\n\nAI and\n\nEthics, vol.\n\n2, pp.\n\n603–609, https://doi.org/10.1007/s43681-022-00143-x\n\n\nNIST\n\n(2023).\n\nAI risk management framework.\n\nArtificial\n\nIntelligence\n\nRisk\n\nManagement\n\nFramework\n\n(AI\n\nRMF\n\n1.0) .\n\nhttps://nvlpubs.nist.gov/nistpubs/ai/NIST.AI.100-1.pdf\n\n\nPapagiannidis,\n\nE,\n\nEnholm,\n\nIM,\n\nDremel,\n\nC,\n\nMikalef,\n\nP\n\n&\n\nKrogstie,\n\nJ\n\n2022,\n\n‘Toward\n\nAI governance:\n\nIdentifying best practices and potential barriers and outcomes’,\n\nInformation\n\nSystems\n\nFrontiers, vol.\n\n25, no.\n\n1.\n\nhttps://doi.org/10.1007/s10796-022-10251-y\n";
    let out = reflow_markdown(raw);
    // Entry 1 fragments merged into (mostly) one paragraph incl. DOI.
    assert!(
        out.contains("Ethics, vol. 2, pp. 603–609, https://doi.org/10.1007/s43681-022-00143-x"),
        "got:\n{out}"
    );
    // NIST entry: acronym+(year) merged with title and URL.
    assert!(out.contains("NIST (2023)."), "got:\n{out}");
    assert!(
        out.contains("framework. Artificial Intelligence Risk Management Framework (AI RMF 1.0)"),
        "got:\n{out}"
    );
    // Author list merged, not split per author; DOI joins its entry.
    assert!(
        out.contains("Papagiannidis, E, Enholm, IM, Dremel, C, Mikalef, P & Krogstie, J 2022,"),
        "got:\n{out}"
    );
    assert!(
        out.contains("Frontiers, vol. 25, no. 1. https://doi.org/10.1007/s10796-022-10251-y"),
        "got:\n{out}"
    );
    // Entries still separated from each other.
    assert!(out.contains("s43681-022-00143-x\n\nNIST"), "got:\n{out}");
}
