//! Finding the audit log's files without touching them: a file for each day, named for its date.
//! Only the Inspector writes the log (`inspector/audit.rs`); what it holds is read through the
//! read model (`read_model/`), which follows each file from where it last stopped.

use std::path::{Path, PathBuf};

/// Audit files of the last `days` days, newest first.
pub fn audit_files(audit_dir: &Path, days: usize) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(audit_dir)
        .map(|entries| {
            entries
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
                .collect()
        })
        .unwrap_or_default();
    // Names are dates (YYYY-MM-DD), so name order is date order.
    files.sort();
    files.reverse();
    files.truncate(days);
    files
}
