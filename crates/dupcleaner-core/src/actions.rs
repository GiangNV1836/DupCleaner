use crate::rules::KeepRule;
use crate::scan::{DuplicateGroup, ScannedFile};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs::{self, File, Metadata};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum CleanupAction {
    #[default]
    Recycle,
    Quarantine,
    Permanent,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanRequest {
    pub delete_file_ids: Vec<String>,
    #[serde(default)]
    pub mode: PlanMode,
    #[serde(default)]
    pub rule: Option<PlanRule>,
    #[serde(default)]
    pub folder: Option<FolderRequest>,
    #[serde(default)]
    pub action: CleanupAction,
    #[serde(default)]
    pub allow_permanent_delete: bool,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PlanMode {
    #[default]
    Manual,
    Rule,
    Folder,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum FolderDirection {
    DeleteInTarget,
    KeepInTarget,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FolderRequest {
    pub target: PathBuf,
    pub direction: FolderDirection,
    #[serde(default)]
    pub delete_all_in_target: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanRule {
    pub keep: KeepRule,
    #[serde(default)]
    pub preferred_dirs: Vec<PathBuf>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanItem {
    pub file_id: String,
    pub group_id: String,
    pub path: String,
    pub size: u64,
    pub modified_ms: Option<u128>,
    pub file_identity: Option<String>,
    pub hash: String,
    pub keep_file_id: String,
    pub keep_path: String,
    pub keep_size: u64,
    pub keep_modified_ms: Option<u128>,
    pub keep_file_identity: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanupPlan {
    pub plan_id: String,
    pub action: CleanupAction,
    pub items: Vec<PlanItem>,
    pub total_files: usize,
    pub reclaimable_bytes: u64,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionFailure {
    pub path: String,
    pub code: String,
    pub message: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionResult {
    pub executed: usize,
    pub failed: Vec<ActionFailure>,
    pub reclaimed_bytes: u64,
}

pub trait FileOperator {
    fn recycle(&self, path: &Path) -> io::Result<()>;
    fn quarantine(&self, path: &Path, plan_id: &str, file_id: &str) -> io::Result<()>;
    fn permanent_delete(&self, path: &Path) -> io::Result<()>;
}

pub struct SystemFileOperator;

impl FileOperator for SystemFileOperator {
    fn recycle(&self, path: &Path) -> io::Result<()> {
        trash::delete(path).map_err(|error| io::Error::other(error.to_string()))
    }

    fn quarantine(&self, path: &Path, plan_id: &str, file_id: &str) -> io::Result<()> {
        let volume_root = path.ancestors().last().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "file has no volume root")
        })?;
        let quarantine_root = volume_root.join(".DupCleaner-quarantine");
        fs::create_dir_all(&quarantine_root)?;
        let plan_directory = quarantine_root.join(plan_id);
        fs::create_dir(&plan_directory)?;
        let file_name = path.file_name().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "file path has no file name")
        })?;
        fs::rename(
            path,
            plan_directory.join(format!("{file_id}-{}", file_name.to_string_lossy())),
        )
    }

    fn permanent_delete(&self, path: &Path) -> io::Result<()> {
        fs::remove_file(path)
    }
}

pub fn build_plan(
    groups: &[DuplicateGroup],
    request: &PlanRequest,
    protected_dirs: &[PathBuf],
) -> io::Result<CleanupPlan> {
    if request.mode != PlanMode::Folder && request.delete_file_ids.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "cleanup plan must contain at least one file",
        ));
    }
    if request.action == CleanupAction::Permanent && !request.allow_permanent_delete {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "permanent deletion is disabled in settings",
        ));
    }

    if request.mode == PlanMode::Folder {
        let folder = request.folder.as_ref().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "folder cleanup mode requires folder settings",
            )
        })?;
        let mut items = Vec::new();
        let mut reclaimable_bytes = 0u64;
        for group in groups {
            if !group.verified {
                continue;
            }
            let in_target = group
                .files
                .iter()
                .filter(|file| {
                    Path::new(&file.path).starts_with(&folder.target)
                        && !crate::scan::is_system_path(Path::new(&file.path))
                })
                .collect::<Vec<_>>();
            let outside = group
                .files
                .iter()
                .filter(|file| {
                    !Path::new(&file.path).starts_with(&folder.target)
                        && !crate::scan::is_system_path(Path::new(&file.path))
                })
                .collect::<Vec<_>>();

            let (deletes, keeper) = match folder.direction {
                FolderDirection::DeleteInTarget => {
                    if outside.is_empty() {
                        if folder.delete_all_in_target {
                            let protected_keeper = in_target
                                .iter()
                                .copied()
                                .find(|file| is_protected(&file.path, protected_dirs))
                                .or_else(|| in_target.first().copied());
                            let Some(keeper) = protected_keeper else {
                                continue;
                            };
                            let deletes = in_target
                                .iter()
                                .copied()
                                .filter(|file| {
                                    file.id != keeper.id
                                        && !is_protected(&file.path, protected_dirs)
                                })
                                .collect::<Vec<_>>();
                            (deletes, keeper)
                        } else {
                            continue;
                        }
                    } else {
                        let keeper = outside
                            .iter()
                            .copied()
                            .find(|file| is_protected(&file.path, protected_dirs))
                            .or_else(|| outside.first().copied())
                            .ok_or_else(|| violation("SR01_LAST_COPY"))?;
                        let deletes = in_target
                            .iter()
                            .copied()
                            .filter(|file| !is_protected(&file.path, protected_dirs))
                            .collect::<Vec<_>>();
                        (deletes, keeper)
                    }
                }
                FolderDirection::KeepInTarget => {
                    if in_target.is_empty() {
                        continue;
                    }
                    let keeper = in_target
                        .iter()
                        .copied()
                        .find(|file| is_protected(&file.path, protected_dirs))
                        .or_else(|| in_target.first().copied())
                        .ok_or_else(|| violation("SR01_LAST_COPY"))?;
                    let deletes = outside
                        .iter()
                        .copied()
                        .filter(|file| !is_protected(&file.path, protected_dirs))
                        .collect::<Vec<_>>();
                    (deletes, keeper)
                }
            };

            for file in deletes {
                reclaimable_bytes = reclaimable_bytes.saturating_add(file.size);
                items.push(plan_item(group, file, keeper));
            }
        }
        if items.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "folder cleanup plan contains no eligible files",
            ));
        }
        items.sort_by(|left, right| left.path.cmp(&right.path));
        return Ok(CleanupPlan {
            plan_id: new_plan_id(
                &items
                    .iter()
                    .map(|item| item.file_id.clone())
                    .collect::<Vec<_>>(),
            ),
            action: request.action,
            total_files: items.len(),
            reclaimable_bytes,
            items,
            warnings: Vec::new(),
        });
    }

    let selected = request
        .delete_file_ids
        .iter()
        .cloned()
        .collect::<HashSet<_>>();
    if selected.len() != request.delete_file_ids.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "cleanup plan contains duplicate file IDs",
        ));
    }

    let mut matched_ids = HashSet::new();
    let mut items = Vec::new();
    let mut reclaimable_bytes = 0u64;
    for group in groups {
        if !group.verified {
            if group.files.iter().any(|file| selected.contains(&file.id)) {
                return Err(violation("SR05_NOT_VERIFIED"));
            }
            continue;
        }
        let group_selected = group
            .files
            .iter()
            .filter(|file| selected.contains(&file.id))
            .collect::<Vec<_>>();
        if group_selected.is_empty() {
            continue;
        }
        matched_ids.extend(group_selected.iter().map(|file| file.id.clone()));

        let remaining = group
            .files
            .iter()
            .filter(|file| !selected.contains(&file.id))
            .collect::<Vec<_>>();
        let keeper = remaining
            .iter()
            .copied()
            .find(|file| is_protected(&file.path, protected_dirs))
            .or_else(|| remaining.first().copied())
            .ok_or_else(|| violation("SR01_LAST_COPY"))?;

        for file in group_selected {
            if is_protected(&file.path, protected_dirs) {
                return Err(violation("SR08_PROTECTED"));
            }
            if crate::scan::is_system_path(Path::new(&file.path)) {
                return Err(violation("SR06_SYSTEM_PATH"));
            }
            if file.id == keeper.id {
                return Err(violation("SR01_LAST_COPY"));
            }
            reclaimable_bytes = reclaimable_bytes.saturating_add(file.size);
            items.push(plan_item(group, file, keeper));
        }
    }
    if matched_ids.len() != selected.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "cleanup plan includes a file outside the verified scan results",
        ));
    }
    if items.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "cleanup plan contains no eligible files",
        ));
    }
    items.sort_by(|left, right| left.path.cmp(&right.path));

    Ok(CleanupPlan {
        plan_id: new_plan_id(&request.delete_file_ids),
        action: request.action,
        total_files: items.len(),
        reclaimable_bytes,
        items,
        warnings: Vec::new(),
    })
}

pub fn validate_execution_authorization(
    plan: &CleanupPlan,
    allow_permanent_delete: bool,
    permanent_delete_confirmed: bool,
) -> io::Result<()> {
    if plan.action == CleanupAction::Permanent {
        if !allow_permanent_delete {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "permanent deletion is disabled in settings",
            ));
        }
        if !permanent_delete_confirmed {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "permanent deletion requires explicit confirmation",
            ));
        }
    }
    Ok(())
}

pub fn execute_plan<F>(
    plan: &CleanupPlan,
    operator: &impl FileOperator,
    allow_permanent_delete: bool,
    permanent_delete_confirmed: bool,
    mut record_result: F,
) -> io::Result<ExecutionResult>
where
    F: FnMut(&PlanItem, Result<(), &str>) -> io::Result<()>,
{
    validate_execution_authorization(plan, allow_permanent_delete, permanent_delete_confirmed)?;
    if plan.items.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "cleanup plan must contain at least one file",
        ));
    }

    let mut executed = 0;
    let mut reclaimed_bytes = 0u64;
    let mut failed = Vec::new();
    for item in &plan.items {
        let result = validate_item(item).and_then(|()| match plan.action {
            CleanupAction::Recycle => operator.recycle(Path::new(&item.path)),
            CleanupAction::Quarantine => {
                operator.quarantine(Path::new(&item.path), &plan.plan_id, &item.file_id)
            }
            CleanupAction::Permanent => operator.permanent_delete(Path::new(&item.path)),
        });
        match result {
            Ok(()) => {
                record_result(item, Ok(()))?;
                executed += 1;
                reclaimed_bytes = reclaimed_bytes.saturating_add(item.size);
            }
            Err(error) => {
                let failure = action_failure(item, error);
                record_result(item, Err(&failure.message))?;
                failed.push(failure);
            }
        }
    }
    Ok(ExecutionResult {
        executed,
        failed,
        reclaimed_bytes,
    })
}

fn validate_item(item: &PlanItem) -> io::Result<()> {
    let path = Path::new(&item.path);
    if crate::scan::is_system_path(path) {
        return Err(violation("SR06_SYSTEM_PATH"));
    }
    if item.file_identity.is_some() && item.file_identity == item.keep_file_identity {
        return Err(violation("SR07_HARD_LINK"));
    }
    let source_metadata = check_metadata(
        path,
        item.size,
        item.modified_ms,
        item.file_identity.as_deref(),
    )?;
    let keeper_path = Path::new(&item.keep_path);
    if crate::scan::is_system_path(keeper_path) {
        return Err(violation("SR06_SYSTEM_PATH"));
    }
    let keeper_metadata = check_metadata(
        keeper_path,
        item.keep_size,
        item.keep_modified_ms,
        item.keep_file_identity.as_deref(),
    )
    .map_err(|_| violation("SR01_LAST_COPY"))?;

    let mut source = File::open(path)?;
    let mut keeper = File::open(keeper_path).map_err(|_| violation("SR01_LAST_COPY"))?;
    let opened_source_metadata = source.metadata()?;
    let opened_keeper_metadata = keeper.metadata().map_err(|_| violation("SR01_LAST_COPY"))?;
    validate_open_file(
        &source,
        &opened_source_metadata,
        item.size,
        item.modified_ms,
        item.file_identity.as_deref(),
    )?;
    validate_open_file(
        &keeper,
        &opened_keeper_metadata,
        item.keep_size,
        item.keep_modified_ms,
        item.keep_file_identity.as_deref(),
    )
    .map_err(|_| violation("SR01_LAST_COPY"))?;

    let mut hasher = blake3::Hasher::new();
    let mut source_buffer = [0; 64 * 1024];
    let mut keeper_buffer = [0; 64 * 1024];
    loop {
        let source_length = source.read(&mut source_buffer)?;
        let keeper_length = keeper
            .read(&mut keeper_buffer)
            .map_err(|_| violation("SR01_LAST_COPY"))?;
        if source_length != keeper_length
            || source_buffer[..source_length] != keeper_buffer[..keeper_length]
        {
            return Err(violation("SR04_STALE_FILE"));
        }
        if source_length == 0 {
            break;
        }
        hasher.update(&source_buffer[..source_length]);
    }
    if hasher.finalize().to_hex().as_str() != item.hash {
        return Err(violation("SR04_STALE_FILE"));
    }
    validate_open_file(
        &source,
        &source.metadata()?,
        item.size,
        item.modified_ms,
        item.file_identity.as_deref(),
    )?;
    validate_open_file(
        &keeper,
        &keeper.metadata().map_err(|_| violation("SR01_LAST_COPY"))?,
        item.keep_size,
        item.keep_modified_ms,
        item.keep_file_identity.as_deref(),
    )
    .map_err(|_| violation("SR01_LAST_COPY"))?;
    if source_metadata.len() != item.size || keeper_metadata.len() != item.keep_size {
        return Err(violation("SR04_STALE_FILE"));
    }
    Ok(())
}

fn check_metadata(
    path: &Path,
    size: u64,
    modified_ms: Option<u128>,
    file_identity: Option<&str>,
) -> io::Result<Metadata> {
    for ancestor in path.ancestors() {
        let metadata = fs::symlink_metadata(ancestor).map_err(classify_io_error)?;
        if crate::scan::is_reparse_metadata(&metadata) {
            return Err(violation("SR04_STALE_FILE"));
        }
    }
    let metadata = fs::symlink_metadata(path).map_err(classify_io_error)?;
    if crate::scan::is_reparse_metadata(&metadata) || !metadata.is_file() {
        return Err(violation("SR04_STALE_FILE"));
    }
    validate_metadata(
        &metadata,
        size,
        modified_ms,
        crate::scan::file_id_for_path(path).map(|(volume, index)| format!("{volume}:{index}")),
        file_identity,
    )?;
    Ok(metadata)
}

fn validate_open_file(
    file: &File,
    metadata: &Metadata,
    size: u64,
    modified_ms: Option<u128>,
    file_identity: Option<&str>,
) -> io::Result<()> {
    validate_metadata(
        metadata,
        size,
        modified_ms,
        crate::scan::file_id_from_file(file).map(|(volume, index)| format!("{volume}:{index}")),
        file_identity,
    )
}

fn validate_metadata(
    metadata: &Metadata,
    size: u64,
    modified_ms: Option<u128>,
    actual_file_identity: Option<String>,
    file_identity: Option<&str>,
) -> io::Result<()> {
    let actual_modified_ms = metadata
        .modified()
        .ok()
        .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis());
    if metadata.len() != size
        || actual_modified_ms != modified_ms
        || actual_file_identity.as_deref() != file_identity
    {
        return Err(violation("SR04_STALE_FILE"));
    }
    Ok(())
}

fn action_failure(item: &PlanItem, error: io::Error) -> ActionFailure {
    let (code, message) = if is_locked_error(&error) || error.kind() == io::ErrorKind::WouldBlock {
        ("LOCKED", error.to_string())
    } else if error.kind() == io::ErrorKind::NotFound {
        ("NOT_FOUND", error.to_string())
    } else if error.kind() == io::ErrorKind::PermissionDenied {
        let code = match error.to_string().as_str() {
            "SR01_LAST_COPY" => "SR01_LAST_COPY",
            "SR04_STALE_FILE" => "SR04_STALE_FILE",
            "SR06_SYSTEM_PATH" => "SR06_SYSTEM_PATH",
            "SR07_HARD_LINK" => "SR07_HARD_LINK",
            "SR08_PROTECTED" => "SR08_PROTECTED",
            "SR05_NOT_VERIFIED" => "SR05_NOT_VERIFIED",
            _ => "ACCESS_DENIED",
        };
        (code, error.to_string())
    } else {
        ("ACTION_FAILED", error.to_string())
    };
    ActionFailure {
        path: item.path.clone(),
        code: code.to_owned(),
        message,
    }
}

#[cfg(windows)]
fn is_locked_error(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(32 | 33))
}

#[cfg(not(windows))]
fn is_locked_error(_error: &io::Error) -> bool {
    false
}

fn classify_io_error(error: io::Error) -> io::Error {
    if error.kind() == io::ErrorKind::PermissionDenied || error.kind() == io::ErrorKind::NotFound {
        error
    } else {
        io::Error::other(error.to_string())
    }
}

fn plan_item(group: &DuplicateGroup, file: &ScannedFile, keeper: &ScannedFile) -> PlanItem {
    PlanItem {
        file_id: file.id.clone(),
        group_id: group.id.clone(),
        path: file.path.clone(),
        size: file.size,
        modified_ms: file.modified_ms,
        file_identity: file.file_id.clone(),
        hash: group.hash.clone(),
        keep_file_id: keeper.id.clone(),
        keep_path: keeper.path.clone(),
        keep_size: keeper.size,
        keep_modified_ms: keeper.modified_ms,
        keep_file_identity: keeper.file_id.clone(),
    }
}

fn violation(code: &str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, code)
}

pub(crate) fn is_protected(path: &str, protected_dirs: &[PathBuf]) -> bool {
    let path = Path::new(path)
        .canonicalize()
        .unwrap_or_else(|_| PathBuf::from(path));
    protected_dirs.iter().any(|directory| {
        let directory = directory
            .canonicalize()
            .unwrap_or_else(|_| directory.clone());
        path_is_within(&path, &directory)
    })
}

fn path_is_within(path: &Path, directory: &Path) -> bool {
    let path = comparable_path(path);
    let directory = comparable_path(directory);
    path == directory
        || path
            .strip_prefix(&directory)
            .is_ok_and(|relative| !relative.as_os_str().is_empty())
}

fn comparable_path(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        PathBuf::from(path.to_string_lossy().to_lowercase())
    }
    #[cfg(not(windows))]
    {
        path.to_path_buf()
    }
}

fn new_plan_id(file_ids: &[String]) -> String {
    let time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let mut hasher = blake3::Hasher::new();
    hasher.update(&time.to_le_bytes());
    for file_id in file_ids {
        hasher.update(file_id.as_bytes());
        hasher.update(&[0]);
    }
    hasher.finalize().to_hex().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::{scan, FileKind, ScanOptions};
    use std::sync::Mutex;

    #[derive(Default)]
    struct RecordingOperator {
        calls: Mutex<Vec<&'static str>>,
    }

    impl FileOperator for RecordingOperator {
        fn recycle(&self, _path: &Path) -> io::Result<()> {
            self.calls.lock().unwrap().push("recycle");
            Ok(())
        }

        fn quarantine(&self, _path: &Path, _plan_id: &str, _file_id: &str) -> io::Result<()> {
            self.calls.lock().unwrap().push("quarantine");
            Ok(())
        }

        fn permanent_delete(&self, _path: &Path) -> io::Result<()> {
            self.calls.lock().unwrap().push("permanent");
            Ok(())
        }
    }

    fn group(paths: &[&str]) -> DuplicateGroup {
        DuplicateGroup {
            id: "group-1".to_owned(),
            hash: "same-hash".to_owned(),
            size: 12,
            file_count: paths.len(),
            reclaimable_bytes: 12 * (paths.len().saturating_sub(1) as u64),
            verified: true,
            kind: FileKind::Other,
            files: paths
                .iter()
                .enumerate()
                .map(|(index, path)| ScannedFile {
                    id: format!("file-{index}"),
                    path: (*path).to_owned(),
                    size: 12,
                    modified_ms: Some(index as u128),
                    file_id: None,
                    signature: None,
                    extension_mismatch: false,
                })
                .collect(),
        }
    }

    fn request(ids: &[&str]) -> PlanRequest {
        PlanRequest {
            delete_file_ids: ids.iter().map(|id| (*id).to_owned()).collect(),
            mode: PlanMode::Manual,
            rule: None,
            folder: None,
            action: CleanupAction::Recycle,
            allow_permanent_delete: false,
        }
    }

    #[test]
    fn plan_keeps_at_least_one_file_and_calculates_reclaimable_size() {
        let group = group(&["/data/a.bin", "/data/b.bin", "/data/c.bin"]);
        let plan = build_plan(&[group], &request(&["file-0", "file-1"]), &[]).unwrap();
        assert_eq!(plan.total_files, 2);
        assert_eq!(plan.reclaimable_bytes, 24);
        assert!(plan.items.iter().all(|item| item.keep_file_id == "file-2"));
    }

    #[test]
    fn folder_plan_deletes_target_only_and_never_protected_copies() {
        let group = group(&["/target/a.bin", "/target/b.bin", "/keep/c.bin"]);
        let mut request = request(&[]);
        request.mode = PlanMode::Folder;
        request.folder = Some(FolderRequest {
            target: PathBuf::from("/target"),
            direction: FolderDirection::DeleteInTarget,
            delete_all_in_target: false,
        });
        let plan = build_plan(
            std::slice::from_ref(&group),
            &request,
            &[PathBuf::from("/keep/c.bin")],
        )
        .unwrap();
        assert_eq!(plan.total_files, 2);
        assert!(plan
            .items
            .iter()
            .all(|item| item.path.starts_with("/target")));
        assert!(plan
            .items
            .iter()
            .all(|item| item.keep_path == "/keep/c.bin"));
    }

    #[test]
    fn refuses_last_copy_and_protected_files() {
        let group = group(&["/data/a.bin", "/data/b.bin"]);
        assert_eq!(
            build_plan(
                std::slice::from_ref(&group),
                &request(&["file-0", "file-1"]),
                &[],
            )
            .unwrap_err()
            .to_string(),
            "SR01_LAST_COPY"
        );
        assert_eq!(
            build_plan(&[group], &request(&["file-0"]), &[PathBuf::from("/data")],)
                .unwrap_err()
                .to_string(),
            "SR08_PROTECTED"
        );
    }

    #[test]
    fn rejects_unverified_and_unauthorized_permanent_plans() {
        let mut unverified_group = group(&["/data/a.bin", "/data/b.bin"]);
        unverified_group.verified = false;
        assert_eq!(
            build_plan(&[unverified_group], &request(&["file-0"]), &[])
                .unwrap_err()
                .to_string(),
            "SR05_NOT_VERIFIED"
        );

        let mut permanent = request(&["file-0"]);
        permanent.action = CleanupAction::Permanent;
        assert_eq!(
            build_plan(&[group(&["/data/a.bin", "/data/b.bin"])], &permanent, &[])
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
    }

    #[test]
    fn execution_reverifies_exact_bytes_and_records_outcomes() {
        let directory = tempfile::tempdir().unwrap();
        let first = directory.path().join("first.bin");
        let second = directory.path().join("second.bin");
        fs::write(&first, b"identical-content").unwrap();
        fs::write(&second, b"identical-content").unwrap();
        let scan = scan(
            &ScanOptions {
                roots: vec![directory.path().to_path_buf()],
                ..ScanOptions::default()
            },
            |_| {},
        );
        let selected_id = scan.groups[0].files[0].id.clone();
        let plan = build_plan(&scan.groups, &request(&[&selected_id]), &[]).unwrap();
        let operator = RecordingOperator::default();
        let mut outcomes = Vec::new();
        let result = execute_plan(&plan, &operator, false, false, |_, result| {
            outcomes.push(result.map(|()| "succeeded").unwrap_or("failed").to_owned());
            Ok(())
        })
        .unwrap();
        assert_eq!(result.executed, 1);
        assert!(result.failed.is_empty());
        assert_eq!(result.reclaimed_bytes, b"identical-content".len() as u64);
        assert_eq!(*operator.calls.lock().unwrap(), ["recycle"]);
        assert_eq!(outcomes, ["succeeded"]);

        let selected_path = plan.items[0].path.clone();
        fs::write(selected_path, b"different-content").unwrap();
        let stale = execute_plan(&plan, &operator, false, false, |_, result| {
            outcomes.push(result.err().unwrap_or("unexpected-success").to_owned());
            Ok(())
        })
        .unwrap();
        assert_eq!(stale.executed, 0);
        assert_eq!(stale.failed[0].code, "SR04_STALE_FILE");
        assert_eq!(*operator.calls.lock().unwrap(), ["recycle"]);
        assert_eq!(outcomes[1], "SR04_STALE_FILE");
    }

    #[test]
    fn permanent_deletion_requires_setting_and_second_confirmation() {
        let plan = CleanupPlan {
            plan_id: "test-plan".to_owned(),
            action: CleanupAction::Permanent,
            items: vec![],
            total_files: 0,
            reclaimable_bytes: 0,
            warnings: Vec::new(),
        };
        assert_eq!(
            validate_execution_authorization(&plan, false, true)
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(
            validate_execution_authorization(&plan, true, false)
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
        assert!(validate_execution_authorization(&plan, true, true).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn refuses_to_operate_through_a_replaced_parent_symlink() {
        use std::os::unix::fs::symlink;

        let directory = tempfile::tempdir().unwrap();
        let original = directory.path().join("original");
        let moved = directory.path().join("moved");
        fs::create_dir(&original).unwrap();
        fs::write(original.join("first.bin"), b"identical-content").unwrap();
        fs::write(original.join("second.bin"), b"identical-content").unwrap();
        let scan = scan(
            &ScanOptions {
                roots: vec![original.clone()],
                ..ScanOptions::default()
            },
            |_| {},
        );
        let selected_id = scan.groups[0].files[0].id.clone();
        let plan = build_plan(&scan.groups, &request(&[selected_id.as_str()]), &[]).unwrap();
        fs::rename(&original, &moved).unwrap();
        symlink(&moved, &original).unwrap();

        let operator = RecordingOperator::default();
        let result = execute_plan(&plan, &operator, false, false, |_, _| Ok(())).unwrap();
        assert_eq!(result.failed[0].code, "SR04_STALE_FILE");
        assert!(operator.calls.lock().unwrap().is_empty());
    }
}
