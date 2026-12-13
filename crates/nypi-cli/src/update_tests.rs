//! `nypi update` end to end (decision D98) against a release server on loopback: a signed
//! manifest, its signature, and an archive holding a stand-in `nypi` that answers `--version`.
//! Nothing here reaches the network.

use std::collections::HashMap;
use std::io::Write;
use std::sync::{Arc, Mutex};

use crate::release::{Keypair, Source, Version};
use nypi_core::config::{Paths, Settings, UpdateMode};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::update::{self, Applied, Options, Updater, Verdict};

const TARGET: &str = "test-target";

/// A release server: files by path, and every path asked for.
#[derive(Clone, Default)]
struct Server {
    files: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    asked: Arc<Mutex<Vec<String>>>,
}

impl Server {
    async fn start(&self) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = self.clone();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let server = server.clone();
                tokio::spawn(async move {
                    let mut head = Vec::new();
                    let mut byte = [0u8; 1];
                    while !head.ends_with(b"\r\n\r\n") && stream.read_exact(&mut byte).await.is_ok() {
                        head.push(byte[0]);
                    }
                    let head = String::from_utf8_lossy(&head).into_owned();
                    let path = head.split_whitespace().nth(1).unwrap_or_default().to_string();
                    let etag_asked = head.lines().find_map(|line| {
                        line.to_ascii_lowercase().starts_with("if-none-match:").then(|| line[14..].trim().to_string())
                    });
                    server.asked.lock().unwrap().push(path.clone());
                    let body = server.files.lock().unwrap().get(&path).cloned();
                    let answer = match body {
                        Some(body) => {
                            let etag = format!("\"{}\"", nypi_mesh::state::sha(&body));
                            if etag_asked.as_deref() == Some(etag.as_str()) {
                                b"HTTP/1.1 304 Not Modified\r\nConnection: close\r\n\r\n".to_vec()
                            } else {
                                let mut answer = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nETag: {etag}\r\nConnection: close\r\n\r\n",
                                    body.len()
                                )
                                .into_bytes();
                                answer.extend_from_slice(&body);
                                answer
                            }
                        }
                        None => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
                    };
                    let _ = stream.write_all(&answer).await;
                });
            }
        });
        base
    }

    fn put(&self, path: &str, bytes: Vec<u8>) {
        self.files.lock().unwrap().insert(path.to_string(), bytes);
    }

    fn asked_for(&self, end: &str) -> bool {
        self.asked.lock().unwrap().iter().any(|path| path.ends_with(end))
    }
}

/// A stand-in `nypi` that says `version` when asked.
fn stub(says: &str) -> Vec<u8> {
    format!("#!/bin/sh\necho 'nypi {says} (test stub)'\n").into_bytes()
}

/// A `.tar.gz` of `(name, bytes)`; a name is written as it is, `..` included.
fn tarball(entries: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut builder = tar::Builder::new(encoder);
    for (name, bytes) in entries {
        let mut header = tar::Header::new_gnu();
        let raw = &mut header.as_gnu_mut().unwrap().name;
        raw[..name.len()].copy_from_slice(name.as_bytes());
        header.set_size(bytes.len() as u64);
        header.set_mode(0o755);
        header.set_entry_type(tar::EntryType::Regular);
        header.set_cksum();
        builder.append(&header, bytes.as_slice()).unwrap();
    }
    builder.into_inner().unwrap().finish().unwrap()
}

/// Publish `version` with `archive` on `server`, signed with `pair`; `signed_sha` stands for the
/// archive's hash in the manifest when given.
fn publish(server: &Server, pair: &Keypair, version: &str, archive: &[u8], signed_sha: Option<&str>) {
    let file = format!("nypi-{version}-{TARGET}.tar.gz");
    let sha = signed_sha.map(str::to_string).unwrap_or_else(|| nypi_mesh::state::sha(archive));
    let manifest = serde_json::to_vec_pretty(&serde_json::json!({
        "version": version, "tag": format!("v{version}"), "publishedAt": "2026-11-20T00:00:00Z",
        "notesUrl": "", "assets": { TARGET: { "file": file, "sha256": sha, "size": archive.len() } },
    }))
    .unwrap();
    let signature = crate::release::sign(&pair.private_pkcs8, &manifest).unwrap().into_bytes();
    for at in ["/latest/download".to_string(), format!("/download/v{version}")] {
        server.put(&format!("{at}/manifest.json"), manifest.clone());
        server.put(&format!("{at}/manifest.json.sig"), signature.clone());
    }
    server.put(&format!("/download/v{version}/{file}"), archive.to_vec());
}

/// A NyPi home with an installed binary that says `old`.
fn home() -> (tempfile::TempDir, Paths) {
    let home = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().to_path_buf() };
    std::fs::create_dir_all(paths.home.join("bin")).unwrap();
    std::fs::write(update::binary(&paths), b"old").unwrap();
    (home, paths)
}

fn updater(paths: &Paths, base: &str, key: &str, current: &str) -> Updater {
    let source = Source::loopback(base).unwrap();
    Updater::with(paths, source, Some(key.to_string()), TARGET, Version::parse(current).unwrap())
}

/// The lock on changing what is installed, as the supervisor takes it.
fn held(paths: &Paths) -> update::Changing {
    update::changing(paths).expect("no other change is under way")
}

fn installed(paths: &Paths) -> Vec<u8> {
    std::fs::read(update::binary(paths)).unwrap()
}

/// The happy path, then a rollback by hand.
#[tokio::test]
async fn a_signed_release_is_checked_and_put_in_place_and_can_be_rolled_back() {
    let pair = crate::release::generate().unwrap();
    let server = Server::default();
    let base = server.start().await;
    publish(&server, &pair, "0.4.1", &tarball(&[("nypi", stub("0.4.1"))]), None);
    let (_home, paths) = home();
    let updater = updater(&paths, &base, &pair.public, "0.4.0");
    let checked = updater.check(false).await.unwrap();
    assert!(checked.newer && checked.latest.version == "0.4.1");
    let applied = updater.apply(&Options::default(), false).await.unwrap();
    assert_eq!(applied, Applied::Swapped { from: "0.4.0".into(), to: "0.4.1".into() });
    assert_eq!(installed(&paths), stub("0.4.1"));
    assert_eq!(std::fs::read(paths.home.join("bin/nypi.prev")).unwrap(), b"old");
    let pending = update::pending(&paths).unwrap();
    assert_eq!((pending.from_version.as_str(), pending.to_version.as_str()), ("0.4.0", "0.4.1"));
    assert!(!paths.home.join("bin/.staging").exists() && !paths.home.join("bin/nypi.new").exists());

    let back = update::rollback(&paths).await.unwrap();
    assert_eq!(back, "0.4.0");
    assert_eq!(installed(&paths), b"old");
    assert!(update::pending(&paths).is_none());
}

/// Every check refuses before the installed binary changes: a signature by another key (before
/// the archive is even fetched), an archive that is not the signed one, a path that leaves the
/// archive, a binary that does not say the version.
#[tokio::test]
async fn nothing_unchecked_replaces_the_installed_binary() {
    let pair = crate::release::generate().unwrap();
    let other = crate::release::generate().unwrap();
    // What is wrong, the archive, the hash the manifest names (None: its own), who signs, what is said.
    type Case<'a> = (&'a str, Vec<u8>, Option<&'a str>, &'a Keypair, &'a str);
    let cases: Vec<Case> = vec![
        ("signed by another key", tarball(&[("nypi", stub("0.4.1"))]), None, &other, "not signed by the release key"),
        ("not the signed archive", tarball(&[("nypi", stub("0.4.1"))]), Some("00"), &pair, "SHA-256"),
        (
            "a path that leaves it",
            tarball(&[("../evil", stub("0.4.1")), ("nypi", stub("0.4.1"))]),
            None,
            &pair,
            "leaves",
        ),
        ("a binary that says another version", tarball(&[("nypi", stub("9.9.9"))]), None, &pair, "not nypi 0.4.1"),
        ("no nypi in it", tarball(&[("README", b"hi".to_vec())]), None, &pair, "holds no nypi"),
    ];
    for (what, archive, signed_sha, signer, said) in cases {
        let server = Server::default();
        let base = server.start().await;
        publish(&server, signer, "0.4.1", &archive, signed_sha);
        let (_home, paths) = home();
        let error = updater(&paths, &base, &pair.public, "0.4.0").apply(&Options::default(), false).await.unwrap_err();
        assert!(format!("{error:#}").contains(said), "{what}: {error:#}");
        assert_eq!(installed(&paths), b"old", "{what}: the installed binary is untouched");
        assert!(update::pending(&paths).is_none() && !paths.home.join("bin/nypi.new").exists(), "{what}");
        if what == "signed by another key" {
            assert!(!server.asked_for(".tar.gz"), "refused before the archive was fetched");
        }
    }
}

/// An older release is not taken unless named.
#[tokio::test]
async fn a_downgrade_needs_the_version_named() {
    let pair = crate::release::generate().unwrap();
    let server = Server::default();
    let base = server.start().await;
    publish(&server, &pair, "0.4.1", &tarball(&[("nypi", stub("0.4.1"))]), None);
    let (_home, paths) = home();
    let updater = updater(&paths, &base, &pair.public, "0.5.0");
    assert_eq!(updater.apply(&Options::default(), false).await.unwrap(), Applied::UpToDate { version: "0.5.0".into() });
    assert_eq!(installed(&paths), b"old");
    let named = Options { version: Some("v0.4.1".into()), ..Default::default() };
    assert!(matches!(updater.apply(&named, false).await.unwrap(), Applied::Swapped { .. }));
    assert_eq!(installed(&paths), stub("0.4.1"));
}

/// The supervisor's verdicts on a pending update: kept once everything stays up; put back when
/// a service stays down past the deadline, the version then blocked for background updates.
#[tokio::test]
async fn the_supervisor_keeps_an_update_that_stays_up_and_puts_back_one_that_does_not() {
    let pair = crate::release::generate().unwrap();
    let server = Server::default();
    let base = server.start().await;
    publish(&server, &pair, "0.4.1", &tarball(&[("nypi", stub("0.4.1"))]), None);
    let (_home, paths) = home();
    let updater = updater(&paths, &base, &pair.public, "0.4.0");
    updater.apply(&Options::default(), false).await.unwrap();
    let pending = update::pending(&paths).unwrap();
    let now = chrono::Utc::now();
    let up = |seconds: u64| Some(std::time::Duration::from_secs(seconds));
    assert_eq!(update::verdict(&pending, now, up(5), false), Verdict::Wait);
    assert_eq!(update::verdict(&pending, now, up(31), false), Verdict::Confirm);
    assert_eq!(update::verdict(&pending, now, None, true), Verdict::RollBack, "a service that keeps stopping");
    let later = now + chrono::Duration::seconds(91);
    assert_eq!(update::verdict(&pending, later, None, false), Verdict::RollBack, "never up within 90 seconds");
    assert_eq!(update::verdict(&pending, now, None, false), Verdict::Wait);

    let said = update::roll_back_failed(&held(&paths), &paths).await.unwrap();
    assert_eq!(said, "Failed: update to v0.4.1 did not stay healthy; rolled back to v0.4.0.");
    assert_eq!(installed(&paths), b"old");
    assert!(update::pending(&paths).is_none());
    assert_eq!(update::state(&paths).blocked_version.as_deref(), Some("0.4.1"));

    // The background check never takes the blocked version again, even in auto mode.
    let mut settings = Settings::default();
    settings.update.mode = UpdateMode::Auto;
    let told = Mutex::new(None);
    let applied = update::background(
        &paths,
        &settings,
        &updater,
        || true,
        async |text: String| {
            *told.lock().unwrap() = Some(text);
        },
    )
    .await;
    assert!(!applied && told.lock().unwrap().is_none());
    assert_eq!(installed(&paths), b"old");

    // A second update that stays up is kept.
    let mut state = update::state(&paths);
    state.blocked_version = None;
    update::save_state(&paths, &state);
    updater.apply(&Options::default(), false).await.unwrap();
    assert!(update::confirm(&held(&paths), &paths).is_some());
    assert!(update::pending(&paths).is_none());
    assert_eq!(update::state(&paths).last_applied.as_deref(), Some("0.4.1"));
}

/// Run the same idle check as the supervisor against a signed fixture release. The installed
/// stub must stay in place until each source of work state can be read again.
#[tokio::test]
async fn unreadable_work_state_defers_an_unattended_update_until_repaired() {
    let pair = crate::release::generate().unwrap();
    let server = Server::default();
    let base = server.start().await;
    publish(&server, &pair, "0.4.1", &tarball(&[("nypi", stub("0.4.1"))]), None);
    let mut settings = Settings::default();
    settings.update.mode = UpdateMode::Auto;
    for source in ["principal", "ledger", "node"] {
        let (_home, paths) = home();
        let file = match source {
            "principal" => paths.principal_status(),
            "ledger" => paths.ledger(),
            _ => paths.node_status(),
        };
        std::fs::create_dir_all(&file).unwrap();
        let client = updater(&paths, &base, &pair.public, "0.4.0");
        let run = || update::background(&paths, &settings, &client, || crate::supervisor::idle(&paths), async |_| {});
        assert!(!run().await, "{source} unavailable: updater replaced its installed binary");
        assert_eq!(installed(&paths), b"old");

        // The next due check must succeed when the original store is healthy or genuinely absent.
        std::fs::remove_dir(file).unwrap();
        let mut state = update::state(&paths);
        state.last_check = None;
        update::save_state(&paths, &state);
        assert!(run().await, "{source} repaired: an idle machine can update");
        assert_eq!(installed(&paths), stub("0.4.1"));
    }
}

/// The background check: told once per version; a relay is told, never updated unasked; an idle
/// machine in auto mode is updated; a busy one waits.
#[tokio::test]
async fn background_checks_tell_once_and_leave_a_relay_alone() {
    let pair = crate::release::generate().unwrap();
    let server = Server::default();
    let base = server.start().await;
    publish(&server, &pair, "0.4.1", &tarball(&[("nypi", stub("0.4.1"))]), None);
    let run = async |settings: &Settings, paths: &Paths, idle: bool| {
        let told = Mutex::new(None);
        let applied = update::background(
            paths,
            settings,
            &updater(paths, &base, &pair.public, "0.4.0"),
            || idle,
            async |text: String| {
                *told.lock().unwrap() = Some(text);
            },
        )
        .await;
        (applied, told.into_inner().unwrap())
    };
    let (_notify_home, notify) = home();
    let settings = Settings::default();
    let (applied, told) = run(&settings, &notify, true).await;
    assert!(!applied);
    assert_eq!(told.as_deref(), Some("NyPi v0.4.1 is available — run nypi update"));
    let mut state = update::state(&notify);
    state.last_check = None;
    update::save_state(&notify, &state);
    assert_eq!(run(&settings, &notify, true).await.1, None, "told once per version");

    let (_relay_home, relay) = home();
    let mut on_relay = Settings::default();
    on_relay.update.mode = UpdateMode::Auto;
    on_relay.relay.enabled = true;
    let (applied, told) = run(&on_relay, &relay, true).await;
    assert!(!applied && told.is_some(), "a relay is told, not updated");
    assert_eq!(installed(&relay), b"old");

    let (_busy_home, busy) = home();
    let mut auto = Settings::default();
    auto.update.mode = UpdateMode::Auto;
    let (applied, _) = run(&auto, &busy, false).await;
    assert!(!applied && installed(&busy) == b"old", "a busy machine waits");
    let (_idle_home, idle) = home();
    let (applied, told) = run(&auto, &idle, true).await;
    assert!(applied && told.is_none(), "an idle machine is updated");
    assert_eq!(installed(&idle), stub("0.4.1"));
    assert!(update::pending(&idle).unwrap().automatic);
}

/// A pending update whose node never came up: the supervisor puts the old binary back, raises
/// an error that goes to the outbox, and ends so it is started again on the old binary.
#[tokio::test]
async fn the_supervisor_rolls_back_an_update_whose_service_stays_down() {
    let pair = crate::release::generate().unwrap();
    let server = Server::default();
    let base = server.start().await;
    publish(&server, &pair, "0.4.1", &tarball(&[("nypi", stub("0.4.1"))]), None);
    let (_home, paths) = home();
    updater(&paths, &base, &pair.public, "0.4.0").apply(&Options::default(), false).await.unwrap();
    let mut pending = update::pending(&paths).unwrap();
    pending.started_at = (chrono::Utc::now() - chrono::Duration::seconds(120)).to_rfc3339();
    update::save_pending(&paths, &pending);
    let wanted = crate::supervisor::Services { node: true, ..Default::default() };
    // The round that sees the machine wake gives no verdict: the update's time ran on while it
    // slept, and a service catching up on its beat has not failed (decision D143).
    let mut woken = crate::supervisor::State::default();
    woken.woke = true;
    let raised = crate::supervisor::watch_update(&paths, &Settings::default(), wanted, &mut woken, &pending).await;
    assert!(raised.is_none() && !woken.exit && update::pending(&paths).is_some(), "no verdict as it wakes");
    assert_eq!(installed(&paths), stub("0.4.1"), "still in place");
    let mut state = crate::supervisor::State::default();
    let raised = crate::supervisor::watch_update(&paths, &Settings::default(), wanted, &mut state, &pending).await;
    let (source, level, text) = raised.expect("an alert");
    assert_eq!((source, level), ("update", nypi_core::inspector::AlertLevel::Error));
    assert!(state.exit, "the supervisor ends, to start again on the old binary");
    assert_eq!(installed(&paths), b"old");
    let notice = nypi_hub::notify::Notice { source, level, text: &text, task: None, shown_in: None };
    nypi_hub::notify::post(&paths, None, notice).await;
    let outbox = std::fs::read_to_string(paths.outbox()).unwrap();
    assert!(outbox.contains("did not stay healthy; rolled back to v0.4.0"), "{outbox}");
}

/// `keygen` writes an owner-only key; `sign` signs a manifest the release key verifies.
#[test]
fn keygen_and_sign_make_a_signature_the_release_key_verifies() {
    let dir = tempfile::tempdir().unwrap();
    let key = dir.path().join("nypi-release.key");
    let public = update::keygen(&key).unwrap();
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(&key).unwrap().permissions().mode() & 0o777, 0o600);
    assert!(update::keygen(&key).is_err(), "never overwritten");
    let manifest = dir.path().join("manifest.json");
    let mut file = std::fs::File::create(&manifest).unwrap();
    file.write_all(br#"{ "version": "0.4.1", "tag": "v0.4.1", "assets": {} }"#).unwrap();
    let signed = update::sign(&manifest, Some(&key)).unwrap();
    let signature = std::fs::read_to_string(signed).unwrap();
    let bytes = std::fs::read(&manifest).unwrap();
    assert_eq!(crate::release::verify(&bytes, &signature, &public).unwrap().version, "0.4.1");
}

/// Decision D99: once an update is in place, what an earlier supervisor left running on the old
/// binary is stopped once, and the update's clock starts again; a supervisor that keeps being
/// started without getting to its rounds puts the old binary back after three starts.
#[tokio::test]
async fn a_new_binary_restarts_what_ran_the_old_one_and_a_supervisor_that_cannot_start_rolls_back() {
    let pair = crate::release::generate().unwrap();
    let server = Server::default();
    let base = server.start().await;
    publish(&server, &pair, "0.4.1", &tarball(&[("nypi", stub("0.4.1"))]), None);
    let (_home, paths) = home();
    updater(&paths, &base, &pair.public, "0.4.0").apply(&Options::default(), false).await.unwrap();
    let mut pending = update::pending(&paths).unwrap();
    pending.started_at = "2026-01-01T00:00:00Z".into();
    update::save_pending(&paths, &pending);

    // A node an earlier supervisor started, on the old binary.
    let mut node = std::process::Command::new("sleep").arg("60").spawn().unwrap();
    let pid = node.id();
    std::thread::spawn(move || node.wait());
    record_node(&paths, pid);
    let old = nypi_core::process_status::Process::of(pid).unwrap();
    let mut state = crate::supervisor::State::default();
    assert!(crate::supervisor::restart_on_new_binary(&paths, &mut state).await);
    assert!(!old.alive(), "the old node was stopped");
    let pending = update::pending(&paths).unwrap();
    assert!(pending.restarted && pending.started_at != "2026-01-01T00:00:00Z", "its clock starts again");
    assert!(!crate::supervisor::restart_on_new_binary(&paths, &mut state).await, "once");

    for start in 1..=crate::supervisor::PENDING_STARTS {
        assert_eq!(crate::supervisor::guard_starts(&paths).await, None, "start {start} is the new binary's to take");
    }
    assert_eq!(update::pending(&paths).unwrap().supervisor_starts, crate::supervisor::PENDING_STARTS);
    // A settings file that does not read never keeps the old binary from being put back, or the
    // user from being told (decision D156).
    std::fs::write(paths.settings(), "{ \"notify\": ").unwrap();
    assert_eq!(crate::supervisor::run(&paths, &paths.home).await.unwrap(), 75, "put back, to start again on it");
    let told = nypi_core::outbox::Outbox::new(paths.outbox()).load();
    assert!(told.iter().any(|notice| notice.text.contains("rolled back to v0.4.0")), "{told:?}");
    assert_eq!(installed(&paths), b"old");
    assert!(update::pending(&paths).is_none());
    assert_eq!(crate::supervisor::guard_starts(&paths).await, None, "nothing pending: nothing to count");
}

/// Decision D99: an automatic update that fails is said once per version; a build without a key
/// checks an unsigned release only when asked to by hand.
#[tokio::test]
async fn a_failed_automatic_update_is_told_and_an_unsigned_check_needs_asking() {
    let pair = crate::release::generate().unwrap();
    let server = Server::default();
    let base = server.start().await;
    publish(&server, &pair, "0.4.1", &tarball(&[("nypi", stub("0.4.1"))]), Some("00"));
    let (_home, paths) = home();
    let mut settings = Settings::default();
    settings.update.mode = UpdateMode::Auto;
    let run = async || {
        let told = Mutex::new(None);
        let updater = updater(&paths, &base, &pair.public, "0.4.0");
        update::background(
            &paths,
            &settings,
            &updater,
            || true,
            async |text: String| {
                *told.lock().unwrap() = Some(text);
            },
        )
        .await;
        told.into_inner().unwrap()
    };
    let told = run().await.expect("told");
    assert!(told.contains("automatic update failed") && told.contains("run nypi update"), "{told}");
    assert_eq!(installed(&paths), b"old");
    let mut state = update::state(&paths);
    state.last_check = None;
    update::save_state(&paths, &state);
    assert_eq!(run().await, None, "once per version");

    let unsigned =
        Updater::with(&paths, Source::loopback(&base).unwrap(), None, TARGET, Version::parse("0.4.0").unwrap());
    let refused = unsigned.check(false).await.unwrap_err();
    assert!(format!("{refused:#}").contains("no release key"), "{refused:#}");
    assert_eq!(unsigned.check(true).await.unwrap().latest.version, "0.4.1", "by hand, with --allow-unsigned");
}

/// A `.tar.gz` of `(name, kind, bytes)`: a link's bytes are its target.
fn tarball_of(entries: &[(&str, tar::EntryType, Vec<u8>)]) -> Vec<u8> {
    let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut builder = tar::Builder::new(encoder);
    for (name, kind, bytes) in entries {
        let mut header = tar::Header::new_gnu();
        let raw = &mut header.as_gnu_mut().unwrap().name;
        raw[..name.len()].copy_from_slice(name.as_bytes());
        header.set_mode(0o755);
        header.set_entry_type(*kind);
        if kind.is_symlink() {
            header.set_link_name(String::from_utf8_lossy(bytes).as_ref()).unwrap();
            header.set_size(0);
            header.set_cksum();
            builder.append(&header, std::io::empty()).unwrap();
        } else {
            header.set_size(bytes.len() as u64);
            header.set_cksum();
            builder.append(&header, bytes.as_slice()).unwrap();
        }
    }
    builder.into_inner().unwrap().finish().unwrap()
}

/// A macOS release's archive (decision D103): `NyPi.app`, whose `nypi` says `says`, with the
/// `._` file a Mac's tar adds for extended attributes.
fn app_tarball(says: &str) -> Vec<u8> {
    use tar::EntryType::{Directory, Regular};
    tarball_of(&[
        ("NyPi.app/", Directory, Vec::new()),
        ("NyPi.app/Contents/", Directory, Vec::new()),
        ("NyPi.app/Contents/Info.plist", Regular, format!("<plist>{says}</plist>").into_bytes()),
        ("NyPi.app/Contents/._Info.plist", Regular, b"attributes".to_vec()),
        ("NyPi.app/Contents/MacOS/NyPiApp", Regular, b"#!/bin/sh\n".to_vec()),
        ("NyPi.app/Contents/MacOS/nypi", Regular, stub(says)),
        ("NyPi.app/Contents/Resources/AppIcon.icns", Regular, b"icns".to_vec()),
    ])
}

fn app(paths: &Paths) -> std::path::PathBuf {
    paths.home.join("Applications/NyPi.app")
}

fn app_says(paths: &Paths) -> String {
    std::fs::read_to_string(app(paths).join("Contents/Info.plist")).unwrap()
}

/// Decision D103: a bundle is unpacked whole and checked, put in place by renames, linked from
/// `~/.nypi/bin/nypi`, kept as `NyPi.app.prev` by the next update, and put back by a rollback.
#[tokio::test]
async fn an_app_release_is_put_in_place_whole_and_can_be_rolled_back() {
    let pair = crate::release::generate().unwrap();
    let server = Server::default();
    let base = server.start().await;
    publish(&server, &pair, "0.4.1", &app_tarball("0.4.1"), None);
    let (_home, paths) = home();
    let applied = updater(&paths, &base, &pair.public, "0.4.0").apply(&Options::default(), false).await.unwrap();
    assert_eq!(applied, Applied::Swapped { from: "0.4.0".into(), to: "0.4.1".into() });
    let program = app(&paths).join("Contents/MacOS/nypi");
    assert_eq!(std::fs::read(&program).unwrap(), stub("0.4.1"));
    assert_eq!(std::fs::read_link(update::binary(&paths)).unwrap(), program, "the binary links to the app's");
    assert_eq!(update::installed_bundle(&paths), Some(app(&paths)));
    assert_eq!(std::fs::read(paths.home.join("bin/nypi.prev")).unwrap(), b"old", "the single binary is kept");
    assert!(!app(&paths).join("Contents/._Info.plist").exists(), "what tar adds for attributes is left out");
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(&program).unwrap().permissions().mode() & 0o777, 0o755);
    let pending = update::pending(&paths).unwrap();
    assert_eq!(pending.bundle.as_deref(), Some(app(&paths).display().to_string().as_str()));
    assert!(!paths.home.join("bin/.staging").exists());
    let leftovers: Vec<_> = std::fs::read_dir(paths.home.join("Applications")).unwrap().flatten().collect();
    assert_eq!(leftovers.len(), 1, "nothing but the app beside it: {leftovers:?}");
    update::confirm(&held(&paths), &paths);

    publish(&server, &pair, "0.4.2", &app_tarball("0.4.2"), None);
    updater(&paths, &base, &pair.public, "0.4.1").apply(&Options::default(), false).await.unwrap();
    assert_eq!(app_says(&paths), "<plist>0.4.2</plist>");
    let prev = paths.home.join("bin/NyPi.app.prev");
    assert_eq!(std::fs::read_to_string(prev.join("Contents/Info.plist")).unwrap(), "<plist>0.4.1</plist>");

    assert_eq!(update::rollback(&paths).await.unwrap(), "0.4.1");
    assert_eq!(app_says(&paths), "<plist>0.4.1</plist>");
    assert!(!prev.exists() && update::pending(&paths).is_none());
    assert_eq!(std::fs::read_link(update::binary(&paths)).unwrap(), program);
    let leftovers: Vec<_> = std::fs::read_dir(paths.home.join("Applications")).unwrap().flatten().collect();
    assert_eq!(leftovers.len(), 1, "the failed app is gone: {leftovers:?}");
}

/// An app archive is refused whole, before the installed app or binary changes: a link in it,
/// a path that leaves it, no `nypi` inside, a `nypi` that says another version.
#[tokio::test]
async fn nothing_unchecked_replaces_the_installed_app() {
    use tar::EntryType::{Regular, Symlink};
    let pair = crate::release::generate().unwrap();
    let plist = || b"<plist/>".to_vec();
    let cases: Vec<(&str, Vec<u8>, &str)> = vec![
        (
            "a link",
            tarball_of(&[
                ("NyPi.app/Contents/MacOS/nypi", Regular, stub("0.4.1")),
                ("NyPi.app/Contents/Frameworks", Symlink, b"/usr/lib".to_vec()),
            ]),
            "has a link",
        ),
        (
            "a path that leaves it",
            tarball_of(&[
                ("NyPi.app/Contents/MacOS/nypi", Regular, stub("0.4.1")),
                ("NyPi.app/../../evil", Regular, plist()),
            ]),
            "leaves",
        ),
        (
            "no nypi inside",
            tarball_of(&[("NyPi.app/Contents/Info.plist", Regular, plist())]),
            "holds no Contents/MacOS/nypi",
        ),
        ("another version", app_tarball("9.9.9"), "not nypi 0.4.1"),
    ];
    for (what, archive, said) in cases {
        let server = Server::default();
        let base = server.start().await;
        publish(&server, &pair, "0.4.1", &archive, None);
        let (_home, paths) = home();
        let error = updater(&paths, &base, &pair.public, "0.4.0").apply(&Options::default(), false).await.unwrap_err();
        assert!(format!("{error:#}").contains(said), "{what}: {error:#}");
        assert_eq!(installed(&paths), b"old", "{what}: the installed binary is untouched");
        assert!(!app(&paths).exists() && update::pending(&paths).is_none(), "{what}");
        assert!(!paths.home.join("bin/.staging").exists(), "{what}");
        assert!(!paths.home.join("evil").exists() && !paths.home.join("bin/evil").exists(), "{what}");
    }
}

/// The supervisor's rollback of an app that did not stay up puts the previous app back and
/// blocks the version; the first app on a machine that ran a single binary goes back to it.
#[tokio::test]
async fn the_supervisor_puts_back_the_previous_app_or_the_binary_before_it() {
    let pair = crate::release::generate().unwrap();
    let server = Server::default();
    let base = server.start().await;
    publish(&server, &pair, "0.4.1", &app_tarball("0.4.1"), None);
    let (_home, paths) = home();
    updater(&paths, &base, &pair.public, "0.4.0").apply(&Options::default(), false).await.unwrap();
    update::confirm(&held(&paths), &paths);
    publish(&server, &pair, "0.4.2", &app_tarball("0.4.2"), None);
    updater(&paths, &base, &pair.public, "0.4.1").apply(&Options::default(), false).await.unwrap();
    assert!(update::can_roll_back(&paths));
    let said = update::roll_back_failed(&held(&paths), &paths).await.unwrap();
    assert_eq!(said, "Failed: update to v0.4.2 did not stay healthy; rolled back to v0.4.1.");
    assert_eq!(app_says(&paths), "<plist>0.4.1</plist>");
    assert_eq!(update::state(&paths).blocked_version.as_deref(), Some("0.4.2"));

    // A release with a single binary is not put over an app: the app would go on running.
    publish(&server, &pair, "0.4.3", &tarball(&[("nypi", stub("0.4.3"))]), None);
    let refused = updater(&paths, &base, &pair.public, "0.4.1").apply(&Options::default(), false).await.unwrap_err();
    assert!(format!("{refused:#}").contains("has no app for it"), "{refused:#}");
    assert_eq!(app_says(&paths), "<plist>0.4.1</plist>");

    let (_first_home, first) = home();
    updater(&first, &base, &pair.public, "0.4.0")
        .apply(&Options { version: Some("0.4.1".into()), ..Default::default() }, false)
        .await
        .unwrap();
    assert!(update::can_roll_back(&first));
    update::roll_back_failed(&held(&first), &first).await.unwrap();
    assert_eq!(installed(&first), b"old", "the single binary is back");
    assert!(!std::fs::symlink_metadata(update::binary(&first)).unwrap().file_type().is_symlink());
    assert!(!app(&first).exists(), "the app that failed is gone");
}

/// What the system's own `tar` packs (as scripts/build-macos-app.sh does: pax headers on a Mac,
/// GNU ones on Linux) unpacks whole, modes kept.
#[test]
fn an_app_packed_by_the_systems_tar_unpacks_whole() {
    let dir = tempfile::tempdir().unwrap();
    let macos = dir.path().join("dist/NyPi.app/Contents/MacOS");
    std::fs::create_dir_all(&macos).unwrap();
    std::fs::create_dir_all(dir.path().join("dist/NyPi.app/Contents/Resources")).unwrap();
    std::fs::write(macos.join("nypi"), stub("0.4.1")).unwrap();
    std::fs::write(dir.path().join("dist/NyPi.app/Contents/Info.plist"), b"<plist/>").unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(macos.join("nypi"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let archive = dir.path().join("app.tar.gz");
    let packed = std::process::Command::new("tar")
        .env("COPYFILE_DISABLE", "1")
        .arg("-C")
        .arg(dir.path().join("dist"))
        .arg("-czf")
        .arg(&archive)
        .arg("NyPi.app")
        .status()
        .unwrap();
    assert!(packed.success());
    let into = dir.path().join("unpacked");
    let unpacked = update::extract(&archive, &into).unwrap();
    assert_eq!(unpacked, update::Unpacked::Bundle(into.join("NyPi.app")));
    let program = into.join("NyPi.app/Contents/MacOS/nypi");
    assert_eq!(std::fs::read(&program).unwrap(), stub("0.4.1"));
    assert_eq!(std::fs::metadata(&program).unwrap().permissions().mode() & 0o777, 0o755);
    assert!(into.join("NyPi.app/Contents/Resources").is_dir());
}

/// `run/node.json` as a running node with `pid` keeps it.
fn record_node(paths: &Paths, pid: u32) {
    let status = crate::node::NodeStatus { pid, connected: true, ..Default::default() };
    nypi_core::process_status::ProcessStatus::at(paths.node_status()).write(&status).unwrap();
}

/// Decision D133: an older release, as validly signed as ever, answered for the version asked
/// for (or as the latest) puts nothing in place: not in the background, not for the hub, and not
/// by hand. Going back is the user's, on the machine, by naming the version.
#[tokio::test]
async fn an_older_signed_release_is_never_replayed_as_the_one_asked_for() {
    let pair = crate::release::generate().unwrap();
    let server = Server::default();
    let base = server.start().await;
    publish(&server, &pair, "0.4.1", &tarball(&[("nypi", stub("0.4.1"))]), None);
    // The server answers for 0.6.0 with 0.4.1's manifest and signature.
    for file in ["manifest.json", "manifest.json.sig"] {
        let old = server.files.lock().unwrap()[&format!("/download/v0.4.1/{file}")].clone();
        server.put(&format!("/download/v0.6.0/{file}"), old);
    }
    let (_home, paths) = home();
    let updater = updater(&paths, &base, &pair.public, "0.5.0");
    let named =
        |version: &str, newer_only: bool| Options { version: Some(version.into()), newer_only, ..Default::default() };
    for (newer_only, automatic) in [(false, false), (true, false), (false, true)] {
        let error = updater.apply(&named("0.6.0", newer_only), automatic).await.unwrap_err();
        assert!(format!("{error:#}").contains("manifest of 0.4.1, not of 0.6.0"), "{error:#}");
    }

    // The older version named as itself, by the supervisor or the hub.
    for (newer_only, automatic) in [(true, false), (false, true)] {
        let error = updater.apply(&named("0.4.1", newer_only), automatic).await.unwrap_err();
        assert!(format!("{error:#}").contains("0.4.1 is older than 0.5.0"), "{error:#}");
    }
    // In auto mode, whose last check had said 0.6.0: the version it names is replayed too.
    let mut settings = Settings::default();
    settings.update.mode = UpdateMode::Auto;
    let etag =
        format!("\"{}\"", nypi_mesh::state::sha(&server.files.lock().unwrap()["/latest/download/manifest.json"]));
    let state = update::State { etag: Some(etag), latest: Some("0.6.0".into()), ..Default::default() };
    update::save_state(&paths, &state);
    let told = Mutex::new(None);
    let tell = async |text: String| *told.lock().unwrap() = Some(text);
    assert!(!update::background(&paths, &settings, &updater, || true, tell).await);
    assert!(told.into_inner().unwrap().unwrap().contains("not of 0.6.0"));
    assert!(!server.asked_for(".tar.gz"), "no archive was even fetched");
    assert_eq!(installed(&paths), b"old");
    assert!(update::pending(&paths).is_none());

    // The same version again, carried by the hub, is nothing to do.
    publish(&server, &pair, "0.5.0", &tarball(&[("nypi", stub("0.5.0"))]), None);
    let same = updater.apply(&named("0.5.0", true), false).await.unwrap();
    assert_eq!(same, Applied::UpToDate { version: "0.5.0".into() });

    // A version that is more than one is refused before anything is asked for.
    server.asked.lock().unwrap().clear();
    for bad in ["../../evil", "0.4.1-/../../x", "0.4.1-..", "latest"] {
        assert!(updater.apply(&named(bad, false), false).await.is_err(), "{bad}");
    }
    assert!(server.asked.lock().unwrap().is_empty());
}

/// Decision D133: a manifest that never ends is dropped at its limit, not read into memory, and
/// an archive signed as larger than any release is not fetched.
#[tokio::test]
async fn an_endless_manifest_and_a_huge_archive_are_given_up() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let sent = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counting = sent.clone();
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut head = [0u8; 1024];
        let _ = stream.read(&mut head).await;
        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n").await;
        // Without an end, until the reader goes.
        while stream.write_all(&[b' '; 64 * 1024]).await.is_ok() {
            counting.fetch_add(64 * 1024, std::sync::atomic::Ordering::Relaxed);
        }
    });
    let pair = crate::release::generate().unwrap();
    let (_home, paths) = home();
    let checking = updater(&paths, &base, &pair.public, "0.4.0");
    let error = tokio::time::timeout(std::time::Duration::from_secs(20), checking.check(false)).await.unwrap();
    assert!(format!("{:#}", error.unwrap_err()).contains("too large"));
    let sent = sent.load(std::sync::atomic::Ordering::Relaxed);
    assert!(sent < 64 << 20, "given up near the limit, not after {sent} bytes");

    let server = Server::default();
    let base = server.start().await;
    let manifest = serde_json::to_vec(&serde_json::json!({
        "version": "0.4.1", "tag": "v0.4.1",
        "assets": { TARGET: { "file": "a.tar.gz", "sha256": "ab", "size": 1u64 << 40 } },
    }))
    .unwrap();
    let signature = crate::release::sign(&pair.private_pkcs8, &manifest).unwrap().into_bytes();
    server.put("/latest/download/manifest.json", manifest);
    server.put("/latest/download/manifest.json.sig", signature);
    let refused = updater(&paths, &base, &pair.public, "0.4.0").apply(&Options::default(), false).await.unwrap_err();
    assert!(format!("{refused:#}").contains("more than any release"), "{refused:#}");
    assert!(!server.asked_for(".tar.gz") && installed(&paths) == b"old");
}

/// Decision D133: what an archive unpacks to has a limit, whatever it weighs packed, and what is
/// left out of it counts.
#[test]
fn an_archive_that_unpacks_without_end_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("a.tar.gz");
    let zeros = vec![0u8; 4 << 20];
    for name in ["nypi", "README"] {
        let packed = tarball(&[(name, zeros.clone()), ("NyPi.app/x", b"x".to_vec())]);
        assert!(packed.len() < 100_000, "small packed: {}", packed.len());
        std::fs::write(&archive, packed).unwrap();
        let error = update::extract_within(&archive, &dir.path().join(name), 1 << 20).unwrap_err();
        assert!(error.contains("unpacks to more") || error.contains("does not read"), "{name}: {error}");
        let whole: u64 = std::fs::metadata(dir.path().join(name).join("nypi")).map_or(0, |meta| meta.len());
        assert!(whole <= 1 << 20, "{name}: {whole} bytes written");
    }
}

/// Decision D133: one change of what is installed at a time, and what a killed update left in
/// the staging folder does not stay.
#[tokio::test]
async fn one_change_of_what_is_installed_at_a_time() {
    let pair = crate::release::generate().unwrap();
    let server = Server::default();
    let base = server.start().await;
    publish(&server, &pair, "0.4.1", &tarball(&[("nypi", stub("0.4.1"))]), None);
    let (_home, paths) = home();
    let updater = updater(&paths, &base, &pair.public, "0.4.0");
    std::fs::create_dir_all(paths.home.join("bin/.staging/left.unpacked")).unwrap();
    let other = held(&paths);
    let busy = updater.apply(&Options::default(), false).await.unwrap_err();
    assert!(format!("{busy:#}").contains("under way on this machine"), "{busy:#}");
    assert!(update::rollback(&paths).await.is_err(), "nor a rollback");
    let mut state = crate::supervisor::State::default();
    let pending = update::Pending::default();
    update::save_pending(&paths, &pending);
    assert!(!crate::supervisor::restart_on_new_binary(&paths, &mut state).await, "left to the next round");
    let wanted = crate::supervisor::Services { node: true, ..Default::default() };
    let late = update::Pending { started_at: "2026-01-01T00:00:00Z".into(), ..Default::default() };
    update::save_pending(&paths, &late);
    let raised = crate::supervisor::watch_update(&paths, &Settings::default(), wanted, &mut state, &late).await;
    assert!(raised.is_none() && update::pending(&paths) == Some(late), "nor a verdict");
    drop(other);
    update::clear_pending(&paths);
    updater.apply(&Options::default(), false).await.unwrap();
    assert!(!paths.home.join("bin/.staging").exists());
}

/// Decision D133: an update over one that is not confirmed yet keeps the version that held, so a
/// rollback goes back to it and not to the one nobody saw stay up. A binary and an app alike.
#[tokio::test]
async fn an_unconfirmed_update_never_becomes_the_version_to_go_back_to() {
    let pair = crate::release::generate().unwrap();
    let server = Server::default();
    let base = server.start().await;
    publish(&server, &pair, "0.4.1", &tarball(&[("nypi", stub("0.4.1"))]), None);
    let (_home, paths) = home();
    updater(&paths, &base, &pair.public, "0.4.0").apply(&Options::default(), false).await.unwrap();
    publish(&server, &pair, "0.4.2", &tarball(&[("nypi", stub("0.4.2"))]), None);
    updater(&paths, &base, &pair.public, "0.4.1").apply(&Options::default(), false).await.unwrap();
    assert_eq!(installed(&paths), stub("0.4.2"));
    let pending = update::pending(&paths).unwrap();
    assert_eq!((pending.from_version.as_str(), pending.to_version.as_str()), ("0.4.0", "0.4.2"));
    assert_eq!(update::rollback(&paths).await.unwrap(), "0.4.0");
    assert_eq!(installed(&paths), b"old");

    let (_app_home, mac) = home();
    publish(&server, &pair, "0.4.1", &app_tarball("0.4.1"), None);
    updater(&mac, &base, &pair.public, "0.4.0").apply(&Options::default(), false).await.unwrap();
    update::confirm(&held(&mac), &mac);
    for version in ["0.4.2", "0.4.3"] {
        publish(&server, &pair, version, &app_tarball(version), None);
        updater(&mac, &base, &pair.public, "0.4.1").apply(&Options::default(), false).await.unwrap();
        assert_eq!(app_says(&mac), format!("<plist>{version}</plist>"));
    }
    let leftovers: Vec<_> = std::fs::read_dir(mac.home.join("Applications")).unwrap().flatten().collect();
    assert_eq!(leftovers.len(), 1, "the unconfirmed app is gone: {leftovers:?}");
    let said = update::roll_back_failed(&held(&mac), &mac).await.unwrap();
    assert!(said.contains("rolled back to v0.4.1"), "{said}");
    assert_eq!(app_says(&mac), "<plist>0.4.1</plist>");
}

/// Decision D133: after `nypi update rollback` the pending note is gone, and the supervisor
/// started on the old binary still stops, once, what a killed supervisor left running on the
/// version that went; the app that was put back (or went) is named for a running NyPi.app.
#[tokio::test]
async fn a_rollback_restarts_what_ran_the_version_that_went() {
    let pair = crate::release::generate().unwrap();
    let server = Server::default();
    let base = server.start().await;
    publish(&server, &pair, "0.4.1", &tarball(&[("nypi", stub("0.4.1"))]), None);
    let (_home, paths) = home();
    updater(&paths, &base, &pair.public, "0.4.0").apply(&Options::default(), false).await.unwrap();
    let mut state = crate::supervisor::State::default();
    assert!(crate::supervisor::restart_on_new_binary(&paths, &mut state).await, "onto the new binary");
    update::rollback(&paths).await.unwrap();
    assert!(update::pending(&paths).is_none() && update::must_restart(&paths));

    let mut node = std::process::Command::new("sleep").arg("60").spawn().unwrap();
    let pid = node.id();
    std::thread::spawn(move || node.wait());
    record_node(&paths, pid);
    let running = nypi_core::process_status::Process::of(pid).unwrap();
    let mut next = crate::supervisor::State::default();
    assert!(crate::supervisor::restart_on_new_binary(&paths, &mut next).await);
    assert!(!running.alive(), "the failed version's node was stopped");
    assert!(!update::must_restart(&paths));
    assert!(!crate::supervisor::restart_on_new_binary(&paths, &mut next).await, "once");
    assert!(update::rollback(&paths).await.is_err(), "nothing more to go back to");
    assert!(!update::must_restart(&paths), "and nothing to restart for it");

    let (_app_home, mac) = home();
    publish(&server, &pair, "0.4.1", &app_tarball("0.4.1"), None);
    updater(&mac, &base, &pair.public, "0.4.0").apply(&Options::default(), false).await.unwrap();
    update::confirm(&held(&mac), &mac);
    publish(&server, &pair, "0.4.2", &app_tarball("0.4.2"), None);
    updater(&mac, &base, &pair.public, "0.4.1").apply(&Options::default(), false).await.unwrap();
    assert_eq!(update::restore_previous(&held(&mac), &mac).unwrap(), update::App::Restored(app(&mac)));
    assert_eq!(update::restore_previous(&held(&mac), &mac).unwrap(), update::App::Gone, "the binary before any app");
}
