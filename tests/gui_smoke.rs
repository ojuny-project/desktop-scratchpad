use std::ffi::OsString;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use adw::prelude::*;
use gtk::gdk;
use gtk::gio;
use gtk::glib;

use desktop_scratchpad::config::Config;
use desktop_scratchpad::core::geometry::Point;
use desktop_scratchpad::ui::app::{build_test_application, TestSession};
use desktop_scratchpad::ui::canvas::Canvas;
use desktop_scratchpad::ui::chooser;
use desktop_scratchpad::ui::clipboard::{
    resolve_candidates, ClipboardCandidates, ClipboardMode, ClipboardResolution,
};

const TIMEOUT: Duration = Duration::from_secs(10);

struct Fixture {
    root: PathBuf,
    workspaces: PathBuf,
    saved_env: Vec<(&'static str, Option<OsString>)>,
}

impl Fixture {
    fn new() -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let unique = format!(
            "desktop-scratchpad-gui-smoke-{}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let raw_root = std::env::temp_dir().join(unique);
        fs::create_dir_all(raw_root.join("workspaces")).unwrap();
        let root = fs::canonicalize(&raw_root).unwrap();
        let config_home = root.join("config");
        let data_home = root.join("data");
        let cache_home = root.join("cache");
        let workspaces = root.join("workspaces");
        let home_dir = root.join("home");
        fs::create_dir_all(&config_home).unwrap();
        fs::create_dir_all(&data_home).unwrap();
        fs::create_dir_all(&cache_home).unwrap();
        fs::create_dir_all(&home_dir).unwrap();

        let keys = [
            "HOME",
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
            "XDG_CACHE_HOME",
            "GTK_USE_PORTAL",
            "GSETTINGS_BACKEND",
            "NO_AT_BRIDGE",
            "DBUS_SESSION_BUS_ADDRESS",
        ];
        let mut saved_env = Vec::new();
        for key in keys {
            saved_env.push((key, std::env::var_os(key)));
        }
        std::env::set_var("HOME", &home_dir);
        std::env::set_var("XDG_CONFIG_HOME", &config_home);
        std::env::set_var("XDG_DATA_HOME", &data_home);
        std::env::set_var("XDG_CACHE_HOME", &cache_home);
        std::env::set_var("GTK_USE_PORTAL", "0");
        std::env::set_var("GSETTINGS_BACKEND", "memory");
        std::env::set_var("NO_AT_BRIDGE", "1");
        std::env::remove_var("DBUS_SESSION_BUS_ADDRESS");

        let config = Config {
            workspace_parent: Some(workspaces.to_string_lossy().into_owned()),
            ..Config::default()
        };
        config
            .save_to_path(&config_home.join("desktop-scratchpad").join("config.json"))
            .unwrap();

        Self {
            root,
            workspaces,
            saved_env,
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for (key, value) in self.saved_env.drain(..) {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn pump_until<F>(timeout: Duration, mut condition: F) -> bool
where
    F: FnMut() -> bool,
{
    let context = glib::MainContext::default();
    let deadline = Instant::now() + timeout;
    loop {
        while context.iteration(false) {}
        if condition() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn find_message_dialog(heading: &str) -> Option<adw::MessageDialog> {
    gtk::Window::list_toplevels()
        .into_iter()
        .filter_map(|widget| widget.downcast::<adw::MessageDialog>().ok())
        .find(|dialog| {
            dialog.is_visible()
                && dialog
                    .heading()
                    .map(|value| value.to_string().contains(heading))
                    .unwrap_or(false)
        })
}

fn find_preferences_window() -> Option<adw::PreferencesWindow> {
    gtk::Window::list_toplevels()
        .into_iter()
        .filter_map(|widget| widget.downcast::<adw::PreferencesWindow>().ok())
        .find(|window| window.is_visible())
}

fn collect_widgets(root: &gtk::Widget) -> Vec<gtk::Widget> {
    let mut widgets = Vec::new();
    let mut stack = vec![root.clone()];
    while let Some(widget) = stack.pop() {
        widgets.push(widget.clone());
        let mut child = widget.first_child();
        while let Some(current) = child {
            child = current.next_sibling();
            stack.push(current);
        }
    }
    widgets
}

fn collect_setting_rows(root: &gtk::Widget) -> Vec<(String, &'static str)> {
    let mut rows = Vec::new();
    for widget in collect_widgets(root) {
        if let Ok(row) = widget.clone().downcast::<adw::ComboRow>() {
            rows.push((row.title().to_string(), "combo"));
        } else if let Ok(row) = widget.clone().downcast::<adw::SwitchRow>() {
            rows.push((row.title().to_string(), "switch"));
        } else if let Ok(row) = widget.clone().downcast::<adw::EntryRow>() {
            rows.push((row.title().to_string(), "entry"));
        }
    }
    rows
}

fn render_canvas_checked(canvas: &Canvas) {
    let warnings = Arc::new(Mutex::new(Vec::new()));
    let mut handlers = Vec::new();
    for domain in ["Gtk", "Adw", "Gdk"] {
        let sink = warnings.clone();
        let handler = glib::log_set_handler(
            Some(domain),
            glib::LogLevels::LEVEL_WARNING | glib::LogLevels::LEVEL_CRITICAL,
            false,
            false,
            move |log_domain, level, message| {
                sink.lock()
                    .unwrap()
                    .push(format!("{log_domain:?} {level:?}: {message}"));
            },
        );
        handlers.push((domain, handler));
    }

    let (width, height) = canvas.viewport_size();
    assert!(
        width >= 1.0 && height >= 1.0,
        "canvas has not been allocated"
    );
    let snapshot = gtk::Snapshot::new();
    canvas.snapshot_for_test(&snapshot);
    let has_node = snapshot.to_node().is_some();

    for (domain, handler) in handlers {
        glib::log_remove_handler(Some(domain), handler);
    }
    let messages = warnings.lock().unwrap().clone();
    assert!(
        has_node,
        "canvas snapshot produced no render node (size {width}x{height}, widget {}x{}, mapped {}, realized {}, warnings {messages:?})",
        canvas.width(),
        canvas.height(),
        canvas.is_mapped(),
        canvas.is_realized()
    );
    assert!(
        messages.is_empty(),
        "GTK warnings while rendering canvas: {messages:?}"
    );
}

fn wait_for_entry(session: &TestSession) -> gtk::Entry {
    assert!(
        pump_until(TIMEOUT, || session.inline_entry().is_some()),
        "inline entry did not appear"
    );
    session.inline_entry().unwrap()
}

fn close_dialog(heading: &str) {
    assert!(
        pump_until(TIMEOUT, || find_message_dialog(heading).is_some()),
        "dialog {heading:?} did not appear"
    );
    let dialog = find_message_dialog(heading).unwrap();
    dialog.response("cancel");
    dialog.set_visible(false);
    assert!(
        pump_until(TIMEOUT, || find_message_dialog(heading).is_none()),
        "dialog {heading:?} did not close"
    );
}

#[test]
fn headless_gtk_smoke() {
    assert!(
        std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some(),
        "gui_smoke requires a display; run it under xvfb-run"
    );
    let fixture = Fixture::new();
    let test_app = build_test_application();
    test_app
        .application()
        .register(None::<&gio::Cancellable>)
        .expect("application registration failed");
    test_app.application().activate();
    assert!(
        pump_until(TIMEOUT, || test_app.session().is_some()),
        "test application did not create a session"
    );
    let session = test_app.session().unwrap();
    let window = session.window();
    assert!(
        pump_until(TIMEOUT, || {
            let (width, height) = window.canvas().viewport_size();
            width > 0.0 && height > 0.0 && window.window().is_visible()
        }),
        "main window did not allocate its canvas"
    );

    let workspace = session.workspace_root();
    assert!(
        workspace.starts_with(&fixture.workspaces),
        "workspace {} is outside fixture parent {}",
        workspace.display(),
        fixture.workspaces.display()
    );
    assert!(workspace.is_dir());
    assert!(window.window().application().is_some());
    assert_eq!(
        window
            .window()
            .title()
            .map(|title| title.to_string())
            .unwrap_or_default(),
        "Desktop Scratchpad"
    );
    assert!(window.header_bar().is_ancestor(window.window()));
    assert!(window.canvas().is_ancestor(window.window()));
    assert!(window.status_revealer().is_ancestor(window.window()));
    assert!(window.status_error_box().is_ancestor(window.window()));
    assert!(window.new_folder_button().is_ancestor(window.window()));
    assert!(window.recenter_button().is_ancestor(window.window()));
    assert!(window.zoom_out_button().is_ancestor(window.window()));
    assert!(window.zoom_reset_button().is_ancestor(window.window()));
    assert!(window.zoom_in_button().is_ancestor(window.window()));
    assert!(window.copy_out_button().is_ancestor(window.window()));
    assert!(window.save_button().is_ancestor(window.window()));
    assert!(window.menu_button().is_ancestor(window.window()));
    assert_eq!(window.canvas().workspace_root(), Some(workspace.clone()));

    assert!(window.canvas().scene().nodes.is_empty());
    render_canvas_checked(window.canvas());

    session.open_empty_context_menu(250.0, 200.0);
    assert!(session.activate_context_action("win.ctx-new-folder-here"));
    let entry = wait_for_entry(&session);
    assert_eq!(entry.text().as_str(), "New Folder");
    session.cancel_inline_entry();
    assert!(pump_until(TIMEOUT, || session.inline_entry().is_none()));
    session.close_context_menu();
    assert!(pump_until(TIMEOUT, || !session.context_menu_open()));

    assert!(
        gtk::prelude::WidgetExt::activate_action(window.window(), "win.new-folder", None).is_ok()
    );
    let entry = wait_for_entry(&session);
    assert_eq!(entry.text().as_str(), "New Folder");
    entry.emit_activate();
    assert!(
        pump_until(TIMEOUT, || {
            !session.is_busy() && session.inline_entry().is_none() && session.has_path("New Folder")
        }),
        "New Folder did not commit: {:?}",
        session.tree_paths()
    );
    assert!(workspace.join("New Folder").is_dir());
    assert_eq!(session.undo_len(), 1);
    assert!(session.is_changed());

    assert!(session.click_path("New Folder", false));
    assert_eq!(session.selection_len(), 1);
    assert!(session.key_press(gdk::Key::F2, gdk::ModifierType::empty()));
    let entry = wait_for_entry(&session);
    assert_eq!(entry.text().as_str(), "New Folder");
    entry.set_text("Alpha");
    entry.emit_activate();
    assert!(
        pump_until(TIMEOUT, || {
            !session.is_busy()
                && session.inline_entry().is_none()
                && session.has_path("Alpha")
                && !session.has_path("New Folder")
        }),
        "Rename did not commit: {:?}",
        session.tree_paths()
    );
    assert!(workspace.join("Alpha").is_dir());
    assert_eq!(session.undo_len(), 2);

    let scene = window.canvas().scene();
    assert_eq!(scene.nodes.len(), 1);
    assert_eq!(scene.nodes[0].name, "Alpha");
    render_canvas_checked(window.canvas());

    assert!(session.open_node_context_menu("Alpha"));
    assert!(session.activate_context_action("win.ctx-rename"));
    let entry = wait_for_entry(&session);
    assert_eq!(entry.text().as_str(), "Alpha");
    session.cancel_inline_entry();
    assert!(pump_until(TIMEOUT, || session.inline_entry().is_none()));
    session.close_context_menu();
    assert!(pump_until(TIMEOUT, || !session.context_menu_open()));
    assert_eq!(session.tree_paths(), vec!["Alpha".to_string()]);

    let canvas = window.canvas();
    assert!((canvas.zoom() - 1.0).abs() < 1e-9);
    assert!(gtk::prelude::WidgetExt::activate_action(window.window(), "win.zoom-in", None).is_ok());
    assert!((canvas.zoom() - 1.25).abs() < 1e-9);
    assert!(
        gtk::prelude::WidgetExt::activate_action(window.window(), "win.zoom-out", None).is_ok()
    );
    assert!((canvas.zoom() - 1.0).abs() < 1e-9);
    assert!(
        gtk::prelude::WidgetExt::activate_action(window.window(), "win.zoom-out", None).is_ok()
    );
    assert!(canvas.zoom() < 1.0);
    assert!(
        gtk::prelude::WidgetExt::activate_action(window.window(), "win.zoom-reset", None).is_ok()
    );
    assert!((canvas.zoom() - 1.0).abs() < 1e-9);

    let origin_before = canvas.view().origin;
    canvas.pan_by_screen(Point::new(37.5, -22.25));
    let origin_after = canvas.view().origin;
    assert!((origin_after.x - origin_before.x - 37.5).abs() < 1e-9);
    assert!((origin_after.y - origin_before.y + 22.25).abs() < 1e-9);
    let screen_point = Point::new(211.0, 173.0);
    let canvas_point = canvas.screen_to_canvas(screen_point);
    let roundtrip = canvas.canvas_to_screen(canvas_point);
    assert!((roundtrip.x - screen_point.x).abs() < 1e-9);
    assert!((roundtrip.y - screen_point.y).abs() < 1e-9);
    let pointer = Point::new(325.0, 240.0);
    let anchored_canvas = canvas.screen_to_canvas(pointer);
    canvas.zoom_by_factor_around_screen(pointer, 1.6);
    let anchored_screen = canvas.canvas_to_screen(anchored_canvas);
    assert!((anchored_screen.x - pointer.x).abs() < 1e-9);
    assert!((anchored_screen.y - pointer.y).abs() < 1e-9);
    assert!(
        gtk::prelude::WidgetExt::activate_action(window.window(), "win.zoom-reset", None).is_ok()
    );
    assert!((canvas.zoom() - 1.0).abs() < 1e-9);

    canvas.pan_by_screen(Point::new(500.0, -300.0));
    assert!(session.key_press(gdk::Key::Home, gdk::ModifierType::empty()));
    let bounds = canvas
        .scene()
        .bounds(&canvas.node_metrics())
        .expect("populated scene has bounds");
    let (viewport_width, viewport_height) = canvas.viewport_size();
    let bounds_center_screen = canvas.canvas_to_screen(bounds.center());
    assert!((bounds_center_screen.x - viewport_width / 2.0).abs() < 1e-6);
    assert!((bounds_center_screen.y - viewport_height / 2.0).abs() < 1e-6);
    assert!((canvas.zoom() - 1.0).abs() < 1e-9);

    assert!(session.click_path("Alpha", false));
    assert!(session.key_press(gdk::Key::c, gdk::ModifierType::CONTROL_MASK));
    assert_eq!(session.clipboard_mode(), Some(ClipboardMode::Copy));
    assert_eq!(session.cut_preview_len(), 0);
    assert!(session.key_press(gdk::Key::x, gdk::ModifierType::CONTROL_MASK));
    assert_eq!(session.clipboard_mode(), Some(ClipboardMode::Cut));
    assert_eq!(session.cut_preview_len(), 1);
    assert!(workspace.join("Alpha").is_dir());
    assert!(session.key_press(gdk::Key::Escape, gdk::ModifierType::empty()));
    assert_eq!(session.clipboard_mode(), None);
    assert_eq!(session.cut_preview_len(), 0);
    assert!(workspace.join("Alpha").is_dir());

    assert!(session.key_press(gdk::Key::c, gdk::ModifierType::CONTROL_MASK));
    session.click_empty_canvas();
    assert_eq!(session.selection_len(), 0);
    assert!(session.key_press(gdk::Key::v, gdk::ModifierType::CONTROL_MASK));
    assert!(
        pump_until(TIMEOUT, || {
            !session.is_busy() && session.has_path("Alpha (2)")
        }),
        "Paste copy did not complete: {:?}",
        session.tree_paths()
    );
    assert!(workspace.join("Alpha (2)").is_dir());
    assert_eq!(session.undo_len(), 3);
    assert!(session.key_press(gdk::Key::z, gdk::ModifierType::CONTROL_MASK));
    assert!(
        pump_until(TIMEOUT, || {
            !session.is_busy() && session.undo_len() == 2 && !session.has_path("Alpha (2)")
        }),
        "Undo of paste did not complete: {:?}",
        session.tree_paths()
    );
    assert!(workspace.join("Alpha").is_dir());

    assert!(session.click_path("Alpha", false));
    let undo_before_delete = session.undo_len();
    assert!(session.key_press(gdk::Key::Delete, gdk::ModifierType::empty()));
    assert!(
        pump_until(TIMEOUT, || find_message_dialog("Delete selected item?")
            .is_some()),
        "Delete confirmation did not open"
    );
    assert!(workspace.join("Alpha").is_dir());
    close_dialog("Delete selected item?");
    assert!(session.has_path("Alpha"));
    assert!(workspace.join("Alpha").is_dir());
    assert_eq!(session.undo_len(), undo_before_delete);
    assert!(!session.is_busy());

    window.show_preferences();
    assert!(
        pump_until(TIMEOUT, || find_preferences_window().is_some()),
        "Preferences window did not open"
    );
    let preferences = find_preferences_window().unwrap();
    let preferences_root = preferences.clone().upcast::<gtk::Widget>();
    let mut rows = collect_setting_rows(&preferences_root);
    rows.sort();
    assert_eq!(
        rows,
        vec![
            (
                "Ask before closing with unsaved items".to_string(),
                "switch"
            ),
            ("Create Downloads shortcut".to_string(), "switch"),
            ("Drag into workspace".to_string(), "combo"),
            ("Drag out of workspace".to_string(), "combo"),
            ("Workspace parent".to_string(), "entry"),
        ]
    );
    preferences.close();
    assert!(
        pump_until(TIMEOUT, || find_preferences_window().is_none()),
        "Preferences window did not close"
    );
    assert!(window.window().is_visible());

    let text_payload = "Smoke text\r\nsecond line\nno trailing newline";
    let text_candidates = ClipboardCandidates {
        text: Some(text_payload.to_string()),
        ..ClipboardCandidates::default()
    };
    assert_eq!(
        resolve_candidates(&text_candidates, None, &workspace),
        ClipboardResolution::Text(text_payload.to_string())
    );
    session.paste_clipboard_candidates(text_candidates);
    assert!(
        pump_until(TIMEOUT, || {
            !session.is_busy() && session.has_path("Pasted Text.txt") && session.undo_len() == 3
        }),
        "Synthetic text paste did not complete: {:?}",
        session.tree_paths()
    );
    assert_eq!(
        fs::read(workspace.join("Pasted Text.txt")).unwrap(),
        text_payload.as_bytes()
    );
    assert!(session.is_changed());

    let image_payload = b"\x89PNG\r\n\x1a\nsynthetic-image-payload".to_vec();
    let image_candidates = ClipboardCandidates {
        image_png: Some(image_payload.clone()),
        text: Some("ignored because image wins".to_string()),
        ..ClipboardCandidates::default()
    };
    assert_eq!(
        resolve_candidates(&image_candidates, None, &workspace),
        ClipboardResolution::Image(image_payload.clone())
    );
    session.paste_clipboard_candidates(image_candidates);
    assert!(
        pump_until(TIMEOUT, || {
            !session.is_busy() && session.has_path("Pasted Image.png") && session.undo_len() == 4
        }),
        "Synthetic image paste did not complete: {:?}",
        session.tree_paths()
    );
    assert_eq!(
        fs::read(workspace.join("Pasted Image.png")).unwrap(),
        image_payload
    );
    assert!(session.is_changed());

    let paths_before_save_cancel = session.tree_paths();
    let entries_before_save_cancel = sorted_entry_names(&workspace);
    assert!(gtk::prelude::WidgetExt::activate_action(window.window(), "win.save", None).is_ok());
    assert!(
        pump_until(TIMEOUT, || session.save_chooser_open()),
        "Save folder chooser did not open"
    );
    assert!(chooser::cancel_pending_folder_choice_for_test());
    assert!(
        pump_until(TIMEOUT, || !session.save_chooser_open()),
        "Save folder chooser did not cancel"
    );
    assert!(!window.status_error_box().is_visible());
    assert_eq!(session.tree_paths(), paths_before_save_cancel);
    assert_eq!(sorted_entry_names(&workspace), entries_before_save_cancel);
    assert_eq!(sorted_entry_names(&fixture.workspaces).len(), 1);

    assert!(session.is_changed());
    assert!(session.tree_len() > 0);
    window.window().close();
    assert!(
        pump_until(TIMEOUT, || {
            session.close_prompt_open()
                && find_message_dialog("Close with unsaved changes?").is_some()
        }),
        "Close prompt did not appear"
    );
    assert!(window.window().is_visible());
    assert!(workspace.is_dir());
    close_dialog("Close with unsaved changes?");
    assert!(
        pump_until(TIMEOUT, || !session.close_prompt_open()),
        "close prompt state did not clear"
    );
    assert!(window.window().is_visible());
    assert!(!session.is_closed());
    assert!(workspace.is_dir());

    let mut guard = 0usize;
    while session.undo_len() > 0 && guard < 12 {
        guard += 1;
        let before = session.undo_len();
        assert!(session.key_press(gdk::Key::z, gdk::ModifierType::CONTROL_MASK));
        assert!(
            pump_until(TIMEOUT, || {
                !session.is_busy() && session.undo_len() < before
            }),
            "Undo cleanup step failed with records {:?}, status {:?}",
            session.tree_paths(),
            collect_widgets(window.status_error_box().upcast_ref::<gtk::Widget>())
                .into_iter()
                .filter_map(|widget| widget.downcast::<gtk::Label>().ok())
                .map(|label| label.text().to_string())
                .collect::<Vec<_>>()
        );
    }
    assert_eq!(session.undo_len(), 0);
    assert_eq!(session.tree_len(), 0);
    assert!(!session.is_changed());
    assert!(sorted_entry_names(&workspace).is_empty());

    window.window().close();
    assert!(
        pump_until(TIMEOUT, || {
            session.is_closed() && !workspace.exists() && !window.window().is_visible()
        }),
        "clean close did not remove the workspace: workspace={} closed={}",
        workspace.exists(),
        session.is_closed()
    );
    assert!(find_message_dialog("Close with unsaved changes?").is_none());
    assert!(!window.window().is_visible());
    assert!(fixture.workspaces.is_dir());
    assert!(sorted_entry_names(&fixture.workspaces).is_empty());
    test_app.application().quit();
}

fn sorted_entry_names(path: &std::path::Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(path)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}
