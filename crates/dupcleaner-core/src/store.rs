use crate::actions::{build_plan, is_protected, CleanupPlan, PlanMode, PlanRequest, RenamePlan};
use crate::rules::apply_keep_rule;
use crate::scan::{
    CachedFileHash, DuplicateGroup, FileKind, ScanCacheKey, ScanResult, ScannedFile,
};
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::error::Error;
use std::io;
use std::path::{Path, PathBuf};

pub type StoreResult<T> = Result<T, Box<dyn Error + Send + Sync>>;
type StoredFileRow = (
    String,
    String,
    i64,
    Option<i64>,
    Option<String>,
    Option<String>,
    bool,
);

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanSummary {
    pub files_scanned: u64,
    pub bytes_scanned: u64,
    pub duplicate_groups: usize,
    pub duplicate_files: usize,
    pub reclaimable_bytes: u64,
    pub cancelled: bool,
    pub errors: Vec<String>,
    pub by_kind: Vec<KindStats>,
    pub top_dirs: Vec<DirectoryStats>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KindStats {
    pub kind: FileKind,
    pub duplicate_groups: usize,
    pub duplicate_files: usize,
    pub reclaimable_bytes: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectoryStats {
    pub path: String,
    pub duplicate_files: usize,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FolderNode {
    pub name: String,
    pub path: String,
    pub files: usize,
    pub bytes: u64,
    pub duplicate_files: usize,
    pub duplicate_bytes: u64,
    pub has_children: bool,
}

impl From<&ScanResult> for ScanSummary {
    fn from(result: &ScanResult) -> Self {
        let mut kinds: HashMap<FileKind, KindStats> = HashMap::new();
        let mut directories: HashMap<String, usize> = HashMap::new();
        for group in &result.groups {
            if !group.verified {
                continue;
            }
            let stats = kinds.entry(group.kind).or_insert(KindStats {
                kind: group.kind,
                duplicate_groups: 0,
                duplicate_files: 0,
                reclaimable_bytes: 0,
            });
            stats.duplicate_groups += 1;
            stats.duplicate_files += group.file_count;
            stats.reclaimable_bytes = stats
                .reclaimable_bytes
                .saturating_add(group.reclaimable_bytes);
            for file in &group.files {
                let directory = Path::new(&file.path)
                    .parent()
                    .filter(|path| !path.as_os_str().is_empty())
                    .unwrap_or_else(|| Path::new("."))
                    .to_string_lossy()
                    .into_owned();
                *directories.entry(directory).or_default() += 1;
            }
        }
        let mut by_kind = kinds.into_values().collect::<Vec<_>>();
        by_kind.sort_by_key(|stats| stats.kind.as_str());
        let mut top_dirs = directories
            .into_iter()
            .map(|(path, duplicate_files)| DirectoryStats {
                path,
                duplicate_files,
            })
            .collect::<Vec<_>>();
        top_dirs.sort_by(|left, right| {
            right
                .duplicate_files
                .cmp(&left.duplicate_files)
                .then_with(|| left.path.cmp(&right.path))
        });
        top_dirs.truncate(10);
        Self {
            files_scanned: result.files_scanned,
            bytes_scanned: result.bytes_scanned,
            duplicate_groups: result.duplicate_groups,
            duplicate_files: result.duplicate_files,
            reclaimable_bytes: result.reclaimable_bytes,
            cancelled: result.cancelled,
            errors: result.errors.clone(),
            by_kind,
            top_dirs,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum GroupSort {
    #[default]
    ReclaimableDesc,
    CountDesc,
    SizeDesc,
    Name,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupQuery {
    #[serde(default)]
    pub page: usize,
    #[serde(default = "default_page_size")]
    pub page_size: usize,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub dir: Option<String>,
    #[serde(default)]
    pub min_size: Option<u64>,
    #[serde(default)]
    pub max_size: Option<u64>,
    #[serde(default)]
    pub kind: Option<FileKind>,
    #[serde(default)]
    pub sort: GroupSort,
}

fn default_page_size() -> usize {
    50
}

impl Default for GroupQuery {
    fn default() -> Self {
        Self {
            page: 0,
            page_size: default_page_size(),
            text: None,
            dir: None,
            min_size: None,
            max_size: None,
            kind: None,
            sort: GroupSort::default(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupPage {
    pub total: usize,
    pub page: usize,
    pub page_size: usize,
    pub groups: Vec<DuplicateGroup>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FilePage {
    pub total: usize,
    pub page: usize,
    pub page_size: usize,
    pub files: Vec<ScannedFile>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionLogEntry {
    pub id: u64,
    pub plan_id: String,
    pub file_id: String,
    pub path: String,
    pub hash: String,
    pub action: String,
    pub status: String,
    pub error: Option<String>,
    pub created_at_ms: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionLogPage {
    pub total: usize,
    pub page: usize,
    pub page_size: usize,
    pub entries: Vec<ActionLogEntry>,
}

pub struct Store {
    connection: Connection,
}

impl Store {
    pub fn open(path: impl AsRef<Path>) -> StoreResult<Self> {
        let path = path.as_ref();
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            std::fs::create_dir_all(parent)?;
        }
        let connection = Connection::open(path)?;
        connection.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = FULL;
             PRAGMA foreign_keys = ON;
             CREATE TABLE IF NOT EXISTS scans (
                 id INTEGER PRIMARY KEY CHECK (id = 1),
                 files_scanned INTEGER NOT NULL,
                 bytes_scanned INTEGER NOT NULL,
                 duplicate_groups INTEGER NOT NULL,
                 duplicate_files INTEGER NOT NULL,
                 reclaimable_bytes INTEGER NOT NULL,
                 cancelled INTEGER NOT NULL,
                 errors_json TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS duplicate_groups (
                 id TEXT PRIMARY KEY,
                 hash TEXT NOT NULL,
                 size INTEGER NOT NULL,
                 file_count INTEGER NOT NULL,
                 reclaimable_bytes INTEGER NOT NULL,
                 verified INTEGER NOT NULL,
                 kind TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS files (
                 id TEXT PRIMARY KEY,
                 group_id TEXT NOT NULL REFERENCES duplicate_groups(id) ON DELETE CASCADE,
                 path TEXT NOT NULL,
                 size INTEGER NOT NULL,
                 modified_ms INTEGER,
                 file_id TEXT,
                 signature TEXT,
                 extension_mismatch INTEGER NOT NULL DEFAULT 0
             );
             CREATE TABLE IF NOT EXISTS file_hash_cache (
                 path TEXT PRIMARY KEY,
                 size INTEGER NOT NULL,
                 modified_ns INTEGER,
                 file_id TEXT,
                 full_hash TEXT NOT NULL,
                 verified_group TEXT
             );
             CREATE TABLE IF NOT EXISTS dashboard_stats (
                 id INTEGER PRIMARY KEY CHECK (id = 1),
                 by_kind_json TEXT NOT NULL,
                 top_dirs_json TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS plans (
                 id TEXT PRIMARY KEY,
                 created_at_ms INTEGER NOT NULL,
                 action TEXT NOT NULL,
                 plan_json TEXT NOT NULL,
                 status TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS action_log (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 plan_id TEXT NOT NULL,
                 file_id TEXT NOT NULL,
                 path TEXT NOT NULL,
                 hash TEXT NOT NULL,
                 action TEXT NOT NULL,
                 status TEXT NOT NULL,
                 error TEXT,
                 created_at_ms INTEGER NOT NULL,
                 FOREIGN KEY(plan_id) REFERENCES plans(id)
             );
             CREATE INDEX IF NOT EXISTS files_group_id_idx ON files(group_id);
             CREATE INDEX IF NOT EXISTS files_path_idx ON files(path);",
        )?;
        ensure_file_column(&connection, "signature", "TEXT")?;
        ensure_file_column(
            &connection,
            "extension_mismatch",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        Ok(Self { connection })
    }

    pub fn save_scan(&mut self, result: &ScanResult) -> StoreResult<()> {
        let transaction = self.connection.transaction()?;
        write_scan(&transaction, result)?;
        transaction.commit()?;
        Ok(())
    }

    pub fn get_cached_hashes(&self, keys: &[ScanCacheKey]) -> StoreResult<Vec<CachedFileHash>> {
        let mut statement = self.connection.prepare_cached(
            "SELECT full_hash, verified_group FROM file_hash_cache
             WHERE path = ?1 AND size = ?2 AND modified_ns IS ?3 AND file_id IS ?4",
        )?;
        let mut entries = Vec::new();
        for key in keys {
            let modified_ns = key.modified_ns.map(to_i64_u128).transpose()?;
            let cached = statement
                .query_row(
                    params![key.path, to_i64(key.size)?, modified_ns, key.file_id],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
                )
                .optional()?;
            if let Some((full_hash, verified_group)) = cached {
                entries.push(CachedFileHash {
                    key: key.clone(),
                    full_hash,
                    verified_group,
                });
            }
        }
        Ok(entries)
    }

    pub fn get_summary(&self) -> StoreResult<Option<ScanSummary>> {
        let value = self
            .connection
            .query_row(
                "SELECT files_scanned, bytes_scanned, duplicate_groups,
                        duplicate_files, reclaimable_bytes, cancelled, errors_json
                 FROM scans WHERE id = 1",
                [],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, i64>(4)?,
                        row.get::<_, bool>(5)?,
                        row.get::<_, String>(6)?,
                    ))
                },
            )
            .optional()?;
        let mut summary = value
            .map(
                |(files, bytes, groups, duplicates, reclaimable, cancelled, errors)| {
                    Ok::<_, Box<dyn Error + Send + Sync>>(ScanSummary {
                        files_scanned: from_i64(files)?,
                        bytes_scanned: from_i64(bytes)?,
                        duplicate_groups: from_i64_usize(groups)?,
                        duplicate_files: from_i64_usize(duplicates)?,
                        reclaimable_bytes: from_i64(reclaimable)?,
                        cancelled,
                        errors: serde_json::from_str(&errors)?,
                        by_kind: Vec::new(),
                        top_dirs: Vec::new(),
                    })
                },
            )
            .transpose()?;
        if let Some(summary) = &mut summary {
            let stats = self
                .connection
                .query_row(
                    "SELECT by_kind_json, top_dirs_json FROM dashboard_stats WHERE id = 1",
                    [],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                )
                .optional()?;
            if let Some((by_kind, top_dirs)) = stats {
                summary.by_kind = serde_json::from_str(&by_kind)?;
                summary.top_dirs = serde_json::from_str(&top_dirs)?;
            }
        }
        Ok(summary)
    }

    pub fn get_groups(&self, query: &GroupQuery) -> StoreResult<GroupPage> {
        let page_size = query.page_size.clamp(1, 200);
        let offset = query.page.checked_mul(page_size).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "group page offset is too large",
            )
        })?;
        let limit = to_i64(page_size as u64)?;
        let offset = to_i64(offset as u64)?;
        let min_size = query.min_size.map(to_i64).transpose()?;
        let max_size = query.max_size.map(to_i64).transpose()?;
        let text = non_empty(query.text.as_deref());
        let kind = query.kind.map(FileKind::as_str);
        let directory = query
            .dir
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(|value| value.trim_end_matches(['\\', '/']).to_owned());
        let separator = std::path::MAIN_SEPARATOR.to_string();
        let predicate = " WHERE (?1 IS NULL OR g.size >= ?1)
                          AND (?2 IS NULL OR g.size <= ?2)
                          AND (?3 IS NULL OR EXISTS (
                              SELECT 1 FROM files f
                              WHERE f.group_id = g.id
                                AND instr(lower(f.path), lower(?3)) > 0
                          ))
                          AND (?4 IS NULL OR g.kind = ?4)
                          AND (?5 IS NULL OR EXISTS (
                              SELECT 1 FROM files f
                              WHERE f.group_id = g.id
                                AND (lower(f.path) = lower(?5)
                                     OR substr(lower(f.path), 1, length(?5) + 1)
                                        = lower(?5) || ?6)
                          ))";
        let count_sql = format!("SELECT COUNT(*) FROM duplicate_groups g{predicate}");
        let total: i64 = self.connection.query_row(
            &count_sql,
            params![min_size, max_size, text, kind, directory, separator],
            |row| row.get(0),
        )?;
        let order = match query.sort {
            GroupSort::ReclaimableDesc => "g.reclaimable_bytes DESC, g.id ASC",
            GroupSort::CountDesc => "g.file_count DESC, g.reclaimable_bytes DESC, g.id ASC",
            GroupSort::SizeDesc => "g.size DESC, g.id ASC",
            GroupSort::Name => {
                "(SELECT lower(min(path)) FROM files WHERE group_id = g.id) ASC, g.id ASC"
            }
        };
        let groups_sql = format!(
            "SELECT g.id, g.hash, g.size, g.file_count, g.reclaimable_bytes, g.verified, g.kind
             FROM duplicate_groups g{predicate}
             ORDER BY {order} LIMIT ?7 OFFSET ?8"
        );
        let group_rows = {
            let mut statement = self.connection.prepare(&groups_sql)?;
            let rows = statement
                .query_map(
                    params![min_size, max_size, text, kind, directory, separator, limit, offset],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, i64>(2)?,
                            row.get::<_, i64>(3)?,
                            row.get::<_, i64>(4)?,
                            row.get::<_, bool>(5)?,
                            row.get::<_, String>(6)?,
                        ))
                    },
                )?
                .collect::<Result<Vec<_>, _>>()?;
            rows
        };

        let mut groups = Vec::with_capacity(group_rows.len());
        for (id, hash, size, file_count, reclaimable, verified, kind) in group_rows {
            groups.push(DuplicateGroup {
                files: Vec::new(),
                id,
                hash,
                size: from_i64(size)?,
                file_count: from_i64_usize(file_count)?,
                reclaimable_bytes: from_i64(reclaimable)?,
                verified,
                kind: parse_kind(&kind)?,
            });
        }

        Ok(GroupPage {
            total: from_i64_usize(total)?,
            page: query.page,
            page_size,
            groups,
        })
    }

    pub fn get_children(&self, path: &str) -> StoreResult<Vec<FolderNode>> {
        let normalized_parent = path.replace('\\', "/");
        let trimmed_parent = normalized_parent.trim_end_matches('/');
        let parent = if trimmed_parent.is_empty() && normalized_parent.starts_with('/') {
            "/".to_owned()
        } else if trimmed_parent.len() == 2 && trimmed_parent.ends_with(':') {
            format!("{trimmed_parent}/")
        } else {
            trimmed_parent.to_owned()
        };
        let prefix = if parent.is_empty() || parent.ends_with('/') {
            parent.clone()
        } else {
            format!("{parent}/")
        };
        let escaped_prefix = prefix
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_");
        let pattern = format!("{escaped_prefix}%");
        let mut statement = self.connection.prepare(
            "SELECT f.path, f.size
             FROM files f
             JOIN duplicate_groups g ON g.id = f.group_id
             WHERE g.verified = 1 AND lower(replace(f.path, '\\', '/')) LIKE lower(?1) ESCAPE '\\'",
        )?;
        let rows = statement
            .query_map([pattern], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let mut children = BTreeMap::<String, FolderNode>::new();
        for (file_path, size) in rows {
            let normalized_file = file_path.replace('\\', "/");
            let relative = folder_relative_path(&normalized_file, &parent);
            let Some(relative) = relative else {
                continue;
            };
            if !relative.contains('/') {
                continue;
            }
            let mut components = relative.split('/');
            let Some(name) = components.next().filter(|name| !name.is_empty()) else {
                continue;
            };
            let has_children = components.clone().count() > 1;
            let child_path = if parent.is_empty() {
                let root = if normalized_file.starts_with('/') {
                    "/"
                } else {
                    ""
                };
                format!("{root}{name}")
            } else {
                Path::new(&parent).join(name).to_string_lossy().into_owned()
            };
            let node = children
                .entry(child_path.clone())
                .or_insert_with(|| FolderNode {
                    name: name.to_owned(),
                    path: child_path,
                    files: 0,
                    bytes: 0,
                    duplicate_files: 0,
                    duplicate_bytes: 0,
                    has_children: false,
                });
            node.files = node.files.saturating_add(1);
            node.duplicate_files = node.duplicate_files.saturating_add(1);
            let size = from_i64(size)?;
            node.bytes = node.bytes.saturating_add(size);
            node.duplicate_bytes = node.duplicate_bytes.saturating_add(size);
            node.has_children |= has_children;
        }
        let mut children = children.into_values().collect::<Vec<_>>();
        children.sort_by(|left, right| {
            right
                .duplicate_bytes
                .cmp(&left.duplicate_bytes)
                .then_with(|| left.name.cmp(&right.name))
        });
        Ok(children)
    }

    pub fn get_group_files(
        &self,
        group_id: &str,
        page: usize,
        requested_page_size: usize,
    ) -> StoreResult<FilePage> {
        let page_size = requested_page_size.clamp(1, 200);
        let offset = page.checked_mul(page_size).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "file page offset is too large")
        })?;
        let total: i64 = self.connection.query_row(
            "SELECT COUNT(*) FROM files WHERE group_id = ?1",
            [group_id],
            |row| row.get(0),
        )?;
        let mut statement = self.connection.prepare(
            "SELECT id, path, size, modified_ms, file_id, signature, extension_mismatch
             FROM files WHERE group_id = ?1
             ORDER BY path COLLATE NOCASE LIMIT ?2 OFFSET ?3",
        )?;
        let rows = statement
            .query_map(
                params![group_id, to_i64(page_size as u64)?, to_i64(offset as u64)?],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, Option<i64>>(3)?,
                        row.get::<_, Option<String>>(4)?,
                        row.get::<_, Option<String>>(5)?,
                        row.get::<_, bool>(6)?,
                    ))
                },
            )?
            .collect::<Result<Vec<_>, _>>()?;
        let files = rows
            .into_iter()
            .map(
                |(id, path, size, modified_ms, file_id, signature, extension_mismatch)| {
                    Ok(ScannedFile {
                        id,
                        path,
                        size: from_i64(size)?,
                        modified_ms: modified_ms.map(from_i64).transpose()?.map(u128::from),
                        file_id,
                        signature,
                        extension_mismatch,
                    })
                },
            )
            .collect::<StoreResult<Vec<_>>>()?;
        Ok(FilePage {
            total: from_i64_usize(total)?,
            page,
            page_size,
            files,
        })
    }

    pub fn create_plan(
        &mut self,
        request: &PlanRequest,
        protected_dirs: &[PathBuf],
        allow_permanent_delete: bool,
    ) -> StoreResult<CleanupPlan> {
        let mut selected_by_group = BTreeMap::<String, Vec<String>>::new();
        let mut selected_ids = HashSet::new();
        let mut delete_file_ids = request.delete_file_ids.clone();
        if request.mode == PlanMode::Folder {
            let mut group_ids = Vec::new();
            {
                let mut statement = self.connection.prepare("SELECT id FROM duplicate_groups")?;
                let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
                for row in rows {
                    group_ids.push(row?);
                }
            }
            let folder_groups = group_ids
                .iter()
                .map(|group_id| {
                    load_action_group_for_selection(&self.connection, group_id, &[], protected_dirs)
                })
                .collect::<StoreResult<Vec<_>>>()?;
            let mut authorized_request = request.clone();
            authorized_request.allow_permanent_delete = allow_permanent_delete;
            let plan = build_plan(&folder_groups, &authorized_request, protected_dirs)?;
            let plan_json = serde_json::to_string(&plan)?;
            let transaction = self.connection.transaction()?;
            transaction.execute(
                "INSERT INTO plans (id, created_at_ms, action, plan_json, status)
                 VALUES (?1, ?2, ?3, ?4, 'draft')",
                params![
                    plan.plan_id,
                    unix_time_ms()?,
                    action_name(plan.action),
                    plan_json
                ],
            )?;
            transaction.commit()?;
            return Ok(plan);
        }
        if request.mode == PlanMode::Rule {
            let rule = request.rule.as_ref().ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "rule cleanup mode requires keep rule settings",
                )
            })?;
            let mut group_ids = Vec::new();
            {
                let mut statement = self.connection.prepare("SELECT id FROM duplicate_groups")?;
                let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
                for row in rows {
                    group_ids.push(row?);
                }
            }
            let groups = group_ids
                .iter()
                .map(|group_id| {
                    load_action_group_for_selection(&self.connection, group_id, &[], protected_dirs)
                })
                .collect::<StoreResult<Vec<_>>>()?;
            delete_file_ids =
                apply_keep_rule(&groups, rule.keep, &rule.preferred_dirs, protected_dirs);
        }
        for file_id in &delete_file_ids {
            if !selected_ids.insert(file_id) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "cleanup plan contains duplicate file IDs",
                )
                .into());
            }
            let group_id = self
                .connection
                .query_row(
                    "SELECT group_id FROM files WHERE id = ?1",
                    [file_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "cleanup plan includes a file outside the latest scan results",
                    )
                })?;
            selected_by_group
                .entry(group_id)
                .or_default()
                .push(file_id.clone());
        }

        let groups = selected_by_group
            .iter()
            .map(|(group_id, file_ids)| {
                load_action_group_for_selection(
                    &self.connection,
                    group_id,
                    file_ids,
                    protected_dirs,
                )
            })
            .collect::<StoreResult<Vec<_>>>()?;
        let mut authorized_request = request.clone();
        authorized_request.delete_file_ids = delete_file_ids;
        authorized_request.allow_permanent_delete = allow_permanent_delete;
        let plan = build_plan(&groups, &authorized_request, protected_dirs)?;
        let plan_json = serde_json::to_string(&plan)?;
        let transaction = self.connection.transaction()?;
        transaction.execute(
            "INSERT INTO plans (id, created_at_ms, action, plan_json, status)
             VALUES (?1, ?2, ?3, ?4, 'draft')",
            params![
                plan.plan_id,
                unix_time_ms()?,
                action_name(plan.action),
                plan_json
            ],
        )?;
        transaction.commit()?;
        Ok(plan)
    }

    pub fn save_rename_plan(&mut self, plan: &RenamePlan) -> StoreResult<()> {
        let transaction = self.connection.transaction()?;
        transaction.execute(
            "INSERT INTO plans (id, created_at_ms, action, plan_json, status)
             VALUES (?1, ?2, 'rename', ?3, 'draft')",
            params![plan.plan_id, unix_time_ms()?, serde_json::to_string(plan)?],
        )?;
        transaction.commit()?;
        Ok(())
    }

    pub fn update_draft_plan(&self, plan: &CleanupPlan) -> StoreResult<()> {
        let updated = self.connection.execute(
            "UPDATE plans SET plan_json = ?1 WHERE id = ?2 AND status = 'draft'",
            params![serde_json::to_string(plan)?, plan.plan_id],
        )?;
        if updated != 1 {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "draft cleanup plan was not found",
            )
            .into());
        }
        Ok(())
    }

    pub fn start_rename_execution(&mut self, plan: &RenamePlan) -> StoreResult<()> {
        let transaction = self.connection.transaction()?;
        let plan_json = serde_json::to_string(plan)?;
        let updated = transaction.execute(
            "UPDATE plans SET status = 'executing'
             WHERE id = ?1 AND action = 'rename' AND status = 'draft' AND plan_json = ?2",
            params![plan.plan_id, plan_json],
        )?;
        if updated != 1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "rename plan is missing, changed, or already used",
            )
            .into());
        }
        let mut statement = transaction.prepare_cached(
            "INSERT INTO action_log (
                 plan_id, file_id, path, hash, action, status, error, created_at_ms
             ) VALUES (?1, ?2, ?3, '', 'rename', 'pending', NULL, ?4)",
        )?;
        let created_at_ms = unix_time_ms()?;
        for item in &plan.items {
            statement.execute(params![
                plan.plan_id,
                item.file_id,
                item.path,
                created_at_ms
            ])?;
        }
        drop(statement);
        transaction.commit()?;
        Ok(())
    }

    pub fn get_plan(&self, plan_id: &str) -> StoreResult<Option<CleanupPlan>> {
        let plan_json = self
            .connection
            .query_row(
                "SELECT plan_json FROM plans WHERE id = ?1 AND status = 'draft'",
                [plan_id],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        plan_json
            .map(|json| serde_json::from_str(&json).map_err(Into::into))
            .transpose()
    }

    pub fn begin_execution(&mut self, plan_id: &str) -> StoreResult<CleanupPlan> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let executing: i64 = transaction.query_row(
            "SELECT COUNT(*) FROM plans WHERE status = 'executing'",
            [],
            |row| row.get(0),
        )?;
        if executing > 0 {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "another cleanup plan is already executing",
            )
            .into());
        }
        let plan_json = transaction.query_row(
            "SELECT plan_json FROM plans WHERE id = ?1 AND status = 'draft'",
            [plan_id],
            |row| row.get::<_, String>(0),
        )?;
        let plan: CleanupPlan = serde_json::from_str(&plan_json)?;
        transaction.execute(
            "UPDATE plans SET status = 'executing' WHERE id = ?1 AND status = 'draft'",
            [plan_id],
        )?;
        let mut statement = transaction.prepare_cached(
            "INSERT INTO action_log (
                 plan_id, file_id, path, hash, action, status, error, created_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, 'pending', NULL, ?6)",
        )?;
        let created_at_ms = unix_time_ms()?;
        for item in &plan.items {
            statement.execute(params![
                plan.plan_id,
                item.file_id,
                item.path,
                item.hash,
                action_name(plan.action),
                created_at_ms
            ])?;
        }
        drop(statement);
        transaction.commit()?;
        Ok(plan)
    }

    pub fn record_action_result(
        &self,
        plan_id: &str,
        file_id: &str,
        result: Result<(), &str>,
    ) -> StoreResult<()> {
        let (status, error) = match result {
            Ok(()) => ("succeeded", None),
            Err(error) => ("failed", Some(error)),
        };
        let updated = self.connection.execute(
            "UPDATE action_log SET status = ?1, error = ?2
             WHERE plan_id = ?3 AND file_id = ?4 AND status = 'pending'",
            params![status, error, plan_id, file_id],
        )?;
        if updated != 1 {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "pending action log entry was not found",
            )
            .into());
        }
        Ok(())
    }

    pub fn finish_execution(&self, plan_id: &str) -> StoreResult<()> {
        let pending: i64 = self.connection.query_row(
            "SELECT COUNT(*) FROM action_log WHERE plan_id = ?1 AND status = 'pending'",
            [plan_id],
            |row| row.get(0),
        )?;
        let failed: i64 = self.connection.query_row(
            "SELECT COUNT(*) FROM action_log WHERE plan_id = ?1 AND status = 'failed'",
            [plan_id],
            |row| row.get(0),
        )?;
        if pending > 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "cannot finish plan while action log entries are pending",
            )
            .into());
        }
        let status = if failed == 0 { "executed" } else { "partial" };
        let updated = self.connection.execute(
            "UPDATE plans SET status = ?1 WHERE id = ?2 AND status = 'executing'",
            params![status, plan_id],
        )?;
        if updated != 1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cleanup plan is not executing",
            )
            .into());
        }
        Ok(())
    }

    pub fn get_action_log(
        &self,
        page: usize,
        requested_page_size: usize,
    ) -> StoreResult<ActionLogPage> {
        let page_size = requested_page_size.clamp(1, 200);
        let offset = page.checked_mul(page_size).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "action log page offset is too large",
            )
        })?;
        let total: i64 =
            self.connection
                .query_row("SELECT COUNT(*) FROM action_log", [], |row| row.get(0))?;
        let mut statement = self.connection.prepare(
            "SELECT id, plan_id, file_id, path, hash, action, status, error, created_at_ms
             FROM action_log ORDER BY id DESC LIMIT ?1 OFFSET ?2",
        )?;
        let entries = statement
            .query_map(
                params![to_i64(page_size as u64)?, to_i64(offset as u64)?],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, String>(5)?,
                        row.get::<_, String>(6)?,
                        row.get::<_, Option<String>>(7)?,
                        row.get::<_, i64>(8)?,
                    ))
                },
            )?
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .map(
                |(id, plan_id, file_id, path, hash, action, status, error, created_at_ms)| {
                    Ok(ActionLogEntry {
                        id: from_i64(id)?,
                        plan_id,
                        file_id,
                        path,
                        hash,
                        action,
                        status,
                        error,
                        created_at_ms: from_i64(created_at_ms)?,
                    })
                },
            )
            .collect::<StoreResult<Vec<_>>>()?;
        Ok(ActionLogPage {
            total: from_i64_usize(total)?,
            page,
            page_size,
            entries,
        })
    }
}

fn load_action_group_for_selection(
    connection: &Connection,
    group_id: &str,
    selected_file_ids: &[String],
    protected_dirs: &[PathBuf],
) -> StoreResult<DuplicateGroup> {
    let selected_set = selected_file_ids
        .iter()
        .map(String::as_str)
        .collect::<HashSet<_>>();
    let (id, hash, size, file_count, reclaimable_bytes, verified, kind) = connection.query_row(
        "SELECT id, hash, size, file_count, reclaimable_bytes, verified, kind
             FROM duplicate_groups WHERE id = ?1",
        [group_id],
        |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, bool>(5)?,
                row.get::<_, String>(6)?,
            ))
        },
    )?;
    let mut files = Vec::with_capacity(selected_file_ids.len() + 1);
    for file_id in selected_file_ids {
        let stored_file = connection
            .query_row(
                "SELECT id, path, size, modified_ms, file_id, signature, extension_mismatch
                 FROM files WHERE id = ?1 AND group_id = ?2",
                params![file_id, group_id],
                stored_file_from_row,
            )
            .optional()?
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "cleanup plan file does not belong to its duplicate group",
                )
            })?;
        files.push(scanned_file_from_row(stored_file)?);
    }

    let mut statement = connection.prepare(
        "SELECT id, path, size, modified_ms, file_id, signature, extension_mismatch
         FROM files WHERE group_id = ?1 ORDER BY path COLLATE NOCASE",
    )?;
    let mut rows = statement.query([group_id])?;
    let mut keeper = None;
    while let Some(row) = rows.next()? {
        let stored_file = stored_file_from_row(row)?;
        if selected_set.contains(stored_file.0.as_str()) {
            continue;
        }
        let file = scanned_file_from_row(stored_file)?;
        if is_protected(&file.path, protected_dirs) {
            keeper = Some(file);
            break;
        }
        if keeper.is_none() {
            keeper = Some(file);
        }
    }
    if let Some(keeper) = keeper {
        files.push(keeper);
    }
    Ok(DuplicateGroup {
        id,
        hash,
        size: from_i64(size)?,
        file_count: from_i64_usize(file_count)?,
        reclaimable_bytes: from_i64(reclaimable_bytes)?,
        verified,
        kind: parse_kind(&kind)?,
        files,
    })
}

fn stored_file_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<StoredFileRow> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
        row.get(6)?,
    ))
}

fn scanned_file_from_row(row: StoredFileRow) -> StoreResult<ScannedFile> {
    let (id, path, size, modified_ms, file_id, signature, extension_mismatch) = row;
    Ok(ScannedFile {
        id,
        path,
        size: from_i64(size)?,
        modified_ms: modified_ms.map(from_i64).transpose()?.map(u128::from),
        file_id,
        signature,
        extension_mismatch,
    })
}

fn action_name(action: crate::actions::CleanupAction) -> &'static str {
    match action {
        crate::actions::CleanupAction::Recycle => "recycle",
        crate::actions::CleanupAction::Quarantine => "quarantine",
        crate::actions::CleanupAction::Permanent => "permanent",
    }
}

fn unix_time_ms() -> StoreResult<i64> {
    let milliseconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_millis();
    to_i64_u128(milliseconds)
}

fn write_scan(transaction: &Transaction<'_>, result: &ScanResult) -> StoreResult<()> {
    transaction.execute(
        "UPDATE plans SET status = 'expired' WHERE status = 'draft'",
        [],
    )?;
    transaction.execute("DELETE FROM duplicate_groups", [])?;
    transaction.execute("DELETE FROM scans", [])?;
    if !result.cancelled {
        transaction.execute("DELETE FROM file_hash_cache", [])?;
    }
    let summary = ScanSummary::from(result);
    let errors_json = serde_json::to_string(&summary.errors)?;
    let by_kind_json = serde_json::to_string(&summary.by_kind)?;
    let top_dirs_json = serde_json::to_string(&summary.top_dirs)?;
    transaction.execute(
        "INSERT INTO scans (
             id, files_scanned, bytes_scanned, duplicate_groups, duplicate_files,
             reclaimable_bytes, cancelled, errors_json
         ) VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            to_i64(summary.files_scanned)?,
            to_i64(result.bytes_scanned)?,
            to_i64(summary.duplicate_groups as u64)?,
            to_i64(summary.duplicate_files as u64)?,
            to_i64(summary.reclaimable_bytes)?,
            summary.cancelled,
            errors_json
        ],
    )?;
    transaction.execute(
        "INSERT INTO dashboard_stats (id, by_kind_json, top_dirs_json)
         VALUES (1, ?1, ?2)
         ON CONFLICT(id) DO UPDATE SET
             by_kind_json = excluded.by_kind_json,
             top_dirs_json = excluded.top_dirs_json",
        params![by_kind_json, top_dirs_json],
    )?;

    let mut group_statement = transaction.prepare_cached(
        "INSERT INTO duplicate_groups
         (id, hash, size, file_count, reclaimable_bytes, verified, kind)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )?;
    let mut file_statement = transaction.prepare_cached(
        "INSERT INTO files (
             id, group_id, path, size, modified_ms, file_id, signature, extension_mismatch
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
    )?;
    for group in &result.groups {
        group_statement.execute(params![
            group.id,
            group.hash,
            to_i64(group.size)?,
            to_i64(group.file_count as u64)?,
            to_i64(group.reclaimable_bytes)?,
            group.verified,
            group.kind.as_str()
        ])?;
        for file in &group.files {
            file_statement.execute(params![
                file.id,
                group.id,
                file.path,
                to_i64(file.size)?,
                file.modified_ms.map(to_i64_u128).transpose()?,
                file.file_id,
                file.signature,
                file.extension_mismatch
            ])?;
        }
    }
    let mut cache_statement = transaction.prepare_cached(
        "INSERT INTO file_hash_cache
         (path, size, modified_ns, file_id, full_hash, verified_group)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(path) DO UPDATE SET
             size = excluded.size,
             modified_ns = excluded.modified_ns,
             file_id = excluded.file_id,
             full_hash = excluded.full_hash,
             verified_group = excluded.verified_group",
    )?;
    for entry in &result.cache_entries {
        cache_statement.execute(params![
            entry.key.path,
            to_i64(entry.key.size)?,
            entry.key.modified_ns.map(to_i64_u128).transpose()?,
            entry.key.file_id,
            entry.full_hash,
            entry.verified_group
        ])?;
    }
    Ok(())
}

fn ensure_file_column(connection: &Connection, name: &str, definition: &str) -> StoreResult<()> {
    let mut statement = connection.prepare("PRAGMA table_info(files)")?;
    let columns = statement
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<Result<Vec<_>, _>>()?;
    if !columns.iter().any(|column| column == name) {
        connection.execute(
            &format!("ALTER TABLE files ADD COLUMN {name} {definition}"),
            [],
        )?;
    }
    Ok(())
}

fn to_i64(value: u64) -> StoreResult<i64> {
    i64::try_from(value).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "value exceeds SQLite integer range",
        )
        .into()
    })
}

fn to_i64_u128(value: u128) -> StoreResult<i64> {
    i64::try_from(value).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "timestamp exceeds SQLite integer range",
        )
        .into()
    })
}

fn from_i64(value: i64) -> StoreResult<u64> {
    u64::try_from(value).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "database contains a negative value",
        )
        .into()
    })
}

fn from_i64_usize(value: i64) -> StoreResult<usize> {
    usize::try_from(value).map_err(|_| {
        io::Error::new(io::ErrorKind::InvalidData, "database count is out of range").into()
    })
}

fn non_empty(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn folder_relative_path<'a>(path: &'a str, parent: &str) -> Option<&'a str> {
    if parent.is_empty() {
        return Some(path.trim_start_matches('/'));
    }
    let prefix = format!("{}/", parent.trim_end_matches('/'));
    let matched = path.get(..prefix.len())?;
    if cfg!(windows) {
        matched
            .eq_ignore_ascii_case(&prefix)
            .then(|| &path[prefix.len()..])
    } else {
        path.strip_prefix(&prefix)
    }
}

fn parse_kind(value: &str) -> StoreResult<FileKind> {
    match value {
        "image" => Ok(FileKind::Image),
        "video" => Ok(FileKind::Video),
        "document" => Ok(FileKind::Document),
        "audio" => Ok(FileKind::Audio),
        "archive" => Ok(FileKind::Archive),
        "other" => Ok(FileKind::Other),
        _ => {
            Err(io::Error::new(io::ErrorKind::InvalidData, "unknown file kind in database").into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actions::{
        build_rename_plan, execute_rename_plan, RenameRequest, SystemRenameOperator,
    };
    use crate::scan::{scan, ScanOptions};
    use std::fs;

    #[test]
    fn records_rename_action_before_execution_and_finishes_its_log() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("before.txt");
        fs::write(&source, b"rename me").unwrap();
        let plan = build_rename_plan(&[RenameRequest {
            path: source.clone(),
            new_name: "after.txt".to_owned(),
        }])
        .unwrap();
        let mut store = Store::open(directory.path().join("cache.db")).unwrap();
        store.save_rename_plan(&plan).unwrap();
        store.start_rename_execution(&plan).unwrap();
        assert_eq!(
            store.get_action_log(0, 10).unwrap().entries[0].status,
            "pending"
        );

        let result = execute_rename_plan(&plan, &SystemRenameOperator, |item, outcome| {
            store
                .record_action_result(&plan.plan_id, &item.file_id, outcome)
                .map_err(|error| io::Error::other(error.to_string()))
        })
        .unwrap();
        store.finish_execution(&plan.plan_id).unwrap();

        assert_eq!(result.executed, 1);
        assert_eq!(
            store.get_action_log(0, 10).unwrap().entries[0].status,
            "succeeded"
        );
        assert_eq!(
            fs::read(directory.path().join("after.txt")).unwrap(),
            b"rename me"
        );
    }

    #[test]
    fn persists_hash_cache_and_rejects_changed_file_fingerprints() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("first.bin"), b"same").unwrap();
        fs::write(directory.path().join("copy.bin"), b"same").unwrap();
        let result = scan(
            &ScanOptions {
                roots: vec![directory.path().to_path_buf()],
                ..ScanOptions::default()
            },
            |_| {},
        );
        let mut store = Store::open(directory.path().join("cache.db")).unwrap();
        store.save_scan(&result).unwrap();

        let keys = result
            .cache_entries
            .iter()
            .map(|entry| entry.key.clone())
            .collect::<Vec<_>>();
        let cached = store.get_cached_hashes(&keys).unwrap();
        assert_eq!(cached.len(), keys.len());
        assert!(cached.iter().all(|entry| entry.verified_group.is_some()));

        let mutations = [
            {
                let mut key = keys[0].clone();
                key.size += 1;
                key
            },
            {
                let mut key = keys[0].clone();
                key.modified_ns = Some(key.modified_ns.unwrap_or_default().saturating_add(1));
                key
            },
            {
                let mut key = keys[0].clone();
                key.file_id = Some("different-file-id".to_owned());
                key
            },
            {
                let mut key = keys[0].clone();
                key.path.push_str(".different");
                key
            },
        ];
        for changed_key in mutations {
            assert!(store.get_cached_hashes(&[changed_key]).unwrap().is_empty());
        }
    }

    #[test]
    fn persists_latest_summary_and_pages_groups_from_sqlite() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("a-1.bin"), b"a").unwrap();
        fs::write(directory.path().join("a-2.bin"), b"a").unwrap();
        fs::write(directory.path().join("b-1.bin"), b"same").unwrap();
        fs::write(directory.path().join("b-2.bin"), b"same").unwrap();
        let result = scan(
            &ScanOptions {
                roots: vec![directory.path().to_path_buf()],
                ..ScanOptions::default()
            },
            |_| {},
        );
        let database = directory.path().join("cache.db");
        let mut store = Store::open(&database).unwrap();
        store.save_scan(&result).unwrap();
        drop(store);

        let store = Store::open(&database).unwrap();
        let summary = store.get_summary().unwrap().unwrap();
        assert_eq!(summary.duplicate_groups, 2);
        assert_eq!(summary.duplicate_files, 4);
        assert_eq!(summary.by_kind.len(), 1);
        assert_eq!(summary.by_kind[0].duplicate_groups, 2);
        assert_eq!(summary.by_kind[0].duplicate_files, 4);
        assert_eq!(summary.top_dirs.len(), 1);
        assert_eq!(summary.top_dirs[0].duplicate_files, 4);

        let first = store
            .get_groups(&GroupQuery {
                page_size: 1,
                sort: GroupSort::SizeDesc,
                ..GroupQuery::default()
            })
            .unwrap();
        let second = store
            .get_groups(&GroupQuery {
                page: 1,
                page_size: 1,
                sort: GroupSort::SizeDesc,
                ..GroupQuery::default()
            })
            .unwrap();
        assert_eq!(first.total, 2);
        assert_eq!(first.groups.len(), 1);
        assert_eq!(first.groups[0].size, 4);
        assert!(first.groups[0].files.is_empty());
        let files = store.get_group_files(&first.groups[0].id, 0, 1).unwrap();
        assert_eq!(files.total, 2);
        assert_eq!(files.files.len(), 1);
        let next_files = store.get_group_files(&first.groups[0].id, 1, 1).unwrap();
        assert_eq!(next_files.total, 2);
        assert_eq!(next_files.files.len(), 1);
        assert_ne!(files.files[0].id, next_files.files[0].id);
        assert!(store
            .get_group_files(&first.groups[0].id, usize::MAX, 2)
            .is_err());
        assert_ne!(first.groups[0].id, second.groups[0].id);

        let matching = store
            .get_groups(&GroupQuery {
                text: Some("a-1.bin".to_owned()),
                ..GroupQuery::default()
            })
            .unwrap();
        assert_eq!(matching.total, 1);
    }

    #[test]
    fn persists_file_signatures_and_dashboard_breakdowns() {
        let directory = tempfile::tempdir().unwrap();
        let bytes = b"\x89PNG\r\n\x1a\nidentical content";
        fs::write(directory.path().join("photo.png"), bytes).unwrap();
        fs::write(directory.path().join("misnamed.txt"), bytes).unwrap();
        let result = scan(
            &ScanOptions {
                roots: vec![directory.path().to_path_buf()],
                ..ScanOptions::default()
            },
            |_| {},
        );
        let database = directory.path().join("cache.db");
        let mut store = Store::open(&database).unwrap();
        store.save_scan(&result).unwrap();
        drop(store);

        let store = Store::open(database).unwrap();
        let summary = store.get_summary().unwrap().unwrap();
        assert_eq!(summary.by_kind.len(), 1);
        assert_eq!(summary.top_dirs[0].duplicate_files, 2);
        let group = store
            .get_groups(&GroupQuery::default())
            .unwrap()
            .groups
            .remove(0);
        let files = store.get_group_files(&group.id, 0, 50).unwrap();
        let mismatched = files
            .files
            .iter()
            .find(|file| file.path.ends_with("misnamed.txt"))
            .unwrap();
        assert_eq!(mismatched.signature.as_deref(), Some("png"));
        assert!(mismatched.extension_mismatch);
    }

    #[test]
    fn persists_name_only_matches_but_refuses_cleanup_plans_for_them() {
        let directory = tempfile::tempdir().unwrap();
        let first = directory.path().join("first");
        let second = directory.path().join("second");
        fs::create_dir(&first).unwrap();
        fs::create_dir(&second).unwrap();
        fs::write(first.join("same.txt"), b"first contents").unwrap();
        fs::write(second.join("same.txt"), b"other contents").unwrap();
        let result = scan(
            &ScanOptions {
                roots: vec![directory.path().to_path_buf()],
                mode: crate::scan::ScanMode::Name,
                ..ScanOptions::default()
            },
            |_| {},
        );
        let mut store = Store::open(directory.path().join("cache.db")).unwrap();
        store.save_scan(&result).unwrap();

        let group = store
            .get_groups(&GroupQuery::default())
            .unwrap()
            .groups
            .remove(0);
        assert!(!group.verified);
        let file = store
            .get_group_files(&group.id, 0, 1)
            .unwrap()
            .files
            .remove(0);
        let request = crate::actions::PlanRequest {
            delete_file_ids: vec![file.id],
            mode: PlanMode::Manual,
            rule: None,
            folder: None,
            action: crate::actions::CleanupAction::Recycle,
            allow_permanent_delete: false,
        };
        assert_eq!(
            store
                .create_plan(&request, &[], false)
                .unwrap_err()
                .to_string(),
            "SR05_NOT_VERIFIED"
        );
    }

    #[test]
    fn folder_children_aggregate_only_verified_duplicate_bytes() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("scan");
        fs::create_dir_all(root.join("alpha/nested")).unwrap();
        fs::create_dir_all(root.join("beta")).unwrap();
        fs::write(root.join("alpha/one.bin"), b"copy").unwrap();
        fs::write(root.join("beta/one.bin"), b"copy").unwrap();
        fs::write(root.join("alpha/nested/two.bin"), b"other").unwrap();
        fs::write(root.join("beta/two.bin"), b"other").unwrap();
        let result = scan(
            &ScanOptions {
                roots: vec![root.clone()],
                ..ScanOptions::default()
            },
            |_| {},
        );
        let mut store = Store::open(directory.path().join("cache.db")).unwrap();
        store.save_scan(&result).unwrap();

        let children = store.get_children(&root.to_string_lossy()).unwrap();
        assert_eq!(children.len(), 2);
        let alpha = children.iter().find(|node| node.name == "alpha").unwrap();
        let beta = children.iter().find(|node| node.name == "beta").unwrap();
        assert_eq!(alpha.duplicate_files, 2);
        assert_eq!(alpha.duplicate_bytes, 9);
        assert!(alpha.has_children);
        assert_eq!(beta.duplicate_files, 2);
        assert_eq!(beta.duplicate_bytes, 9);
        assert!(!beta.has_children);

        let nested = store.get_children(&alpha.path).unwrap();
        assert_eq!(nested.len(), 1);
        assert_eq!(nested[0].name, "nested");
        assert_eq!(nested[0].duplicate_bytes, 5);
    }

    #[test]
    fn cleanup_plan_streams_large_group_and_prefers_protected_keeper() {
        let directory = tempfile::tempdir().unwrap();
        let protected_dir = directory.path().join("protected");
        fs::create_dir(&protected_dir).unwrap();
        let protected_path = protected_dir.join("keeper.bin");
        fs::write(&protected_path, b"identical").unwrap();
        for index in 0..256 {
            fs::write(
                directory.path().join(format!("duplicate-{index:03}.bin")),
                b"identical",
            )
            .unwrap();
        }

        let result = scan(
            &ScanOptions {
                roots: vec![directory.path().to_path_buf()],
                ..ScanOptions::default()
            },
            |_| {},
        );
        assert_eq!(result.groups.len(), 1);
        assert_eq!(result.groups[0].file_count, 257);
        let protected_path = protected_path.to_string_lossy().into_owned();
        let selected_file_id = result.groups[0]
            .files
            .iter()
            .find(|file| file.path.ends_with("duplicate-000.bin"))
            .unwrap()
            .id
            .clone();
        let protected_file_id = result.groups[0]
            .files
            .iter()
            .find(|file| file.path == protected_path)
            .unwrap()
            .id
            .clone();

        let database = directory.path().join("cache.db");
        let mut store = Store::open(database).unwrap();
        store.save_scan(&result).unwrap();
        let mut plan = store
            .create_plan(
                &PlanRequest {
                    delete_file_ids: vec![selected_file_id],
                    mode: crate::actions::PlanMode::Manual,
                    rule: None,
                    folder: None,
                    action: crate::actions::CleanupAction::Recycle,
                    allow_permanent_delete: false,
                },
                &[protected_dir],
                false,
            )
            .unwrap();

        assert_eq!(plan.total_files, 1);
        assert_eq!(plan.items[0].keep_file_id, protected_file_id);
    }

    #[test]
    fn persists_cleanup_plans_and_writes_action_log_before_execution() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("first.bin"), b"identical").unwrap();
        fs::write(directory.path().join("second.bin"), b"identical").unwrap();
        let result = scan(
            &ScanOptions {
                roots: vec![directory.path().to_path_buf()],
                ..ScanOptions::default()
            },
            |_| {},
        );
        let selected_file_id = result.groups[0].files[0].id.clone();
        let database = directory.path().join("cache.db");
        let mut store = Store::open(&database).unwrap();
        store.save_scan(&result).unwrap();

        let mut plan = store
            .create_plan(
                &PlanRequest {
                    delete_file_ids: vec![selected_file_id.clone()],
                    mode: crate::actions::PlanMode::Manual,
                    rule: None,
                    folder: None,
                    action: crate::actions::CleanupAction::Recycle,
                    allow_permanent_delete: false,
                },
                &[],
                false,
            )
            .unwrap();
        assert_eq!(plan.total_files, 1);
        plan.warnings
            .push("RECYCLE_BIN_MAY_NOT_BE_AVAILABLE".to_owned());
        store.update_draft_plan(&plan).unwrap();
        assert_eq!(
            store.get_plan(&plan.plan_id).unwrap().unwrap().warnings,
            ["RECYCLE_BIN_MAY_NOT_BE_AVAILABLE"]
        );
        assert_eq!(
            store.get_plan(&plan.plan_id).unwrap().unwrap().items.len(),
            1
        );
        let concurrent_plan = store
            .create_plan(
                &PlanRequest {
                    delete_file_ids: vec![selected_file_id.clone()],
                    mode: crate::actions::PlanMode::Manual,
                    rule: None,
                    folder: None,
                    action: crate::actions::CleanupAction::Recycle,
                    allow_permanent_delete: false,
                },
                &[],
                false,
            )
            .unwrap();

        let executing = store.begin_execution(&plan.plan_id).unwrap();
        assert!(store.begin_execution(&concurrent_plan.plan_id).is_err());
        let pending: i64 = store
            .connection
            .query_row(
                "SELECT COUNT(*) FROM action_log
                 WHERE plan_id = ?1 AND status = 'pending'",
                [&plan.plan_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(pending, executing.total_files as i64);
        store
            .record_action_result(&plan.plan_id, &selected_file_id, Ok(()))
            .unwrap();
        store.finish_execution(&plan.plan_id).unwrap();
        assert!(store.get_plan(&plan.plan_id).unwrap().is_none());
        let log = store.get_action_log(0, 10).unwrap();
        assert_eq!(log.total, 1);
        assert_eq!(log.entries[0].status, "succeeded");
        assert!(log.entries[0].error.is_none());

        assert!(store.get_plan(&concurrent_plan.plan_id).unwrap().is_some());
        store.save_scan(&result).unwrap();
        assert!(store.get_plan(&concurrent_plan.plan_id).unwrap().is_none());
    }

    #[test]
    fn upgrades_legacy_scan_database_without_losing_latest_summary() {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("cache.db");
        let connection = Connection::open(&database).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE scans (
                     id INTEGER PRIMARY KEY,
                     files_scanned INTEGER NOT NULL,
                     bytes_scanned INTEGER NOT NULL,
                     duplicate_groups INTEGER NOT NULL,
                     duplicate_files INTEGER NOT NULL,
                     reclaimable_bytes INTEGER NOT NULL,
                     cancelled INTEGER NOT NULL,
                     errors_json TEXT NOT NULL
                 );
                 INSERT INTO scans VALUES (1, 2, 8, 1, 2, 4, 0, '[]');
                 CREATE TABLE duplicate_groups (
                     id TEXT PRIMARY KEY, hash TEXT NOT NULL, size INTEGER NOT NULL,
                     file_count INTEGER NOT NULL, reclaimable_bytes INTEGER NOT NULL,
                     verified INTEGER NOT NULL, kind TEXT NOT NULL
                 );
                 CREATE TABLE files (
                     id TEXT PRIMARY KEY, group_id TEXT NOT NULL, path TEXT NOT NULL,
                     size INTEGER NOT NULL, modified_ms INTEGER, file_id TEXT
                 );",
            )
            .unwrap();
        drop(connection);

        let store = Store::open(database).unwrap();
        let summary = store.get_summary().unwrap().unwrap();
        assert_eq!(summary.files_scanned, 2);
        assert!(summary.by_kind.is_empty());
        assert!(summary.top_dirs.is_empty());
    }
}
