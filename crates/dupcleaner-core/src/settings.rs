use crate::actions::CleanupAction;
use crate::scan::{FileKind, ScanMode, ScanOptions};
use serde::{Deserialize, Serialize};
use std::error::Error;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

pub type SettingsResult<T> = Result<T, Box<dyn Error + Send + Sync>>;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AppSettings {
    pub language: String,
    pub theme: String,
    pub recent_roots: Vec<String>,
    pub scan: ScanPreferences,
    pub cleanup: CleanupPreferences,
    pub external_tools: Vec<ExternalTool>,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            language: "vi".to_owned(),
            theme: "auto".to_owned(),
            recent_roots: Vec::new(),
            scan: ScanPreferences::default(),
            cleanup: CleanupPreferences::default(),
            external_tools: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalTool {
    pub name: String,
    pub executable: PathBuf,
    pub arguments: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CleanupPreferences {
    pub default_action: CleanupAction,
    pub allow_permanent_delete: bool,
    pub protected_dirs: Vec<PathBuf>,
}

impl Default for CleanupPreferences {
    fn default() -> Self {
        Self {
            default_action: CleanupAction::Recycle,
            allow_permanent_delete: false,
            protected_dirs: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ScanPreferences {
    pub mode: ScanMode,
    pub min_size: u64,
    pub max_size: Option<u64>,
    pub include_hidden: bool,
    pub max_depth: Option<usize>,
    pub exclude_dirs: Vec<PathBuf>,
    pub exclude_globs: Vec<String>,
    pub modified_from: Option<u128>,
    pub modified_to: Option<u128>,
    pub kinds: Vec<FileKind>,
    pub custom_extensions: Vec<String>,
}

impl Default for ScanPreferences {
    fn default() -> Self {
        Self {
            mode: ScanMode::default(),
            min_size: 1,
            max_size: None,
            include_hidden: false,
            max_depth: None,
            exclude_dirs: Vec::new(),
            exclude_globs: Vec::new(),
            modified_from: None,
            modified_to: None,
            kinds: Vec::new(),
            custom_extensions: Vec::new(),
        }
    }
}

impl From<&ScanOptions> for ScanPreferences {
    fn from(options: &ScanOptions) -> Self {
        Self {
            mode: options.mode,
            min_size: options.min_size,
            max_size: options.max_size,
            include_hidden: options.include_hidden,
            max_depth: options.max_depth,
            exclude_dirs: options.exclude_dirs.clone(),
            exclude_globs: options.exclude_globs.clone(),
            modified_from: options.modified_from,
            modified_to: options.modified_to,
            kinds: options.kinds.clone(),
            custom_extensions: options.custom_extensions.clone(),
        }
    }
}

pub struct SettingsStore {
    path: PathBuf,
    settings: AppSettings,
}

impl SettingsStore {
    pub fn open(path: impl AsRef<Path>) -> SettingsResult<Self> {
        let path = path.as_ref().to_path_buf();
        let settings = match fs::read(&path) {
            Ok(contents) => serde_json::from_slice(&contents)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => AppSettings::default(),
            Err(error) => return Err(error.into()),
        };
        validate(&settings)?;
        Ok(Self { path, settings })
    }

    pub fn get(&self) -> &AppSettings {
        &self.settings
    }

    pub fn save(&mut self, settings: AppSettings) -> SettingsResult<()> {
        validate(&settings)?;
        let parent = self
            .path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent)?;
        let temporary_path = self.path.with_extension("json.tmp");
        let contents = serde_json::to_vec_pretty(&settings)?;
        let mut file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&temporary_path)?;
        file.write_all(&contents)?;
        file.sync_all()?;
        replace_file(&temporary_path, &self.path)?;
        self.settings = settings;
        Ok(())
    }
}

#[cfg(not(windows))]
fn replace_file(temporary_path: &Path, path: &Path) -> io::Result<()> {
    fs::rename(temporary_path, path)
}

#[cfg(windows)]
fn replace_file(temporary_path: &Path, path: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };

    let temporary_path = temporary_path
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect::<Vec<_>>();
    let path = path
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect::<Vec<_>>();
    unsafe {
        MoveFileExW(
            windows::core::PCWSTR(temporary_path.as_ptr()),
            windows::core::PCWSTR(path.as_ptr()),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    }
    .map_err(io::Error::other)
}

fn validate(settings: &AppSettings) -> io::Result<()> {
    if !matches!(settings.language.as_str(), "vi" | "en") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "language must be vi or en",
        ));
    }
    if !matches!(settings.theme.as_str(), "auto" | "light" | "dark") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "theme must be auto, light, or dark",
        ));
    }
    if settings.cleanup.default_action == CleanupAction::Permanent
        && !settings.cleanup.allow_permanent_delete
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "permanent cleanup cannot be the default while permanent deletion is disabled",
        ));
    }
    if settings.external_tools.len() > 32 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "at most 32 external tools can be configured",
        ));
    }
    let mut tool_names = std::collections::HashSet::new();
    for tool in &settings.external_tools {
        let name = tool.name.trim().to_lowercase();
        if name.is_empty()
            || !tool.executable.is_absolute()
            || !tool
                .arguments
                .iter()
                .any(|argument| argument.contains("{path}"))
            || tool.arguments.iter().any(|argument| argument.len() > 4096)
            || !tool_names.insert(name)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "external tools need a unique name, an absolute executable path, and {path} in their argument list",
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_defaults_and_persists_portable_settings() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("data").join("config.json");
        let mut store = SettingsStore::open(&path).unwrap();
        assert_eq!(store.get().language, "vi");
        assert_eq!(store.get().scan.min_size, 1);

        let mut settings = store.get().clone();
        settings.language = "en".to_owned();
        settings.theme = "dark".to_owned();
        settings.recent_roots.push("C:\\Data".to_owned());
        settings.cleanup.default_action = CleanupAction::Quarantine;
        settings
            .cleanup
            .protected_dirs
            .push(PathBuf::from("C:\\Protected"));
        store.save(settings).unwrap();

        let mut settings = store.get().clone();
        settings.theme = "light".to_owned();
        store.save(settings).unwrap();

        let reopened = SettingsStore::open(path).unwrap();
        assert_eq!(reopened.get().language, "en");
        assert_eq!(reopened.get().theme, "light");
        assert_eq!(reopened.get().recent_roots, ["C:\\Data"]);
        assert_eq!(
            reopened.get().cleanup.default_action,
            CleanupAction::Quarantine
        );
        assert_eq!(
            reopened.get().cleanup.protected_dirs,
            [PathBuf::from("C:\\Protected")]
        );
    }

    #[test]
    fn rejects_invalid_interface_settings() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.json");
        let mut store = SettingsStore::open(&path).unwrap();
        let mut settings = store.get().clone();
        settings.theme = "system".to_owned();
        assert!(store.save(settings).is_err());
        assert!(!path.exists());
    }

    #[test]
    fn validates_external_tools_without_interpreting_shell_commands() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = SettingsStore::open(directory.path().join("config.json")).unwrap();
        let mut settings = store.get().clone();
        settings.external_tools = vec![ExternalTool {
            name: "Viewer".to_owned(),
            executable: PathBuf::from("/tools/viewer"),
            arguments: vec!["--open".to_owned()],
        }];
        assert!(store.save(settings.clone()).is_err());

        settings.external_tools[0]
            .arguments
            .push("{path}".to_owned());
        store.save(settings).unwrap();
        let reopened = SettingsStore::open(directory.path().join("config.json")).unwrap();
        assert_eq!(reopened.get().external_tools.len(), 1);
        assert_eq!(
            reopened.get().external_tools[0].arguments,
            ["--open", "{path}"]
        );
    }

    #[test]
    fn refuses_permanent_cleanup_as_default_when_disabled() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.json");
        let mut store = SettingsStore::open(&path).unwrap();
        let mut settings = store.get().clone();
        settings.cleanup.default_action = CleanupAction::Permanent;
        assert!(store.save(settings).is_err());
        assert!(!path.exists());
    }
}
