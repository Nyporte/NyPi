//! Exercise the CLI entry point, device-side adapter and HTTP Fabric with an offline app-server.
#![cfg(unix)]

use serde_json::json;
use std::{fs, os::unix::fs::PermissionsExt, process::Command};

#[test]
fn check_codex_uses_app_server_and_records_its_result() {
    let home = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let executable = work.path().join("mock-codex");
    fs::write(&executable, include_str!("fixtures/codex.py")).unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
    let config = json!({"sandbox":"off","tasks":{"codex":{"binary":executable}}});
    fs::write(home.path().join("settings.json"), config.to_string()).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_nypi"))
        .current_dir(work.path())
        .env("NYPI_HOME", home.path())
        .args(["acp", "check", "codex", "--full"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    let log = fs::read_to_string(home.path().join("run/harness-checks.jsonl")).unwrap();
    let check: serde_json::Value = serde_json::from_str(log.trim()).unwrap();
    assert_eq!(check["agent"], "codex");
    assert_eq!(check["passed"], true);
}
