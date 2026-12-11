use crate::actions::is_protected;
use crate::scan::{DuplicateGroup, ScannedFile};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum KeepRule {
    Oldest,
    Newest,
    ShortestPath,
    PreferredDirs,
    #[default]
    Lexicographic,
}

pub fn apply_keep_rule(
    groups: &[DuplicateGroup],
    rule: KeepRule,
    preferred_dirs: &[PathBuf],
    protected_dirs: &[PathBuf],
) -> Vec<String> {
    let mut delete_ids = Vec::new();
    for group in groups {
        if !group.verified {
            continue;
        }
        if group
            .files
            .iter()
            .all(|file| is_protected(&file.path, protected_dirs))
        {
            continue;
        }
        let keeper = select_keeper(group, rule, preferred_dirs, protected_dirs);
        let Some(keeper) = keeper else {
            continue;
        };
        for file in &group.files {
            if file.id != keeper.id
                && !is_protected(&file.path, protected_dirs)
                && !crate::scan::is_system_path(std::path::Path::new(&file.path))
            {
                delete_ids.push(file.id.clone());
            }
        }
    }
    delete_ids.sort();
    delete_ids.dedup();
    delete_ids
}

fn select_keeper<'a>(
    group: &'a DuplicateGroup,
    rule: KeepRule,
    preferred_dirs: &[PathBuf],
    protected_dirs: &[PathBuf],
) -> Option<&'a ScannedFile> {
    let eligible = group
        .files
        .iter()
        .filter(|file| !crate::scan::is_system_path(std::path::Path::new(&file.path)))
        .collect::<Vec<_>>();
    if eligible.is_empty() {
        return None;
    }
    if let Some(protected) = eligible
        .iter()
        .copied()
        .find(|file| is_protected(&file.path, protected_dirs))
    {
        return Some(protected);
    }
    if let Some(preferred) = preferred_dirs
        .iter()
        .filter_map(|directory| {
            eligible
                .iter()
                .copied()
                .filter(|file| is_in_directory(&file.path, directory))
                .min_by(|left, right| left.path.cmp(&right.path))
        })
        .next()
    {
        return Some(preferred);
    }
    match rule {
        KeepRule::Oldest => eligible
            .iter()
            .copied()
            .min_by(compare_oldest)
            .or_else(|| eligible.first().copied()),
        KeepRule::Newest => eligible.iter().copied().max_by(compare_oldest),
        KeepRule::ShortestPath => eligible.iter().copied().min_by(|left, right| {
            left.path
                .len()
                .cmp(&right.path.len())
                .then_with(|| left.path.cmp(&right.path))
        }),
        KeepRule::PreferredDirs => eligible
            .iter()
            .copied()
            .min_by(|left, right| left.path.cmp(&right.path)),
        KeepRule::Lexicographic => eligible
            .iter()
            .copied()
            .min_by(|left, right| left.path.cmp(&right.path)),
    }
}

fn compare_oldest(left: &&ScannedFile, right: &&ScannedFile) -> Ordering {
    left.modified_ms
        .unwrap_or(u128::MAX)
        .cmp(&right.modified_ms.unwrap_or(u128::MAX))
        .then_with(|| left.path.cmp(&right.path))
}

fn is_in_directory(path: &str, directory: &std::path::Path) -> bool {
    std::path::Path::new(path).starts_with(directory)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::FileKind;

    fn file(id: &str, path: &str, modified_ms: u128) -> ScannedFile {
        ScannedFile {
            id: id.to_owned(),
            path: path.to_owned(),
            size: 10,
            modified_ms: Some(modified_ms),
            file_id: None,
            signature: None,
            extension_mismatch: false,
        }
    }

    fn group(files: Vec<ScannedFile>) -> DuplicateGroup {
        DuplicateGroup {
            id: "g".to_owned(),
            hash: "h".to_owned(),
            size: 10,
            file_count: files.len(),
            reclaimable_bytes: 10 * (files.len().saturating_sub(1) as u64),
            verified: true,
            kind: FileKind::Other,
            files,
        }
    }

    #[test]
    fn oldest_newest_and_shortest_rules_never_delete_all_copies() {
        let group = group(vec![
            file("b", "/a/long/b.txt", 300),
            file("a", "/c.txt", 100),
            file("d", "/d.txt", 200),
        ]);
        for rule in [
            KeepRule::Oldest,
            KeepRule::Newest,
            KeepRule::ShortestPath,
            KeepRule::Lexicographic,
        ] {
            let deletes = apply_keep_rule(std::slice::from_ref(&group), rule, &[], &[]);
            assert_eq!(deletes.len(), 2);
            let remaining = group
                .files
                .iter()
                .filter(|file| !deletes.contains(&file.id))
                .count();
            assert_eq!(remaining, 1);
        }
    }

    #[test]
    fn protected_file_is_always_kept() {
        let protected = std::env::temp_dir().join("protected");
        let group = group(vec![
            file("protected", protected.join("a.bin").to_str().unwrap(), 300),
            file(
                "other",
                std::env::temp_dir().join("b.bin").to_str().unwrap(),
                100,
            ),
        ]);
        let deletes = apply_keep_rule(
            std::slice::from_ref(&group),
            KeepRule::Oldest,
            &[],
            std::slice::from_ref(&protected),
        );
        assert_eq!(deletes, vec!["other".to_owned()]);
    }

    #[test]
    fn preferred_directory_has_priority_over_keep_rule() {
        let preferred = std::env::temp_dir().join("preferred");
        let group = group(vec![
            file(
                "other",
                std::env::temp_dir().join("a.bin").to_str().unwrap(),
                100,
            ),
            file("preferred", preferred.join("b.bin").to_str().unwrap(), 300),
        ]);
        let deletes = apply_keep_rule(
            std::slice::from_ref(&group),
            KeepRule::Newest,
            &[preferred],
            &[],
        );
        assert_eq!(deletes, vec!["other".to_owned()]);
    }

    #[test]
    fn unverified_groups_are_never_selected_for_cleanup() {
        let mut group = group(vec![file("a", "/a", 1), file("b", "/b", 2)]);
        group.verified = false;
        let deletes = apply_keep_rule(&[group], KeepRule::Lexicographic, &[], &[]);
        assert!(deletes.is_empty());
    }
}
