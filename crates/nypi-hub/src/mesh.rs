//! What the mesh (`nypi-mesh`, decision D130) is told of this machine's settings. `nypi-core`
//! reads `settings.json` (with `NYPI_ENTRY` and the entry a build names); the mesh, which knows
//! nothing of the runtime, is handed only the values it uses, here, in one place.

use std::sync::Arc;

use nypi_core::config::{KeptSettings, Paths, RelaySettings, Settings};
use nypi_mesh::MeshSettings;
use nypi_mesh::reach::ReadSettings;
use nypi_mesh::relay::RelayConfig;

/// What stays this computer's own when it becomes the hub (decision D134): whether tools run in its
/// sandbox and with which variables, the relay it runs, how its program is updated, the programs of
/// the coding agents on it, and the port its router forwards. All else of the user's (approvals,
/// trusted credentials, channels, the board, the fabric, the default runner) comes with the hub's
/// state. `envFiles` are put together in `state::promote`.
const MACHINE_SETTINGS: &[&str] =
    &["sandbox", "relay", "update", "tasks.agy", "tasks.codex", "tasks.acpAgents", "hub.publicAddress"];

/// Where this computer's own value goes first, and the hub's stands when it has none: the entry as
/// it is reached from here, the folder to work in, and the addresses to listen on (dropped, a hub
/// the user had open no port would open the default one).
const MACHINE_SETTINGS_FIRST: &[&str] = &["entry", "hub.cwd", "hub.listen"];

/// What the mesh uses of `settings`.
pub fn settings(settings: &Settings) -> MeshSettings {
    MeshSettings {
        entry: settings.entry(),
        env_files: settings.env_files.clone(),
        force_after_seconds: settings.hub.force_after_seconds,
        machine_settings: MACHINE_SETTINGS,
        machine_settings_first: MACHINE_SETTINGS_FIRST,
    }
}

/// This machine's own settings (its NyPi home's, no project's) as the mesh uses them, read now.
/// A file that does not read is said, and the defaults are linked with (decision D156): a link is
/// trusted by the pinned key alone, never by what these settings say.
pub fn read(paths: &Paths) -> MeshSettings {
    settings(&KeptSettings::home(paths).now(say))
}

/// `read`, again at every call: for a node that links again and again (`reach::serve_node`). A
/// file that stops reading keeps the last good read, and is said once.
pub fn reader(paths: &Paths) -> ReadSettings {
    let kept = KeptSettings::home(paths);
    Arc::new(move || settings(&kept.now(say)))
}

fn say(why: &str) {
    crate::errln!("warning: {why}");
}

/// The relay's settings as `nypi relay run` takes them.
pub fn relay(settings: &RelaySettings) -> RelayConfig {
    // Every field named, so a new setting of the relay's is handed over or left out on purpose.
    let RelaySettings {
        enabled: _,
        listen,
        hub_key,
        max_kbps_per_link,
        trust_proxy,
        trusted_header,
        per_ip_per_minute,
        max_waiting,
    } = settings.clone();
    RelayConfig { listen, hub_key, max_kbps_per_link, trust_proxy, trusted_header, per_ip_per_minute, max_waiting }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The relay is handed what the user set, and the mesh the entry, env files, and wait.
    #[test]
    fn the_mesh_is_handed_what_the_settings_say() {
        let relay = super::relay(&RelaySettings { trust_proxy: false, max_waiting: 3, ..Default::default() });
        assert_eq!((relay.trust_proxy, relay.max_waiting, relay.listen.as_str()), (false, 3, "127.0.0.1:7682"));
        let hub = nypi_core::config::HubSettings { force_after_seconds: 30, ..Default::default() };
        let own = Settings { env_files: vec!["~/work.env".into()], hub, ..Default::default() };
        let mesh = super::settings(&own);
        assert_eq!((mesh.env_files, mesh.force_after_seconds), (vec!["~/work.env".to_string()], 30));
    }

    /// What stays with a machine that becomes the hub names real settings, each in one list, and
    /// never what is the user's wherever the hub is.
    #[test]
    fn what_stays_with_a_machine_are_settings_and_not_the_users_own() {
        let defaults = serde_json::to_value(Settings::default()).unwrap();
        for path in MACHINE_SETTINGS.iter().chain(MACHINE_SETTINGS_FIRST) {
            assert!(path.split('.').try_fold(&defaults, |node, part| node.get(part)).is_some(), "{path} is a setting");
            for carried in ["approval", "channels", "notify", "board", "tasks.fabric", "tasks.defaultRunner"] {
                assert!(!carried.starts_with(path) && !path.starts_with(carried), "{path} and {carried}");
            }
        }
        assert!(MACHINE_SETTINGS.iter().all(|path| !MACHINE_SETTINGS_FIRST.contains(path)));
    }
}
