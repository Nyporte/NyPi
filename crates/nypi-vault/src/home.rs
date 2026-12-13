//! NyPi's home (`~/.nypi`, or `NYPI_HOME`) and where each file is kept in it (`Paths`), with the
//! two ways a path is read: as a tool would really reach it (`real_path`, symlinks followed) and
//! by spelling alone (`lexical_path`). Defined here, below the runtime and the mesh, so every crate
//! names the same files and resolves paths the same way (decision D130); `nypi_core::config` and
//! `nypi_core::protected` re-export them.

use std::collections::VecDeque;
use std::path::{Component, Path, PathBuf};

/// A missing store can start empty only beneath a reachable directory. A broken link at the
/// entry or along the path also yields NotFound from open, but its records are unavailable.
pub fn missing_entry(path: &Path, error: &std::io::Error) -> bool {
    if error.kind() != std::io::ErrorKind::NotFound {
        return false;
    }
    for (depth, part) in path.ancestors().enumerate() {
        // The parent of a bare relative filename denotes the current directory.
        let part = if part.as_os_str().is_empty() { Path::new(".") } else { part };
        match std::fs::symlink_metadata(part) {
            Ok(meta) => return depth > 0 && (meta.is_dir() || (meta.is_symlink() && part.is_dir())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return false,
        }
    }
    false
}

/// Locations of NyPi's files.
#[derive(Clone, Debug)]
pub struct Paths {
    pub home: PathBuf,
}

impl Paths {
    pub fn discover() -> Self {
        let home = std::env::var_os("NYPI_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| dirs::home_dir().unwrap_or_default().join(".nypi"));
        Paths { home }
    }

    /// Make the home when there is none and close it to everyone else (0700): what is in it is
    /// the user's own, whatever mode each file has. A home made open by an older version is
    /// closed too. Left as it is: a folder someone else owns or shares (the sticky bit), and one
    /// the user's own home folder is or lies in, which a mistaken `NYPI_HOME` could name.
    pub fn secure_home(&self) -> std::io::Result<()> {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        create_private_dir_all(&self.home)?;
        let meta = std::fs::metadata(&self.home)?;
        // SAFETY: `geteuid` takes nothing, touches nothing, and cannot fail.
        let ours = meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o1000 == 0;
        let above_user = dirs::home_dir().is_some_and(|user| real_path(&user).starts_with(real_path(&self.home)));
        if ours && !above_user && meta.mode() & 0o077 != 0 {
            std::fs::set_permissions(&self.home, std::fs::Permissions::from_mode(0o700))?;
        }
        Ok(())
    }

    pub fn settings(&self) -> PathBuf {
        self.home.join("settings.json")
    }
    pub fn models(&self) -> PathBuf {
        self.home.join("models.json")
    }
    pub fn auth(&self) -> PathBuf {
        self.home.join("auth.json")
    }
    pub fn env_file(&self) -> PathBuf {
        self.home.join(".env")
    }
    /// Telegram chats allowed to talk to the agent (guarded by the Inspector).
    pub fn telegram_access(&self) -> PathBuf {
        self.home.join("telegram.json")
    }
    pub fn sessions(&self) -> PathBuf {
        self.home.join("sessions")
    }
    /// Long-term memory; the agent changes it only through the `memory` tool.
    pub fn memory(&self) -> PathBuf {
        self.home.join("memory").join("memories.jsonl")
    }
    /// Notices for the user, kept until one reaches them (decision D57); only the harness writes it.
    /// Where the hub takes messages (`run/hub.sock`, decision D100); whoever can connect speaks
    /// as the user.
    pub fn hub_socket(&self) -> PathBuf {
        self.home.join("run").join("hub.sock")
    }
    /// Where nodes that are processes of their own reach the hub (`nypi node`, decision D66).
    /// It carries the node's protocol only: nothing that connects there can give Lucia a task.
    pub fn nodes_socket(&self) -> PathBuf {
        self.home.join("run").join("nodes.sock")
    }
    /// The hub's register of nodes: what each last reported, and whether it is connected.
    pub fn devices(&self) -> PathBuf {
        self.home.join("devices.json")
    }
    /// What the planes keep (decision D84): the decision journal and the index of activations.
    pub fn stores(&self) -> PathBuf {
        self.home.join("stores")
    }
    pub fn decisions(&self) -> PathBuf {
        self.stores().join("decisions.jsonl")
    }
    pub fn activations_index(&self) -> PathBuf {
        self.stores().join("activations.jsonl")
    }
    /// The stories kept by the Principal, including ones whose index write was interrupted.
    pub fn activation_logs(&self) -> PathBuf {
        self.home.join("principal").join("activations")
    }
    /// The step-by-step story of one activation of the Principal.
    pub fn activation_log(&self, id: &str) -> PathBuf {
        let name: String = id.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
        self.activation_logs().join(format!("{name}.jsonl"))
    }
    /// What the Principal is doing now (`PrincipalStatus` with the process's pid), for the
    /// board, which runs in a process of its own (decision D86).
    pub fn principal_status(&self) -> PathBuf {
        self.home.join("principal").join("status.json")
    }
    /// Every turn of the chat module, step by step.
    pub fn chat_turns(&self) -> PathBuf {
        self.home.join("chat").join("turns.jsonl")
    }
    /// This hub's own key, which a pairing code names and a paired device checks (decision D80).
    pub fn hub_key(&self) -> PathBuf {
        self.home.join("hub-id.key")
    }
    /// This machine's one key (decision D93): what the hub knows it by when it joins.
    pub fn device_key(&self) -> PathBuf {
        self.home.join("device-id.key")
    }
    /// The second key of a D80 device that was also paired as an interface; forgotten when the
    /// machine's files are moved to D93's.
    pub fn interface_key(&self) -> PathBuf {
        self.home.join("interface-id.key")
    }
    /// The machines and browsers admitted to this hub, each with its trust.
    pub fn peers(&self) -> PathBuf {
        self.home.join("devices").join("peers.json")
    }
    /// Invite codes this hub gave out that were not used yet (kept as hashes).
    pub fn pairing(&self) -> PathBuf {
        self.home.join("devices").join("pairing.json")
    }
    /// Join requests waiting for the user's answer, and the day's counts that limit them.
    pub fn join_requests(&self) -> PathBuf {
        self.home.join("devices").join("requests.json")
    }
    /// The D80 file that named the hub a device was paired with; read once, by the migration.
    pub fn paired_hub(&self) -> PathBuf {
        self.home.join("devices").join("hub.json")
    }
    /// What this machine is (decision D93): a hub or a node, of which hub, at which epoch.
    pub fn instance(&self) -> PathBuf {
        self.home.join("instance.json")
    }
    /// What the hub says of itself while it runs (`Heartbeat`): its pid and its last beat.
    pub fn hub_status(&self) -> PathBuf {
        self.home.join("run").join("hub.json")
    }
    /// Where a node's link to the hub says how it is linked, for `nypi status`.
    pub fn node_status(&self) -> PathBuf {
        self.home.join("run").join("node.json")
    }
    /// What NyPi.app writes while it runs on macOS (decision D103): its pid, start, and version.
    pub fn app_status(&self) -> PathBuf {
        self.home.join("run").join("app.json")
    }
    /// Desktop notices handed to NyPi.app (decision D103), one file each; the app shows and
    /// removes them. In `run/`, so no tool can read or plant one.
    pub fn app_notices(&self) -> PathBuf {
        self.home.join("run").join("app-notices")
    }
    /// The hub's links up now, each direct (with its address) or relayed (decision D94).
    pub fn links(&self) -> PathBuf {
        self.home.join("run").join("links.json")
    }
    /// A personal node's standby copy of the hub's state (decision D95): `home/` as the hub has
    /// it, the master key, and `manifest.json`. No tool reads it.
    pub fn standby(&self) -> PathBuf {
        self.home.join("standby")
    }
    /// A hub's state set aside when another hub took its place at a higher epoch (decision D95).
    pub fn diverged(&self) -> PathBuf {
        self.home.join("diverged")
    }
    /// Env files carried from the hub's machine when they were outside its NyPi home (decision D95).
    pub fn env_copies(&self) -> PathBuf {
        self.home.join("env")
    }
    /// What this machine has to tell the user through the hub when it next links (a hub that
    /// stepped down says where its state went).
    pub fn pending_notice(&self) -> PathBuf {
        self.home.join("run").join("pending-notice.txt")
    }
    /// What the relay keeps (decision D94): the hub key it takes, the epoch, and the instance
    /// registered at that epoch. Nothing in it is secret.
    pub fn relay_state(&self) -> PathBuf {
        self.home.join("relay").join("state.json")
    }
    /// Lucia's own vault of notes (decision D77); she changes it only through the `vault_*` tools.
    pub fn vault(&self) -> PathBuf {
        self.home.join("vault")
    }
    /// The registry of what she looks after; changed only through `asset_manage`.
    pub fn assets(&self) -> PathBuf {
        self.home.join("assets.jsonl")
    }
    /// The sealed secrets, and the master key where it is kept in a file. No tool reads either.
    pub fn secrets(&self) -> PathBuf {
        self.home.join("secrets.enc")
    }
    pub fn secrets_key(&self) -> PathBuf {
        self.home.join("secrets.key")
    }
    pub fn outbox(&self) -> PathBuf {
        self.home.join("outbox").join("notices.jsonl")
    }
    /// The Global Duty Review's passes and their cost (the folder keeps its older name, from
    /// when they were the DMN's idle passes); only the harness writes it.
    pub fn dmn_passes(&self) -> PathBuf {
        self.home.join("dmn").join("passes.jsonl")
    }
    /// Timers and condition triggers; only the harness writes it.
    pub fn schedules(&self) -> PathBuf {
        self.home.join("schedules").join("schedules.jsonl")
    }
    /// The user portrait; only the harness writes it.
    pub fn portrait(&self) -> PathBuf {
        self.home.join("portrait").join("portrait.jsonl")
    }
    /// The user's goals; the agent changes it only through the `goals` tool.
    pub fn goals(&self) -> PathBuf {
        self.home.join("goals.md")
    }
    /// The task ledger (harness-owned; protected from the agent's tools).
    pub fn ledger(&self) -> PathBuf {
        self.home.join("tasks").join("ledger.jsonl")
    }
    pub fn audit(&self) -> PathBuf {
        self.home.join("audit")
    }
    pub fn skills(&self) -> PathBuf {
        self.home.join("skills")
    }
    /// Prompt override files (guarded by the Inspector; decision D106/D108).
    pub fn prompt_dir(&self) -> PathBuf {
        self.home.join("prompt")
    }
    /// The agent's own read-write prompt layer.
    pub fn self_prompt(&self, agent_name: &str) -> PathBuf {
        self.home.join("agents").join(agent_name.to_lowercase()).join("self.md")
    }
}

/// Make `dir` and the folders above it that are missing, each for the user alone (0700). Folders
/// that exist keep the mode they have.
pub fn create_private_dir_all(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)
}

/// Conventional executable directories for a user installation and either Homebrew prefix.
pub fn local_bin_dirs(home: Option<&Path>) -> impl Iterator<Item = PathBuf> {
    home.map(|root| root.join(".local/bin"))
        .into_iter()
        .chain(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from))
}

/// Expand a leading `~/`.
pub fn expand_home(path: &str) -> PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => dirs::home_dir().unwrap_or_default().join(rest),
        None => PathBuf::from(path),
    }
}

/// How many symlinks one path may pass through before it counts as a loop (Linux's limit).
const MAX_SYMLINK_HOPS: usize = 40;

/// The file a tool would really reach through `path`, whether or not it exists yet: each
/// component is looked up in turn as the kernel does, a symlink replaced by its target (read
/// relative to the folder it is in), and `..` applied to the folder reached so far, never to
/// the spelling. So `link/..` is the parent of where `link` points, and a symlink whose target
/// does not exist yet is its target, which a write would create. Below a component that does not
/// exist nothing is looked up (what follows is joined as spelled) until `..` has climbed back out
/// of it, so `gone/../link` is where `link` points, as it is without the detour. Last, the deepest
/// existing folder is canonicalized, which on macOS also gives every name the case it has on disk.
pub fn real_path(path: &Path) -> PathBuf {
    let absolute;
    let path = if path.is_relative() {
        match std::env::current_dir() {
            Ok(dir) => {
                absolute = dir.join(path);
                absolute.as_path()
            }
            Err(_) => path,
        }
    } else {
        path
    };
    let mut pending: VecDeque<Part> = parts(path);
    let mut resolved = PathBuf::new();
    let mut hops = 0;
    // How many components at the end of `resolved` do not exist.
    let mut missing = 0usize;
    while let Some(part) = pending.pop_front() {
        match part {
            Part::Root(root) => {
                resolved = PathBuf::from(root);
                missing = 0;
            }
            Part::Parent => {
                resolved.pop();
                missing = missing.saturating_sub(1);
            }
            Part::Name(name) => {
                let candidate = resolved.join(&name);
                if missing > 0 {
                    missing += 1;
                    resolved = candidate;
                    continue;
                }
                match std::fs::symlink_metadata(&candidate) {
                    Ok(meta) if meta.file_type().is_symlink() => {
                        hops += 1;
                        match std::fs::read_link(&candidate) {
                            // A loop resolves to nothing; the spelling stays, and opening it fails.
                            Ok(target) if hops <= MAX_SYMLINK_HOPS => {
                                for part in parts(&target).into_iter().rev() {
                                    pending.push_front(part);
                                }
                            }
                            _ => resolved = candidate,
                        }
                    }
                    Ok(_) => resolved = candidate,
                    Err(_) => {
                        missing = 1;
                        resolved = candidate;
                    }
                }
            }
        }
    }
    canonical_prefix(&resolved)
}

/// `path` without `.` and with each `..` taking off the step before it, by spelling alone: for
/// a path on another device, whose links this computer cannot follow (that device's own guard
/// follows them).
pub fn lexical_path(path: &Path) -> PathBuf {
    let mut clean = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                clean.pop();
            }
            other => clean.push(other),
        }
    }
    clean
}

/// One step of a path, owned, so a symlink's target can be spliced into the steps still to go.
enum Part {
    Root(std::ffi::OsString),
    Parent,
    Name(std::ffi::OsString),
}

fn parts(path: &Path) -> VecDeque<Part> {
    let mut parts = VecDeque::new();
    let mut root = std::ffi::OsString::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => root.push(prefix.as_os_str()),
            Component::RootDir => {
                root.push(component.as_os_str());
                parts.push_back(Part::Root(std::mem::take(&mut root)));
            }
            Component::CurDir => {}
            Component::ParentDir => parts.push_back(Part::Parent),
            Component::Normal(name) => parts.push_back(Part::Name(name.to_os_string())),
        }
    }
    parts
}

/// `path` (already free of symlinks and `..`) with its deepest existing ancestor canonicalized.
fn canonical_prefix(path: &Path) -> PathBuf {
    let mut tail = Vec::new();
    let mut existing = path;
    loop {
        if let Ok(real) = std::fs::canonicalize(existing) {
            return tail.iter().rev().fold(real, |path, name| path.join(name));
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                tail.push(name.to_os_string());
                existing = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A detour through a folder that does not exist ends at `..`: the links after it are
    /// followed as they are without the detour (decision D133).
    #[test]
    fn parent_of_a_missing_folder_resolves_the_links_after_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = real_path(dir.path());
        std::fs::create_dir_all(root.join("work/sub")).unwrap();
        std::fs::create_dir_all(root.join("secret")).unwrap();
        std::os::unix::fs::symlink(root.join("secret"), root.join("work/link")).unwrap();
        std::os::unix::fs::symlink("../secret", root.join("work/relative")).unwrap();
        let expected = root.join("secret/key");
        for spelled in [
            "work/link/key",
            "work/gone/../link/key",
            "work/gone/deeper/../../link/key",
            "work/gone/../relative/key",
            "work/gone/../sub/gone/../../link/key",
            "gone/../work/gone/a/b/../../../link/key",
        ] {
            assert_eq!(real_path(&root.join(spelled)), expected, "{spelled}");
        }
        // Still inside the missing folder, names are joined as spelled.
        assert_eq!(real_path(&root.join("work/gone/a/../link")), root.join("work/gone/link"));
        // A link to a target that does not exist, then back out of it.
        std::os::unix::fs::symlink(root.join("secret/new"), root.join("work/dangling")).unwrap();
        assert_eq!(real_path(&root.join("work/dangling/../../work/link")), root.join("secret"));
    }

    #[test]
    fn the_home_is_made_and_kept_for_the_user_alone() {
        let dir = tempfile::tempdir().unwrap();
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o7777;
        let paths = Paths { home: dir.path().join("made/.nypi") };
        paths.secure_home().unwrap();
        assert_eq!(mode(&paths.home), 0o700);
        // One an older version made open is closed.
        std::fs::set_permissions(&paths.home, std::fs::Permissions::from_mode(0o755)).unwrap();
        paths.secure_home().unwrap();
        assert_eq!(mode(&paths.home), 0o700);
        // A shared folder is nobody's to close.
        let shared = Paths { home: dir.path().join("shared") };
        std::fs::create_dir(&shared.home).unwrap();
        std::fs::set_permissions(&shared.home, std::fs::Permissions::from_mode(0o1777)).unwrap();
        shared.secure_home().unwrap();
        assert_eq!(mode(&shared.home), 0o1777);
    }
}
