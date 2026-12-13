//! Verify a notice receipt through the CLI when the receiving terminal has already disconnected.
#![cfg(unix)]

use nypi_core::{config::Paths, inspector::AlertLevel, outbox::Outbox};
use std::{
    os::fd::OwnedFd,
    os::unix::net::UnixStream,
    process::{Command, Stdio},
};

/// Only a successful display may take a pending notice off the next terminal's list.
#[test]
fn a_disconnected_output_leaves_the_notice_for_the_next_terminal() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().into() };
    let outbox = Outbox::new(paths.outbox());
    outbox.queue(AlertLevel::Notice, "scheduler", "Fixture reminder", None).unwrap();
    let command = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_nypi"));
        command
            .arg("notices")
            .current_dir(work.path())
            .env_clear()
            .env("HOME", home.path())
            .env("NYPI_HOME", home.path());
        command
    };

    // The child can write to this descriptor but its terminal has already gone away.
    let (reader, writer) = UnixStream::pair().unwrap();
    drop(reader);
    let first = command().stdout(Stdio::from(OwnedFd::from(writer))).stderr(Stdio::null()).status().unwrap();
    assert!(!first.success(), "the terminal could not accept this notice");
    assert!(outbox.try_load().unwrap()[0].seen_by.is_none());

    let second = command().output().unwrap();
    assert!(second.status.success());
    assert!(String::from_utf8(second.stdout).unwrap().contains("Fixture reminder"));
    assert_eq!(outbox.try_load().unwrap()[0].seen_by.as_deref(), Some("nypi notices"));
}
