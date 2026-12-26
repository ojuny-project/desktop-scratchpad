use std::collections::HashSet;
use std::fmt;
use std::fs::{self, DirBuilder, File, Metadata, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use super::jobs::{CancellationToken, EntryKind, JobError, JobOutcome, JobOutput, JobRequest};
use super::scan::{scan_workspace_with_cancellation, ScanError, ScanSnapshot, UnsupportedKind};
use crate::core::tree::{validate_name, NodeKind, PathError};

pub const PASTED_TEXT_FILENAME: &str = "Pasted Text.txt";
pub const PASTED_IMAGE_FILENAME: &str = "Pasted Image.png";

const STAGING_DIRECTORY_PREFIX: &str = ".desktop-scratchpad-stage-";
const TEMP_FILE_PREFIX: &str = ".desktop-scratchpad-tmp-";
const COPY_CHUNK_SIZE: usize = 64 * 1024;
const STAGING_DIRECTORY_MODE: u32 = 0o700;
const STAGING_FILE_MODE: u32 = 0o600;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransferError {
    NotAbsolute(PathBuf),
    InvalidPath {
        path: PathBuf,
        message: String,
    },
    WorkspaceRootMissing(PathBuf),
    WorkspaceRootNotDirectory(PathBuf),
    WorkspaceRootSymlink(PathBuf),
    OutsideWorkspace(PathBuf),
    SymlinkNotAllowed(PathBuf),
    UnsupportedEntry {
        path: PathBuf,
        kind: UnsupportedKind,
    },
    SourceMissing(PathBuf),
    DestinationMissing(PathBuf),
    NotDirectory(PathBuf),
    DestinationInsideWorkspace(PathBuf),
    DestinationExists(PathBuf),
    NameConflict(String),
    InvalidName(PathError),
    SourceIsWorkspaceRoot,
    WouldMoveIntoDescendant {
        source: PathBuf,
        destination_dir: PathBuf,
    },
    WouldCopyIntoDescendant {
        source: PathBuf,
        destination_dir: PathBuf,
    },
    DuplicateDestinationName(String),
    RenameAcrossParents {
        source: PathBuf,
        destination: PathBuf,
    },
    EmptySources,
    EmptyText,
    ConflictsPresent {
        count: usize,
    },
    TypeConflict(Box<CollisionReport>),
    UnsupportedRequest(&'static str),
    Io {
        operation: &'static str,
        path: PathBuf,
        message: String,
    },
    Cancelled,
}

impl TransferError {
    pub fn is_cancelled(&self) -> bool {
        matches!(self, Self::Cancelled)
    }
}

impl fmt::Display for TransferError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAbsolute(path) => {
                write!(formatter, "path must be absolute: {}", path.display())
            }
            Self::InvalidPath { path, message } => {
                write!(formatter, "invalid path {}: {message}", path.display())
            }
            Self::WorkspaceRootMissing(path) => {
                write!(
                    formatter,
                    "workspace root does not exist: {}",
                    path.display()
                )
            }
            Self::WorkspaceRootNotDirectory(path) => {
                write!(
                    formatter,
                    "workspace root is not a directory: {}",
                    path.display()
                )
            }
            Self::WorkspaceRootSymlink(path) => {
                write!(
                    formatter,
                    "workspace root must not be a symlink: {}",
                    path.display()
                )
            }
            Self::OutsideWorkspace(path) => {
                write!(
                    formatter,
                    "path is outside the workspace: {}",
                    path.display()
                )
            }
            Self::SymlinkNotAllowed(path) => {
                write!(
                    formatter,
                    "symlink paths are not allowed: {}",
                    path.display()
                )
            }
            Self::UnsupportedEntry { path, kind } => {
                write!(
                    formatter,
                    "unsupported {kind} entry cannot be copied: {}",
                    path.display()
                )
            }
            Self::SourceMissing(path) => {
                write!(formatter, "source does not exist: {}", path.display())
            }
            Self::DestinationMissing(path) => {
                write!(formatter, "destination does not exist: {}", path.display())
            }
            Self::NotDirectory(path) => {
                write!(formatter, "not a directory: {}", path.display())
            }
            Self::DestinationInsideWorkspace(path) => {
                write!(
                    formatter,
                    "destination must be outside the workspace: {}",
                    path.display()
                )
            }
            Self::DestinationExists(path) => {
                write!(formatter, "destination already exists: {}", path.display())
            }
            Self::NameConflict(name) => write!(formatter, "name already exists: {name}"),
            Self::InvalidName(error) => write!(formatter, "invalid name: {error}"),
            Self::SourceIsWorkspaceRoot => {
                formatter.write_str("the workspace root is not a selectable entry")
            }
            Self::WouldMoveIntoDescendant {
                source,
                destination_dir,
            } => write!(
                formatter,
                "cannot move {} into {}",
                source.display(),
                destination_dir.display()
            ),
            Self::WouldCopyIntoDescendant {
                source,
                destination_dir,
            } => write!(
                formatter,
                "cannot copy {} into {}",
                source.display(),
                destination_dir.display()
            ),
            Self::DuplicateDestinationName(name) => {
                write!(formatter, "duplicate destination name: {name}")
            }
            Self::RenameAcrossParents {
                source,
                destination,
            } => write!(
                formatter,
                "rename must stay within one folder: {} to {}",
                source.display(),
                destination.display()
            ),
            Self::EmptySources => formatter.write_str("no entries were selected"),
            Self::EmptyText => formatter.write_str("clipboard text is empty"),
            Self::ConflictsPresent { count } => write!(
                formatter,
                "destination has {count} conflict(s); choose Replace or Cancel"
            ),
            Self::TypeConflict(report) => write!(
                formatter,
                "destination has a file-versus-folder conflict: {}",
                report
                    .type_conflicts
                    .first()
                    .map(|conflict| conflict.destination_path.display().to_string())
                    .unwrap_or_else(|| "unknown path".to_string())
            ),
            Self::UnsupportedRequest(request) => {
                write!(
                    formatter,
                    "transfer engine cannot handle job request {request}"
                )
            }
            Self::Io {
                operation,
                path,
                message,
            } => write!(
                formatter,
                "could not {operation} at {}: {message}",
                path.display()
            ),
            Self::Cancelled => formatter.write_str("operation canceled"),
        }
    }
}

impl std::error::Error for TransferError {}

fn io_error(
    operation: &'static str,
    path: impl AsRef<Path>,
    error: std::io::Error,
) -> TransferError {
    TransferError::Io {
        operation,
        path: path.as_ref().to_path_buf(),
        message: error.to_string(),
    }
}

fn check_cancel(cancellation: &CancellationToken) -> Result<(), TransferError> {
    cancellation.check().map_err(|_| TransferError::Cancelled)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreatedEntry {
    pub path: PathBuf,
    pub parent: PathBuf,
    pub name: String,
    pub relative_path: String,
    pub kind: EntryKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreatedFileOutcome {
    pub entry: CreatedEntry,
    pub bytes_written: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CopyOutcome {
    pub destination_dir: PathBuf,
    pub entries: Vec<CreatedEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenameOutcome {
    pub source: PathBuf,
    pub destination: PathBuf,
    pub name: String,
    pub source_relative_path: String,
    pub destination_relative_path: String,
    pub kind: EntryKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MovedEntry {
    pub source_path: PathBuf,
    pub source_parent: PathBuf,
    pub source_relative_path: String,
    pub destination_path: PathBuf,
    pub destination_parent: PathBuf,
    pub destination_relative_path: String,
    pub name: String,
    pub kind: EntryKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MoveOutcome {
    pub destination_dir: PathBuf,
    pub moved: Vec<MovedEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkippedEntry {
    pub path: PathBuf,
    pub kind: UnsupportedKind,
    pub message: String,
}

impl fmt::Display for SkippedEntry {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportOutcome {
    pub destination_dir: PathBuf,
    pub entries: Vec<CreatedEntry>,
    pub skipped: Vec<SkippedEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlannedEntry {
    pub source_path: PathBuf,
    pub relative_path: PathBuf,
    pub kind: EntryKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetKind {
    File,
    Folder,
    Symlink,
    Special,
}

impl TargetKind {
    fn from_metadata(metadata: &Metadata) -> Self {
        let file_type = metadata.file_type();
        if file_type.is_symlink() {
            Self::Symlink
        } else if file_type.is_dir() {
            Self::Folder
        } else if file_type.is_file() {
            Self::File
        } else {
            Self::Special
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Folder => "folder",
            Self::Symlink => "symlink",
            Self::Special => "special file",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Collision {
    pub source_path: PathBuf,
    pub relative_path: PathBuf,
    pub destination_path: PathBuf,
    pub kind: CollisionKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CollisionKind {
    FileOverwrite,
    FolderMerge,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypeConflict {
    pub source_path: PathBuf,
    pub relative_path: PathBuf,
    pub destination_path: PathBuf,
    pub source_kind: EntryKind,
    pub target_kind: TargetKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CollisionDecision {
    NoConflict,
    Replace,
    Cancel,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CollisionReport {
    pub destination_dir: PathBuf,
    pub entries: Vec<PlannedEntry>,
    pub conflicts: Vec<Collision>,
    pub type_conflicts: Vec<TypeConflict>,
}

impl CollisionReport {
    pub fn has_conflicts(&self) -> bool {
        !self.conflicts.is_empty()
    }

    pub fn has_type_conflicts(&self) -> bool {
        !self.type_conflicts.is_empty()
    }

    pub fn is_clean(&self) -> bool {
        self.conflicts.is_empty() && self.type_conflicts.is_empty()
    }

    pub fn decision(&self, replace_requested: bool) -> Result<CollisionDecision, TransferError> {
        if self.has_type_conflicts() {
            return Err(TransferError::TypeConflict(Box::new(self.clone())));
        }
        if self.conflicts.is_empty() {
            return Ok(CollisionDecision::NoConflict);
        }
        if replace_requested {
            Ok(CollisionDecision::Replace)
        } else {
            Ok(CollisionDecision::Cancel)
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportOutcome {
    pub destination_dir: PathBuf,
    pub collisions: CollisionReport,
    pub copied_files: usize,
    pub replaced_files: usize,
    pub created_folders: usize,
    pub merged_folders: usize,
    pub destination_paths: Vec<PathBuf>,
    pub skipped: Vec<SkippedEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SaveOutcome {
    pub export: ExportOutcome,
    pub source_snapshot: ScanSnapshot,
}

#[derive(Clone, Debug)]
pub struct TransferEngine {
    workspace_root: PathBuf,
}

impl TransferEngine {
    pub fn new(workspace_root: impl AsRef<Path>) -> Result<Self, TransferError> {
        let root = workspace_root.as_ref();
        if !root.is_absolute() {
            return Err(TransferError::NotAbsolute(root.to_path_buf()));
        }
        let metadata = match fs::symlink_metadata(root) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(TransferError::WorkspaceRootMissing(root.to_path_buf()));
            }
            Err(error) => return Err(io_error("inspect workspace root", root, error)),
        };
        if metadata.file_type().is_symlink() {
            return Err(TransferError::WorkspaceRootSymlink(root.to_path_buf()));
        }
        if !metadata.is_dir() {
            return Err(TransferError::WorkspaceRootNotDirectory(root.to_path_buf()));
        }
        let canonical = fs::canonicalize(root)
            .map_err(|error| io_error("canonicalize workspace root", root, error))?;
        Ok(Self {
            workspace_root: canonical,
        })
    }

    pub fn workspace_root(&self) -> &Path {
        &self.workspace_root
    }

    pub fn create_folder(
        &self,
        parent: &Path,
        name: &str,
        cancellation: &CancellationToken,
    ) -> Result<CreatedEntry, TransferError> {
        check_cancel(cancellation)?;
        let parent_dir = self.validate_workspace_dir(parent)?;
        validate_name(name).map_err(TransferError::InvalidName)?;
        let target = parent_dir.join(name);
        match fs::symlink_metadata(&target) {
            Ok(_) => return Err(TransferError::NameConflict(name.to_string())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(io_error("inspect new folder", &target, error)),
        }
        check_cancel(cancellation)?;
        match fs::create_dir(&target) {
            Ok(()) => {
                Ok(self.created_entry(target, parent_dir, name.to_string(), EntryKind::Folder))
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                Err(TransferError::NameConflict(name.to_string()))
            }
            Err(error) => Err(io_error("create folder", &target, error)),
        }
    }

    pub fn create_file(
        &self,
        parent: &Path,
        name: &str,
        cancellation: &CancellationToken,
    ) -> Result<CreatedEntry, TransferError> {
        check_cancel(cancellation)?;
        let parent_dir = self.validate_workspace_dir(parent)?;
        validate_name(name).map_err(TransferError::InvalidName)?;
        let target = parent_dir.join(name);
        match fs::symlink_metadata(&target) {
            Ok(_) => return Err(TransferError::NameConflict(name.to_string())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(io_error("inspect new file", &target, error)),
        }
        check_cancel(cancellation)?;
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
        {
            Ok(_) => Ok(self.created_entry(target, parent_dir, name.to_string(), EntryKind::File)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                Err(TransferError::NameConflict(name.to_string()))
            }
            Err(error) => Err(io_error("create file", &target, error)),
        }
    }

    pub fn rename(
        &self,
        source: &Path,
        destination: &Path,
        cancellation: &CancellationToken,
    ) -> Result<RenameOutcome, TransferError> {
        check_cancel(cancellation)?;
        let (source_path, kind) = self.validate_workspace_entry(source)?;
        let source_relative = self.relative_of(&source_path);
        let destination_relative = self.workspace_relative(destination)?;
        if destination_relative.as_os_str().is_empty() {
            return Err(TransferError::InvalidPath {
                path: destination.to_path_buf(),
                message: "destination is the workspace root".to_string(),
            });
        }
        let destination_name = destination_relative
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| TransferError::InvalidPath {
                path: destination.to_path_buf(),
                message: "destination name is not valid UTF-8".to_string(),
            })?;
        validate_name(destination_name).map_err(TransferError::InvalidName)?;

        let destination_parent_relative = destination_relative
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .map(Path::to_path_buf);
        let destination_parent = match destination_parent_relative {
            Some(relative) => {
                let raw = self.workspace_root.join(relative);
                self.validate_workspace_dir(&raw)?
            }
            None => self.validate_workspace_dir(&self.workspace_root)?,
        };
        let source_parent = source_path
            .parent()
            .ok_or_else(|| TransferError::InvalidPath {
                path: source_path.clone(),
                message: "source has no parent".to_string(),
            })?
            .to_path_buf();
        if destination_parent != source_parent {
            return Err(TransferError::RenameAcrossParents {
                source: source_path,
                destination: destination.to_path_buf(),
            });
        }
        let destination_path = destination_parent.join(destination_name);
        self.ensure_missing(&destination_path)?;
        check_cancel(cancellation)?;

        self.validate_workspace_entry(&source_path)?;
        self.ensure_missing(&destination_path)?;
        fs::rename(&source_path, &destination_path)
            .map_err(|error| io_error("rename entry", &source_path, error))?;

        Ok(RenameOutcome {
            source: source_path,
            destination: destination_path,
            name: destination_name.to_string(),
            source_relative_path: self.relative_string(&source_relative),
            destination_relative_path: self.relative_string(&destination_relative),
            kind,
        })
    }

    pub fn copy(
        &self,
        sources: &[PathBuf],
        destination_dir: &Path,
        cancellation: &CancellationToken,
    ) -> Result<CopyOutcome, TransferError> {
        check_cancel(cancellation)?;
        if sources.is_empty() {
            return Err(TransferError::EmptySources);
        }
        let destination = self.validate_workspace_dir(destination_dir)?;
        let mut validated = Vec::with_capacity(sources.len());
        for source in sources {
            check_cancel(cancellation)?;
            let (source_path, kind) = self.validate_workspace_entry(source)?;
            if kind == EntryKind::Folder
                && (destination == source_path || destination.starts_with(&source_path))
            {
                return Err(TransferError::WouldCopyIntoDescendant {
                    source: source_path,
                    destination_dir: destination,
                });
            }
            let name = source_name(&source_path)?;
            validated.push((source_path, kind, name));
        }

        let staging_path = create_staging_dir(&destination)?;
        let staging_guard = StagingDirectoryGuard::new(staging_path.clone());
        let mut staged_entries = Vec::with_capacity(validated.len());
        let mut skipped = Vec::new();
        for (index, (source_path, kind, name)) in validated.iter().enumerate() {
            check_cancel(cancellation)?;
            let staged_path = staging_path.join(format!("entry-{index}"));
            copy_source_tree(
                source_path,
                &staged_path,
                UnsupportedPolicy::Reject,
                cancellation,
                &mut skipped,
            )?;
            staged_entries.push(StagedEntry {
                path: staged_path,
                name: name.clone(),
                kind: *kind,
            });
        }
        check_cancel(cancellation)?;
        let entries = self.commit_staged_entries(staged_entries, &destination, cancellation)?;
        drop(staging_guard);
        Ok(CopyOutcome {
            destination_dir: destination,
            entries,
        })
    }

    pub fn move_entries(
        &self,
        sources: &[PathBuf],
        destination_dir: &Path,
        cancellation: &CancellationToken,
    ) -> Result<MoveOutcome, TransferError> {
        check_cancel(cancellation)?;
        if sources.is_empty() {
            return Err(TransferError::EmptySources);
        }
        let destination = self.validate_workspace_dir(destination_dir)?;
        let mut prepared = Vec::with_capacity(sources.len());
        let mut names = HashSet::with_capacity(sources.len());
        for source in sources {
            check_cancel(cancellation)?;
            let (source_path, kind) = self.validate_workspace_entry(source)?;
            if kind == EntryKind::Folder
                && (destination == source_path || destination.starts_with(&source_path))
            {
                return Err(TransferError::WouldMoveIntoDescendant {
                    source: source_path,
                    destination_dir: destination,
                });
            }
            let name = source_name(&source_path)?;
            if !names.insert(name.clone()) {
                return Err(TransferError::DuplicateDestinationName(name));
            }
            let source_parent = source_path
                .parent()
                .ok_or_else(|| TransferError::InvalidPath {
                    path: source_path.clone(),
                    message: "source has no parent".to_string(),
                })?
                .to_path_buf();
            let source_relative = self.relative_of(&source_path);
            let target_path = destination.join(&name);
            self.ensure_missing(&target_path)?;
            let target_relative = self.relative_of(&target_path);
            prepared.push(MovePlanItem {
                source_path,
                source_parent,
                source_relative,
                name,
                kind,
                target_path,
                target_relative,
            });
        }

        check_cancel(cancellation)?;
        let mut moved = Vec::with_capacity(prepared.len());
        let mut completed: Vec<(PathBuf, PathBuf)> = Vec::with_capacity(prepared.len());
        for item in &prepared {
            if let Err(error) = check_cancel(cancellation) {
                rollback_moves(&completed);
                return Err(error);
            }
            match self.validate_workspace_entry(&item.source_path) {
                Ok((_, kind)) if kind == item.kind => {}
                Ok(_) => {
                    rollback_moves(&completed);
                    return Err(TransferError::InvalidPath {
                        path: item.source_path.clone(),
                        message: "source kind changed before move".to_string(),
                    });
                }
                Err(error) => {
                    rollback_moves(&completed);
                    return Err(error);
                }
            }
            if let Err(error) = self.ensure_missing(&item.target_path) {
                rollback_moves(&completed);
                return Err(error);
            }
            if let Err(error) = fs::rename(&item.source_path, &item.target_path) {
                rollback_moves(&completed);
                return Err(io_error("move entry", &item.source_path, error));
            }
            completed.push((item.source_path.clone(), item.target_path.clone()));
            moved.push(MovedEntry {
                source_path: item.source_path.clone(),
                source_parent: item.source_parent.clone(),
                source_relative_path: self.relative_string(&item.source_relative),
                destination_path: item.target_path.clone(),
                destination_parent: destination.clone(),
                destination_relative_path: self.relative_string(&item.target_relative),
                name: item.name.clone(),
                kind: item.kind,
            });
        }
        Ok(MoveOutcome {
            destination_dir: destination,
            moved,
        })
    }

    pub fn move_to_root(
        &self,
        sources: &[PathBuf],
        cancellation: &CancellationToken,
    ) -> Result<MoveOutcome, TransferError> {
        let root = self.workspace_root.clone();
        self.move_entries(sources, &root, cancellation)
    }

    pub fn import(
        &self,
        sources: &[PathBuf],
        destination_dir: &Path,
        cancellation: &CancellationToken,
    ) -> Result<ImportOutcome, TransferError> {
        check_cancel(cancellation)?;
        if sources.is_empty() {
            return Err(TransferError::EmptySources);
        }
        let destination = self.validate_workspace_dir(destination_dir)?;
        let staging_path = create_staging_dir(&destination)?;
        let staging_guard = StagingDirectoryGuard::new(staging_path.clone());
        let mut staged_entries = Vec::new();
        let mut skipped = Vec::new();

        for (index, source) in sources.iter().enumerate() {
            check_cancel(cancellation)?;
            let metadata = inspect_external_source(source)?;
            let kind = match supported_kind(metadata) {
                Ok(kind) => kind,
                Err(kind) => {
                    skipped.push(skipped_entry(source, kind));
                    continue;
                }
            };
            if kind == EntryKind::Folder {
                let canonical_source = fs::canonicalize(source)
                    .map_err(|error| io_error("canonicalize import source", source, error))?;
                if destination == canonical_source || destination.starts_with(&canonical_source) {
                    return Err(TransferError::WouldCopyIntoDescendant {
                        source: source.clone(),
                        destination_dir: destination,
                    });
                }
            }
            let staged_path = staging_path.join(format!("entry-{index}"));
            let staged = copy_source_tree(
                source,
                &staged_path,
                UnsupportedPolicy::Skip,
                cancellation,
                &mut skipped,
            )?;
            if staged {
                let name = source_name(source)?;
                staged_entries.push(StagedEntry {
                    path: staged_path,
                    name,
                    kind,
                });
            }
        }

        check_cancel(cancellation)?;
        let entries = self.commit_staged_entries(staged_entries, &destination, cancellation)?;
        drop(staging_guard);
        Ok(ImportOutcome {
            destination_dir: destination,
            entries,
            skipped,
        })
    }

    pub fn plan_copy_out(
        &self,
        sources: &[PathBuf],
        destination_dir: &Path,
        cancellation: &CancellationToken,
    ) -> Result<CollisionReport, TransferError> {
        check_cancel(cancellation)?;
        if sources.is_empty() {
            return Err(TransferError::EmptySources);
        }
        let destination = self.validate_export_destination(destination_dir)?;
        let snapshot = self.scan_workspace_snapshot(cancellation)?;
        let entries = self.build_copy_out_plan(&snapshot, sources)?;
        self.plan_collisions(&destination, entries)
    }

    pub fn copy_out(
        &self,
        sources: &[PathBuf],
        destination_dir: &Path,
        replace: bool,
        cancellation: &CancellationToken,
    ) -> Result<ExportOutcome, TransferError> {
        check_cancel(cancellation)?;
        if sources.is_empty() {
            return Err(TransferError::EmptySources);
        }
        let destination = self.validate_export_destination(destination_dir)?;
        let snapshot = self.scan_workspace_snapshot(cancellation)?;
        let entries = self.build_copy_out_plan(&snapshot, sources)?;
        let report = self.plan_collisions(&destination, entries)?;
        self.execute_export(&destination, &report, replace, cancellation)
    }

    pub fn plan_save(
        &self,
        destination_dir: &Path,
        cancellation: &CancellationToken,
    ) -> Result<CollisionReport, TransferError> {
        check_cancel(cancellation)?;
        let destination = self.validate_export_destination(destination_dir)?;
        let snapshot = self.scan_workspace_snapshot(cancellation)?;
        let entries = self.build_save_plan(&snapshot);
        self.plan_collisions(&destination, entries)
    }

    pub fn save(
        &self,
        destination_dir: &Path,
        replace: bool,
        cancellation: &CancellationToken,
    ) -> Result<SaveOutcome, TransferError> {
        check_cancel(cancellation)?;
        let destination = self.validate_export_destination(destination_dir)?;
        let snapshot = self.scan_workspace_snapshot(cancellation)?;
        let entries = self.build_save_plan(&snapshot);
        let report = self.plan_collisions(&destination, entries)?;
        let export = self.execute_export(&destination, &report, replace, cancellation)?;
        Ok(SaveOutcome {
            export,
            source_snapshot: snapshot,
        })
    }

    pub fn create_text_file(
        &self,
        destination_dir: &Path,
        text: &str,
        cancellation: &CancellationToken,
    ) -> Result<CreatedFileOutcome, TransferError> {
        check_cancel(cancellation)?;
        if text.is_empty() {
            return Err(TransferError::EmptyText);
        }
        self.create_named_bytes_file(
            destination_dir,
            PASTED_TEXT_FILENAME,
            text.as_bytes(),
            cancellation,
        )
    }

    pub fn create_image_file(
        &self,
        destination_dir: &Path,
        image_bytes: &[u8],
        cancellation: &CancellationToken,
    ) -> Result<CreatedFileOutcome, TransferError> {
        check_cancel(cancellation)?;
        self.create_named_bytes_file(
            destination_dir,
            PASTED_IMAGE_FILENAME,
            image_bytes,
            cancellation,
        )
    }

    pub fn execute_job(
        &self,
        request: &JobRequest,
        cancellation: &CancellationToken,
    ) -> JobOutcome {
        match self.execute_request(request, cancellation) {
            Ok(output) => JobOutcome::Success(output),
            Err(TransferError::Cancelled) => JobOutcome::Cancelled,
            Err(error) => JobOutcome::Failed(JobError::new(error.to_string())),
        }
    }

    fn execute_request(
        &self,
        request: &JobRequest,
        cancellation: &CancellationToken,
    ) -> Result<JobOutput, TransferError> {
        check_cancel(cancellation)?;
        match request {
            JobRequest::ScanWorkspace { root } => {
                let snapshot = scan_workspace_with_cancellation(root, cancellation)
                    .map_err(|error| map_scan_error(root, error))?;
                Ok(JobOutput::Scan(snapshot.to_scan_result()))
            }
            JobRequest::CreateFolder { parent, name } => {
                let entry = self.create_folder(parent, name, cancellation)?;
                Ok(JobOutput::Paths(vec![entry.path]))
            }
            JobRequest::CreateFile { parent, name } => {
                let entry = self.create_file(parent, name, cancellation)?;
                Ok(JobOutput::Paths(vec![entry.path]))
            }
            JobRequest::Rename {
                source,
                destination,
            } => {
                let outcome = self.rename(source, destination, cancellation)?;
                Ok(JobOutput::Paths(vec![outcome.destination]))
            }
            JobRequest::Copy {
                sources,
                destination_dir,
            } => {
                let outcome = self.copy(sources, destination_dir, cancellation)?;
                Ok(JobOutput::Paths(
                    outcome
                        .entries
                        .into_iter()
                        .map(|entry| entry.path)
                        .collect(),
                ))
            }
            JobRequest::Move {
                sources,
                destination_dir,
            } => {
                let outcome = self.move_entries(sources, destination_dir, cancellation)?;
                Ok(JobOutput::Paths(
                    outcome
                        .moved
                        .into_iter()
                        .map(|entry| entry.destination_path)
                        .collect(),
                ))
            }
            JobRequest::Import {
                sources,
                destination_dir,
            } => {
                let outcome = self.import(sources, destination_dir, cancellation)?;
                Ok(JobOutput::Paths(
                    outcome
                        .entries
                        .into_iter()
                        .map(|entry| entry.path)
                        .collect(),
                ))
            }
            JobRequest::CopyOut {
                sources,
                destination_dir,
                replace,
            } => {
                let outcome = self.copy_out(sources, destination_dir, *replace, cancellation)?;
                Ok(JobOutput::Paths(outcome.destination_paths))
            }
            JobRequest::Save {
                workspace_root,
                destination_dir,
                replace,
            } => {
                let canonical_root = fs::canonicalize(workspace_root).map_err(|error| {
                    io_error("canonicalize save workspace root", workspace_root, error)
                })?;
                if canonical_root != self.workspace_root {
                    return Err(TransferError::InvalidPath {
                        path: workspace_root.clone(),
                        message: "save workspace root does not match the transfer engine"
                            .to_string(),
                    });
                }
                let outcome = self.save(destination_dir, *replace, cancellation)?;
                Ok(JobOutput::Paths(outcome.export.destination_paths))
            }
            JobRequest::PlanSave { destination_dir } => {
                let report = self.plan_save(destination_dir, cancellation)?;
                Ok(JobOutput::Collision(Box::new(report)))
            }
            JobRequest::PlanCopyOut {
                sources,
                destination_dir,
            } => {
                let report = self.plan_copy_out(sources, destination_dir, cancellation)?;
                Ok(JobOutput::Collision(Box::new(report)))
            }
            JobRequest::CreateTextFile {
                destination_dir,
                text,
            } => {
                let outcome = self.create_text_file(destination_dir, text, cancellation)?;
                Ok(JobOutput::Paths(vec![outcome.entry.path]))
            }
            JobRequest::CreateImageFile {
                destination_dir,
                bytes,
            } => {
                let outcome = self.create_image_file(destination_dir, bytes, cancellation)?;
                Ok(JobOutput::Paths(vec![outcome.entry.path]))
            }
            JobRequest::DeleteExternal { paths } => {
                for path in paths {
                    check_cancel(cancellation)?;
                    remove_entry_no_follow(path)
                        .map_err(|error| io_error("delete entry", path, error))?;
                }
                Ok(JobOutput::Unit)
            }
            JobRequest::Trash { .. } => Err(TransferError::UnsupportedRequest("trash")),
            JobRequest::Restore { .. } => Err(TransferError::UnsupportedRequest("restore")),
            JobRequest::ExtractArchive { .. } => {
                Err(TransferError::UnsupportedRequest("archive extraction"))
            }
            JobRequest::DecompressFile { .. } => {
                Err(TransferError::UnsupportedRequest("decompression"))
            }
        }
    }

    fn create_named_bytes_file(
        &self,
        destination_dir: &Path,
        default_name: &str,
        bytes: &[u8],
        cancellation: &CancellationToken,
    ) -> Result<CreatedFileOutcome, TransferError> {
        check_cancel(cancellation)?;
        let destination = self.validate_workspace_dir(destination_dir)?;
        let (temp_path, mut file) = create_temp_file(&destination)?;
        let mut guard = TempFileGuard::new(temp_path);
        let mut offset = 0usize;
        while offset < bytes.len() {
            check_cancel(cancellation)?;
            let end = (offset + COPY_CHUNK_SIZE).min(bytes.len());
            file.write_all(&bytes[offset..end])
                .map_err(|error| io_error("write clipboard file", guard.path(), error))?;
            offset = end;
        }
        check_cancel(cancellation)?;
        file.flush()
            .map_err(|error| io_error("flush clipboard file", guard.path(), error))?;
        drop(file);
        check_cancel(cancellation)?;
        let (name, final_path) = commit_staged_entry(
            guard.path(),
            &destination,
            default_name,
            EntryKind::File,
            cancellation,
        )?;
        guard.disarm();
        let entry = self.created_entry(final_path, destination, name, EntryKind::File);
        Ok(CreatedFileOutcome {
            entry,
            bytes_written: bytes.len() as u64,
        })
    }

    fn commit_staged_entries(
        &self,
        staged_entries: Vec<StagedEntry>,
        destination_dir: &Path,
        cancellation: &CancellationToken,
    ) -> Result<Vec<CreatedEntry>, TransferError> {
        let mut committed_paths = Vec::with_capacity(staged_entries.len());
        let mut created = Vec::with_capacity(staged_entries.len());
        for staged in staged_entries {
            if let Err(error) = check_cancel(cancellation) {
                rollback_created_paths(&committed_paths);
                return Err(error);
            }
            match commit_staged_entry(
                &staged.path,
                destination_dir,
                &staged.name,
                staged.kind,
                cancellation,
            ) {
                Ok((name, destination_path)) => {
                    let entry = self.created_entry(
                        destination_path,
                        destination_dir.to_path_buf(),
                        name,
                        staged.kind,
                    );
                    committed_paths.push(entry.path.clone());
                    created.push(entry);
                }
                Err(error) => {
                    rollback_created_paths(&committed_paths);
                    return Err(error);
                }
            }
        }
        Ok(created)
    }

    fn build_copy_out_plan(
        &self,
        snapshot: &ScanSnapshot,
        sources: &[PathBuf],
    ) -> Result<Vec<PlannedEntry>, TransferError> {
        let mut entries = Vec::new();
        let mut seen_targets: HashSet<PathBuf> = HashSet::new();
        for source in sources {
            let (source_path, _) = self.validate_workspace_entry(source)?;
            let source_relative = self.relative_of(&source_path);
            let source_relative_text = self.relative_string(&source_relative);
            let source_name = source_name(&source_path)?;
            let prefix = format!("{source_relative_text}/");
            let mut matched = false;
            for entry in &snapshot.entries {
                let destination_relative = if entry.relative_path == source_relative_text {
                    PathBuf::from(&source_name)
                } else if let Some(suffix) = entry.relative_path.strip_prefix(&prefix) {
                    PathBuf::from(format!("{source_name}/{suffix}"))
                } else {
                    continue;
                };
                matched = true;
                if !seen_targets.insert(destination_relative.clone()) {
                    return Err(TransferError::DuplicateDestinationName(
                        destination_relative.to_string_lossy().into_owned(),
                    ));
                }
                entries.push(PlannedEntry {
                    source_path: self.workspace_root.join(&entry.relative_path),
                    relative_path: destination_relative,
                    kind: entry_kind_from_node(entry.kind),
                });
            }
            if !matched {
                return Err(TransferError::SourceMissing(source_path));
            }
        }
        Ok(entries)
    }

    fn build_save_plan(&self, snapshot: &ScanSnapshot) -> Vec<PlannedEntry> {
        snapshot
            .entries
            .iter()
            .map(|entry| PlannedEntry {
                source_path: self.workspace_root.join(&entry.relative_path),
                relative_path: PathBuf::from(&entry.relative_path),
                kind: entry_kind_from_node(entry.kind),
            })
            .collect()
    }

    fn plan_collisions(
        &self,
        destination_dir: &Path,
        entries: Vec<PlannedEntry>,
    ) -> Result<CollisionReport, TransferError> {
        let mut conflicts = Vec::new();
        let mut type_conflicts = Vec::new();
        let mut blocked: Vec<PathBuf> = Vec::new();
        for entry in &entries {
            if blocked
                .iter()
                .any(|blocked_path| entry.relative_path.starts_with(blocked_path))
            {
                continue;
            }
            let destination_path = destination_dir.join(&entry.relative_path);
            match fs::symlink_metadata(&destination_path) {
                Ok(metadata) => match TargetKind::from_metadata(&metadata) {
                    TargetKind::File => match entry.kind {
                        EntryKind::File => conflicts.push(Collision {
                            source_path: entry.source_path.clone(),
                            relative_path: entry.relative_path.clone(),
                            destination_path,
                            kind: CollisionKind::FileOverwrite,
                        }),
                        EntryKind::Folder => {
                            type_conflicts.push(TypeConflict {
                                source_path: entry.source_path.clone(),
                                relative_path: entry.relative_path.clone(),
                                destination_path,
                                source_kind: entry.kind,
                                target_kind: TargetKind::File,
                            });
                            blocked.push(entry.relative_path.clone());
                        }
                    },
                    TargetKind::Folder => match entry.kind {
                        EntryKind::Folder => conflicts.push(Collision {
                            source_path: entry.source_path.clone(),
                            relative_path: entry.relative_path.clone(),
                            destination_path,
                            kind: CollisionKind::FolderMerge,
                        }),
                        EntryKind::File => {
                            type_conflicts.push(TypeConflict {
                                source_path: entry.source_path.clone(),
                                relative_path: entry.relative_path.clone(),
                                destination_path,
                                source_kind: entry.kind,
                                target_kind: TargetKind::Folder,
                            });
                            blocked.push(entry.relative_path.clone());
                        }
                    },
                    target_kind => {
                        type_conflicts.push(TypeConflict {
                            source_path: entry.source_path.clone(),
                            relative_path: entry.relative_path.clone(),
                            destination_path,
                            source_kind: entry.kind,
                            target_kind,
                        });
                        blocked.push(entry.relative_path.clone());
                    }
                },
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(io_error(
                        "inspect destination entry",
                        &destination_path,
                        error,
                    ));
                }
            }
        }
        Ok(CollisionReport {
            destination_dir: destination_dir.to_path_buf(),
            entries,
            conflicts,
            type_conflicts,
        })
    }

    fn execute_export(
        &self,
        destination_dir: &Path,
        report: &CollisionReport,
        replace: bool,
        cancellation: &CancellationToken,
    ) -> Result<ExportOutcome, TransferError> {
        match report.decision(replace)? {
            CollisionDecision::NoConflict | CollisionDecision::Replace => {}
            CollisionDecision::Cancel => {
                return Err(TransferError::ConflictsPresent {
                    count: report.conflicts.len(),
                });
            }
        }
        let mut copied_files = 0usize;
        let mut replaced_files = 0usize;
        let mut created_folders = 0usize;
        let mut merged_folders = 0usize;
        let mut destination_paths = Vec::new();

        for entry in &report.entries {
            check_cancel(cancellation)?;
            let destination_path = destination_dir.join(&entry.relative_path);
            match entry.kind {
                EntryKind::Folder => {
                    let parent =
                        destination_path
                            .parent()
                            .ok_or_else(|| TransferError::InvalidPath {
                                path: destination_path.clone(),
                                message: "destination folder has no parent".to_string(),
                            })?;
                    ensure_real_directory(parent)?;
                    match fs::symlink_metadata(&destination_path) {
                        Ok(metadata) => match TargetKind::from_metadata(&metadata) {
                            TargetKind::Folder => {
                                merged_folders += 1;
                                destination_paths.push(destination_path);
                            }
                            target_kind => {
                                return Err(self.type_conflict_error(
                                    &entry.source_path,
                                    &entry.relative_path,
                                    &destination_path,
                                    entry.kind,
                                    target_kind,
                                ));
                            }
                        },
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                            fs::create_dir(&destination_path).map_err(|error| {
                                io_error("create destination folder", &destination_path, error)
                            })?;
                            created_folders += 1;
                            destination_paths.push(destination_path);
                        }
                        Err(error) => {
                            return Err(io_error(
                                "inspect destination folder",
                                &destination_path,
                                error,
                            ));
                        }
                    }
                }
                EntryKind::File => {
                    let parent =
                        destination_path
                            .parent()
                            .ok_or_else(|| TransferError::InvalidPath {
                                path: destination_path.clone(),
                                message: "destination file has no parent".to_string(),
                            })?;
                    ensure_real_directory(parent)?;
                    let existed_as_file = match fs::symlink_metadata(&destination_path) {
                        Ok(metadata) => match TargetKind::from_metadata(&metadata) {
                            TargetKind::File => {
                                if !replace {
                                    return Err(TransferError::ConflictsPresent { count: 1 });
                                }
                                true
                            }
                            target_kind => {
                                return Err(self.type_conflict_error(
                                    &entry.source_path,
                                    &entry.relative_path,
                                    &destination_path,
                                    entry.kind,
                                    target_kind,
                                ));
                            }
                        },
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
                        Err(error) => {
                            return Err(io_error(
                                "inspect destination file",
                                &destination_path,
                                error,
                            ));
                        }
                    };

                    let (mut guard, _) = stage_file(&entry.source_path, parent, cancellation)?;
                    check_cancel(cancellation)?;
                    match fs::symlink_metadata(&destination_path) {
                        Ok(metadata) => match TargetKind::from_metadata(&metadata) {
                            TargetKind::File => {
                                if !replace || !existed_as_file {
                                    return Err(TransferError::ConflictsPresent { count: 1 });
                                }
                            }
                            target_kind => {
                                return Err(self.type_conflict_error(
                                    &entry.source_path,
                                    &entry.relative_path,
                                    &destination_path,
                                    entry.kind,
                                    target_kind,
                                ));
                            }
                        },
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                        Err(error) => {
                            return Err(io_error(
                                "revalidate destination file",
                                &destination_path,
                                error,
                            ));
                        }
                    }
                    check_cancel(cancellation)?;
                    fs::rename(guard.path(), &destination_path).map_err(|error| {
                        io_error("commit destination file", &destination_path, error)
                    })?;
                    guard.disarm();
                    copied_files += 1;
                    if existed_as_file {
                        replaced_files += 1;
                    }
                    destination_paths.push(destination_path);
                }
            }
        }

        Ok(ExportOutcome {
            destination_dir: destination_dir.to_path_buf(),
            collisions: report.clone(),
            copied_files,
            replaced_files,
            created_folders,
            merged_folders,
            destination_paths,
            skipped: Vec::new(),
        })
    }

    fn type_conflict_error(
        &self,
        source_path: &Path,
        relative_path: &Path,
        destination_path: &Path,
        source_kind: EntryKind,
        target_kind: TargetKind,
    ) -> TransferError {
        let destination_dir = destination_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| self.workspace_root.clone());
        TransferError::TypeConflict(Box::new(CollisionReport {
            destination_dir,
            entries: Vec::new(),
            conflicts: Vec::new(),
            type_conflicts: vec![TypeConflict {
                source_path: source_path.to_path_buf(),
                relative_path: relative_path.to_path_buf(),
                destination_path: destination_path.to_path_buf(),
                source_kind,
                target_kind,
            }],
        }))
    }

    fn scan_workspace_snapshot(
        &self,
        cancellation: &CancellationToken,
    ) -> Result<ScanSnapshot, TransferError> {
        let snapshot = scan_workspace_with_cancellation(&self.workspace_root, cancellation)
            .map_err(|error| map_scan_error(&self.workspace_root, error))?;
        if let Some(unsupported) = snapshot.unsupported.first() {
            return Err(TransferError::UnsupportedEntry {
                path: self.workspace_root.join(&unsupported.relative_path),
                kind: unsupported.kind,
            });
        }
        Ok(snapshot)
    }

    fn validate_export_destination(&self, destination: &Path) -> Result<PathBuf, TransferError> {
        if !destination.is_absolute() {
            return Err(TransferError::NotAbsolute(destination.to_path_buf()));
        }
        if destination.as_os_str().as_bytes().contains(&0) {
            return Err(TransferError::InvalidPath {
                path: destination.to_path_buf(),
                message: "path contains a NUL byte".to_string(),
            });
        }
        match fs::symlink_metadata(destination) {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(TransferError::DestinationMissing(destination.to_path_buf()));
            }
            Err(error) => {
                return Err(io_error(
                    "inspect destination directory",
                    destination,
                    error,
                ));
            }
        }
        let canonical = fs::canonicalize(destination)
            .map_err(|error| io_error("canonicalize destination", destination, error))?;
        let metadata = fs::metadata(&canonical)
            .map_err(|error| io_error("inspect destination directory", &canonical, error))?;
        if !metadata.is_dir() {
            return Err(TransferError::NotDirectory(destination.to_path_buf()));
        }
        if canonical == self.workspace_root || canonical.starts_with(&self.workspace_root) {
            return Err(TransferError::DestinationInsideWorkspace(canonical));
        }
        Ok(canonical)
    }

    fn validate_workspace_dir(&self, path: &Path) -> Result<PathBuf, TransferError> {
        let relative = self.workspace_relative(path)?;
        if relative.as_os_str().is_empty() {
            match fs::symlink_metadata(&self.workspace_root) {
                Ok(metadata) if metadata.file_type().is_symlink() => {
                    return Err(TransferError::WorkspaceRootSymlink(
                        self.workspace_root.clone(),
                    ));
                }
                Ok(metadata) if metadata.is_dir() => return Ok(self.workspace_root.clone()),
                Ok(_) => {
                    return Err(TransferError::WorkspaceRootNotDirectory(
                        self.workspace_root.clone(),
                    ));
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    return Err(TransferError::WorkspaceRootMissing(
                        self.workspace_root.clone(),
                    ));
                }
                Err(error) => {
                    return Err(io_error(
                        "inspect workspace root",
                        &self.workspace_root,
                        error,
                    ));
                }
            }
        }
        let mut current = self.workspace_root.clone();
        for component in relative.components() {
            current.push(component.as_os_str());
            let metadata = match fs::symlink_metadata(&current) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    return Err(TransferError::DestinationMissing(current));
                }
                Err(error) => {
                    return Err(io_error("inspect workspace directory", &current, error));
                }
            };
            if metadata.file_type().is_symlink() {
                return Err(TransferError::SymlinkNotAllowed(current));
            }
            if !metadata.is_dir() {
                return Err(TransferError::NotDirectory(current));
            }
        }
        Ok(current)
    }

    fn validate_workspace_entry(&self, path: &Path) -> Result<(PathBuf, EntryKind), TransferError> {
        let relative = self.workspace_relative(path)?;
        if relative.as_os_str().is_empty() {
            return Err(TransferError::SourceIsWorkspaceRoot);
        }
        let component_count = relative.components().count();
        let mut current = self.workspace_root.clone();
        for (index, component) in relative.components().enumerate() {
            current.push(component.as_os_str());
            let metadata = match fs::symlink_metadata(&current) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    return Err(TransferError::SourceMissing(current));
                }
                Err(error) => {
                    return Err(io_error("inspect workspace entry", &current, error));
                }
            };
            if metadata.file_type().is_symlink() {
                return Err(TransferError::SymlinkNotAllowed(current));
            }
            if index + 1 == component_count {
                let kind = match supported_kind(metadata) {
                    Ok(kind) => kind,
                    Err(kind) => {
                        return Err(TransferError::UnsupportedEntry {
                            path: current,
                            kind,
                        });
                    }
                };
                return Ok((current, kind));
            }
            if !metadata.is_dir() {
                return Err(TransferError::InvalidPath {
                    path: current,
                    message: "a parent component is not a directory".to_string(),
                });
            }
        }
        Err(TransferError::SourceMissing(path.to_path_buf()))
    }

    fn ensure_missing(&self, path: &Path) -> Result<(), TransferError> {
        match fs::symlink_metadata(path) {
            Ok(_) => Err(TransferError::DestinationExists(path.to_path_buf())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(io_error("inspect destination path", path, error)),
        }
    }

    fn workspace_relative(&self, path: &Path) -> Result<PathBuf, TransferError> {
        if !path.is_absolute() {
            return Err(TransferError::NotAbsolute(path.to_path_buf()));
        }
        if path.as_os_str().as_bytes().contains(&0) {
            return Err(TransferError::InvalidPath {
                path: path.to_path_buf(),
                message: "path contains a NUL byte".to_string(),
            });
        }
        let mut normalized = PathBuf::new();
        for component in path.components() {
            match component {
                Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
                Component::RootDir => normalized.push(component.as_os_str()),
                Component::CurDir => {}
                Component::ParentDir => {
                    return Err(TransferError::InvalidPath {
                        path: path.to_path_buf(),
                        message: "path contains '..'".to_string(),
                    });
                }
                Component::Normal(part) => normalized.push(part),
            }
        }
        if normalized == self.workspace_root {
            return Ok(PathBuf::new());
        }
        normalized
            .strip_prefix(&self.workspace_root)
            .map(Path::to_path_buf)
            .map_err(|_| TransferError::OutsideWorkspace(path.to_path_buf()))
    }

    fn relative_of(&self, path: &Path) -> PathBuf {
        path.strip_prefix(&self.workspace_root)
            .map(Path::to_path_buf)
            .unwrap_or_else(|_| path.to_path_buf())
    }

    fn relative_string(&self, relative: &Path) -> String {
        relative.to_string_lossy().into_owned()
    }

    fn created_entry(
        &self,
        path: PathBuf,
        parent: PathBuf,
        name: String,
        kind: EntryKind,
    ) -> CreatedEntry {
        let relative_path = self.relative_string(&self.relative_of(&path));
        CreatedEntry {
            path,
            parent,
            name,
            relative_path,
            kind,
        }
    }
}

struct MovePlanItem {
    source_path: PathBuf,
    source_parent: PathBuf,
    source_relative: PathBuf,
    name: String,
    kind: EntryKind,
    target_path: PathBuf,
    target_relative: PathBuf,
}

struct StagedEntry {
    path: PathBuf,
    name: String,
    kind: EntryKind,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum UnsupportedPolicy {
    Reject,
    Skip,
}

struct TempFileGuard {
    path: PathBuf,
    armed: bool,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

struct StagingDirectoryGuard {
    path: PathBuf,
}

impl StagingDirectoryGuard {
    fn new(path: PathBuf) -> Self {
        Self { path }
    }
}

impl Drop for StagingDirectoryGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn map_scan_error(root: &Path, error: ScanError) -> TransferError {
    match error {
        ScanError::Cancelled => TransferError::Cancelled,
        other => TransferError::Io {
            operation: "scan workspace",
            path: root.to_path_buf(),
            message: other.to_string(),
        },
    }
}

fn entry_kind_from_node(kind: NodeKind) -> EntryKind {
    match kind {
        NodeKind::File => EntryKind::File,
        NodeKind::Folder => EntryKind::Folder,
    }
}

fn supported_kind(metadata: Metadata) -> Result<EntryKind, UnsupportedKind> {
    let file_type = metadata.file_type();
    if file_type.is_symlink() {
        return Err(UnsupportedKind::Symlink);
    }
    if file_type.is_dir() {
        return Ok(EntryKind::Folder);
    }
    if file_type.is_file() {
        return Ok(EntryKind::File);
    }
    Err(special_kind(&file_type))
}

fn special_kind(file_type: &fs::FileType) -> UnsupportedKind {
    if file_type.is_symlink() {
        UnsupportedKind::Symlink
    } else if file_type.is_socket() {
        UnsupportedKind::Socket
    } else if file_type.is_fifo() {
        UnsupportedKind::Fifo
    } else if file_type.is_block_device() {
        UnsupportedKind::BlockDevice
    } else if file_type.is_char_device() {
        UnsupportedKind::CharDevice
    } else {
        UnsupportedKind::Other
    }
}

fn inspect_external_source(source: &Path) -> Result<Metadata, TransferError> {
    if !source.is_absolute() {
        return Err(TransferError::NotAbsolute(source.to_path_buf()));
    }
    if source.as_os_str().as_bytes().contains(&0) {
        return Err(TransferError::InvalidPath {
            path: source.to_path_buf(),
            message: "path contains a NUL byte".to_string(),
        });
    }
    match fs::symlink_metadata(source) {
        Ok(metadata) => Ok(metadata),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Err(TransferError::SourceMissing(source.to_path_buf()))
        }
        Err(error) => Err(io_error("inspect import source", source, error)),
    }
}

fn source_name(source: &Path) -> Result<String, TransferError> {
    let name = source
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| TransferError::InvalidPath {
            path: source.to_path_buf(),
            message: "entry name is not valid UTF-8".to_string(),
        })?;
    validate_name(name).map_err(TransferError::InvalidName)?;
    Ok(name.to_string())
}

fn ensure_real_directory(path: &Path) -> Result<(), TransferError> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(TransferError::DestinationMissing(path.to_path_buf()));
        }
        Err(error) => return Err(io_error("inspect destination directory", path, error)),
    };
    if metadata.file_type().is_symlink() {
        return Err(TransferError::SymlinkNotAllowed(path.to_path_buf()));
    }
    if !metadata.is_dir() {
        return Err(TransferError::NotDirectory(path.to_path_buf()));
    }
    Ok(())
}

fn skipped_entry(path: &Path, kind: UnsupportedKind) -> SkippedEntry {
    SkippedEntry {
        path: path.to_path_buf(),
        kind,
        message: format!("Skipped unsupported {kind} entry: {}", path.display()),
    }
}

fn copy_source_tree(
    source: &Path,
    staged_target: &Path,
    policy: UnsupportedPolicy,
    cancellation: &CancellationToken,
    skipped: &mut Vec<SkippedEntry>,
) -> Result<bool, TransferError> {
    check_cancel(cancellation)?;
    let metadata = match fs::symlink_metadata(source) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(TransferError::SourceMissing(source.to_path_buf()));
        }
        Err(error) => return Err(io_error("inspect source", source, error)),
    };
    let kind = match supported_kind(metadata) {
        Ok(kind) => kind,
        Err(kind) => match policy {
            UnsupportedPolicy::Reject => {
                return Err(TransferError::UnsupportedEntry {
                    path: source.to_path_buf(),
                    kind,
                });
            }
            UnsupportedPolicy::Skip => {
                skipped.push(skipped_entry(source, kind));
                return Ok(false);
            }
        },
    };
    match kind {
        EntryKind::File => {
            copy_file_to_staged(source, staged_target, cancellation)?;
            Ok(true)
        }
        EntryKind::Folder => {
            fs::create_dir(staged_target)
                .map_err(|error| io_error("create staged folder", staged_target, error))?;
            let reader = fs::read_dir(source)
                .map_err(|error| io_error("read source folder", source, error))?;
            let mut children = Vec::new();
            for entry in reader {
                check_cancel(cancellation)?;
                let entry = entry.map_err(|error| io_error("read source folder", source, error))?;
                children.push(entry);
            }
            children.sort_by_key(|entry| entry.file_name());
            for child in children {
                check_cancel(cancellation)?;
                let child_name = child.file_name();
                let child_source = child.path();
                let Some(child_name_text) = child_name.to_str() else {
                    let skip = skipped_entry(&child_source, UnsupportedKind::NonUtf8Name);
                    match policy {
                        UnsupportedPolicy::Reject => {
                            return Err(TransferError::UnsupportedEntry {
                                path: child_source,
                                kind: UnsupportedKind::NonUtf8Name,
                            });
                        }
                        UnsupportedPolicy::Skip => {
                            skipped.push(skip);
                            continue;
                        }
                    }
                };
                let child_target = staged_target.join(child_name_text);
                copy_source_tree(&child_source, &child_target, policy, cancellation, skipped)?;
            }
            Ok(true)
        }
    }
}

fn copy_file_to_staged(
    source: &Path,
    staged_target: &Path,
    cancellation: &CancellationToken,
) -> Result<(), TransferError> {
    check_cancel(cancellation)?;
    let metadata = match fs::symlink_metadata(source) {
        Ok(metadata) => metadata,
        Err(error) => return Err(io_error("inspect source file", source, error)),
    };
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(STAGING_FILE_MODE)
        .open(staged_target)
        .map_err(|error| io_error("create staged file", staged_target, error))?;
    let mut guard = TempFileGuard::new(staged_target.to_path_buf());
    copy_file_into(source, &mut file, cancellation)?;
    file.flush()
        .map_err(|error| io_error("flush staged file", staged_target, error))?;
    drop(file);
    let _ = fs::set_permissions(staged_target, metadata.permissions());
    guard.disarm();
    Ok(())
}

fn copy_file_into(
    source: &Path,
    destination: &mut File,
    cancellation: &CancellationToken,
) -> Result<u64, TransferError> {
    let metadata = match fs::symlink_metadata(source) {
        Ok(metadata) => metadata,
        Err(error) => return Err(io_error("inspect source file", source, error)),
    };
    let file_type = metadata.file_type();
    if file_type.is_symlink() {
        return Err(TransferError::SymlinkNotAllowed(source.to_path_buf()));
    }
    if !file_type.is_file() {
        return Err(TransferError::InvalidPath {
            path: source.to_path_buf(),
            message: "source is not a regular file".to_string(),
        });
    }
    let mut input =
        File::open(source).map_err(|error| io_error("open source file", source, error))?;
    let mut buffer = [0u8; COPY_CHUNK_SIZE];
    let mut total = 0u64;
    loop {
        check_cancel(cancellation)?;
        let read = input
            .read(&mut buffer)
            .map_err(|error| io_error("read source file", source, error))?;
        if read == 0 {
            break;
        }
        check_cancel(cancellation)?;
        let chunk = &buffer[..read];
        destination
            .write_all(chunk)
            .map_err(|error| io_error("write staged file", source, error))?;
        total = total.saturating_add(read as u64);
    }
    Ok(total)
}

fn stage_file(
    source: &Path,
    parent: &Path,
    cancellation: &CancellationToken,
) -> Result<(TempFileGuard, u64), TransferError> {
    check_cancel(cancellation)?;
    let metadata = match fs::symlink_metadata(source) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(TransferError::SourceMissing(source.to_path_buf()));
        }
        Err(error) => return Err(io_error("inspect source file", source, error)),
    };
    let (temp_path, mut file) = create_temp_file(parent)?;
    let guard = TempFileGuard::new(temp_path);
    let written = copy_file_into(source, &mut file, cancellation)?;
    file.flush()
        .map_err(|error| io_error("flush staged file", guard.path(), error))?;
    drop(file);
    let _ = fs::set_permissions(guard.path(), metadata.permissions());
    Ok((guard, written))
}

fn create_temp_file(parent: &Path) -> Result<(PathBuf, File), TransferError> {
    loop {
        let candidate = parent.join(format!("{TEMP_FILE_PREFIX}{}", temporary_component()));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(STAGING_FILE_MODE)
            .open(&candidate)
        {
            Ok(file) => return Ok((candidate, file)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(io_error("create staging file", &candidate, error)),
        }
    }
}

fn create_staging_dir(parent: &Path) -> Result<PathBuf, TransferError> {
    loop {
        let candidate = parent.join(format!(
            "{STAGING_DIRECTORY_PREFIX}{}",
            temporary_component()
        ));
        let mut builder = DirBuilder::new();
        builder.mode(STAGING_DIRECTORY_MODE);
        match builder.create(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(io_error("create staging directory", &candidate, error)),
        }
    }
}

fn temporary_component() -> String {
    let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    format!("{}-{nanos}-{counter}", std::process::id())
}

fn commit_staged_entry(
    staged_path: &Path,
    destination_dir: &Path,
    original_name: &str,
    kind: EntryKind,
    cancellation: &CancellationToken,
) -> Result<(String, PathBuf), TransferError> {
    check_cancel(cancellation)?;
    let mut number: u32 = 1;
    loop {
        check_cancel(cancellation)?;
        let candidate_name = if number == 1 {
            original_name.to_string()
        } else {
            numbered_name(original_name, kind, number)
        };
        let candidate_path = destination_dir.join(&candidate_name);
        match kind {
            EntryKind::File => {
                match OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(STAGING_FILE_MODE)
                    .open(&candidate_path)
                {
                    Ok(marker) => {
                        drop(marker);
                        if let Err(error) = check_cancel(cancellation) {
                            let _ = fs::remove_file(&candidate_path);
                            return Err(error);
                        }
                        match fs::rename(staged_path, &candidate_path) {
                            Ok(()) => return Ok((candidate_name, candidate_path)),
                            Err(error) => {
                                let _ = fs::remove_file(&candidate_path);
                                return Err(io_error("commit staged file", &candidate_path, error));
                            }
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(error) => {
                        return Err(io_error("reserve destination file", &candidate_path, error));
                    }
                }
            }
            EntryKind::Folder => match fs::create_dir(&candidate_path) {
                Ok(()) => {
                    if let Err(error) = check_cancel(cancellation) {
                        let _ = fs::remove_dir(&candidate_path);
                        return Err(error);
                    }
                    match fs::rename(staged_path, &candidate_path) {
                        Ok(()) => return Ok((candidate_name, candidate_path)),
                        Err(error) => {
                            let _ = fs::remove_dir(&candidate_path);
                            return Err(io_error("commit staged folder", &candidate_path, error));
                        }
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => {
                    return Err(io_error(
                        "reserve destination folder",
                        &candidate_path,
                        error,
                    ));
                }
            },
        }
        number = match number.checked_add(1) {
            Some(next) => next,
            None => {
                return Err(TransferError::Io {
                    operation: "generate unique destination name",
                    path: destination_dir.to_path_buf(),
                    message: "numbered name space exhausted".to_string(),
                });
            }
        };
    }
}

pub fn numbered_name(name: &str, kind: EntryKind, number: u32) -> String {
    if number <= 1 {
        return name.to_string();
    }
    match kind {
        EntryKind::Folder => format!("{name} ({number})"),
        EntryKind::File => {
            let path = Path::new(name);
            let stem = path.file_stem().and_then(|value| value.to_str());
            let extension = path.extension().and_then(|value| value.to_str());
            match (stem, extension) {
                (Some(stem), Some(extension)) => format!("{stem} ({number}).{extension}"),
                _ => format!("{name} ({number})"),
            }
        }
    }
}

pub fn unique_name(directory: &Path, name: &str, kind: EntryKind) -> String {
    let mut number: u32 = 1;
    loop {
        let candidate = if number == 1 {
            name.to_string()
        } else {
            numbered_name(name, kind, number)
        };
        match fs::symlink_metadata(directory.join(&candidate)) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return candidate,
            _ => {}
        }
        number = match number.checked_add(1) {
            Some(next) => next,
            None => return numbered_name(name, kind, u32::MAX),
        };
    }
}

fn rollback_moves(completed: &[(PathBuf, PathBuf)]) {
    for (source, target) in completed.iter().rev() {
        let _ = fs::rename(target, source);
    }
}

fn rollback_created_paths(paths: &[PathBuf]) {
    for path in paths.iter().rev() {
        let _ = remove_entry_no_follow(path);
    }
}

fn remove_entry_no_follow(path: &Path) -> std::io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => fs::remove_file(path),
        Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};
    use std::os::unix::net::UnixListener;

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

    struct WorkspaceFixture {
        _fixture: TempFixture,
        root: PathBuf,
        engine: TransferEngine,
    }

    impl WorkspaceFixture {
        fn new(label: &str) -> Self {
            let fixture = TempFixture::new(label);
            let root = fixture.path().join("workspace");
            fs::create_dir_all(&root).unwrap();
            let engine = TransferEngine::new(&root).unwrap();
            let root = engine.workspace_root().to_path_buf();
            Self {
                _fixture: fixture,
                root,
                engine,
            }
        }

        fn path(&self, relative: &str) -> PathBuf {
            self.root.join(relative)
        }

        fn outside(&self, relative: &str) -> PathBuf {
            self._fixture.path().join(relative)
        }

        fn write(&self, relative: &str, contents: &[u8]) -> PathBuf {
            let path = self.path(relative);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(&path, contents).unwrap();
            path
        }

        fn mkdir(&self, relative: &str) -> PathBuf {
            let path = self.path(relative);
            fs::create_dir_all(&path).unwrap();
            path
        }
    }

    fn has_staging_entries(directory: &Path) -> bool {
        fs::read_dir(directory).unwrap().any(|entry| {
            let name = entry.unwrap().file_name();
            let name = name.to_string_lossy();
            name.starts_with(STAGING_DIRECTORY_PREFIX) || name.starts_with(TEMP_FILE_PREFIX)
        })
    }

    #[test]
    fn create_folder_validates_names_parents_and_conflicts() {
        let fixture = WorkspaceFixture::new("create-folder");
        let token = CancellationToken::new();

        let created = fixture
            .engine
            .create_folder(&fixture.root, "alpha", &token)
            .unwrap();
        assert_eq!(created.path, fixture.path("alpha"));
        assert_eq!(created.relative_path, "alpha");
        assert_eq!(created.kind, EntryKind::Folder);
        assert!(fixture.path("alpha").is_dir());

        assert_eq!(
            fixture.engine.create_folder(&fixture.root, "alpha", &token),
            Err(TransferError::NameConflict("alpha".to_string()))
        );

        let nested = fixture
            .engine
            .create_folder(&fixture.path("alpha"), "child", &token)
            .unwrap();
        assert_eq!(nested.relative_path, "alpha/child");
        assert!(fixture.path("alpha/child").is_dir());

        let created_file = fixture
            .engine
            .create_file(&fixture.path("alpha"), "new.txt", &token)
            .unwrap();
        assert_eq!(created_file.relative_path, "alpha/new.txt");
        assert_eq!(created_file.kind, EntryKind::File);
        assert_eq!(fs::read(fixture.path("alpha/new.txt")).unwrap(), b"");
        assert_eq!(
            fixture
                .engine
                .create_file(&fixture.path("alpha"), "new.txt", &token),
            Err(TransferError::NameConflict("new.txt".to_string()))
        );

        for invalid in ["", "a/b", ".", ".."] {
            assert!(matches!(
                fixture.engine.create_folder(&fixture.root, invalid, &token),
                Err(TransferError::InvalidName(_))
            ));
        }

        fixture.write("plain.txt", b"content");
        assert_eq!(
            fixture
                .engine
                .create_folder(&fixture.path("plain.txt"), "child", &token),
            Err(TransferError::NotDirectory(fixture.path("plain.txt")))
        );
        assert_eq!(
            fixture
                .engine
                .create_folder(fixture._fixture.path(), "outside", &token),
            Err(TransferError::OutsideWorkspace(
                fixture._fixture.path().to_path_buf()
            ))
        );
        assert!(matches!(
            fixture
                .engine
                .create_folder(Path::new("relative"), "outside", &token),
            Err(TransferError::NotAbsolute(_))
        ));
    }

    #[test]
    fn rename_renames_within_parent_and_refuses_conflicts() {
        let fixture = WorkspaceFixture::new("rename");
        let token = CancellationToken::new();
        fixture.write("a.txt", b"alpha");
        fixture.write("b.txt", b"beta");
        fixture.mkdir("folder");
        fixture.mkdir("other");
        fixture.write("folder/note.txt", b"note");

        let outcome = fixture
            .engine
            .rename(&fixture.path("a.txt"), &fixture.path("c.txt"), &token)
            .unwrap();
        assert_eq!(outcome.name, "c.txt");
        assert_eq!(outcome.source_relative_path, "a.txt");
        assert_eq!(outcome.destination_relative_path, "c.txt");
        assert_eq!(outcome.kind, EntryKind::File);
        assert!(!fixture.path("a.txt").exists());
        assert_eq!(fs::read(fixture.path("c.txt")).unwrap(), b"alpha");

        assert_eq!(
            fixture
                .engine
                .rename(&fixture.path("c.txt"), &fixture.path("b.txt"), &token),
            Err(TransferError::DestinationExists(fixture.path("b.txt")))
        );
        assert_eq!(
            fixture
                .engine
                .rename(&fixture.path("missing.txt"), &fixture.path("x.txt"), &token),
            Err(TransferError::SourceMissing(fixture.path("missing.txt")))
        );
        assert!(matches!(
            fixture.engine.rename(
                &fixture.path("folder/note.txt"),
                &fixture.path("other/moved.txt"),
                &token
            ),
            Err(TransferError::RenameAcrossParents { .. })
        ));
        assert!(fixture.path("folder/note.txt").exists());
        assert!(matches!(
            fixture.engine.rename(
                &fixture.path("c.txt"),
                &fixture.outside("escape.txt"),
                &token
            ),
            Err(TransferError::OutsideWorkspace(_))
        ));
        assert!(matches!(
            fixture.engine.rename(
                &fixture.path("c.txt"),
                &fixture.path("sub/../escape.txt"),
                &token
            ),
            Err(TransferError::InvalidPath { .. })
        ));
    }

    #[test]
    fn internal_copy_duplicates_with_unique_names_and_preserves_sources() {
        let fixture = WorkspaceFixture::new("internal-copy");
        let token = CancellationToken::new();
        fixture.write("report.pdf", b"report body");
        fixture.write("folder/nested.txt", b"nested");
        fixture.mkdir("folder/empty");
        fixture.mkdir("target");

        let first = fixture
            .engine
            .copy(&[fixture.path("report.pdf")], &fixture.root, &token)
            .unwrap();
        assert_eq!(first.entries.len(), 1);
        assert_eq!(first.entries[0].name, "report (2).pdf");
        assert_eq!(first.entries[0].relative_path, "report (2).pdf");
        assert_eq!(
            fs::read(fixture.path("report (2).pdf")).unwrap(),
            b"report body"
        );
        assert_eq!(
            fs::read(fixture.path("report.pdf")).unwrap(),
            b"report body"
        );

        let second = fixture
            .engine
            .copy(&[fixture.path("report.pdf")], &fixture.root, &token)
            .unwrap();
        assert_eq!(second.entries[0].name, "report (3).pdf");
        assert!(fixture.path("report (3).pdf").exists());

        let folder_copy = fixture
            .engine
            .copy(&[fixture.path("folder")], &fixture.root, &token)
            .unwrap();
        assert_eq!(folder_copy.entries[0].name, "folder (2)");
        assert_eq!(
            fs::read(fixture.path("folder (2)/nested.txt")).unwrap(),
            b"nested"
        );
        assert!(fixture.path("folder (2)/empty").is_dir());
        assert_eq!(
            fs::read(fixture.path("folder/nested.txt")).unwrap(),
            b"nested"
        );

        let into_folder = fixture
            .engine
            .copy(
                &[fixture.path("report.pdf")],
                &fixture.path("target"),
                &token,
            )
            .unwrap();
        assert_eq!(into_folder.entries[0].relative_path, "target/report.pdf");
        let into_folder_again = fixture
            .engine
            .copy(
                &[fixture.path("report.pdf")],
                &fixture.path("target"),
                &token,
            )
            .unwrap();
        assert_eq!(
            into_folder_again.entries[0].relative_path,
            "target/report (2).pdf"
        );
        assert!(!has_staging_entries(&fixture.root));
        assert!(!has_staging_entries(&fixture.path("target")));
    }

    #[test]
    fn internal_copy_refuses_folder_into_descendant() {
        let fixture = WorkspaceFixture::new("copy-descendant");
        let token = CancellationToken::new();
        fixture.mkdir("outer/inner");
        assert!(matches!(
            fixture.engine.copy(
                &[fixture.path("outer")],
                &fixture.path("outer/inner"),
                &token
            ),
            Err(TransferError::WouldCopyIntoDescendant { .. })
        ));
        assert_eq!(fs::read_dir(fixture.path("outer")).unwrap().count(), 1);
        assert!(!has_staging_entries(&fixture.path("outer/inner")));
    }

    #[test]
    fn internal_move_reparents_and_move_to_root() {
        let fixture = WorkspaceFixture::new("move");
        let token = CancellationToken::new();
        fixture.mkdir("a");
        fixture.mkdir("b");
        fixture.mkdir("c");
        fixture.write("a/note.txt", b"note");

        let moved = fixture
            .engine
            .move_entries(&[fixture.path("a/note.txt")], &fixture.path("b"), &token)
            .unwrap();
        assert_eq!(moved.moved.len(), 1);
        assert_eq!(moved.moved[0].source_relative_path, "a/note.txt");
        assert_eq!(moved.moved[0].destination_relative_path, "b/note.txt");
        assert_eq!(moved.moved[0].name, "note.txt");
        assert!(!fixture.path("a/note.txt").exists());
        assert_eq!(fs::read(fixture.path("b/note.txt")).unwrap(), b"note");

        let root_move = fixture
            .engine
            .move_to_root(&[fixture.path("b/note.txt")], &token)
            .unwrap();
        assert_eq!(root_move.moved[0].destination_relative_path, "note.txt");
        assert!(fixture.path("note.txt").exists());
        assert!(!fixture.path("b/note.txt").exists());

        fixture.mkdir("a/child");
        assert!(matches!(
            fixture
                .engine
                .move_entries(&[fixture.path("a")], &fixture.path("a/child"), &token),
            Err(TransferError::WouldMoveIntoDescendant { .. })
        ));

        fixture.mkdir("b/a");
        assert_eq!(
            fixture
                .engine
                .move_entries(&[fixture.path("a")], &fixture.path("b"), &token),
            Err(TransferError::DestinationExists(fixture.path("b/a")))
        );

        fixture.write("c/one/same.txt", b"one");
        fixture.write("c/two/same.txt", b"two");
        assert_eq!(
            fixture.engine.move_entries(
                &[
                    fixture.path("c/one/same.txt"),
                    fixture.path("c/two/same.txt")
                ],
                &fixture.path("c"),
                &token
            ),
            Err(TransferError::DuplicateDestinationName(
                "same.txt".to_string()
            ))
        );
        assert!(fixture.path("c/one/same.txt").exists());
        assert!(fixture.path("c/two/same.txt").exists());

        assert_eq!(
            fixture
                .engine
                .move_entries(&[fixture.path("missing")], &fixture.path("b"), &token),
            Err(TransferError::SourceMissing(fixture.path("missing")))
        );
        fixture.write("b/taken.txt", b"taken");
        fixture.write("taken.txt", b"source");
        assert_eq!(
            fixture
                .engine
                .move_entries(&[fixture.path("taken.txt")], &fixture.path("b"), &token),
            Err(TransferError::DestinationExists(
                fixture.path("b/taken.txt")
            ))
        );
    }

    #[test]
    fn move_cancellation_leaves_all_sources_in_place() {
        let fixture = WorkspaceFixture::new("move-cancel");
        let token = CancellationToken::new();
        fixture.mkdir("source");
        fixture.mkdir("target");
        fixture.write("source/one.txt", b"one");
        fixture.write("source/two.txt", b"two");
        token.cancel();
        assert_eq!(
            fixture.engine.move_entries(
                &[
                    fixture.path("source/one.txt"),
                    fixture.path("source/two.txt")
                ],
                &fixture.path("target"),
                &token
            ),
            Err(TransferError::Cancelled)
        );
        assert!(fixture.path("source/one.txt").exists());
        assert!(fixture.path("source/two.txt").exists());
        assert_eq!(fs::read_dir(fixture.path("target")).unwrap().count(), 0);
    }

    #[test]
    fn external_import_copies_recursively_skips_unsupported_and_uses_unique_names() {
        let fixture = WorkspaceFixture::new("import");
        let token = CancellationToken::new();
        let external = fixture.outside("external");
        fs::create_dir_all(external.join("folder/sub")).unwrap();
        fs::write(external.join("folder/sub/leaf.txt"), b"leaf").unwrap();
        fs::write(external.join("file.txt"), b"file").unwrap();
        let listener = UnixListener::bind(external.join("folder/socket")).unwrap();
        symlink(external.join("file.txt"), external.join("folder/link")).unwrap();

        let outcome = fixture
            .engine
            .import(
                &[external.join("folder"), external.join("file.txt")],
                &fixture.root,
                &token,
            )
            .unwrap();
        assert_eq!(outcome.entries.len(), 2);
        assert_eq!(
            fs::read(fixture.path("folder/sub/leaf.txt")).unwrap(),
            b"leaf"
        );
        assert_eq!(fs::read(fixture.path("file.txt")).unwrap(), b"file");
        assert!(!fixture.path("folder/link").exists());
        assert!(!fixture.path("folder/socket").exists());
        assert_eq!(outcome.skipped.len(), 2);
        let reasons: Vec<&str> = outcome
            .skipped
            .iter()
            .map(|entry| entry.message.as_str())
            .collect();
        assert!(reasons.iter().any(|message| message.contains("symlink")));
        assert!(reasons.iter().any(|message| message.contains("socket")));
        assert!(external.join("folder/link").is_symlink());
        assert!(external.join("file.txt").exists());

        let again = fixture
            .engine
            .import(
                &[external.join("folder"), external.join("file.txt")],
                &fixture.root,
                &token,
            )
            .unwrap();
        let names: Vec<&str> = again
            .entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect();
        assert_eq!(names, vec!["folder (2)", "file (2).txt"]);
        assert!(fixture.path("folder (2)/sub/leaf.txt").exists());

        let link_only = fixture
            .engine
            .import(&[external.join("folder/link")], &fixture.root, &token)
            .unwrap();
        assert!(link_only.entries.is_empty());
        assert_eq!(link_only.skipped.len(), 1);
        assert_eq!(
            fixture
                .engine
                .import(&[external.join("missing")], &fixture.root, &token),
            Err(TransferError::SourceMissing(external.join("missing")))
        );
        assert!(matches!(
            fixture
                .engine
                .import(&[PathBuf::from("relative-source")], &fixture.root, &token),
            Err(TransferError::NotAbsolute(_))
        ));
        drop(listener);
        assert!(!has_staging_entries(&fixture.root));
    }

    #[test]
    fn copy_out_copies_selected_subtrees_and_rejects_inside_destinations() {
        let fixture = WorkspaceFixture::new("copy-out");
        let token = CancellationToken::new();
        fixture.write("top.txt", b"top");
        fixture.write("folder/sub.txt", b"sub");
        fixture.mkdir("folder/empty");
        fixture.write("other.txt", b"other");
        let destination = fixture.outside("destination");
        fs::create_dir_all(&destination).unwrap();

        let outcome = fixture
            .engine
            .copy_out(
                &[fixture.path("folder"), fixture.path("top.txt")],
                &destination,
                false,
                &token,
            )
            .unwrap();
        assert_eq!(outcome.copied_files, 2);
        assert_eq!(outcome.created_folders, 2);
        assert_eq!(outcome.replaced_files, 0);
        assert_eq!(
            fs::read(destination.join("folder/sub.txt")).unwrap(),
            b"sub"
        );
        assert!(destination.join("folder/empty").is_dir());
        assert_eq!(fs::read(destination.join("top.txt")).unwrap(), b"top");
        assert!(!destination.join("other.txt").exists());
        assert_eq!(fs::read(fixture.path("top.txt")).unwrap(), b"top");
        assert!(!has_staging_entries(&destination));

        assert_eq!(
            fixture
                .engine
                .copy_out(&[fixture.path("top.txt")], &fixture.root, false, &token),
            Err(TransferError::DestinationInsideWorkspace(
                fixture.root.clone()
            ))
        );
        assert_eq!(
            fixture.engine.copy_out(
                &[fixture.path("top.txt")],
                &fixture.path("folder"),
                false,
                &token
            ),
            Err(TransferError::DestinationInsideWorkspace(
                fixture.path("folder")
            ))
        );
        assert_eq!(
            fixture.engine.copy_out(
                &[fixture.path("top.txt")],
                &fixture.outside("missing"),
                false,
                &token
            ),
            Err(TransferError::DestinationMissing(
                fixture.outside("missing")
            ))
        );
        let dest_file = fixture.outside("destination-file");
        fs::write(&dest_file, b"not a dir").unwrap();
        assert_eq!(
            fixture
                .engine
                .copy_out(&[fixture.path("top.txt")], &dest_file, false, &token),
            Err(TransferError::NotDirectory(dest_file.clone()))
        );
        assert_eq!(
            fixture.engine.copy_out(&[], &destination, false, &token),
            Err(TransferError::EmptySources)
        );

        symlink(fixture.path("top.txt"), fixture.path("escape-link")).unwrap();
        assert!(matches!(
            fixture
                .engine
                .copy_out(&[fixture.path("top.txt")], &destination, false, &token),
            Err(TransferError::UnsupportedEntry { .. })
        ));
        fs::remove_file(fixture.path("escape-link")).unwrap();
    }

    #[test]
    fn save_copies_root_contents_preserving_empty_folders_and_rejects_unsupported() {
        let fixture = WorkspaceFixture::new("save");
        let token = CancellationToken::new();
        fixture.write("root.txt", b"root");
        fixture.write("folder/nested.txt", b"nested");
        fixture.mkdir("folder/empty");
        let destination = fixture.outside("save-destination");
        fs::create_dir_all(&destination).unwrap();

        let outcome = fixture.engine.save(&destination, false, &token).unwrap();
        assert_eq!(outcome.export.copied_files, 2);
        assert_eq!(outcome.export.created_folders, 2);
        assert_eq!(fs::read(destination.join("root.txt")).unwrap(), b"root");
        assert_eq!(
            fs::read(destination.join("folder/nested.txt")).unwrap(),
            b"nested"
        );
        assert!(destination.join("folder/empty").is_dir());
        assert!(!destination.join(fixture.root.file_name().unwrap()).exists());
        assert!(outcome.source_snapshot.entry("folder/nested.txt").is_some());
        assert!(!has_staging_entries(&destination));

        assert_eq!(
            fixture.engine.save(&fixture.root, false, &token),
            Err(TransferError::DestinationInsideWorkspace(
                fixture.root.clone()
            ))
        );
        assert_eq!(
            fixture
                .engine
                .save(&fixture.outside("missing"), false, &token),
            Err(TransferError::DestinationMissing(
                fixture.outside("missing")
            ))
        );
        symlink(fixture.path("root.txt"), fixture.path("link")).unwrap();
        assert!(matches!(
            fixture.engine.save(&destination, false, &token),
            Err(TransferError::UnsupportedEntry { .. })
        ));
        let cancelled = CancellationToken::new();
        cancelled.cancel();
        fs::remove_file(fixture.path("link")).unwrap();
        assert_eq!(
            fixture.engine.save(&destination, false, &cancelled),
            Err(TransferError::Cancelled)
        );
    }

    #[test]
    fn collision_preflight_handles_replace_merge_cancel_and_type_conflicts() {
        let fixture = WorkspaceFixture::new("collisions");
        let token = CancellationToken::new();
        fixture.write("a.txt", b"new a");
        fixture.write("d/child.txt", b"new child");
        fixture.mkdir("d/empty");
        let destination = fixture.outside("collision-destination");
        fs::create_dir_all(destination.join("d")).unwrap();
        fs::write(destination.join("a.txt"), b"old a").unwrap();
        fs::write(destination.join("d/child.txt"), b"old child").unwrap();
        fs::write(destination.join("d/unrelated.txt"), b"keep").unwrap();
        fs::write(destination.join("unrelated.txt"), b"also keep").unwrap();

        let report = fixture.engine.plan_save(&destination, &token).unwrap();
        assert!(report.has_conflicts());
        assert!(!report.has_type_conflicts());
        assert!(report.conflicts.iter().any(|conflict| {
            conflict.kind == CollisionKind::FileOverwrite
                && conflict.relative_path == Path::new("a.txt")
        }));
        assert!(report.conflicts.iter().any(|conflict| {
            conflict.kind == CollisionKind::FolderMerge && conflict.relative_path == Path::new("d")
        }));
        assert_eq!(report.decision(false).unwrap(), CollisionDecision::Cancel);
        assert_eq!(report.decision(true).unwrap(), CollisionDecision::Replace);

        assert_eq!(
            fixture.engine.save(&destination, false, &token),
            Err(TransferError::ConflictsPresent {
                count: report.conflicts.len()
            })
        );
        assert_eq!(fs::read(destination.join("a.txt")).unwrap(), b"old a");

        let outcome = fixture.engine.save(&destination, true, &token).unwrap();
        assert_eq!(fs::read(destination.join("a.txt")).unwrap(), b"new a");
        assert_eq!(
            fs::read(destination.join("d/child.txt")).unwrap(),
            b"new child"
        );
        assert_eq!(
            fs::read(destination.join("d/unrelated.txt")).unwrap(),
            b"keep"
        );
        assert_eq!(
            fs::read(destination.join("unrelated.txt")).unwrap(),
            b"also keep"
        );
        assert!(destination.join("d/empty").is_dir());
        assert_eq!(outcome.export.replaced_files, 2);
        assert!(outcome.export.merged_folders >= 1);

        let clean_destination = fixture.outside("clean-destination");
        fs::create_dir_all(&clean_destination).unwrap();
        let clean_report = fixture
            .engine
            .plan_save(&clean_destination, &token)
            .unwrap();
        assert!(clean_report.is_clean());
        assert_eq!(
            clean_report.decision(false).unwrap(),
            CollisionDecision::NoConflict
        );

        fixture.write("type", b"source file");
        fs::create_dir_all(destination.join("type")).unwrap();
        fs::write(destination.join("type/keep.txt"), b"keep type").unwrap();
        fixture.write("another.txt", b"new another");
        fs::write(destination.join("another.txt"), b"old another").unwrap();
        let type_report = fixture.engine.plan_save(&destination, &token).unwrap();
        assert!(type_report.has_type_conflicts());
        assert_eq!(
            type_report
                .type_conflicts
                .iter()
                .find(|conflict| conflict.relative_path == Path::new("type"))
                .unwrap()
                .target_kind,
            TargetKind::Folder
        );
        assert!(matches!(
            type_report.decision(true),
            Err(TransferError::TypeConflict(_))
        ));
        assert!(matches!(
            fixture.engine.save(&destination, true, &token),
            Err(TransferError::TypeConflict(_))
        ));
        assert_eq!(
            fs::read(destination.join("type/keep.txt")).unwrap(),
            b"keep type"
        );
        assert_eq!(
            fs::read(destination.join("another.txt")).unwrap(),
            b"old another"
        );
        fs::remove_file(fixture.path("type")).unwrap();
        fixture.mkdir("type");
        fixture.write("type/inner.txt", b"source inner");
        fs::remove_dir_all(destination.join("type")).unwrap();
        fs::write(destination.join("type"), b"target file").unwrap();
        let reverse_report = fixture.engine.plan_save(&destination, &token).unwrap();
        assert!(reverse_report
            .type_conflicts
            .iter()
            .any(|conflict| conflict.target_kind == TargetKind::File));
        assert!(matches!(
            fixture.engine.save(&destination, true, &token),
            Err(TransferError::TypeConflict(_))
        ));
        assert_eq!(fs::read(destination.join("type")).unwrap(), b"target file");
    }

    #[test]
    fn copy_out_replace_uses_same_collision_policy_and_keeps_unrelated_entries() {
        let fixture = WorkspaceFixture::new("copy-out-collisions");
        let token = CancellationToken::new();
        fixture.write("folder/child.txt", b"new child");
        fixture.write("folder/new.txt", b"new file");
        let destination = fixture.outside("copy-out-destination");
        fs::create_dir_all(destination.join("folder")).unwrap();
        fs::write(destination.join("folder/child.txt"), b"old child").unwrap();
        fs::write(destination.join("keep.txt"), b"keep").unwrap();

        let report = fixture
            .engine
            .plan_copy_out(&[fixture.path("folder")], &destination, &token)
            .unwrap();
        assert_eq!(report.decision(false).unwrap(), CollisionDecision::Cancel);
        assert_eq!(
            fixture
                .engine
                .copy_out(&[fixture.path("folder")], &destination, false, &token),
            Err(TransferError::ConflictsPresent {
                count: report.conflicts.len()
            })
        );
        assert_eq!(
            fs::read(destination.join("folder/child.txt")).unwrap(),
            b"old child"
        );
        let outcome = fixture
            .engine
            .copy_out(&[fixture.path("folder")], &destination, true, &token)
            .unwrap();
        assert_eq!(
            fs::read(destination.join("folder/child.txt")).unwrap(),
            b"new child"
        );
        assert_eq!(
            fs::read(destination.join("folder/new.txt")).unwrap(),
            b"new file"
        );
        assert_eq!(fs::read(destination.join("keep.txt")).unwrap(), b"keep");
        assert_eq!(outcome.replaced_files, 1);
    }

    #[test]
    fn copy_failure_removes_staging_and_creates_no_partial_final_entries() {
        let fixture = WorkspaceFixture::new("copy-failure");
        let token = CancellationToken::new();
        fixture.mkdir("bad");
        fixture.write("bad/ok.txt", b"ok");
        let outside_file = fixture.outside("outside.txt");
        fs::write(&outside_file, b"outside").unwrap();
        symlink(&outside_file, fixture.path("bad/link")).unwrap();

        assert!(matches!(
            fixture
                .engine
                .copy(&[fixture.path("bad")], &fixture.root, &token),
            Err(TransferError::UnsupportedEntry { .. })
        ));
        assert!(!fixture.path("bad (2)").exists());
        assert!(fixture.path("bad/ok.txt").exists());
        assert!(!has_staging_entries(&fixture.root));
    }

    #[test]
    fn save_write_failure_cleans_staging_files_when_source_is_unreadable() {
        let fixture = WorkspaceFixture::new("save-failure");
        let token = CancellationToken::new();
        let unreadable = fixture.write("unreadable.txt", b"secret");
        fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o000)).unwrap();
        if File::open(&unreadable).is_ok() {
            fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o644)).unwrap();
            return;
        }
        let destination = fixture.outside("save-failure-destination");
        fs::create_dir_all(&destination).unwrap();

        let result = fixture.engine.save(&destination, false, &token);
        assert!(matches!(result, Err(TransferError::Io { .. })));
        assert!(!destination.join("unreadable.txt").exists());
        assert!(!has_staging_entries(&destination));
        assert!(fixture.path("unreadable.txt").exists());
        fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o644)).unwrap();
    }

    #[test]
    fn clipboard_text_writes_verbatim_utf8_with_unique_names_and_refuses_empty() {
        let fixture = WorkspaceFixture::new("clipboard-text");
        let token = CancellationToken::new();
        fixture.mkdir("folder");
        let text = "héllo\r\nline two\nno trailing newline";

        let first = fixture
            .engine
            .create_text_file(&fixture.root, text, &token)
            .unwrap();
        assert_eq!(first.entry.name, PASTED_TEXT_FILENAME);
        assert_eq!(first.entry.relative_path, PASTED_TEXT_FILENAME);
        assert_eq!(first.entry.path, fixture.path(PASTED_TEXT_FILENAME));
        assert_eq!(first.entry.parent, fixture.root);
        assert_eq!(first.entry.kind, EntryKind::File);
        assert_eq!(first.bytes_written, text.len() as u64);
        assert_eq!(
            fs::read(fixture.path(PASTED_TEXT_FILENAME)).unwrap(),
            text.as_bytes()
        );

        let second = fixture
            .engine
            .create_text_file(&fixture.root, text, &token)
            .unwrap();
        assert_eq!(second.entry.name, "Pasted Text (2).txt");
        assert_eq!(
            fs::read(fixture.path("Pasted Text (2).txt")).unwrap(),
            text.as_bytes()
        );

        let nested = fixture
            .engine
            .create_text_file(&fixture.path("folder"), "nested", &token)
            .unwrap();
        assert_eq!(nested.entry.relative_path, "folder/Pasted Text.txt");
        assert_eq!(nested.entry.parent, fixture.path("folder"));

        let before = fs::read_dir(&fixture.root).unwrap().count();
        assert_eq!(
            fixture.engine.create_text_file(&fixture.root, "", &token),
            Err(TransferError::EmptyText)
        );
        assert_eq!(fs::read_dir(&fixture.root).unwrap().count(), before);
        assert!(!has_staging_entries(&fixture.root));
    }

    #[test]
    fn clipboard_image_writes_bytes_as_png_with_unique_names() {
        let fixture = WorkspaceFixture::new("clipboard-image");
        let token = CancellationToken::new();
        fixture.mkdir("folder");
        let png_bytes = b"\x89PNG\r\n\x1a\nfake-but-preserved-image-bytes";

        let first = fixture
            .engine
            .create_image_file(&fixture.root, png_bytes, &token)
            .unwrap();
        assert_eq!(first.entry.name, PASTED_IMAGE_FILENAME);
        assert_eq!(first.entry.path, fixture.path(PASTED_IMAGE_FILENAME));
        assert_eq!(first.bytes_written, png_bytes.len() as u64);
        assert_eq!(
            fs::read(fixture.path(PASTED_IMAGE_FILENAME)).unwrap(),
            png_bytes
        );

        let second = fixture
            .engine
            .create_image_file(&fixture.root, png_bytes, &token)
            .unwrap();
        assert_eq!(second.entry.name, "Pasted Image (2).png");
        assert_eq!(
            fs::read(fixture.path("Pasted Image (2).png")).unwrap(),
            png_bytes
        );

        let nested = fixture
            .engine
            .create_image_file(&fixture.path("folder"), png_bytes, &token)
            .unwrap();
        assert_eq!(nested.entry.relative_path, "folder/Pasted Image.png");

        let cancelled = CancellationToken::new();
        cancelled.cancel();
        assert_eq!(
            fixture
                .engine
                .create_image_file(&fixture.root, png_bytes, &cancelled),
            Err(TransferError::Cancelled)
        );
        assert!(!has_staging_entries(&fixture.root));
    }

    #[test]
    fn unique_names_use_stem_suffix_for_files_and_full_name_for_folders() {
        assert_eq!(
            numbered_name("report.pdf", EntryKind::File, 2),
            "report (2).pdf"
        );
        assert_eq!(
            numbered_name("archive.tar.gz", EntryKind::File, 2),
            "archive.tar (2).gz"
        );
        assert_eq!(numbered_name("notes", EntryKind::File, 2), "notes (2)");
        assert_eq!(numbered_name("folder", EntryKind::Folder, 2), "folder (2)");
        assert_eq!(
            numbered_name("report.pdf", EntryKind::File, 1),
            "report.pdf"
        );

        let fixture = WorkspaceFixture::new("unique-name");
        fs::write(fixture.path("report.pdf"), b"one").unwrap();
        fs::write(fixture.path("report (2).pdf"), b"two").unwrap();
        fs::create_dir(fixture.path("folder")).unwrap();
        fs::create_dir(fixture.path("folder (2)")).unwrap();
        assert_eq!(
            unique_name(&fixture.root, "report.pdf", EntryKind::File),
            "report (3).pdf"
        );
        assert_eq!(
            unique_name(&fixture.root, "folder", EntryKind::Folder),
            "folder (3)"
        );
    }

    #[test]
    fn destination_and_source_validation_rejects_symlinks_and_invalid_paths() {
        let fixture = WorkspaceFixture::new("validation");
        let token = CancellationToken::new();
        fixture.mkdir("real");
        fixture.write("real/file.txt", b"file");
        let outside = fixture.outside("outside");
        fs::create_dir_all(&outside).unwrap();
        symlink(&outside, fixture.path("escape")).unwrap();

        assert!(matches!(
            fixture
                .engine
                .copy(&[fixture.path("escape")], &fixture.root, &token),
            Err(TransferError::SymlinkNotAllowed(_))
        ));
        assert!(matches!(
            fixture
                .engine
                .copy(&[fixture.path("real/../real")], &fixture.root, &token),
            Err(TransferError::InvalidPath { .. })
        ));
        assert!(matches!(
            fixture
                .engine
                .copy(&[PathBuf::from("relative")], &fixture.root, &token),
            Err(TransferError::NotAbsolute(_))
        ));
        assert!(matches!(
            fixture
                .engine
                .copy(&[fixture.path("real/file.txt")], &outside, &token),
            Err(TransferError::OutsideWorkspace(_))
        ));

        let symlink_destination = fixture.outside("workspace-link");
        symlink(&fixture.root, &symlink_destination).unwrap();
        assert_eq!(
            fixture.engine.save(&symlink_destination, false, &token),
            Err(TransferError::DestinationInsideWorkspace(
                fixture.root.clone()
            ))
        );
        let destination = fixture.outside("destination");
        fs::create_dir_all(&destination).unwrap();
        let into_workspace = destination.join("into-workspace");
        symlink(&fixture.root, &into_workspace).unwrap();
        let destination_inside_link = into_workspace.join("real");
        assert_eq!(
            fixture.engine.save(&destination_inside_link, false, &token),
            Err(TransferError::DestinationInsideWorkspace(
                fixture.path("real")
            ))
        );

        assert!(matches!(
            TransferEngine::new(Path::new("relative")),
            Err(TransferError::NotAbsolute(_))
        ));
        assert!(matches!(
            TransferEngine::new(fixture.outside("missing-root")),
            Err(TransferError::WorkspaceRootMissing(_))
        ));
        let plain_file = fixture.outside("plain-file");
        fs::write(&plain_file, b"file").unwrap();
        assert!(matches!(
            TransferEngine::new(&plain_file),
            Err(TransferError::WorkspaceRootNotDirectory(_))
        ));
    }

    #[test]
    fn execute_job_maps_transfer_requests_and_cancellation() {
        let fixture = WorkspaceFixture::new("execute-job");
        let token = CancellationToken::new();
        let created = fixture.engine.execute_job(
            &JobRequest::CreateFolder {
                parent: fixture.root.clone(),
                name: "created".to_string(),
            },
            &token,
        );
        match created {
            JobOutcome::Success(JobOutput::Paths(paths)) => {
                assert_eq!(paths, vec![fixture.path("created")]);
            }
            other => panic!("unexpected outcome: {other:?}"),
        }
        assert!(fixture.path("created").is_dir());

        fixture.write("source.txt", b"data");
        let copied = fixture.engine.execute_job(
            &JobRequest::Copy {
                sources: vec![fixture.path("source.txt")],
                destination_dir: fixture.path("created"),
            },
            &token,
        );
        assert!(matches!(copied, JobOutcome::Success(JobOutput::Paths(_))));
        assert_eq!(
            fs::read(fixture.path("created/source.txt")).unwrap(),
            b"data"
        );

        let cancelled = CancellationToken::new();
        cancelled.cancel();
        let outcome = fixture.engine.execute_job(
            &JobRequest::CreateFolder {
                parent: fixture.root.clone(),
                name: "never".to_string(),
            },
            &cancelled,
        );
        assert_eq!(outcome, JobOutcome::Cancelled);
        assert!(!fixture.path("never").exists());

        let unsupported = fixture.engine.execute_job(
            &JobRequest::Trash {
                paths: vec![fixture.path("source.txt")],
            },
            &token,
        );
        assert!(matches!(unsupported, JobOutcome::Failed(_)));
    }

    #[test]
    fn transfer_operations_are_send_and_public_types_are_send() {
        fn assert_send<T: Send>() {}
        assert_send::<TransferEngine>();
        assert_send::<TransferError>();
        assert_send::<CreatedEntry>();
        assert_send::<CollisionReport>();
        assert_send::<SaveOutcome>();
        assert_send::<ExportOutcome>();
    }
}
