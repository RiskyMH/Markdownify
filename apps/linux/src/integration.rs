//! First-run desktop integration for the self-contained Linux binary.
//!
//! Wayland has no window icons: the compositor resolves an app's icon and
//! display name from an installed `.desktop` entry matched by app id. GNOME
//! (Mutter) does not support `xdg-toplevel-icon-v1` yet, so a standalone
//! binary bootstraps its own entry and hicolor icon once, then leaves them
//! alone (a packaged install writes the same files and this is a no-op).

use std::{path::PathBuf, process::Command};

pub(crate) const APP_ID: &str = "com.riskymh.Markdownify";

const ICON_SVG: &[u8] =
    include_bytes!("../icons/hicolor/scalable/apps/com.riskymh.Markdownify.svg");

/// Write the desktop entry + icons into the user data dir if missing.
pub(crate) fn ensure() {
    let data: PathBuf = gtk::glib::user_data_dir();
    let entry = data.join("applications").join(format!("{APP_ID}.desktop"));
    if entry.exists() {
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        return;
    };

    // One scalable SVG: GTK and GNOME Shell both render hicolor
    // scalable/apps icons, so per-size PNGs aren't needed.
    let icon_root = data.join("icons").join("hicolor");
    let dir = icon_root.join("scalable").join("apps");
    if std::fs::create_dir_all(&dir).is_ok() {
        let _ = std::fs::write(dir.join(format!("{APP_ID}.svg")), ICON_SVG);
    }
    // GTK ignores a theme directory without index.theme.
    let index = icon_root.join("index.theme");
    if !index.exists() {
        if let Ok(theme) = std::fs::read("/usr/share/icons/hicolor/index.theme") {
            let _ = std::fs::write(&index, theme);
        }
    }

    if let Some(apps) = entry.parent() {
        let _ = std::fs::create_dir_all(apps);
    }
    // Exec is quoted: the binary may live under a path with spaces.
    let desktop = format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=Markdownify\n\
         Comment=Convert files and folders to Markdown\n\
         Exec=\"{}\" %F\n\
         Icon={APP_ID}\n\
         Categories=Office;Utility;\n\
         Terminal=false\n\
         StartupWMClass={APP_ID}\n",
        exe.display()
    );
    let _ = std::fs::write(&entry, desktop);

    let _ = Command::new("update-desktop-database")
        .arg(data.join("applications"))
        .output();
    let _ = Command::new("gtk-update-icon-cache")
        .args(["-f", "-t"])
        .arg(&icon_root)
        .output();
}
