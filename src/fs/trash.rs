use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use gtk::gio;
use gtk::gio::prelude::*;
use gtk::glib;

use crate::core::undo::{TrashAvailability, TrashRestoreHandle};
use crate::fs::jobs::{CancellationToken, JobError, TrashEntry};

const TRASH_INFO_HEADER: &str = "[Trash Info]";
const TRASH_INFO_SUFFIX: &str = ".trashinfo";
const DELETION_TIME_TOLERANCE_SECONDS: i64 = 2;
const INFO_FILE_MODE: u32 = 0o600;
pub const SESSION_TRASH_DIR_NAME: &str = ".desktop-scratchpad-trash";

unsafe extern "C" {
    fn geteuid() -> u32;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TrashIdentification {
    Identified,
    MissingInfo,
    MissingTrashFile {
        info_path: PathBuf,
        trash_path: PathBuf,
    },
    InvalidMetadata {
        info_path: PathBuf,
        message: String,
    },
    DeletionTimeMismatch {
        info_path: PathBuf,
        deletion_date: String,
    },
    Ambiguous {
        candidates: Vec<PathBuf>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrashEntryRecord {
    pub original_path: PathBuf,
    pub trash_path: Option<PathBuf>,
    pub info_path: Option<PathBuf>,
    pub restorable: bool,
    pub identification: TrashIdentification,
}

impl TrashEntryRecord {
    pub fn handle(&self) -> Option<TrashRestoreHandle> {
        if !self.restorable {
            return None;
        }
        Some(TrashRestoreHandle {
            original_path: self.original_path.clone(),
            trash_path: self.trash_path.clone()?,
            info_path: self.info_path.clone(),
        })
    }

    pub fn job_entry(&self) -> Option<TrashEntry> {
        let handle = self.handle()?;
        Some(TrashEntry {
            original_path: handle.original_path,
            trash_path: handle.trash_path,
            info_path: handle.info_path,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrashOutcome {
    pub entries: Vec<TrashEntryRecord>,
}

impl TrashOutcome {
    pub fn is_fully_restorable(&self) -> bool {
        self.entries.iter().all(|entry| entry.restorable)
    }

    pub fn handles(&self) -> Vec<Option<TrashRestoreHandle>> {
        self.entries.iter().map(TrashEntryRecord::handle).collect()
    }

    pub fn job_entries(&self) -> Vec<TrashEntry> {
        self.entries
            .iter()
            .filter_map(TrashEntryRecord::job_entry)
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TrashDirectorySnapshot {
    trash_dir: PathBuf,
    info_names: BTreeSet<OsString>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrashSnapshot {
    captured_at: SystemTime,
    directories: Vec<TrashDirectorySnapshot>,
}

impl TrashSnapshot {
    pub fn capture(paths: &[PathBuf]) -> Result<Self, TrashError> {
        TrashAdapter::new().snapshot(paths)
    }

    pub fn captured_at(&self) -> SystemTime {
        self.captured_at
    }

    pub fn trash_dirs(&self) -> Vec<PathBuf> {
        self.directories
            .iter()
            .map(|directory| directory.trash_dir.clone())
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TrashError {
    EmptyPaths,
    NotAbsolute(PathBuf),
    InvalidPath {
        path: PathBuf,
        message: String,
    },
    DuplicatePath(PathBuf),
    SourceMissing(PathBuf),
    InspectFailed {
        path: PathBuf,
        message: String,
    },
    SnapshotFailed {
        path: PathBuf,
        message: String,
    },
    Cancelled,
    TrashFailed {
        path: PathBuf,
        message: String,
    },
    TrashRollbackFailed {
        original: String,
        failures: Vec<String>,
    },
    EmptyRestoreEntries,
    DuplicateRestorePath(PathBuf),
    DuplicateTrashPath(PathBuf),
    OriginalPathOccupied(PathBuf),
    OriginalParentMissing(PathBuf),
    OriginalParentNotDirectory(PathBuf),
    TrashFileMissing {
        original_path: PathBuf,
        trash_path: PathBuf,
    },
    TrashMetadataMissing {
        original_path: PathBuf,
        info_path: Option<PathBuf>,
    },
    TrashMetadataNameMismatch {
        info_path: PathBuf,
        trash_path: PathBuf,
    },
    TrashMetadataMismatch {
        info_path: PathBuf,
        expected_path: PathBuf,
        actual_path: PathBuf,
    },
    TrashMetadataInvalid {
        info_path: PathBuf,
        message: String,
    },
    RestoreMoveFailed {
        original_path: PathBuf,
        trash_path: PathBuf,
        message: String,
    },
    MetadataCleanupFailed {
        info_path: PathBuf,
        message: String,
    },
    RestoreRollbackFailed {
        original: String,
        failures: Vec<String>,
    },
}

impl TrashError {
    pub fn is_cancelled(&self) -> bool {
        matches!(self, Self::Cancelled)
    }
}

impl fmt::Display for TrashError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyPaths => formatter.write_str("no entries were selected for trash"),
            Self::NotAbsolute(path) => {
                write!(formatter, "path must be absolute: {}", path.display())
            }
            Self::InvalidPath { path, message } => {
                write!(
                    formatter,
                    "invalid trash path {}: {message}",
                    path.display()
                )
            }
            Self::DuplicatePath(path) => {
                write!(
                    formatter,
                    "path is listed twice for trash: {}",
                    path.display()
                )
            }
            Self::SourceMissing(path) => {
                write!(formatter, "source does not exist: {}", path.display())
            }
            Self::InspectFailed { path, message } => {
                write!(formatter, "could not inspect {}: {message}", path.display())
            }
            Self::SnapshotFailed { path, message } => write!(
                formatter,
                "could not snapshot trash metadata directory {}: {message}",
                path.display()
            ),
            Self::Cancelled => formatter.write_str("operation canceled"),
            Self::TrashFailed { path, message } => {
                write!(
                    formatter,
                    "could not move {} to trash: {message}",
                    path.display()
                )
            }
            Self::TrashRollbackFailed { original, failures } => write!(
                formatter,
                "{original}; rollback failed: {}",
                failures.join("; ")
            ),
            Self::EmptyRestoreEntries => {
                formatter.write_str("no trash entries were selected for restore")
            }
            Self::DuplicateRestorePath(path) => {
                write!(
                    formatter,
                    "restore path is listed twice: {}",
                    path.display()
                )
            }
            Self::DuplicateTrashPath(path) => {
                write!(formatter, "trash entry is listed twice: {}", path.display())
            }
            Self::OriginalPathOccupied(path) => {
                write!(formatter, "restore path is occupied: {}", path.display())
            }
            Self::OriginalParentMissing(path) => {
                write!(
                    formatter,
                    "restore parent does not exist: {}",
                    path.display()
                )
            }
            Self::OriginalParentNotDirectory(path) => {
                write!(
                    formatter,
                    "restore parent is not a directory: {}",
                    path.display()
                )
            }
            Self::TrashFileMissing {
                original_path,
                trash_path,
            } => write!(
                formatter,
                "trash file for {} is missing: {}",
                original_path.display(),
                trash_path.display()
            ),
            Self::TrashMetadataMissing {
                original_path,
                info_path,
            } => match info_path {
                Some(path) => write!(
                    formatter,
                    "trash metadata for {} is missing: {}",
                    original_path.display(),
                    path.display()
                ),
                None => write!(
                    formatter,
                    "trash metadata path for {} was not recorded",
                    original_path.display()
                ),
            },
            Self::TrashMetadataNameMismatch {
                info_path,
                trash_path,
            } => write!(
                formatter,
                "trash metadata {} does not match trash file {}",
                info_path.display(),
                trash_path.display()
            ),
            Self::TrashMetadataMismatch {
                info_path,
                expected_path,
                actual_path,
            } => write!(
                formatter,
                "trash metadata {} describes {}, expected {}",
                info_path.display(),
                actual_path.display(),
                expected_path.display()
            ),
            Self::TrashMetadataInvalid { info_path, message } => write!(
                formatter,
                "invalid trash metadata {}: {message}",
                info_path.display()
            ),
            Self::RestoreMoveFailed {
                original_path,
                trash_path,
                message,
            } => write!(
                formatter,
                "could not restore {} from {}: {message}",
                original_path.display(),
                trash_path.display()
            ),
            Self::MetadataCleanupFailed { info_path, message } => write!(
                formatter,
                "could not remove trash metadata {}: {message}",
                info_path.display()
            ),
            Self::RestoreRollbackFailed { original, failures } => write!(
                formatter,
                "{original}; rollback failed: {}",
                failures.join("; ")
            ),
        }
    }
}

impl std::error::Error for TrashError {}

impl From<TrashError> for JobError {
    fn from(error: TrashError) -> Self {
        if error.is_cancelled() {
            JobError::cancelled()
        } else {
            JobError::new(error.to_string())
        }
    }
}

#[derive(Clone, Debug)]
pub struct TrashAdapter {
    home_trash_dir: PathBuf,
    fallback_trash_dir: Option<PathBuf>,
}

impl Default for TrashAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl TrashAdapter {
    pub fn new() -> Self {
        Self {
            home_trash_dir: glib::user_data_dir().join("Trash"),
            fallback_trash_dir: None,
        }
    }

    pub fn new_with_fallback(fallback_trash_dir: impl Into<PathBuf>) -> Self {
        Self {
            home_trash_dir: glib::user_data_dir().join("Trash"),
            fallback_trash_dir: Some(fallback_trash_dir.into()),
        }
    }

    pub fn home_trash_dir(&self) -> &Path {
        &self.home_trash_dir
    }

    pub fn fallback_trash_dir(&self) -> Option<&Path> {
        self.fallback_trash_dir.as_deref()
    }

    pub fn snapshot(&self, paths: &[PathBuf]) -> Result<TrashSnapshot, TrashError> {
        let mut directories = Vec::new();
        for trash_dir in self.candidate_trash_dirs(paths) {
            let info_dir = trash_dir.join("info");
            let info_names = read_info_names(&info_dir)?;
            directories.push(TrashDirectorySnapshot {
                trash_dir,
                info_names,
            });
        }
        Ok(TrashSnapshot {
            captured_at: SystemTime::now(),
            directories,
        })
    }

    pub fn trash_paths(
        &self,
        paths: &[PathBuf],
        cancellation: &CancellationToken,
    ) -> Result<TrashOutcome, TrashError> {
        check_cancel(cancellation)?;
        if paths.is_empty() {
            return Err(TrashError::EmptyPaths);
        }
        let mut seen_paths = BTreeSet::new();
        for path in paths {
            validate_trash_source(path)?;
            if !seen_paths.insert(path.clone()) {
                return Err(TrashError::DuplicatePath(path.clone()));
            }
        }
        let snapshot = self.snapshot(paths)?;
        let started = SystemTime::now();
        let mut trashed_paths = Vec::with_capacity(paths.len());
        let operation = (|| -> Result<(), TrashError> {
            for path in paths {
                check_cancel(cancellation)?;
                self.trash_single(path, cancellation)?;
                trashed_paths.push(path.clone());
            }
            Ok(())
        })();
        if let Err(primary) = operation {
            let finished = SystemTime::now();
            let records = self.identify_new_entries(&snapshot, &trashed_paths, started, finished);
            let mut failures = Vec::new();
            for (path, record) in trashed_paths.iter().zip(records.iter()) {
                match record.handle() {
                    Some(handle) => {
                        if let Err(error) = self.restore_single(&handle, &CancellationToken::new())
                        {
                            failures.push(format!("{}: {error}", path.display()));
                        }
                    }
                    None => failures.push(format!(
                        "{}: trashed entry could not be identified for rollback",
                        path.display()
                    )),
                }
            }
            if failures.is_empty() {
                return Err(primary);
            }
            return Err(TrashError::TrashRollbackFailed {
                original: primary.to_string(),
                failures,
            });
        }
        let finished = SystemTime::now();
        let entries = self.identify_new_entries(&snapshot, paths, started, finished);
        Ok(TrashOutcome { entries })
    }

    pub fn validate_restore(&self, handle: &TrashRestoreHandle) -> Result<(), TrashError> {
        self.validate_restore_handle(handle).map(|_| ())
    }

    pub fn restore_entry(
        &self,
        handle: &TrashRestoreHandle,
        cancellation: &CancellationToken,
    ) -> Result<(), TrashError> {
        self.restore_entries(std::slice::from_ref(handle), cancellation)
    }

    pub fn restore_entries(
        &self,
        handles: &[TrashRestoreHandle],
        cancellation: &CancellationToken,
    ) -> Result<(), TrashError> {
        check_cancel(cancellation)?;
        if handles.is_empty() {
            return Err(TrashError::EmptyRestoreEntries);
        }
        let mut validated = Vec::with_capacity(handles.len());
        let mut seen_original_paths = BTreeSet::new();
        let mut seen_trash_paths = BTreeSet::new();
        for handle in handles {
            check_cancel(cancellation)?;
            let item = self.validate_restore_handle(handle)?;
            if !seen_original_paths.insert(handle.original_path.clone()) {
                return Err(TrashError::DuplicateRestorePath(
                    handle.original_path.clone(),
                ));
            }
            if !seen_trash_paths.insert(handle.trash_path.clone()) {
                return Err(TrashError::DuplicateTrashPath(handle.trash_path.clone()));
            }
            validated.push(item);
        }
        check_cancel(cancellation)?;
        let mut completed = Vec::new();
        for item in validated {
            if let Err(error) = check_cancel(cancellation) {
                let failures = self.rollback_completed(&completed);
                return Err(if failures.is_empty() {
                    error
                } else {
                    TrashError::RestoreRollbackFailed {
                        original: error.to_string(),
                        failures,
                    }
                });
            }
            match self.perform_restore(item, cancellation) {
                Ok(backup) => completed.push(backup),
                Err(error) => {
                    let failures = self.rollback_completed(&completed);
                    return Err(if failures.is_empty() {
                        error
                    } else {
                        TrashError::RestoreRollbackFailed {
                            original: error.to_string(),
                            failures,
                        }
                    });
                }
            }
        }
        Ok(())
    }

    pub fn restore_job_entries(
        &self,
        entries: &[TrashEntry],
        cancellation: &CancellationToken,
    ) -> Result<(), TrashError> {
        let handles: Vec<TrashRestoreHandle> = entries
            .iter()
            .map(|entry| TrashRestoreHandle {
                original_path: entry.original_path.clone(),
                trash_path: entry.trash_path.clone(),
                info_path: entry.info_path.clone(),
            })
            .collect();
        self.restore_entries(&handles, cancellation)
    }

    fn trash_single(
        &self,
        path: &Path,
        cancellation: &CancellationToken,
    ) -> Result<(), TrashError> {
        check_cancel(cancellation)?;
        let cancellable = gio_cancellable(cancellation);
        match gio::File::for_path(path).trash(Some(&cancellable)) {
            Ok(()) => Ok(()),
            Err(error) if is_cancelled_error(&error) || cancellation.is_cancelled() => {
                Err(TrashError::Cancelled)
            }
            Err(error) => {
                if let Some(fallback_root) = self.fallback_trash_dir.as_deref() {
                    self.trash_into_fallback(path, fallback_root, cancellation)
                        .map_err(|fallback_error| TrashError::TrashFailed {
                            path: path.to_path_buf(),
                            message: format!(
                                "{error}; session trash fallback failed: {fallback_error}"
                            ),
                        })
                } else {
                    Err(TrashError::TrashFailed {
                        path: path.to_path_buf(),
                        message: error.to_string(),
                    })
                }
            }
        }
    }

    fn trash_into_fallback(
        &self,
        path: &Path,
        trash_dir: &Path,
        cancellation: &CancellationToken,
    ) -> Result<(), String> {
        check_cancel(cancellation).map_err(|error| error.to_string())?;
        let files_dir = trash_dir.join("files");
        let info_dir = trash_dir.join("info");
        fs::create_dir_all(&files_dir).map_err(|error| error.to_string())?;
        fs::create_dir_all(&info_dir).map_err(|error| error.to_string())?;
        let base_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("trashed-entry");
        let encoded = glib::uri_escape_string(path.to_string_lossy().as_ref(), Some("/"), true);
        let deletion_date = current_deletion_date();
        let contents =
            format!("{TRASH_INFO_HEADER}\nPath={encoded}\nDeletionDate={deletion_date}\n");
        for attempt in 0..10_000usize {
            check_cancel(cancellation).map_err(|error| error.to_string())?;
            let candidate = if attempt == 0 {
                base_name.to_string()
            } else {
                format!("{base_name}.{attempt}")
            };
            let trash_path = files_dir.join(&candidate);
            let info_path = info_dir.join(format!("{candidate}{TRASH_INFO_SUFFIX}"));
            if trash_path.exists() || info_path.exists() {
                continue;
            }
            let mut info_file = match OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(INFO_FILE_MODE)
                .open(&info_path)
            {
                Ok(file) => file,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error.to_string()),
            };
            if let Err(error) = info_file.write_all(contents.as_bytes()) {
                let _ = fs::remove_file(&info_path);
                return Err(error.to_string());
            }
            drop(info_file);
            let cancellable = gio_cancellable(cancellation);
            match gio_move(path, &trash_path, Some(&cancellable)) {
                Ok(()) => return Ok(()),
                Err(error) => {
                    let _ = fs::remove_file(&info_path);
                    if is_cancelled_error(&error) || cancellation.is_cancelled() {
                        return Err(TrashError::Cancelled.to_string());
                    }
                    return Err(error.to_string());
                }
            }
        }
        Err("could not find an unused session trash name".to_string())
    }

    fn candidate_trash_dirs(&self, paths: &[PathBuf]) -> Vec<PathBuf> {
        let mut directories = vec![self.home_trash_dir.clone()];
        if let Some(fallback) = &self.fallback_trash_dir {
            directories.push(fallback.clone());
        }
        let uid = unsafe { geteuid() };
        for path in paths {
            if !path.is_absolute() {
                continue;
            }
            if let Some(mount_point) = mount_point_for(path) {
                directories.push(mount_point.join(".Trash").join(uid.to_string()));
                directories.push(mount_point.join(format!(".Trash-{uid}")));
            }
        }
        let mut unique = Vec::new();
        for directory in directories {
            if !unique.contains(&directory) {
                unique.push(directory);
            }
        }
        unique
    }

    fn identify_new_entries(
        &self,
        snapshot: &TrashSnapshot,
        original_paths: &[PathBuf],
        started: SystemTime,
        finished: SystemTime,
    ) -> Vec<TrashEntryRecord> {
        let new_entries = collect_new_trash_infos(snapshot);
        let started_seconds = unix_seconds(started);
        let finished_seconds = unix_seconds(finished);
        original_paths
            .iter()
            .map(|original_path| {
                identify_entry(
                    original_path,
                    &new_entries,
                    started_seconds,
                    finished_seconds,
                )
            })
            .collect()
    }

    fn validate_restore_handle(
        &self,
        handle: &TrashRestoreHandle,
    ) -> Result<ValidatedRestore, TrashError> {
        validate_path_shape(&handle.original_path)?;
        match fs::symlink_metadata(&handle.original_path) {
            Ok(_) => {
                return Err(TrashError::OriginalPathOccupied(
                    handle.original_path.clone(),
                ))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(TrashError::InspectFailed {
                    path: handle.original_path.clone(),
                    message: error.to_string(),
                });
            }
        }
        let parent = handle
            .original_path
            .parent()
            .ok_or_else(|| TrashError::InvalidPath {
                path: handle.original_path.clone(),
                message: "original path has no parent".to_string(),
            })?;
        match fs::symlink_metadata(parent) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => {
                return Err(TrashError::OriginalParentNotDirectory(parent.to_path_buf()));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(TrashError::OriginalParentMissing(parent.to_path_buf()));
            }
            Err(error) => {
                return Err(TrashError::InspectFailed {
                    path: parent.to_path_buf(),
                    message: error.to_string(),
                });
            }
        }
        self.inspect_trash_handle(handle)
    }

    fn inspect_trash_handle(
        &self,
        handle: &TrashRestoreHandle,
    ) -> Result<ValidatedRestore, TrashError> {
        match fs::symlink_metadata(&handle.trash_path) {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(TrashError::TrashFileMissing {
                    original_path: handle.original_path.clone(),
                    trash_path: handle.trash_path.clone(),
                });
            }
            Err(error) => {
                return Err(TrashError::InspectFailed {
                    path: handle.trash_path.clone(),
                    message: error.to_string(),
                });
            }
        }
        let info_path =
            handle
                .info_path
                .as_ref()
                .ok_or_else(|| TrashError::TrashMetadataMissing {
                    original_path: handle.original_path.clone(),
                    info_path: None,
                })?;
        match fs::symlink_metadata(info_path) {
            Ok(metadata) if metadata.is_file() => {}
            Ok(_) => {
                return Err(TrashError::TrashMetadataInvalid {
                    info_path: info_path.clone(),
                    message: "trash metadata is not a regular file".to_string(),
                });
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(TrashError::TrashMetadataMissing {
                    original_path: handle.original_path.clone(),
                    info_path: Some(info_path.clone()),
                });
            }
            Err(error) => {
                return Err(TrashError::InspectFailed {
                    path: info_path.clone(),
                    message: error.to_string(),
                });
            }
        }
        let info_name = info_path
            .file_name()
            .ok_or_else(|| TrashError::TrashMetadataInvalid {
                info_path: info_path.clone(),
                message: "trash metadata has no file name".to_string(),
            })?;
        if !is_trash_info_name(info_name) {
            return Err(TrashError::TrashMetadataInvalid {
                info_path: info_path.clone(),
                message: "trash metadata does not use the .trashinfo suffix".to_string(),
            });
        }
        let trash_name =
            handle
                .trash_path
                .file_name()
                .ok_or_else(|| TrashError::TrashMetadataNameMismatch {
                    info_path: info_path.clone(),
                    trash_path: handle.trash_path.clone(),
                })?;
        let info_stem = Path::new(info_name).file_stem().ok_or_else(|| {
            TrashError::TrashMetadataNameMismatch {
                info_path: info_path.clone(),
                trash_path: handle.trash_path.clone(),
            }
        })?;
        if info_stem != trash_name {
            return Err(TrashError::TrashMetadataNameMismatch {
                info_path: info_path.clone(),
                trash_path: handle.trash_path.clone(),
            });
        }
        let (metadata, info_bytes) = read_and_parse_trash_info(info_path).map_err(|message| {
            TrashError::TrashMetadataInvalid {
                info_path: info_path.clone(),
                message,
            }
        })?;
        if metadata.original_path != handle.original_path {
            return Err(TrashError::TrashMetadataMismatch {
                info_path: info_path.clone(),
                expected_path: handle.original_path.clone(),
                actual_path: metadata.original_path,
            });
        }
        Ok(ValidatedRestore {
            handle: handle.clone(),
            info_bytes,
        })
    }

    fn perform_restore(
        &self,
        validated: ValidatedRestore,
        cancellation: &CancellationToken,
    ) -> Result<RestoredBackup, TrashError> {
        check_cancel(cancellation)?;
        let cancellable = gio_cancellable(cancellation);
        if let Err(error) = gio_move(
            &validated.handle.trash_path,
            &validated.handle.original_path,
            Some(&cancellable),
        ) {
            if is_cancelled_error(&error) || cancellation.is_cancelled() {
                return Err(TrashError::Cancelled);
            }
            return Err(TrashError::RestoreMoveFailed {
                original_path: validated.handle.original_path.clone(),
                trash_path: validated.handle.trash_path.clone(),
                message: error.to_string(),
            });
        }
        let info_path = validated.handle.info_path.as_ref().ok_or_else(|| {
            TrashError::TrashMetadataMissing {
                original_path: validated.handle.original_path.clone(),
                info_path: None,
            }
        })?;
        let delete_cancellable = gio_cancellable(cancellation);
        if let Err(error) = gio::File::for_path(info_path).delete(Some(&delete_cancellable)) {
            let cleanup_error = if is_cancelled_error(&error) || cancellation.is_cancelled() {
                TrashError::Cancelled
            } else {
                TrashError::MetadataCleanupFailed {
                    info_path: info_path.clone(),
                    message: error.to_string(),
                }
            };
            match gio_move(
                &validated.handle.original_path,
                &validated.handle.trash_path,
                None,
            ) {
                Ok(()) => return Err(cleanup_error),
                Err(rollback_error) => {
                    return Err(TrashError::RestoreRollbackFailed {
                        original: cleanup_error.to_string(),
                        failures: vec![format!(
                            "could not return {} to {}: {rollback_error}",
                            validated.handle.original_path.display(),
                            validated.handle.trash_path.display()
                        )],
                    });
                }
            }
        }
        Ok(RestoredBackup {
            handle: validated.handle,
            info_bytes: validated.info_bytes,
        })
    }

    fn rollback_completed(&self, completed: &[RestoredBackup]) -> Vec<String> {
        let mut failures = Vec::new();
        for backup in completed.iter().rev() {
            let handle = &backup.handle;
            if let Err(error) = gio_move(&handle.original_path, &handle.trash_path, None) {
                failures.push(format!(
                    "could not move {} back to {}: {error}",
                    handle.original_path.display(),
                    handle.trash_path.display()
                ));
                continue;
            }
            if let Some(info_path) = &handle.info_path {
                if let Err(error) = recreate_info_file(info_path, &backup.info_bytes) {
                    failures.push(format!(
                        "could not restore trash metadata {}: {error}",
                        info_path.display()
                    ));
                }
            }
        }
        failures
    }

    fn restore_single(
        &self,
        handle: &TrashRestoreHandle,
        cancellation: &CancellationToken,
    ) -> Result<(), TrashError> {
        let validated = self.validate_restore_handle(handle)?;
        self.perform_restore(validated, cancellation).map(|_| ())
    }
}

impl TrashAvailability for TrashAdapter {
    fn is_available(&self, handle: &TrashRestoreHandle) -> bool {
        self.inspect_trash_handle(handle).is_ok()
    }
}

struct ValidatedRestore {
    handle: TrashRestoreHandle,
    info_bytes: Vec<u8>,
}

struct RestoredBackup {
    handle: TrashRestoreHandle,
    info_bytes: Vec<u8>,
}

struct TrashInfo {
    original_path: PathBuf,
    deletion_date: String,
}

struct NewTrashInfo {
    info_path: PathBuf,
    trash_path: PathBuf,
    parsed: Result<TrashInfo, String>,
}

fn identify_entry(
    original_path: &Path,
    new_entries: &[NewTrashInfo],
    started_seconds: i64,
    finished_seconds: i64,
) -> TrashEntryRecord {
    let matching: Vec<&NewTrashInfo> = new_entries
        .iter()
        .filter(|entry| {
            matches!(
                &entry.parsed,
                Ok(metadata) if metadata.original_path == original_path
            )
        })
        .collect();
    if matching.is_empty() {
        return TrashEntryRecord {
            original_path: original_path.to_path_buf(),
            trash_path: None,
            info_path: None,
            restorable: false,
            identification: TrashIdentification::MissingInfo,
        };
    }
    if matching.len() > 1 {
        return TrashEntryRecord {
            original_path: original_path.to_path_buf(),
            trash_path: None,
            info_path: None,
            restorable: false,
            identification: TrashIdentification::Ambiguous {
                candidates: matching
                    .iter()
                    .map(|entry| entry.info_path.clone())
                    .collect(),
            },
        };
    }
    let candidate = matching[0];
    let metadata = match &candidate.parsed {
        Ok(metadata) => metadata,
        Err(message) => {
            return TrashEntryRecord {
                original_path: original_path.to_path_buf(),
                trash_path: None,
                info_path: Some(candidate.info_path.clone()),
                restorable: false,
                identification: TrashIdentification::InvalidMetadata {
                    info_path: candidate.info_path.clone(),
                    message: message.clone(),
                },
            };
        }
    };
    match deletion_time_matches(&metadata.deletion_date, started_seconds, finished_seconds) {
        Err(message) => {
            return TrashEntryRecord {
                original_path: original_path.to_path_buf(),
                trash_path: None,
                info_path: Some(candidate.info_path.clone()),
                restorable: false,
                identification: TrashIdentification::InvalidMetadata {
                    info_path: candidate.info_path.clone(),
                    message,
                },
            };
        }
        Ok(false) => {
            return TrashEntryRecord {
                original_path: original_path.to_path_buf(),
                trash_path: None,
                info_path: Some(candidate.info_path.clone()),
                restorable: false,
                identification: TrashIdentification::DeletionTimeMismatch {
                    info_path: candidate.info_path.clone(),
                    deletion_date: metadata.deletion_date.clone(),
                },
            };
        }
        Ok(true) => {}
    }
    match fs::symlink_metadata(&candidate.trash_path) {
        Ok(_) => TrashEntryRecord {
            original_path: original_path.to_path_buf(),
            trash_path: Some(candidate.trash_path.clone()),
            info_path: Some(candidate.info_path.clone()),
            restorable: true,
            identification: TrashIdentification::Identified,
        },
        Err(_) => TrashEntryRecord {
            original_path: original_path.to_path_buf(),
            trash_path: None,
            info_path: Some(candidate.info_path.clone()),
            restorable: false,
            identification: TrashIdentification::MissingTrashFile {
                info_path: candidate.info_path.clone(),
                trash_path: candidate.trash_path.clone(),
            },
        },
    }
}

fn collect_new_trash_infos(snapshot: &TrashSnapshot) -> Vec<NewTrashInfo> {
    let mut entries = Vec::new();
    for directory in &snapshot.directories {
        let info_dir = directory.trash_dir.join("info");
        let files_dir = directory.trash_dir.join("files");
        let Ok(reader) = fs::read_dir(&info_dir) else {
            continue;
        };
        for item in reader.flatten() {
            let name = item.file_name();
            if !is_trash_info_name(&name) || directory.info_names.contains(&name) {
                continue;
            }
            let Some(stem) = Path::new(&name).file_stem() else {
                continue;
            };
            let info_path = info_dir.join(&name);
            let trash_path = files_dir.join(stem);
            let parsed = read_and_parse_trash_info(&info_path).map(|(metadata, _)| metadata);
            entries.push(NewTrashInfo {
                info_path,
                trash_path,
                parsed,
            });
        }
    }
    entries
}

fn read_info_names(info_dir: &Path) -> Result<BTreeSet<OsString>, TrashError> {
    let reader = match fs::read_dir(info_dir) {
        Ok(reader) => reader,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(BTreeSet::new());
        }
        Err(error) => {
            return Err(TrashError::SnapshotFailed {
                path: info_dir.to_path_buf(),
                message: error.to_string(),
            });
        }
    };
    let mut names = BTreeSet::new();
    for item in reader {
        let item = item.map_err(|error| TrashError::SnapshotFailed {
            path: info_dir.to_path_buf(),
            message: error.to_string(),
        })?;
        let name = item.file_name();
        if is_trash_info_name(&name) {
            names.insert(name);
        }
    }
    Ok(names)
}

fn read_and_parse_trash_info(info_path: &Path) -> Result<(TrashInfo, Vec<u8>), String> {
    let bytes = fs::read(info_path).map_err(|error| error.to_string())?;
    let text = std::str::from_utf8(&bytes)
        .map_err(|error| format!("trash metadata is not valid UTF-8: {error}"))?;
    let info = parse_trash_info_text(text)?;
    Ok((info, bytes))
}

fn parse_trash_info_text(text: &str) -> Result<TrashInfo, String> {
    let mut lines = text.lines();
    let header = lines
        .next()
        .ok_or_else(|| "missing [Trash Info] header".to_string())?
        .trim_end_matches('\r');
    if header != TRASH_INFO_HEADER {
        return Err("missing [Trash Info] header".to_string());
    }
    let mut path_value = None;
    let mut deletion_date = None;
    for line in lines {
        let line = line.trim_end_matches('\r');
        if let Some(value) = line.strip_prefix("Path=") {
            if path_value.replace(value).is_some() {
                return Err("duplicate Path field".to_string());
            }
        } else if let Some(value) = line.strip_prefix("DeletionDate=") {
            if deletion_date.replace(value).is_some() {
                return Err("duplicate DeletionDate field".to_string());
            }
        }
    }
    let encoded_path = path_value.ok_or_else(|| "missing Path field".to_string())?;
    let deletion_date = deletion_date.ok_or_else(|| "missing DeletionDate field".to_string())?;
    if deletion_date.is_empty() {
        return Err("empty DeletionDate field".to_string());
    }
    let decoded_path = percent_decode(encoded_path)?;
    let original_path = PathBuf::from(OsString::from_vec(decoded_path));
    if !original_path.is_absolute() {
        return Err("Path field is not absolute".to_string());
    }
    Ok(TrashInfo {
        original_path,
        deletion_date: deletion_date.to_string(),
    })
}

fn percent_decode(input: &str) -> Result<Vec<u8>, String> {
    let bytes = input.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len() {
                return Err("truncated percent escape in Path field".to_string());
            }
            let high = hex_value(bytes[index + 1])
                .ok_or_else(|| "invalid percent escape in Path field".to_string())?;
            let low = hex_value(bytes[index + 2])
                .ok_or_else(|| "invalid percent escape in Path field".to_string())?;
            decoded.push((high << 4) | low);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    Ok(decoded)
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn deletion_time_matches(
    deletion_date: &str,
    started_seconds: i64,
    finished_seconds: i64,
) -> Result<bool, String> {
    let parsed = glib::DateTime::from_iso8601(deletion_date, Some(&glib::TimeZone::local()))
        .map_err(|error| format!("invalid DeletionDate '{deletion_date}': {error}"))?;
    let deletion_seconds = parsed.to_unix();
    let lower = started_seconds.saturating_sub(DELETION_TIME_TOLERANCE_SECONDS);
    let upper = finished_seconds.saturating_add(DELETION_TIME_TOLERANCE_SECONDS);
    Ok(deletion_seconds >= lower && deletion_seconds <= upper)
}

fn current_deletion_date() -> String {
    glib::DateTime::now_local()
        .and_then(|date| date.format("%Y-%m-%dT%H:%M:%S"))
        .map(|value| value.to_string())
        .unwrap_or_else(|_| "1970-01-01T00:00:00".to_string())
}

fn unix_seconds(time: SystemTime) -> i64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(duration) => duration.as_secs() as i64,
        Err(error) => -(error.duration().as_secs() as i64),
    }
}

fn is_trash_info_name(name: &OsStr) -> bool {
    name.as_bytes().ends_with(TRASH_INFO_SUFFIX.as_bytes())
}

fn validate_path_shape(path: &Path) -> Result<(), TrashError> {
    if !path.is_absolute() {
        return Err(TrashError::NotAbsolute(path.to_path_buf()));
    }
    if path.as_os_str().as_bytes().contains(&0) {
        return Err(TrashError::InvalidPath {
            path: path.to_path_buf(),
            message: "path contains a NUL byte".to_string(),
        });
    }
    if path.parent().is_none() || path.file_name().is_none() {
        return Err(TrashError::InvalidPath {
            path: path.to_path_buf(),
            message: "root path cannot be used".to_string(),
        });
    }
    if path
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(TrashError::InvalidPath {
            path: path.to_path_buf(),
            message: "path contains '..'".to_string(),
        });
    }
    Ok(())
}

fn validate_trash_source(path: &Path) -> Result<(), TrashError> {
    validate_path_shape(path)?;
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Err(TrashError::SourceMissing(path.to_path_buf()))
        }
        Err(error) => Err(TrashError::InspectFailed {
            path: path.to_path_buf(),
            message: error.to_string(),
        }),
    }
}

fn mount_point_for(path: &Path) -> Option<PathBuf> {
    let metadata = fs::symlink_metadata(path).ok()?;
    let device = metadata.dev();
    let mut current = if metadata.is_dir() {
        path.to_path_buf()
    } else {
        path.parent()?.to_path_buf()
    };
    while let Some(parent) = current.parent() {
        match fs::symlink_metadata(parent) {
            Ok(parent_metadata) if parent_metadata.dev() == device => {
                current = parent.to_path_buf();
            }
            _ => break,
        }
    }
    Some(current)
}

fn check_cancel(cancellation: &CancellationToken) -> Result<(), TrashError> {
    if cancellation.is_cancelled() {
        Err(TrashError::Cancelled)
    } else {
        Ok(())
    }
}

fn gio_cancellable(cancellation: &CancellationToken) -> gio::Cancellable {
    let cancellable = gio::Cancellable::new();
    if cancellation.is_cancelled() {
        cancellable.cancel();
    }
    cancellable
}

fn is_cancelled_error(error: &glib::Error) -> bool {
    error.matches(gio::IOErrorEnum::Cancelled)
}

fn gio_move(
    source: &Path,
    destination: &Path,
    cancellable: Option<&gio::Cancellable>,
) -> Result<(), glib::Error> {
    gio::File::for_path(source).move_(
        &gio::File::for_path(destination),
        gio::FileCopyFlags::NOFOLLOW_SYMLINKS,
        cancellable,
        None::<&mut dyn FnMut(i64, i64)>,
    )
}

fn recreate_info_file(info_path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(INFO_FILE_MODE)
        .open(info_path)?;
    file.write_all(bytes)?;
    file.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::undo::TrashAvailability;
    use std::sync::{Mutex, MutexGuard};

    static TRASH_TEST_LOCK: Mutex<()> = Mutex::new(());

    struct TrashTestEnv {
        _lock: MutexGuard<'static, ()>,
        root: PathBuf,
        data_home: PathBuf,
        workspace: PathBuf,
        previous_data_home: Option<OsString>,
    }

    impl TrashTestEnv {
        fn new() -> Self {
            let lock = TRASH_TEST_LOCK
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let root = std::env::temp_dir().join(format!(
                "desktop-scratchpad-trash-test-{}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).unwrap();
            let data_home = root.join("xdg-data");
            fs::create_dir_all(&data_home).unwrap();
            let workspace = root.join("workspace");
            fs::create_dir_all(&workspace).unwrap();
            let previous_data_home = std::env::var_os("XDG_DATA_HOME");
            std::env::set_var("XDG_DATA_HOME", &data_home);
            assert_eq!(glib::user_data_dir(), data_home);
            Self {
                _lock: lock,
                root,
                data_home,
                workspace,
                previous_data_home,
            }
        }

        fn trash_dir(&self) -> PathBuf {
            self.data_home.join("Trash")
        }

        fn info_dir(&self) -> PathBuf {
            self.trash_dir().join("info")
        }

        fn files_dir(&self) -> PathBuf {
            self.trash_dir().join("files")
        }

        fn workspace_path(&self, relative: &str) -> PathBuf {
            self.workspace.join(relative)
        }

        fn write_file(&self, relative: &str, contents: &[u8]) -> PathBuf {
            let path = self.workspace_path(relative);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(&path, contents).unwrap();
            path
        }

        fn create_dir(&self, relative: &str) -> PathBuf {
            let path = self.workspace_path(relative);
            fs::create_dir_all(&path).unwrap();
            path
        }

        fn gio_trash_available(&self) -> bool {
            let probe = self.write_file(".gio-trash-probe.txt", b"probe");
            let available = TrashAdapter::new()
                .trash_paths(std::slice::from_ref(&probe), &CancellationToken::new())
                .is_ok();
            let _ = fs::remove_dir_all(self.trash_dir());
            available
        }
    }

    impl Drop for TrashTestEnv {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
            match &self.previous_data_home {
                Some(value) => std::env::set_var("XDG_DATA_HOME", value),
                None => std::env::remove_var("XDG_DATA_HOME"),
            }
        }
    }

    fn current_deletion_date() -> String {
        glib::DateTime::now_local()
            .unwrap()
            .format("%Y-%m-%dT%H:%M:%S")
            .unwrap()
            .to_string()
    }

    fn write_trash_info(info_path: &Path, original_path: &Path, deletion_date: &str) {
        if let Some(parent) = info_path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let encoded =
            glib::uri_escape_string(original_path.to_string_lossy().as_ref(), Some("/"), true);
        fs::write(
            info_path,
            format!("[Trash Info]\nPath={encoded}\nDeletionDate={deletion_date}\n"),
        )
        .unwrap();
    }

    fn restore_handles(outcome: &TrashOutcome) -> Vec<TrashRestoreHandle> {
        outcome
            .entries
            .iter()
            .map(|entry| entry.handle().expect("entry should be restorable"))
            .collect()
    }

    #[test]
    fn fallback_session_trash_moves_identifies_and_restores_entries() {
        let env = TrashTestEnv::new();
        let fallback = env.root.join("session-trash");
        let adapter = TrashAdapter::new_with_fallback(&fallback);
        let file = env.write_file("fallback/report.txt", b"report body");
        let token = CancellationToken::new();
        let snapshot = adapter.snapshot(std::slice::from_ref(&file)).unwrap();
        let started = SystemTime::now();
        adapter
            .trash_into_fallback(&file, &fallback, &token)
            .unwrap();
        let finished = SystemTime::now();
        assert!(!file.exists());
        let entries =
            adapter.identify_new_entries(&snapshot, std::slice::from_ref(&file), started, finished);
        assert_eq!(entries.len(), 1);
        assert!(entries[0].restorable);
        assert_eq!(entries[0].identification, TrashIdentification::Identified);
        let handle = entries[0].handle().unwrap();
        adapter.restore_entry(&handle, &token).unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"report body");
    }

    #[test]
    fn trash_moves_file_and_non_empty_folder_and_preserves_tree_contents() {
        let env = TrashTestEnv::new();
        if !env.gio_trash_available() {
            eprintln!("skipping trash test: GIO trash is unavailable in this environment");
            return;
        }
        let file = env.write_file("notes/report.txt", b"report body");
        let folder = env.create_dir("folder");
        env.write_file("folder/child.txt", b"child body");
        env.write_file("folder/nested/deep.txt", b"deep body");
        let adapter = TrashAdapter::new();
        let token = CancellationToken::new();

        let outcome = adapter
            .trash_paths(&[file.clone(), folder.clone()], &token)
            .unwrap();

        assert!(!file.exists());
        assert!(!folder.exists());
        assert_eq!(outcome.entries.len(), 2);
        assert!(outcome.is_fully_restorable());
        assert_eq!(
            outcome.entries[0].identification,
            TrashIdentification::Identified
        );
        assert_eq!(
            outcome.entries[1].identification,
            TrashIdentification::Identified
        );
        for (record, original) in outcome.entries.iter().zip([&file, &folder]) {
            assert_eq!(&record.original_path, original);
            assert!(record.restorable);
            let handle = record.handle().unwrap();
            assert_eq!(handle.original_path, *original);
            assert!(handle.trash_path.exists());
            assert!(handle.info_path.as_ref().unwrap().exists());
            assert_eq!(record.trash_path.as_ref(), Some(&handle.trash_path));
            assert_eq!(record.info_path, handle.info_path);
            let job_entry = record.job_entry().unwrap();
            assert_eq!(job_entry.original_path, *original);
            assert_eq!(job_entry.trash_path, handle.trash_path);
            assert!(adapter.is_available(&handle));
        }

        let file_record = &outcome.entries[0];
        let folder_record = &outcome.entries[1];
        assert_eq!(
            fs::read(file_record.trash_path.as_ref().unwrap()).unwrap(),
            b"report body"
        );
        let trashed_folder = folder_record.trash_path.as_ref().unwrap();
        assert!(trashed_folder.is_dir());
        assert_eq!(
            fs::read(trashed_folder.join("child.txt")).unwrap(),
            b"child body"
        );
        assert_eq!(
            fs::read(trashed_folder.join("nested/deep.txt")).unwrap(),
            b"deep body"
        );

        let info_path = file_record.info_path.as_ref().unwrap();
        let info_text = fs::read_to_string(info_path).unwrap();
        assert!(info_text.starts_with("[Trash Info]\n"));
        assert!(info_text.contains("DeletionDate="));
        let (parsed, bytes) = read_and_parse_trash_info(info_path).unwrap();
        assert_eq!(parsed.original_path, file);
        assert_eq!(bytes, info_text.as_bytes());
    }

    #[test]
    fn snapshot_ignores_existing_metadata_and_identifies_new_trash_entry() {
        let env = TrashTestEnv::new();
        if !env.gio_trash_available() {
            eprintln!("skipping trash test: GIO trash is unavailable in this environment");
            return;
        }
        let old_info = env.info_dir().join("preexisting.txt.trashinfo");
        write_trash_info(
            &old_info,
            Path::new("/somewhere/else/preexisting.txt"),
            &current_deletion_date(),
        );
        let file = env.write_file("captured.txt", b"captured");
        let adapter = TrashAdapter::new();

        let snapshot = adapter.snapshot(std::slice::from_ref(&file)).unwrap();
        assert!(snapshot.trash_dirs().contains(&env.trash_dir()));
        assert!(snapshot
            .trash_dirs()
            .iter()
            .all(|directory| directory.is_absolute()));
        assert!(snapshot.captured_at() <= SystemTime::now());

        let outcome = adapter
            .trash_paths(std::slice::from_ref(&file), &CancellationToken::new())
            .unwrap();
        let record = &outcome.entries[0];
        assert!(record.restorable);
        assert_ne!(record.info_path.as_ref().unwrap(), &old_info);
        assert!(old_info.exists());
        let (parsed, _) = read_and_parse_trash_info(record.info_path.as_ref().unwrap()).unwrap();
        assert_eq!(parsed.original_path, file);
    }

    #[test]
    fn restore_moves_file_and_folder_back_and_removes_metadata() {
        let env = TrashTestEnv::new();
        if !env.gio_trash_available() {
            eprintln!("skipping trash test: GIO trash is unavailable in this environment");
            return;
        }
        let file = env.write_file("restore.txt", b"restore me");
        let folder = env.create_dir("restore-folder");
        env.write_file("restore-folder/nested.txt", b"nested");
        let adapter = TrashAdapter::new();
        let token = CancellationToken::new();
        let outcome = adapter
            .trash_paths(&[file.clone(), folder.clone()], &token)
            .unwrap();
        let handles = restore_handles(&outcome);

        adapter.restore_entries(&handles, &token).unwrap();

        assert_eq!(fs::read(&file).unwrap(), b"restore me");
        assert_eq!(fs::read(folder.join("nested.txt")).unwrap(), b"nested");
        for handle in &handles {
            assert!(!handle.trash_path.exists());
            assert!(!handle.info_path.as_ref().unwrap().exists());
            assert!(!adapter.is_available(handle));
        }
    }

    #[test]
    fn restore_refuses_occupied_or_missing_entries_without_mutation() {
        let env = TrashTestEnv::new();
        if !env.gio_trash_available() {
            eprintln!("skipping trash test: GIO trash is unavailable in this environment");
            return;
        }
        let adapter = TrashAdapter::new();
        let token = CancellationToken::new();
        let first = env.write_file("first.txt", b"first");
        let second = env.write_file("second.txt", b"second");
        let outcome = adapter
            .trash_paths(&[first.clone(), second.clone()], &token)
            .unwrap();
        let handles = restore_handles(&outcome);
        fs::write(&second, b"new occupant").unwrap();

        assert_eq!(
            adapter.restore_entries(&handles, &token),
            Err(TrashError::OriginalPathOccupied(second.clone()))
        );
        assert_eq!(fs::read(&second).unwrap(), b"new occupant");
        assert!(!first.exists());
        for handle in &handles {
            assert!(handle.trash_path.exists());
            assert!(handle.info_path.as_ref().unwrap().exists());
        }
        assert_eq!(
            adapter.restore_entry(&handles[1], &token),
            Err(TrashError::OriginalPathOccupied(second.clone()))
        );
        assert!(handles[0].trash_path.exists());
        assert!(handles[1].trash_path.exists());

        fs::remove_file(&second).unwrap();
        adapter.restore_entries(&handles, &token).unwrap();
        assert_eq!(fs::read(&first).unwrap(), b"first");
        assert_eq!(fs::read(&second).unwrap(), b"second");

        let missing_trash_candidate = env.write_file("missing-trash.txt", b"body");
        let outcome = adapter
            .trash_paths(std::slice::from_ref(&missing_trash_candidate), &token)
            .unwrap();
        let mut missing_trash_handles = restore_handles(&outcome);
        let missing_trash_handle = missing_trash_handles.remove(0);
        fs::remove_file(&missing_trash_handle.trash_path).unwrap();
        assert_eq!(
            adapter.restore_entry(&missing_trash_handle, &token),
            Err(TrashError::TrashFileMissing {
                original_path: missing_trash_candidate.clone(),
                trash_path: missing_trash_handle.trash_path.clone(),
            })
        );
        assert!(!missing_trash_candidate.exists());
        assert!(missing_trash_handle.info_path.as_ref().unwrap().exists());

        let missing_info_candidate = env.write_file("missing-info.txt", b"body");
        let outcome = adapter
            .trash_paths(std::slice::from_ref(&missing_info_candidate), &token)
            .unwrap();
        let mut missing_info_handles = restore_handles(&outcome);
        let missing_info_handle = missing_info_handles.remove(0);
        let info_path = missing_info_handle.info_path.clone().unwrap();
        fs::remove_file(&info_path).unwrap();
        assert_eq!(
            adapter.restore_entry(&missing_info_handle, &token),
            Err(TrashError::TrashMetadataMissing {
                original_path: missing_info_candidate.clone(),
                info_path: Some(info_path),
            })
        );
        assert!(!missing_info_candidate.exists());
        assert!(missing_info_handle.trash_path.exists());

        let mismatch_candidate = env.write_file("mismatch.txt", b"body");
        let outcome = adapter
            .trash_paths(std::slice::from_ref(&mismatch_candidate), &token)
            .unwrap();
        let mut mismatch_handles = restore_handles(&outcome);
        let mismatch_handle = mismatch_handles.remove(0);
        let mismatch_info = mismatch_handle.info_path.clone().unwrap();
        write_trash_info(
            &mismatch_info,
            Path::new("/some/other/file.txt"),
            &current_deletion_date(),
        );
        assert_eq!(
            adapter.restore_entry(&mismatch_handle, &token),
            Err(TrashError::TrashMetadataMismatch {
                info_path: mismatch_info.clone(),
                expected_path: mismatch_candidate.clone(),
                actual_path: PathBuf::from("/some/other/file.txt"),
            })
        );
        assert!(!mismatch_candidate.exists());
        assert!(mismatch_handle.trash_path.exists());
        assert!(mismatch_info.exists());
    }

    #[test]
    fn identification_marks_missing_ambiguous_stale_and_incomplete_entries_non_restorable() {
        let env = TrashTestEnv::new();
        let adapter = TrashAdapter::new();
        let missing = env.workspace_path("missing.txt");

        let snapshot = adapter.snapshot(std::slice::from_ref(&missing)).unwrap();
        let started = SystemTime::now();
        let finished = SystemTime::now();
        let records = adapter.identify_new_entries(
            &snapshot,
            std::slice::from_ref(&missing),
            started,
            finished,
        );
        assert_eq!(records.len(), 1);
        assert!(!records[0].restorable);
        assert!(records[0].handle().is_none());
        assert!(records[0].job_entry().is_none());
        assert_eq!(records[0].identification, TrashIdentification::MissingInfo);

        let ambiguous_original = env.workspace_path("ambiguous.txt");
        fs::write(&ambiguous_original, b"ambiguous").unwrap();
        let snapshot = adapter
            .snapshot(std::slice::from_ref(&ambiguous_original))
            .unwrap();
        let started = SystemTime::now();
        let deletion_date = current_deletion_date();
        let info_a = env.info_dir().join("ambiguous-a.trashinfo");
        let info_b = env.info_dir().join("ambiguous-b.trashinfo");
        write_trash_info(&info_a, &ambiguous_original, &deletion_date);
        write_trash_info(&info_b, &ambiguous_original, &deletion_date);
        fs::create_dir_all(env.files_dir()).unwrap();
        fs::write(env.files_dir().join("ambiguous-a"), b"a").unwrap();
        fs::write(env.files_dir().join("ambiguous-b"), b"b").unwrap();
        let finished = SystemTime::now();
        let records = adapter.identify_new_entries(
            &snapshot,
            std::slice::from_ref(&ambiguous_original),
            started,
            finished,
        );
        assert_eq!(records.len(), 1);
        assert!(!records[0].restorable);
        assert!(records[0].handle().is_none());
        match &records[0].identification {
            TrashIdentification::Ambiguous { candidates } => {
                assert_eq!(candidates.len(), 2);
                assert!(candidates.contains(&info_a));
                assert!(candidates.contains(&info_b));
            }
            other => panic!("unexpected identification: {other:?}"),
        }

        let missing_trash_original = env.workspace_path("missing-trash.txt");
        let snapshot = adapter
            .snapshot(std::slice::from_ref(&missing_trash_original))
            .unwrap();
        let started = SystemTime::now();
        let info = env.info_dir().join("missing-trash.txt.trashinfo");
        write_trash_info(&info, &missing_trash_original, &current_deletion_date());
        let finished = SystemTime::now();
        let records = adapter.identify_new_entries(
            &snapshot,
            std::slice::from_ref(&missing_trash_original),
            started,
            finished,
        );
        assert_eq!(
            records[0].identification,
            TrashIdentification::MissingTrashFile {
                info_path: info.clone(),
                trash_path: env.files_dir().join("missing-trash.txt"),
            }
        );
        assert_eq!(records[0].info_path.as_ref(), Some(&info));
        assert!(!records[0].restorable);

        let stale_original = env.workspace_path("stale.txt");
        let snapshot = adapter
            .snapshot(std::slice::from_ref(&stale_original))
            .unwrap();
        let started = SystemTime::now();
        let stale_seconds = glib::DateTime::now_local().unwrap().to_unix() - 3600;
        let stale_date = glib::DateTime::from_unix_local(stale_seconds)
            .unwrap()
            .format("%Y-%m-%dT%H:%M:%S")
            .unwrap()
            .to_string();
        let stale_info = env.info_dir().join("stale.txt.trashinfo");
        write_trash_info(&stale_info, &stale_original, &stale_date);
        fs::write(env.files_dir().join("stale.txt"), b"stale").unwrap();
        let finished = SystemTime::now();
        let records = adapter.identify_new_entries(
            &snapshot,
            std::slice::from_ref(&stale_original),
            started,
            finished,
        );
        assert_eq!(
            records[0].identification,
            TrashIdentification::DeletionTimeMismatch {
                info_path: stale_info,
                deletion_date: stale_date,
            }
        );
        assert!(!records[0].restorable);
    }

    #[test]
    fn trash_validates_before_mutation_and_honors_cancellation() {
        let env = TrashTestEnv::new();
        if !env.gio_trash_available() {
            eprintln!("skipping trash test: GIO trash is unavailable in this environment");
            return;
        }
        let adapter = TrashAdapter::new();
        let token = CancellationToken::new();
        let file = env.write_file("keep.txt", b"keep");
        let missing = env.workspace_path("missing.txt");

        assert_eq!(
            adapter.trash_paths(&[file.clone(), missing.clone()], &token),
            Err(TrashError::SourceMissing(missing))
        );
        assert_eq!(fs::read(&file).unwrap(), b"keep");
        assert!(!env.trash_dir().exists());

        let cancelled = CancellationToken::new();
        cancelled.cancel();
        assert_eq!(
            adapter.trash_paths(std::slice::from_ref(&file), &cancelled),
            Err(TrashError::Cancelled)
        );
        assert_eq!(fs::read(&file).unwrap(), b"keep");
        assert!(!env.trash_dir().exists());

        let outcome = adapter
            .trash_paths(std::slice::from_ref(&file), &token)
            .unwrap();
        let mut cancelled_handles = restore_handles(&outcome);
        let handle = cancelled_handles.remove(0);
        assert_eq!(
            adapter.restore_entry(&handle, &cancelled),
            Err(TrashError::Cancelled)
        );
        assert!(!file.exists());
        assert!(handle.trash_path.exists());
        assert!(handle.info_path.as_ref().unwrap().exists());
    }

    #[test]
    fn trashed_entries_survive_workspace_cleanup_and_restore_cleans_metadata() {
        let env = TrashTestEnv::new();
        if !env.gio_trash_available() {
            eprintln!("skipping trash test: GIO trash is unavailable in this environment");
            return;
        }
        let adapter = TrashAdapter::new();
        let token = CancellationToken::new();
        let file = env.write_file("keep.txt", b"keep");
        let outcome = adapter
            .trash_paths(std::slice::from_ref(&file), &token)
            .unwrap();
        let mut cleanup_handles = restore_handles(&outcome);
        let handle = cleanup_handles.remove(0);
        assert!(handle.trash_path.starts_with(env.trash_dir()));
        assert!(handle
            .info_path
            .as_ref()
            .unwrap()
            .starts_with(env.trash_dir()));

        fs::remove_dir_all(&env.workspace).unwrap();
        assert!(handle.trash_path.exists());
        assert!(handle.info_path.as_ref().unwrap().exists());
        assert_eq!(
            adapter.restore_entry(&handle, &token),
            Err(TrashError::OriginalParentMissing(env.workspace.clone()))
        );
        assert!(handle.trash_path.exists());
        assert!(handle.info_path.as_ref().unwrap().exists());

        fs::create_dir_all(&env.workspace).unwrap();
        adapter.restore_entry(&handle, &token).unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"keep");
        assert!(!handle.trash_path.exists());
        assert!(!handle.info_path.as_ref().unwrap().exists());
        assert!(fs::read_dir(env.files_dir()).unwrap().next().is_none());
        assert!(fs::read_dir(env.info_dir()).unwrap().next().is_none());
    }

    #[test]
    fn public_trash_types_are_send() {
        fn assert_send<T: Send>() {}
        assert_send::<TrashAdapter>();
        assert_send::<TrashError>();
        assert_send::<TrashEntryRecord>();
        assert_send::<TrashOutcome>();
        assert_send::<TrashSnapshot>();
    }
}
