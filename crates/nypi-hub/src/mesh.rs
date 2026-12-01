//! What the mesh (`nypi-mesh`, decision D130) is told of this machine's settings. `nypi-core`
//! reads `settings.json` (with `NYPI_ENTRY` and the entry a build names); the mesh, which knows
//! nothing of the runtime, is handed only the values it uses, here, in one place.

use std::sync::Arc;

use nypi_core::config::{Paths, RelaySettings, Settings};
use nypi_mesh::MeshSettings;
use nypi_mesh::reach::ReadSettings;
use nypi_mesh::relay::RelayConfig;

/// What the mesh uses of `settings`.
pub fn settings(settings: &Settings) -> MeshSettings {
    MeshSettings {
        entry: settings.entry(),
        env_files: settings.env_files.clone(),
        force_after_seconds: settings.hub.force_after_seconds,
    }
}

/// This machine's own settings (its NyPi home's, no project's) as the mesh uses them, read now.
pub fn read(paths: &Paths) -> MeshSettings {
    settings(&Settings::load(paths, &paths.home).unwrap_or_default())
}

/// `read`, again at every call: for a node that links again and again (`reach::serve_node`).
pub fn reader(paths: &Paths) -> ReadSettings {
    let paths = paths.clone();
    Arc::new(move || read(&paths))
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
}
