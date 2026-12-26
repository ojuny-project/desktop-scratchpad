use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use adw::prelude::*;

use crate::config::{Config, DragAction};
use crate::ui::{chooser, overlay};

fn commit_config(
    parent: &impl IsA<gtk::Window>,
    config: &Rc<RefCell<Config>>,
    on_change: &Rc<dyn Fn(&Config)>,
    save_path: Option<&Path>,
    mutate: impl FnOnce(&mut Config),
) {
    let (changed, updated) = {
        let mut current = config.borrow_mut();
        let previous = current.clone();
        mutate(&mut current);
        (previous != *current, current.clone())
    };
    if !changed {
        return;
    }
    on_change(&updated);
    let result = match save_path {
        Some(path) => updated.save_to_path(path),
        None => updated.save(),
    };
    if let Err(error) = result {
        overlay::show_error_dialog(parent, "Could not save settings", &error.to_string());
    }
}

pub struct PreferencesController {
    window: adw::PreferencesWindow,
    drag_in_row: adw::ComboRow,
    drag_out_row: adw::ComboRow,
    prompt_on_close_row: adw::SwitchRow,
    downloads_link_row: adw::SwitchRow,
    workspace_parent_row: adw::EntryRow,
    workspace_parent_button: gtk::Button,
    next_launch_row: adw::ActionRow,
    config: Rc<RefCell<Config>>,
}

impl PreferencesController {
    pub fn new<F>(parent: &impl IsA<gtk::Window>, initial: Config, on_change: F) -> Self
    where
        F: Fn(&Config) + 'static,
    {
        Self::with_save_path(parent, initial, None, on_change)
    }

    pub fn with_save_path<F>(
        parent: &impl IsA<gtk::Window>,
        initial: Config,
        save_path: Option<PathBuf>,
        on_change: F,
    ) -> Self
    where
        F: Fn(&Config) + 'static,
    {
        let config = Rc::new(RefCell::new(initial.clone()));
        let on_change: Rc<dyn Fn(&Config)> = Rc::new(on_change);

        let window = adw::PreferencesWindow::builder()
            .title("Preferences")
            .transient_for(parent)
            .modal(true)
            .search_enabled(false)
            .hide_on_close(true)
            .build();

        let page = adw::PreferencesPage::new();
        page.set_title("Preferences");
        page.set_icon_name(Some("emblem-system-symbolic"));

        let drag_in_row = adw::ComboRow::new();
        drag_in_row.set_title("Drag into workspace");
        drag_in_row.set_model(Some(&gtk::StringList::new(&["Copy", "Move"])));
        drag_in_row.set_selected(if initial.drag_in == DragAction::Move {
            1
        } else {
            0
        });
        {
            let config = config.clone();
            let on_change = on_change.clone();
            let save_path = save_path.clone();
            let window_for_error = window.clone();
            drag_in_row.connect_selected_notify(move |row| {
                let action = if row.selected() == 1 {
                    DragAction::Move
                } else {
                    DragAction::Copy
                };
                commit_config(
                    &window_for_error,
                    &config,
                    &on_change,
                    save_path.as_deref(),
                    move |current| current.drag_in = action,
                );
            });
        }

        let drag_out_row = adw::ComboRow::new();
        drag_out_row.set_title("Drag out of workspace");
        drag_out_row.set_model(Some(&gtk::StringList::new(&["Copy", "Move"])));
        drag_out_row.set_selected(if initial.drag_out == DragAction::Move {
            1
        } else {
            0
        });
        {
            let config = config.clone();
            let on_change = on_change.clone();
            let save_path = save_path.clone();
            let window_for_error = window.clone();
            drag_out_row.connect_selected_notify(move |row| {
                let action = if row.selected() == 1 {
                    DragAction::Move
                } else {
                    DragAction::Copy
                };
                commit_config(
                    &window_for_error,
                    &config,
                    &on_change,
                    save_path.as_deref(),
                    move |current| current.drag_out = action,
                );
            });
        }

        let drag_group = adw::PreferencesGroup::new();
        drag_group.set_title("Drag and Drop");
        drag_group.add(&drag_in_row);
        drag_group.add(&drag_out_row);

        let prompt_on_close_row = adw::SwitchRow::new();
        prompt_on_close_row.set_title("Ask before closing with unsaved items");
        prompt_on_close_row.set_active(initial.prompt_on_close);
        {
            let config = config.clone();
            let on_change = on_change.clone();
            let save_path = save_path.clone();
            let window_for_error = window.clone();
            prompt_on_close_row.connect_active_notify(move |row| {
                let active = row.is_active();
                commit_config(
                    &window_for_error,
                    &config,
                    &on_change,
                    save_path.as_deref(),
                    move |current| current.prompt_on_close = active,
                );
            });
        }

        let closing_group = adw::PreferencesGroup::new();
        closing_group.set_title("Closing");
        closing_group.add(&prompt_on_close_row);

        let downloads_link_row = adw::SwitchRow::new();
        downloads_link_row.set_title("Create Downloads shortcut");
        downloads_link_row
            .set_subtitle("Links ~/Downloads/scratchpad-link to the workspace while running");
        downloads_link_row.set_active(initial.downloads_link);
        {
            let config = config.clone();
            let on_change = on_change.clone();
            let save_path = save_path.clone();
            let window_for_error = window.clone();
            downloads_link_row.connect_active_notify(move |row| {
                let active = row.is_active();
                commit_config(
                    &window_for_error,
                    &config,
                    &on_change,
                    save_path.as_deref(),
                    move |current| current.downloads_link = active,
                );
            });
        }

        let workspace_parent_row = adw::EntryRow::new();
        workspace_parent_row.set_title("Workspace parent");
        workspace_parent_row.set_text(initial.workspace_parent.as_deref().unwrap_or(""));
        workspace_parent_row.set_show_apply_button(true);

        let workspace_parent_button = gtk::Button::from_icon_name("folder-open-symbolic");
        workspace_parent_button.add_css_class("flat");
        workspace_parent_button.set_tooltip_text(Some("Choose workspace parent folder"));
        workspace_parent_button.update_property(&[gtk::accessible::Property::Label(
            "Choose workspace parent folder",
        )]);
        workspace_parent_row.add_suffix(&workspace_parent_button);

        let next_launch_row = adw::ActionRow::new();
        next_launch_row.set_title("Applies to the next launch");
        next_launch_row.set_subtitle("The current workspace is not moved.");

        let apply_parent: Rc<dyn Fn()> = {
            let entry = workspace_parent_row.clone();
            let config = config.clone();
            let on_change = on_change.clone();
            let save_path = save_path.clone();
            let window_for_error = window.clone();
            Rc::new(move || {
                let text = entry.text().to_string();
                let value = if text.is_empty() { None } else { Some(text) };
                commit_config(
                    &window_for_error,
                    &config,
                    &on_change,
                    save_path.as_deref(),
                    move |current| current.workspace_parent = value,
                );
            })
        };
        {
            let apply_parent = apply_parent.clone();
            workspace_parent_row.connect_apply(move |_| apply_parent());
        }
        {
            let apply_parent = apply_parent.clone();
            workspace_parent_row.connect_entry_activated(move |_| apply_parent());
        }
        {
            let entry = workspace_parent_row.clone();
            let apply_parent = apply_parent.clone();
            let window_for_choose = window.clone();
            let window_for_error = window.clone();
            workspace_parent_button.connect_clicked(move |_| {
                let current = entry.text().to_string();
                let initial_folder = if current.is_empty() {
                    None
                } else {
                    Some(PathBuf::from(current))
                };
                let entry = entry.clone();
                let apply_parent = apply_parent.clone();
                let window_for_error = window_for_error.clone();
                chooser::choose_workspace_parent(
                    &window_for_choose,
                    initial_folder.as_deref(),
                    move |choice| match choice {
                        chooser::FolderChoice::Selected(path) => {
                            entry.set_text(&path.to_string_lossy());
                            apply_parent();
                        }
                        chooser::FolderChoice::Failed(message) => {
                            overlay::show_operation_error(
                                &window_for_error,
                                "Choose workspace parent",
                                &message,
                            );
                        }
                        chooser::FolderChoice::Cancelled => {}
                    },
                );
            });
        }

        let workspace_group = adw::PreferencesGroup::new();
        workspace_group.set_title("Workspace");
        workspace_group.add(&downloads_link_row);
        workspace_group.add(&workspace_parent_row);
        workspace_group.add(&next_launch_row);

        page.add(&workspace_group);
        page.add(&drag_group);
        page.add(&closing_group);
        window.add(&page);

        Self {
            window,
            drag_in_row,
            drag_out_row,
            prompt_on_close_row,
            downloads_link_row,
            workspace_parent_row,
            workspace_parent_button,
            next_launch_row,
            config,
        }
    }

    pub fn present(&self) {
        self.window.present();
    }

    pub fn window(&self) -> &adw::PreferencesWindow {
        &self.window
    }

    pub fn config(&self) -> Config {
        self.config.borrow().clone()
    }

    pub fn drag_in_row(&self) -> &adw::ComboRow {
        &self.drag_in_row
    }

    pub fn drag_out_row(&self) -> &adw::ComboRow {
        &self.drag_out_row
    }

    pub fn prompt_on_close_row(&self) -> &adw::SwitchRow {
        &self.prompt_on_close_row
    }

    pub fn downloads_link_row(&self) -> &adw::SwitchRow {
        &self.downloads_link_row
    }

    pub fn workspace_parent_row(&self) -> &adw::EntryRow {
        &self.workspace_parent_row
    }

    pub fn workspace_parent_button(&self) -> &gtk::Button {
        &self.workspace_parent_button
    }

    pub fn next_launch_row(&self) -> &adw::ActionRow {
        &self.next_launch_row
    }
}
