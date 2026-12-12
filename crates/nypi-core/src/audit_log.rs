//! Finding the audit log's files without touching them: a file for each day, named for its date.
//! Only the Inspector writes the log (`inspector/audit.rs`); what it holds is read through the
//! read model (`read_model/`), which follows each file from where it last stopped.

use std::path::{Path, PathBuf};

/// Audit files of the last `days` days, newest first.
pub fn audit_files(audit_dir: &Path, days: usize) -> std::io::Result<Vec<PathBuf>> {
    let entries = match std::fs::read_dir(audit_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut files = Vec::new();
    for entry in entries {
        let path = entry?.path();
        if path.extension().is_some_and(|x| x == "jsonl") {
            files.push(path);
        }
    }
    // Names are dates (YYYY-MM-DD), so name order is date order.
    files.sort();
    files.reverse();
    files.truncate(days);
    Ok(files)
}
