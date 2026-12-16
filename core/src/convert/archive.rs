//! Archives (.zip/.tar/.tar.gz/.tgz/.gz/.zst/.7z) → one Markdown
//! document: each supported entry becomes a `## path` section
//! (converted with its own converter), unsupported entries are
//! listed, embedded media from inner documents becomes assets.
//!
//! Oversized archives (over the uncompressed-size cap) degrade to a
//! contents listing instead of failing: entry headers (name+size)
//! are collected first without decompressing bodies we won't use,
//! so a multi-GB zip costs a header scan, not a full extraction
//! into RAM.

use std::io::Read;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use super::{is_supported, ConversionResult};

const MAX_TOTAL_BYTES: usize = 200 * 1024 * 1024;
const MAX_ENTRIES: usize = 500;
/// Archives inside archives inside… each level holds its own entries,
/// so both depth and the cumulative held bytes need a ceiling.
const MAX_NESTING_DEPTH: usize = 4;

thread_local! {
    static NESTING: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static BUDGET: std::cell::Cell<u64> = const { std::cell::Cell::new(MAX_TOTAL_BYTES as u64) };
}

/// Per-conversion-level budget accounting. Entry bytes held by an
/// outer archive stay charged while an inner archive converts, and are
/// returned when this level unwinds (including on error/panic).
struct NestGuard {
    top: bool,
    spent: u64,
}

impl NestGuard {
    fn enter() -> Result<Self, String> {
        let depth = NESTING.with(|d| {
            let v = d.get() + 1;
            d.set(v);
            v
        });
        if depth > MAX_NESTING_DEPTH {
            NESTING.with(|d| d.set(d.get().saturating_sub(1)));
            return Err(format!(
                "Archive nesting is deeper than {MAX_NESTING_DEPTH} levels"
            ));
        }
        let top = depth == 1;
        if top {
            BUDGET.with(|b| b.set(MAX_TOTAL_BYTES as u64));
        }
        Ok(Self { top, spent: 0 })
    }

    fn remaining(&self) -> u64 {
        BUDGET.with(|b| b.get()).min(MAX_TOTAL_BYTES as u64)
    }

    fn charge(&mut self, bytes: u64) {
        self.spent = self.spent.saturating_add(bytes);
        BUDGET.with(|b| b.set(b.get().saturating_sub(bytes)));
    }
}

impl Drop for NestGuard {
    fn drop(&mut self) {
        NESTING.with(|d| d.set(d.get().saturating_sub(1)));
        if self.top {
            BUDGET.with(|b| b.set(MAX_TOTAL_BYTES as u64));
        } else {
            BUDGET.with(|b| b.set(b.get().saturating_add(self.spent)));
        }
    }
}

struct Entry {
    name: String,
    /// Uncompressed size from the archive header.
    size: u64,
    /// Body bytes, present only while the running total stays
    /// under MAX_TOTAL_BYTES (bodies beyond the cap are never read).
    data: Option<Vec<u8>>,
}

/// True when `size` more bytes still fit under `cap`, with saturating
/// arithmetic so a hostile header size (e.g. u64::MAX) cannot overflow.
fn within_budget(kept: u64, size: u64, cap: u64) -> bool {
    kept.saturating_add(size) <= cap
}

/// Human-readable byte size for the contents listing.
fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{bytes} B")
    } else if v >= 100.0 {
        format!("{v:.0} {}", UNITS[u])
    } else {
        format!("{v:.1} {}", UNITS[u])
    }
}

/// Contents-listing document for archives too large to convert in
/// full: every entry name + uncompressed size, capped so the
/// listing itself stays sane on pathological entry counts.
fn contents_listing(entries: &[Entry], total_size: u64, cap: usize) -> String {
    const MAX_LISTED: usize = 5000;
    let mut out = String::from("# Archive contents\n\n");
    out.push_str(&format!(
        "{} entries · {} uncompressed — too large to convert in full ({} cap), listing only.\n\n",
        entries.len(),
        human_size(total_size),
        human_size(cap as u64),
    ));
    out.push_str("| Entry | Size |\n| --- | --- |\n");
    for entry in entries.iter().take(MAX_LISTED) {
        out.push_str(&format!(
            "| {} | {} |\n",
            entry.name.replace('|', "\\|"),
            human_size(entry.size)
        ));
    }
    if entries.len() > MAX_LISTED {
        out.push_str(&format!(
            "\n… ({} more entries omitted)\n",
            entries.len() - MAX_LISTED
        ));
    }
    out
}

pub fn convert_archive(
    path: &Path,
    cancel: &AtomicBool,
    paused: &std::sync::Mutex<bool>,
    pause_cv: &std::sync::Condvar,
    on_event: &mut (dyn FnMut(crate::JobEvent) + Send),
    asset_prefix: &str,
) -> Result<ConversionResult, String> {
    let mut nest = NestGuard::enter()?;
    let cap = nest.remaining() as usize;
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let file =
        std::fs::File::open(path).map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
    let buffered = std::io::BufReader::new(file);

    // Single-file gzip: decompress and convert the inner file by name.
    if ext == "gz" && !is_tar_gz(path) {
        let mut decoder = flate2::read::GzDecoder::new(buffered);
        let mut data = Vec::new();
        decoder
            .by_ref()
            .take(cap as u64 + 1)
            .read_to_end(&mut data)
            .map_err(|e| format!("Invalid gzip: {e}"))?;
        if data.len() > cap {
            return Err(format!(
                "Decompressed file is larger than the {} cap",
                human_size(cap as u64)
            ));
        }
        nest.charge(data.len() as u64);
        let inner_name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("file.txt")
            .to_string();
        let stem = Path::new(&inner_name)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("file")
            .to_string();
        let inner_prefix = format!("{asset_prefix}/{stem}.assets");
        return crate::convert_bytes_full_with_prefix(
            &inner_name,
            &data,
            cancel,
            paused,
            pause_cv,
            on_event,
            &inner_prefix,
        )
        .map(|mut r| {
            for a in &mut r.assets {
                a.name = format!("{stem}.assets/{}", a.name);
            }
            r
        });
    }

    // Single-file zstd: same shape as single-file gzip.
    if ext == "zst" && !is_tar_zst(path) {
        let mut decoder =
            zstd::stream::read::Decoder::new(buffered).map_err(|e| format!("Invalid zstd: {e}"))?;
        let mut data = Vec::new();
        decoder
            .by_ref()
            .take(cap as u64 + 1)
            .read_to_end(&mut data)
            .map_err(|e| format!("Invalid zstd: {e}"))?;
        if data.len() > cap {
            return Err(format!(
                "Decompressed file is larger than the {} cap",
                human_size(cap as u64)
            ));
        }
        nest.charge(data.len() as u64);
        let inner_name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("file.txt")
            .to_string();
        let stem = Path::new(&inner_name)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("file")
            .to_string();
        let inner_prefix = format!("{asset_prefix}/{stem}.assets");
        return crate::convert_bytes_full_with_prefix(
            &inner_name,
            &data,
            cancel,
            paused,
            pause_cv,
            on_event,
            &inner_prefix,
        )
        .map(|mut r| {
            for a in &mut r.assets {
                a.name = format!("{stem}.assets/{}", a.name);
            }
            r
        });
    }

    // Streamed entry collection: headers first, bodies stored only
    // under the size cap — decompression never materializes the
    // whole archive in RAM, whatever its compressed size.
    let entries: Vec<Entry> = match ext.as_str() {
        "zip" => zip_entries_file(path, cap)?,
        "tar" => tar_entries_reader(buffered, cap)?,
        "tgz" => tar_entries_reader(flate2::read::GzDecoder::new(buffered), cap)?,
        "gz" => tar_entries_reader(flate2::read::GzDecoder::new(buffered), cap)?, // .tar.gz
        "zst" => tar_entries_reader(
            zstd::stream::read::Decoder::new(buffered).map_err(|e| format!("Invalid zstd: {e}"))?,
            cap,
        )?, // .tar.zst
        "7z" => sevenz_entries(path, cap)?,
        _ => return Err(format!("Unsupported archive type: .{ext}")),
    };
    // Keep this level's retained entry bytes charged while inner
    // archives convert; NestGuard returns them when we unwind.
    nest.charge(
        entries
            .iter()
            .filter_map(|e| e.data.as_ref())
            .fold(0u64, |acc, d| acc.saturating_add(d.len() as u64)),
    );

    let total_size: u64 = entries
        .iter()
        .fold(0u64, |acc, e| acc.saturating_add(e.size));
    if total_size > cap as u64 {
        on_event(crate::JobEvent::Progress {
            percent: None,
            message: format!(
                "Archive too large to convert in full ({} uncompressed) — listing contents",
                human_size(total_size)
            ),
        });
        return Ok(ConversionResult {
            markdown: contents_listing(&entries, total_size, cap),
            assets: Vec::new(),
        });
    }

    let mut markdown = String::new();
    let mut assets: Vec<super::Asset> = Vec::new();
    for (idx, entry) in entries.iter().enumerate() {
        super::wait_if_paused(cancel, paused, pause_cv);
        super::cancelled(cancel)?;
        let data = entry.data.as_deref().unwrap_or(&[]);
        on_event(crate::JobEvent::Progress {
            percent: Some(10.0 + 80.0 * (idx as f32 / entries.len().max(1) as f32)),
            message: format!("Entry {}/{}: {}", idx + 1, entries.len(), entry.name),
        });
        markdown.push_str(&format!("## {}\n\n", entry.name));
        let entry_path = Path::new(&entry.name);
        if is_supported(entry_path) && !entry.name.starts_with("__MACOSX") {
            let stem = entry_path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("entry")
                .replace('/', "_");
            let inner_prefix = format!("{asset_prefix}/{stem}.assets");
            let mut sink = |_e: crate::JobEvent| {};
            match crate::convert_bytes_full_with_prefix(
                &entry.name,
                data,
                cancel,
                paused,
                pause_cv,
                &mut sink,
                &inner_prefix,
            ) {
                Ok(inner) => {
                    markdown.push_str(inner.markdown.trim());
                    markdown.push_str("\n\n");
                    for mut asset in inner.assets {
                        asset.name = format!("{stem}.assets/{}", asset.name);
                        assets.push(asset);
                    }
                }
                Err(e) => {
                    markdown.push_str(&format!("(could not convert: {e})\n\n"));
                }
            }
        } else {
            markdown.push_str(&format!("({} bytes, not converted)\n\n", entry.size));
        }
        if idx + 1 >= MAX_ENTRIES {
            markdown.push_str(&format!(
                "… ({} more entries omitted)\n",
                entries.len() - idx - 1
            ));
            break;
        }
    }

    Ok(ConversionResult {
        markdown: markdown.trim().to_string() + "\n",
        assets,
    })
}

fn is_tar_zst(path: &Path) -> bool {
    path.to_string_lossy()
        .to_ascii_lowercase()
        .ends_with(".tar.zst")
}

fn zip_entries_file(path: &Path, cap: usize) -> Result<Vec<Entry>, String> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| format!("Invalid zip: {e}"))?;
    let mut entries = Vec::new();
    let mut kept: u64 = 0;
    for i in 0..archive.len() {
        let mut file = archive.by_index(i).map_err(|e| e.to_string())?;
        if file.is_dir() {
            continue;
        }
        let name = file
            .name()
            .map_err(|e| format!("Invalid zip entry name: {e}"))?
            .to_string();
        let size = file.size();
        let remaining = (cap as u64).saturating_sub(kept);
        if within_budget(kept, size, cap as u64) {
            // Read under the remaining budget: a header that understates
            // the body cannot blow past the cap or exhaust memory.
            match super::zip_read_bytes_capped(&mut file, remaining) {
                Ok(Some(data)) => {
                    kept = kept.saturating_add(data.len() as u64);
                    entries.push(Entry {
                        name,
                        size,
                        data: Some(data),
                    });
                }
                Ok(None) => entries.push(Entry {
                    name,
                    size,
                    data: None,
                }),
                Err(_) => continue,
            }
        } else {
            entries.push(Entry {
                name,
                size,
                data: None,
            });
        }
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(entries)
}

fn tar_entries_reader<R: std::io::Read>(reader: R, cap: usize) -> Result<Vec<Entry>, String> {
    let mut archive = tar::Archive::new(reader);
    let mut entries = Vec::new();
    let mut kept: u64 = 0;
    for entry in archive.entries().map_err(|e| format!("Invalid tar: {e}"))? {
        let mut entry = entry.map_err(|e| e.to_string())?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let name = entry
            .path()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        let size = entry.header().size().unwrap_or(0);
        let remaining = (cap as u64).saturating_sub(kept);
        if within_budget(kept, size, cap as u64) {
            let mut data = Vec::new();
            // Cap the read: a header that lies about its size must not
            // exhaust memory (or the archive budget).
            (&mut entry)
                .take(remaining.saturating_add(1))
                .read_to_end(&mut data)
                .map_err(|e| e.to_string())?;
            if data.len() as u64 > remaining {
                // Body exceeded the header size: discard the rest and
                // don't retain a partial entry.
                std::io::copy(&mut entry, &mut std::io::sink()).map_err(|e| e.to_string())?;
                entries.push(Entry {
                    name,
                    size,
                    data: None,
                });
            } else {
                kept = kept.saturating_add(data.len() as u64);
                entries.push(Entry {
                    name,
                    size,
                    data: Some(data),
                });
            }
        } else {
            // Discard the body without storing it; the iterator
            // advances to the next header either way.
            std::io::copy(&mut entry, &mut std::io::sink()).map_err(|e| e.to_string())?;
            entries.push(Entry {
                name,
                size,
                data: None,
            });
        }
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(entries)
}

fn sevenz_entries(path: &Path, cap: usize) -> Result<Vec<Entry>, String> {
    let mut reader = sevenz_rust::SevenZReader::open(path, sevenz_rust::Password::empty())
        .map_err(|e| format!("Invalid 7z archive: {e}"))?;
    let mut entries = Vec::new();
    let mut kept: u64 = 0;
    let mut result: Result<(), String> = Ok(());
    reader
        .for_each_entries(|entry, rdr| {
            if entry.is_directory() {
                return Ok(true);
            }
            let size = entry.size();
            let name = entry.name().to_string();
            let remaining = (cap as u64).saturating_sub(kept);
            if within_budget(kept, size, cap as u64) {
                let mut data = Vec::new();
                let read = {
                    let mut limited = rdr.take(remaining.saturating_add(1));
                    limited.read_to_end(&mut data)
                };
                match read {
                    Ok(_) if data.len() as u64 > remaining => {
                        // Header understated the body: drop the oversized entry.
                        entries.push(Entry {
                            name,
                            size,
                            data: None,
                        });
                    }
                    Ok(_) => {
                        kept = kept.saturating_add(data.len() as u64);
                        entries.push(Entry {
                            name,
                            size,
                            data: Some(data),
                        });
                    }
                    Err(e) => {
                        result = Err(format!("Cannot read {name} in 7z: {e}"));
                        return Ok(false);
                    }
                }
            } else {
                entries.push(Entry {
                    name,
                    size,
                    data: None,
                });
            }
            Ok(true)
        })
        .map_err(|e| format!("Invalid 7z archive: {e}"))?;
    result?;
    Ok(entries)
}

fn is_tar_gz(path: &Path) -> bool {
    let name = path.to_string_lossy().to_ascii_lowercase();
    name.ends_with(".tar.gz") || name.ends_with(".tgz")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nesting_depth_and_budget_are_bounded() {
        {
            let _a = NestGuard::enter().unwrap();
            let _b = NestGuard::enter().unwrap();
            let _c = NestGuard::enter().unwrap();
            let _d = NestGuard::enter().unwrap();
            assert!(NestGuard::enter().is_err(), "fifth level must be refused");
        }

        let mut outer = NestGuard::enter().unwrap();
        let before = outer.remaining();
        outer.charge(10);
        assert_eq!(outer.remaining(), before - 10);
        {
            let inner = NestGuard::enter().unwrap();
            assert_eq!(inner.remaining(), before - 10);
        }
        // Inner level's charge is released when it unwinds.
        assert_eq!(outer.remaining(), before - 10);
        drop(outer);
        let fresh = NestGuard::enter().unwrap();
        assert_eq!(fresh.remaining(), MAX_TOTAL_BYTES as u64);
    }

    #[test]
    fn hostile_sizes_do_not_overflow_budget_math() {
        let cap = 1024u64;
        assert!(within_budget(0, 1024, cap));
        assert!(!within_budget(1, 1024, cap));
        // u64::MAX would overflow a plain `kept + size`.
        assert!(!within_budget(1, u64::MAX, cap));
        assert!(!within_budget(u64::MAX, u64::MAX, cap));
        assert!(within_budget(0, 0, cap));

        let entries = vec![
            Entry {
                name: "a".into(),
                size: u64::MAX,
                data: None,
            },
            Entry {
                name: "b".into(),
                size: 2,
                data: None,
            },
        ];
        let total = entries
            .iter()
            .fold(0u64, |acc, e| acc.saturating_add(e.size));
        assert_eq!(total, u64::MAX);
        // The listing itself must still render.
        let listing = contents_listing(&entries, total, 1024);
        assert!(listing.contains("a"));
    }
}
