use std::ffi::OsStr;
use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::Value;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DragAction {
    #[default]
    Copy,
    Move,
}

impl DragAction {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Copy => "copy",
            Self::Move => "move",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "copy" => Some(Self::Copy),
            "move" => Some(Self::Move),
            _ => None,
        }
    }
}

impl fmt::Display for DragAction {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub drag_in: DragAction,
    pub drag_out: DragAction,
    pub prompt_on_close: bool,
    pub downloads_link: bool,
    pub workspace_parent: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            drag_in: DragAction::Copy,
            drag_out: DragAction::Copy,
            prompt_on_close: true,
            downloads_link: true,
            workspace_parent: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfigWarning {
    ReadFailed { path: String, message: String },
    InvalidJson { message: String },
    NotAnObject,
    InvalidField { field: &'static str, reason: String },
}

impl fmt::Display for ConfigWarning {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ReadFailed { path, message } => {
                write!(formatter, "could not read settings file {path}: {message}")
            }
            Self::InvalidJson { message } => {
                write!(
                    formatter,
                    "invalid settings JSON; using defaults: {message}"
                )
            }
            Self::NotAnObject => {
                formatter.write_str("settings JSON must be an object; using defaults")
            }
            Self::InvalidField { field, reason } => {
                write!(
                    formatter,
                    "invalid setting '{field}'; using default: {reason}"
                )
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct LoadedConfig {
    pub config: Config,
    pub warnings: Vec<ConfigWarning>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfigSaveError {
    Serialize(String),
    Io {
        operation: &'static str,
        path: PathBuf,
        message: String,
    },
}

impl fmt::Display for ConfigSaveError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Serialize(message) => {
                write!(formatter, "could not serialize settings: {message}")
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
        }
    }
}

impl std::error::Error for ConfigSaveError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkspaceParentError {
    NotAbsolute(PathBuf),
    Missing(PathBuf),
    NotDirectory(PathBuf),
    NotWritable(PathBuf),
    Io { path: PathBuf, message: String },
}

impl fmt::Display for WorkspaceParentError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAbsolute(path) => write!(
                formatter,
                "workspace parent must be an absolute path: {}",
                path.display()
            ),
            Self::Missing(path) => write!(
                formatter,
                "workspace parent does not exist: {}",
                path.display()
            ),
            Self::NotDirectory(path) => write!(
                formatter,
                "workspace parent is not a directory: {}",
                path.display()
            ),
            Self::NotWritable(path) => write!(
                formatter,
                "workspace parent is not writable: {}",
                path.display()
            ),
            Self::Io { path, message } => write!(
                formatter,
                "could not inspect workspace parent {}: {message}",
                path.display()
            ),
        }
    }
}

impl std::error::Error for WorkspaceParentError {}

pub fn config_path() -> PathBuf {
    config_path_with(
        std::env::var_os("XDG_CONFIG_HOME").as_deref(),
        std::env::var_os("HOME").as_deref(),
    )
}

pub fn config_path_with(xdg_config_home: Option<&OsStr>, home: Option<&OsStr>) -> PathBuf {
    let base = xdg_config_home
        .filter(|value| !value.is_empty())
        .map(|value| Path::new(value).to_path_buf())
        .or_else(|| {
            home.filter(|value| !value.is_empty())
                .map(|value| Path::new(value).join(".config"))
        })
        .unwrap_or_else(|| PathBuf::from(".config"));
    base.join("desktop-scratchpad").join("config.json")
}

pub fn load() -> LoadedConfig {
    load_from_path(&config_path())
}

pub fn load_from_path(path: &Path) -> LoadedConfig {
    match fs::read_to_string(path) {
        Ok(text) => load_from_str(&text),
        Err(error) if error.kind() == io::ErrorKind::NotFound => LoadedConfig::default(),
        Err(error) => LoadedConfig {
            config: Config::default(),
            warnings: vec![ConfigWarning::ReadFailed {
                path: path.display().to_string(),
                message: error.to_string(),
            }],
        },
    }
}

pub fn load_from_str(json: &str) -> LoadedConfig {
    let value: Value = match serde_json::from_str(json) {
        Ok(value) => value,
        Err(error) => {
            return LoadedConfig {
                config: Config::default(),
                warnings: vec![ConfigWarning::InvalidJson {
                    message: error.to_string(),
                }],
            };
        }
    };
    let Value::Object(object) = value else {
        return LoadedConfig {
            config: Config::default(),
            warnings: vec![ConfigWarning::NotAnObject],
        };
    };
    let mut warnings = Vec::new();
    let drag_in = parse_drag_action(&object, "drag_in", DragAction::Copy, &mut warnings);
    let drag_out = parse_drag_action(&object, "drag_out", DragAction::Copy, &mut warnings);
    let prompt_on_close = parse_bool(&object, "prompt_on_close", true, &mut warnings);
    let downloads_link = parse_bool(&object, "downloads_link", true, &mut warnings);
    let workspace_parent = parse_workspace_parent(&object, &mut warnings);
    LoadedConfig {
        config: Config {
            drag_in,
            drag_out,
            prompt_on_close,
            downloads_link,
            workspace_parent,
        },
        warnings,
    }
}

fn parse_drag_action(
    object: &serde_json::Map<String, Value>,
    field: &'static str,
    default: DragAction,
    warnings: &mut Vec<ConfigWarning>,
) -> DragAction {
    let Some(value) = object.get(field) else {
        return default;
    };
    let Some(text) = value.as_str() else {
        warnings.push(ConfigWarning::InvalidField {
            field,
            reason: "expected \"copy\" or \"move\"".to_string(),
        });
        return default;
    };
    match DragAction::parse(text) {
        Some(action) => action,
        None => {
            warnings.push(ConfigWarning::InvalidField {
                field,
                reason: format!("unsupported value {text:?}"),
            });
            default
        }
    }
}

fn parse_bool(
    object: &serde_json::Map<String, Value>,
    field: &'static str,
    default: bool,
    warnings: &mut Vec<ConfigWarning>,
) -> bool {
    let Some(value) = object.get(field) else {
        return default;
    };
    match value.as_bool() {
        Some(value) => value,
        None => {
            warnings.push(ConfigWarning::InvalidField {
                field,
                reason: "expected a boolean".to_string(),
            });
            default
        }
    }
}

fn parse_workspace_parent(
    object: &serde_json::Map<String, Value>,
    warnings: &mut Vec<ConfigWarning>,
) -> Option<String> {
    let value = object.get("workspace_parent")?;
    match value {
        Value::Null => None,
        Value::String(text) => Some(text.clone()),
        _ => {
            warnings.push(ConfigWarning::InvalidField {
                field: "workspace_parent",
                reason: "expected null or a string path".to_string(),
            });
            None
        }
    }
}

impl Config {
    pub fn to_json_string(&self) -> Result<String, ConfigSaveError> {
        let value = serde_json::json!({
            "drag_in": self.drag_in.as_str(),
            "drag_out": self.drag_out.as_str(),
            "prompt_on_close": self.prompt_on_close,
            "downloads_link": self.downloads_link,
            "workspace_parent": self.workspace_parent.as_deref(),
        });
        let mut text = serde_json::to_string_pretty(&value)
            .map_err(|error| ConfigSaveError::Serialize(error.to_string()))?;
        text.push('\n');
        Ok(text)
    }

    pub fn save(&self) -> Result<(), ConfigSaveError> {
        self.save_to_path(&config_path())
    }

    pub fn save_to_path(&self, path: &Path) -> Result<(), ConfigSaveError> {
        let contents = self.to_json_string()?;
        let parent = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent).map_err(|error| ConfigSaveError::Io {
            operation: "create config directory",
            path: parent.to_path_buf(),
            message: error.to_string(),
        })?;
        let (temp_path, mut file) = create_temp_file(parent, path)?;
        let write_result = file
            .write_all(contents.as_bytes())
            .and_then(|_| file.sync_all());
        drop(file);
        if let Err(error) = write_result {
            let _ = fs::remove_file(&temp_path);
            return Err(ConfigSaveError::Io {
                operation: "write temporary config file",
                path: temp_path,
                message: error.to_string(),
            });
        }
        if let Err(error) = fs::rename(&temp_path, path) {
            let _ = fs::remove_file(&temp_path);
            return Err(ConfigSaveError::Io {
                operation: "replace config file",
                path: path.to_path_buf(),
                message: error.to_string(),
            });
        }
        Ok(())
    }

    pub fn resolved_workspace_parent(&self) -> Result<Option<PathBuf>, WorkspaceParentError> {
        match self.workspace_parent.as_deref() {
            None | Some("") => Ok(None),
            Some(value) => {
                let path = Path::new(value);
                validate_workspace_parent(path)?;
                Ok(Some(path.to_path_buf()))
            }
        }
    }
}

fn create_temp_file(
    parent: &Path,
    config_path: &Path,
) -> Result<(PathBuf, fs::File), ConfigSaveError> {
    let base_name = config_path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("config.json");
    for _ in 0..16 {
        let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".{base_name}.tmp-{}-{counter}", std::process::id()));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => return Ok((candidate, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(ConfigSaveError::Io {
                    operation: "create temporary config file",
                    path: candidate,
                    message: error.to_string(),
                });
            }
        }
    }
    Err(ConfigSaveError::Io {
        operation: "create temporary config file",
        path: parent.to_path_buf(),
        message: "could not find an unused temporary file name".to_string(),
    })
}

pub fn validate_workspace_parent(path: &Path) -> Result<(), WorkspaceParentError> {
    if !path.is_absolute() {
        return Err(WorkspaceParentError::NotAbsolute(path.to_path_buf()));
    }
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(WorkspaceParentError::Missing(path.to_path_buf()));
        }
        Err(error) => {
            return Err(WorkspaceParentError::Io {
                path: path.to_path_buf(),
                message: error.to_string(),
            });
        }
    };
    if !metadata.is_dir() {
        return Err(WorkspaceParentError::NotDirectory(path.to_path_buf()));
    }
    if metadata.permissions().readonly() {
        return Err(WorkspaceParentError::NotWritable(path.to_path_buf()));
    }
    if !directory_accepts_probe(path) {
        return Err(WorkspaceParentError::NotWritable(path.to_path_buf()));
    }
    Ok(())
}

fn directory_accepts_probe(path: &Path) -> bool {
    for _ in 0..16 {
        let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let probe = path.join(format!(
            ".desktop-scratchpad-write-probe-{}-{counter}",
            std::process::id()
        ));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&probe)
        {
            Ok(file) => {
                drop(file);
                let _ = fs::remove_file(&probe);
                return true;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(_) => return false,
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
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
    fn config_path_uses_xdg_config_home_and_home_fallback() {
        let xdg = OsStr::new("/tmp/xdg-root");
        let home = OsStr::new("/home/tester");
        assert_eq!(
            config_path_with(Some(xdg), Some(home)),
            PathBuf::from("/tmp/xdg-root/desktop-scratchpad/config.json")
        );
        assert_eq!(
            config_path_with(Some(OsStr::new("")), Some(home)),
            PathBuf::from("/home/tester/.config/desktop-scratchpad/config.json")
        );
        assert_eq!(
            config_path_with(None, Some(home)),
            PathBuf::from("/home/tester/.config/desktop-scratchpad/config.json")
        );
    }

    #[test]
    fn drag_action_parses_and_formats_exact_values() {
        assert_eq!(DragAction::parse("copy"), Some(DragAction::Copy));
        assert_eq!(DragAction::parse("move"), Some(DragAction::Move));
        assert_eq!(DragAction::parse("delete"), None);
        assert_eq!(DragAction::parse("Copy"), None);
        assert_eq!(DragAction::Copy.as_str(), "copy");
        assert_eq!(DragAction::Move.as_str(), "move");
        assert_eq!(DragAction::Move.to_string(), "move");
        assert_eq!(DragAction::default(), DragAction::Copy);
    }

    #[test]
    fn load_from_str_reads_schema_and_ignores_unknown_keys() {
        let loaded = load_from_str(
            r#"{"drag_in":"move","drag_out":"move","prompt_on_close":false,"downloads_link":false,"workspace_parent":"/tmp/scratch","extra":"ignored"}"#,
        );
        assert!(loaded.warnings.is_empty());
        assert_eq!(
            loaded.config,
            Config {
                drag_in: DragAction::Move,
                drag_out: DragAction::Move,
                prompt_on_close: false,
                downloads_link: false,
                workspace_parent: Some("/tmp/scratch".to_string()),
            }
        );
        let defaults = load_from_str("{}");
        assert_eq!(defaults.config, Config::default());
        assert!(defaults.warnings.is_empty());
        let null_parent = load_from_str(
            r#"{"workspace_parent":null,"drag_in":"copy","drag_out":"copy","prompt_on_close":true}"#,
        );
        assert_eq!(null_parent.config, Config::default());
        assert!(null_parent.warnings.is_empty());
        let empty_parent = load_from_str(r#"{"workspace_parent":""}"#);
        assert_eq!(empty_parent.config.workspace_parent, Some(String::new()));
        assert!(empty_parent.warnings.is_empty());
    }

    #[test]
    fn invalid_field_values_warn_and_fall_back_per_key() {
        let loaded = load_from_str(
            r#"{"drag_in":3,"drag_out":"delete","prompt_on_close":"yes","downloads_link":7,"workspace_parent":42,"unknown":true}"#,
        );
        assert_eq!(loaded.config, Config::default());
        assert_eq!(loaded.warnings.len(), 5);
        let messages: Vec<String> = loaded.warnings.iter().map(ToString::to_string).collect();
        assert!(messages.iter().any(|message| message.contains("drag_in")));
        assert!(messages.iter().any(|message| message.contains("drag_out")));
        assert!(messages
            .iter()
            .any(|message| message.contains("prompt_on_close")));
        assert!(messages
            .iter()
            .any(|message| message.contains("downloads_link")));
        assert!(messages
            .iter()
            .any(|message| message.contains("workspace_parent")));

        let partial = load_from_str(r#"{"drag_in":"move","prompt_on_close":1,"drag_out":"copy"}"#);
        assert_eq!(partial.config.drag_in, DragAction::Move);
        assert_eq!(partial.config.drag_out, DragAction::Copy);
        assert!(partial.config.prompt_on_close);
        assert_eq!(partial.warnings.len(), 1);
        assert!(matches!(
            partial.warnings.as_slice(),
            [ConfigWarning::InvalidField {
                field: "prompt_on_close",
                ..
            }]
        ));
    }

    #[test]
    fn invalid_json_and_non_object_use_defaults_with_warning() {
        let invalid = load_from_str("{not json");
        assert_eq!(invalid.config, Config::default());
        assert!(matches!(
            invalid.warnings.as_slice(),
            [ConfigWarning::InvalidJson { .. }]
        ));

        let array = load_from_str("[]");
        assert_eq!(array.config, Config::default());
        assert_eq!(array.warnings, vec![ConfigWarning::NotAnObject]);

        let string = load_from_str("\"text\"");
        assert_eq!(string.config, Config::default());
        assert_eq!(string.warnings, vec![ConfigWarning::NotAnObject]);
    }

    #[test]
    fn load_from_path_handles_missing_and_leaves_invalid_file_untouched() {
        let fixture = TempFixture::new("config-load");
        let missing = fixture.path().join("missing.json");
        let loaded = load_from_path(&missing);
        assert_eq!(loaded.config, Config::default());
        assert!(loaded.warnings.is_empty());
        assert!(!missing.exists());

        let path = fixture.path().join("config.json");
        let raw = "{broken";
        fs::write(&path, raw).unwrap();
        let invalid = load_from_path(&path);
        assert_eq!(invalid.config, Config::default());
        assert_eq!(invalid.warnings.len(), 1);
        assert_eq!(fs::read_to_string(&path).unwrap(), raw);
    }

    #[test]
    fn save_to_path_creates_directories_writes_all_keys_and_roundtrips() {
        let fixture = TempFixture::new("config-save");
        let directory = fixture.path().join("nested").join("desktop-scratchpad");
        let path = directory.join("config.json");
        let config = Config {
            drag_in: DragAction::Move,
            drag_out: DragAction::Copy,
            prompt_on_close: false,
            downloads_link: false,
            workspace_parent: Some("/tmp/workspace-parent".to_string()),
        };
        config.save_to_path(&path).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        let value: Value = serde_json::from_str(&text).unwrap();
        let object = value.as_object().unwrap();
        assert_eq!(object.len(), 5);
        assert_eq!(object.get("drag_in").and_then(Value::as_str), Some("move"));
        assert_eq!(object.get("drag_out").and_then(Value::as_str), Some("copy"));
        assert_eq!(
            object.get("prompt_on_close").and_then(Value::as_bool),
            Some(false)
        );
        assert_eq!(
            object.get("downloads_link").and_then(Value::as_bool),
            Some(false)
        );
        assert_eq!(
            object.get("workspace_parent").and_then(Value::as_str),
            Some("/tmp/workspace-parent")
        );
        assert!(text.contains('\n'));
        let loaded = load_from_path(&path);
        assert_eq!(loaded.config, config);
        assert!(loaded.warnings.is_empty());
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 1);

        let replaced = Config {
            drag_in: DragAction::Copy,
            drag_out: DragAction::Move,
            prompt_on_close: true,
            downloads_link: true,
            workspace_parent: None,
        };
        replaced.save_to_path(&path).unwrap();
        let reloaded = load_from_path(&path);
        assert_eq!(reloaded.config, replaced);
        assert!(reloaded.warnings.is_empty());
        let replaced_value: Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert!(replaced_value.get("workspace_parent").unwrap().is_null());
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 1);

        let blocker = fixture.path().join("blocker");
        fs::write(&blocker, b"not a directory").unwrap();
        let failed = Config::default().save_to_path(&blocker.join("config.json"));
        assert!(matches!(failed, Err(ConfigSaveError::Io { .. })));
    }

    #[test]
    fn workspace_parent_validation_and_resolution() {
        let fixture = TempFixture::new("workspace-parent");
        let valid = fixture.path().join("parent");
        fs::create_dir_all(&valid).unwrap();
        assert_eq!(validate_workspace_parent(&valid), Ok(()));

        let relative = Path::new("relative/parent");
        assert_eq!(
            validate_workspace_parent(relative),
            Err(WorkspaceParentError::NotAbsolute(relative.to_path_buf()))
        );

        let missing = fixture.path().join("missing");
        assert_eq!(
            validate_workspace_parent(&missing),
            Err(WorkspaceParentError::Missing(missing.clone()))
        );

        let plain_file = fixture.path().join("file");
        fs::write(&plain_file, b"content").unwrap();
        assert_eq!(
            validate_workspace_parent(&plain_file),
            Err(WorkspaceParentError::NotDirectory(plain_file.clone()))
        );

        let readonly = fixture.path().join("readonly");
        fs::create_dir_all(&readonly).unwrap();
        fs::set_permissions(&readonly, fs::Permissions::from_mode(0o555)).unwrap();
        assert_eq!(
            validate_workspace_parent(&readonly),
            Err(WorkspaceParentError::NotWritable(readonly.clone()))
        );
        fs::set_permissions(&readonly, fs::Permissions::from_mode(0o755)).unwrap();

        assert_eq!(Config::default().resolved_workspace_parent(), Ok(None));
        let empty = Config {
            workspace_parent: Some(String::new()),
            ..Config::default()
        };
        assert_eq!(empty.resolved_workspace_parent(), Ok(None));
        let configured = Config {
            workspace_parent: Some(valid.display().to_string()),
            ..Config::default()
        };
        assert_eq!(
            configured.resolved_workspace_parent(),
            Ok(Some(valid.clone()))
        );
        let invalid = Config {
            workspace_parent: Some("relative".to_string()),
            ..Config::default()
        };
        assert!(matches!(
            invalid.resolved_workspace_parent(),
            Err(WorkspaceParentError::NotAbsolute(_))
        ));
    }
}
