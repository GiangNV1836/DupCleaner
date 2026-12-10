use dupcleaner_core::{scan, ScanOptions};
use std::path::PathBuf;
use std::time::Instant;

fn main() {
    let Some(root) = std::env::args_os().nth(1).map(PathBuf::from) else {
        eprintln!("Usage: cargo run -p dupcleaner-core --example scan_bench -- <directory>");
        std::process::exit(2);
    };
    let started = Instant::now();
    let mut enumeration_time = None;
    let mut verification_start = None;
    let result = scan(
        &ScanOptions {
            roots: vec![root],
            ..ScanOptions::default()
        },
        |progress| {
            if progress.phase == "compare" && enumeration_time.is_none() {
                enumeration_time = Some(started.elapsed());
            }
            if progress.phase == "verify" && verification_start.is_none() {
                verification_start = Some(started.elapsed());
            }
        },
    );
    let elapsed = started.elapsed();
    let enumeration_time = enumeration_time.unwrap_or(elapsed);
    let verification_start = verification_start.unwrap_or(elapsed);
    let files_per_second = result.files_scanned as f64 / elapsed.as_secs_f64().max(0.001);
    println!("files_scanned={}", result.files_scanned);
    println!("bytes_scanned={}", result.bytes_scanned);
    println!("duplicate_groups={}", result.duplicate_groups);
    println!("duplicate_files={}", result.duplicate_files);
    println!("reclaimable_bytes={}", result.reclaimable_bytes);
    println!("elapsed_ms={}", elapsed.as_millis());
    println!("enumeration_ms={}", enumeration_time.as_millis());
    println!(
        "compare_and_verify_ms={}",
        elapsed.saturating_sub(enumeration_time).as_millis()
    );
    println!(
        "hash_ms={}",
        verification_start
            .saturating_sub(enumeration_time)
            .as_millis()
    );
    println!(
        "verify_finalize_ms={}",
        elapsed.saturating_sub(verification_start).as_millis()
    );
    println!("files_per_second={files_per_second:.0}");
    println!("errors={}", result.errors.len());
    for error in result.errors.iter().take(10) {
        eprintln!("{error}");
    }
}
