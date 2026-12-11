use dupcleaner_core::{
    build_rename_plan, execute_plan as execute_cleanup_plan, execute_rename_plan, export_groups,
    scan_with_cache, validate_execution_authorization, ActionLogPage, AppSettings, CachedFileHash,
    CleanupPlan, ExportFormat, FilePage, FolderNode, GroupPage, GroupQuery, PlanRequest,
    RenameExecution, RenamePlan, RenameRequest, ScanCacheKey, ScanControl, ScanHashCache,
    ScanOptions, ScanPreferences, ScanSummary, SettingsStore, Store, SystemFileOperator,
    SystemRenameOperator,
};
use serde::Serialize;
use std::fs::OpenOptions;
use std::io;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{Emitter, Manager, State};

static NEXT_SCAN_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Default)]
struct ScanManager {
    active: Arc<Mutex<Option<ActiveScan>>>,
}

#[cfg(windows)]
fn path_may_lack_recycle_bin(path: &Path) -> bool {
    use std::iter;
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::GetDriveTypeW;

    let root = path.components().take(2).collect::<std::path::PathBuf>();
    let wide_root = root.as_os_str().encode_wide().chain(iter::once(0)).collect::<Vec<_>>();
    matches!(unsafe { GetDriveTypeW(PCWSTR(wide_root.as_ptr())) }, 2 | 4)
}

#[cfg(not(windows))]
fn path_may_lack_recycle_bin(_path: &Path) -> bool {
    false
}

#[derive(Clone)]
struct ActiveScan {
    id: String,
    control: ScanControl,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ScanEvent<T> {
    scan_id: String,
    payload: T,
}

#[derive(Clone)]
struct DataStore(Arc<Mutex<Store>>);

impl ScanHashCache for DataStore {
    fn load_hashes(&self, keys: &[ScanCacheKey]) -> io::Result<Vec<CachedFileHash>> {
        self.0
            .lock()
            .map_err(|_| io::Error::other("scan database lock was poisoned"))?
            .get_cached_hashes(keys)
            .map_err(|error| io::Error::other(error.to_string()))
    }
}

#[derive(Clone)]
struct ConfigStore(Arc<Mutex<SettingsStore>>);

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ScanCompletion {
    summary: Option<ScanSummary>,
    storage_error: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DriveInfo {
    path: String,
    kind: &'static str,
    total_bytes: Option<u64>,
    available_bytes: Option<u64>,
    scan_allowed: bool,
    error: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ExportFileInfo {
    path: String,
    records: usize,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct PreviewFileInfo {
    kind: &'static str,
    size: u64,
    text: Option<String>,
}

#[tauri::command]
fn preview_file(path: String) -> Result<PreviewFileInfo, String> {
    let path = Path::new(&path);
    let metadata = std::fs::metadata(path).map_err(|error| error.to_string())?;
    if !metadata.is_file() {
        return Err("preview target is not a regular file".to_owned());
    }
    let size = metadata.len();
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let image = matches!(
        extension.as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp"
    );
    if image {
        return Ok(PreviewFileInfo {
            kind: "image",
            size,
            text: None,
        });
    }
    let text_extension = matches!(
        extension.as_str(),
        "txt"
            | "md"
            | "csv"
            | "json"
            | "xml"
            | "log"
            | "html"
            | "css"
            | "js"
            | "rs"
            | "toml"
            | "ini"
            | "cfg"
    );
    if !text_extension {
        return Err("file type does not support preview".to_owned());
    }
    if size > 512 * 1024 {
        return Err("text preview is limited to 512 KiB".to_owned());
    }
    let bytes = std::fs::read(path).map_err(|error| error.to_string())?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    Ok(PreviewFileInfo {
        kind: "text",
        size,
        text: Some(text),
    })
}

#[tauri::command]
fn open_file(path: String) -> Result<(), String> {
    tauri_plugin_opener::open_path(Path::new(&path), None::<&str>)
        .map_err(|error| error.to_string())
}

#[tauri::command]
fn reveal_file(path: String) -> Result<(), String> {
    let path = Path::new(&path);
    let parent = path
        .parent()
        .ok_or_else(|| "file has no parent".to_owned())?;
    #[cfg(windows)]
    {
        std::process::Command::new("explorer.exe")
            .arg("/select,")
            .arg(path)
            .spawn()
            .map_err(|error| error.to_string())?;
        return Ok(());
    }
    #[cfg(not(windows))]
    {
        tauri_plugin_opener::open_path(parent, None::<&str>).map_err(|error| error.to_string())
    }
}

#[tauri::command]
fn rename_preview(
    requests: Vec<RenameRequest>,
    data_store: State<'_, DataStore>,
) -> Result<RenamePlan, String> {
    let plan = build_rename_plan(&requests).map_err(|error| error.to_string())?;
    data_store
        .0
        .lock()
        .map_err(|_| "scan database lock was poisoned".to_owned())?
        .save_rename_plan(&plan)
        .map_err(|error| error.to_string())?;
    Ok(plan)
}

#[tauri::command]
async fn rename_apply(
    plan: RenamePlan,
    data_store: State<'_, DataStore>,
) -> Result<RenameExecution, String> {
    let data_store = data_store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let mut store = data_store
            .0
            .lock()
            .map_err(|_| "scan database lock was poisoned".to_owned())?;
        store
            .start_rename_execution(&plan)
            .map_err(|error| error.to_string())?;
        let result = execute_rename_plan(&plan, &SystemRenameOperator, |item, outcome| {
            store
                .record_action_result(&plan.plan_id, &item.file_id, outcome)
                .map_err(|error| io::Error::other(error.to_string()))
        })
        .map_err(|error| error.to_string())?;
        store
            .finish_execution(&plan.plan_id)
            .map_err(|error| error.to_string())?;
        Ok(result)
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
fn run_external_tool(
    tool_name: String,
    paths: Vec<String>,
    config_store: State<'_, ConfigStore>,
) -> Result<usize, String> {
    if paths.is_empty() || paths.len() > 64 {
        return Err("select between 1 and 64 files for the external tool".to_owned());
    }
    let tool = config_store
        .0
        .lock()
        .map_err(|_| "settings lock was poisoned".to_owned())?
        .get()
        .external_tools
        .iter()
        .find(|tool| tool.name == tool_name)
        .cloned()
        .ok_or_else(|| "external tool is not configured".to_owned())?;
    let executable_metadata =
        std::fs::symlink_metadata(&tool.executable).map_err(|error| error.to_string())?;
    if !tool.executable.is_absolute()
        || !executable_metadata.is_file()
        || is_reparse_metadata(&executable_metadata)
    {
        return Err("configured external tool must be a regular executable file".to_owned());
    }
    for ancestor in tool.executable.ancestors().skip(1) {
        let metadata = std::fs::symlink_metadata(ancestor).map_err(|error| error.to_string())?;
        if is_reparse_metadata(&metadata) {
            return Err("configured external tool cannot traverse reparse points".to_owned());
        }
    }

    for path in &paths {
        let path = Path::new(path);
        if !path.is_absolute() {
            return Err("external tool paths must be absolute".to_owned());
        }
        for ancestor in path.ancestors() {
            let metadata =
                std::fs::symlink_metadata(ancestor).map_err(|error| error.to_string())?;
            if is_reparse_metadata(&metadata) {
                return Err("external tool paths cannot traverse reparse points".to_owned());
            }
        }
        let metadata = std::fs::symlink_metadata(path).map_err(|error| error.to_string())?;
        if !metadata.is_file() || is_reparse_metadata(&metadata) {
            return Err("external tool input must be a regular, non-reparse file".to_owned());
        }
    }

    for path in &paths {
        let mut command = Command::new(&tool.executable);
        let path = Path::new(path).to_string_lossy();
        let arguments = external_tool_arguments(&tool.arguments, &path);
        command
            .args(arguments)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| format!("could not start {}: {error}", tool.name))?;
    }
    Ok(paths.len())
}

fn external_tool_arguments(arguments: &[String], path: &str) -> Vec<String> {
    arguments
        .iter()
        .map(|argument| argument.replace("{path}", path))
        .collect()
}

fn is_reparse_metadata(metadata: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    }

    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

#[cfg(test)]
mod tests {
    use super::external_tool_arguments;

    #[test]
    fn external_paths_remain_single_arguments_without_shell_interpretation() {
        let arguments = vec!["--open={path}".to_owned(), "--literal".to_owned()];
        assert_eq!(
            external_tool_arguments(&arguments, r"C:\Files\a b; & c.txt"),
            [r"--open=C:\Files\a b; & c.txt", "--literal"]
        );
    }
}

#[tauri::command]
fn get_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[tauri::command]
fn start_scan(
    options: ScanOptions,
    app: tauri::AppHandle,
    manager: State<'_, ScanManager>,
    data_store: State<'_, DataStore>,
    config_store: State<'_, ConfigStore>,
) -> Result<String, String> {
    let manager = manager.inner().clone();
    let data_store = data_store.inner().clone();
    remember_scan_preferences(&config_store, &options)?;
    let id = format!("scan-{}", NEXT_SCAN_ID.fetch_add(1, Ordering::Relaxed));
    let control = ScanControl::default();
    {
        let mut active = manager
            .active
            .lock()
            .map_err(|_| "scan state lock was poisoned".to_owned())?;
        if active.is_some() {
            return Err("a scan is already running".to_owned());
        }
        *active = Some(ActiveScan {
            id: id.clone(),
            control: control.clone(),
        });
    }

    let worker_manager = manager.clone();
    let worker_id = id.clone();
    let spawn_result = std::thread::Builder::new()
        .name("dupcleaner-scan".to_owned())
        .spawn(move || {
            let result = scan_with_cache(&options, &control, Some(&data_store), |progress| {
                if let Err(error) = app.emit(
                    "scan-progress",
                    ScanEvent {
                        scan_id: worker_id.clone(),
                        payload: progress,
                    },
                ) {
                    eprintln!("Could not emit scan progress: {error}");
                }
            });
            let completion = match data_store.0.lock() {
                Ok(mut store) => match store.save_scan(&result) {
                    Ok(()) => ScanCompletion {
                        summary: Some(ScanSummary::from(&result)),
                        storage_error: None,
                    },
                    Err(error) => ScanCompletion {
                        summary: None,
                        storage_error: Some(error.to_string()),
                    },
                },
                Err(_) => ScanCompletion {
                    summary: None,
                    storage_error: Some("scan database lock was poisoned".to_owned()),
                },
            };
            if let Err(error) = clear_scan(&worker_manager, &worker_id) {
                eprintln!("Could not clear scan state: {error}");
            }
            if let Err(error) = app.emit(
                "scan-finished",
                ScanEvent {
                    scan_id: worker_id.clone(),
                    payload: completion,
                },
            ) {
                eprintln!("Could not emit scan completion: {error}");
            }
        });

    if let Err(error) = spawn_result {
        clear_scan(&manager, &id)?;
        return Err(format!("could not start scan worker: {error}"));
    }
    Ok(id)
}

#[tauri::command]
fn get_summary(data_store: State<'_, DataStore>) -> Result<Option<ScanSummary>, String> {
    data_store
        .0
        .lock()
        .map_err(|_| "scan database lock was poisoned".to_owned())?
        .get_summary()
        .map_err(|error| error.to_string())
}

#[tauri::command]
fn get_groups(query: GroupQuery, data_store: State<'_, DataStore>) -> Result<GroupPage, String> {
    data_store
        .0
        .lock()
        .map_err(|_| "scan database lock was poisoned".to_owned())?
        .get_groups(&query)
        .map_err(|error| error.to_string())
}

#[tauri::command]
fn get_group_files(
    group_id: String,
    page: usize,
    page_size: usize,
    data_store: State<'_, DataStore>,
) -> Result<FilePage, String> {
    data_store
        .0
        .lock()
        .map_err(|_| "scan database lock was poisoned".to_owned())?
        .get_group_files(&group_id, page, page_size)
        .map_err(|error| error.to_string())
}

#[tauri::command]
fn get_children(path: String, data_store: State<'_, DataStore>) -> Result<Vec<FolderNode>, String> {
    data_store
        .0
        .lock()
        .map_err(|_| "scan database lock was poisoned".to_owned())?
        .get_children(&path)
        .map_err(|error| error.to_string())
}

#[tauri::command]
async fn build_plan(
    request: PlanRequest,
    data_store: State<'_, DataStore>,
    config_store: State<'_, ConfigStore>,
) -> Result<CleanupPlan, String> {
    let data_store = data_store.inner().clone();
    let config_store = config_store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let cleanup = config_store
            .0
            .lock()
            .map_err(|_| "settings lock was poisoned".to_owned())?
            .get()
            .cleanup
            .clone();
        let mut request = request;
        request.allow_permanent_delete = cleanup.allow_permanent_delete;
        let mut store = data_store
            .0
            .lock()
            .map_err(|_| "scan database lock was poisoned".to_owned())?;
        let mut plan = store
            .create_plan(
                &request,
                &cleanup.protected_dirs,
                cleanup.allow_permanent_delete,
            )
            .map_err(|error| error.to_string())?;
        if plan.action == dupcleaner_core::CleanupAction::Recycle
            && plan
                .items
                .iter()
                .any(|item| path_may_lack_recycle_bin(Path::new(&item.path)))
        {
            plan.warnings
                .push("RECYCLE_BIN_MAY_NOT_BE_AVAILABLE".to_owned());
            store
                .update_draft_plan(&plan)
                .map_err(|error| error.to_string())?;
        }
        Ok(plan)
    })
    .await
    .map_err(|error| format!("cleanup plan worker failed: {error}"))?
}

#[tauri::command]
async fn execute_plan(
    plan_id: String,
    permanent_delete_confirmed: bool,
    data_store: State<'_, DataStore>,
    config_store: State<'_, ConfigStore>,
) -> Result<dupcleaner_core::ExecutionResult, String> {
    let data_store = data_store.inner().clone();
    let config_store = config_store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let cleanup = config_store
            .0
            .lock()
            .map_err(|_| "settings lock was poisoned".to_owned())?
            .get()
            .cleanup
            .clone();
        let draft = data_store
            .0
            .lock()
            .map_err(|_| "scan database lock was poisoned".to_owned())?
            .get_plan(&plan_id)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "cleanup plan does not exist or is no longer available".to_owned())?;
        validate_execution_authorization(
            &draft,
            cleanup.allow_permanent_delete,
            permanent_delete_confirmed,
        )
        .map_err(|error| error.to_string())?;
        let plan = data_store
            .0
            .lock()
            .map_err(|_| "scan database lock was poisoned".to_owned())?
            .begin_execution(&plan_id)
            .map_err(|error| error.to_string())?;
        let execution = execute_cleanup_plan(
            &plan,
            &SystemFileOperator,
            cleanup.allow_permanent_delete,
            permanent_delete_confirmed,
            |item, result| {
                data_store
                    .0
                    .lock()
                    .map_err(|_| io::Error::other("scan database lock was poisoned"))?
                    .record_action_result(&plan.plan_id, &item.file_id, result)
                    .map_err(|error| io::Error::other(error.to_string()))
            },
        )
        .map_err(|error| error.to_string())?;
        data_store
            .0
            .lock()
            .map_err(|_| "scan database lock was poisoned".to_owned())?
            .finish_execution(&plan_id)
            .map_err(|error| error.to_string())?;
        Ok(execution)
    })
    .await
    .map_err(|error| format!("cleanup execution worker failed: {error}"))?
}

#[tauri::command]
fn get_action_log(
    page: usize,
    page_size: usize,
    data_store: State<'_, DataStore>,
) -> Result<ActionLogPage, String> {
    data_store
        .0
        .lock()
        .map_err(|_| "scan database lock was poisoned".to_owned())?
        .get_action_log(page, page_size)
        .map_err(|error| error.to_string())
}

#[tauri::command]
async fn export_list(
    format: ExportFormat,
    data_store: State<'_, DataStore>,
) -> Result<ExportFileInfo, String> {
    let data_store = data_store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let executable = std::env::current_exe()
            .map_err(|error| format!("could not locate DupCleaner executable: {error}"))?;
        let data_dir = executable
            .parent()
            .ok_or_else(|| "DupCleaner executable has no parent directory".to_owned())?
            .join("data");
        let export_dir = data_dir.join("exports");
        std::fs::create_dir_all(&export_dir)
            .map_err(|error| format!("could not create export directory: {error}"))?;
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|error| error.to_string())?
            .as_nanos();
        let extension = match format {
            ExportFormat::Csv => "csv",
            ExportFormat::Json => "json",
        };
        let path = export_dir.join(format!("duplicate-groups-{timestamp}.{extension}"));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|error| format!("could not create export file: {error}"))?;
        let store = data_store
            .0
            .lock()
            .map_err(|_| "scan database lock was poisoned".to_owned())?;
        let records = export_groups(&store, format, &mut file)
            .map_err(|error| format!("could not export duplicate groups: {error}"))?;
        file.sync_all()
            .map_err(|error| format!("could not sync export file: {error}"))?;
        Ok(ExportFileInfo {
            path: path.to_string_lossy().into_owned(),
            records,
        })
    })
    .await
    .map_err(|error| format!("export worker failed: {error}"))?
}

#[tauri::command]
fn get_settings(config_store: State<'_, ConfigStore>) -> Result<AppSettings, String> {
    config_store
        .0
        .lock()
        .map_err(|_| "settings lock was poisoned".to_owned())
        .map(|store| store.get().clone())
}

#[tauri::command]
fn save_settings(
    settings: AppSettings,
    config_store: State<'_, ConfigStore>,
) -> Result<(), String> {
    config_store
        .0
        .lock()
        .map_err(|_| "settings lock was poisoned".to_owned())?
        .save(settings)
        .map_err(|error| error.to_string())
}

fn remember_scan_preferences(
    config_store: &ConfigStore,
    options: &ScanOptions,
) -> Result<(), String> {
    let mut store = config_store
        .0
        .lock()
        .map_err(|_| "settings lock was poisoned".to_owned())?;
    let mut settings = store.get().clone();
    settings.scan = ScanPreferences::from(options);
    for root in options.roots.iter().rev() {
        let root = root.to_string_lossy().into_owned();
        settings
            .recent_roots
            .retain(|existing| !existing.eq_ignore_ascii_case(&root));
        settings.recent_roots.insert(0, root);
    }
    settings.recent_roots.truncate(10);
    store
        .save(settings)
        .map_err(|error| format!("could not save scan settings: {error}"))
}

#[tauri::command]
async fn list_drives() -> Result<Vec<DriveInfo>, String> {
    tauri::async_runtime::spawn_blocking(list_drives_impl)
        .await
        .map_err(|error| format!("could not list drives: {error}"))?
}

#[cfg(windows)]
fn list_drives_impl() -> Result<Vec<DriveInfo>, String> {
    use std::iter;
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{
        GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives,
    };

    let mask = unsafe { GetLogicalDrives() };
    if mask == 0 {
        return Err(windows::core::Error::from_win32().to_string());
    }
    let system_drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".to_owned());
    let mut drives = Vec::new();
    for index in 0..26 {
        if mask & (1 << index) == 0 {
            continue;
        }
        let path = format!("{}:\\", char::from(b'A' + index as u8));
        let wide_path = path.encode_utf16().chain(iter::once(0)).collect::<Vec<_>>();
        let drive_type = unsafe { GetDriveTypeW(PCWSTR(wide_path.as_ptr())) };
        if drive_type == 1 {
            continue;
        }
        let kind = match drive_type {
            2 => "removable",
            3 => "fixed",
            4 => "network",
            5 => "optical",
            6 => "ramdisk",
            _ => "unknown",
        };
        let mut available_bytes = 0;
        let mut total_bytes = 0;
        let capacity = unsafe {
            GetDiskFreeSpaceExW(
                PCWSTR(wide_path.as_ptr()),
                Some(&mut available_bytes),
                Some(&mut total_bytes),
                None,
            )
        };
        let error = capacity.err().map(|error| error.to_string());
        drives.push(DriveInfo {
            path: path.clone(),
            kind,
            total_bytes: error.is_none().then_some(total_bytes),
            available_bytes: error.is_none().then_some(available_bytes),
            scan_allowed: !system_drive.eq_ignore_ascii_case(path.trim_end_matches('\\')),
            error,
        });
    }
    Ok(drives)
}

#[cfg(not(windows))]
fn list_drives_impl() -> Result<Vec<DriveInfo>, String> {
    Ok(Vec::new())
}

fn clear_scan(manager: &ScanManager, id: &str) -> Result<(), String> {
    let mut active = manager
        .active
        .lock()
        .map_err(|_| "scan state lock was poisoned".to_owned())?;
    if active.as_ref().is_some_and(|scan| scan.id == id) {
        *active = None;
    }
    Ok(())
}

fn active_control(manager: &ScanManager) -> Result<ScanControl, String> {
    manager
        .active
        .lock()
        .map_err(|_| "scan state lock was poisoned".to_owned())?
        .as_ref()
        .map(|scan| scan.control.clone())
        .ok_or_else(|| "no scan is running".to_owned())
}

#[tauri::command]
fn pause_scan(manager: State<'_, ScanManager>) -> Result<(), String> {
    active_control(&manager)?.pause();
    Ok(())
}

#[tauri::command]
fn resume_scan(manager: State<'_, ScanManager>) -> Result<(), String> {
    active_control(&manager)?.resume();
    Ok(())
}

#[tauri::command]
fn cancel_scan(manager: State<'_, ScanManager>) -> Result<(), String> {
    active_control(&manager)?.cancel();
    Ok(())
}

pub fn run() {
    let executable = std::env::current_exe().expect("could not locate DupCleaner executable");
    let data_dir = executable
        .parent()
        .expect("DupCleaner executable has no parent directory")
        .join("data");
    let webview_data_dir = data_dir.join("webview");
    std::fs::create_dir_all(&webview_data_dir)
        .expect("could not create the portable data directory beside DupCleaner.exe");
    #[cfg(windows)]
    std::env::set_var("WEBVIEW2_USER_DATA_FOLDER", &webview_data_dir);
    let store = Store::open(data_dir.join("cache.db"))
        .unwrap_or_else(|error| panic!("could not open portable scan database: {error}"));
    let config_store = SettingsStore::open(data_dir.join("config.json"))
        .unwrap_or_else(|error| panic!("could not open portable settings: {error}"));

    tauri::Builder::default()
        .manage(ScanManager::default())
        .manage(DataStore(Arc::new(Mutex::new(store))))
        .manage(ConfigStore(Arc::new(Mutex::new(config_store))))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .invoke_handler(tauri::generate_handler![
            get_version,
            start_scan,
            get_summary,
            get_groups,
            get_group_files,
            get_children,
            build_plan,
            execute_plan,
            rename_preview,
            rename_apply,
            run_external_tool,
            get_action_log,
            export_list,
            get_settings,
            save_settings,
            list_drives,
            pause_scan,
            resume_scan,
            cancel_scan,
            preview_file,
            open_file,
            reveal_file
        ])
        .setup(|app| {
            let window = app
                .get_webview_window("main")
                .expect("main window is configured");
            let handle = app.handle().clone();
            window.on_window_event(move |event| {
                if let tauri::WindowEvent::DragDrop(tauri::DragDropEvent::Drop { paths, .. }) =
                    event
                {
                    let paths = paths
                        .iter()
                        .map(|path| path.to_string_lossy().into_owned())
                        .collect::<Vec<_>>();
                    if let Err(error) = handle.emit("external-drop", paths) {
                        eprintln!("Could not emit dropped paths: {error}");
                    }
                }
            });
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running DupCleaner");
}
