use std::fmt;
use std::fs::{self, DirBuilder, File};
use std::io::Read;
use std::os::unix::fs::{symlink, DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub const WORKSPACE_PREFIX: &str = "desktop-scratchpad.";
pub const DOWNLOADS_LINK_NAME: &str = "scratchpad-link";

const CREATION_ATTEMPTS: usize = 128;
const OWNER_ONLY_DIRECTORY_MODE: u32 = 0o700;
const RANDOM_SUFFIX_LENGTH: usize = 12;

static FALLBACK_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkspaceError {
    ParentNotAbsolute(PathBuf),
    ParentMissing(PathBuf),
    ParentNotDirectory(PathBuf),
    ParentNotWritable(PathBuf),
    ParentInspectFailed { path: PathBuf, cause: String },
    CreateExhausted { parent: PathBuf, attempts: usize },
    CreateFailed { path: PathBuf, cause: String },
    CanonicalizeFailed { path: PathBuf, cause: String },
    CleanupUnsafe { path: PathBuf },
    CleanupFailed { path: PathBuf, cause: String },
    DownloadsLinkOccupied { path: PathBuf },
    DownloadsLinkCreateFailed { path: PathBuf, cause: String },
    DownloadsLinkCleanupFailed { path: PathBuf, cause: String },
}

impl fmt::Display for WorkspaceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ParentNotAbsolute(path) => write!(
                formatter,
                "workspace parent must be an absolute path: {}",
                path.display()
            ),
            Self::ParentMissing(path) => write!(
                formatter,
                "workspace parent does not exist: {}",
                path.display()
            ),
            Self::ParentNotDirectory(path) => write!(
                formatter,
                "workspace parent is not a directory: {}",
                path.display()
            ),
            Self::ParentNotWritable(path) => write!(
                formatter,
                "workspace parent is not writable: {}",
                path.display()
            ),
            Self::ParentInspectFailed { path, cause } => write!(
                formatter,
                "could not inspect workspace parent {}: {cause}",
                path.display()
            ),
            Self::CreateExhausted { parent, attempts } => write!(
                formatter,
                "could not create a unique workspace directory in {} after {attempts} attempts",
                parent.display()
            ),
            Self::CreateFailed { path, cause } => write!(
                formatter,
                "could not create workspace directory {}: {cause}",
                path.display()
            ),
            Self::CanonicalizeFailed { path, cause } => write!(
                formatter,
                "could not canonicalize workspace root {}: {cause}",
                path.display()
            ),
            Self::CleanupUnsafe { path } => write!(
                formatter,
                "refusing to remove unsafe workspace root path: {}",
                path.display()
            ),
            Self::CleanupFailed { path, cause } => write!(
                formatter,
                "could not remove workspace directory {}: {cause}",
                path.display()
            ),
            Self::DownloadsLinkOccupied { path } => write!(
                formatter,
                "could not create Downloads shortcut because {} already exists",
                path.display()
            ),
            Self::DownloadsLinkCreateFailed { path, cause } => write!(
                formatter,
                "could not create Downloads shortcut {}: {cause}",
                path.display()
            ),
            Self::DownloadsLinkCleanupFailed { path, cause } => write!(
                formatter,
                "could not remove Downloads shortcut {}: {cause}",
                path.display()
            ),
        }
    }
}

impl std::error::Error for WorkspaceError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Workspace {
    root: PathBuf,
}

impl Workspace {
    pub fn create(parent: Option<&Path>) -> Result<Self, WorkspaceError> {
        create_workspace(parent).map(|root| Self { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn into_root(self) -> PathBuf {
        self.root
    }

    pub fn cleanup(self) -> Result<(), WorkspaceError> {
        cleanup_workspace(&self.root)
    }
}

impl AsRef<Path> for Workspace {
    fn as_ref(&self) -> &Path {
        self.root()
    }
}

pub fn validate_workspace_parent(parent: Option<&Path>) -> Result<PathBuf, WorkspaceError> {
    let resolved = match parent {
        Some(path) if !path.as_os_str().is_empty() => {
            if !path.is_absolute() {
                return Err(WorkspaceError::ParentNotAbsolute(path.to_path_buf()));
            }
            path.to_path_buf()
        }
        _ => std::env::temp_dir(),
    };

    let metadata = match fs::metadata(&resolved) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(WorkspaceError::ParentMissing(resolved));
        }
        Err(error) => {
            return Err(WorkspaceError::ParentInspectFailed {
                path: resolved,
                cause: error.to_string(),
            });
        }
    };

    if !metadata.is_dir() {
        return Err(WorkspaceError::ParentNotDirectory(resolved));
    }

    let mode = metadata.permissions().mode();
    if (mode & 0o222) == 0 || (mode & 0o111) == 0 {
        return Err(WorkspaceError::ParentNotWritable(resolved));
    }

    Ok(resolved)
}

pub fn create_workspace(parent: Option<&Path>) -> Result<PathBuf, WorkspaceError> {
    let resolved_parent = validate_workspace_parent(parent)?;

    for _ in 0..CREATION_ATTEMPTS {
        let directory_name = format!("{WORKSPACE_PREFIX}{}", random_suffix());
        let path = resolved_parent.join(directory_name);
        let mut builder = DirBuilder::new();
        builder.mode(OWNER_ONLY_DIRECTORY_MODE);

        match builder.create(&path) {
            Ok(()) => {
                if let Err(error) = fs::set_permissions(
                    &path,
                    fs::Permissions::from_mode(OWNER_ONLY_DIRECTORY_MODE),
                ) {
                    let _ = fs::remove_dir(&path);
                    return Err(WorkspaceError::CreateFailed {
                        path,
                        cause: error.to_string(),
                    });
                }

                return match fs::canonicalize(&path) {
                    Ok(root) => Ok(root),
                    Err(error) => {
                        let _ = fs::remove_dir_all(&path);
                        Err(WorkspaceError::CanonicalizeFailed {
                            path,
                            cause: error.to_string(),
                        })
                    }
                };
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(WorkspaceError::CreateFailed {
                    path,
                    cause: error.to_string(),
                });
            }
        }
    }

    Err(WorkspaceError::CreateExhausted {
        parent: resolved_parent,
        attempts: CREATION_ATTEMPTS,
    })
}

pub fn cleanup_workspace(root: &Path) -> Result<(), WorkspaceError> {
    if !root.is_absolute() || root.parent().is_none() {
        return Err(WorkspaceError::CleanupUnsafe {
            path: root.to_path_buf(),
        });
    }

    match fs::symlink_metadata(root) {
        Ok(metadata) => {
            if !metadata.is_dir() {
                return Err(WorkspaceError::CleanupFailed {
                    path: root.to_path_buf(),
                    cause: "workspace root is not a directory".to_string(),
                });
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(WorkspaceError::CleanupFailed {
                path: root.to_path_buf(),
                cause: error.to_string(),
            });
        }
    }

    fs::remove_dir_all(root).map_err(|error| WorkspaceError::CleanupFailed {
        path: root.to_path_buf(),
        cause: error.to_string(),
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownloadsLink {
    path: PathBuf,
    target: PathBuf,
}

impl DownloadsLink {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn cleanup(&self) -> Result<(), WorkspaceError> {
        match fs::symlink_metadata(&self.path) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                if fs::read_link(&self.path).ok().as_deref() != Some(self.target.as_path()) {
                    return Ok(());
                }
                fs::remove_file(&self.path).map_err(|error| {
                    WorkspaceError::DownloadsLinkCleanupFailed {
                        path: self.path.clone(),
                        cause: error.to_string(),
                    }
                })
            }
            Ok(_) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(WorkspaceError::DownloadsLinkCleanupFailed {
                path: self.path.clone(),
                cause: error.to_string(),
            }),
        }
    }
}

pub fn create_downloads_link(
    workspace_root: &Path,
    home: &Path,
) -> Result<Option<DownloadsLink>, WorkspaceError> {
    let Some(downloads) = ["Downloads", "downloads"]
        .into_iter()
        .map(|name| home.join(name))
        .find(|path| path.is_dir())
    else {
        return Ok(None);
    };
    let path = downloads.join(DOWNLOADS_LINK_NAME);
    match fs::symlink_metadata(&path) {
        Ok(_) => return Err(WorkspaceError::DownloadsLinkOccupied { path }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(WorkspaceError::DownloadsLinkCreateFailed {
                path,
                cause: error.to_string(),
            });
        }
    }
    symlink(workspace_root, &path).map_err(|error| WorkspaceError::DownloadsLinkCreateFailed {
        path: path.clone(),
        cause: error.to_string(),
    })?;
    Ok(Some(DownloadsLink {
        path,
        target: workspace_root.to_path_buf(),
    }))
}

fn random_suffix() -> String {
    let mut value = read_random_u64();
    const ALPHABET: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut suffix = String::with_capacity(RANDOM_SUFFIX_LENGTH);
    for _ in 0..RANDOM_SUFFIX_LENGTH {
        let index = (value % ALPHABET.len() as u64) as usize;
        suffix.push(ALPHABET[index] as char);
        value /= ALPHABET.len() as u64;
    }
    suffix
}

fn read_random_u64() -> u64 {
    let mut source = match File::open("/dev/urandom") {
        Ok(source) => source,
        Err(_) => return fallback_random_u64(),
    };
    let mut bytes = [0u8; 8];
    if source.read_exact(&mut bytes).is_ok() {
        u64::from_le_bytes(bytes)
    } else {
        fallback_random_u64()
    }
}

fn fallback_random_u64() -> u64 {
    let time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0);
    let counter = FALLBACK_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut value =
        time ^ (u64::from(std::process::id()) << 32) ^ counter.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    value = value.wrapping_add(0x9e37_79b9_7f4a_7c15);
    value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^ (value >> 31)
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

    #[test]
    fn default_parent_uses_system_temp_directory_and_creates_owner_only_directory() {
        let workspace = create_workspace(None).unwrap();
        let canonical_temp = fs::canonicalize(std::env::temp_dir()).unwrap();
        assert_eq!(workspace.parent(), Some(canonical_temp.as_path()));

        let name = workspace.file_name().unwrap().to_string_lossy();
        assert!(name.starts_with(WORKSPACE_PREFIX));
        let metadata = fs::metadata(&workspace).unwrap();
        assert!(metadata.is_dir());
        assert_eq!(metadata.permissions().mode() & 0o777, 0o700);

        cleanup_workspace(&workspace).unwrap();
        assert!(!workspace.exists());
    }

    #[test]
    fn empty_configured_parent_uses_system_temp_directory() {
        let workspace = create_workspace(Some(Path::new(""))).unwrap();
        let canonical_temp = fs::canonicalize(std::env::temp_dir()).unwrap();
        assert_eq!(workspace.parent(), Some(canonical_temp.as_path()));
        cleanup_workspace(&workspace).unwrap();
    }

    #[test]
    fn configured_parent_creates_distinct_owner_only_workspaces_inside_parent() {
        let fixture = TempFixture::new("configured-parent");
        let canonical_parent = fs::canonicalize(fixture.path()).unwrap();

        let first = create_workspace(Some(fixture.path())).unwrap();
        let second = create_workspace(Some(fixture.path())).unwrap();

        assert_ne!(first, second);
        assert_eq!(second.parent(), Some(canonical_parent.as_path()));
        assert_eq!(first.parent(), Some(canonical_parent.as_path()));
        for workspace in [&first, &second] {
            let metadata = fs::metadata(workspace).unwrap();
            assert!(metadata.is_dir());
            assert_eq!(metadata.permissions().mode() & 0o777, 0o700);
        }

        cleanup_workspace(&first).unwrap();
        cleanup_workspace(&second).unwrap();
        assert!(!first.exists());
        assert!(!second.exists());
    }

    #[test]
    fn canonical_root_resolves_symlinked_configured_parent() {
        let fixture = TempFixture::new("symlink-parent");
        let real_parent = fixture.path().join("real-parent");
        let link_parent = fixture.path().join("link-parent");
        fs::create_dir_all(&real_parent).unwrap();
        std::os::unix::fs::symlink(&real_parent, &link_parent).unwrap();

        let workspace = create_workspace(Some(&link_parent)).unwrap();
        let canonical_parent = fs::canonicalize(&real_parent).unwrap();
        assert_eq!(workspace, workspace.canonicalize().unwrap());
        assert!(workspace.starts_with(&canonical_parent));

        cleanup_workspace(&workspace).unwrap();
    }

    #[test]
    fn invalid_configured_parents_fail_with_typed_errors() {
        let fixture = TempFixture::new("invalid-parent");
        let relative = Path::new("relative-workspace-parent");
        assert_eq!(
            create_workspace(Some(relative)),
            Err(WorkspaceError::ParentNotAbsolute(relative.to_path_buf()))
        );

        let missing = fixture.path().join("missing");
        assert_eq!(
            create_workspace(Some(&missing)),
            Err(WorkspaceError::ParentMissing(missing.clone()))
        );

        let plain_file = fixture.path().join("plain-file");
        fs::write(&plain_file, b"not a directory").unwrap();
        assert_eq!(
            create_workspace(Some(&plain_file)),
            Err(WorkspaceError::ParentNotDirectory(plain_file.clone()))
        );

        let unwritable = fixture.path().join("unwritable");
        fs::create_dir_all(&unwritable).unwrap();
        fs::set_permissions(&unwritable, fs::Permissions::from_mode(0o555)).unwrap();
        let result = create_workspace(Some(&unwritable));
        fs::set_permissions(&unwritable, fs::Permissions::from_mode(0o755)).unwrap();

        assert_eq!(
            result,
            Err(WorkspaceError::ParentNotWritable(unwritable.clone()))
        );
        assert_eq!(fs::read_dir(&unwritable).unwrap().count(), 0);
    }

    #[test]
    fn cleanup_removes_workspace_recursively_without_following_internal_symlinks() {
        let fixture = TempFixture::new("cleanup");
        let workspace = create_workspace(Some(fixture.path())).unwrap();
        let nested = workspace.join("folder").join("nested");
        fs::create_dir_all(&nested).unwrap();
        fs::write(nested.join("note.txt"), b"workspace content").unwrap();

        let outside = fixture.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("keep.txt"), b"keep").unwrap();
        std::os::unix::fs::symlink(&outside, workspace.join("escape")).unwrap();

        cleanup_workspace(&workspace).unwrap();
        assert!(!workspace.exists());
        assert_eq!(
            fs::read_to_string(outside.join("keep.txt")).unwrap(),
            "keep"
        );

        cleanup_workspace(&workspace).unwrap();
    }

    #[test]
    fn workspace_wrapper_exposes_root_and_cleans_up() {
        let fixture = TempFixture::new("wrapper");
        let workspace = Workspace::create(Some(fixture.path())).unwrap();
        let root = workspace.root().to_path_buf();
        let root_ref: &Path = workspace.as_ref();
        assert!(root.exists());
        assert_eq!(root_ref, root.as_path());

        workspace.cleanup().unwrap();
        assert!(!root.exists());
    }

    #[test]
    fn downloads_link_prefers_downloads_then_lowercase_and_cleans_up_only_its_own_target() {
        let fixture = TempFixture::new("downloads-link");
        let home = fixture.path().join("home");
        let workspace = fixture.path().join("workspace");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&workspace).unwrap();

        assert_eq!(create_downloads_link(&workspace, &home).unwrap(), None);

        let lowercase = home.join("downloads");
        fs::create_dir_all(&lowercase).unwrap();
        let link = create_downloads_link(&workspace, &home).unwrap().unwrap();
        assert_eq!(link.path(), lowercase.join(DOWNLOADS_LINK_NAME));
        assert_eq!(fs::read_link(link.path()).unwrap(), workspace);
        link.cleanup().unwrap();
        assert!(fs::symlink_metadata(lowercase.join(DOWNLOADS_LINK_NAME)).is_err());

        let uppercase = home.join("Downloads");
        fs::create_dir_all(&uppercase).unwrap();
        let link = create_downloads_link(&workspace, &home).unwrap().unwrap();
        assert_eq!(link.path(), uppercase.join(DOWNLOADS_LINK_NAME));
        link.cleanup().unwrap();

        let replacement = fixture.path().join("replacement");
        fs::create_dir_all(&replacement).unwrap();
        let link = create_downloads_link(&workspace, &home).unwrap().unwrap();
        fs::remove_file(link.path()).unwrap();
        std::os::unix::fs::symlink(&replacement, link.path()).unwrap();
        link.cleanup().unwrap();
        assert_eq!(
            fs::read_link(uppercase.join(DOWNLOADS_LINK_NAME)).unwrap(),
            replacement
        );

        fs::remove_file(uppercase.join(DOWNLOADS_LINK_NAME)).unwrap();
        fs::write(uppercase.join(DOWNLOADS_LINK_NAME), b"occupied").unwrap();
        assert_eq!(
            create_downloads_link(&workspace, &home),
            Err(WorkspaceError::DownloadsLinkOccupied {
                path: uppercase.join(DOWNLOADS_LINK_NAME)
            })
        );
    }
}
