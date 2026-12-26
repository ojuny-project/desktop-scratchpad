use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;

use crate::core::geometry::Point;

pub fn show_toast(overlay: &adw::ToastOverlay, message: &str) {
    let toast = adw::Toast::new(message);
    overlay.add_toast(toast);
}

pub fn show_toast_with_timeout(overlay: &adw::ToastOverlay, message: &str, timeout: u32) {
    let toast = adw::Toast::new(message);
    toast.set_timeout(timeout);
    overlay.add_toast(toast);
}

pub fn show_error_dialog(parent: &impl IsA<gtk::Window>, heading: &str, body: &str) {
    let dialog = adw::MessageDialog::new(Some(parent), Some(heading), Some(body));
    dialog.add_response("close", "Close");
    dialog.set_default_response(Some("close"));
    dialog.set_close_response("close");
    dialog.present();
}

pub fn show_properties_dialog(parent: &impl IsA<gtk::Window>, body: &str) {
    show_error_dialog(parent, "Properties", body);
}

pub fn show_operation_error(parent: &impl IsA<gtk::Window>, operation: &str, message: &str) {
    show_error_dialog(
        parent,
        "Operation failed",
        &format!("{operation}: {message}"),
    );
}

pub fn show_delete_confirmation(
    parent: &impl IsA<gtk::Window>,
    names: &[String],
    includes_non_empty_folders: bool,
    on_delete: impl Fn() + 'static,
) {
    let heading = if names.len() == 1 {
        "Delete selected item?".to_string()
    } else {
        format!("Delete {} selected items?", names.len())
    };
    let mut body = names.join("\n");
    if includes_non_empty_folders {
        if !body.is_empty() {
            body.push_str("\n\n");
        }
        body.push_str("Folders with contents include everything inside them.");
    }
    let dialog = adw::MessageDialog::new(Some(parent), Some(&heading), Some(&body));
    dialog.add_response("cancel", "Cancel");
    dialog.add_response("delete", "Delete");
    dialog.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    dialog.connect_response(None, move |_, response| {
        if response == "delete" {
            on_delete();
        }
    });
    dialog.present();
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClosePromptChoice {
    Save,
    Discard,
    Cancel,
}

pub fn show_close_prompt(
    parent: &impl IsA<gtk::Window>,
    on_choice: impl Fn(ClosePromptChoice) + 'static,
) {
    let dialog = adw::MessageDialog::new(
        Some(parent),
        Some("Close with unsaved changes?"),
        Some("The workspace has changes that have not been saved."),
    );
    dialog.add_response("cancel", "Cancel");
    dialog.add_response("discard", "Discard");
    dialog.add_response("save", "Save");
    dialog.set_response_appearance("save", adw::ResponseAppearance::Suggested);
    dialog.set_response_appearance("discard", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    dialog.connect_response(None, move |_, response| {
        let choice = match response {
            "save" => ClosePromptChoice::Save,
            "discard" => ClosePromptChoice::Discard,
            _ => ClosePromptChoice::Cancel,
        };
        on_choice(choice);
    });
    dialog.present();
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InlineEntryMode {
    NewFolder,
    NewFile,
    Rename,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InlineEntryOutcome {
    Commit(String),
    Cancel,
}

type InlineCallback = Box<dyn FnOnce(InlineEntryOutcome)>;
type InlineValidator = Rc<dyn Fn(&str) -> Result<(), String>>;

struct InlineEntryContext {
    overlay: gtk::Overlay,
    container: gtk::Box,
    entry: gtk::Entry,
    error_label: gtk::Label,
    callback: RefCell<Option<InlineCallback>>,
}

impl InlineEntryContext {
    fn finish(self: &Rc<Self>, outcome: InlineEntryOutcome) {
        let Some(callback) = self.callback.borrow_mut().take() else {
            return;
        };
        self.overlay.remove_overlay(&self.container);
        callback(outcome);
    }

    fn set_error(&self, message: &str) {
        self.error_label.set_label(message);
        self.error_label.set_visible(true);
        self.entry.add_css_class("error");
    }

    fn clear_error(&self) {
        self.error_label.set_label("");
        self.error_label.set_visible(false);
        self.entry.remove_css_class("error");
    }
}

#[derive(Clone)]
pub struct InlineEntryHandle {
    context: Rc<InlineEntryContext>,
}

impl InlineEntryHandle {
    pub fn show<V, F>(
        overlay: &gtk::Overlay,
        initial_text: &str,
        mode: InlineEntryMode,
        select_existing: bool,
        validate: V,
        on_finish: F,
    ) -> Self
    where
        V: Fn(&str) -> Result<(), String> + 'static,
        F: FnOnce(InlineEntryOutcome) + 'static,
    {
        let entry = gtk::Entry::builder().width_chars(24).build();
        entry.set_text(initial_text);

        let error_label = gtk::Label::new(None);
        error_label.set_xalign(0.0);
        error_label.set_wrap(true);
        error_label.set_max_width_chars(24);
        error_label.add_css_class("error");
        error_label.set_visible(false);

        let container = gtk::Box::new(gtk::Orientation::Vertical, 4);
        container.add_css_class("inline-entry");
        container.set_halign(gtk::Align::Start);
        container.set_valign(gtk::Align::Start);
        container.append(&entry);
        container.append(&error_label);
        overlay.add_overlay(&container);

        let context = Rc::new(InlineEntryContext {
            overlay: overlay.clone(),
            container,
            entry: entry.clone(),
            error_label,
            callback: RefCell::new(Some(Box::new(on_finish))),
        });
        let validator: InlineValidator = Rc::new(validate);

        let try_commit: Rc<dyn Fn()> = {
            let context = context.clone();
            let validator = validator.clone();
            Rc::new(move || {
                let text = context.entry.text().to_string();
                match validator(&text) {
                    Ok(()) => context.finish(InlineEntryOutcome::Commit(text)),
                    Err(message) => context.set_error(&message),
                }
            })
        };
        let cancel: Rc<dyn Fn()> = {
            let context = context.clone();
            Rc::new(move || context.finish(InlineEntryOutcome::Cancel))
        };

        {
            let try_commit = try_commit.clone();
            entry.connect_activate(move |_| try_commit());
        }
        {
            let cancel = cancel.clone();
            let key_controller = gtk::EventControllerKey::new();
            key_controller.connect_key_pressed(move |_, key, _, _| {
                if key == gtk::gdk::Key::Escape {
                    cancel();
                    glib::Propagation::Stop
                } else {
                    glib::Propagation::Proceed
                }
            });
            entry.add_controller(key_controller);
        }
        {
            let context = context.clone();
            let validator = validator.clone();
            let try_commit = try_commit.clone();
            let cancel = cancel.clone();
            let focus_controller = gtk::EventControllerFocus::new();
            focus_controller.connect_leave(move |_| {
                if context.callback.borrow().is_none() {
                    return;
                }
                let context = context.clone();
                let validator = validator.clone();
                let try_commit = try_commit.clone();
                let cancel = cancel.clone();
                glib::idle_add_local_once(move || {
                    if context.callback.borrow().is_none() {
                        return;
                    }
                    match mode {
                        InlineEntryMode::NewFolder | InlineEntryMode::NewFile => cancel(),
                        InlineEntryMode::Rename => {
                            let text = context.entry.text().to_string();
                            match validator(&text) {
                                Ok(()) => try_commit(),
                                Err(message) => {
                                    context.set_error(&message);
                                    let entry = context.entry.clone();
                                    let _ = glib::idle_add_local_once(move || {
                                        entry.grab_focus();
                                    });
                                }
                            }
                        }
                    }
                });
            });
            entry.add_controller(focus_controller);
        }
        {
            let entry = entry.clone();
            let _ = glib::idle_add_local_once(move || {
                entry.grab_focus();
                if select_existing {
                    entry.select_region(0, -1);
                } else {
                    entry.set_position(-1);
                }
            });
        }

        let handle = Self { context };
        handle.set_anchor(Point::ORIGIN, 1.0);
        handle
    }

    pub fn set_anchor(&self, screen_position: Point, zoom: f64) {
        let zoom = zoom.max(0.25);
        let x = screen_position.x.round().max(0.0) as i32;
        let y = screen_position.y.round().max(0.0) as i32;
        self.context.container.set_margin_start(x);
        self.context.container.set_margin_top(y);
        self.context
            .container
            .set_size_request((180.0 * zoom).round() as i32, -1);
    }

    pub fn set_error(&self, message: &str) {
        self.context.set_error(message);
    }

    pub fn clear_error(&self) {
        self.context.clear_error();
    }

    pub fn text(&self) -> String {
        self.context.entry.text().to_string()
    }

    pub fn entry(&self) -> &gtk::Entry {
        &self.context.entry
    }

    pub fn focus(&self) {
        let _ = self.context.entry.grab_focus();
    }

    pub fn cancel(&self) {
        self.context.finish(InlineEntryOutcome::Cancel);
    }
}

pub fn build_popover_menu(menu: &gtk::gio::Menu) -> gtk::PopoverMenu {
    gtk::PopoverMenu::from_model(Some(menu))
}

pub fn popup_menu_at(
    parent: &impl IsA<gtk::Widget>,
    actions: &(impl IsA<gtk::Widget> + IsA<gtk::gio::ActionGroup>),
    menu: &gtk::gio::Menu,
    x: f64,
    y: f64,
) -> gtk::PopoverMenu {
    let popover = build_popover_menu(menu);
    popover.set_parent(parent);
    popover.insert_action_group("win", Some(actions));
    popover.set_pointing_to(Some(&gtk::gdk::Rectangle::new(
        x.round() as i32,
        y.round() as i32,
        1,
        1,
    )));
    popover.connect_closed(|popover| popover.unparent());
    popover.popup();
    popover
}
