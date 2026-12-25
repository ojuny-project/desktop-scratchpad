use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use adw::prelude::*;
use gtk::gio;

use crate::ui::overlay;

type FolderCompletion = Box<dyn FnOnce(FolderChoice)>;

thread_local! {
    static PENDING_CANCEL: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
}

#[doc(hidden)]
pub fn cancel_pending_folder_choice_for_test() -> bool {
    PENDING_CANCEL.with(|slot| {
        let pending = slot.borrow_mut().take();
        if let Some(cancel) = pending {
            cancel();
            true
        } else {
            false
        }
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FolderChoice {
    Selected(PathBuf),
    Cancelled,
    Failed(String),
}

pub fn choose_folder(
    parent: &impl IsA<gtk::Window>,
    title: &str,
    accept_label: &str,
    initial_folder: Option<&Path>,
    on_result: impl FnOnce(FolderChoice) + 'static,
) {
    let dialog = gtk::FileDialog::builder()
        .title(title)
        .modal(true)
        .accept_label(accept_label)
        .build();
    if let Some(folder) = initial_folder {
        let file = gio::File::for_path(folder);
        dialog.set_initial_folder(Some(&file));
    }
    let completion: Rc<RefCell<Option<FolderCompletion>>> =
        Rc::new(RefCell::new(Some(Box::new(on_result))));
    let dialog_completion = Rc::clone(&completion);
    dialog.select_folder(Some(parent), gio::Cancellable::NONE, move |result| {
        let choice = match result {
            Ok(file) => match file.path() {
                Some(path) => FolderChoice::Selected(path),
                None => FolderChoice::Failed("The chosen folder has no local path.".to_string()),
            },
            Err(error) => {
                if error.matches(gtk::DialogError::Cancelled)
                    || error.matches(gtk::DialogError::Dismissed)
                    || error.matches(gio::IOErrorEnum::Cancelled)
                {
                    FolderChoice::Cancelled
                } else {
                    FolderChoice::Failed(error.to_string())
                }
            }
        };
        if let Some(on_result) = dialog_completion.borrow_mut().take() {
            on_result(choice);
        }
    });
    PENDING_CANCEL.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move || {
            if let Some(on_result) = completion.borrow_mut().take() {
                on_result(FolderChoice::Cancelled);
            }
        }));
    });
}

pub fn choose_save_folder(
    parent: &impl IsA<gtk::Window>,
    on_result: impl FnOnce(FolderChoice) + 'static,
) {
    choose_folder(parent, "Save workspace to folder", "Save", None, on_result);
}

pub fn choose_copy_out_folder(
    parent: &impl IsA<gtk::Window>,
    on_result: impl FnOnce(FolderChoice) + 'static,
) {
    choose_folder(parent, "Copy Out to folder", "Copy", None, on_result);
}

pub fn choose_workspace_parent(
    parent: &impl IsA<gtk::Window>,
    initial_folder: Option<&Path>,
    on_result: impl FnOnce(FolderChoice) + 'static,
) {
    choose_folder(
        parent,
        "Choose workspace parent",
        "Select",
        initial_folder,
        on_result,
    );
}

pub fn validate_destination(workspace_root: &Path, destination: &Path) -> Result<PathBuf, String> {
    if !destination.is_absolute() {
        return Err("The destination must be an absolute path.".to_string());
    }
    let canonical_root = std::fs::canonicalize(workspace_root)
        .map_err(|error| format!("Could not resolve workspace root: {error}"))?;
    let canonical_destination = std::fs::canonicalize(destination)
        .map_err(|error| format!("Could not resolve destination folder: {error}"))?;
    if canonical_destination == canonical_root || canonical_destination.starts_with(&canonical_root)
    {
        return Err("The destination may not be the workspace root or inside it.".to_string());
    }
    let metadata = std::fs::metadata(&canonical_destination)
        .map_err(|error| format!("Could not inspect destination folder: {error}"))?;
    if !metadata.is_dir() {
        return Err("The destination is not a folder.".to_string());
    }
    Ok(canonical_destination)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictChoice {
    Replace,
    Cancel,
}

pub fn show_conflict_dialog(
    parent: &impl IsA<gtk::Window>,
    title: &str,
    conflicts: &[String],
    file_folder_conflicts: &[String],
    on_choice: impl Fn(ConflictChoice) + 'static,
) {
    if !file_folder_conflicts.is_empty() {
        let body = format!(
            "{}\n\nA file cannot replace a folder and a folder cannot replace a file. No entries were replaced.",
            file_folder_conflicts.join("\n")
        );
        overlay::show_error_dialog(parent, "Cannot replace conflicting entries", &body);
        on_choice(ConflictChoice::Cancel);
        return;
    }
    if conflicts.is_empty() {
        on_choice(ConflictChoice::Replace);
        return;
    }
    let body = format!("{}\n\nReplace existing entries?", conflicts.join("\n"));
    let dialog = adw::MessageDialog::new(Some(parent), Some(title), Some(&body));
    dialog.add_response("cancel", "Cancel");
    dialog.add_response("replace", "Replace");
    dialog.set_response_appearance("replace", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    dialog.connect_response(None, move |_, response| {
        on_choice(if response == "replace" {
            ConflictChoice::Replace
        } else {
            ConflictChoice::Cancel
        });
    });
    dialog.present();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempFixture {
        path: PathBuf,
    }

    impl TempFixture {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let unique = format!(
                "desktop-scratchpad-chooser-{label}-{}-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            );
            let path = std::env::temp_dir().join(unique);
            std::fs::create_dir_all(&path).unwrap();
            Self { path }
        }
    }

    impl Drop for TempFixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn validate_destination_rejects_workspace_and_descendants() {
        let fixture = TempFixture::new("destination");
        let workspace = fixture.path.join("workspace");
        let inside = workspace.join("inside");
        let outside = fixture.path.join("outside");
        std::fs::create_dir_all(&inside).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        assert!(validate_destination(&workspace, &workspace).is_err());
        assert!(validate_destination(&workspace, &inside).is_err());
        assert_eq!(
            validate_destination(&workspace, &outside).unwrap(),
            std::fs::canonicalize(&outside).unwrap()
        );
    }
}
