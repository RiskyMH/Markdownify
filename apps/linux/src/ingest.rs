use gtk::glib;
use gtk::prelude::*;
use libadwaita as adw;
use std::cell::RefCell;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use crate::lifecycle::*;
use crate::preview::*;
use crate::state::*;

// ---------------------------------------------------------------- Temp / drop ingest

pub(crate) fn sniff_ext(data: &[u8], suggested: &str) -> String {
    let starts = |p: &[u8]| data.starts_with(p);
    let ext = if starts(&[0x89, 0x50, 0x4e, 0x47]) {
        "png"
    } else if starts(&[0xff, 0xd8, 0xff]) {
        "jpg"
    } else if starts(&[0x47, 0x49, 0x46, 0x38]) {
        "gif"
    } else if data.len() >= 12 && &data[8..12] == b"WEBP" {
        "webp"
    } else if starts(&[0x49, 0x49, 0x2a, 0x00]) || starts(&[0x4d, 0x4d, 0x00, 0x2a]) {
        "tiff"
    } else if suggested.is_empty() {
        "data"
    } else {
        suggested
    };
    let image_exts = [
        "png", "jpg", "jpeg", "gif", "webp", "tiff", "tif", "heic", "heif", "avif", "bmp",
    ];
    if image_exts.contains(&ext.to_ascii_lowercase().as_str()) && data.first() == Some(&b'<') {
        "html".to_string()
    } else {
        ext.to_string()
    }
}

pub(crate) fn temp_drop_path(ext: &str, suggested_name: Option<&str>) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir()
            .join("MarkdownifyDrops")
            .join(format!("{}-{}", std::process::id(), n));
    let _ = std::fs::create_dir_all(&dir);
    let base = suggested_name
        .map(|s| {
            let clean = s.rsplit('/').next().unwrap_or(s).trim().to_string();
            let stem = clean
                .rsplit_once('.')
                .map(|(a, _)| a.to_string())
                .unwrap_or(clean);
            if stem.is_empty() {
                "dropped".to_string()
            } else {
                stem
            }
        })
        .unwrap_or_else(|| "dropped".to_string());
    dir.join(format!("{}.{}", base, ext))
}

/// Write `data` to a fresh temp drop path. Returns None when the write
/// fails: callers surface that instead of starting a job on a missing or
/// partial file.
pub(crate) fn write_temp_drop(
    data: &[u8],
    suggested_ext: &str,
    suggested_name: Option<&str>,
) -> Option<PathBuf> {
    let ext = sniff_ext(data, suggested_ext);
    let path = temp_drop_path(&ext, suggested_name);
    match std::fs::write(&path, data) {
        Ok(()) => Some(path),
        Err(_) => {
            // temp_drop_path already created the per-drop directory;
            // remove it so a failed write does not leak one per attempt.
            if let Some(dir) = path.parent() {
                let _ = std::fs::remove_dir(dir);
            }
            None
        }
    }
}

/// Hard cap for an in-memory http:// download. The whole body is buffered
/// before it becomes a temp file/job, so refuse anything larger instead of
/// growing without bound.
const MAX_DOWNLOAD_BYTES: usize = 64 * 1024 * 1024;

pub(crate) fn download_http(url: &str) -> Result<(Vec<u8>, String), String> {
    // Minimal http:// GET (no TLS, no redirects) via TcpStream.
    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| "only http:// is supported (no TLS client in this build)".to_string())?;
    let (hostport, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) => (
            h,
            p.parse::<u16>()
                .map_err(|_| format!("invalid port in URL: {p}"))?,
        ),
        None => (hostport, 80),
    };
    let mut stream =
        std::net::TcpStream::connect((host, port)).map_err(|e| format!("network error: {e}"))?;
    stream
        .set_read_timeout(Some(Duration::from_secs(15)))
        .map_err(|e| format!("network error: {e}"))?;
    let req = format!(
        "GET {} HTTP/1.0\r\nHost: {}\r\nUser-Agent: Markdownify\r\n\r\n",
        path, host
    );
    stream
        .write_all(req.as_bytes())
        .map_err(|e| format!("network error: {e}"))?;
    // Read with a hard cap so a huge or endless response cannot exhaust
    // memory; one byte over the limit fails the whole download.
    let mut raw = Vec::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = stream
            .read(&mut buf)
            .map_err(|e| format!("network error: {e}"))?;
        if n == 0 {
            break;
        }
        if raw.len() + n > MAX_DOWNLOAD_BYTES {
            return Err(format!(
                "download exceeds the {} MB limit",
                MAX_DOWNLOAD_BYTES / (1024 * 1024)
            ));
        }
        raw.extend_from_slice(&buf[..n]);
    }
    // Check the status line: a 4xx/5xx body is an error page, not the file.
    let status_line = raw
        .split(|&b| b == b'\n')
        .next()
        .map(|l| String::from_utf8_lossy(l).trim().to_string())
        .unwrap_or_default();
    let ok = status_line
        .split_whitespace()
        .nth(1)
        .map(|code| code.starts_with('2'))
        .unwrap_or(false);
    if !ok {
        let shown = if status_line.is_empty() {
            "no status line"
        } else {
            status_line.as_str()
        };
        return Err(format!("server returned {shown}"));
    }
    // The body follows the header block. Without the terminator the whole
    // response (status line included) would be misread as content.
    let Some(body_start) = raw.windows(4).position(|w| w == b"\r\n\r\n").map(|i| i + 4) else {
        return Err("malformed HTTP response: missing header terminator".to_string());
    };
    let body = raw[body_start..].to_vec();
    let ext_from_url = path
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .filter(|e| !e.is_empty() && e.len() <= 5 && e.chars().all(|c| c.is_ascii_alphanumeric()));
    let ext = ext_from_url.unwrap_or_else(|| {
        if body.first() == Some(&b'<') {
            "html".into()
        } else {
            "txt".into()
        }
    });
    Ok((body, ext))
}

pub(crate) fn download_and_handle(ui: Rc<UiRefs>, state: Rc<RefCell<State>>, url: String) {
    if url.starts_with("https://") {
        let note = format!(
            "Could not download {}: https needs a TLS client (not available in this build).",
            url
        );
        match write_temp_drop(note.as_bytes(), "txt", None) {
            Some(path) => {
                start_file_job(&ui, &state, path, true, true);
            }
            None => ui.toast("Could not prepare the download error note."),
        }
        return;
    }
    if !url.starts_with("http://") {
        return;
    }
    // Download on a thread, hand the temp path (or a failure message) back
    // over a futures channel consumed by spawn_local.
    let (tx, mut rx) = futures_channel::mpsc::unbounded::<Result<PathBuf, String>>();
    std::thread::spawn(move || {
        let message = match download_http(&url) {
            Ok((body, ext)) => match write_temp_drop(&body, &ext, None) {
                Some(path) => Ok(path),
                None => Err("Could not save the downloaded file.".to_string()),
            },
            Err(reason) => {
                let note = format!("Could not download {}: {}", url, reason);
                match write_temp_drop(note.as_bytes(), "txt", None) {
                    Some(path) => Ok(path),
                    None => Err(note),
                }
            }
        };
        let _ = tx.unbounded_send(message);
    });
    glib::MainContext::default().spawn_local(async move {
        use futures_util::StreamExt;
        match rx.next().await {
            Some(Ok(path)) => {
                start_file_job(&ui, &state, path, true, true);
            }
            Some(Err(message)) => ui.toast(&message),
            None => {}
        }
    });
}

pub(crate) fn handle_string_ingest(ui: &Rc<UiRefs>, state: &Rc<RefCell<State>>, text: &str) {
    // file:// uri-list? Collect every added job first, then select and open
    // them together: starting each URI with select=true would leave only the
    // last file selected when a drop/paste carries several files.
    let mut handled_files = false;
    let mut new_indices: Vec<usize> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with("file://") {
            let f = gtk::gio::File::for_uri(line);
            if let Some(path) = f.path() {
                handled_files = true;
                if path.is_dir() {
                    new_indices.push(start_folder_job(ui, state, path));
                } else {
                    new_indices.push(start_file_job(ui, state, path, false, false));
                }
            }
        }
    }
    if handled_files {
        if !new_indices.is_empty() {
            select_indices(ui, &new_indices);
            let _ = try_push_detail(ui, state);
        }
        return;
    }
    let trimmed = text.trim();
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        download_and_handle(ui.clone(), state.clone(), trimmed.to_string());
    } else if !trimmed.is_empty() {
        match write_temp_drop(text.as_bytes(), "txt", None) {
            Some(path) => {
                start_file_job(ui, state, path, true, true);
            }
            None => ui.toast("Could not write the pasted text to a temp file."),
        }
    }
}

pub(crate) fn handle_texture(
    ui: &Rc<UiRefs>,
    state: &Rc<RefCell<State>>,
    texture: &gtk::gdk::Texture,
) {
    let path = temp_drop_path("png", None);
    if texture.save_to_png(&path).is_ok() {
        start_file_job(ui, state, path, true, true);
        return;
    }
    // The write failed: drop the per-drop directory and tell the user
    // instead of leaving a silent no-op with a leaked temp path.
    let _ = std::fs::remove_file(&path);
    if let Some(dir) = path.parent() {
        let _ = std::fs::remove_dir(dir);
    }
    ui.toast("Could not save the pasted image.");
}

// ---------------------------------------------------------------- Save / export

pub(crate) fn save_for_targets(
    window: &gtk::Window,
    ui: &UiRefs,
    state: &Rc<RefCell<State>>,
    detail: Vec<usize>,
) {
    if detail.len() > 1 {
        // Markdown only. Folder children keep their relative path
        // (display_name is the rel path); top-level files flatten to
        // <stem>.md at the export root.
        let picked: Vec<(PathBuf, String)> = {
            let st = state.borrow();
            detail
                .iter()
                .filter_map(|&i| st.jobs.get(i))
                .map(|j| {
                    let rel_md = Path::new(&j.display_name()).with_extension("md");
                    (rel_md, j.output.clone())
                })
                .collect()
        };
        let toast = ui.toast_overlay.clone();
        let dialog = gtk::FileDialog::new();
        dialog.set_title("Export Markdown to Folder");
        dialog.select_folder(
            Some(window),
            None::<&gtk::gio::Cancellable>,
            move |result| {
                let Ok(folder) = result else { return };
                let Some(folder_path) = folder.path() else {
                    return;
                };
                // Try every file, then report once: the dialog is already
                // gone, so reopening it is not an option, but silently
                // dropping failed writes is not either.
                let mut failed: Vec<String> = Vec::new();
                for (rel_md, text) in picked {
                    let dest = folder_path.join(&rel_md);
                    if let Some(parent) = dest.parent() {
                        if let Err(e) = std::fs::create_dir_all(parent) {
                            failed.push(format!("{}: {}", dest.display(), e));
                            continue;
                        }
                    }
                    if let Err(e) = std::fs::write(&dest, &text) {
                        failed.push(format!("{}: {}", dest.display(), e));
                    }
                }
                if let Some(first) = failed.first() {
                    toast.add_toast(adw::Toast::new(&format!(
                        "Export failed for {} file(s): {}",
                        failed.len(),
                        first
                    )));
                }
            },
        );
        return;
    }
    let Some(&idx) = detail.first() else { return };
    let selected = {
        let st = state.borrow();
        st.jobs.get(idx).map(|j| {
            let stem = Path::new(&j.display_name())
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("output")
                .to_string();
            (format!("{stem}.md"), j.output.clone())
        })
    };
    let Some((filename, text)) = selected else {
        return;
    };
    let toast = ui.toast_overlay.clone();
    let dialog = gtk::FileDialog::new();
    dialog.set_title("Save Markdown");
    dialog.set_initial_name(Some(&filename));
    dialog.save(
        Some(window),
        None::<&gtk::gio::Cancellable>,
        move |result| {
            let Ok(file) = result else { return };
            let Some(path) = file.path() else { return };
            // The save dialog closes before the write happens; a toast is
            // the only truthful feedback left on failure.
            if let Err(e) = std::fs::write(&path, &text) {
                toast.add_toast(adw::Toast::new(&format!(
                    "Could not save {}: {}",
                    path.display(),
                    e
                )));
            }
        },
    );
}
