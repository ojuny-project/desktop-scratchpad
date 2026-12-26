use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use gtk::gio;
use gtk::gio::prelude::*;
use gtk::glib;

use crate::core::tree::{resolve_within_root, PathError};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LaunchError {
    NotAbsolute(PathBuf),
    InvalidRelativePath {
        relative_path: String,
        cause: PathError,
    },
    MissingFile(PathBuf),
    NotAFile(PathBuf),
    NotADirectory(PathBuf),
    MetadataFailed {
        path: PathBuf,
        message: String,
    },
    NoHandler {
        uri: String,
        cause: String,
    },
    LaunchFailed {
        uri: String,
        cause: String,
    },
}

impl fmt::Display for LaunchError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAbsolute(path) => {
                write!(formatter, "path must be absolute: {}", path.display())
            }
            Self::InvalidRelativePath {
                relative_path,
                cause,
            } => write!(
                formatter,
                "invalid workspace path '{relative_path}': {cause}"
            ),
            Self::MissingFile(path) => {
                write!(formatter, "file does not exist: {}", path.display())
            }
            Self::NotAFile(path) => {
                write!(formatter, "path is not a file: {}", path.display())
            }
            Self::NotADirectory(path) => {
                write!(formatter, "path is not a directory: {}", path.display())
            }
            Self::MetadataFailed { path, message } => write!(
                formatter,
                "could not inspect file {}: {message}",
                path.display()
            ),
            Self::NoHandler { uri, cause } => write!(
                formatter,
                "no application is available to open {uri}: {cause}"
            ),
            Self::LaunchFailed { uri, cause } => {
                write!(formatter, "could not open {uri}: {cause}")
            }
        }
    }
}

impl std::error::Error for LaunchError {}

pub fn file_uri_for_path(path: &Path) -> Result<String, LaunchError> {
    if !path.is_absolute() {
        return Err(LaunchError::NotAbsolute(path.to_path_buf()));
    }
    Ok(gio::File::for_path(path).uri().to_string())
}

pub fn workspace_file_uri(
    workspace_root: &Path,
    relative_path: &str,
) -> Result<String, LaunchError> {
    if !workspace_root.is_absolute() {
        return Err(LaunchError::NotAbsolute(workspace_root.to_path_buf()));
    }
    let target = resolve_within_root(workspace_root, relative_path).map_err(|cause| {
        LaunchError::InvalidRelativePath {
            relative_path: relative_path.to_string(),
            cause,
        }
    })?;
    file_uri_for_path(&target)
}

pub fn launch_workspace_file(
    workspace_root: &Path,
    relative_path: &str,
) -> Result<(), LaunchError> {
    if !workspace_root.is_absolute() {
        return Err(LaunchError::NotAbsolute(workspace_root.to_path_buf()));
    }
    let target = resolve_within_root(workspace_root, relative_path).map_err(|cause| {
        LaunchError::InvalidRelativePath {
            relative_path: relative_path.to_string(),
            cause,
        }
    })?;
    let metadata = match std::fs::symlink_metadata(&target) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(LaunchError::MissingFile(target));
        }
        Err(error) => {
            return Err(LaunchError::MetadataFailed {
                path: target,
                message: error.to_string(),
            });
        }
    };
    if !metadata.file_type().is_file() {
        return Err(LaunchError::NotAFile(target));
    }
    let uri = file_uri_for_path(&target)?;
    launch_uri(&uri)
}

pub fn launch_workspace_folder(
    workspace_root: &Path,
    relative_path: &str,
) -> Result<(), LaunchError> {
    if !workspace_root.is_absolute() {
        return Err(LaunchError::NotAbsolute(workspace_root.to_path_buf()));
    }
    let target = resolve_within_root(workspace_root, relative_path).map_err(|cause| {
        LaunchError::InvalidRelativePath {
            relative_path: relative_path.to_string(),
            cause,
        }
    })?;
    let metadata = match std::fs::symlink_metadata(&target) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(LaunchError::MissingFile(target));
        }
        Err(error) => {
            return Err(LaunchError::MetadataFailed {
                path: target,
                message: error.to_string(),
            });
        }
    };
    if !metadata.is_dir() {
        return Err(LaunchError::NotADirectory(target));
    }
    let uri = file_uri_for_path(&target)?;
    launch_uri(&uri)
}

pub fn launch_folder_in_new_window(path: &Path) -> Result<(), LaunchError> {
    let uri = file_uri_for_path(path)?;
    if let Some(application) = gio::AppInfo::default_for_type("inode/directory", false) {
        let executable = application.executable();
        let program = executable
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        if let Some(arguments) = new_window_arguments(program) {
            match std::process::Command::new(&executable)
                .args(arguments)
                .arg(&uri)
                .spawn()
            {
                Ok(_) => return Ok(()),
                Err(error) => {
                    return Err(LaunchError::LaunchFailed {
                        uri,
                        cause: error.to_string(),
                    });
                }
            }
        }
    }
    launch_uri(&uri)
}

fn new_window_arguments(program: &str) -> Option<&'static [&'static str]> {
    match program {
        "nautilus" | "dolphin" | "thunar" | "nemo" => Some(&["--new-window"]),
        "pcmanfm" => Some(&["--new-win"]),
        "dfiles" => Some(&["open", "--new-window"]),
        _ => None,
    }
}

pub fn launch_uri(uri: &str) -> Result<(), LaunchError> {
    launch_uri_with(uri, |requested| {
        gio::AppInfo::launch_default_for_uri(requested, None::<&gio::AppLaunchContext>)
    })
}

fn launch_uri_with<F>(uri: &str, launch: F) -> Result<(), LaunchError>
where
    F: FnOnce(&str) -> Result<(), glib::Error>,
{
    launch(uri).map_err(|error| map_launch_error(uri, error))
}

fn map_launch_error(uri: &str, error: glib::Error) -> LaunchError {
    if error.matches(gio::IOErrorEnum::NotFound) {
        LaunchError::NoHandler {
            uri: uri.to_string(),
            cause: error.message().to_string(),
        }
    } else {
        LaunchError::LaunchFailed {
            uri: uri.to_string(),
            cause: error.to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempFixture {
        path: PathBuf,
    }

    impl TempFixture {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let unique = format!(
                "desktop-scratchpad-{label}-test-{}-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            );
            let path = std::env::temp_dir().join(unique);
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempFixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn workspace_file_uri_encodes_paths_and_rejects_invalid_relative_paths() {
        let fixture = TempFixture::new("launch-uri");
        let spaced_file = fixture.path().join("a file #1.txt");
        fs::write(&spaced_file, b"content").unwrap();
        let uri = workspace_file_uri(fixture.path(), "a file #1.txt").unwrap();
        assert_eq!(uri, gio::File::for_path(&spaced_file).uri().to_string());
        assert!(uri.starts_with("file://"));
        assert!(uri.contains("%20"));
        assert!(uri.contains("%23"));
        assert!(!uri.contains(' '));

        let nested = fixture.path().join("dir");
        fs::create_dir(&nested).unwrap();
        let unicode_file = nested.join("ünïcode.txt");
        fs::write(&unicode_file, b"content").unwrap();
        let nested_uri = workspace_file_uri(fixture.path(), "dir/ünïcode.txt").unwrap();
        assert_eq!(
            nested_uri,
            gio::File::for_path(&unicode_file).uri().to_string()
        );

        for invalid in [
            "",
            "../outside.txt",
            "/absolute.txt",
            "dir/../escape.txt",
            "a\0b",
        ] {
            assert!(matches!(
                workspace_file_uri(fixture.path(), invalid),
                Err(LaunchError::InvalidRelativePath { .. })
            ));
        }
        assert!(matches!(
            file_uri_for_path(Path::new("relative.txt")),
            Err(LaunchError::NotAbsolute(_))
        ));
        assert!(matches!(
            workspace_file_uri(Path::new("relative"), "file.txt"),
            Err(LaunchError::NotAbsolute(_))
        ));
    }

    #[test]
    fn launch_workspace_folder_rejects_missing_and_non_folder_targets() {
        let fixture = TempFixture::new("launch-folder-errors");
        let file = fixture.path().join("plain.txt");
        fs::write(&file, b"content").unwrap();
        assert!(matches!(
            launch_workspace_folder(fixture.path(), "plain.txt"),
            Err(LaunchError::NotADirectory(_))
        ));
        assert!(matches!(
            launch_workspace_folder(fixture.path(), "missing"),
            Err(LaunchError::MissingFile(_))
        ));
    }

    #[test]
    fn new_window_arguments_cover_known_file_browsers_and_skip_unknown() {
        assert_eq!(
            new_window_arguments("nautilus"),
            Some(&["--new-window"][..])
        );
        assert_eq!(new_window_arguments("dolphin"), Some(&["--new-window"][..]));
        assert_eq!(new_window_arguments("thunar"), Some(&["--new-window"][..]));
        assert_eq!(new_window_arguments("nemo"), Some(&["--new-window"][..]));
        assert_eq!(new_window_arguments("pcmanfm"), Some(&["--new-win"][..]));
        assert_eq!(
            new_window_arguments("dfiles"),
            Some(&["open", "--new-window"][..])
        );
        assert_eq!(new_window_arguments("unknown-browser"), None);
    }

    #[test]
    fn launch_workspace_file_rejects_missing_and_non_file_targets_without_launching() {
        let fixture = TempFixture::new("launch-errors");
        assert!(matches!(
            launch_workspace_file(fixture.path(), "missing.txt"),
            Err(LaunchError::MissingFile(_))
        ));
        let directory = fixture.path().join("folder");
        fs::create_dir(&directory).unwrap();
        assert!(matches!(
            launch_workspace_file(fixture.path(), "folder"),
            Err(LaunchError::NotAFile(_))
        ));
        assert!(matches!(
            launch_workspace_file(Path::new("relative"), "missing.txt"),
            Err(LaunchError::NotAbsolute(_))
        ));
        assert!(matches!(
            launch_workspace_file(fixture.path(), "../outside.txt"),
            Err(LaunchError::InvalidRelativePath { .. })
        ));
    }

    #[test]
    fn launch_error_mapping_distinguishes_missing_handler_from_launch_failure() {
        let uri = "file:///workspace/nothing.txt";
        let missing = launch_uri_with(uri, |requested| {
            assert_eq!(requested, uri);
            Err(glib::Error::new(
                gio::IOErrorEnum::NotFound,
                "no application registered",
            ))
        });
        match missing {
            Err(LaunchError::NoHandler {
                uri: reported_uri,
                cause,
            }) => {
                assert_eq!(reported_uri, uri);
                assert!(cause.contains("no application registered"));
            }
            other => panic!("unexpected launch result: {other:?}"),
        }

        let failed = launch_uri_with(uri, |_| {
            Err(glib::Error::new(gio::IOErrorEnum::Failed, "launch denied"))
        });
        match failed {
            Err(LaunchError::LaunchFailed {
                uri: reported_uri,
                cause,
            }) => {
                assert_eq!(reported_uri, uri);
                assert!(cause.contains("launch denied"));
            }
            other => panic!("unexpected launch result: {other:?}"),
        }
    }
}
