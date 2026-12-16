use gtk::glib;
use gtk::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use std::cell::RefCell;
use std::rc::Rc;

use crate::settings::*;
use crate::state::*;

// ---------------------------------------------------------------- Settings window

pub(crate) fn dropdown_row(
    title: &str,
    items: &[(&str, &str)],
    current: &str,
    on_change: impl Fn(String) + 'static,
) -> adw::ActionRow {
    let mut labels: Vec<String> = items.iter().map(|(l, _)| l.to_string()).collect();
    let mut values: Vec<String> = items.iter().map(|(_, v)| v.to_string()).collect();
    let idx = match values.iter().position(|v| v == current) {
        Some(i) => i,
        // An empty stored value is not a mode: show the first real option
        // instead of an almost-empty " (unknown)" label.
        None if current.is_empty() && !values.is_empty() => 0,
        None => {
            // A stored value this build does not know: show it as its own
            // entry instead of silently selecting option 0, which would
            // display a mode that is not the one applied to core. Picking a
            // real option replaces it.
            labels.push(format!("{current} (unknown)"));
            values.push(current.to_string());
            values.len() - 1
        }
    };
    let label_refs: Vec<&str> = labels.iter().map(String::as_str).collect();
    let list = gtk::StringList::new(&label_refs);
    let dd = gtk::DropDown::new(Some(list), None::<&gtk::Expression>);
    dd.set_selected(idx as u32);
    // Compact at its natural width, pinned to the trailing edge: a
    // dropdown must never stretch across the row (the suffix area can
    // hand it more width than the selected label needs).
    dd.set_hexpand(false);
    dd.set_halign(gtk::Align::End);
    dd.set_valign(gtk::Align::Center);
    // Every control carries its row title as the accessible label, and an
    // empty model is disabled instead of rendering as an unlabeled blank.
    dd.update_property(&[gtk::accessible::Property::Label(title)]);
    if labels.is_empty() {
        dd.set_sensitive(false);
    }
    dd.connect_selected_notify(move |dd| {
        let i = dd.selected() as usize;
        if let Some(v) = values.get(i) {
            on_change(v.clone());
        }
    });
    let row = adw::ActionRow::new();
    // Titles/subtitles are plain text: AdwPreferencesRow defaults to Pango
    // markup, where a bare "&" (e.g. "Audio & Video") fails to parse and
    // renders as an empty label.
    row.set_use_markup(false);
    row.set_title(title);
    row.set_activatable(false);
    // Extra box so the row suffix allocates it the full trailing slot while
    // the dropdown itself stays at its natural width, aligned to the end.
    let suffix = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    suffix.set_hexpand(false);
    suffix.set_halign(gtk::Align::End);
    suffix.set_valign(gtk::Align::Center);
    suffix.append(&dd);
    row.add_suffix(&suffix);
    row
}

pub(crate) fn info_row(title: &str, text: &str) -> adw::ActionRow {
    let row = adw::ActionRow::new();
    row.set_use_markup(false);
    row.set_title(title);
    row.set_subtitle(text);
    row.set_activatable(false);
    row
}

pub(crate) fn switch_row(
    title: &str,
    active: bool,
    on_change: impl Fn(bool) + 'static,
) -> adw::SwitchRow {
    let row = adw::SwitchRow::new();
    row.set_use_markup(false);
    row.set_title(title);
    row.set_active(active);
    row.connect_active_notify(move |r| on_change(r.is_active()));
    row
}

/// Keep a row visible but non-interactive when the platform cannot honor it
/// (a disabled row with a reason is better than an empty/hidden one).
fn unavailable(row: adw::SwitchRow, reason: &str) -> adw::SwitchRow {
    row.set_sensitive(false);
    row.set_subtitle(reason);
    row
}

/// Settings as its own AdwPreferencesWindow (libadwaita idiom): modal
/// and transient for the main window, presented over it without
/// touching main-window state. Building it only clones the settings
/// snapshot; handlers patch settings fields and re-apply to core, so
/// closing it returns to the identical selection/detail state.
pub(crate) fn build_settings_window(parent: &gtk::Window, state: &Rc<RefCell<State>>) {
    let settings = state.borrow().settings.clone();
    let win = adw::PreferencesWindow::new();
    win.set_title(Some("Settings"));
    win.set_transient_for(Some(parent));
    win.set_modal(true);
    win.set_default_size(520, 640);

    let page = adw::PreferencesPage::new();
    page.set_title("Settings");

    macro_rules! apply_save {
        ($patch:expr) => {{
            let st = state.clone();
            move |val| {
                let patch: &dyn Fn(&mut Settings, _) = &$patch;
                let mut guard = st.borrow_mut();
                patch(&mut guard.settings, val);
                let s = guard.settings.clone();
                drop(guard);
                apply_settings_to_core(&s);
                save_settings(&s);
            }
        }};
    }

    // Engines that can actually change Linux behaviour. Host-only modes
    // (Apple OCR/speech/rich-text/unknown readers) are fixed in
    // apply_settings_to_core and get no row. Every selector keeps the
    // normal dropdown even when the platform has exactly one engine.
    let caps = markdownify_core::engines::capabilities();
    let engines = adw::PreferencesGroup::new();
    engines.set_title("Engines");
    // Every engine row carries a description so a selector never renders
    // as a bare title (and an info row never as an unexplained one).
    fn described(row: adw::ActionRow, text: &str) -> adw::ActionRow {
        row.set_subtitle(text);
        row
    }
    if caps.has_pdf_renderer {
        engines.add(&described(
            dropdown_row(
                "PDF engine",
                &[("OCR scanned pages", "pdfkit"), ("Text layer only", "text")],
                &settings.pdf_engine,
                apply_save!(|s: &mut Settings, v: String| s.pdf_engine = v),
            ),
            "Render scanned pages for OCR, or read the embedded text layer.",
        ));
    } else {
        engines.add(&described(
            dropdown_row(
                "PDF engine",
                &[("Text layer only", "text")],
                "text",
                apply_save!(|s: &mut Settings, v: String| s.pdf_engine = v),
            ),
            "No PDF renderer here: only the embedded text layer is read.",
        ));
    }
    if caps.has_speech {
        engines.add(&described(
            dropdown_row(
                "Video",
                &[
                    ("Captions first", "captions"),
                    ("Always transcribe", "transcribe"),
                ],
                &settings.video_engine,
                apply_save!(|s: &mut Settings, v: String| s.video_engine = v),
            ),
            "Prefer embedded captions, or always run speech transcription.",
        ));
    } else {
        engines.add(&described(
            dropdown_row(
                "Video",
                &[("Captions first", "captions")],
                "captions",
                apply_save!(|s: &mut Settings, v: String| s.video_engine = v),
            ),
            "Reads embedded captions; transcription needs a speech engine.",
        ));
    }
    engines.add(&described(
        dropdown_row(
            "File type detection",
            &[("Automatic", "auto"), ("Extension only", "extension")],
            &settings.detect_mode,
            apply_save!(|s: &mut Settings, v: String| s.detect_mode = v),
        ),
        "How the core decides a file's format.",
    ));
    page.add(&engines);

    // Reflow
    let reflow_group = adw::PreferencesGroup::new();
    reflow_group.set_title("Reflow");
    reflow_group.add(&switch_row(
        "Reflow new files by default",
        settings.reflow_by_default,
        {
            let st = state.clone();
            move |v: bool| {
                let mut g = st.borrow_mut();
                g.settings.reflow_by_default = v;
                let s = g.settings.clone();
                drop(g);
                save_settings(&s);
            }
        },
    ));
    reflow_group.add(&info_row(
        "Mode",
        "Heuristic: rejoin wrapped lines and tidy Markdown.",
    ));
    page.add(&reflow_group);

    // Extraction
    let extraction = adw::PreferencesGroup::new();
    extraction.set_title("Extraction");
    macro_rules! enrich_switch {
        ($title:expr, $field:ident, $key:expr) => {{
            let st = state.clone();
            let key: &'static str = $key;
            switch_row($title, settings.$field, move |v: bool| {
                let mut g = st.borrow_mut();
                g.settings.$field = v;
                let s = g.settings.clone();
                drop(g);
                markdownify_core::set_format_enrichment(key, v);
                save_settings(&s);
            })
        }};
    }
    let ocr_pdf = enrich_switch!("OCR images embedded in PDFs", enrich_pdf, "pdf");
    extraction.add(&if caps.has_ocr {
        ocr_pdf
    } else {
        unavailable(ocr_pdf, "Needs the tesseract package installed.")
    });
    let ocr_office = enrich_switch!(
        "OCR attachments in Office documents",
        enrich_office,
        "office"
    );
    extraction.add(&if caps.has_ocr {
        ocr_office
    } else {
        unavailable(ocr_office, "Needs the tesseract package installed.")
    });
    extraction.add(&enrich_switch!(
        "Include PDF document metadata",
        enrich_pdfmeta,
        "pdfmeta"
    ));
    let media = enrich_switch!("Include media metadata", enrich_media, "media");
    extraction.add(&if caps.has_media_metadata {
        media
    } else {
        unavailable(media, "No media metadata reader on this platform.")
    });
    page.add(&extraction);

    // Formats
    let formats = adw::PreferencesGroup::new();
    formats.set_title("Formats");
    macro_rules! cat_switch {
        ($title:expr, $field:ident, $key:expr) => {{
            let st = state.clone();
            let key: &'static str = $key;
            switch_row($title, settings.$field, move |v: bool| {
                let mut g = st.borrow_mut();
                g.settings.$field = v;
                let s = g.settings.clone();
                drop(g);
                markdownify_core::set_category_enabled(key, v);
                save_settings(&s);
            })
        }};
    }
    formats.add(&cat_switch!(
        "Documents (PDF, DOCX, EPUB…)",
        cat_document,
        "document"
    ));
    // Rows the platform cannot honor stay visible but disabled, with the
    // reason, instead of looking broken or empty.
    let images = cat_switch!("Images (OCR)", cat_image, "image");
    formats.add(&if caps.has_ocr {
        images
    } else {
        unavailable(images, "Needs the tesseract package installed.")
    });
    let media = cat_switch!("Audio & Video (transcription)", cat_audio, "audio");
    formats.add(&if caps.has_speech {
        media
    } else {
        unavailable(media, "No speech engine on this platform.")
    });
    formats.add(&cat_switch!("Archives (ZIP/TAR…)", cat_archive, "archive"));
    formats.add(&cat_switch!("Text & Code", cat_text, "text"));
    formats.add(&cat_switch!("Data (JSON, CSV, SQLite…)", cat_data, "data"));
    page.add(&formats);

    win.add(&page);
    // Track the window so the main window's close handler can close it,
    // and drop it from the list on close so the tracking itself never
    // keeps it (or State) alive.
    {
        let state_c = state.clone();
        let win_c = win.clone().upcast::<gtk::Window>();
        win.connect_close_request(move |_| {
            state_c
                .borrow_mut()
                .settings_windows
                .retain(|w| w != &win_c);
            glib::Propagation::Proceed
        });
    }
    state
        .borrow_mut()
        .settings_windows
        .push(win.clone().upcast());
    win.present();
}

// ------------------------------------------------------------- Shortcuts

/// Keyboard shortcuts dialog. The resolved libadwaita crate has no
/// AdwShortcutsDialog binding, so use GtkShortcutsWindow.
pub(crate) fn show_shortcuts_dialog(parent: &gtk::Window) {
    let win = gtk::ShortcutsWindow::builder()
        .modal(true)
        .transient_for(parent)
        .build();
    let section = gtk::ShortcutsSection::builder()
        .section_name("main")
        .title("Main")
        .build();
    let group = gtk::ShortcutsGroup::builder().title("General").build();
    let shortcut = |title: &str, accelerator: &str| {
        let s = gtk::ShortcutsShortcut::builder()
            .title(title)
            .accelerator(accelerator)
            .build();
        group.add_shortcut(&s);
    };
    shortcut("Open Files…", "<Primary>o");
    shortcut("Search", "<Primary>f");
    shortcut("Save Markdown", "<Primary>s");
    shortcut("Copy Markdown", "<Primary><Shift>c");
    shortcut("Paste Screenshot or File", "<Primary>v");
    shortcut("Select All", "<Primary>a");
    shortcut("Toggle Inspector", "<Primary>i");
    shortcut("Settings", "<Primary>comma");
    shortcut("Remove Selected", "Delete");
    section.add_group(&group);
    win.add_section(&section);
    win.present();
}

// ------------------------------------------------------------------- About

pub(crate) fn show_about_dialog(parent: &gtk::Window) {
    let dialog = adw::AboutDialog::builder()
        .application_name("Markdownify")
        .application_icon("com.riskymh.Markdownify")
        // Shared product version (VERSION + commit SHA), same as the CLI
        // and the md_version() ABI.
        .version(markdownify_core::version())
        .developers(vec!["RiskyMH"])
        .website("https://riskymh.dev")
        .comments("Convert files and folders to Markdown.")
        .license_type(gtk::License::MitX11)
        .build();
    dialog.present(Some(parent));
}
