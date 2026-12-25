use std::fmt;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use bzip2::read::BzDecoder;
use flate2::read::GzDecoder;
use xz2::read::XzDecoder;

use super::jobs::{CancellationToken, EntryKind, JobError, JobOutcome, JobOutput};
use crate::core::tree::validate_name;
use crate::fs::transfer::numbered_name;

const ARCHIVE_STAGING_PREFIX: &str = ".desktop-scratchpad-archive-stage-";
const ARCHIVE_TEMP_PREFIX: &str = ".desktop-scratchpad-archive-tmp-";
const COPY_CHUNK_SIZE: usize = 64 * 1024;
const STAGING_DIRECTORY_MODE: u32 = 0o700;
const STAGING_FILE_MODE: u32 = 0o600;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArchiveFormat {
    Zip,
    Tar,
    TarGz,
    TarXz,
    TarBz2,
    TarZst,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompressionFormat {
    Gz,
    Xz,
    Bz2,
    Zst,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DetectedFormat {
    Archive(ArchiveFormat),
    Compression(CompressionFormat),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExtractMode {
    Here,
    ToFolder,
}

const SUFFIXES: &[(&str, DetectedFormat)] = &[
    (".tar.bz2", DetectedFormat::Archive(ArchiveFormat::TarBz2)),
    (".tar.zst", DetectedFormat::Archive(ArchiveFormat::TarZst)),
    (".tar.gz", DetectedFormat::Archive(ArchiveFormat::TarGz)),
    (".tar.xz", DetectedFormat::Archive(ArchiveFormat::TarXz)),
    (".tbz2", DetectedFormat::Archive(ArchiveFormat::TarBz2)),
    (".tzst", DetectedFormat::Archive(ArchiveFormat::TarZst)),
    (".tgz", DetectedFormat::Archive(ArchiveFormat::TarGz)),
    (".txz", DetectedFormat::Archive(ArchiveFormat::TarXz)),
    (".zip", DetectedFormat::Archive(ArchiveFormat::Zip)),
    (".tar", DetectedFormat::Archive(ArchiveFormat::Tar)),
    (".bz2", DetectedFormat::Compression(CompressionFormat::Bz2)),
    (".zst", DetectedFormat::Compression(CompressionFormat::Zst)),
    (".gz", DetectedFormat::Compression(CompressionFormat::Gz)),
    (".xz", DetectedFormat::Compression(CompressionFormat::Xz)),
];

pub fn detect_format(path: &Path) -> Option<DetectedFormat> {
    let name = path.file_name()?.to_str()?;
    let lower = name.to_ascii_lowercase();
    for (suffix, format) in SUFFIXES {
        if lower.ends_with(suffix) {
            return Some(*format);
        }
    }
    None
}

pub fn detect_archive_format(path: &Path) -> Option<ArchiveFormat> {
    match detect_format(path)? {
        DetectedFormat::Archive(format) => Some(format),
        DetectedFormat::Compression(_) => None,
    }
}

pub fn detect_compression_format(path: &Path) -> Option<CompressionFormat> {
    match detect_format(path)? {
        DetectedFormat::Compression(format) => Some(format),
        DetectedFormat::Archive(_) => None,
    }
}

pub fn archive_stem(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    let lower = name.to_ascii_lowercase();
    for (suffix, format) in SUFFIXES {
        if matches!(format, DetectedFormat::Archive(_)) && lower.ends_with(suffix) {
            let stem = &name[..name.len() - suffix.len()];
            if stem.is_empty() {
                return None;
            }
            return Some(stem.to_string());
        }
    }
    None
}

pub fn decompressed_file_name(path: &Path) -> Option<String> {
    if !matches!(detect_format(path)?, DetectedFormat::Compression(_)) {
        return None;
    }
    let name = path.file_name()?.to_str()?;
    let lower = name.to_ascii_lowercase();
    for (suffix, format) in SUFFIXES {
        if matches!(format, DetectedFormat::Compression(_)) && lower.ends_with(suffix) {
            let stem = &name[..name.len() - suffix.len()];
            if stem.is_empty() {
                return None;
            }
            return Some(stem.to_string());
        }
    }
    None
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ArchiveError {
    UnsupportedFormat(PathBuf),
    InvalidName {
        path: PathBuf,
        message: String,
    },
    NotAbsolute(PathBuf),
    InvalidPath {
        path: PathBuf,
        message: String,
    },
    SourceMissing(PathBuf),
    SourceNotFile(PathBuf),
    SourceSymlink(PathBuf),
    DestinationMissing(PathBuf),
    DestinationNotDirectory(PathBuf),
    DestinationSymlink(PathBuf),
    EncryptedEntry {
        archive: PathBuf,
        entry: String,
    },
    UnsupportedCompression {
        archive: PathBuf,
        entry: String,
        method: String,
    },
    Archive {
        path: PathBuf,
        message: String,
    },
    Io {
        operation: &'static str,
        path: PathBuf,
        message: String,
    },
    Cancelled,
}

impl ArchiveError {
    pub fn is_cancelled(&self) -> bool {
        matches!(self, Self::Cancelled)
    }
}

impl fmt::Display for ArchiveError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedFormat(path) => write!(
                formatter,
                "unsupported archive or compression format: {}",
                path.display()
            ),
            Self::InvalidName { path, message } => {
                write!(
                    formatter,
                    "invalid output name for {}: {message}",
                    path.display()
                )
            }
            Self::NotAbsolute(path) => {
                write!(formatter, "path must be absolute: {}", path.display())
            }
            Self::InvalidPath { path, message } => {
                write!(formatter, "invalid path {}: {message}", path.display())
            }
            Self::SourceMissing(path) => {
                write!(formatter, "archive does not exist: {}", path.display())
            }
            Self::SourceNotFile(path) => {
                write!(
                    formatter,
                    "archive is not a regular file: {}",
                    path.display()
                )
            }
            Self::SourceSymlink(path) => {
                write!(
                    formatter,
                    "archive must not be a symlink: {}",
                    path.display()
                )
            }
            Self::DestinationMissing(path) => {
                write!(formatter, "destination does not exist: {}", path.display())
            }
            Self::DestinationNotDirectory(path) => {
                write!(
                    formatter,
                    "destination is not a directory: {}",
                    path.display()
                )
            }
            Self::DestinationSymlink(path) => {
                write!(
                    formatter,
                    "destination must not be a symlink: {}",
                    path.display()
                )
            }
            Self::EncryptedEntry { archive, entry } => write!(
                formatter,
                "encrypted archive entry is not supported: {entry} in {}",
                archive.display()
            ),
            Self::UnsupportedCompression {
                archive,
                entry,
                method,
            } => write!(
                formatter,
                "unsupported compression method {method} for entry {entry} in {}",
                archive.display()
            ),
            Self::Archive { path, message } => {
                write!(
                    formatter,
                    "could not read archive {}: {message}",
                    path.display()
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

impl std::error::Error for ArchiveError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchiveSkippedEntry {
    pub name: String,
    pub reason: String,
}

impl fmt::Display for ArchiveSkippedEntry {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "Skipped {}: {}", self.name, self.reason)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchiveOutcome {
    pub created_paths: Vec<PathBuf>,
    pub skipped: Vec<ArchiveSkippedEntry>,
}

pub fn extract_archive(
    archive: &Path,
    destination_parent: &Path,
    mode: ExtractMode,
    cancellation: &CancellationToken,
) -> Result<ArchiveOutcome, ArchiveError> {
    match mode {
        ExtractMode::Here => extract_here(archive, destination_parent, cancellation),
        ExtractMode::ToFolder => extract_to_folder(archive, destination_parent, cancellation),
    }
}

pub fn extract_here(
    archive: &Path,
    destination_parent: &Path,
    cancellation: &CancellationToken,
) -> Result<ArchiveOutcome, ArchiveError> {
    check_cancel(cancellation)?;
    let archive_path = validate_archive_source(archive)?;
    let destination = validate_destination_parent(destination_parent)?;
    let format = detect_archive_format(&archive_path)
        .ok_or_else(|| ArchiveError::UnsupportedFormat(archive_path.clone()))?;
    let staging_path = create_staging_dir(&destination)?;
    let staging_guard = StagingDirectoryGuard::new(staging_path.clone());
    let mut skipped = Vec::new();
    extract_archive_into_staging(
        &archive_path,
        format,
        &staging_path,
        cancellation,
        &mut skipped,
    )?;
    check_cancel(cancellation)?;

    let mut top_level = Vec::new();
    let reader = fs::read_dir(&staging_path)
        .map_err(|error| io_error("read staging directory", &staging_path, error))?;
    for entry in reader {
        check_cancel(cancellation)?;
        let entry =
            entry.map_err(|error| io_error("read staging directory", &staging_path, error))?;
        top_level.push(entry.path());
    }
    top_level.sort();

    let mut created = Vec::new();
    for staged_path in top_level {
        check_cancel(cancellation)?;
        let Some(name) = staged_path
            .file_name()
            .and_then(|name| name.to_str())
            .map(str::to_string)
        else {
            continue;
        };
        let metadata = fs::symlink_metadata(&staged_path)
            .map_err(|error| io_error("inspect staged entry", &staged_path, error))?;
        let kind = if metadata.file_type().is_symlink() {
            continue;
        } else if metadata.is_dir() {
            EntryKind::Folder
        } else if metadata.is_file() {
            EntryKind::File
        } else {
            continue;
        };
        match commit_staged_entry(&staged_path, &destination, &name, kind, cancellation) {
            Ok((_, final_path)) => created.push(final_path),
            Err(error) => {
                rollback_created_paths(&created);
                return Err(error);
            }
        }
    }
    drop(staging_guard);
    Ok(ArchiveOutcome {
        created_paths: created,
        skipped,
    })
}

pub fn extract_to_folder(
    archive: &Path,
    destination_parent: &Path,
    cancellation: &CancellationToken,
) -> Result<ArchiveOutcome, ArchiveError> {
    check_cancel(cancellation)?;
    let archive_path = validate_archive_source(archive)?;
    let destination = validate_destination_parent(destination_parent)?;
    let format = detect_archive_format(&archive_path)
        .ok_or_else(|| ArchiveError::UnsupportedFormat(archive_path.clone()))?;
    let stem = archive_stem(&archive_path).ok_or_else(|| ArchiveError::InvalidName {
        path: archive_path.clone(),
        message: "archive name has no stem".to_string(),
    })?;
    validate_name(&stem).map_err(|error| ArchiveError::InvalidName {
        path: archive_path.clone(),
        message: error.to_string(),
    })?;
    let staging_path = create_staging_dir(&destination)?;
    let staging_guard = StagingDirectoryGuard::new(staging_path.clone());
    let extracted_root = staging_path.join("extracted");
    create_private_dir(&extracted_root)?;
    let mut skipped = Vec::new();
    extract_archive_into_staging(
        &archive_path,
        format,
        &extracted_root,
        cancellation,
        &mut skipped,
    )?;
    check_cancel(cancellation)?;
    let (_, created_path) = commit_staged_entry(
        &extracted_root,
        &destination,
        &stem,
        EntryKind::Folder,
        cancellation,
    )?;
    drop(staging_guard);
    Ok(ArchiveOutcome {
        created_paths: vec![created_path],
        skipped,
    })
}

pub fn decompress_here(
    archive: &Path,
    destination_parent: &Path,
    cancellation: &CancellationToken,
) -> Result<ArchiveOutcome, ArchiveError> {
    check_cancel(cancellation)?;
    let archive_path = validate_archive_source(archive)?;
    let destination = validate_destination_parent(destination_parent)?;
    let format = match detect_format(&archive_path) {
        Some(DetectedFormat::Compression(format)) => format,
        _ => return Err(ArchiveError::UnsupportedFormat(archive_path)),
    };
    let output_name =
        decompressed_file_name(&archive_path).ok_or_else(|| ArchiveError::InvalidName {
            path: archive_path.clone(),
            message: "compressed file name has no output name".to_string(),
        })?;
    validate_name(&output_name).map_err(|error| ArchiveError::InvalidName {
        path: archive_path.clone(),
        message: error.to_string(),
    })?;
    let (temp_path, mut output) = create_temp_file(&destination)?;
    let mut guard = TempFileGuard::new(temp_path);
    let input = File::open(&archive_path)
        .map_err(|error| io_error("open compressed file", &archive_path, error))?;
    match format {
        CompressionFormat::Gz => {
            let mut decoder = GzDecoder::new(input);
            copy_stream(
                &mut decoder,
                &mut output,
                &archive_path,
                "decompress file",
                cancellation,
            )?;
        }
        CompressionFormat::Xz => {
            let mut decoder = XzDecoder::new(input);
            copy_stream(
                &mut decoder,
                &mut output,
                &archive_path,
                "decompress file",
                cancellation,
            )?;
        }
        CompressionFormat::Bz2 => {
            let mut decoder = BzDecoder::new(input);
            copy_stream(
                &mut decoder,
                &mut output,
                &archive_path,
                "decompress file",
                cancellation,
            )?;
        }
        CompressionFormat::Zst => {
            let mut decoder =
                zstd::stream::read::Decoder::new(input).map_err(|error| ArchiveError::Io {
                    operation: "decompress file",
                    path: archive_path.clone(),
                    message: error.to_string(),
                })?;
            copy_stream(
                &mut decoder,
                &mut output,
                &archive_path,
                "decompress file",
                cancellation,
            )?;
        }
    }
    output
        .flush()
        .map_err(|error| io_error("flush staged file", guard.path(), error))?;
    drop(output);
    check_cancel(cancellation)?;
    let (_, created_path) = commit_staged_entry(
        guard.path(),
        &destination,
        &output_name,
        EntryKind::File,
        cancellation,
    )?;
    guard.disarm();
    Ok(ArchiveOutcome {
        created_paths: vec![created_path],
        skipped: Vec::new(),
    })
}

pub fn execute_extract_job(
    archive: &Path,
    destination_parent: &Path,
    mode: ExtractMode,
    cancellation: &CancellationToken,
) -> JobOutcome {
    match extract_archive(archive, destination_parent, mode, cancellation) {
        Ok(outcome) => archive_outcome_to_job(outcome),
        Err(ArchiveError::Cancelled) => JobOutcome::Cancelled,
        Err(error) => JobOutcome::Failed(JobError::new(error.to_string())),
    }
}

pub fn execute_decompress_job(
    archive: &Path,
    destination_parent: &Path,
    cancellation: &CancellationToken,
) -> JobOutcome {
    match decompress_here(archive, destination_parent, cancellation) {
        Ok(outcome) => archive_outcome_to_job(outcome),
        Err(ArchiveError::Cancelled) => JobOutcome::Cancelled,
        Err(error) => JobOutcome::Failed(JobError::new(error.to_string())),
    }
}

fn archive_outcome_to_job(outcome: ArchiveOutcome) -> JobOutcome {
    if outcome.skipped.is_empty() {
        JobOutcome::Success(JobOutput::Paths(outcome.created_paths))
    } else {
        JobOutcome::Success(JobOutput::PathsWithSkipped {
            paths: outcome.created_paths,
            skipped: outcome.skipped.iter().map(ToString::to_string).collect(),
        })
    }
}

fn extract_archive_into_staging(
    archive_path: &Path,
    format: ArchiveFormat,
    staging_root: &Path,
    cancellation: &CancellationToken,
    skipped: &mut Vec<ArchiveSkippedEntry>,
) -> Result<(), ArchiveError> {
    match format {
        ArchiveFormat::Zip => extract_zip(archive_path, staging_root, cancellation, skipped),
        ArchiveFormat::Tar => {
            let file = open_archive_file(archive_path)?;
            extract_tar(archive_path, file, staging_root, cancellation, skipped)
        }
        ArchiveFormat::TarGz => {
            let file = open_archive_file(archive_path)?;
            extract_tar(
                archive_path,
                GzDecoder::new(file),
                staging_root,
                cancellation,
                skipped,
            )
        }
        ArchiveFormat::TarXz => {
            let file = open_archive_file(archive_path)?;
            extract_tar(
                archive_path,
                XzDecoder::new(file),
                staging_root,
                cancellation,
                skipped,
            )
        }
        ArchiveFormat::TarBz2 => {
            let file = open_archive_file(archive_path)?;
            extract_tar(
                archive_path,
                BzDecoder::new(file),
                staging_root,
                cancellation,
                skipped,
            )
        }
        ArchiveFormat::TarZst => {
            let file = open_archive_file(archive_path)?;
            let decoder =
                zstd::stream::read::Decoder::new(file).map_err(|error| ArchiveError::Archive {
                    path: archive_path.to_path_buf(),
                    message: error.to_string(),
                })?;
            extract_tar(archive_path, decoder, staging_root, cancellation, skipped)
        }
    }
}

fn extract_zip(
    archive_path: &Path,
    staging_root: &Path,
    cancellation: &CancellationToken,
    skipped: &mut Vec<ArchiveSkippedEntry>,
) -> Result<(), ArchiveError> {
    let file = open_archive_file(archive_path)?;
    let mut archive = zip::ZipArchive::new(file).map_err(|error| ArchiveError::Archive {
        path: archive_path.to_path_buf(),
        message: error.to_string(),
    })?;
    for index in 0..archive.len() {
        check_cancel(cancellation)?;
        let (raw_name, encrypted, compression, is_symlink, unix_mode, is_dir) = {
            let entry = archive
                .by_index_raw(index)
                .map_err(|error| ArchiveError::Archive {
                    path: archive_path.to_path_buf(),
                    message: error.to_string(),
                })?;
            (
                entry.name().to_string(),
                entry.encrypted(),
                entry.compression(),
                entry.is_symlink(),
                entry.unix_mode(),
                entry.is_dir(),
            )
        };
        if encrypted {
            return Err(ArchiveError::EncryptedEntry {
                archive: archive_path.to_path_buf(),
                entry: raw_name,
            });
        }
        match compression {
            zip::CompressionMethod::Stored | zip::CompressionMethod::Deflated => {}
            other => {
                return Err(ArchiveError::UnsupportedCompression {
                    archive: archive_path.to_path_buf(),
                    entry: raw_name,
                    method: other.to_string(),
                });
            }
        }
        if is_symlink {
            skipped.push(ArchiveSkippedEntry {
                name: raw_name,
                reason: "symlink".to_string(),
            });
            continue;
        }
        if let Some(mode) = unix_mode {
            let file_type = mode & 0o170000;
            if file_type != 0 && file_type != 0o100000 && file_type != 0o040000 {
                skipped.push(ArchiveSkippedEntry {
                    name: raw_name,
                    reason: "unsupported file type".to_string(),
                });
                continue;
            }
        }
        let is_directory = is_dir || unix_mode.is_some_and(|mode| mode & 0o170000 == 0o040000);
        let relative = match validate_entry_path(&raw_name) {
            Ok(path) => path,
            Err(reason) => {
                skipped.push(ArchiveSkippedEntry {
                    name: raw_name,
                    reason,
                });
                continue;
            }
        };
        if is_directory {
            let created = ensure_staging_directory(staging_root, &relative)?;
            if !created {
                skipped.push(ArchiveSkippedEntry {
                    name: raw_name,
                    reason: "path conflicts with an existing entry".to_string(),
                });
            }
            continue;
        }
        let Some(target) = prepare_staged_file_target(staging_root, &relative)? else {
            skipped.push(ArchiveSkippedEntry {
                name: raw_name,
                reason: "path conflicts with an existing entry".to_string(),
            });
            continue;
        };
        let Some(mut output) = create_staged_file(&target)? else {
            skipped.push(ArchiveSkippedEntry {
                name: raw_name,
                reason: "duplicate entry".to_string(),
            });
            continue;
        };
        let mut entry = archive
            .by_index(index)
            .map_err(|error| ArchiveError::Archive {
                path: archive_path.to_path_buf(),
                message: error.to_string(),
            })?;
        copy_stream(
            &mut entry,
            &mut output,
            archive_path,
            "read archive entry",
            cancellation,
        )?;
        output
            .flush()
            .map_err(|error| io_error("flush staged file", &target, error))?;
    }
    Ok(())
}

fn extract_tar<R: Read>(
    archive_path: &Path,
    reader: R,
    staging_root: &Path,
    cancellation: &CancellationToken,
    skipped: &mut Vec<ArchiveSkippedEntry>,
) -> Result<(), ArchiveError> {
    let mut archive = tar::Archive::new(reader);
    let entries = archive.entries().map_err(|error| ArchiveError::Archive {
        path: archive_path.to_path_buf(),
        message: error.to_string(),
    })?;
    for entry in entries {
        check_cancel(cancellation)?;
        let mut entry = entry.map_err(|error| ArchiveError::Archive {
            path: archive_path.to_path_buf(),
            message: error.to_string(),
        })?;
        let entry_type = entry.header().entry_type();
        let raw_path = entry.path().map_err(|error| ArchiveError::Archive {
            path: archive_path.to_path_buf(),
            message: error.to_string(),
        })?;
        let Some(raw_name) = raw_path.as_ref().to_str().map(str::to_string) else {
            skipped.push(ArchiveSkippedEntry {
                name: raw_path.as_ref().to_string_lossy().into_owned(),
                reason: "non-UTF-8 name".to_string(),
            });
            continue;
        };
        if !entry_type.is_dir() && !entry_type.is_file() && !entry_type.is_contiguous() {
            let reason = if entry_type.is_symlink() {
                "symlink"
            } else if entry_type.is_hard_link() {
                "hard link"
            } else if entry_type.is_fifo() {
                "FIFO"
            } else if entry_type.is_character_special() {
                "character device"
            } else if entry_type.is_block_special() {
                "block device"
            } else {
                "unsupported entry type"
            };
            skipped.push(ArchiveSkippedEntry {
                name: raw_name,
                reason: reason.to_string(),
            });
            continue;
        }
        let relative = match validate_entry_path(&raw_name) {
            Ok(path) => path,
            Err(reason) => {
                skipped.push(ArchiveSkippedEntry {
                    name: raw_name,
                    reason,
                });
                continue;
            }
        };
        if entry_type.is_dir() {
            let created = ensure_staging_directory(staging_root, &relative)?;
            if !created {
                skipped.push(ArchiveSkippedEntry {
                    name: raw_name,
                    reason: "path conflicts with an existing entry".to_string(),
                });
            }
            continue;
        }
        let Some(target) = prepare_staged_file_target(staging_root, &relative)? else {
            skipped.push(ArchiveSkippedEntry {
                name: raw_name,
                reason: "path conflicts with an existing entry".to_string(),
            });
            continue;
        };
        let Some(mut output) = create_staged_file(&target)? else {
            skipped.push(ArchiveSkippedEntry {
                name: raw_name,
                reason: "duplicate entry".to_string(),
            });
            continue;
        };
        copy_stream(
            &mut entry,
            &mut output,
            archive_path,
            "read archive entry",
            cancellation,
        )?;
        output
            .flush()
            .map_err(|error| io_error("flush staged file", &target, error))?;
    }
    Ok(())
}

fn validate_archive_source(path: &Path) -> Result<PathBuf, ArchiveError> {
    if !path.is_absolute() {
        return Err(ArchiveError::NotAbsolute(path.to_path_buf()));
    }
    if path.as_os_str().as_bytes().contains(&0) {
        return Err(ArchiveError::InvalidPath {
            path: path.to_path_buf(),
            message: "path contains a NUL byte".to_string(),
        });
    }
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() {
                return Err(ArchiveError::SourceSymlink(path.to_path_buf()));
            }
            if !metadata.is_file() {
                return Err(ArchiveError::SourceNotFile(path.to_path_buf()));
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(ArchiveError::SourceMissing(path.to_path_buf()));
        }
        Err(error) => return Err(io_error("inspect archive", path, error)),
    }
    Ok(path.to_path_buf())
}

fn validate_destination_parent(path: &Path) -> Result<PathBuf, ArchiveError> {
    if !path.is_absolute() {
        return Err(ArchiveError::NotAbsolute(path.to_path_buf()));
    }
    if path.as_os_str().as_bytes().contains(&0) {
        return Err(ArchiveError::InvalidPath {
            path: path.to_path_buf(),
            message: "path contains a NUL byte".to_string(),
        });
    }
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() {
                return Err(ArchiveError::DestinationSymlink(path.to_path_buf()));
            }
            if !metadata.is_dir() {
                return Err(ArchiveError::DestinationNotDirectory(path.to_path_buf()));
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(ArchiveError::DestinationMissing(path.to_path_buf()));
        }
        Err(error) => return Err(io_error("inspect destination directory", path, error)),
    }
    fs::canonicalize(path)
        .map_err(|error| io_error("canonicalize destination directory", path, error))?;
    Ok(path.to_path_buf())
}

fn validate_entry_path(raw_name: &str) -> Result<PathBuf, String> {
    if raw_name.is_empty() {
        return Err("empty name".to_string());
    }
    if raw_name.contains('\0') {
        return Err("name contains a NUL byte".to_string());
    }
    let path = Path::new(raw_name);
    if path.is_absolute() {
        return Err("absolute path".to_string());
    }
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(_) | Component::RootDir => {
                return Err("absolute path".to_string());
            }
            Component::ParentDir => return Err("path contains '..'".to_string()),
            Component::CurDir => {}
            Component::Normal(part) => {
                let Some(text) = part.to_str() else {
                    return Err("non-UTF-8 name".to_string());
                };
                validate_name(text).map_err(|error| error.to_string())?;
                normalized.push(text);
            }
        }
    }
    if normalized.as_os_str().is_empty() {
        return Err("empty name".to_string());
    }
    Ok(normalized)
}

fn ensure_staging_directory(staging_root: &Path, relative: &Path) -> Result<bool, ArchiveError> {
    let mut current = staging_root.to_path_buf();
    for component in relative.components() {
        let Component::Normal(part) = component else {
            return Ok(false);
        };
        current.push(part);
        match fs::symlink_metadata(&current) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() || !metadata.is_dir() {
                    return Ok(false);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let mut builder = DirBuilder::new();
                builder.mode(STAGING_DIRECTORY_MODE);
                match builder.create(&current) {
                    Ok(()) => {}
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                        let metadata = fs::symlink_metadata(&current).map_err(|error| {
                            io_error("inspect staging directory", &current, error)
                        })?;
                        if metadata.file_type().is_symlink() || !metadata.is_dir() {
                            return Ok(false);
                        }
                    }
                    Err(error) => {
                        return Err(io_error("create staging directory", &current, error));
                    }
                }
            }
            Err(error) => return Err(io_error("inspect staging directory", &current, error)),
        }
    }
    Ok(true)
}

fn prepare_staged_file_target(
    staging_root: &Path,
    relative: &Path,
) -> Result<Option<PathBuf>, ArchiveError> {
    if let Some(parent) = relative.parent() {
        let parent_is_empty = parent.as_os_str().is_empty();
        if !parent_is_empty && !ensure_staging_directory(staging_root, parent)? {
            return Ok(None);
        }
    }
    let target = staging_root.join(relative);
    match fs::symlink_metadata(&target) {
        Ok(_) => Ok(None),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Some(target)),
        Err(error) => Err(io_error("inspect staging path", &target, error)),
    }
}

fn create_staged_file(target: &Path) -> Result<Option<File>, ArchiveError> {
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(STAGING_FILE_MODE)
        .open(target)
    {
        Ok(file) => Ok(Some(file)),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(None),
        Err(error) => Err(io_error("create staged file", target, error)),
    }
}

fn copy_stream<R: Read>(
    reader: &mut R,
    writer: &mut File,
    source_path: &Path,
    read_operation: &'static str,
    cancellation: &CancellationToken,
) -> Result<(), ArchiveError> {
    let mut buffer = [0u8; COPY_CHUNK_SIZE];
    loop {
        check_cancel(cancellation)?;
        let read = reader.read(&mut buffer).map_err(|error| ArchiveError::Io {
            operation: read_operation,
            path: source_path.to_path_buf(),
            message: error.to_string(),
        })?;
        if read == 0 {
            break;
        }
        check_cancel(cancellation)?;
        writer
            .write_all(&buffer[..read])
            .map_err(|error| io_error("write staged file", source_path, error))?;
    }
    Ok(())
}

fn commit_staged_entry(
    staged_path: &Path,
    destination_dir: &Path,
    original_name: &str,
    kind: EntryKind,
    cancellation: &CancellationToken,
) -> Result<(String, PathBuf), ArchiveError> {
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
            EntryKind::File => match OpenOptions::new()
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
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => {
                    return Err(io_error("reserve destination file", &candidate_path, error));
                }
            },
            EntryKind::Folder => {
                let mut builder = DirBuilder::new();
                builder.mode(STAGING_DIRECTORY_MODE);
                match builder.create(&candidate_path) {
                    Ok(()) => {
                        if let Err(error) = check_cancel(cancellation) {
                            let _ = fs::remove_dir(&candidate_path);
                            return Err(error);
                        }
                        match fs::rename(staged_path, &candidate_path) {
                            Ok(()) => return Ok((candidate_name, candidate_path)),
                            Err(error) => {
                                let _ = fs::remove_dir(&candidate_path);
                                return Err(io_error(
                                    "commit staged folder",
                                    &candidate_path,
                                    error,
                                ));
                            }
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(error) => {
                        return Err(io_error(
                            "reserve destination folder",
                            &candidate_path,
                            error,
                        ));
                    }
                }
            }
        }
        number = match number.checked_add(1) {
            Some(next) => next,
            None => {
                return Err(ArchiveError::Io {
                    operation: "generate unique destination name",
                    path: destination_dir.to_path_buf(),
                    message: "numbered name space exhausted".to_string(),
                });
            }
        };
    }
}

fn create_staging_dir(parent: &Path) -> Result<PathBuf, ArchiveError> {
    loop {
        let candidate = parent.join(format!("{ARCHIVE_STAGING_PREFIX}{}", temporary_component()));
        let mut builder = DirBuilder::new();
        builder.mode(STAGING_DIRECTORY_MODE);
        match builder.create(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(io_error("create staging directory", &candidate, error)),
        }
    }
}

fn create_private_dir(path: &Path) -> Result<(), ArchiveError> {
    let mut builder = DirBuilder::new();
    builder.mode(STAGING_DIRECTORY_MODE);
    match builder.create(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            let metadata = fs::symlink_metadata(path)
                .map_err(|error| io_error("inspect staging directory", path, error))?;
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err(ArchiveError::Io {
                    operation: "create staging directory",
                    path: path.to_path_buf(),
                    message: "path exists and is not a directory".to_string(),
                });
            }
            Ok(())
        }
        Err(error) => Err(io_error("create staging directory", path, error)),
    }
}

fn create_temp_file(parent: &Path) -> Result<(PathBuf, File), ArchiveError> {
    loop {
        let candidate = parent.join(format!("{ARCHIVE_TEMP_PREFIX}{}", temporary_component()));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(STAGING_FILE_MODE)
            .open(&candidate)
        {
            Ok(file) => return Ok((candidate, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(io_error("create staging file", &candidate, error)),
        }
    }
}

fn open_archive_file(path: &Path) -> Result<File, ArchiveError> {
    File::open(path).map_err(|error| io_error("open archive", path, error))
}

fn temporary_component() -> String {
    let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    format!("{}-{nanos}-{counter}", std::process::id())
}

fn check_cancel(cancellation: &CancellationToken) -> Result<(), ArchiveError> {
    cancellation.check().map_err(|_| ArchiveError::Cancelled)
}

fn io_error(operation: &'static str, path: impl AsRef<Path>, error: io::Error) -> ArchiveError {
    ArchiveError::Io {
        operation,
        path: path.as_ref().to_path_buf(),
        message: error.to_string(),
    }
}

fn rollback_created_paths(paths: &[PathBuf]) {
    for path in paths.iter().rev() {
        let _ = remove_entry_no_follow(path);
    }
}

fn remove_entry_no_follow(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => fs::remove_file(path),
        Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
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

#[cfg(test)]
mod tests {
    use super::*;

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

    fn write_zip(path: &Path, entries: &[(&str, &[u8], zip::CompressionMethod)]) {
        let file = File::create(path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        for (name, data, method) in entries {
            let options = zip::write::SimpleFileOptions::default().compression_method(*method);
            if name.ends_with('/') {
                writer.add_directory(*name, options).unwrap();
            } else {
                writer.start_file(*name, options).unwrap();
                writer.write_all(data).unwrap();
            }
        }
        writer.finish().unwrap();
    }

    fn patch_zip_headers(path: &Path, encrypted: bool, compression: Option<u16>) {
        let mut bytes = fs::read(path).unwrap();
        let mut index = 0usize;
        while index + 4 <= bytes.len() {
            if &bytes[index..index + 4] == b"PK\x03\x04" && index + 10 <= bytes.len() {
                if encrypted {
                    let flags = u16::from_le_bytes([bytes[index + 6], bytes[index + 7]]) | 1;
                    bytes[index + 6..index + 8].copy_from_slice(&flags.to_le_bytes());
                }
                if let Some(method) = compression {
                    bytes[index + 8..index + 10].copy_from_slice(&method.to_le_bytes());
                }
            } else if &bytes[index..index + 4] == b"PK\x01\x02" && index + 12 <= bytes.len() {
                if encrypted {
                    let flags = u16::from_le_bytes([bytes[index + 8], bytes[index + 9]]) | 1;
                    bytes[index + 8..index + 10].copy_from_slice(&flags.to_le_bytes());
                }
                if let Some(method) = compression {
                    bytes[index + 10..index + 12].copy_from_slice(&method.to_le_bytes());
                }
            }
            index += 1;
        }
        fs::write(path, bytes).unwrap();
    }

    fn patch_zip_symlink(path: &Path, entry_name: &str) {
        let mut bytes = fs::read(path).unwrap();
        let mut index = 0usize;
        while index + 46 <= bytes.len() {
            if &bytes[index..index + 4] == b"PK\x01\x02" {
                let name_len = u16::from_le_bytes([bytes[index + 28], bytes[index + 29]]) as usize;
                let extra_len = u16::from_le_bytes([bytes[index + 30], bytes[index + 31]]) as usize;
                let comment_len =
                    u16::from_le_bytes([bytes[index + 32], bytes[index + 33]]) as usize;
                let name_start = index + 46;
                let name_end = name_start + name_len;
                if name_end <= bytes.len() && &bytes[name_start..name_end] == entry_name.as_bytes()
                {
                    let external = 0o120777u32 << 16;
                    bytes[index + 38..index + 42].copy_from_slice(&external.to_le_bytes());
                }
                index = name_end + extra_len + comment_len;
                continue;
            }
            index += 1;
        }
        fs::write(path, bytes).unwrap();
    }

    fn write_tar_entries<W: Write>(writer: W, files: &[(&str, &[u8])], directories: &[&str]) -> W {
        let mut builder = tar::Builder::new(writer);
        for directory in directories {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Directory);
            header.set_size(0);
            header.set_mode(0o755);
            header.set_cksum();
            builder
                .append_data(&mut header, *directory, io::empty())
                .unwrap();
        }
        for (name, data) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder.append_data(&mut header, *name, *data).unwrap();
        }
        builder.into_inner().unwrap()
    }

    fn write_compressed_tar(
        path: &Path,
        format: ArchiveFormat,
        files: &[(&str, &[u8])],
        directories: &[&str],
    ) {
        let file = File::create(path).unwrap();
        match format {
            ArchiveFormat::Tar => {
                let _ = write_tar_entries(file, files, directories);
            }
            ArchiveFormat::TarGz => {
                let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::default());
                let encoder = write_tar_entries(encoder, files, directories);
                encoder.finish().unwrap();
            }
            ArchiveFormat::TarXz => {
                let encoder = xz2::write::XzEncoder::new(file, 6);
                let encoder = write_tar_entries(encoder, files, directories);
                encoder.finish().unwrap();
            }
            ArchiveFormat::TarBz2 => {
                let encoder = bzip2::write::BzEncoder::new(file, bzip2::Compression::new(6));
                let encoder = write_tar_entries(encoder, files, directories);
                encoder.finish().unwrap();
            }
            ArchiveFormat::TarZst => {
                let encoder = zstd::stream::write::Encoder::new(file, 0).unwrap();
                let encoder = write_tar_entries(encoder, files, directories);
                encoder.finish().unwrap();
            }
            ArchiveFormat::Zip => unreachable!("zip is not a tar format"),
        }
    }

    fn write_compressed_file(path: &Path, format: CompressionFormat, data: &[u8]) {
        let file = File::create(path).unwrap();
        match format {
            CompressionFormat::Gz => {
                let mut encoder =
                    flate2::write::GzEncoder::new(file, flate2::Compression::default());
                encoder.write_all(data).unwrap();
                encoder.finish().unwrap();
            }
            CompressionFormat::Xz => {
                let mut encoder = xz2::write::XzEncoder::new(file, 6);
                encoder.write_all(data).unwrap();
                encoder.finish().unwrap();
            }
            CompressionFormat::Bz2 => {
                let mut encoder = bzip2::write::BzEncoder::new(file, bzip2::Compression::new(6));
                encoder.write_all(data).unwrap();
                encoder.finish().unwrap();
            }
            CompressionFormat::Zst => {
                let mut encoder = zstd::stream::write::Encoder::new(file, 0).unwrap();
                encoder.write_all(data).unwrap();
                encoder.finish().unwrap();
            }
        }
    }

    #[test]
    fn detects_formats_case_insensitively_and_computes_stems() {
        assert_eq!(
            detect_format(Path::new("a.zip")),
            Some(DetectedFormat::Archive(ArchiveFormat::Zip))
        );
        assert_eq!(
            detect_format(Path::new("a.TAR.GZ")),
            Some(DetectedFormat::Archive(ArchiveFormat::TarGz))
        );
        assert_eq!(
            detect_format(Path::new("a.tgz")),
            Some(DetectedFormat::Archive(ArchiveFormat::TarGz))
        );
        assert_eq!(
            detect_format(Path::new("a.tar.xz")),
            Some(DetectedFormat::Archive(ArchiveFormat::TarXz))
        );
        assert_eq!(
            detect_format(Path::new("a.txz")),
            Some(DetectedFormat::Archive(ArchiveFormat::TarXz))
        );
        assert_eq!(
            detect_format(Path::new("a.tar.bz2")),
            Some(DetectedFormat::Archive(ArchiveFormat::TarBz2))
        );
        assert_eq!(
            detect_format(Path::new("a.tbz2")),
            Some(DetectedFormat::Archive(ArchiveFormat::TarBz2))
        );
        assert_eq!(
            detect_format(Path::new("a.tar.zst")),
            Some(DetectedFormat::Archive(ArchiveFormat::TarZst))
        );
        assert_eq!(
            detect_format(Path::new("a.tzst")),
            Some(DetectedFormat::Archive(ArchiveFormat::TarZst))
        );
        assert_eq!(
            detect_format(Path::new("a.tar")),
            Some(DetectedFormat::Archive(ArchiveFormat::Tar))
        );
        assert_eq!(
            detect_format(Path::new("notes.txt.gz")),
            Some(DetectedFormat::Compression(CompressionFormat::Gz))
        );
        assert_eq!(
            detect_format(Path::new("notes.txt.XZ")),
            Some(DetectedFormat::Compression(CompressionFormat::Xz))
        );
        assert_eq!(
            detect_format(Path::new("notes.txt.bz2")),
            Some(DetectedFormat::Compression(CompressionFormat::Bz2))
        );
        assert_eq!(
            detect_format(Path::new("notes.txt.zst")),
            Some(DetectedFormat::Compression(CompressionFormat::Zst))
        );
        assert_eq!(detect_format(Path::new("plain.txt")), None);

        assert_eq!(
            archive_stem(Path::new("archive.tar.gz")),
            Some("archive".to_string())
        );
        assert_eq!(
            archive_stem(Path::new("ARCHIVE.TAR.GZ")),
            Some("ARCHIVE".to_string())
        );
        assert_eq!(archive_stem(Path::new("foo.tgz")), Some("foo".to_string()));
        assert_eq!(archive_stem(Path::new("foo.tar")), Some("foo".to_string()));
        assert_eq!(archive_stem(Path::new("notes.txt.gz")), None);
        assert_eq!(
            decompressed_file_name(Path::new("notes.txt.gz")),
            Some("notes.txt".to_string())
        );
        assert_eq!(
            decompressed_file_name(Path::new("notes.TXT.GZ")),
            Some("notes.TXT".to_string())
        );
        assert_eq!(decompressed_file_name(Path::new("archive.tar.gz")), None);
        assert_eq!(decompressed_file_name(Path::new(".gz")), None);
    }

    #[test]
    fn zip_extract_to_folder_and_here_use_unique_names() {
        let fixture = TempFixture::new("zip-extract");
        let root = fixture.path();
        let archive = root.join("bundle.zip");
        write_zip(
            &archive,
            &[
                ("folder/", b"", zip::CompressionMethod::Stored),
                ("folder/hello.txt", b"hello", zip::CompressionMethod::Stored),
                (
                    "folder/nested.txt",
                    b"nested",
                    zip::CompressionMethod::Deflated,
                ),
                ("empty/", b"", zip::CompressionMethod::Stored),
                ("top.txt", b"top", zip::CompressionMethod::Stored),
            ],
        );
        let token = CancellationToken::new();

        let outcome = extract_to_folder(&archive, root, &token).unwrap();
        assert_eq!(outcome.created_paths, vec![root.join("bundle")]);
        assert_eq!(
            fs::read(root.join("bundle/folder/hello.txt")).unwrap(),
            b"hello"
        );
        assert_eq!(
            fs::read(root.join("bundle/folder/nested.txt")).unwrap(),
            b"nested"
        );
        assert_eq!(fs::read(root.join("bundle/top.txt")).unwrap(), b"top");
        assert!(root.join("bundle/empty").is_dir());
        assert!(outcome.skipped.is_empty());

        let second = extract_to_folder(&archive, root, &token).unwrap();
        assert_eq!(second.created_paths, vec![root.join("bundle (2)")]);
        assert!(root.join("bundle (2)/top.txt").is_file());

        let here_dir = root.join("here");
        fs::create_dir_all(here_dir.join("folder")).unwrap();
        fs::write(here_dir.join("top.txt"), b"existing").unwrap();
        fs::write(here_dir.join("folder/existing.txt"), b"keep").unwrap();
        let here = extract_here(&archive, &here_dir, &token).unwrap();
        let mut names: Vec<String> = here
            .created_paths
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(
            names,
            vec![
                "empty".to_string(),
                "folder (2)".to_string(),
                "top (2).txt".to_string()
            ]
        );
        assert_eq!(fs::read(here_dir.join("top.txt")).unwrap(), b"existing");
        assert_eq!(fs::read(here_dir.join("top (2).txt")).unwrap(), b"top");
        assert_eq!(
            fs::read(here_dir.join("folder (2)/hello.txt")).unwrap(),
            b"hello"
        );
        assert_eq!(
            fs::read(here_dir.join("folder/existing.txt")).unwrap(),
            b"keep"
        );
        assert!(here_dir.join("empty").is_dir());
    }

    #[test]
    fn skips_unsafe_paths_and_symlinks() {
        let fixture = TempFixture::new("unsafe");
        let root = fixture.path();
        let archive = root.join("unsafe.zip");
        write_zip(
            &archive,
            &[
                ("../escape.txt", b"escape", zip::CompressionMethod::Stored),
                ("/absolute.txt", b"absolute", zip::CompressionMethod::Stored),
                ("safe.txt", b"safe", zip::CompressionMethod::Stored),
                ("link", b"target", zip::CompressionMethod::Stored),
            ],
        );
        patch_zip_symlink(&archive, "link");
        let token = CancellationToken::new();
        let outcome = extract_here(&archive, root, &token).unwrap();
        assert_eq!(outcome.created_paths, vec![root.join("safe.txt")]);
        assert_eq!(fs::read(root.join("safe.txt")).unwrap(), b"safe");
        assert!(!root.join("escape.txt").exists());
        assert!(!root.join("absolute.txt").exists());
        assert!(!root.join("link").exists());
        assert_eq!(outcome.skipped.len(), 3);
        let reasons: Vec<String> = outcome
            .skipped
            .iter()
            .map(|entry| format!("{}:{}", entry.name, entry.reason))
            .collect();
        assert!(reasons
            .iter()
            .any(|reason| reason.contains("../escape.txt") && reason.contains("..")));
        assert!(reasons
            .iter()
            .any(|reason| reason.contains("/absolute.txt") && reason.contains("absolute")));
        assert!(reasons
            .iter()
            .any(|reason| reason.contains("link") && reason.contains("symlink")));
    }

    #[test]
    fn extracts_tar_gz_xz_bz2_zst_archives() {
        let fixture = TempFixture::new("tar-variants");
        let root = fixture.path();
        let token = CancellationToken::new();
        let cases = [
            ("a.tar", ArchiveFormat::Tar),
            ("b.tar.gz", ArchiveFormat::TarGz),
            ("c.tar.xz", ArchiveFormat::TarXz),
            ("d.tar.bz2", ArchiveFormat::TarBz2),
            ("e.tar.zst", ArchiveFormat::TarZst),
        ];
        for (name, format) in cases {
            let archive = root.join(name);
            write_compressed_tar(
                &archive,
                format,
                &[("folder/note.txt", b"content")],
                &["empty"],
            );
            let outcome = extract_to_folder(&archive, root, &token).unwrap();
            let folder = root.join(archive_stem(&archive).unwrap());
            assert_eq!(outcome.created_paths, vec![folder.clone()]);
            assert_eq!(
                fs::read(folder.join("folder/note.txt")).unwrap(),
                b"content"
            );
            assert!(folder.join("empty").is_dir());
            assert!(outcome.skipped.is_empty());
        }
    }

    #[test]
    fn skips_tar_symlinks_and_hardlinks() {
        let fixture = TempFixture::new("tar-links");
        let root = fixture.path();
        let archive = root.join("links.tar");
        let file = File::create(&archive).unwrap();
        let mut builder = tar::Builder::new(file);
        let mut symlink = tar::Header::new_gnu();
        symlink.set_entry_type(tar::EntryType::Symlink);
        symlink.set_size(0);
        symlink.set_mode(0o777);
        symlink.set_link_name("target.txt").unwrap();
        symlink.set_cksum();
        builder
            .append_data(&mut symlink, "link", io::empty())
            .unwrap();
        let mut hardlink = tar::Header::new_gnu();
        hardlink.set_entry_type(tar::EntryType::Link);
        hardlink.set_size(0);
        hardlink.set_mode(0o644);
        hardlink.set_link_name("target.txt").unwrap();
        hardlink.set_cksum();
        builder
            .append_data(&mut hardlink, "hard", io::empty())
            .unwrap();
        let mut header = tar::Header::new_gnu();
        header.set_size(6);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, "target.txt", &b"target"[..])
            .unwrap();
        builder.finish().unwrap();

        let token = CancellationToken::new();
        let outcome = extract_here(&archive, root, &token).unwrap();
        assert_eq!(outcome.created_paths, vec![root.join("target.txt")]);
        assert!(!root.join("link").exists());
        assert!(!root.join("hard").exists());
        assert_eq!(outcome.skipped.len(), 2);
        let reasons: Vec<String> = outcome
            .skipped
            .iter()
            .map(|entry| format!("{}:{}", entry.name, entry.reason))
            .collect();
        assert!(reasons
            .iter()
            .any(|reason| reason.contains("link") && reason.contains("symlink")));
        assert!(reasons
            .iter()
            .any(|reason| reason.contains("hard") && reason.contains("hard link")));
    }

    #[test]
    fn decompresses_single_files_and_uses_unique_names() {
        let fixture = TempFixture::new("decompress");
        let root = fixture.path();
        let token = CancellationToken::new();
        let cases = [
            (
                "notes.txt.gz",
                CompressionFormat::Gz,
                b"gzip content".as_slice(),
            ),
            (
                "notes.txt.xz",
                CompressionFormat::Xz,
                b"xz content".as_slice(),
            ),
            (
                "notes.txt.bz2",
                CompressionFormat::Bz2,
                b"bzip2 content".as_slice(),
            ),
            (
                "notes.txt.zst",
                CompressionFormat::Zst,
                b"zstd content".as_slice(),
            ),
        ];
        for (index, (name, format, content)) in cases.into_iter().enumerate() {
            let directory = root.join(format!("case-{index}"));
            fs::create_dir_all(&directory).unwrap();
            let archive = directory.join(name);
            write_compressed_file(&archive, format, content);
            let outcome = decompress_here(&archive, &directory, &token).unwrap();
            let expected = directory.join("notes.txt");
            assert_eq!(outcome.created_paths, vec![expected.clone()]);
            assert_eq!(fs::read(&expected).unwrap().as_slice(), content);
            assert!(outcome.skipped.is_empty());

            let second = decompress_here(&archive, &directory, &token).unwrap();
            let conflict = directory.join("notes (2).txt");
            assert_eq!(second.created_paths, vec![conflict.clone()]);
            assert_eq!(fs::read(&conflict).unwrap().as_slice(), content);
        }
    }

    #[test]
    fn rejects_encrypted_and_unsupported_zip_entries() {
        let fixture = TempFixture::new("zip-errors");
        let root = fixture.path();
        let token = CancellationToken::new();

        let encrypted = root.join("encrypted.zip");
        write_zip(
            &encrypted,
            &[("secret.txt", b"secret", zip::CompressionMethod::Stored)],
        );
        patch_zip_headers(&encrypted, true, None);
        let error = extract_here(&encrypted, root, &token).unwrap_err();
        assert!(matches!(error, ArchiveError::EncryptedEntry { .. }));
        assert!(error.to_string().contains("encrypted"));

        let unsupported = root.join("unsupported.zip");
        write_zip(
            &unsupported,
            &[("data.txt", b"data", zip::CompressionMethod::Stored)],
        );
        patch_zip_headers(&unsupported, false, Some(12));
        let error = extract_here(&unsupported, root, &token).unwrap_err();
        assert!(matches!(error, ArchiveError::UnsupportedCompression { .. }));
        assert!(error.to_string().contains("compression"));
    }

    #[test]
    fn cancellation_leaves_no_visible_output() {
        let fixture = TempFixture::new("cancel");
        let root = fixture.path();
        let archive = root.join("bundle.zip");
        write_zip(
            &archive,
            &[("file.txt", b"data", zip::CompressionMethod::Stored)],
        );
        let compressed = root.join("note.txt.gz");
        write_compressed_file(&compressed, CompressionFormat::Gz, b"data");
        let token = CancellationToken::new();
        token.cancel();

        assert_eq!(
            extract_here(&archive, root, &token),
            Err(ArchiveError::Cancelled)
        );
        assert_eq!(
            extract_to_folder(&archive, root, &token),
            Err(ArchiveError::Cancelled)
        );
        assert_eq!(
            decompress_here(&compressed, root, &token),
            Err(ArchiveError::Cancelled)
        );
        let mut names: Vec<String> = fs::read_dir(root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(
            names,
            vec!["bundle.zip".to_string(), "note.txt.gz".to_string()]
        );
    }
}
