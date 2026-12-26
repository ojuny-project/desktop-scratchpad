use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use super::archive::ExtractMode;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct JobId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct OperationId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LockMode {
    Read,
    Write,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PathLock {
    pub path: PathBuf,
    pub mode: LockMode,
}

impl PathLock {
    pub fn read(path: impl AsRef<Path>) -> Self {
        Self {
            path: path.as_ref().to_path_buf(),
            mode: LockMode::Read,
        }
    }

    pub fn write(path: impl AsRef<Path>) -> Self {
        Self {
            path: path.as_ref().to_path_buf(),
            mode: LockMode::Write,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobError {
    pub message: String,
    pub cause: Option<String>,
}

impl JobError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            cause: None,
        }
    }

    pub fn with_cause(message: impl Into<String>, cause: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            cause: Some(cause.into()),
        }
    }

    pub fn cancelled() -> Self {
        Self::new("Operation canceled")
    }
}

impl fmt::Display for JobError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.cause {
            Some(cause) if !cause.is_empty() => write!(formatter, "{}: {}", self.message, cause),
            _ => formatter.write_str(&self.message),
        }
    }
}

impl std::error::Error for JobError {}

#[derive(Clone, Debug, Default)]
pub struct CancellationToken {
    cancelled: Arc<AtomicBool>,
}

impl CancellationToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    pub fn check(&self) -> Result<(), JobError> {
        if self.is_cancelled() {
            Err(JobError::cancelled())
        } else {
            Ok(())
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Folder,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScannedEntry {
    pub relative_path: PathBuf,
    pub kind: EntryKind,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScanResult {
    pub root: PathBuf,
    pub entries: Vec<ScannedEntry>,
    pub unsupported: Vec<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrashEntry {
    pub original_path: PathBuf,
    pub trash_path: PathBuf,
    pub info_path: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobRequest {
    ScanWorkspace {
        root: PathBuf,
    },
    CreateFolder {
        parent: PathBuf,
        name: String,
    },
    CreateFile {
        parent: PathBuf,
        name: String,
    },
    Rename {
        source: PathBuf,
        destination: PathBuf,
    },
    Copy {
        sources: Vec<PathBuf>,
        destination_dir: PathBuf,
    },
    Move {
        sources: Vec<PathBuf>,
        destination_dir: PathBuf,
    },
    Import {
        sources: Vec<PathBuf>,
        destination_dir: PathBuf,
    },
    Trash {
        paths: Vec<PathBuf>,
    },
    Restore {
        entries: Vec<TrashEntry>,
    },
    CopyOut {
        sources: Vec<PathBuf>,
        destination_dir: PathBuf,
        replace: bool,
    },
    Save {
        workspace_root: PathBuf,
        destination_dir: PathBuf,
        replace: bool,
    },
    PlanSave {
        destination_dir: PathBuf,
    },
    PlanCopyOut {
        sources: Vec<PathBuf>,
        destination_dir: PathBuf,
    },
    CreateTextFile {
        destination_dir: PathBuf,
        text: String,
    },
    CreateImageFile {
        destination_dir: PathBuf,
        bytes: Vec<u8>,
    },
    DeleteExternal {
        paths: Vec<PathBuf>,
    },
    ExtractArchive {
        archive: PathBuf,
        destination_parent: PathBuf,
        mode: ExtractMode,
    },
    DecompressFile {
        archive: PathBuf,
        destination_parent: PathBuf,
    },
}

impl JobRequest {
    pub fn path_locks(&self) -> Vec<PathLock> {
        match self {
            Self::ScanWorkspace { root } => vec![PathLock::read(root)],
            Self::CreateFolder { parent, name } | Self::CreateFile { parent, name } => {
                vec![PathLock::write(parent.join(name))]
            }
            Self::Rename {
                source,
                destination,
            } => vec![PathLock::write(source), PathLock::write(destination)],
            Self::Copy {
                sources,
                destination_dir,
            } => {
                let mut locks = Vec::with_capacity(sources.len() + 1);
                for source in sources {
                    locks.push(PathLock::read(source));
                }
                locks.push(PathLock::write(destination_dir));
                locks
            }
            Self::Move {
                sources,
                destination_dir,
            } => {
                let mut locks = Vec::with_capacity(sources.len() + 1);
                for source in sources {
                    locks.push(PathLock::write(source));
                }
                locks.push(PathLock::write(destination_dir));
                locks
            }
            Self::Import {
                sources,
                destination_dir,
            } => {
                let mut locks = Vec::with_capacity(sources.len() + 1);
                for source in sources {
                    locks.push(PathLock::read(source));
                }
                locks.push(PathLock::write(destination_dir));
                locks
            }
            Self::Trash { paths } => {
                let mut locks = Vec::with_capacity(paths.len());
                for path in paths {
                    locks.push(PathLock::write(path));
                }
                locks
            }
            Self::Restore { entries } => {
                let mut locks = Vec::with_capacity(entries.len());
                for entry in entries {
                    locks.push(PathLock::write(&entry.original_path));
                }
                locks
            }
            Self::CopyOut {
                sources,
                destination_dir,
                ..
            } => {
                let mut locks = Vec::with_capacity(sources.len() + 1);
                for source in sources {
                    locks.push(PathLock::read(source));
                }
                locks.push(PathLock::write(destination_dir));
                locks
            }
            Self::Save {
                workspace_root,
                destination_dir,
                ..
            } => vec![
                PathLock::read(workspace_root),
                PathLock::write(destination_dir),
            ],
            Self::PlanSave { destination_dir } => vec![PathLock::read(destination_dir)],
            Self::PlanCopyOut {
                sources,
                destination_dir,
            } => {
                let mut locks = Vec::with_capacity(sources.len() + 1);
                for source in sources {
                    locks.push(PathLock::read(source));
                }
                locks.push(PathLock::read(destination_dir));
                locks
            }
            Self::CreateTextFile {
                destination_dir, ..
            }
            | Self::CreateImageFile {
                destination_dir, ..
            } => {
                vec![PathLock::write(destination_dir)]
            }
            Self::DeleteExternal { paths } => paths.iter().map(PathLock::write).collect(),
            Self::ExtractArchive {
                archive,
                destination_parent,
                ..
            }
            | Self::DecompressFile {
                archive,
                destination_parent,
            } => vec![PathLock::read(archive), PathLock::write(destination_parent)],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Job {
    pub id: JobId,
    pub operation_id: OperationId,
    pub request: JobRequest,
    pub locks: Vec<PathLock>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobOutput {
    Unit,
    Paths(Vec<PathBuf>),
    PathsWithSkipped {
        paths: Vec<PathBuf>,
        skipped: Vec<String>,
    },
    Scan(ScanResult),
    Trash(Vec<TrashEntry>),
    Collision(Box<crate::fs::transfer::CollisionReport>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobOutcome {
    Success(JobOutput),
    Failed(JobError),
    Cancelled,
}

impl From<JobOutput> for JobOutcome {
    fn from(output: JobOutput) -> Self {
        Self::Success(output)
    }
}

impl From<JobError> for JobOutcome {
    fn from(error: JobError) -> Self {
        Self::Failed(error)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobResult {
    pub job_id: JobId,
    pub operation_id: OperationId,
    pub outcome: JobOutcome,
}

impl JobResult {
    pub fn cancelled(job: &Job) -> Self {
        Self {
            job_id: job.id,
            operation_id: job.operation_id,
            outcome: JobOutcome::Cancelled,
        }
    }

    pub fn is_success(&self) -> bool {
        matches!(&self.outcome, JobOutcome::Success(_))
    }

    pub fn is_cancelled(&self) -> bool {
        matches!(&self.outcome, JobOutcome::Cancelled)
    }

    pub fn output(&self) -> Option<&JobOutput> {
        match &self.outcome {
            JobOutcome::Success(output) => Some(output),
            _ => None,
        }
    }

    pub fn error(&self) -> Option<&JobError> {
        match &self.outcome {
            JobOutcome::Failed(error) => Some(error),
            _ => None,
        }
    }
}

pub trait JobExecutor: Send + Sync + 'static {
    fn execute(&self, job: &Job, cancellation: &CancellationToken) -> JobOutcome;
}

impl<F> JobExecutor for F
where
    F: Fn(&Job, &CancellationToken) -> JobOutcome + Send + Sync + 'static,
{
    fn execute(&self, job: &Job, cancellation: &CancellationToken) -> JobOutcome {
        self(job, cancellation)
    }
}
