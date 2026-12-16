use gtk::prelude::*;
use libadwaita as adw;
use std::cell::Cell;
use std::rc::Rc;

// ------------------------------------------------------------------- chrome
// Header bars, the primary menu model and per-page ToolbarViews live here:
// main.rs only wires signals onto the widgets built by these helpers.

/// Icon-only header button with tooltip (HIG: header actions are icons).
/// Only the single primary action may be `suggested-action`; every
/// other header button stays flat (stock Adwaita headerbar look, and
/// immune to themes that fill header buttons by default).
pub(crate) fn header_icon_button(icon: &str, tooltip: &str, suggested: bool) -> gtk::Button {
    let button = gtk::Button::from_icon_name(icon);
    button.set_tooltip_text(Some(tooltip));
    if suggested {
        button.add_css_class("suggested-action");
    } else {
        button.add_css_class("flat");
    }
    button
}

/// Flat icon toggle mirroring a stateful boolean `SimpleAction` (Reflow,
/// Inspector): the button drives `change-state`, and action state changes
/// (menu, shortcut, gesture) flow back into the button. A guard cell breaks
/// the two-way notify loop.
pub(crate) fn action_toggle_button(
    icon: &str,
    tooltip: &str,
    action: &gtk::gio::SimpleAction,
) -> gtk::ToggleButton {
    let button = gtk::ToggleButton::builder()
        .icon_name(icon)
        .tooltip_text(tooltip)
        .build();
    button.add_css_class("flat");
    button.set_active(
        action
            .state()
            .and_then(|v| v.get::<bool>())
            .unwrap_or(false),
    );
    button.set_sensitive(action.is_enabled());
    let guard = Rc::new(Cell::new(false));
    {
        let action = action.clone();
        let guard = guard.clone();
        button.connect_toggled(move |button| {
            if guard.get() {
                return;
            }
            action.change_state(&button.is_active().to_variant());
        });
    }
    {
        let button = button.downgrade();
        let guard = guard.clone();
        action.connect_state_notify(move |action| {
            let Some(button) = button.upgrade() else {
                return;
            };
            let on = action
                .state()
                .and_then(|v| v.get::<bool>())
                .unwrap_or(false);
            if button.is_active() != on {
                guard.set(true);
                button.set_active(on);
                guard.set(false);
            }
        });
    }
    {
        let button = button.downgrade();
        action.connect_enabled_notify(move |action| {
            if let Some(button) = button.upgrade() {
                button.set_sensitive(action.is_enabled());
            }
        });
    }
    button
}

/// Wrap a page's header and content in an AdwToolbarView, the canonical
/// per-page chrome.
pub(crate) fn toolbar_page(
    header: &adw::HeaderBar,
    content: &impl IsA<gtk::Widget>,
) -> adw::ToolbarView {
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(header);
    toolbar.set_content(Some(content));
    toolbar
}

/// The primary (hamburger) menu model. It holds only app-level items:
/// document actions live on the header buttons and the right-click menu.
pub(crate) fn primary_menu_model() -> gtk::gio::Menu {
    let item = |label: &str, action: &str| gtk::gio::MenuItem::new(Some(label), Some(action));

    let app = gtk::gio::Menu::new();
    app.append_item(&item("Keyboard Shortcuts", "win.shortcuts"));
    app.append_item(&item("Settings…", "win.settings"));
    app.append_item(&item("About Markdownify", "win.about"));

    let menu = gtk::gio::Menu::new();
    menu.append_section(None, &app);
    menu
}

/// Primary menu button ("open-menu-symbolic") bound to the shared model.
pub(crate) fn primary_menu_button() -> gtk::MenuButton {
    let button = gtk::MenuButton::new();
    button.set_icon_name("open-menu-symbolic");
    button.set_tooltip_text(Some("Main Menu"));
    button.set_menu_model(Some(&primary_menu_model()));
    button.set_primary(true);
    button.add_css_class("flat");
    button
}
