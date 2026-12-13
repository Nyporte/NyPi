//! Moving the hub (decision D95), over loopback with several NyPi homes and a relay: a planned
//! move carries the state and leaves the old hub a node; a failed one changes nothing; a forced
//! takeover makes the old hub step down when it comes back, by the relay's word or a node's;
//! and the relay holds to one hub by its epochs.

use nypi_ai::providers::faux::FauxProvider;
use nypi_core::config::RelaySettings;
use nypi_node::identity::Identity;
use nypi_vault::secrets::{Handle, SecretStore};

use super::network_tests::{home_with, node_instance, register, serve, start_relay, until};
use super::tests::routed;
use super::*;
use nypi_mesh::direct::Directions;
use nypi_mesh::instance::{Instance, Mode};
use nypi_mesh::pairing::{self, Purpose, Trust, Way};
use nypi_mesh::reach::{self, Reach};
use nypi_mesh::standby::{self, Said};

const SECRET: &str = "sk-moved-0123456789abcdef";

/// A hub's service on `paths`, linked to the relay at `entry`: its end, its stop, its register of
/// nodes, and its direct address.
async fn run_hub(
    paths: &Paths,
    entry: Option<&str>,
) -> (tokio::task::JoinHandle<Ended>, CancellationToken, Arc<crate::nodes::Nodes>, String, tempfile::TempDir) {
    let work = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let nodes = crate::nodes::Nodes::open(paths);
    let shutdown = CancellationToken::new();
    let faux = FauxProvider::new(vec![]);
    let socket = paths.home.join("d.sock");
    let _ = std::fs::remove_file(&socket);
    let network = Network {
        listeners: vec![listener],
        directions: Directions::fixed(vec![address.clone()], vec![address.clone()]),
        lan: None,
        entry: entry.map(str::to_string),
        follow_entry: false,
        public_address: None,
        port_mapping: false,
        board: None,
        admin: Default::default(),
    };
    let daemon = tokio::spawn(serve_hub(
        routed(&paths.home, work.path(), &faux, &nodes),
        UnixListener::bind(&socket).unwrap(),
        shutdown.clone(),
        None,
        Some(nodes.clone()),
        network,
    ));
    (daemon, shutdown, nodes, address, work)
}

/// A hub home with things worth carrying: a session, a vault note, goals, the ledger, and a
/// secret, with standby copies sent often.
fn hub_home(entry: &str) -> (tempfile::TempDir, Paths) {
    let settings = format!(
        r#"{{ "sandbox": "off", "envFiles": [], "entry": "{entry}", "hub": {{ "standbyMinutes": 0.005, "handoverWaitSeconds": 1, "forceAfterSeconds": 0 }} }}"#
    );
    let (home, paths) = home_with(&settings);
    let mut instance = Instance::new_hub(&paths, "mini").unwrap();
    instance.epoch = 1;
    instance.save(&paths).unwrap();
    let write = |path: &str, text: &str| {
        let file = paths.home.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    };
    write("chat/turns.jsonl", "{\"turn\":1}\n");
    write("vault/10-projects/site/plan.md", "# Ship the site\n");
    write("goals.md", "- ship the site\n");
    write("ledger.jsonl", "{\"event\":\"created\"}\n");
    let store = SecretStore::open(&paths.home).unwrap();
    store.set(&Handle::parse("cred://shop/key").unwrap(), SECRET).unwrap();
    (home, paths)
}

/// Turn on the inbound webhook at `paths`, on a free port of loopback: where it listens.
fn with_webhook(paths: &Paths) -> std::net::SocketAddr {
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    let mut settings: Value = serde_json::from_slice(&std::fs::read(paths.settings()).unwrap()).unwrap();
    settings["channels"] = json!({ "webhook": { "enabled": true, "listen": free.to_string() } });
    std::fs::write(paths.settings(), settings.to_string()).unwrap();
    let store = SecretStore::open(&paths.home).unwrap();
    store.set(&Handle::parse("cred://channels/webhook").unwrap(), "a-long-enough-webhook-secret").unwrap();
    free
}

/// Join `name` to the hub at `address` with an invite as `trust`.
async fn joined(hub: &Paths, address: &str, entry: &str, name: &str, trust: Trust) -> (tempfile::TempDir, Paths) {
    let (home, paths) = home_with(&format!(r#"{{ "sandbox": "off", "envFiles": [], "entry": "{entry}" }}"#));
    let code = pairing::invite(hub, name, trust, chrono::Duration::hours(1)).unwrap();
    let ways = [Way::Direct(address.to_string())];
    let joined = pairing::join(&paths, &ways, name, Some(&code), &format!("i-{name}"), |_| {}).await.unwrap();
    node_instance(&paths, &joined);
    // As on the CLI, the local instance id is the one presented while joining.
    let mut instance = Instance::load(&paths).unwrap();
    instance.instance_id = format!("i-{name}");
    instance.save(&paths).unwrap();
    (home, paths)
}

/// The standby copy has the hub's goals, by its manifest (written once the batch is applied).
fn has_copy(paths: &Paths) -> bool {
    nypi_mesh::state::Standby::at(paths).manifest().unwrap().files.contains_key("goals.md")
        && read(paths, "standby/home/goals.md") == "- ship the site\n"
}

fn read(paths: &Paths, path: &str) -> String {
    std::fs::read_to_string(paths.home.join(path)).unwrap_or_default()
}

/// Every file under `dir`, read as text.
fn all_text(dir: &Path) -> String {
    let mut text = String::new();
    let Ok(entries) = std::fs::read_dir(dir) else { return text };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            text.push_str(&all_text(&path));
        } else if let Ok(bytes) = std::fs::read(&path) {
            text.push_str(&String::from_utf8_lossy(&bytes));
        }
    }
    text
}

/// A planned move: the copy is kept current on the personal node and never sent to an
/// exec-only one; `nypi hub here` carries sessions, the vault, the ledger, goals, the secret
/// store with its key, and the hub key; the old hub stops its work before the last difference and
/// is a node at epoch 2 after; the new hub registers at the relay at epoch 2; and the other
/// machines reach it without joining again.
#[tokio::test]
async fn a_planned_move_carries_the_state_and_leaves_one_hub() {
    let (relay, entry, _relay_home) = start_relay(RelaySettings { trust_proxy: false, ..Default::default() }).await;
    let (_mini_home, mini) = hub_home(&entry);
    let webhook = with_webhook(&mini);
    let fingerprint = Instance::load(&mini).unwrap().hub_fingerprint;
    let (old, _stop_old, old_nodes, address, _work) = run_hub(&mini, Some(&entry)).await;
    until("the hub registered at epoch 1", || relay.has_hub() && relay.state().epoch == 1).await;
    until("the webhook listens", || std::net::TcpStream::connect(webhook).is_ok()).await;
    let (_laptop_home, laptop) = joined(&mini, &address, &entry, "laptop", Trust::Personal).await;
    let (_vps_home, vps) = joined(&mini, &address, &entry, "vps", Trust::ExecOnly).await;
    let reach = Reach::on(None);
    serve(&laptop, reach.clone());
    serve(&vps, reach.clone());
    until("the laptop's standby copy", || has_copy(&laptop)).await;
    until("the vps linked", || old_nodes.get("vps").is_some()).await;
    assert!(!vps.standby().exists(), "an exec-only node never gets a copy");
    let asked = pairing::link(&vps, &fingerprint, &[Way::Direct(address.clone())], Purpose::Standby, 1).await;
    assert!(asked.unwrap_err().to_string().contains("exec-only"));

    // Something new after the last copy: it comes with the last difference.
    std::fs::write(mini.home.join("goals.md"), "- ship the site\n- move the hub\n").unwrap();
    let laptop_settings = crate::mesh::read(&laptop);
    let moved = standby::take_over(&laptop, &laptop_settings, &reach, vec!["192.0.2.10:7681".into()]).await.unwrap();
    assert!(old.is_finished(), "the old hub stopped its work before this machine became the hub");
    let Ended::Handover(handover) = old.await.unwrap() else { panic!("the old hub was not handed over") };
    // A move does not cancel the hub's shutdown; its channels stop with its service all the same.
    assert!(std::net::TcpStream::connect(webhook).is_err(), "the old hub's webhook closed when it handed over");
    assert_eq!(handover.outcome().await, Outcome::Moved { epoch: 2 });
    assert_eq!((moved.mode, moved.epoch, moved.name.as_str()), (Mode::Hub, 2, "laptop"));
    let old_instance = Instance::load(&mini).unwrap();
    assert_eq!((old_instance.mode, old_instance.epoch, old_instance.trust), (Mode::Node, 2, Trust::Personal));
    assert_eq!(old_instance.direct, ["192.0.2.10:7681"], "told where the hub is now");

    // What was carried.
    assert_eq!(read(&laptop, "goals.md"), "- ship the site\n- move the hub\n");
    assert_eq!(read(&laptop, "vault/10-projects/site/plan.md"), "# Ship the site\n");
    assert_eq!(read(&laptop, "chat/turns.jsonl"), "{\"turn\":1}\n");
    let sessions = |paths: &Paths| {
        nypi_mesh::state::carried(paths, &nypi_mesh::MeshSettings::default())
            .unwrap()
            .into_iter()
            .filter(|file| file.path.starts_with("sessions/"))
            .map(|file| (file.path.clone(), std::fs::read(&file.source).unwrap()))
            .collect::<Vec<_>>()
    };
    assert!(!sessions(&mini).is_empty() && sessions(&laptop) == sessions(&mini), "the conversation's session");
    assert_eq!(read(&laptop, "ledger.jsonl"), "{\"event\":\"created\"}\n");
    assert_eq!(Identity::load_or_create(&laptop.hub_key()).unwrap().fingerprint(), fingerprint, "the same hub key");
    let store = SecretStore::open(&laptop.home).unwrap();
    assert_eq!(store.get(&Handle::parse("cred://shop/key").unwrap()).unwrap().unwrap().expose(), SECRET);
    let key = nypi_vault::secrets::key_to_hex(&nypi_vault::secrets::master_key(&laptop.home).unwrap());
    for home in [&mini, &laptop] {
        for folder in ["logs", "audit", "run"] {
            assert!(!all_text(&home.home.join(folder)).contains(&key), "the master key in {folder}");
        }
    }
    assert!(!laptop.standby().exists(), "the copy became the home");

    // The new hub starts (as the supervisor would), registers at epoch 2, and the others link to
    // it without joining again: the vps through the entry, the old hub as a node.
    let (_new, _stop_new, new_nodes, _new_address, _new_work) = run_hub(&laptop, Some(&entry)).await;
    until("the new hub registered at epoch 2", || relay.has_hub() && relay.state().epoch == 2).await;
    until("the vps linked to the new hub", || new_nodes.get("vps").is_some()).await;
    serve(&mini, reach.clone());
    until("the old hub linked as a node", || new_nodes.get("mini").is_some()).await;
}

/// Forward TLS unchanged until the retirement rename, then drop the release on its way back.
/// The CLI has to recover through the former hub's node service, using its saved routes.
#[tokio::test]
async fn a_dropped_release_is_recovered_only_by_its_prepared_target() {
    use tokio::io::AsyncReadExt;
    let (relay, entry, _relay_home) = start_relay(RelaySettings::default()).await;
    let (_mini_home, mini) = hub_home(&entry);
    let (old, _stop, _, address, _work) = run_hub(&mini, Some(&entry)).await;
    let (_home, target) = joined(&mini, &address, &entry, "target", Trust::Personal).await;
    let (_other_home, other) = joined(&mini, &address, &entry, "other", Trust::Personal).await;
    let proxy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut own = Instance::load(&target).unwrap();
    own.direct = vec![proxy.local_addr().unwrap().to_string()];
    own.save(&target).unwrap();
    let retiring = mini.clone();
    let forward = tokio::spawn(async move {
        loop {
            let (client, _) = proxy.accept().await.unwrap();
            let server = tokio::net::TcpStream::connect(&address).await.unwrap();
            let (mut client_read, mut client_write) = client.into_split();
            let (mut server_read, mut server_write) = server.into_split();
            let download = async {
                let mut buf = [0; 8192];
                loop {
                    let n = server_read.read(&mut buf).await.unwrap();
                    if n == 0 {
                        break false;
                    }
                    if Instance::load(&retiring).unwrap().release.is_some() {
                        break true;
                    }
                    client_write.write_all(&buf[..n]).await.unwrap();
                }
            };
            tokio::select! {
                dropped = download => if dropped { return },
                _ = tokio::io::copy(&mut client_read, &mut server_write) => {}
            }
        }
    });
    let (settings, destination) = (crate::mesh::read(&target), target.clone());
    let moving =
        tokio::spawn(async move { standby::take_over(&destination, &settings, &Reach::on(None), Vec::new()).await });
    tokio::time::timeout(Duration::from_secs(15), forward).await.unwrap().unwrap();
    let Ended::Handover(done) = old.await.unwrap() else { panic!("hub did not retire") };
    assert_eq!(done.outcome().await, Outcome::Moved { epoch: 2 });
    let retired = Instance::load(&mini).unwrap();
    let receipt = retired.release.unwrap();
    assert!(!Instance::load(&target).unwrap().is_hub(), "a prepared copy cannot promote on silence");
    assert_eq!(receipt.target_instance, own.instance_id);
    assert_eq!(receipt.retiring_epoch, 1);
    // Simulate a restarted target and retired node. Neither can use the dropped direct link.
    moving.abort();
    let _ = moving.await;
    assert!(target.standby().join("pending.json").is_file());
    assert!(claim(&mini).is_err(), "a retired node cannot start a hub");
    let replay = serve_release(&mini, receipt.clone(), &[], Some(entry.clone()));
    let (settings, reach) = (crate::mesh::read(&target), Reach::on(None));
    let resume = async {
        until("the retired node registered at the entry", || relay.has_hub()).await;
        let way = [Way::Relayed(entry.clone())];
        assert!(
            pairing::link(&other, &own.hub_fingerprint, &way, Purpose::Move, 1).await.is_err(),
            "a different personal peer cannot recover this release"
        );
        let mut link = pairing::link(&target, &own.hub_fingerprint, &way, Purpose::Move, 1).await.unwrap();
        let mut different = receipt;
        different.id = nypi_mesh::instance::new_id();
        standby::say(&mut link.write, &Said::Confirm { release: different }).await.unwrap();
        assert!(standby::hear(&mut link.read).await.is_err(), "the peer must ask about the same transaction");
        standby::take_over(&target, &settings, &reach, Vec::new()).await
    };
    tokio::select! {
        result = replay => panic!("release service ended: {result:?}"),
        result = tokio::time::timeout(Duration::from_secs(20), resume) => assert_eq!(result.unwrap().unwrap().epoch, 2),
    }
    assert!(Instance::load(&target).unwrap().is_hub());
    assert!(!Instance::load(&mini).unwrap().is_hub());
    assert_eq!(read(&target, "goals.md"), read(&mini, "goals.md"));
}

/// A move that fails before `released`: first a move link that goes away without saying what
/// its copy has, which leaves the hub working as it was (decision D95: work stops only for a move
/// that can go through); then the target refuses the last difference. The old hub starts again
/// at epoch 1 (the relay takes it), and the target is unchanged.
#[tokio::test]
async fn a_move_that_fails_changes_nothing() {
    let (relay, entry, _relay_home) = start_relay(RelaySettings { trust_proxy: false, ..Default::default() }).await;
    let (_mini_home, mini) = hub_home(&entry);
    let fingerprint = Instance::load(&mini).unwrap().hub_fingerprint;
    let (old, _stop, _nodes, address, _work) = run_hub(&mini, Some(&entry)).await;
    until("registered", || relay.has_hub()).await;
    let (_laptop_home, laptop) = joined(&mini, &address, &entry, "laptop", Trust::Personal).await;
    let before = Instance::load(&laptop).unwrap();
    let silent = pairing::link(&laptop, &fingerprint, &[Way::Direct(address.clone())], Purpose::Move, 1).await.unwrap();
    drop(silent);
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(!old.is_finished(), "a move link that said nothing stopped the hub's work");
    let mut linked =
        pairing::link(&laptop, &fingerprint, &[Way::Direct(address.clone())], Purpose::Move, 1).await.unwrap();
    standby::say(&mut linked.write, &Said::Have { manifest: Default::default(), direct: Vec::new() }).await.unwrap();
    let Said::Batch { count, release, .. } = standby::hear(&mut linked.read).await.unwrap() else { panic!("no batch") };
    assert!(release.is_some());
    standby::read_batch(&mut linked.read, count).await.unwrap();
    standby::say(&mut linked.write, &Said::Rejected { reason: "a test refuses it".into() }).await.unwrap();
    assert!(matches!(standby::hear(&mut linked.read).await.unwrap(), Said::Abandoned { .. }));
    let Ended::Handover(handover) = old.await.unwrap() else { panic!("not handed over") };
    assert!(matches!(handover.outcome().await, Outcome::Resume { .. }));
    let instance = Instance::load(&mini).unwrap();
    assert_eq!((instance.mode, instance.epoch), (Mode::Hub, 1), "still the hub at epoch 1");
    assert_eq!(Instance::load(&laptop).unwrap(), before, "the target unchanged");
    // Started again, as the supervisor would: the relay takes it at the same epoch.
    let (_again, _stop_again, _nodes_again, _a, _w) = run_hub(&mini, Some(&entry)).await;
    until("registered again", || relay.has_hub()).await;
    assert_eq!(relay.state().epoch, 1);
}

/// Losing the target just before Prepared gives it no grant. The source can restart at N,
/// and confirmation of the interrupted transaction returns an explicit abort.
#[tokio::test]
async fn losing_the_link_before_commit_preserves_the_old_authority() {
    let (_home, hub) = hub_home("http://127.0.0.1:9");
    let (old, _, _, address, _work) = run_hub(&hub, None).await;
    let (_copy, target) = joined(&hub, &address, "http://127.0.0.1:9", "target", Trust::Personal).await;
    let pin = Instance::load(&hub).unwrap().hub_fingerprint;
    let mut link = pairing::link(&target, &pin, &[Way::Direct(address)], Purpose::Move, 1).await.unwrap();
    standby::say(&mut link.write, &Said::Have { manifest: Default::default(), direct: vec![] }).await.unwrap();
    let Said::Batch { count, release: Some(release), .. } = standby::hear(&mut link.read).await.unwrap() else {
        panic!("expected final batch")
    };
    standby::read_batch(&mut link.read, count).await.unwrap();
    drop(link);
    let Ended::Handover(done) = old.await.unwrap() else { panic!("missing outcome") };
    assert!(matches!(done.outcome().await, Outcome::Resume { .. }));
    let source = Instance::load(&hub).unwrap();
    assert!(source.is_hub() && source.epoch == 1 && source.release.is_none());
    let (_resumed, _, _, address, _work) = run_hub(&hub, None).await;
    let mut link = pairing::link(&target, &pin, &[Way::Direct(address)], Purpose::Move, 1).await.unwrap();
    standby::say(&mut link.write, &Said::Confirm { release }).await.unwrap();
    assert!(matches!(standby::hear(&mut link.read).await.unwrap(), Said::Abandoned { .. }));
    assert!(!Instance::load(&target).unwrap().is_hub());
}

/// A forced takeover from the standby copy, then the old hub coming back: the relay refuses it,
/// it steps down with its state kept under `diverged/`, links to the new hub as a node, and tells
/// the user there where its state went.
#[tokio::test]
async fn a_forced_takeover_makes_the_old_hub_step_down_when_it_comes_back() {
    let (relay, entry, _relay_home) = start_relay(RelaySettings { trust_proxy: false, ..Default::default() }).await;
    let (_mini_home, mini) = hub_home(&entry);
    let (old, stop_old, _nodes, address, _work) = run_hub(&mini, Some(&entry)).await;
    until("registered", || relay.has_hub()).await;
    let (_laptop_home, laptop) = joined(&mini, &address, &entry, "laptop", Trust::Personal).await;
    let reach = Reach::on(None);
    serve(&laptop, reach.clone());
    until("the standby copy", || has_copy(&laptop)).await;
    // The hub goes away; something it did after the last copy stays with it.
    stop_old.cancel();
    assert!(matches!(old.await.unwrap(), Ended::Stopped));
    std::fs::write(mini.home.join("goals.md"), "- written after the copy\n").unwrap();
    let settings = nypi_mesh::MeshSettings { force_after_seconds: 0, ..crate::mesh::read(&laptop) };
    assert_eq!(standby::force_refused(&laptop, &settings, &reach).await, None);
    let forced = standby::force(&laptop, &settings).unwrap();
    assert_eq!((forced.mode, forced.epoch), (Mode::Hub, 2));
    let (_new, _stop_new, new_nodes, _a, _w) = run_hub(&laptop, Some(&entry)).await;
    until("the new hub at epoch 2", || relay.state().epoch == 2 && relay.has_hub()).await;

    // The old hub comes back at epoch 1: refused, it steps down.
    let (back, _stop_back, _n, _b, _w2) = run_hub(&mini, Some(&entry)).await;
    let Ended::Handover(handover) = tokio::time::timeout(Duration::from_secs(20), back).await.unwrap().unwrap() else {
        panic!("it did not step down")
    };
    let Outcome::SteppedDown { epoch, aside } = handover.outcome().await else { panic!("not stepped down") };
    assert_eq!(epoch, 2);
    assert_eq!(
        std::fs::read_to_string(aside.join("goals.md")).unwrap(),
        "- written after the copy\n",
        "kept, not lost"
    );
    assert!(aside.starts_with(mini.diverged()));
    let instance = Instance::load(&mini).unwrap();
    assert_eq!((instance.mode, instance.epoch), (Mode::Node, 2));
    assert_eq!(relay.state().epoch, 2, "the relay still holds the new hub");

    // As a node of the new hub, it says where its state went.
    serve(&mini, reach);
    until("the old hub linked as a node", || new_nodes.get("mini").is_some()).await;
    until("the user told through the new hub", || {
        std::fs::read_to_string(laptop.outbox()).unwrap_or_default().contains("stepped down")
    })
    .await;
    assert!(!mini.pending_notice().exists());
}

/// A hello naming `epoch` with `proof`, said by the machine whose home is `paths` to the hub at
/// `address`: what the hub answered.
async fn say(paths: &Paths, address: &str, fingerprint: &str, hello: &pairing::Hello) -> pairing::Answer {
    use tokio::io::AsyncWriteExt;
    let key = nypi_node::identity::Identity::load_or_create(&paths.device_key()).unwrap();
    let stream = key.dial(address, fingerprint).await.unwrap();
    let (read, mut write) = tokio::io::split(stream);
    write.write_all(format!("{}\n", serde_json::to_string(hello).unwrap()).as_bytes()).await.unwrap();
    let mut read = BufReader::new(read);
    serde_json::from_str(&nypi_node::lines::read_line(&mut read, 1 << 16).await.unwrap().unwrap()).unwrap()
}

/// With the relay out of reach, an old hub is shown the higher epoch by a node that was given the
/// hub key's proof of it, and steps down. Nobody else can do that (decision D133): not a stranger,
/// not an admitted machine with a bare number, a proof of another key, or one it changed, and not a
/// stranger that has a real proof, whose hello is not read for epochs at all.
#[tokio::test]
async fn an_old_hub_steps_down_for_its_own_keys_proof_and_for_no_claim() {
    use nypi_mesh::epoch;
    use pairing::{Answer, Hello};
    let (_mini_home, mini) = hub_home("http://127.0.0.1:9");
    let fingerprint = Instance::load(&mini).unwrap().hub_fingerprint;
    let key = nypi_node::identity::Identity::load_or_create(&mini.hub_key()).unwrap();
    let other = nypi_node::identity::Identity::generate().unwrap();
    let (old, _stop, _nodes, address, _work) = run_hub(&mini, None).await;
    let (_node_home, node) = joined(&mini, &address, "http://127.0.0.1:9", "worker", Trust::ExecOnly).await;
    let (_stranger_home, stranger) = home_with(r#"{ "envFiles": [] }"#);
    let claim = |purpose, proof| Hello { purpose, epoch: u64::MAX, proof, ..Default::default() };
    let changed = epoch::EpochProof { epoch: u64::MAX, ..epoch::prove(&key, 2) };
    for proof in [None, Some(epoch::prove(&other, u64::MAX)), Some(changed), Some(epoch::prove(&key, 1))] {
        for purpose in [Purpose::Probe, Purpose::Node, Purpose::Talk] {
            let answer = say(&node, &address, &fingerprint, &claim(purpose, proof.clone())).await;
            match purpose {
                Purpose::Probe => assert!(matches!(answer, Answer::Hub { epoch: 1 }), "{answer:?}"),
                _ => {
                    assert!(matches!(&answer, Answer::Refused { reason } if reason.contains("no proof")), "{answer:?}")
                }
            }
            let answer = say(&stranger, &address, &fingerprint, &claim(purpose, proof.clone())).await;
            assert!(matches!(answer, Answer::Hub { epoch: 1 } | Answer::Refused { .. }), "{answer:?}");
        }
    }
    let real = Some(epoch::prove(&key, 2));
    let answer = say(&stranger, &address, &fingerprint, &claim(Purpose::Probe, real.clone())).await;
    assert!(matches!(answer, Answer::Hub { epoch: 1 }), "{answer:?}");
    assert!(!old.is_finished(), "still running");
    assert_eq!(Instance::load(&mini).map(|i| (i.mode, i.epoch)), Some((Mode::Hub, 1)));
    assert!(!mini.diverged().exists(), "nothing set aside");

    // The node was told of the hub's move by the hub that has it now, proof and all.
    reach::remember_hub(&node, 2, &[], real.as_ref(), None);
    let probed = pairing::probe(&node, &Way::Direct(address), Some(&fingerprint), 2).await;
    assert!(probed.unwrap_err().to_string().contains("replaced by one at epoch 2"));
    let Ended::Handover(handover) = tokio::time::timeout(Duration::from_secs(20), old).await.unwrap().unwrap() else {
        panic!("it did not step down")
    };
    assert!(matches!(handover.outcome().await, Outcome::SteppedDown { epoch: 2, .. }));
    assert_eq!(Instance::load(&mini).unwrap().epoch, 2);
}

/// A node keeps the proof its hub gives it in the welcome, so it can show it later; one that is
/// not the hub key's, or not of the epoch it knows, is not kept.
#[tokio::test]
async fn a_node_keeps_its_hubs_proof_of_the_epoch() {
    use nypi_mesh::epoch;
    let (_mini_home, mini) = hub_home("http://127.0.0.1:9");
    let fingerprint = Instance::load(&mini).unwrap().hub_fingerprint;
    let (_old, stop, _nodes, address, _work) = run_hub(&mini, None).await;
    let (_node_home, node) = joined(&mini, &address, "http://127.0.0.1:9", "worker", Trust::ExecOnly).await;
    reach::connect(&node, &crate::mesh::read(&node), Purpose::Node, &Reach::on(None)).await.unwrap();
    let kept = Instance::load(&node).unwrap().epoch_proof.expect("kept from the welcome");
    assert_eq!(epoch::check(&fingerprint, &kept).map(|proven| proven.get()), Some(1));
    let other = nypi_node::identity::Identity::generate().unwrap();
    reach::remember_hub(&node, 1, &[], Some(&epoch::prove(&other, 1)), None);
    assert_eq!(Instance::load(&node).unwrap().epoch_proof, Some(kept), "a stranger's is not taken");
    reach::remember_hub(&node, 2, &[], None, None);
    assert_eq!(Instance::load(&node).unwrap().epoch_proof, None, "nor an old one kept for a newer epoch");
    stop.cancel();
}

/// The relay holds no hub key (decision D133): one that refuses the hub for an epoch it made up
/// moves nothing, with no proof or with a proof of another key; one that passes on the hub key's
/// own proof does.
#[tokio::test]
async fn a_relays_word_moves_no_hub_and_a_proof_it_passes_on_does() {
    use nypi_mesh::relay::Control;
    use nypi_mesh::{epoch, ws};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let entry = format!("http://{}", listener.local_addr().unwrap());
    let (_mini_home, mini) = hub_home(&entry);
    let key = nypi_node::identity::Identity::load_or_create(&mini.hub_key()).unwrap();
    let other = nypi_node::identity::Identity::generate().unwrap();
    let answers = Arc::new(Mutex::new(vec![
        (2, Some(epoch::prove(&key, 2))),
        (u64::MAX, Some(epoch::prove(&other, u64::MAX))),
        (u64::MAX, None),
    ]));
    let refused = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let (left, count) = (answers.clone(), refused.clone());
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let (read, mut write) = stream.into_split();
            let mut read = BufReader::new(read);
            let Ok(Some(head)) = ws::read_head(&mut read, true).await else { continue };
            // A link of its own through this relay (the hub asking) is answered by nobody.
            if head.path != nypi_mesh::relay::HUB_PATH {
                continue;
            }
            let _ = tokio::io::AsyncWriteExt::write_all(&mut write, &ws::upgrade_response(&head)).await;
            let (mut reader, mut writer) = (ws::Reader::new(read), ws::Writer::new(write, false));
            let text = |control: &Control| ws::Message::Text(serde_json::to_string(control).unwrap());
            let _ = writer.send(&text(&Control::Challenge { nonce: "n".into() })).await;
            let _ = reader.next().await;
            let Some((epoch, proof)) = left.lock().unwrap().pop() else { continue };
            let _ = writer.send(&text(&Control::Refused { reason: "held".into(), epoch: Some(epoch), proof })).await;
            count.fetch_add(1, Ordering::SeqCst);
        }
    });
    let (old, _stop, _nodes, _address, _work) = run_hub(&mini, Some(&entry)).await;
    until("refused twice with a made-up epoch", || refused.load(Ordering::SeqCst) >= 2).await;
    assert!(!mini.diverged().exists() && !old.is_finished(), "still the hub, nothing set aside");
    let Ended::Handover(handover) = tokio::time::timeout(Duration::from_secs(20), old).await.unwrap().unwrap() else {
        panic!("it did not step down for the real proof")
    };
    assert!(matches!(handover.outcome().await, Outcome::SteppedDown { epoch: 2, .. }));
}

/// The relay takes a higher epoch and closes the old control connection; it refuses a lower
/// epoch, and the same epoch from another instance, and says which epoch holds the entry.
#[tokio::test]
async fn the_relay_holds_one_hub_by_its_epoch() {
    let key = Identity::generate().unwrap();
    let (relay, entry, relay_home) = start_relay(RelaySettings::default()).await;
    let (first, mut first_control, _keep) = register(&entry, &key, 2, "i-a", &[]).await;
    assert!(matches!(first, nypi_mesh::relay::Control::Registered { .. }), "{first:?}");
    for (epoch, instance) in [(1, "i-b"), (2, "i-b")] {
        let (refused, ..) = register(&entry, &key, epoch, instance, &[]).await;
        assert!(
            matches!(&refused, nypi_mesh::relay::Control::Refused { epoch: Some(2), reason, .. } if reason.contains("epoch 2")),
            "{epoch} {instance}: {refused:?}"
        );
    }
    let (again, ..) = register(&entry, &key, 2, "i-a", &[]).await;
    assert!(matches!(again, nypi_mesh::relay::Control::Registered { .. }), "the same instance comes back");
    let (higher, _control, _keep_higher) = register(&entry, &key, 3, "i-c", &[]).await;
    assert!(matches!(higher, nypi_mesh::relay::Control::Registered { .. }));
    assert_eq!((relay.state().epoch, relay.state().instance_id.as_str()), (3, "i-c"));
    let closed = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match first_control.next().await {
                Ok(Some(nypi_mesh::ws::Message::Close) | None) | Err(_) => return,
                Ok(Some(_)) => {}
            }
        }
    });
    assert!(closed.await.is_ok(), "the hub at the lower epoch lost its control connection");
    let kept: nypi_mesh::relay::State =
        serde_json::from_str(&std::fs::read_to_string(relay_home.path().join("relay/state.json")).unwrap()).unwrap();
    assert_eq!((kept.epoch, kept.instance_id.as_str()), (3, "i-c"), "kept across restarts");
}

/// A board that says when it was stopped.
#[derive(Default)]
struct StoppedBoard(std::sync::atomic::AtomicBool);

impl crate::board_host::HostedBoard for StoppedBoard {
    fn attach(&self, _: crate::board_host::Voice) {}
    fn serve_public(&self, _: Box<dyn crate::board_host::Connection>) {}
    fn stop(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// The hub's end of a move link: as each line goes out, whether the handover had finished by
/// then (which lets the hub's service end and its process exit).
struct Watched<W> {
    inner: W,
    handover: Arc<Handover>,
    /// For each `abandoned` line written: whether the handover was finished already.
    abandoned: Arc<Mutex<Vec<bool>>>,
}

impl<W: AsyncWrite + Unpin> AsyncWrite for Watched<W> {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        if String::from_utf8_lossy(buf).contains(r#""type":"abandoned""#) {
            let finished = futures::FutureExt::now_or_never(self.handover.outcome()).is_some();
            self.abandoned.lock().unwrap().push(finished);
        }
        std::pin::Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// P2-8 and P1-18: a move stops the board the hub hosts with its work, before the work has
/// ended and before the last difference is scanned, so nothing written through the board is
/// left behind; and a move that does not happen tells the target `abandoned`, once, before the
/// handover finishes (which lets the hub's service end and its process exit).
#[tokio::test]
async fn a_move_stops_the_board_first_and_says_abandoned_before_it_lets_the_hub_go() {
    let (_home, paths) = hub_home("http://127.0.0.1:9");
    let work = tempfile::tempdir().unwrap();
    let faux = FauxProvider::new(vec![]);
    let (remote, handover, board) = moving_hub(&paths, work.path(), &faux);
    // The service: its work ends once it is told to stop, noting whether the board had stopped.
    let stopped_before_work_ended = tokio::spawn({
        let (handover, board) = (handover.clone(), board.clone());
        async move {
            handover.stop.cancelled().await;
            let stopped = board.0.load(Ordering::SeqCst);
            handover.work_has_ended();
            stopped
        }
    });

    let (hub_side, target_side) = tokio::io::duplex(1 << 20);
    let (hub_read, hub_write) = tokio::io::split(hub_side);
    let abandoned = Arc::new(Mutex::new(Vec::new()));
    let mut write = Watched { inner: hub_write, handover: handover.clone(), abandoned: abandoned.clone() };
    let mut read = BufReader::new(hub_read);
    let target = tokio::spawn({
        let board = board.clone();
        async move {
            let (target_read, mut target_write) = tokio::io::split(target_side);
            let mut target_read = BufReader::new(target_read);
            standby::say(&mut target_write, &Said::Have { manifest: Default::default(), direct: Vec::new() })
                .await
                .unwrap();
            let Said::Batch { count, .. } = standby::hear(&mut target_read).await.unwrap() else { panic!("no batch") };
            let board_stopped_at_batch = board.0.load(Ordering::SeqCst);
            standby::read_batch(&mut target_read, count).await.unwrap();
            standby::say(&mut target_write, &Said::Rejected { reason: "a test refuses it".into() }).await.unwrap();
            let said = standby::hear(&mut target_read).await.unwrap();
            let more = tokio::time::timeout(Duration::from_millis(300), standby::hear(&mut target_read)).await;
            (board_stopped_at_batch, said, more)
        }
    });
    let peer = nypi_mesh::pairing::Peer { name: "laptop".into(), ..Default::default() };
    let stop = CancellationToken::new();
    let moved =
        handover::move_out(&remote, &peer, "fingerprint", &mut read, &mut write, remote::Via::Direct, &stop).await;
    assert!(moved.unwrap_err().contains("did not check out"));
    drop((read, write));

    assert!(stopped_before_work_ended.await.unwrap(), "the board stopped before the work had ended");
    let (board_stopped_at_batch, said, more) = target.await.unwrap();
    assert!(board_stopped_at_batch, "the board stopped before the last difference was scanned");
    assert!(matches!(said, Said::Abandoned { .. }), "{said:?}");
    assert!(!matches!(more, Ok(Ok(Said::Abandoned { .. }))), "said once");
    assert_eq!(*abandoned.lock().unwrap(), [false], "said before the handover finished");
    assert!(matches!(handover.outcome().await, Outcome::Resume { .. }));
}

/// The parts of a hub a move works on, over `paths`: its links' side, its handover, and its board.
fn moving_hub(
    paths: &Paths,
    work: &Path,
    faux: &FauxProvider,
) -> (Arc<remote::Remote>, Arc<Handover>, Arc<StoppedBoard>) {
    let nodes = crate::nodes::Nodes::open(paths);
    let primary = super::tests::primary(routed(&paths.home, work, faux, &nodes));
    let handover = Arc::new(Handover::default());
    let board = Arc::new(StoppedBoard::default());
    let remote = remote::Remote::new(remote::Parts {
        paths: paths.clone(),
        primary,
        nodes,
        live: Arc::new(remote::LivePeers::recorded(paths)),
        directions: Directions::fixed(Vec::new(), Vec::new()),
        handover: handover.clone(),
        board: Some(board.clone()),
        admin: Default::default(),
        told: Arc::new(Notifier::build(&Default::default(), paths, &paths.home, false)),
        ended: CancellationToken::new(),
    })
    .unwrap();
    (remote, handover, board)
}

/// P1-18: a higher epoch heard while a move runs abandons the move and steps the hub down; the
/// target is told `abandoned`, once, before the handover finishes with `SteppedDown`.
#[tokio::test]
async fn a_move_met_by_a_higher_epoch_says_abandoned_before_it_steps_down() {
    let (_home, paths) = hub_home("http://127.0.0.1:9");
    let work = tempfile::tempdir().unwrap();
    let faux = FauxProvider::new(vec![]);
    let (remote, handover, _board) = moving_hub(&paths, work.path(), &faux);
    let key = Identity::generate().unwrap();
    let higher = nypi_mesh::epoch::check(&key.fingerprint(), &nypi_mesh::epoch::prove(&key, 9)).unwrap();
    // The service: a higher epoch is heard while it stops, before its work has ended.
    let service = tokio::spawn({
        let handover = handover.clone();
        async move {
            handover.stop.cancelled().await;
            handover.step_down(higher);
            handover.work_has_ended();
        }
    });

    let (hub_side, target_side) = tokio::io::duplex(1 << 20);
    let (hub_read, hub_write) = tokio::io::split(hub_side);
    let abandoned = Arc::new(Mutex::new(Vec::new()));
    let mut write = Watched { inner: hub_write, handover: handover.clone(), abandoned: abandoned.clone() };
    let mut read = BufReader::new(hub_read);
    let target = tokio::spawn(async move {
        let (target_read, mut target_write) = tokio::io::split(target_side);
        let mut target_read = BufReader::new(target_read);
        standby::say(&mut target_write, &Said::Have { manifest: Default::default(), direct: Vec::new() })
            .await
            .unwrap();
        let said = standby::hear(&mut target_read).await.unwrap();
        let more = tokio::time::timeout(Duration::from_millis(300), standby::hear(&mut target_read)).await;
        (said, more)
    });
    let peer = nypi_mesh::pairing::Peer { name: "laptop".into(), ..Default::default() };
    let stop = CancellationToken::new();
    let moved =
        handover::move_out(&remote, &peer, "fingerprint", &mut read, &mut write, remote::Via::Direct, &stop).await;
    assert!(moved.unwrap_err().contains("epoch 9"));
    drop((read, write));
    service.await.unwrap();

    let (said, more) = target.await.unwrap();
    assert!(matches!(said, Said::Abandoned { .. }), "{said:?}");
    assert!(!matches!(more, Ok(Ok(Said::Abandoned { .. }))), "said once");
    assert_eq!(*abandoned.lock().unwrap(), [false], "said before the handover finished");
    assert!(matches!(handover.outcome().await, Outcome::SteppedDown { epoch: 9, .. }));
}

/// A link to the target that takes nothing: every write fails, and each `abandoned` line tried
/// is counted.
struct Broken(Arc<std::sync::atomic::AtomicUsize>);

impl AsyncWrite for Broken {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        if String::from_utf8_lossy(buf).contains(r#""type":"abandoned""#) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
        std::task::Poll::Ready(Err(std::io::ErrorKind::BrokenPipe.into()))
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Err(std::io::ErrorKind::BrokenPipe.into()))
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }
}

/// P1-18: a target that asks whether a move was committed, when none is under way, is told it
/// was not; when that answer cannot be written, the link is not written to again, and nothing of
/// the hub's handover changes.
#[tokio::test]
async fn an_answer_to_a_confirmation_that_cannot_be_written_is_tried_once() {
    let (_home, paths) = hub_home("http://127.0.0.1:9");
    let work = tempfile::tempdir().unwrap();
    let faux = FauxProvider::new(vec![]);
    let (remote, handover, _board) = moving_hub(&paths, work.path(), &faux);
    let release = nypi_mesh::instance::Release {
        id: "r-1".into(),
        retiring_epoch: 1,
        target_epoch: 2,
        target_peer: "fingerprint".into(),
        target_instance: "i-1".into(),
        digest: "d".into(),
    };
    let mut line = serde_json::to_vec(&Said::Confirm { release }).unwrap();
    line.push(b'\n');
    let mut read = BufReader::new(std::io::Cursor::new(line));
    let tried = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut write = Broken(tried.clone());
    let peer = nypi_mesh::pairing::Peer { name: "laptop".into(), ..Default::default() };
    let moved = handover::move_out(
        &remote,
        &peer,
        "fingerprint",
        &mut read,
        &mut write,
        remote::Via::Direct,
        &CancellationToken::new(),
    )
    .await;
    assert!(moved.is_err(), "the answer was not written");
    assert_eq!(tried.load(Ordering::SeqCst), 1, "tried once, never again on the broken link");
    assert!(futures::FutureExt::now_or_never(handover.outcome()).is_none(), "nothing of the handover finished");
}
