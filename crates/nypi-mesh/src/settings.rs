//! What the mesh is told of this machine's settings (decision D130). `nypi-core` reads
//! `settings.json` (with `NYPI_ENTRY` and what the build names); the mesh, which knows nothing of
//! the runtime, is handed only the values it uses, by the hub (`nypi_hub::mesh`).

/// The settings the mesh reads, as this machine has them now.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MeshSettings {
    /// The entry this machine reaches the hub through when no direct way answers (decision D97);
    /// None: the local network only.
    pub entry: Option<String>,
    /// The env files this machine names (`envFiles`), as written (`~/` not yet expanded): the
    /// hub's state carries those outside its NyPi home (decision D95).
    pub env_files: Vec<String>,
    /// How long the hub must have been silent before `nypi hub here --force` takes over.
    pub force_after_seconds: u64,
}
