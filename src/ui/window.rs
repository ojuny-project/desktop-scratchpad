use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::gio;

use crate::config::{Config, ConfigWarning};
use crate::core::geometry::Point;
use crate::ui::{canvas, overlay, preferences};

type ConfigChangeHook = Rc<dyn Fn(&Config)>;
type ConfigChangeHookSlot = Rc<RefCell<Option<ConfigChangeHook>>>;
type CommandHandler = Box<dyn Fn()>;
type CommandHandlerSlot = Rc<RefCell<Option<CommandHandler>>>;

#[derive(Clone)]
pub struct MainWindow {
    window: adw::ApplicationWindow,
    canvas: canvas::Canvas,
    content_overlay: gtk::Overlay,
    toast_overlay: adw::ToastOverlay,
    header_bar: adw::HeaderBar,
    new_folder_button: gtk::Button,
    recenter_button: gtk::Button,
    zoom_out_button: gtk::Button,
    zoom_reset_button: gtk::Button,
    zoom_in_button: gtk::Button,
    copy_out_button: gtk::Button,
    save_button: gtk::Button,
    menu_button: gtk::MenuButton,
    status_revealer: gtk::Revealer,
    status_spinner: gtk::Spinner,
    status_label: gtk::Label,
    status_error_box: gtk::Box,
    status_error_label: gtk::Label,
    config: Rc<RefCell<Config>>,
    config_change_hook: ConfigChangeHookSlot,
    new_folder_handler: CommandHandlerSlot,
    copy_out_handler: CommandHandlerSlot,
    save_handler: CommandHandlerSlot,
    new_folder_action: gio::SimpleAction,
    copy_out_action: gio::SimpleAction,
    save_action: gio::SimpleAction,
    preferences_action: gio::SimpleAction,
    selection_count: Rc<Cell<usize>>,
    busy: Rc<Cell<bool>>,
    startup_warnings: Rc<RefCell<Vec<String>>>,
}

fn icon_button(icon_name: &str, tooltip: &str, action_name: &str) -> gtk::Button {
    let button = gtk::Button::from_icon_name(icon_name);
    button.add_css_class("flat");
    button.set_tooltip_text(Some(tooltip));
    button.set_action_name(Some(action_name));
    button.update_property(&[gtk::accessible::Property::Label(tooltip)]);
    button
}

fn install_action<F>(window: &adw::ApplicationWindow, name: &str, callback: F) -> gio::SimpleAction
where
    F: Fn() + 'static,
{
    let action = gio::SimpleAction::new(name, None);
    action.connect_activate(move |_, _| callback());
    window.add_action(&action);
    action
}

fn update_zoom_controls(
    zoom: f64,
    zoom_reset: &gtk::Button,
    zoom_in: &gtk::Button,
    zoom_out: &gtk::Button,
    zoom_in_action: &gio::SimpleAction,
    zoom_out_action: &gio::SimpleAction,
) {
    let view = canvas::ViewTransform::new(Point::ORIGIN, zoom);
    zoom_reset.set_label(&format!("{}%", view.percent()));
    let can_zoom_in = !view.at_max_zoom();
    let can_zoom_out = !view.at_min_zoom();
    zoom_in.set_sensitive(can_zoom_in);
    zoom_in_action.set_enabled(can_zoom_in);
    zoom_out.set_sensitive(can_zoom_out);
    zoom_out_action.set_enabled(can_zoom_out);
}

impl MainWindow {
    pub fn new(application: &adw::Application) -> Self {
        let loaded = crate::config::load();
        Self::with_config(application, loaded.config, loaded.warnings)
    }

    pub fn with_config(
        application: &adw::Application,
        config: Config,
        warnings: Vec<ConfigWarning>,
    ) -> Self {
        let config_cell = Rc::new(RefCell::new(config.clone()));
        let config_change_hook: ConfigChangeHookSlot = Rc::new(RefCell::new(None));
        let preferences_slot: Rc<RefCell<Option<preferences::PreferencesController>>> =
            Rc::new(RefCell::new(None));
        let new_folder_handler: CommandHandlerSlot = Rc::new(RefCell::new(None));
        let copy_out_handler: CommandHandlerSlot = Rc::new(RefCell::new(None));
        let save_handler: CommandHandlerSlot = Rc::new(RefCell::new(None));
        let selection_count = Rc::new(Cell::new(0usize));
        let busy = Rc::new(Cell::new(false));
        let startup_warnings = Rc::new(RefCell::new(
            warnings.iter().map(ToString::to_string).collect::<Vec<_>>(),
        ));

        let canvas = canvas::Canvas::new();
        let content_overlay = gtk::Overlay::new();
        content_overlay.set_child(Some(&canvas));
        let toast_overlay = adw::ToastOverlay::new();
        toast_overlay.set_child(Some(&content_overlay));

        let status_spinner = gtk::Spinner::new();
        status_spinner.set_visible(false);
        let status_label = gtk::Label::new(None);
        status_label.set_xalign(0.0);
        status_label.set_hexpand(true);
        status_label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        status_label.set_visible(false);

        let status_error_label = gtk::Label::new(None);
        status_error_label.set_xalign(0.0);
        status_error_label.set_hexpand(true);
        status_error_label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        status_error_label.set_css_classes(&["error"]);
        let dismiss_error_button = gtk::Button::from_icon_name("window-close-symbolic");
        dismiss_error_button.add_css_class("flat");
        dismiss_error_button.set_tooltip_text(Some("Dismiss error"));
        dismiss_error_button.update_property(&[gtk::accessible::Property::Label("Dismiss error")]);
        let status_error_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        status_error_box.set_hexpand(true);
        status_error_box.set_visible(false);
        let error_icon = gtk::Image::from_icon_name("dialog-error-symbolic");
        status_error_box.append(&error_icon);
        status_error_box.append(&status_error_label);
        status_error_box.append(&dismiss_error_button);

        let status_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        status_box.add_css_class("status-bar");
        status_box.set_margin_top(6);
        status_box.set_margin_bottom(6);
        status_box.set_margin_start(12);
        status_box.set_margin_end(12);
        status_box.append(&status_spinner);
        status_box.append(&status_label);
        status_box.append(&status_error_box);

        let status_revealer = gtk::Revealer::new();
        status_revealer.set_transition_type(gtk::RevealerTransitionType::SlideUp);
        status_revealer.set_reveal_child(false);
        status_revealer.set_child(Some(&status_box));

        {
            let error_box = status_error_box.clone();
            let label = status_label.clone();
            let revealer = status_revealer.clone();
            dismiss_error_button.connect_clicked(move |_| {
                error_box.set_visible(false);
                revealer.set_reveal_child(label.is_visible());
            });
        }

        let header_bar = adw::HeaderBar::new();
        let title_spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        title_spacer.set_can_target(false);
        header_bar.set_title_widget(Some(&title_spacer));

        let new_folder_button = icon_button(
            "folder-new-symbolic",
            "New Folder (Ctrl+Shift+N)",
            "win.new-folder",
        );
        let recenter_button =
            icon_button("zoom-fit-best-symbolic", "Recenter (Home)", "win.recenter");
        let zoom_out_button =
            icon_button("zoom-out-symbolic", "Zoom Out (Ctrl+minus)", "win.zoom-out");
        let zoom_in_button = icon_button("zoom-in-symbolic", "Zoom In (Ctrl+plus)", "win.zoom-in");

        let zoom_reset_button = gtk::Button::builder().label("100%").build();
        zoom_reset_button.add_css_class("flat");
        zoom_reset_button.set_tooltip_text(Some("Reset Zoom to 100% (Ctrl+0)"));
        zoom_reset_button.set_action_name(Some("win.zoom-reset"));
        zoom_reset_button
            .update_property(&[gtk::accessible::Property::Label("Reset Zoom to 100%")]);

        let zoom_group = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        zoom_group.add_css_class("linked");
        zoom_group.append(&zoom_out_button);
        zoom_group.append(&zoom_reset_button);
        zoom_group.append(&zoom_in_button);

        let open_workspace_button = icon_button(
            "folder-symbolic",
            "Open Workspace Folder",
            "win.open-workspace-folder",
        );

        let copy_out_button = icon_button("folder-download-symbolic", "Copy Out", "win.copy-out");
        let save_button = icon_button("document-save-symbolic", "Save (Ctrl+S)", "win.save");

        let menu_button = gtk::MenuButton::new();
        menu_button.set_icon_name("open-menu-symbolic");
        menu_button.set_primary(true);
        menu_button.set_tooltip_text(Some("Main Menu"));
        menu_button.update_property(&[gtk::accessible::Property::Label("Main Menu")]);
        let menu = gio::Menu::new();
        menu.append(Some("Preferences"), Some("win.preferences"));
        menu_button.set_menu_model(Some(&menu));

        header_bar.pack_start(&new_folder_button);
        header_bar.pack_end(&menu_button);
        header_bar.pack_end(&save_button);
        header_bar.pack_end(&copy_out_button);
        header_bar.pack_end(&zoom_group);
        header_bar.pack_end(&recenter_button);
        header_bar.pack_end(&open_workspace_button);

        let toolbar_view = adw::ToolbarView::new();
        toolbar_view.add_top_bar(&header_bar);
        toolbar_view.set_content(Some(&toast_overlay));
        toolbar_view.add_bottom_bar(&status_revealer);

        let window = adw::ApplicationWindow::builder()
            .application(application)
            .title("Desktop Scratchpad")
            .default_width(960)
            .default_height(640)
            .content(&toolbar_view)
            .build();

        let new_folder_action = install_action(&window, "new-folder", {
            let handler = new_folder_handler.clone();
            move || {
                if let Some(handler) = handler.borrow().as_ref() {
                    handler();
                }
            }
        });
        let copy_out_action = install_action(&window, "copy-out", {
            let handler = copy_out_handler.clone();
            move || {
                if let Some(handler) = handler.borrow().as_ref() {
                    handler();
                }
            }
        });
        let save_action = install_action(&window, "save", {
            let handler = save_handler.clone();
            move || {
                if let Some(handler) = handler.borrow().as_ref() {
                    handler();
                }
            }
        });
        let _recenter_action = install_action(&window, "recenter", {
            let canvas = canvas.clone();
            move || canvas.recenter()
        });
        let zoom_in_action = install_action(&window, "zoom-in", {
            let canvas = canvas.clone();
            move || canvas.zoom_in()
        });
        let zoom_out_action = install_action(&window, "zoom-out", {
            let canvas = canvas.clone();
            move || canvas.zoom_out()
        });
        let _zoom_reset_action = install_action(&window, "zoom-reset", {
            let canvas = canvas.clone();
            move || canvas.reset_zoom()
        });
        let preferences_action = install_action(&window, "preferences", {
            let window = window.clone();
            let config_cell = config_cell.clone();
            let hook = config_change_hook.clone();
            let slot = preferences_slot.clone();
            move || {
                let mut slot = slot.borrow_mut();
                if let Some(controller) = slot.as_ref() {
                    controller.present();
                    return;
                }
                let initial = config_cell.borrow().clone();
                let controller = preferences::PreferencesController::new(&window, initial, {
                    let config_cell = config_cell.clone();
                    let hook = hook.clone();
                    move |updated| {
                        *config_cell.borrow_mut() = updated.clone();
                        if let Some(hook) = hook.borrow().as_ref() {
                            hook(updated);
                        }
                    }
                });
                controller.present();
                *slot = Some(controller);
            }
        });

        {
            let zoom_reset = zoom_reset_button.clone();
            let zoom_in = zoom_in_button.clone();
            let zoom_out = zoom_out_button.clone();
            let zoom_in_action = zoom_in_action.clone();
            let zoom_out_action = zoom_out_action.clone();
            canvas.connect_zoom_changed(move |_, zoom| {
                update_zoom_controls(
                    zoom,
                    &zoom_reset,
                    &zoom_in,
                    &zoom_out,
                    &zoom_in_action,
                    &zoom_out_action,
                );
            });
        }

        update_zoom_controls(
            canvas.zoom(),
            &zoom_reset_button,
            &zoom_in_button,
            &zoom_out_button,
            &zoom_in_action,
            &zoom_out_action,
        );

        if let Some(application) = window.application() {
            application.set_accels_for_action("win.zoom-in", &["<Control>plus", "<Control>equal"]);
            application.set_accels_for_action("win.zoom-out", &["<Control>minus"]);
            application.set_accels_for_action("win.zoom-reset", &["<Control>0"]);
        }

        let main_window = Self {
            window,
            canvas,
            content_overlay,
            toast_overlay,
            header_bar,
            new_folder_button,
            recenter_button,
            zoom_out_button,
            zoom_reset_button,
            zoom_in_button,
            copy_out_button,
            save_button,
            menu_button,
            status_revealer,
            status_spinner,
            status_label,
            status_error_box,
            status_error_label,
            config: config_cell,
            config_change_hook,
            new_folder_handler,
            copy_out_handler,
            save_handler,
            new_folder_action,
            copy_out_action,
            save_action,
            preferences_action,
            selection_count,
            busy,
            startup_warnings,
        };
        main_window.refresh_command_sensitivity();
        main_window
    }

    pub fn present(&self) {
        self.window.present();
    }

    pub fn window(&self) -> &adw::ApplicationWindow {
        &self.window
    }

    pub fn canvas(&self) -> &canvas::Canvas {
        &self.canvas
    }

    pub fn content_overlay(&self) -> &gtk::Overlay {
        &self.content_overlay
    }

    pub fn toast_overlay(&self) -> &adw::ToastOverlay {
        &self.toast_overlay
    }

    pub fn header_bar(&self) -> &adw::HeaderBar {
        &self.header_bar
    }

    pub fn new_folder_button(&self) -> &gtk::Button {
        &self.new_folder_button
    }

    pub fn recenter_button(&self) -> &gtk::Button {
        &self.recenter_button
    }

    pub fn zoom_out_button(&self) -> &gtk::Button {
        &self.zoom_out_button
    }

    pub fn zoom_reset_button(&self) -> &gtk::Button {
        &self.zoom_reset_button
    }

    pub fn zoom_in_button(&self) -> &gtk::Button {
        &self.zoom_in_button
    }

    pub fn copy_out_button(&self) -> &gtk::Button {
        &self.copy_out_button
    }

    pub fn save_button(&self) -> &gtk::Button {
        &self.save_button
    }

    pub fn menu_button(&self) -> &gtk::MenuButton {
        &self.menu_button
    }

    pub fn status_revealer(&self) -> &gtk::Revealer {
        &self.status_revealer
    }

    pub fn status_spinner(&self) -> &gtk::Spinner {
        &self.status_spinner
    }

    pub fn status_label(&self) -> &gtk::Label {
        &self.status_label
    }

    pub fn status_error_box(&self) -> &gtk::Box {
        &self.status_error_box
    }

    pub fn config(&self) -> Config {
        self.config.borrow().clone()
    }

    pub fn set_config_change_hook<F: Fn(&Config) + 'static>(&self, hook: F) {
        *self.config_change_hook.borrow_mut() = Some(Rc::new(hook));
    }

    pub fn set_new_folder_handler<F: Fn() + 'static>(&self, handler: F) {
        *self.new_folder_handler.borrow_mut() = Some(Box::new(handler));
    }

    pub fn set_copy_out_handler<F: Fn() + 'static>(&self, handler: F) {
        *self.copy_out_handler.borrow_mut() = Some(Box::new(handler));
    }

    pub fn set_save_handler<F: Fn() + 'static>(&self, handler: F) {
        *self.save_handler.borrow_mut() = Some(Box::new(handler));
    }

    fn refresh_command_sensitivity(&self) {
        let busy = self.busy.get();
        let has_selection = self.selection_count.get() > 0;
        self.new_folder_button.set_sensitive(!busy);
        self.new_folder_action.set_enabled(!busy);
        let copy_out_enabled = !busy && has_selection;
        self.copy_out_button.set_sensitive(copy_out_enabled);
        self.copy_out_action.set_enabled(copy_out_enabled);
        self.save_button.set_sensitive(!busy);
        self.save_action.set_enabled(!busy);
    }

    pub fn set_selection_count(&self, count: usize) {
        self.selection_count.set(count);
        self.refresh_command_sensitivity();
    }

    pub fn set_busy(&self, busy: bool) {
        self.busy.set(busy);
        self.refresh_command_sensitivity();
    }

    pub fn set_operation(&self, operation: Option<&str>) {
        match operation {
            Some(label) => {
                self.status_spinner.set_spinning(true);
                self.status_spinner.set_visible(true);
                self.status_label.set_label(label);
                self.status_label.set_visible(true);
                self.status_revealer.set_reveal_child(true);
            }
            None => {
                self.status_spinner.set_spinning(false);
                self.status_spinner.set_visible(false);
                self.status_label.set_label("");
                self.status_label.set_visible(false);
                self.status_revealer
                    .set_reveal_child(self.status_error_box.is_visible());
            }
        }
    }

    pub fn show_status_error(&self, message: &str) {
        self.status_error_label.set_label(message);
        self.status_error_label.set_tooltip_text(Some(message));
        self.status_error_box.set_visible(true);
        self.status_revealer.set_reveal_child(true);
    }

    pub fn clear_status_error(&self) {
        self.status_error_box.set_visible(false);
        self.status_error_label.set_label("");
        self.status_revealer
            .set_reveal_child(self.status_label.is_visible());
    }

    pub fn show_toast(&self, message: &str) {
        overlay::show_toast(&self.toast_overlay, message);
    }

    pub fn show_error(&self, heading: &str, body: &str) {
        overlay::show_error_dialog(&self.window, heading, body);
    }

    pub fn show_preferences(&self) {
        self.preferences_action.activate(None);
    }

    pub fn show_startup_warnings(&self) {
        let warnings: Vec<String> = self.startup_warnings.borrow_mut().drain(..).collect();
        for warning in warnings {
            overlay::show_toast_with_timeout(&self.toast_overlay, &warning, 6);
        }
    }
}

pub fn build_window(application: &adw::Application) -> adw::ApplicationWindow {
    MainWindow::new(application).window().clone()
}
