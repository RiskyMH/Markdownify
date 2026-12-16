//! SQLite (.db/.sqlite/.sqlite3) → Markdown: one table per
//! table/view, read-only.
//!
//! Deliberately NO bundled SQLite in the core: this links the OS's own
//! SQLite through a minimal hand-written FFI to the C API
//! (`libsqlite3` on macOS/iOS/Linux, `winsqlite3` on Windows) — zero
//! SQLite code compiled into our binaries, and the OS's own optimized
//! build. Per platform:
//!
//! * macOS/iOS: `libsqlite3.tbd` in the SDK, dyld shared cache at
//!   runtime. The Apple app links `-lsqlite3` itself (the Rust
//!   `#[link]` does not propagate through the staticlib).
//! * Linux: `-lsqlite3` needs the `libsqlite3.so` linker symlink at
//!   build time, i.e. the -dev package (`libsqlite3-dev` on
//!   Debian/Ubuntu, `sqlite-devel` on Fedora, ...); runtime needs
//!   `libsqlite3.so.0`. A missing -dev package fails obviously
//!   (`cannot find -lsqlite3`). The standalone CLI needs that package
//!   too; the GTK app needs the same system -devel packages (see
//!   scripts/build-linux.sh).
//! * Android: NOT supported. Devices carry SQLite for the framework,
//!   but the NDK ships no stub for it: no `sqlite3.h`, no
//!   `libsqlite3.so`/`libsqlite.so` in the sysroot, and no
//!   `meta/system_libs.json` entry, so `cargo ndk` linking `-lsqlite3`
//!   fails with `ld.lld: unable to find library -lsqlite3`. Copying a
//!   stub from a device/AOSP tree would not be an SDK-provided system
//!   library.
//! * Windows: `winsqlite3.dll` ships in System32 (Windows 10+) with
//!   the same C API, and the Windows SDK provides the x64 import
//!   library `um\x64\winsqlite3.lib` (header under
//!   `um\winsqlite\winsqlite3.h`), so MSVC links
//!   `#[link(name = "winsqlite3")]` with no extra setup. `extern "C"`
//!   matches `SQLITE_API`'s plain `__cdecl` (x86_64 has a single calling
//!   convention anyway) and Rust extern blocks need no
//!   `__declspec(dllimport)`.
//!
//! Everywhere unsupported (Android and anything else), conversion is a
//! clean error.

use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::Mutex;

/// Whether this build can convert SQLite databases, i.e. whether it links
/// a system SQLite. True only on the platforms listed in the module docs.
pub fn available() -> bool {
    cfg!(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "linux",
        target_os = "windows"
    ))
}

#[cfg(not(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "linux",
    target_os = "windows"
)))]
pub fn convert_sqlite(
    _path: &Path,
    _cancel: &AtomicBool,
    _paused: &Mutex<bool>,
    _pause_cv: &std::sync::Condvar,
) -> Result<String, String> {
    Err(
        "SQLite (.db) conversion uses the system SQLite (macOS/iOS/Linux/Windows) \
         and is not available on this platform"
            .to_string(),
    )
}

#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "linux",
    target_os = "windows"
))]
mod ffi {
    use std::ffi::{c_char, c_int, c_uchar};
    use std::sync::atomic::AtomicBool;
    use std::sync::Mutex;

    use crate::convert::cancelled;

    /// Per-table row cap for the Markdown dump. Lives with the FFI reader
    /// that enforces it so platforms without libsqlite3 don't see an
    /// unused constant.
    const MAX_ROWS_PER_TABLE: usize = 10_000;

    pub enum Sqlite3 {}
    pub enum Sqlite3Stmt {}

    pub const SQLITE_OK: c_int = 0;
    pub const SQLITE_ROW: c_int = 100;
    pub const SQLITE_DONE: c_int = 101;
    pub const SQLITE_OPEN_READONLY: c_int = 0x0000_0001;
    pub const SQLITE_INTEGER: c_int = 1;
    pub const SQLITE_FLOAT: c_int = 2;
    pub const SQLITE_BLOB: c_int = 4;
    pub const SQLITE_NULL: c_int = 5;

    // macOS/iOS/Linux link the system "sqlite3"; Windows links the
    // OS-provided "winsqlite3" (winsqlite3.dll in System32). The C API is
    // identical and `extern "C"` is the right calling convention on
    // MSVC (SQLITE_API is plain __cdecl; x86_64 has one convention).
    #[cfg_attr(
        any(target_os = "macos", target_os = "ios", target_os = "linux"),
        link(name = "sqlite3")
    )]
    #[cfg_attr(target_os = "windows", link(name = "winsqlite3"))]
    extern "C" {
        fn sqlite3_open_v2(
            filename: *const c_char,
            db: *mut *mut Sqlite3,
            flags: c_int,
            vfs: *const c_char,
        ) -> c_int;
        fn sqlite3_close(db: *mut Sqlite3) -> c_int;
        fn sqlite3_prepare_v2(
            db: *mut Sqlite3,
            sql: *const c_char,
            nbyte: c_int,
            stmt: *mut *mut Sqlite3Stmt,
            tail: *mut *const c_char,
        ) -> c_int;
        fn sqlite3_step(stmt: *mut Sqlite3Stmt) -> c_int;
        fn sqlite3_finalize(stmt: *mut Sqlite3Stmt) -> c_int;
        fn sqlite3_column_count(stmt: *mut Sqlite3Stmt) -> c_int;
        fn sqlite3_column_name(stmt: *mut Sqlite3Stmt, i: c_int) -> *const c_char;
        fn sqlite3_column_type(stmt: *mut Sqlite3Stmt, i: c_int) -> c_int;
        fn sqlite3_column_int64(stmt: *mut Sqlite3Stmt, i: c_int) -> i64;
        fn sqlite3_column_double(stmt: *mut Sqlite3Stmt, i: c_int) -> f64;
        fn sqlite3_column_text(stmt: *mut Sqlite3Stmt, i: c_int) -> *const c_uchar;
        fn sqlite3_column_bytes(stmt: *mut Sqlite3Stmt, i: c_int) -> c_int;
        fn sqlite3_errmsg(db: *mut Sqlite3) -> *const c_char;
    }

    struct Db(*mut Sqlite3);
    impl Drop for Db {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { sqlite3_close(self.0) };
            }
        }
    }

    struct Stmt(*mut Sqlite3Stmt);
    impl Drop for Stmt {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { sqlite3_finalize(self.0) };
            }
        }
    }

    fn err_msg(db: *mut Sqlite3) -> String {
        unsafe {
            let p = sqlite3_errmsg(db);
            if p.is_null() {
                "unknown error".to_string()
            } else {
                std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned()
            }
        }
    }

    fn prepare(db: *mut Sqlite3, sql: &str) -> Result<Stmt, String> {
        let c_sql = std::ffi::CString::new(sql).map_err(|_| "invalid SQL".to_string())?;
        let mut raw: *mut Sqlite3Stmt = std::ptr::null_mut();
        let rc =
            unsafe { sqlite3_prepare_v2(db, c_sql.as_ptr(), -1, &mut raw, std::ptr::null_mut()) };
        if rc != SQLITE_OK || raw.is_null() {
            return Err(format!("Invalid sqlite database: {}", err_msg(db)));
        }
        Ok(Stmt(raw))
    }

    fn cell(stmt: *mut Sqlite3Stmt, i: c_int) -> String {
        let raw = unsafe {
            match sqlite3_column_type(stmt, i) {
                SQLITE_INTEGER => sqlite3_column_int64(stmt, i).to_string(),
                SQLITE_FLOAT => sqlite3_column_double(stmt, i).to_string(),
                SQLITE_BLOB => {
                    format!("[blob: {} bytes]", sqlite3_column_bytes(stmt, i).max(0))
                }
                SQLITE_NULL => String::new(),
                _ => {
                    // TEXT (and anything else): bytes + length, lossy.
                    let ptr = sqlite3_column_text(stmt, i);
                    let len = sqlite3_column_bytes(stmt, i).max(0) as usize;
                    if ptr.is_null() || len == 0 {
                        String::new()
                    } else {
                        String::from_utf8_lossy(std::slice::from_raw_parts(ptr, len)).into_owned()
                    }
                }
            }
        };
        raw.replace('\\', "\\\\")
            .replace('|', "\\|")
            .replace(['\r', '\n'], " ")
    }

    fn text_col(stmt: *mut Sqlite3Stmt, i: c_int) -> String {
        unsafe {
            let ptr = sqlite3_column_text(stmt, i);
            let len = sqlite3_column_bytes(stmt, i).max(0) as usize;
            if ptr.is_null() || len == 0 {
                String::new()
            } else {
                String::from_utf8_lossy(std::slice::from_raw_parts(ptr, len)).into_owned()
            }
        }
    }

    pub fn convert(
        path: &std::path::Path,
        cancel: &AtomicBool,
        paused: &Mutex<bool>,
        pause_cv: &std::sync::Condvar,
    ) -> Result<String, String> {
        let c_path = std::ffi::CString::new(path.to_string_lossy().as_bytes())
            .map_err(|_| "Invalid sqlite database path".to_string())?;
        let mut db_ptr: *mut Sqlite3 = std::ptr::null_mut();
        let rc = unsafe {
            sqlite3_open_v2(
                c_path.as_ptr(),
                &mut db_ptr,
                SQLITE_OPEN_READONLY,
                std::ptr::null(),
            )
        };
        if rc != SQLITE_OK || db_ptr.is_null() {
            let msg = if db_ptr.is_null() {
                "cannot open (out of memory?)".to_string()
            } else {
                err_msg(db_ptr)
            };
            if !db_ptr.is_null() {
                unsafe { sqlite3_close(db_ptr) };
            }
            return Err(format!("Invalid sqlite database: {msg}"));
        }
        let db = Db(db_ptr);

        // Table/view names (skip sqlite_sequence and friends).
        let mut names: Vec<String> = Vec::new();
        {
            let stmt = prepare(
                db.0,
                "SELECT name FROM sqlite_master \
                 WHERE type IN ('table', 'view') AND name NOT LIKE 'sqlite_%' \
                 ORDER BY name",
            )?;
            loop {
                let rc = unsafe { sqlite3_step(stmt.0) };
                if rc == SQLITE_DONE {
                    break;
                }
                if rc != SQLITE_ROW {
                    return Err(format!("Invalid sqlite database: {}", err_msg(db.0)));
                }
                names.push(text_col(stmt.0, 0));
            }
        }

        let mut out = String::new();
        for name in &names {
            super::super::wait_if_paused(cancel, paused, pause_cv);
            cancelled(cancel)?;
            let quoted = format!("\"{}\"", name.replace('"', "\"\""));
            let stmt = prepare(db.0, &format!("SELECT * FROM {quoted}"))?;
            let ncols = unsafe { sqlite3_column_count(stmt.0) };
            if ncols <= 0 {
                continue;
            }
            let columns: Vec<String> = (0..ncols)
                .map(|i| unsafe {
                    let p = sqlite3_column_name(stmt.0, i);
                    if p.is_null() {
                        String::new()
                    } else {
                        std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned()
                    }
                })
                .collect();
            out.push_str(&format!("# {name}\n\n"));
            out.push_str(&format!("| {} |\n", columns.join(" | ")));
            out.push_str(&format!(
                "| {} |\n",
                columns
                    .iter()
                    .map(|_| "---")
                    .collect::<Vec<_>>()
                    .join(" | ")
            ));

            let mut count = 0usize;
            loop {
                let rc = unsafe { sqlite3_step(stmt.0) };
                if rc == SQLITE_DONE {
                    break;
                }
                if rc != SQLITE_ROW {
                    return Err(format!("Cannot read table {name}: {}", err_msg(db.0)));
                }
                if count >= MAX_ROWS_PER_TABLE {
                    out.push_str(&format!("\n_… truncated at {MAX_ROWS_PER_TABLE} rows_\n"));
                    break;
                }
                if count > 0 && count.is_multiple_of(1024) {
                    super::super::wait_if_paused(cancel, paused, pause_cv);
                    cancelled(cancel)?;
                }
                let cells: Vec<String> = (0..ncols).map(|i| cell(stmt.0, i)).collect();
                out.push_str(&format!("| {} |\n", cells.join(" | ")));
                count += 1;
            }
            out.push('\n');
        }

        if out.trim().is_empty() {
            Ok("(no tables found)\n".to_string())
        } else {
            Ok(out)
        }
    }
}

#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "linux",
    target_os = "windows"
))]
pub fn convert_sqlite(
    path: &Path,
    cancel: &AtomicBool,
    paused: &Mutex<bool>,
    pause_cv: &std::sync::Condvar,
) -> Result<String, String> {
    ffi::convert(path, cancel, paused, pause_cv)
}
