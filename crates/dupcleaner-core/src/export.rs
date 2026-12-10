use crate::store::{GroupQuery, GroupSort, Store, StoreResult};
use serde::{Deserialize, Serialize};
use std::io::{self, Write};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ExportFormat {
    Csv,
    Json,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ExportRow<'a> {
    group_id: &'a str,
    hash: &'a str,
    size: u64,
    file_count: usize,
    reclaimable_bytes: u64,
    verified: bool,
    file_id: &'a str,
    path: &'a str,
    modified_ms: Option<u128>,
    signature: Option<&'a str>,
    extension_mismatch: bool,
}

pub fn export_groups(
    store: &Store,
    format: ExportFormat,
    mut writer: impl Write,
) -> StoreResult<usize> {
    if format == ExportFormat::Csv {
        writer.write_all(b"groupId,hash,size,fileCount,reclaimableBytes,verified,fileId,path,modifiedMs,signature,extensionMismatch\r\n")?;
    } else {
        writer.write_all(b"[")?;
    }

    let mut group_page = 0;
    let mut exported = 0;
    loop {
        let groups = store.get_groups(&GroupQuery {
            page: group_page,
            page_size: 200,
            sort: GroupSort::Name,
            ..GroupQuery::default()
        })?;
        if groups.groups.is_empty() {
            break;
        }
        for group in &groups.groups {
            let mut file_page = 0;
            loop {
                let files = store.get_group_files(&group.id, file_page, 200)?;
                if files.files.is_empty() {
                    break;
                }
                for file in &files.files {
                    let row = ExportRow {
                        group_id: &group.id,
                        hash: &group.hash,
                        size: group.size,
                        file_count: group.file_count,
                        reclaimable_bytes: group.reclaimable_bytes,
                        verified: group.verified,
                        file_id: &file.id,
                        path: &file.path,
                        modified_ms: file.modified_ms,
                        signature: file.signature.as_deref(),
                        extension_mismatch: file.extension_mismatch,
                    };
                    match format {
                        ExportFormat::Csv => write_csv_row(
                            &mut writer,
                            &[
                                row.group_id.to_owned(),
                                row.hash.to_owned(),
                                row.size.to_string(),
                                row.file_count.to_string(),
                                row.reclaimable_bytes.to_string(),
                                row.verified.to_string(),
                                row.file_id.to_owned(),
                                row.path.to_owned(),
                                row.modified_ms
                                    .map(|value| value.to_string())
                                    .unwrap_or_default(),
                                row.signature.unwrap_or_default().to_owned(),
                                row.extension_mismatch.to_string(),
                            ],
                        )?,
                        ExportFormat::Json => {
                            if exported > 0 {
                                writer.write_all(b",")?;
                            }
                            serde_json::to_writer(&mut writer, &row)?;
                        }
                    }
                    exported += 1;
                }
                if (files.page + 1) * files.page_size >= files.total {
                    break;
                }
                file_page += 1;
            }
        }
        if (groups.page + 1) * groups.page_size >= groups.total {
            break;
        }
        group_page += 1;
    }
    if format == ExportFormat::Json {
        writer.write_all(b"]")?;
    }
    writer.flush()?;
    Ok(exported)
}

fn write_csv_row(writer: &mut impl Write, fields: &[String]) -> io::Result<()> {
    for (index, field) in fields.iter().enumerate() {
        if index > 0 {
            writer.write_all(b",")?;
        }
        let escaped = field.replace('"', "\"\"");
        if field
            .bytes()
            .any(|byte| matches!(byte, b',' | b'"' | b'\r' | b'\n'))
        {
            write!(writer, "\"{escaped}\"")?;
        } else {
            writer.write_all(field.as_bytes())?;
        }
    }
    writer.write_all(b"\r\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::{scan, ScanOptions};
    use std::fs;

    fn store_with_duplicates(directory: &std::path::Path) -> Store {
        fs::write(directory.join("first,\"file\".txt"), b"same bytes").unwrap();
        fs::write(directory.join("second.txt"), b"same bytes").unwrap();
        let result = scan(
            &ScanOptions {
                roots: vec![directory.to_path_buf()],
                ..ScanOptions::default()
            },
            |_| {},
        );
        let database = directory.join("cache.db");
        let mut store = Store::open(database).unwrap();
        store.save_scan(&result).unwrap();
        store
    }

    #[test]
    fn exports_all_group_files_as_valid_json_and_escaped_csv() {
        let directory = tempfile::tempdir().unwrap();
        let store = store_with_duplicates(directory.path());

        let mut json = Vec::new();
        assert_eq!(
            export_groups(&store, ExportFormat::Json, &mut json).unwrap(),
            2
        );
        let rows: Vec<serde_json::Value> = serde_json::from_slice(&json).unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|row| row["verified"] == true));

        let mut csv = Vec::new();
        assert_eq!(
            export_groups(&store, ExportFormat::Csv, &mut csv).unwrap(),
            2
        );
        let csv = String::from_utf8(csv).unwrap();
        assert!(csv.contains("first,\"\"file\"\".txt"));
        assert_eq!(csv.lines().count(), 3);
    }
}
