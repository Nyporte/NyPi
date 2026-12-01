//! Embeds the board's page (`assets/board/`, built by `scripts/build-board.sh` from
//! `crates/nypi-board-ui`) into the binary, so `nypi board` is one file. Without a built page the
//! table is empty and the board serves its API with a note on how to build the page.
//!
//! It also names the build (decision D98): `NYPI_TARGET`, the target triple, which picks a
//! release's archive for this machine, and `NYPI_GIT_SHA`, the commit, for `nypi --version`.

use std::path::Path;

fn main() {
    let target = std::env::var("TARGET").unwrap_or_else(|_| "unknown".into());
    println!("cargo:rustc-env=NYPI_TARGET={target}");
    let sha = git(&["rev-parse", "--short", "HEAD"]).filter(|sha| !sha.is_empty()).unwrap_or_else(|| "unknown".into());
    println!("cargo:rustc-env=NYPI_GIT_SHA={sha}");
    watch_commits();
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets").join("board");
    println!("cargo:rerun-if-changed={}", dir.display());
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .map(|entries| {
            entries
                .filter_map(|e| e.ok())
                .filter(|e| e.path().is_file())
                .filter_map(|e| e.file_name().into_string().ok())
                .filter(|n| !n.starts_with('.'))
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    let mut table = String::from("pub static ASSETS: &[(&str, &[u8])] = &[\n");
    for name in names {
        let path = dir.join(&name);
        println!("cargo:rerun-if-changed={}", path.display());
        table.push_str(&format!("    ({name:?}, include_bytes!({:?})),\n", path.display().to_string()));
    }
    table.push_str("];\n");
    let out = Path::new(&std::env::var("OUT_DIR").expect("OUT_DIR")).join("board_assets.rs");
    std::fs::write(out, table).expect("write the board's asset table");
}

/// What `git <arguments>` prints, run in this package; None without git or a repository.
fn git(arguments: &[&str]) -> Option<String> {
    let out = std::process::Command::new("git")
        .args(arguments)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .ok()
        .filter(|out| out.status.success())?;
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Run this script again whenever a commit is made or checked out, so `NYPI_GIT_SHA` names it.
/// `HEAD` changes only on a checkout; a commit moves the branch it names (a loose ref, or
/// `packed-refs` once packed). Git says where they are, which also covers a worktree, whose
/// `.git` is a file and whose branches live in the main repository. Only files that exist are
/// named: cargo runs a script again on every build while a file it watches is missing.
fn watch_commits() {
    let Some(dirs) = git(&["rev-parse", "--git-dir", "--git-common-dir"]) else { return };
    let mut dirs = dirs.lines().map(|dir| Path::new(env!("CARGO_MANIFEST_DIR")).join(dir.trim()));
    let (Some(git_dir), Some(common)) = (dirs.next(), dirs.next()) else { return };
    let head = git_dir.join("HEAD");
    watch(&head);
    // A detached HEAD holds the commit itself and names no branch.
    if let Some(branch) = std::fs::read_to_string(&head)
        .ok()
        .and_then(|text| text.trim().strip_prefix("ref:").map(|name| name.trim().to_string()))
    {
        watch(&git_dir.join(&branch));
        if common.canonicalize().ok() != git_dir.canonicalize().ok() {
            watch(&common.join(&branch));
        }
    }
    watch(&common.join("packed-refs"));
}

fn watch(path: &Path) {
    if path.is_file() {
        println!("cargo:rerun-if-changed={}", path.display());
    }
}
