use std::collections::HashMap;
use std::ffi::OsStr;
use std::fmt;
use std::fs;
use std::io;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::core::tree::{
    NodeKind, NodeMetadata, ObservedEntry, ReconcileReport, TreeError, WorkspaceTree,
};
use crate::fs::jobs::{
    CancellationToken, EntryKind as JobEntryKind, ScanResult, ScannedEntry as JobScannedEntry,
};
use crate::fs::trash::SESSION_TRASH_DIR_NAME;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FileIdentity {
    pub device: u64,
    pub inode: u64,
}

impl FileIdentity {
    pub fn from_metadata(metadata: &fs::Metadata) -> Self {
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScanMetadata {
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub identity: FileIdentity,
}

impl ScanMetadata {
    pub fn from_metadata(metadata: &fs::Metadata) -> Self {
        Self {
            size: metadata.len(),
            modified: metadata.modified().ok(),
            identity: FileIdentity::from_metadata(metadata),
        }
    }

    pub fn to_tree_metadata(&self) -> NodeMetadata {
        NodeMetadata::new(self.size, self.modified)
    }

    pub fn content_differs_from(&self, previous: &Self) -> bool {
        self.size != previous.size
            || self.modified != previous.modified
            || self.identity != previous.identity
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScanEntry {
    pub relative_path: String,
    pub kind: NodeKind,
    pub metadata: ScanMetadata,
}

impl ScanEntry {
    pub fn to_observed_entry(&self) -> ObservedEntry {
        ObservedEntry::new(self.relative_path.clone(), self.kind)
            .with_metadata(self.metadata.to_tree_metadata())
    }

    pub fn to_scanned_entry(&self) -> JobScannedEntry {
        JobScannedEntry {
            relative_path: PathBuf::from(&self.relative_path),
            kind: match self.kind {
                NodeKind::File => JobEntryKind::File,
                NodeKind::Folder => JobEntryKind::Folder,
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UnsupportedKind {
    Symlink,
    Socket,
    Fifo,
    BlockDevice,
    CharDevice,
    Other,
    NonUtf8Name,
}

impl fmt::Display for UnsupportedKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Symlink => "symlink",
            Self::Socket => "socket",
            Self::Fifo => "FIFO",
            Self::BlockDevice => "block device",
            Self::CharDevice => "character device",
            Self::Other => "other special file",
            Self::NonUtf8Name => "non-UTF-8 name",
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnsupportedEntry {
    pub relative_path: PathBuf,
    pub kind: UnsupportedKind,
}

impl fmt::Display for UnsupportedEntry {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "unsupported {} entry: {}",
            self.kind,
            self.relative_path.display()
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScanError {
    RootMissing(PathBuf),
    RootNotDirectory(PathBuf),
    RootInspectFailed {
        path: PathBuf,
        cause: String,
    },
    ReadDirectoryFailed {
        relative_path: PathBuf,
        cause: String,
    },
    ReadEntryFailed {
        relative_path: PathBuf,
        cause: String,
    },
    MetadataFailed {
        relative_path: PathBuf,
        cause: String,
    },
    Cancelled,
}

impl fmt::Display for ScanError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RootMissing(path) => write!(
                formatter,
                "workspace root does not exist: {}",
                path.display()
            ),
            Self::RootNotDirectory(path) => write!(
                formatter,
                "workspace root is not a directory: {}",
                path.display()
            ),
            Self::RootInspectFailed { path, cause } => write!(
                formatter,
                "could not inspect workspace root {}: {cause}",
                path.display()
            ),
            Self::ReadDirectoryFailed {
                relative_path,
                cause,
            } => write!(
                formatter,
                "could not read workspace directory {}: {cause}",
                display_relative_path(relative_path)
            ),
            Self::ReadEntryFailed {
                relative_path,
                cause,
            } => write!(
                formatter,
                "could not read an entry in workspace directory {}: {cause}",
                display_relative_path(relative_path)
            ),
            Self::MetadataFailed {
                relative_path,
                cause,
            } => write!(
                formatter,
                "could not read metadata for {}: {cause}",
                relative_path.display()
            ),
            Self::Cancelled => formatter.write_str("workspace scan was canceled"),
        }
    }
}

impl std::error::Error for ScanError {}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScanSnapshot {
    pub root: PathBuf,
    pub entries: Vec<ScanEntry>,
    pub unsupported: Vec<UnsupportedEntry>,
}

impl ScanSnapshot {
    pub fn entry(&self, relative_path: &str) -> Option<&ScanEntry> {
        self.entries
            .iter()
            .find(|entry| entry.relative_path == relative_path)
    }

    pub fn observed_entries(&self) -> Vec<ObservedEntry> {
        self.entries
            .iter()
            .map(ScanEntry::to_observed_entry)
            .collect()
    }

    pub fn has_unsupported(&self) -> bool {
        !self.unsupported.is_empty()
    }

    pub fn warnings(&self) -> &[UnsupportedEntry] {
        &self.unsupported
    }

    pub fn to_scan_result(&self) -> ScanResult {
        ScanResult::from(self)
    }

    pub fn reconcile(&self, tree: &mut WorkspaceTree) -> Result<ReconcileReport, TreeError> {
        reconcile_tree(tree, self)
    }
}

impl From<&ScanEntry> for JobScannedEntry {
    fn from(entry: &ScanEntry) -> Self {
        entry.to_scanned_entry()
    }
}

impl From<ScanEntry> for JobScannedEntry {
    fn from(entry: ScanEntry) -> Self {
        Self::from(&entry)
    }
}

impl From<&ScanSnapshot> for ScanResult {
    fn from(snapshot: &ScanSnapshot) -> Self {
        Self {
            root: snapshot.root.clone(),
            entries: snapshot
                .entries
                .iter()
                .map(ScanEntry::to_scanned_entry)
                .collect(),
            unsupported: snapshot
                .unsupported
                .iter()
                .map(|entry| entry.relative_path.clone())
                .collect(),
        }
    }
}

impl From<ScanSnapshot> for ScanResult {
    fn from(snapshot: ScanSnapshot) -> Self {
        Self::from(&snapshot)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScanReconciler {
    signatures: HashMap<String, EntrySignature>,
}

impl ScanReconciler {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_snapshot(snapshot: &ScanSnapshot) -> Self {
        Self {
            signatures: signatures_from_snapshot(snapshot),
        }
    }

    pub fn reconcile(
        &mut self,
        tree: &mut WorkspaceTree,
        snapshot: &ScanSnapshot,
    ) -> Result<ReconcileReport, TreeError> {
        let observed = snapshot.observed_entries();
        let mut report = tree.reconcile(&observed)?;

        for entry in &snapshot.entries {
            if entry.kind != NodeKind::File {
                continue;
            }
            let Some(previous) = self.signatures.get(&entry.relative_path) else {
                continue;
            };
            if previous.kind != NodeKind::File
                || previous.metadata.identity == entry.metadata.identity
            {
                continue;
            }
            let Some(node_id) = tree.node_by_path(&entry.relative_path) else {
                continue;
            };
            if report.created.contains(&node_id) || report.content_changed.contains(&node_id) {
                continue;
            }
            let current_metadata = entry.metadata.to_tree_metadata();
            if tree.node(node_id).and_then(|node| node.metadata.as_ref()) != Some(&current_metadata)
            {
                continue;
            }
            if previous.metadata.to_tree_metadata() != current_metadata {
                continue;
            }
            tree.advance_content_revision(node_id)?;
            report.content_changed.push(node_id);
        }

        self.signatures = signatures_from_snapshot(snapshot);
        Ok(report)
    }
}

fn signatures_from_snapshot(snapshot: &ScanSnapshot) -> HashMap<String, EntrySignature> {
    snapshot
        .entries
        .iter()
        .map(|entry| {
            (
                entry.relative_path.clone(),
                EntrySignature {
                    kind: entry.kind,
                    metadata: entry.metadata.clone(),
                },
            )
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct EntrySignature {
    kind: NodeKind,
    metadata: ScanMetadata,
}

pub fn scan_workspace(root: &Path) -> Result<ScanSnapshot, ScanError> {
    scan_workspace_inner(root, None)
}

pub fn scan_workspace_with_cancellation(
    root: &Path,
    cancellation: &CancellationToken,
) -> Result<ScanSnapshot, ScanError> {
    scan_workspace_inner(root, Some(cancellation))
}

fn scan_workspace_inner(
    root: &Path,
    cancellation: Option<&CancellationToken>,
) -> Result<ScanSnapshot, ScanError> {
    let root_metadata = match fs::symlink_metadata(root) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(ScanError::RootMissing(root.to_path_buf()));
        }
        Err(error) => {
            return Err(ScanError::RootInspectFailed {
                path: root.to_path_buf(),
                cause: error.to_string(),
            });
        }
    };

    if !root_metadata.is_dir() {
        return Err(ScanError::RootNotDirectory(root.to_path_buf()));
    }

    let mut snapshot = ScanSnapshot {
        root: root.to_path_buf(),
        entries: Vec::new(),
        unsupported: Vec::new(),
    };
    scan_directory("", root, &mut snapshot, cancellation)?;
    Ok(snapshot)
}

fn scan_directory(
    relative_dir: &str,
    directory: &Path,
    snapshot: &mut ScanSnapshot,
    cancellation: Option<&CancellationToken>,
) -> Result<(), ScanError> {
    check_cancelled(cancellation)?;
    let relative_dir_path = PathBuf::from(relative_dir);
    let reader = fs::read_dir(directory).map_err(|error| ScanError::ReadDirectoryFailed {
        relative_path: relative_dir_path.clone(),
        cause: error.to_string(),
    })?;

    let mut children = Vec::new();
    for entry in reader {
        check_cancelled(cancellation)?;
        let entry = entry.map_err(|error| ScanError::ReadEntryFailed {
            relative_path: relative_dir_path.clone(),
            cause: error.to_string(),
        })?;
        children.push(entry);
    }

    children.sort_by_key(|left| left.file_name());

    for child in children {
        check_cancelled(cancellation)?;
        let file_name = child.file_name();
        if relative_dir.is_empty() && file_name == OsStr::new(SESSION_TRASH_DIR_NAME) {
            continue;
        }
        let child_path = child.path();
        let metadata = match fs::symlink_metadata(&child_path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(ScanError::MetadataFailed {
                    relative_path: join_relative_pathbuf(relative_dir, &file_name),
                    cause: error.to_string(),
                });
            }
        };

        let file_type = metadata.file_type();
        if let Some(kind) = unsupported_kind(&file_type) {
            snapshot.unsupported.push(UnsupportedEntry {
                relative_path: join_relative_pathbuf(relative_dir, &file_name),
                kind,
            });
            continue;
        }

        let Some(name) = file_name.to_str() else {
            snapshot.unsupported.push(UnsupportedEntry {
                relative_path: join_relative_pathbuf(relative_dir, &file_name),
                kind: UnsupportedKind::NonUtf8Name,
            });
            continue;
        };

        let relative_path = if relative_dir.is_empty() {
            name.to_string()
        } else {
            format!("{relative_dir}/{name}")
        };
        let kind = if file_type.is_dir() {
            NodeKind::Folder
        } else {
            NodeKind::File
        };
        snapshot.entries.push(ScanEntry {
            relative_path: relative_path.clone(),
            kind,
            metadata: ScanMetadata::from_metadata(&metadata),
        });

        if kind == NodeKind::Folder {
            scan_directory(&relative_path, &child_path, snapshot, cancellation)?;
        }
    }

    Ok(())
}

fn unsupported_kind(file_type: &fs::FileType) -> Option<UnsupportedKind> {
    if file_type.is_symlink() {
        Some(UnsupportedKind::Symlink)
    } else if file_type.is_dir() || file_type.is_file() {
        None
    } else if file_type.is_socket() {
        Some(UnsupportedKind::Socket)
    } else if file_type.is_fifo() {
        Some(UnsupportedKind::Fifo)
    } else if file_type.is_block_device() {
        Some(UnsupportedKind::BlockDevice)
    } else if file_type.is_char_device() {
        Some(UnsupportedKind::CharDevice)
    } else {
        Some(UnsupportedKind::Other)
    }
}

fn join_relative_pathbuf(parent: &str, name: &OsStr) -> PathBuf {
    if parent.is_empty() {
        PathBuf::from(name)
    } else {
        Path::new(parent).join(name)
    }
}

fn check_cancelled(cancellation: Option<&CancellationToken>) -> Result<(), ScanError> {
    match cancellation {
        Some(token) if token.is_cancelled() => Err(ScanError::Cancelled),
        _ => Ok(()),
    }
}

fn display_relative_path(path: &Path) -> String {
    if path.as_os_str().is_empty() {
        ".".to_string()
    } else {
        path.display().to_string()
    }
}

pub fn reconcile_tree(
    tree: &mut WorkspaceTree,
    snapshot: &ScanSnapshot,
) -> Result<ReconcileReport, TreeError> {
    let observed = snapshot.observed_entries();
    tree.reconcile(&observed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::geometry::Point;
    use crate::fs::jobs::EntryKind;
    use std::os::unix::fs::symlink;
    use std::os::unix::net::UnixListener;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, UNIX_EPOCH};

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

    fn workspace_dir(fixture: &TempFixture) -> PathBuf {
        let workspace = fixture.path().join("workspace");
        fs::create_dir_all(&workspace).unwrap();
        workspace
    }

    #[test]
    fn scan_does_not_follow_symlinks_and_reports_unsupported_entries() {
        let fixture = TempFixture::new("unsupported");
        let workspace = workspace_dir(&fixture);
        let outside = fixture.path().join("outside");
        fs::create_dir_all(workspace.join("dir")).unwrap();
        fs::create_dir_all(&outside).unwrap();

        fs::write(workspace.join("ok.txt"), b"ok").unwrap();
        fs::write(workspace.join("dir").join("inside.txt"), b"inside").unwrap();
        fs::write(outside.join("secret.txt"), b"secret").unwrap();
        symlink(&outside, workspace.join("escape")).unwrap();
        symlink(workspace.join("dir"), workspace.join("dir-link")).unwrap();
        let socket_path = workspace.join("socket");
        let _listener = UnixListener::bind(&socket_path).unwrap();

        let snapshot = scan_workspace(&workspace).unwrap();
        let entry_paths: Vec<&str> = snapshot
            .entries
            .iter()
            .map(|entry| entry.relative_path.as_str())
            .collect();

        assert!(entry_paths.contains(&"ok.txt"));
        assert!(entry_paths.contains(&"dir"));
        assert!(entry_paths.contains(&"dir/inside.txt"));
        assert!(!entry_paths.contains(&"escape"));
        assert!(!entry_paths.contains(&"dir-link"));
        assert!(!entry_paths.contains(&"dir-link/inside.txt"));
        assert!(!entry_paths.contains(&"socket"));
        assert!(!entry_paths.iter().any(|path| path.contains("secret.txt")));

        let unsupported: Vec<(PathBuf, UnsupportedKind)> = snapshot
            .unsupported
            .iter()
            .map(|entry| (entry.relative_path.clone(), entry.kind))
            .collect();
        assert!(unsupported.contains(&(PathBuf::from("escape"), UnsupportedKind::Symlink)));
        assert!(unsupported.contains(&(PathBuf::from("dir-link"), UnsupportedKind::Symlink)));
        assert!(unsupported.contains(&(PathBuf::from("socket"), UnsupportedKind::Socket)));
        assert!(snapshot.has_unsupported());
        assert_eq!(snapshot.warnings().len(), snapshot.unsupported.len());

        let ok_metadata = fs::symlink_metadata(workspace.join("ok.txt")).unwrap();
        let ok_entry = snapshot.entry("ok.txt").unwrap();
        assert_eq!(ok_entry.kind, NodeKind::File);
        assert_eq!(ok_entry.metadata.size, ok_metadata.len());
        assert_eq!(ok_entry.metadata.modified, ok_metadata.modified().ok());
        assert_eq!(
            ok_entry.metadata.identity,
            FileIdentity::from_metadata(&ok_metadata)
        );

        let scan_result = snapshot.to_scan_result();
        assert_eq!(scan_result.root, workspace);
        assert!(scan_result.entries.iter().any(|entry| {
            entry.relative_path == Path::new("dir/inside.txt") && entry.kind == EntryKind::File
        }));
        assert!(scan_result.unsupported.contains(&PathBuf::from("escape")));
        assert!(scan_result.unsupported.contains(&PathBuf::from("socket")));
        assert_eq!(ScanResult::from(&snapshot), scan_result);
    }

    #[test]
    fn scan_ignores_reserved_session_trash_directory() {
        let fixture = TempFixture::new("session-trash");
        let workspace = fixture.path().join("workspace");
        let trash = workspace.join(SESSION_TRASH_DIR_NAME);
        fs::create_dir_all(trash.join("files")).unwrap();
        fs::create_dir_all(trash.join("info")).unwrap();
        fs::write(trash.join("files").join("deleted.txt"), b"deleted").unwrap();
        fs::write(trash.join("info").join("deleted.txt.trashinfo"), b"info").unwrap();
        fs::write(workspace.join("visible.txt"), b"visible").unwrap();
        let snapshot = scan_workspace(&workspace).unwrap();
        let paths: Vec<&str> = snapshot
            .entries
            .iter()
            .map(|entry| entry.relative_path.as_str())
            .collect();
        assert_eq!(paths, vec!["visible.txt"]);
        assert!(snapshot.unsupported.is_empty());
    }

    #[test]
    fn scan_rejects_missing_non_directory_and_symlink_roots() {
        let fixture = TempFixture::new("root-errors");
        let missing = fixture.path().join("missing");
        assert_eq!(
            scan_workspace(&missing),
            Err(ScanError::RootMissing(missing.clone()))
        );

        let plain_file = fixture.path().join("plain-file");
        fs::write(&plain_file, b"content").unwrap();
        assert_eq!(
            scan_workspace(&plain_file),
            Err(ScanError::RootNotDirectory(plain_file.clone()))
        );

        let real = fixture.path().join("real");
        fs::create_dir_all(&real).unwrap();
        fs::write(real.join("inside.txt"), b"inside").unwrap();
        let link = fixture.path().join("link");
        symlink(&real, &link).unwrap();
        assert_eq!(
            scan_workspace(&link),
            Err(ScanError::RootNotDirectory(link.clone()))
        );
    }

    #[test]
    fn scan_honors_cancellation_token() {
        let fixture = TempFixture::new("cancellation");
        let workspace = workspace_dir(&fixture);
        fs::write(workspace.join("note.txt"), b"note").unwrap();
        let cancellation = CancellationToken::new();
        cancellation.cancel();
        assert_eq!(
            scan_workspace_with_cancellation(&workspace, &cancellation),
            Err(ScanError::Cancelled)
        );
    }

    #[test]
    fn reconciliation_adds_new_paths_with_default_order_and_collapsed_folders() {
        let fixture = TempFixture::new("reconcile-new");
        let workspace = workspace_dir(&fixture);
        fs::create_dir_all(workspace.join("beta").join("inner")).unwrap();
        fs::create_dir_all(workspace.join("alpha")).unwrap();
        fs::write(workspace.join("zebra.txt"), b"z").unwrap();
        fs::write(workspace.join("apple.txt"), b"a").unwrap();
        fs::write(
            workspace.join("beta").join("inner").join("leaf.txt"),
            b"leaf",
        )
        .unwrap();

        let snapshot = scan_workspace(&workspace).unwrap();
        let mut tree = WorkspaceTree::new();
        let report = snapshot.reconcile(&mut tree).unwrap();

        assert_eq!(report.created.len(), 6);
        assert_eq!(report.created_top_level.len(), 4);
        assert!(report.content_changed.is_empty());
        assert!(report.removed.is_empty());

        let top_level_names: Vec<&str> = tree
            .top_level_nodes()
            .iter()
            .map(|&id| tree.node(id).unwrap().name.as_str())
            .collect();
        assert_eq!(
            top_level_names,
            vec!["alpha", "beta", "apple.txt", "zebra.txt"]
        );
        for path in ["alpha", "beta", "beta/inner"] {
            let id = tree.node_by_path(path).unwrap();
            assert!(!tree.is_expanded(id));
        }
        let beta = tree.node_by_path("beta").unwrap();
        let beta_child_names: Vec<&str> = tree
            .children(beta)
            .unwrap()
            .iter()
            .map(|&id| tree.node(id).unwrap().name.as_str())
            .collect();
        assert_eq!(beta_child_names, vec!["inner"]);
        let apple = tree.node_by_path("apple.txt").unwrap();
        assert_eq!(tree.node(apple).unwrap().content_revision, 1);
        assert!(snapshot.unsupported.is_empty());
    }

    #[test]
    fn atomic_replacement_preserves_identity_layout_and_order_and_advances_revision() {
        let fixture = TempFixture::new("atomic-replace");
        let workspace = workspace_dir(&fixture);
        fs::create_dir_all(workspace.join("folder")).unwrap();
        fs::write(workspace.join("folder").join("b.txt"), b"0123456789").unwrap();
        fs::write(workspace.join("folder").join("a.txt"), b"abcdefghij").unwrap();
        fs::write(workspace.join("top.txt"), b"top").unwrap();

        let mut reconciler = ScanReconciler::new();
        let mut tree = WorkspaceTree::new();
        let initial = scan_workspace(&workspace).unwrap();
        reconciler.reconcile(&mut tree, &initial).unwrap();

        let folder_id = tree.node_by_path("folder").unwrap();
        let b_id = tree.node_by_path("folder/b.txt").unwrap();
        let a_id = tree.node_by_path("folder/a.txt").unwrap();
        let top_id = tree.node_by_path("top.txt").unwrap();
        tree.set_expanded(folder_id, true).unwrap();
        tree.set_child_order(Some(folder_id), &[b_id, a_id])
            .unwrap();
        let folder_anchor = Point::new(42.0, -17.0);
        let top_anchor = Point::new(-8.0, 9.0);
        tree.set_anchor(folder_id, folder_anchor).unwrap();
        tree.set_anchor(top_id, top_anchor).unwrap();
        let old_revision = tree.node(b_id).unwrap().content_revision;

        let temporary_path = workspace.join("folder").join(".b.tmp");
        fs::write(&temporary_path, b"9876543210").unwrap();
        fs::rename(&temporary_path, workspace.join("folder").join("b.txt")).unwrap();

        let replaced = scan_workspace(&workspace).unwrap();
        let old_identity = initial.entry("folder/b.txt").unwrap().metadata.identity;
        let new_identity = replaced.entry("folder/b.txt").unwrap().metadata.identity;
        assert_ne!(old_identity, new_identity);

        let report = reconciler.reconcile(&mut tree, &replaced).unwrap();
        assert_eq!(tree.node_by_path("folder"), Some(folder_id));
        assert_eq!(tree.node_by_path("folder/b.txt"), Some(b_id));
        assert_eq!(tree.node_by_path("folder/a.txt"), Some(a_id));
        assert_eq!(tree.node_by_path("top.txt"), Some(top_id));
        assert!(tree.is_expanded(folder_id));
        assert_eq!(tree.children(folder_id).unwrap(), &[b_id, a_id]);
        assert_eq!(tree.anchor(folder_id), Some(folder_anchor));
        assert_eq!(tree.anchor(top_id), Some(top_anchor));
        assert_eq!(tree.node(b_id).unwrap().content_revision, old_revision + 1);
        assert_eq!(report.content_changed, vec![b_id]);
        assert!(report.created.is_empty());
        assert!(report.removed.is_empty());
        let replaced_metadata = replaced
            .entry("folder/b.txt")
            .unwrap()
            .metadata
            .to_tree_metadata();
        assert_eq!(
            tree.node(b_id).unwrap().metadata.as_ref(),
            Some(&replaced_metadata)
        );
    }

    #[test]
    fn external_content_write_advances_revision_without_replacing_node() {
        let fixture = TempFixture::new("content-write");
        let workspace = workspace_dir(&fixture);
        fs::write(workspace.join("note.txt"), b"short").unwrap();

        let mut tree = WorkspaceTree::new();
        let mut reconciler = ScanReconciler::new();
        let initial = scan_workspace(&workspace).unwrap();
        reconciler.reconcile(&mut tree, &initial).unwrap();
        let id = tree.node_by_path("note.txt").unwrap();
        let old_revision = tree.node(id).unwrap().content_revision;

        let updated_content = b"a longer replacement body";
        fs::write(workspace.join("note.txt"), updated_content).unwrap();
        let updated = scan_workspace(&workspace).unwrap();
        let report = reconciler.reconcile(&mut tree, &updated).unwrap();

        assert_eq!(tree.node_by_path("note.txt"), Some(id));
        assert_eq!(tree.node(id).unwrap().content_revision, old_revision + 1);
        assert_eq!(report.content_changed, vec![id]);
        assert!(report.created.is_empty());
        assert!(report.removed.is_empty());
        assert_eq!(
            tree.node(id).unwrap().metadata.as_ref().unwrap().size,
            updated_content.len() as u64
        );
    }

    #[test]
    fn external_delete_removes_subtree_order_and_metadata() {
        let fixture = TempFixture::new("delete");
        let workspace = workspace_dir(&fixture);
        fs::create_dir_all(workspace.join("dir").join("nested")).unwrap();
        fs::write(
            workspace.join("dir").join("nested").join("leaf.txt"),
            b"leaf",
        )
        .unwrap();
        fs::write(workspace.join("dir").join("sibling.txt"), b"sibling").unwrap();
        fs::write(workspace.join("keep.txt"), b"keep").unwrap();

        let mut tree = WorkspaceTree::new();
        let mut reconciler = ScanReconciler::new();
        let initial = scan_workspace(&workspace).unwrap();
        reconciler.reconcile(&mut tree, &initial).unwrap();

        let dir_id = tree.node_by_path("dir").unwrap();
        let nested_id = tree.node_by_path("dir/nested").unwrap();
        let leaf_id = tree.node_by_path("dir/nested/leaf.txt").unwrap();
        let keep_id = tree.node_by_path("keep.txt").unwrap();
        tree.set_expanded(dir_id, true).unwrap();
        tree.set_expanded(nested_id, true).unwrap();
        tree.set_anchor(dir_id, Point::new(5.0, 6.0)).unwrap();

        fs::remove_dir_all(workspace.join("dir")).unwrap();
        let updated = scan_workspace(&workspace).unwrap();
        let report = reconciler.reconcile(&mut tree, &updated).unwrap();

        assert!(!tree.contains(dir_id));
        assert!(!tree.contains(nested_id));
        assert!(!tree.contains(leaf_id));
        assert!(tree.anchor(dir_id).is_none());
        assert_eq!(tree.top_level_nodes(), &[keep_id]);
        assert_eq!(report.removed, vec![dir_id]);
        assert!(report.content_changed.is_empty());
        assert!(report.created.is_empty());
    }

    #[test]
    fn reconciler_bumps_revision_when_identity_changes_without_metadata_change() {
        let snapshot_for = |inode: u64| ScanSnapshot {
            root: PathBuf::from("/workspace"),
            entries: vec![ScanEntry {
                relative_path: "file.txt".to_string(),
                kind: NodeKind::File,
                metadata: ScanMetadata {
                    size: 4,
                    modified: Some(UNIX_EPOCH + Duration::from_secs(1_700_000_000)),
                    identity: FileIdentity { device: 7, inode },
                },
            }],
            unsupported: Vec::new(),
        };

        let first = snapshot_for(1);
        let mut tree = WorkspaceTree::new();
        let mut reconciler = ScanReconciler::from_snapshot(&first);
        let initial = reconciler.reconcile(&mut tree, &first).unwrap();
        let id = tree.node_by_path("file.txt").unwrap();
        assert_eq!(initial.created, vec![id]);
        assert_eq!(tree.node(id).unwrap().content_revision, 1);

        let second = snapshot_for(2);
        let report = reconciler.reconcile(&mut tree, &second).unwrap();
        assert_eq!(tree.node_by_path("file.txt"), Some(id));
        assert_eq!(tree.node(id).unwrap().content_revision, 2);
        assert_eq!(report.content_changed, vec![id]);
        assert!(report.created.is_empty());
        assert!(report.removed.is_empty());

        let unchanged = reconciler.reconcile(&mut tree, &second).unwrap();
        assert_eq!(tree.node(id).unwrap().content_revision, 2);
        assert!(unchanged.content_changed.is_empty());
    }
}
