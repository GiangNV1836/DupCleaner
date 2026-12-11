use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use walkdir::WalkDir;

const RUNNING: u8 = 0;
const PAUSED: u8 = 1;
const CANCELLED: u8 = 2;
#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

#[derive(Clone, Default)]
pub struct ScanControl {
    state: Arc<AtomicU8>,
}

impl ScanControl {
    pub fn pause(&self) {
        let _ = self
            .state
            .compare_exchange(RUNNING, PAUSED, Ordering::Relaxed, Ordering::Relaxed);
    }

    pub fn resume(&self) {
        let _ = self
            .state
            .compare_exchange(PAUSED, RUNNING, Ordering::Relaxed, Ordering::Relaxed);
    }

    pub fn cancel(&self) {
        self.state.store(CANCELLED, Ordering::Relaxed);
    }

    fn wait_until_running(&self) -> bool {
        loop {
            match self.state.load(Ordering::Relaxed) {
                RUNNING => return true,
                CANCELLED => return false,
                PAUSED => std::thread::sleep(Duration::from_millis(50)),
                _ => unreachable!("invalid scan state"),
            }
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanOptions {
    pub roots: Vec<PathBuf>,
    #[serde(default)]
    pub mode: ScanMode,
    #[serde(default = "default_min_size")]
    pub min_size: u64,
    #[serde(default)]
    pub max_size: Option<u64>,
    #[serde(default)]
    pub include_hidden: bool,
    #[serde(default)]
    pub max_depth: Option<usize>,
    #[serde(default)]
    pub exclude_dirs: Vec<PathBuf>,
    #[serde(default)]
    pub exclude_globs: Vec<String>,
    #[serde(default)]
    pub modified_from: Option<u128>,
    #[serde(default)]
    pub modified_to: Option<u128>,
    #[serde(default)]
    pub kinds: Vec<FileKind>,
    #[serde(default)]
    pub custom_extensions: Vec<String>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ScanMode {
    #[default]
    Content,
    Name,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum FileKind {
    Image,
    Video,
    Document,
    Audio,
    Archive,
    #[default]
    Other,
}

impl FileKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Video => "video",
            Self::Document => "document",
            Self::Audio => "audio",
            Self::Archive => "archive",
            Self::Other => "other",
        }
    }

    pub fn from_path(path: &Path) -> Self {
        let extension = path
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or_default()
            .to_lowercase();
        file_kind(&extension)
    }
}

impl Default for ScanOptions {
    fn default() -> Self {
        Self {
            roots: Vec::new(),
            mode: ScanMode::default(),
            min_size: default_min_size(),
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

fn default_min_size() -> u64 {
    1
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanProgress {
    pub files_seen: u64,
    pub bytes_seen: u64,
    pub candidates: u64,
    pub candidates_processed: u64,
    pub elapsed_ms: u64,
    pub phase: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScanCacheKey {
    pub path: String,
    pub size: u64,
    pub modified_ns: Option<u128>,
    pub file_id: Option<String>,
}

#[derive(Clone, Debug)]
pub struct CachedFileHash {
    pub key: ScanCacheKey,
    pub full_hash: String,
    pub verified_group: Option<String>,
}

pub trait ScanHashCache: Sync {
    fn load_hashes(&self, keys: &[ScanCacheKey]) -> io::Result<Vec<CachedFileHash>>;
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScannedFile {
    pub id: String,
    pub path: String,
    pub size: u64,
    pub modified_ms: Option<u128>,
    pub file_id: Option<String>,
    pub signature: Option<String>,
    pub extension_mismatch: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DuplicateGroup {
    pub id: String,
    pub hash: String,
    pub size: u64,
    pub file_count: usize,
    pub reclaimable_bytes: u64,
    pub verified: bool,
    pub kind: FileKind,
    pub files: Vec<ScannedFile>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanResult {
    pub files_scanned: u64,
    pub bytes_scanned: u64,
    pub duplicate_groups: usize,
    pub duplicate_files: usize,
    pub reclaimable_bytes: u64,
    pub cancelled: bool,
    pub groups: Vec<DuplicateGroup>,
    pub errors: Vec<String>,
    #[serde(skip)]
    pub cache_entries: Vec<CachedFileHash>,
}

#[derive(Clone)]
struct Candidate {
    path: PathBuf,
    size: u64,
    modified_ms: Option<u128>,
    modified_ns: Option<u128>,
    file_id: Option<(u64, u64)>,
}

impl Candidate {
    fn cache_key(&self) -> ScanCacheKey {
        ScanCacheKey {
            path: self.path.to_string_lossy().into_owned(),
            size: self.size,
            modified_ns: self.modified_ns,
            file_id: self
                .file_id
                .map(|(volume, index)| format!("{volume}:{index}")),
        }
    }

    fn public(&self) -> ScannedFile {
        let path = self.path.to_string_lossy().into_owned();
        ScannedFile {
            id: blake3::hash(path.as_bytes()).to_hex().to_string(),
            path,
            size: self.size,
            modified_ms: self.modified_ms,
            file_id: self
                .file_id
                .map(|(volume, index)| format!("{volume}:{index}")),
            signature: None,
            extension_mismatch: false,
        }
    }
}

pub fn scan<F>(options: &ScanOptions, mut on_progress: F) -> ScanResult
where
    F: FnMut(ScanProgress),
{
    scan_with_control(options, &ScanControl::default(), &mut on_progress)
}

pub fn scan_with_control<F>(
    options: &ScanOptions,
    control: &ScanControl,
    on_progress: F,
) -> ScanResult
where
    F: FnMut(ScanProgress),
{
    scan_with_cache(options, control, None, on_progress)
}

pub fn scan_with_cache<F>(
    options: &ScanOptions,
    control: &ScanControl,
    cache: Option<&dyn ScanHashCache>,
    mut on_progress: F,
) -> ScanResult
where
    F: FnMut(ScanProgress),
{
    let started_at = Instant::now();
    let mut by_size: HashMap<u64, Vec<Candidate>> = HashMap::new();
    let mut by_name: HashMap<String, Vec<Candidate>> = HashMap::new();
    let mut errors = Vec::new();
    let mut files_seen = 0_u64;
    let mut bytes_seen = 0_u64;
    let mut candidates_seen = 0_u64;
    let mut last_progress = Instant::now() - Duration::from_secs(1);
    let mut cancelled = false;

    'roots: for root in &options.roots {
        if !control.wait_until_running() {
            cancelled = true;
            break;
        }
        let root_metadata = match root.symlink_metadata() {
            Ok(metadata) => metadata,
            Err(error) => {
                errors.push(format!("{}: {error}", root.display()));
                continue;
            }
        };
        if is_reparse_metadata(&root_metadata) {
            errors.push(format!(
                "{}: symbolic links and reparse-point roots are not scanned",
                root.display()
            ));
            continue;
        }
        if !root_metadata.is_dir() {
            errors.push(format!("{}: path is not a directory", root.display()));
            continue;
        }
        if is_system_path(root) {
            errors.push(format!(
                "{}: system locations are not scanned",
                root.display()
            ));
            continue;
        }
        if options
            .exclude_dirs
            .iter()
            .any(|excluded| path_is_within(root, excluded))
        {
            continue;
        }

        let mut walker = WalkDir::new(root).follow_links(false);
        if let Some(depth) = options.max_depth {
            walker = walker.max_depth(depth.saturating_add(1));
        }

        let mut traversal_errors = Vec::new();
        for entry in walker.into_iter().filter_entry(|entry| {
            let reparse_point = if entry.depth() == 0 || !entry.file_type().is_dir() {
                entry.file_type().is_symlink()
            } else {
                match is_reparse_path(entry.path()) {
                    Ok(is_reparse) => is_reparse,
                    Err(error) => {
                        traversal_errors.push(format!("{}: {error}", entry.path().display()));
                        true
                    }
                }
            };
            !reparse_point
                && !is_system_path(entry.path())
                && !options
                    .exclude_dirs
                    .iter()
                    .any(|excluded| path_is_within(entry.path(), excluded))
                && (entry.depth() == 0 || options.include_hidden || !is_hidden(entry.path()))
        }) {
            if !control.wait_until_running() {
                cancelled = true;
                break 'roots;
            }
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    errors.push(error.to_string());
                    continue;
                }
            };
            if entry.file_type().is_symlink() || !entry.file_type().is_file() {
                continue;
            }
            if !options.include_hidden && is_hidden(entry.path()) {
                continue;
            }

            let metadata = match entry.metadata() {
                Ok(metadata) => metadata,
                Err(error) => {
                    errors.push(format!("{}: {error}", entry.path().display()));
                    continue;
                }
            };
            files_seen += 1;
            bytes_seen = bytes_seen.saturating_add(metadata.len());

            if metadata.len() < options.min_size {
                continue;
            }
            if options
                .max_size
                .is_some_and(|max_size| metadata.len() > max_size)
            {
                continue;
            }

            let modified_ms = metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|duration| duration.as_millis());
            let modified_ns = metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|duration| duration.as_nanos());
            if options
                .modified_from
                .is_some_and(|from| modified_ms.is_none_or(|value| value < from))
                || options
                    .modified_to
                    .is_some_and(|to| modified_ms.is_none_or(|value| value > to))
                || !matches_file_kind(entry.path(), options)
                || matches_excluded_glob(entry.path(), root, &options.exclude_globs)
            {
                continue;
            }
            let file_id = file_id_for_path(entry.path());
            let candidate = Candidate {
                path: entry.into_path(),
                size: metadata.len(),
                modified_ms,
                modified_ns,
                file_id,
            };
            if options.mode == ScanMode::Name {
                let name = candidate
                    .path
                    .file_name()
                    .map(|name| name.to_string_lossy().to_lowercase())
                    .unwrap_or_default();
                by_name.entry(name).or_default().push(candidate);
            } else {
                by_size.entry(metadata.len()).or_default().push(candidate);
            }
            candidates_seen += 1;

            if last_progress.elapsed() >= Duration::from_millis(100) {
                on_progress(ScanProgress {
                    files_seen,
                    bytes_seen,
                    candidates: candidates_seen,
                    candidates_processed: files_seen,
                    elapsed_ms: started_at.elapsed().as_millis() as u64,
                    phase: "enumerate".to_owned(),
                });
                last_progress = Instant::now();
            }
        }
        errors.extend(traversal_errors);
    }

    if options.mode == ScanMode::Name {
        return scan_name_candidates(
            by_name,
            control,
            cache,
            started_at,
            files_seen,
            bytes_seen,
            errors,
            cancelled,
            on_progress,
        );
    }

    for candidates in by_size.values_mut() {
        let mut known_file_ids = HashSet::new();
        candidates.retain(|candidate| {
            candidate
                .file_id
                .map(|identity| known_file_ids.insert(identity))
                .unwrap_or(true)
        });
    }
    let candidate_count = by_size
        .values()
        .filter(|files| files.len() > 1)
        .map(|files| files.len() as u64)
        .sum();

    on_progress(ScanProgress {
        files_seen,
        bytes_seen,
        candidates: candidate_count,
        candidates_processed: 0,
        elapsed_ms: started_at.elapsed().as_millis() as u64,
        phase: "compare".to_owned(),
    });

    let mut groups = Vec::new();
    let mut hash_errors = Vec::new();
    let mut cache_entries = HashMap::new();
    let mut candidates_processed = 0_u64;
    let mut last_progress = Instant::now();

    for (size, candidates) in by_size.into_iter().filter(|(_, files)| files.len() > 1) {
        if !control.wait_until_running() {
            cancelled = true;
            break;
        }
        if candidates.len() < 2 {
            continue;
        }
        let candidate_capacity = candidates.len();
        let mut by_hash: HashMap<blake3::Hash, Vec<Candidate>> =
            HashMap::with_capacity(candidate_capacity);
        let mut candidate_iter = candidates.into_iter();
        loop {
            let batch = candidate_iter.by_ref().take(64).collect::<Vec<_>>();
            if batch.is_empty() {
                break;
            }
            let batch_size = batch.len() as u64;
            let (hashed, batch_cancelled) =
                hash_candidates(&batch, cache, control, &mut cache_entries, &mut hash_errors);
            for (candidate, hash) in hashed {
                by_hash.entry(hash).or_default().push(candidate);
            }
            cancelled |= batch_cancelled;
            candidates_processed += batch_size;
            if last_progress.elapsed() >= Duration::from_millis(100) {
                on_progress(ScanProgress {
                    files_seen,
                    bytes_seen,
                    candidates: candidate_count,
                    candidates_processed,
                    elapsed_ms: started_at.elapsed().as_millis() as u64,
                    phase: "compare".to_owned(),
                });
                last_progress = Instant::now();
            }
            if cancelled {
                break;
            }
        }

        let verification_total = by_hash
            .values()
            .filter(|files| files.len() > 1)
            .map(|files| files.len() as u64)
            .sum::<u64>();
        let mut verification_processed = 0_u64;
        if verification_total > 0 {
            on_progress(ScanProgress {
                files_seen,
                bytes_seen,
                candidates: verification_total,
                candidates_processed: 0,
                elapsed_ms: started_at.elapsed().as_millis() as u64,
                phase: "verify".to_owned(),
            });
        }
        for (hash, same_hash) in by_hash {
            if !control.wait_until_running() {
                cancelled = true;
                break;
            }
            if same_hash.len() < 2 {
                continue;
            }
            let cached_group = same_hash
                .first()
                .and_then(|candidate| cache_entries.get(&candidate.cache_key().path))
                .and_then(|entry| entry.verified_group.clone())
                .filter(|group_id| {
                    same_hash.iter().all(|candidate| {
                        cache_entries
                            .get(&candidate.cache_key().path)
                            .and_then(|entry| entry.verified_group.as_ref())
                            == Some(group_id)
                    })
                });
            let mut report_verification_progress = || {
                verification_processed += 1;
                if last_progress.elapsed() >= Duration::from_millis(100) {
                    on_progress(ScanProgress {
                        files_seen,
                        bytes_seen,
                        candidates: verification_total,
                        candidates_processed: verification_processed,
                        elapsed_ms: started_at.elapsed().as_millis() as u64,
                        phase: "verify".to_owned(),
                    });
                    last_progress = Instant::now();
                }
            };
            let (verified, was_cancelled) = if cached_group.is_some() {
                (vec![same_hash.clone()], false)
            } else {
                verify_equal_contents(
                    &same_hash,
                    &mut hash_errors,
                    control,
                    &mut report_verification_progress,
                )
            };
            cancelled |= was_cancelled;
            for identical in verified {
                if identical.len() < 2 {
                    continue;
                }
                let hash = hash.to_hex().to_string();
                let verified_group = verification_group_id(&identical);
                for candidate in &identical {
                    if let Some(entry) = cache_entries.get_mut(&candidate.cache_key().path) {
                        entry.verified_group = Some(verified_group.clone());
                    }
                }
                let id = format!("{hash}-{}", groups.len());
                let files = identical
                    .iter()
                    .map(|candidate| {
                        let mut file = candidate.public();
                        match detect_signature(&candidate.path) {
                            Ok(Some(signature)) => {
                                file.extension_mismatch =
                                    !signature_matches_extension(signature, &candidate.path);
                                file.signature = Some(signature.to_owned());
                            }
                            Ok(None) => {}
                            Err(error) => {
                                hash_errors.push(format!(
                                    "{}: could not read file signature: {error}",
                                    candidate.path.display()
                                ));
                            }
                        }
                        file
                    })
                    .collect();
                groups.push(DuplicateGroup {
                    hash: hash.clone(),
                    id,
                    size,
                    file_count: identical.len(),
                    reclaimable_bytes: size.saturating_mul((identical.len() - 1) as u64),
                    verified: true,
                    kind: FileKind::from_path(&identical[0].path),
                    files,
                });
            }
        }
        if cancelled {
            break;
        }
    }

    groups.sort_by(|left, right| {
        right
            .reclaimable_bytes
            .cmp(&left.reclaimable_bytes)
            .then_with(|| left.files[0].path.cmp(&right.files[0].path))
    });
    errors.extend(hash_errors);

    let verified_groups = groups
        .iter()
        .filter(|group| group.verified)
        .collect::<Vec<_>>();
    let duplicate_groups = verified_groups.len();
    let duplicate_files = verified_groups.iter().map(|group| group.file_count).sum();
    let reclaimable_bytes = verified_groups
        .iter()
        .map(|group| group.reclaimable_bytes)
        .sum();
    on_progress(ScanProgress {
        files_seen,
        bytes_seen,
        candidates: candidate_count,
        candidates_processed,
        elapsed_ms: started_at.elapsed().as_millis() as u64,
        phase: "complete".to_owned(),
    });
    ScanResult {
        files_scanned: files_seen,
        bytes_scanned: bytes_seen,
        duplicate_groups,
        duplicate_files,
        reclaimable_bytes,
        cancelled,
        groups,
        errors,
        cache_entries: cache_entries.into_values().collect(),
    }
}

#[allow(clippy::too_many_arguments)]
fn scan_name_candidates<F>(
    mut by_name: HashMap<String, Vec<Candidate>>,
    control: &ScanControl,
    cache: Option<&dyn ScanHashCache>,
    started_at: Instant,
    files_seen: u64,
    bytes_seen: u64,
    mut errors: Vec<String>,
    mut cancelled: bool,
    mut on_progress: F,
) -> ScanResult
where
    F: FnMut(ScanProgress),
{
    for candidates in by_name.values_mut() {
        let mut known_file_ids = HashSet::new();
        candidates.retain(|candidate| {
            candidate
                .file_id
                .map(|identity| known_file_ids.insert(identity))
                .unwrap_or(true)
        });
        candidates.sort_by(|left, right| left.path.cmp(&right.path));
    }
    let candidate_count = by_name
        .values()
        .filter(|files| files.len() > 1)
        .map(|files| files.len() as u64)
        .sum();
    on_progress(ScanProgress {
        files_seen,
        bytes_seen,
        candidates: candidate_count,
        candidates_processed: 0,
        elapsed_ms: started_at.elapsed().as_millis() as u64,
        phase: "compare".to_owned(),
    });

    let mut groups = Vec::new();
    let mut candidates_processed = 0_u64;
    let mut last_progress = Instant::now();
    let mut cache_entries = HashMap::new();
    let mut names = by_name.into_iter().collect::<Vec<_>>();
    names.sort_by(|left, right| left.0.cmp(&right.0));

    for (name, candidates) in names.into_iter().filter(|(_, files)| files.len() > 1) {
        if !control.wait_until_running() {
            cancelled = true;
            break;
        }
        let mut hashed = Vec::with_capacity(candidates.len());
        for batch in candidates.chunks(64) {
            let (batch_hashes, batch_cancelled) =
                hash_candidates(batch, cache, control, &mut cache_entries, &mut errors);
            hashed.extend(batch_hashes);
            cancelled |= batch_cancelled;
            candidates_processed += batch.len() as u64;
            if last_progress.elapsed() >= Duration::from_millis(100) {
                on_progress(ScanProgress {
                    files_seen,
                    bytes_seen,
                    candidates: candidate_count,
                    candidates_processed,
                    elapsed_ms: started_at.elapsed().as_millis() as u64,
                    phase: "compare".to_owned(),
                });
                last_progress = Instant::now();
            }
            if cancelled {
                break;
            }
        }
        if hashed.len() < 2 {
            continue;
        }

        let all_hashes_match = hashed.iter().all(|(_, hash)| hash == &hashed[0].1);
        let all_sizes_match = hashed
            .iter()
            .all(|(candidate, _)| candidate.size == hashed[0].0.size);
        let mut verified_files = Vec::new();
        if all_hashes_match && all_sizes_match {
            let same_hash = hashed
                .iter()
                .map(|(candidate, _)| candidate.clone())
                .collect::<Vec<_>>();
            let cached_group = same_hash
                .first()
                .and_then(|candidate| cache_entries.get(&candidate.cache_key().path))
                .and_then(|entry| entry.verified_group.clone())
                .filter(|group_id| {
                    same_hash.iter().all(|candidate| {
                        cache_entries
                            .get(&candidate.cache_key().path)
                            .and_then(|entry| entry.verified_group.as_ref())
                            == Some(group_id)
                    })
                });
            let (partitions, was_cancelled) = if cached_group.is_some() {
                (vec![same_hash.clone()], false)
            } else {
                verify_equal_contents(&same_hash, &mut errors, control, || {})
            };
            cancelled |= was_cancelled;
            if partitions.len() == 1 && partitions[0].len() == same_hash.len() {
                verified_files = partitions.into_iter().next().unwrap_or_default();
            }
        }

        let verified = !verified_files.is_empty();
        let files = if verified {
            verified_files
        } else {
            hashed
                .iter()
                .map(|(candidate, _)| candidate.clone())
                .collect()
        };
        if files.len() < 2 {
            continue;
        }
        if verified {
            let verified_group = verification_group_id(&files);
            for candidate in &files {
                if let Some(entry) = cache_entries.get_mut(&candidate.cache_key().path) {
                    entry.verified_group = Some(verified_group.clone());
                }
            }
        }
        let mut scanned_files = files
            .iter()
            .map(|candidate| scanned_file_with_signature(candidate, &mut errors))
            .collect::<Vec<_>>();
        scanned_files.sort_by(|left, right| left.path.cmp(&right.path));
        let size = if files
            .iter()
            .all(|candidate| candidate.size == files[0].size)
        {
            files[0].size
        } else {
            0
        };
        let hash = if verified {
            hashed[0].1.to_hex().to_string()
        } else {
            format!("same-name:{name}")
        };
        let reclaimable_bytes = if verified {
            size.saturating_mul((files.len() - 1) as u64)
        } else {
            0
        };
        groups.push(DuplicateGroup {
            id: blake3::hash(name.as_bytes()).to_hex().to_string(),
            hash,
            size,
            file_count: files.len(),
            reclaimable_bytes,
            verified,
            kind: FileKind::from_path(&files[0].path),
            files: scanned_files,
        });
        if cancelled {
            break;
        }
    }

    groups.sort_by(|left, right| {
        right
            .reclaimable_bytes
            .cmp(&left.reclaimable_bytes)
            .then_with(|| left.files[0].path.cmp(&right.files[0].path))
    });
    let duplicate_files = groups.iter().map(|group| group.file_count).sum();
    let reclaimable_bytes = groups.iter().map(|group| group.reclaimable_bytes).sum();
    on_progress(ScanProgress {
        files_seen,
        bytes_seen,
        candidates: candidate_count,
        candidates_processed,
        elapsed_ms: started_at.elapsed().as_millis() as u64,
        phase: "complete".to_owned(),
    });
    ScanResult {
        files_scanned: files_seen,
        bytes_scanned: bytes_seen,
        duplicate_groups: groups.len(),
        duplicate_files,
        reclaimable_bytes,
        cancelled,
        groups,
        errors,
        cache_entries: cache_entries.into_values().collect(),
    }
}

fn scanned_file_with_signature(candidate: &Candidate, errors: &mut Vec<String>) -> ScannedFile {
    let mut file = candidate.public();
    match detect_signature(&candidate.path) {
        Ok(Some(signature)) => {
            file.extension_mismatch = !signature_matches_extension(signature, &candidate.path);
            file.signature = Some(signature.to_owned());
        }
        Ok(None) => {}
        Err(error) => errors.push(format!(
            "{}: could not read file signature: {error}",
            candidate.path.display()
        )),
    }
    file
}

fn hash_candidates(
    candidates: &[Candidate],
    cache: Option<&dyn ScanHashCache>,
    control: &ScanControl,
    cache_entries: &mut HashMap<String, CachedFileHash>,
    errors: &mut Vec<String>,
) -> (Vec<(Candidate, blake3::Hash)>, bool) {
    let keys = candidates
        .iter()
        .map(Candidate::cache_key)
        .collect::<Vec<_>>();
    let cached = match cache {
        Some(cache) => match cache.load_hashes(&keys) {
            Ok(entries) => entries,
            Err(error) => {
                errors.push(format!("could not read scan hash cache: {error}"));
                Vec::new()
            }
        },
        None => Vec::new(),
    };
    let mut cached_by_path = cached
        .into_iter()
        .map(|entry| (entry.key.path.clone(), entry))
        .collect::<HashMap<_, _>>();
    let mut hashed = Vec::with_capacity(candidates.len());
    let mut pending = Vec::new();
    for candidate in candidates {
        let key = candidate.cache_key();
        let cached = cached_by_path
            .remove(&key.path)
            .filter(|entry| entry.key == key);
        if let Some(entry) = cached {
            match blake3::Hash::from_hex(&entry.full_hash) {
                Ok(hash) => {
                    cache_entries.insert(key.path, entry);
                    hashed.push((candidate.clone(), hash));
                    continue;
                }
                Err(error) => errors.push(format!(
                    "{}: invalid cached BLAKE3 hash: {error}",
                    candidate.path.display()
                )),
            }
        }
        pending.push(candidate.clone());
    }

    let results = pending
        .par_iter()
        .map(|candidate| hash_file(&candidate.path, candidate.size, control))
        .collect::<Vec<_>>();
    let mut cancelled = false;
    for (candidate, result) in pending.into_iter().zip(results) {
        match result {
            Ok(Some(hash)) => {
                let key = candidate.cache_key();
                cache_entries.insert(
                    key.path.clone(),
                    CachedFileHash {
                        key,
                        full_hash: hash.to_hex().to_string(),
                        verified_group: None,
                    },
                );
                hashed.push((candidate, hash));
            }
            Ok(None) => cancelled = true,
            Err(error) => errors.push(format!("{}: {error}", candidate.path.display())),
        }
    }
    (hashed, cancelled)
}

fn verification_group_id(candidates: &[Candidate]) -> String {
    let mut paths = candidates
        .iter()
        .map(|candidate| candidate.cache_key().path)
        .collect::<Vec<_>>();
    paths.sort();
    let mut hasher = blake3::Hasher::new();
    for path in paths {
        hasher.update(path.as_bytes());
        hasher.update(&[0]);
    }
    hasher.finalize().to_hex().to_string()
}

fn hash_file(path: &Path, size: u64, control: &ScanControl) -> io::Result<Option<blake3::Hash>> {
    let mut file = File::open(path)?;
    let mut hasher = blake3::Hasher::new();
    let buffer_size = usize::try_from(size.min(1024 * 1024))
        .unwrap_or(1024 * 1024)
        .max(1);
    let mut buffer = vec![0_u8; buffer_size];
    loop {
        if !control.wait_until_running() {
            return Ok(None);
        }
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(Some(hasher.finalize()))
}

fn detect_signature(path: &Path) -> io::Result<Option<&'static str>> {
    let mut prefix = Vec::with_capacity(16);
    File::open(path)?.take(16).read_to_end(&mut prefix)?;
    let signature = if prefix.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if prefix.starts_with(b"\xff\xd8\xff") {
        Some("jpeg")
    } else if prefix.starts_with(b"GIF87a") || prefix.starts_with(b"GIF89a") {
        Some("gif")
    } else if prefix.starts_with(b"BM") {
        Some("bmp")
    } else if prefix.len() >= 12 && prefix.starts_with(b"RIFF") && &prefix[8..12] == b"WEBP" {
        Some("webp")
    } else if prefix.starts_with(b"%PDF-") {
        Some("pdf")
    } else if prefix.starts_with(b"PK\x03\x04") || prefix.starts_with(b"PK\x05\x06") {
        Some("zip")
    } else if prefix.starts_with(b"\x1f\x8b") {
        Some("gzip")
    } else if prefix.starts_with(b"7z\xbc\xaf\x27\x1c") {
        Some("7z")
    } else if prefix.starts_with(b"Rar!\x1a\x07") {
        Some("rar")
    } else if prefix.len() >= 12 && prefix.starts_with(b"RIFF") && &prefix[8..12] == b"WAVE" {
        Some("wav")
    } else if prefix.starts_with(b"fLaC") {
        Some("flac")
    } else if prefix.starts_with(b"ID3")
        || prefix.starts_with(&[0xff, 0xfb])
        || prefix.starts_with(&[0xff, 0xf3])
        || prefix.starts_with(&[0xff, 0xf2])
    {
        Some("mp3")
    } else if prefix.len() >= 8 && &prefix[4..8] == b"ftyp" {
        Some("mp4")
    } else if prefix.starts_with(b"{\\rtf") {
        Some("rtf")
    } else if prefix.starts_with(b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1") {
        Some("ole")
    } else if prefix.starts_with(b"II*\0") || prefix.starts_with(b"MM\0*") {
        Some("tiff")
    } else {
        None
    };
    Ok(signature)
}

fn signature_matches_extension(signature: &str, path: &Path) -> bool {
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default();
    let allowed = match signature {
        "jpeg" => &["jpg", "jpeg"][..],
        "png" => &["png"][..],
        "gif" => &["gif"][..],
        "bmp" => &["bmp"][..],
        "webp" => &["webp"][..],
        "pdf" => &["pdf"][..],
        "zip" => &[
            "zip", "docx", "xlsx", "pptx", "odt", "ods", "odp", "jar", "apk", "epub",
        ][..],
        "gzip" => &["gz", "gzip", "tgz"][..],
        "7z" => &["7z"][..],
        "rar" => &["rar"][..],
        "wav" => &["wav"][..],
        "flac" => &["flac"][..],
        "mp3" => &["mp3"][..],
        "mp4" => &["mp4", "m4v", "mov", "3gp"][..],
        "rtf" => &["rtf"][..],
        "ole" => &["doc", "xls", "ppt", "msg", "vsd"][..],
        "tiff" => &["tif", "tiff"][..],
        _ => return false,
    };
    allowed
        .iter()
        .any(|allowed_extension| extension.eq_ignore_ascii_case(allowed_extension))
}

fn verify_equal_contents<F>(
    candidates: &[Candidate],
    errors: &mut Vec<String>,
    control: &ScanControl,
    mut on_candidate: F,
) -> (Vec<Vec<Candidate>>, bool)
where
    F: FnMut(),
{
    let mut partitions: Vec<Vec<Candidate>> = Vec::new();
    let mut cancelled = false;
    'candidate: for candidate in candidates {
        if !control.wait_until_running() {
            cancelled = true;
            break;
        }
        for partition in &mut partitions {
            match files_equal(&partition[0].path, &candidate.path, candidate.size, control) {
                Ok(Some(true)) => {
                    partition.push(candidate.clone());
                    on_candidate();
                    continue 'candidate;
                }
                Ok(Some(false)) => {}
                Ok(None) => {
                    cancelled = true;
                    break;
                }
                Err(error) => errors.push(format!("{}: {error}", candidate.path.display())),
            }
        }
        if cancelled {
            break;
        }
        partitions.push(vec![candidate.clone()]);
        on_candidate();
    }
    (partitions, cancelled)
}

fn files_equal(
    left: &Path,
    right: &Path,
    size: u64,
    control: &ScanControl,
) -> io::Result<Option<bool>> {
    let mut left = File::open(left)?;
    let mut right = File::open(right)?;
    let buffer_size = usize::try_from(size.min(1024 * 1024))
        .unwrap_or(1024 * 1024)
        .max(1);
    let mut left_buffer = vec![0_u8; buffer_size];
    let mut right_buffer = vec![0_u8; buffer_size];

    loop {
        if !control.wait_until_running() {
            return Ok(None);
        }
        let left_read = left.read(&mut left_buffer)?;
        let right_read = right.read(&mut right_buffer)?;
        if left_read != right_read || left_buffer[..left_read] != right_buffer[..right_read] {
            return Ok(Some(false));
        }
        if left_read == 0 {
            return Ok(Some(true));
        }
    }
}

fn matches_file_kind(path: &Path, options: &ScanOptions) -> bool {
    if options.kinds.is_empty() && options.custom_extensions.is_empty() {
        return true;
    }

    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_lowercase();
    options.kinds.contains(&FileKind::from_path(path))
        || options.custom_extensions.iter().any(|custom| {
            custom
                .trim()
                .trim_start_matches('.')
                .eq_ignore_ascii_case(&extension)
        })
}

fn file_kind(extension: &str) -> FileKind {
    match extension {
        "jpg" | "jpeg" | "png" | "gif" | "bmp" | "webp" | "tif" | "tiff" | "heic" | "avif"
        | "svg" => FileKind::Image,
        "mp4" | "mkv" | "mov" | "avi" | "wmv" | "flv" | "webm" | "m4v" | "mpeg" | "mpg" | "ts" => {
            FileKind::Video
        }
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "odt" | "ods" | "odp"
        | "txt" | "rtf" | "csv" | "md" => FileKind::Document,
        "mp3" | "wav" | "flac" | "aac" | "ogg" | "m4a" | "wma" | "opus" => FileKind::Audio,
        "zip" | "7z" | "rar" | "tar" | "gz" | "bz2" | "xz" | "zst" | "iso" => FileKind::Archive,
        _ => FileKind::Other,
    }
}

fn matches_excluded_glob(path: &Path, root: &Path, patterns: &[String]) -> bool {
    if patterns.is_empty() {
        return false;
    }
    let relative = path.strip_prefix(root).unwrap_or(path).to_string_lossy();
    let filename = path
        .file_name()
        .map(|name| name.to_string_lossy())
        .unwrap_or_default();
    patterns
        .iter()
        .any(|pattern| glob_matches(pattern, &relative) || glob_matches(pattern, &filename))
}

fn glob_matches(pattern: &str, value: &str) -> bool {
    let pattern: Vec<char> = pattern.to_lowercase().chars().collect();
    let value: Vec<char> = value.to_lowercase().chars().collect();
    let mut previous = vec![false; value.len() + 1];
    previous[0] = true;

    for token in pattern {
        let mut current = vec![false; value.len() + 1];
        if token == '*' {
            current[0] = previous[0];
            for index in 1..=value.len() {
                current[index] = previous[index] || current[index - 1];
            }
        } else {
            for index in 1..=value.len() {
                current[index] = previous[index - 1] && (token == '?' || token == value[index - 1]);
            }
        }
        previous = current;
    }
    previous[value.len()]
}

#[cfg(windows)]
fn path_is_within(path: &Path, base: &Path) -> bool {
    let normalize = |value: &Path| {
        value
            .to_string_lossy()
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_lowercase()
    };
    let path = normalize(path);
    let base = normalize(base);
    path == base
        || path
            .strip_prefix(&base)
            .is_some_and(|remaining| remaining.starts_with('\\'))
}

#[cfg(not(windows))]
fn path_is_within(path: &Path, base: &Path) -> bool {
    path.starts_with(base)
}

#[cfg(unix)]
fn is_hidden(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    path.file_name()
        .is_some_and(|name| name.as_bytes().first() == Some(&b'.'))
}

#[cfg(windows)]
fn is_hidden(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    path.metadata()
        .map(|metadata| metadata.file_attributes() & (0x2 | 0x4) != 0)
        .unwrap_or(false)
}

#[cfg(windows)]
pub(crate) fn is_reparse_metadata(metadata: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
pub(crate) fn is_reparse_metadata(metadata: &std::fs::Metadata) -> bool {
    metadata.file_type().is_symlink()
}

#[cfg(windows)]
fn is_reparse_path(path: &Path) -> io::Result<bool> {
    path.symlink_metadata()
        .map(|metadata| is_reparse_metadata(&metadata))
}

#[cfg(not(windows))]
fn is_reparse_path(_path: &Path) -> io::Result<bool> {
    Ok(false)
}

#[cfg(unix)]
pub(crate) fn file_id(metadata: &std::fs::Metadata) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    Some((metadata.dev(), metadata.ino()))
}

#[cfg(windows)]
pub(crate) fn file_id(file: &File) -> Option<(u64, u64)> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
    };

    let mut information = BY_HANDLE_FILE_INFORMATION::default();
    unsafe {
        GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut information).ok()?;
    }
    Some((
        u64::from(information.dwVolumeSerialNumber),
        (u64::from(information.nFileIndexHigh) << 32) | u64::from(information.nFileIndexLow),
    ))
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn file_id(_file: &File) -> Option<(u64, u64)> {
    None
}

pub(crate) fn file_id_from_file(file: &File) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        file.metadata().ok().as_ref().and_then(file_id)
    }
    #[cfg(any(windows, not(unix)))]
    {
        file_id(file)
    }
}

pub(crate) fn file_id_for_path(path: &Path) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        path.metadata().ok().as_ref().and_then(file_id)
    }
    #[cfg(any(windows, not(unix)))]
    {
        File::open(path).ok().as_ref().and_then(file_id_from_file)
    }
}

#[cfg(windows)]
pub(crate) fn is_system_path(path: &Path) -> bool {
    let normalize = |value: &str| {
        value
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_ascii_lowercase()
    };
    let candidate = normalize(&path.to_string_lossy());
    let is_same_or_child =
        |parent: String| candidate == parent || candidate.starts_with(&format!("{parent}\\"));

    for variable in ["WINDIR", "ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(directory) = std::env::var_os(variable) {
            if is_same_or_child(normalize(&directory.to_string_lossy())) {
                return true;
            }
        }
    }

    std::env::var("SystemDrive").ok().is_some_and(|drive| {
        let system_root = normalize(&drive);
        candidate == system_root
    })
}

#[cfg(not(windows))]
pub(crate) fn is_system_path(_path: &Path) -> bool {
    false
}

#[cfg(not(any(unix, windows)))]
fn is_hidden(_path: &Path) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::Mutex;

    #[derive(Default)]
    struct MemoryScanCache(Mutex<Vec<CachedFileHash>>);

    impl ScanHashCache for MemoryScanCache {
        fn load_hashes(&self, keys: &[ScanCacheKey]) -> io::Result<Vec<CachedFileHash>> {
            let entries = self
                .0
                .lock()
                .map_err(|_| io::Error::other("test cache lock was poisoned"))?;
            Ok(entries
                .iter()
                .filter(|entry| keys.contains(&entry.key))
                .cloned()
                .collect())
        }
    }

    #[test]
    fn cached_hashes_reuse_exactly_verified_duplicate_groups() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("first.txt"), b"same content").unwrap();
        fs::write(directory.path().join("copy.txt"), b"same content").unwrap();
        let options = ScanOptions {
            roots: vec![directory.path().to_path_buf()],
            ..ScanOptions::default()
        };
        let first = scan(&options, |_| {});
        let cache = MemoryScanCache(Mutex::new(first.cache_entries.clone()));

        let second = scan_with_cache(&options, &ScanControl::default(), Some(&cache), |_| {});

        assert_eq!(second.groups.len(), 1);
        assert!(second.groups[0].verified);
        assert_eq!(first.groups[0].hash, second.groups[0].hash);
        assert!(second
            .cache_entries
            .iter()
            .all(|entry| entry.verified_group.is_some()));
    }

    #[test]
    fn only_exactly_equal_files_are_grouped() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("first.txt"), b"same content").unwrap();
        fs::write(directory.path().join("copy.bin"), b"same content").unwrap();
        fs::write(directory.path().join("different.txt"), b"Same content").unwrap();

        let result = scan(
            &ScanOptions {
                roots: vec![directory.path().to_path_buf()],
                min_size: 1,
                include_hidden: false,
                max_depth: None,
                ..ScanOptions::default()
            },
            |_| {},
        );

        assert_eq!(result.duplicate_groups, 1);
        assert_eq!(result.duplicate_files, 2);
        assert_eq!(result.reclaimable_bytes, 12);
        assert_eq!(result.groups[0].file_count, 2);
    }

    #[test]
    fn name_mode_verifies_identical_copies_and_marks_different_contents_unsafe() {
        let directory = tempfile::tempdir().unwrap();
        let first = directory.path().join("first");
        let second = directory.path().join("second");
        fs::create_dir(&first).unwrap();
        fs::create_dir(&second).unwrap();
        fs::write(first.join("Report.TXT"), b"same bytes").unwrap();
        fs::write(second.join("report.txt"), b"same bytes").unwrap();

        let identical = scan(
            &ScanOptions {
                roots: vec![directory.path().to_path_buf()],
                mode: ScanMode::Name,
                ..ScanOptions::default()
            },
            |_| {},
        );
        assert_eq!(identical.groups.len(), 1);
        assert!(identical.groups[0].verified);
        assert_eq!(identical.groups[0].reclaimable_bytes, 10);

        fs::write(second.join("report.txt"), b"different").unwrap();
        let different = scan(
            &ScanOptions {
                roots: vec![directory.path().to_path_buf()],
                mode: ScanMode::Name,
                ..ScanOptions::default()
            },
            |_| {},
        );
        assert_eq!(different.groups.len(), 1);
        assert!(!different.groups[0].verified);
        assert_eq!(different.groups[0].reclaimable_bytes, 0);
    }

    #[test]
    fn reports_known_file_signatures_and_extension_mismatches() {
        let directory = tempfile::tempdir().unwrap();
        let png_bytes = b"\x89PNG\r\n\x1a\nsame image bytes";
        fs::write(directory.path().join("correct.png"), png_bytes).unwrap();
        fs::write(directory.path().join("misnamed.txt"), png_bytes).unwrap();

        let result = scan(
            &ScanOptions {
                roots: vec![directory.path().to_path_buf()],
                ..ScanOptions::default()
            },
            |_| {},
        );
        assert_eq!(result.groups.len(), 1);
        let files = &result.groups[0].files;
        assert!(files
            .iter()
            .all(|file| file.signature.as_deref() == Some("png")));
        assert!(files
            .iter()
            .find(|file| file.path.ends_with("correct.png"))
            .is_some_and(|file| !file.extension_mismatch));
        assert!(files
            .iter()
            .find(|file| file.path.ends_with("misnamed.txt"))
            .is_some_and(|file| file.extension_mismatch));
    }

    #[test]
    fn reports_scan_duration_and_candidate_progress() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("first.bin"), b"same").unwrap();
        fs::write(directory.path().join("second.bin"), b"same").unwrap();
        let mut progress = Vec::new();

        let result = scan(
            &ScanOptions {
                roots: vec![directory.path().to_path_buf()],
                ..ScanOptions::default()
            },
            |update| progress.push(update),
        );

        assert_eq!(result.duplicate_groups, 1);
        assert!(progress.iter().any(|update| update.phase == "compare"));
        let complete = progress.last().unwrap();
        assert_eq!(complete.phase, "complete");
        assert_eq!(complete.candidates, 2);
        assert_eq!(complete.candidates_processed, 2);
    }

    #[test]
    fn different_bytes_at_start_middle_and_end_are_not_duplicates() {
        let directory = tempfile::tempdir().unwrap();
        let original = vec![b'a'; 128 * 1024];
        for (name, index) in [("start", 0), ("middle", 64 * 1024), ("end", 128 * 1024 - 1)] {
            let mut changed = original.clone();
            changed[index] = b'b';
            fs::write(directory.path().join(name), changed).unwrap();
        }
        fs::write(directory.path().join("original"), original).unwrap();

        let result = scan(
            &ScanOptions {
                roots: vec![directory.path().to_path_buf()],
                min_size: 1,
                include_hidden: false,
                max_depth: None,
                ..ScanOptions::default()
            },
            |_| {},
        );

        assert_eq!(result.duplicate_groups, 0);
    }

    #[test]
    fn skips_hidden_files_by_default_and_respects_minimum_size() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join(".private"), b"duplicate").unwrap();
        fs::write(directory.path().join("small-a"), b"x").unwrap();
        fs::write(directory.path().join("small-b"), b"x").unwrap();
        fs::write(directory.path().join("large-a"), b"duplicate").unwrap();
        fs::write(directory.path().join("large-b"), b"duplicate").unwrap();
        let hidden_directory = directory.path().join(".hidden-folder");
        fs::create_dir(&hidden_directory).unwrap();
        fs::write(hidden_directory.join("hidden-a"), b"hidden duplicate").unwrap();
        fs::write(hidden_directory.join("hidden-b"), b"hidden duplicate").unwrap();

        let result = scan(
            &ScanOptions {
                roots: vec![directory.path().to_path_buf()],
                min_size: 2,
                include_hidden: false,
                max_depth: None,
                ..ScanOptions::default()
            },
            |_| {},
        );

        assert_eq!(result.files_scanned, 4);
        assert_eq!(result.duplicate_groups, 1);
    }

    #[test]
    fn applies_exclusion_size_and_kind_filters_before_comparison() {
        let directory = tempfile::tempdir().unwrap();
        let excluded = directory.path().join("excluded");
        std::fs::create_dir(&excluded).unwrap();
        std::fs::write(directory.path().join("first.png"), b"same").unwrap();
        std::fs::write(directory.path().join("second.PNG"), b"same").unwrap();
        std::fs::write(directory.path().join("skip.png"), b"same").unwrap();
        std::fs::write(directory.path().join("document.txt"), b"same").unwrap();
        std::fs::write(excluded.join("third.png"), b"same").unwrap();

        let result = scan(
            &ScanOptions {
                roots: vec![directory.path().to_path_buf()],
                min_size: 1,
                max_size: Some(4),
                kinds: vec![FileKind::Image],
                exclude_dirs: vec![excluded],
                exclude_globs: vec!["skip.*".to_owned()],
                ..ScanOptions::default()
            },
            |_| {},
        );

        assert_eq!(result.duplicate_groups, 1);
        assert_eq!(result.groups[0].file_count, 2);
        assert!(result.groups[0].verified);
    }

    #[test]
    fn custom_extension_filter_accepts_dot_prefix_and_is_case_insensitive() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("first.custom"), b"same").unwrap();
        std::fs::write(directory.path().join("second.CUSTOM"), b"same").unwrap();
        std::fs::write(directory.path().join("other.txt"), b"same").unwrap();

        let result = scan(
            &ScanOptions {
                roots: vec![directory.path().to_path_buf()],
                custom_extensions: vec![".custom".to_owned()],
                ..ScanOptions::default()
            },
            |_| {},
        );

        assert_eq!(result.duplicate_groups, 1);
        assert_eq!(result.groups[0].file_count, 2);
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn hard_links_are_not_reported_as_duplicates() {
        let directory = tempfile::tempdir().unwrap();
        let original = directory.path().join("original");
        fs::write(&original, b"one physical file").unwrap();
        fs::hard_link(&original, directory.path().join("hard-link")).unwrap();

        let result = scan(
            &ScanOptions {
                roots: vec![directory.path().to_path_buf()],
                min_size: 1,
                include_hidden: false,
                max_depth: None,
                ..ScanOptions::default()
            },
            |_| {},
        );

        assert_eq!(result.duplicate_groups, 0);
    }

    #[cfg(unix)]
    #[test]
    fn does_not_scan_a_symlink_root() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("target");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("file"), b"content").unwrap();
        let link = directory.path().join("link");
        std::os::unix::fs::symlink(target, &link).unwrap();

        let result = scan(
            &ScanOptions {
                roots: vec![link],
                min_size: 1,
                include_hidden: false,
                max_depth: None,
                ..ScanOptions::default()
            },
            |_| {},
        );

        assert_eq!(result.files_scanned, 0);
        assert_eq!(result.errors.len(), 1);
    }

    #[test]
    fn cancelled_scan_does_not_enumerate_roots() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("file"), b"content").unwrap();
        let control = ScanControl::default();
        control.cancel();

        let result = scan_with_control(
            &ScanOptions {
                roots: vec![directory.path().to_path_buf()],
                min_size: 1,
                include_hidden: false,
                max_depth: None,
                ..ScanOptions::default()
            },
            &control,
            |_| {},
        );

        assert!(result.cancelled);
        assert_eq!(result.files_scanned, 0);
    }

    #[test]
    fn pause_and_resume_change_the_scan_state() {
        let control = ScanControl::default();
        control.pause();
        assert_eq!(control.state.load(Ordering::Relaxed), PAUSED);
        control.resume();
        assert_eq!(control.state.load(Ordering::Relaxed), RUNNING);
    }

    #[cfg(unix)]
    #[test]
    fn handles_unicode_and_long_paths_without_following_symlinks() {
        let directory = tempfile::tempdir().unwrap();
        let mut nested = directory.path().to_path_buf();
        for index in 0..6 {
            nested.push(format!("folder-{index}-{}", "x".repeat(45)));
        }
        fs::create_dir_all(&nested).unwrap();
        fs::write(nested.join("ảnh-có-dấu.txt"), b"same bytes").unwrap();
        fs::write(directory.path().join("copy.txt"), b"same bytes").unwrap();
        std::os::unix::fs::symlink(&nested, directory.path().join("linked-folder")).unwrap();

        assert!(nested.join("ảnh-có-dấu.txt").to_string_lossy().len() > 260);
        let result = scan(
            &ScanOptions {
                roots: vec![directory.path().to_path_buf()],
                min_size: 1,
                include_hidden: false,
                max_depth: None,
                ..ScanOptions::default()
            },
            |_| {},
        );

        assert_eq!(result.duplicate_groups, 1);
        assert_eq!(result.duplicate_files, 2);
    }
}
