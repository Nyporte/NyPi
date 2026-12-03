//! The tool sandbox (decisions D62 and D76): every subprocess the agent starts (`bash`, command
//! tools, a schedule's command condition) runs where the operating system keeps it away from
//! what `Protected` names, and without the secrets NyPi's own process was started with. The
//! Inspector guard reads a command's text, which a shell can always spell another way (`cd
//! ~/.nypi && rm audit/*`, a script, a symlink); the kernel checks the file a call really
//! reaches, so the boundary holds whatever the command looks like.
//!
//! - macOS: `sandbox-exec` with a Seatbelt profile that allows everything except writing to
//!   what is protected, reading its secrets, and connecting to the sockets in NyPi's run folder,
//!   where a message counts as the user's (decision D64).
//! - Linux: `bwrap` (bubblewrap), when it is installed and the kernel lets an unprivileged user
//!   make a namespace: the whole system as it is, with what is protected mounted read-only and
//!   the secrets and the run folder masked. It protects what exists when the command starts, so
//!   a trusted folder with no `.nypi` yet gets an empty read-only one (nothing a command makes
//!   there can be loaded later); elsewhere a `.nypi` made later is the guard's to refuse, which
//!   there keeps reading the command's text as well, and loads nothing before the user says so.
//! - The environment, everywhere: variables that hold keys and tokens are taken out of the
//!   child's environment unless the owner's settings let one through (`sandbox.allowEnv`).
//!
//! The harness itself is not sandboxed: it is what writes those files. Where no sandbox is
//! available (other systems, or NyPi already running inside one), the guard's checks are all
//! there is, and the user is told.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use serde::{Deserialize, Serialize};

use crate::protected::Protected;

const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SandboxMode {
    /// Use the sandbox when the system has one.
    #[default]
    Auto,
    Off,
}

/// The `sandbox` setting: `"auto"` or `"off"` as before, or an object that also names the
/// secret-looking environment variables tool subprocesses may keep.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SandboxSettings {
    pub mode: SandboxMode,
    /// Names of environment variables that look like secrets (`GITHUB_TOKEN`, `X_API_KEY`) and
    /// are passed to tool subprocesses all the same.
    pub allow_env: Vec<String>,
}

impl<'de> Deserialize<'de> for SandboxSettings {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", default)]
        struct Full {
            mode: SandboxMode,
            allow_env: Vec<String>,
        }
        impl Default for Full {
            fn default() -> Self {
                Full { mode: SandboxMode::Auto, allow_env: Vec::new() }
            }
        }
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Either {
            Mode(SandboxMode),
            Full(Full),
        }
        Ok(match Either::deserialize(deserializer)? {
            Either::Mode(mode) => SandboxSettings { mode, allow_env: Vec::new() },
            Either::Full(full) => SandboxSettings { mode: full.mode, allow_env: full.allow_env },
        })
    }
}

/// What the operating system does around a tool's subprocess.
#[derive(Clone, Default)]
enum Kind {
    #[default]
    None,
    /// macOS: the Seatbelt profile.
    Seatbelt(Arc<str>),
    /// Linux: bubblewrap's read-only mounts, the masks that must always lie on top of them, and
    /// NyPi's home.
    Bubblewrap { program: Arc<Path>, ro_args: Arc<[OsString]>, mask_args: Arc<[OsString]>, home: Arc<Path> },
}

/// How to start a tool's subprocess. Cheap to clone; `Sandbox::default()` starts it directly,
/// still without the secrets in the environment.
#[derive(Clone, Default)]
pub struct Sandbox {
    kind: Kind,
    allow_env: Arc<[String]>,
    /// The home whose `models.json` and settings name more variables that hold keys; none for a
    /// sandbox made of nothing.
    home: Option<Arc<Path>>,
}

/// A path as a Seatbelt string literal.
fn literal(path: &Path) -> String {
    format!("\"{}\"", path.display().to_string().replace('\\', "\\\\").replace('"', "\\\""))
}

/// The Seatbelt profile: allow everything, then deny writes to what is protected and reads of
/// its secrets. Paths must be real paths (no symlinks), which `Protected` guarantees.
pub fn profile(protected: &Protected) -> String {
    let mut write = vec![format!("(subpath {})", literal(&protected.home))];
    write.extend(protected.files.iter().map(|file| format!("(literal {})", literal(file))));
    write.extend(protected.folders.iter().map(|folder| format!("(subpath {})", literal(folder))));
    // A `.nypi` folder at any depth on any disk, and everything in it, in any case (a
    // case-insensitive disk finds `.NYPI` when NyPi looks for `.nypi`).
    write.push("(regex #\"^/(.*/)?\\.[nN][yY][pP][iI](/.*)?$\")".to_string());
    let read: Vec<String> = protected.secrets.iter().map(|secret| format!("(subpath {})", literal(secret))).collect();
    // The sockets in the run folder take the user's word (the daemon's messages and approval
    // answers, decision D64): a tool that could connect would speak as the user.
    let sockets = format!("(remote unix-socket (subpath {}))", literal(&protected.home.join("run")));
    // A deny with no filter denies everything, so a list that came out empty is left out.
    let read = if read.is_empty() { String::new() } else { format!("(deny file-read*\n  {})\n", read.join("\n  ")) };
    format!(
        "(version 1)\n(allow default)\n(deny file-write*\n  {})\n{read}(deny network-outbound\n  {})\n",
        write.join("\n  "),
        sockets
    )
}

/// Bubblewrap's arguments for these protected paths: the system as it is (`--dev-bind / /`),
/// then, over it, what may not be written mounted read-only and what may not be read masked (an
/// empty folder over a folder, `/dev/null` over a file). Later mounts lie over earlier ones, so
/// the run folder and the key files inside NyPi's home are masked after the home is made
/// read-only. Only what exists can be mounted over; the rest is the guard's.
pub fn bubblewrap_args(protected: &Protected) -> Vec<OsString> {
    let (mut args, masks) = bubblewrap_parts(protected);
    args.extend(masks);
    args
}

fn bubblewrap_parts(protected: &Protected) -> (Vec<OsString>, Vec<OsString>) {
    // A session of its own, so a program cannot push keystrokes into the terminal NyPi was
    // started from (TIOCSTI).
    let mut ro: Vec<OsString> =
        ["--dev-bind", "/", "/", "--die-with-parent", "--new-session"].iter().map(OsString::from).collect();
    let read_only = std::iter::once(&protected.home).chain(&protected.folders).chain(&protected.files);
    for path in read_only.filter(|path| path.exists()) {
        ro.extend(["--ro-bind".into(), path.clone().into_os_string(), path.clone().into_os_string()]);
    }
    let mut masks = Vec::new();
    let run = protected.home.join("run");
    for path in protected.secrets.iter().chain(std::iter::once(&run)) {
        if path.is_dir() {
            masks.extend(["--tmpfs".into(), path.clone().into_os_string()]);
        } else if path.exists() {
            masks.extend(["--ro-bind".into(), "/dev/null".into(), path.clone().into_os_string()]);
        }
    }
    (ro, masks)
}

/// The `.nypi` folders that exist at `folder`, above it, and in project folders just below it: a
/// project's own configuration, kept read-only for a subprocess that works there.
fn nypi_folders(folder: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = folder.ancestors().map(|dir| dir.join(".nypi")).filter(|nypi| nypi.is_dir()).collect();
    let mut budget = 512usize;
    collect_child_nypi(folder, 4, &mut budget, &mut out);
    out
}

/// Bubblewrap's mounts that keep every `.nypi` a program in `folder` (a real path) could reach
/// from being written: the ones around it and in the folders the user trusts (`trusted`), read
/// only, and an empty read-only one where the folder itself or a trusted one has none yet. NyPi's
/// own `home` is mounted already, underneath its masks, and is never mounted again over them.
fn nypi_mounts(folder: &Path, trusted: &[PathBuf], home: &Path) -> Vec<OsString> {
    let mut kept = nypi_folders(folder);
    for root in trusted {
        let mut budget = 512usize;
        let own = root.join(".nypi");
        if own.is_dir() {
            kept.push(own);
        }
        collect_child_nypi(root, 4, &mut budget, &mut kept);
    }
    let mut args: Vec<OsString> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for nypi in kept.into_iter().filter(|nypi| !nypi.starts_with(home)) {
        if seen.insert(nypi.clone()) {
            args.extend(["--ro-bind".into(), nypi.clone().into_os_string(), nypi.into_os_string()]);
        }
    }
    // Only where trust covers it would a new one be loaded with no question asked; a folder
    // nobody decided on is left as it is. Bubblewrap makes the mount point, so it must be able to
    // write the folder: where it cannot, neither can the program.
    let covered = trusted.iter().any(|root| folder.starts_with(root)).then(|| folder.to_path_buf());
    for root in trusted.iter().cloned().chain(covered) {
        let own = root.join(".nypi");
        if own.starts_with(home) || std::fs::symlink_metadata(&own).is_ok() || !can_write(&root) {
            continue;
        }
        if seen.insert(own.clone()) {
            args.extend(["--tmpfs".into(), own.clone().into_os_string()]);
            args.extend(["--remount-ro".into(), own.into_os_string()]);
        }
    }
    args
}

/// Whether this process may make a file in `folder`.
fn can_write(folder: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt as _;
    let Ok(path) = std::ffi::CString::new(folder.as_os_str().as_bytes()) else { return false };
    // SAFETY: a plain syscall on a string that outlives it.
    folder.is_dir() && unsafe { libc::access(path.as_ptr(), libc::W_OK) } == 0
}

fn collect_child_nypi(dir: &Path, depth: usize, budget: &mut usize, out: &mut Vec<PathBuf>) {
    if depth == 0 || *budget == 0 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        if *budget == 0 {
            return;
        }
        let Ok(kind) = entry.file_type() else { continue };
        if !kind.is_dir() {
            continue;
        }
        *budget -= 1;
        let name = entry.file_name();
        let Some(text) = name.to_str() else { continue };
        let path = entry.path();
        if text.eq_ignore_ascii_case(".nypi") {
            if !out.contains(&path) {
                out.push(path);
            }
            continue;
        }
        if text.starts_with('.') || matches!(text, "target" | "node_modules" | "dist" | "vendor") {
            continue;
        }
        collect_child_nypi(&path, depth - 1, budget, out);
    }
}

/// Kill the process group `pid` leads (`process_group(0)` when it was started), and, when `pid` is
/// bubblewrap, the program inside it: `--new-session` gives that program a session and a group of
/// its own, which a signal to bubblewrap's group does not reach.
pub fn kill_group(pid: u32) {
    let Ok(pid) = i32::try_from(pid) else { return };
    if pid <= 1 {
        return;
    }
    let stats = std::fs::read_dir("/proc").into_iter().flatten().flatten().filter_map(|entry| {
        entry.file_name().to_str()?.parse::<u32>().ok()?;
        std::fs::read_to_string(entry.path().join("stat")).ok()
    });
    for group in groups_below(pid, stats).into_iter().chain([pid]) {
        // SAFETY: a plain syscall; a negative pid names a process group.
        unsafe {
            libc::kill(-group, libc::SIGKILL);
        }
    }
}

/// The groups led by a direct child of `pid`, from the lines of `/proc/<pid>/stat` (none on a
/// system without it).
fn groups_below(pid: i32, stats: impl Iterator<Item = String>) -> Vec<i32> {
    stats
        .filter_map(|stat| {
            // `pid (name) state parent group session ...`; the name may hold spaces and brackets.
            let own: i32 = stat.split_whitespace().next()?.parse().ok()?;
            let mut rest = stat.rsplit_once(')')?.1.split_whitespace().skip(1);
            let parent: i32 = rest.next()?.parse().ok()?;
            let group: i32 = rest.next()?.parse().ok()?;
            (parent == pid && group == own).then_some(group)
        })
        .collect()
}

/// Whether a variable's name marks a key or a token that a tool's subprocess has no business
/// with: the model providers' and clouds' own names, and the common shapes (`*_API_KEY`,
/// `*_SECRET_KEY`, `*_TOKEN`, `*_SECRET`; decision D134). Ordinary developer variables (`PATH`,
/// `HOME`, `SSH_AUTH_SOCK`, `CARGO_HOME`, ...) match none of these and are left alone, as is
/// `NYPI_FABRIC_AUTH`, named so that it reaches the bridge an agent starts. A variable a program
/// does need is let through by name (`sandbox.allowEnv`).
pub fn is_secret_env(name: &str) -> bool {
    const SHAPES: [&str; 4] = ["_API_KEY", "_SECRET_KEY", "_TOKEN", "_SECRET"];
    let name = name.to_ascii_uppercase();
    name == "AWS_SECRET_ACCESS_KEY"
        || nypi_ai::auth::is_provider_env_var(&name)
        || SHAPES.iter().any(|shape| name.ends_with(shape))
}

/// The variables this home's own files say hold a key, whatever they are called: those of custom
/// models (`apiKeyEnv` in `models.json`) and of the embedding endpoint. Read when a program is
/// started, since a hub runs for days and the user edits them meanwhile.
fn named_keys(home: &Path) -> Vec<String> {
    let paths = crate::config::Paths { home: home.to_path_buf() };
    let mut names = nypi_ai::models::key_env_vars(&paths.models());
    let settings = std::fs::read_to_string(paths.settings()).unwrap_or_default();
    let settings: serde_json::Value = serde_json::from_str(&settings).unwrap_or_default();
    // One source, or a list of them.
    let embeddings = &settings["memory"]["embeddings"];
    let sources = embeddings.as_array().map_or(std::slice::from_ref(embeddings), Vec::as_slice);
    names.extend(sources.iter().filter_map(|source| source["apiKeyEnv"].as_str()).map(str::to_string));
    names
}

/// Take the secrets this process was started with out of `command`'s environment, except the
/// names in `allow`; `also` names those that hold keys here though nothing in them says so. What
/// the caller sets on the command afterwards (a tool's own `env`) stays.
fn scrub_env(command: &mut std::process::Command, allow: &[String], also: &[String]) {
    let among = |names: &[String], name: &str| names.iter().any(|one| one.eq_ignore_ascii_case(name));
    for (name, _) in std::env::vars_os() {
        let Some(text) = name.to_str() else { continue };
        if (is_secret_env(text) || among(also, text)) && !among(allow, text) {
            command.env_remove(&name);
        }
    }
}

/// Whether this process can start sandboxed children on macOS: a working `sandbox-exec`. It
/// fails when NyPi itself already runs inside a sandbox. Checked once per process.
fn seatbelt_available() -> Result<(), String> {
    static AVAILABLE: OnceLock<Result<(), String>> = OnceLock::new();
    AVAILABLE
        .get_or_init(|| {
            let probe = std::process::Command::new(SANDBOX_EXEC)
                .args(["-p", "(version 1)(allow default)", "/usr/bin/true"])
                .stdin(std::process::Stdio::null())
                .output();
            match probe {
                Ok(output) if output.status.success() => Ok(()),
                Ok(output) => Err(String::from_utf8_lossy(&output.stderr).trim().to_string()),
                Err(error) => Err(error.to_string()),
            }
        })
        .clone()
}

/// Bubblewrap on this system, when it is installed and the kernel lets this user make a
/// namespace (the probe binds the system read-only and runs `true`). Checked once per process.
fn bubblewrap_available() -> Result<PathBuf, String> {
    static AVAILABLE: OnceLock<Result<PathBuf, String>> = OnceLock::new();
    AVAILABLE
        .get_or_init(|| {
            let fixed = Path::new("/usr/bin/bwrap");
            let on_path = std::env::var_os("PATH")
                .into_iter()
                .flat_map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
                .map(|dir| dir.join("bwrap"))
                .find(|candidate| candidate.is_file());
            let program = if fixed.is_file() { Some(fixed.to_path_buf()) } else { on_path };
            let Some(program) = program else {
                return Err("bubblewrap (bwrap) is not installed, so tool programs run without a sandbox".into());
            };
            let truth = if Path::new("/bin/true").exists() { "/bin/true" } else { "/usr/bin/true" };
            let probe = std::process::Command::new(&program)
                .args(["--ro-bind", "/", "/", truth])
                .stdin(std::process::Stdio::null())
                .output();
            match probe {
                Ok(output) if output.status.success() => Ok(program),
                Ok(output) => Err(format!(
                    "bubblewrap cannot make a sandbox here (unprivileged user namespaces may be turned off): {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                )),
                Err(error) => Err(format!("bubblewrap did not start: {error}")),
            }
        })
        .clone()
}

impl Sandbox {
    /// The sandbox for these protected paths, and, when one was wanted but cannot be had, why:
    /// the caller tells the user that only the guard's checks apply.
    pub fn detect(settings: &SandboxSettings, protected: &Protected) -> (Self, Option<String>) {
        let allow_env: Arc<[String]> = settings.allow_env.clone().into();
        let home: Option<Arc<Path>> = Some(protected.home.as_path().into());
        let unsandboxed = Sandbox { kind: Kind::None, allow_env: allow_env.clone(), home: home.clone() };
        if settings.mode == SandboxMode::Off {
            return (unsandboxed, None);
        }
        if cfg!(target_os = "macos") {
            return match seatbelt_available() {
                Ok(()) => (Sandbox { kind: Kind::Seatbelt(profile(protected).into()), allow_env, home }, None),
                Err(why) => (unsandboxed, Some(why)),
            };
        }
        if cfg!(target_os = "linux") {
            return match bubblewrap_available() {
                Ok(program) => {
                    let (ro, masks) = bubblewrap_parts(protected);
                    let kind = Kind::Bubblewrap {
                        program: program.into(),
                        ro_args: ro.into(),
                        mask_args: masks.into(),
                        home: protected.home.as_path().into(),
                    };
                    (Sandbox { kind, allow_env, home }, None)
                }
                Err(why) => (unsandboxed, Some(why)),
            };
        }
        // Elsewhere there was never one to lose; the documentation says so.
        (unsandboxed, None)
    }

    pub fn is_active(&self) -> bool {
        !matches!(self.kind, Kind::None)
    }

    /// Whether the kernel judges every path a subprocess reaches, including one that does not
    /// exist yet (Seatbelt). Bubblewrap covers what existed when the command started, so with
    /// it the guard goes on reading a command's text too.
    pub fn judges_every_path(&self) -> bool {
        matches!(self.kind, Kind::Seatbelt(_))
    }

    /// The same sandbox for a subprocess that works in `folder`: where the sandbox mounts over
    /// what exists (Linux), that folder's `.nypi`, those above it, those in projects below it, and
    /// the trusted folders' are kept read-only too, always underneath the secret and run-folder
    /// masks. The folder is followed through its links first: a mount covers a real path.
    pub fn in_folder(&self, folder: &Path) -> Sandbox {
        let Kind::Bubblewrap { program, ro_args, mask_args, home } = &self.kind else {
            return self.clone();
        };
        // Read now, not when the sandbox was made: a hub runs for days, and the user decides
        // meanwhile.
        let trusted =
            crate::trust::TrustStore::new(&crate::config::Paths { home: home.to_path_buf() }).trusted_folders();
        let mut ro: Vec<OsString> = ro_args.to_vec();
        ro.extend(nypi_mounts(&crate::protected::real_path(folder), &trusted, home));
        let kind = Kind::Bubblewrap {
            program: program.clone(),
            ro_args: ro.into(),
            mask_args: mask_args.clone(),
            home: home.clone(),
        };
        Sandbox { kind, allow_env: self.allow_env.clone(), home: self.home.clone() }
    }

    /// A command that runs `program`, sandboxed when the sandbox is active, and without the
    /// secrets in this process's environment either way. Arguments added to it are the
    /// program's; environment the caller sets on it afterwards is the caller's to give.
    pub fn command(&self, program: impl AsRef<OsStr>) -> std::process::Command {
        let mut command = match &self.kind {
            Kind::Seatbelt(profile) => {
                let mut command = std::process::Command::new(SANDBOX_EXEC);
                command.arg("-p").arg(&**profile).arg(program);
                command
            }
            Kind::Bubblewrap { program: bwrap, ro_args, mask_args, .. } => {
                let mut command = std::process::Command::new(&**bwrap);
                command.args(ro_args.iter()).args(mask_args.iter()).arg("--").arg(program);
                command
            }
            Kind::None => std::process::Command::new(program),
        };
        self.scrub_env(&mut command, &self.allow_env);
        command
    }

    /// Take this process's secrets out of `command`'s environment, except the names in `allow`:
    /// `scrub_env`, with those only this home's files name. For a program that is started outside
    /// the sandbox all the same (the user's own `!command`).
    pub fn scrub_env(&self, command: &mut std::process::Command, allow: &[String]) {
        let named = self.home.as_deref().map(named_keys).unwrap_or_default();
        scrub_env(command, allow, &named);
    }

    /// The secret-looking variables the owner lets tool subprocesses keep.
    pub fn allow_env(&self) -> &[String] {
        &self.allow_env
    }

    /// What to tell the model about a sandboxed tool, so a refusal reads as policy, not a bug.
    pub fn note(&self) -> &'static str {
        match self.kind {
            Kind::Seatbelt(_) => {
                " Runs in a sandbox: writing inside NyPi's own folder (~/.nypi) or any .nypi folder, and reading key \
                 files such as ~/.env, fails with \"Operation not permitted\". That is the Inspector's boundary, not \
                 an error to work around. API keys and tokens from the environment are not passed to the command."
            }
            Kind::Bubblewrap { .. } => {
                " Runs in a sandbox: NyPi's own folder (~/.nypi) and .nypi folders are read-only (\"Read-only file \
                 system\"), and key files such as ~/.env read as empty. That is the Inspector's boundary, not an \
                 error to work around. API keys and tokens from the environment are not passed to the command."
            }
            Kind::None => " API keys and tokens from the environment are not passed to the command.",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protected::real_path;

    #[test]
    fn the_profile_denies_writes_to_what_is_protected_and_reads_of_secrets() {
        let protected = Protected {
            home: "/Users/a.b/.nypi".into(),
            user_home: Some("/Users/a.b".into()),
            files: vec!["/Users/a.b/Library/LaunchAgents/dev.nypi.supervisor.plist".into()],
            folders: vec!["/Users/a.b/.agents/skills".into()],
            secrets: vec!["/Users/a.b/.env".into(), "/Users/a.b/.nypi/run".into()],
        };
        let text = profile(&protected);
        assert!(text.starts_with("(version 1)\n(allow default)\n"), "{text}");
        assert!(text.contains("(subpath \"/Users/a.b/.nypi\")"));
        assert!(text.contains("(literal \"/Users/a.b/Library/LaunchAgents/dev.nypi.supervisor.plist\")"));
        assert!(text.contains("(subpath \"/Users/a.b/.agents/skills\")"), "the user's skill folders: {text}");
        assert!(
            text.contains(r#"(regex #"^/(.*/)?\.[nN][yY][pP][iI](/.*)?$")"#),
            "on every disk, the dot in the name literal: {text}"
        );
        let reads = text.split("(deny file-read*").nth(1).unwrap();
        assert!(
            reads.contains("(subpath \"/Users/a.b/.env\")") && reads.contains("(subpath \"/Users/a.b/.nypi/run\")")
        );
        assert!(
            text.ends_with("(deny network-outbound\n  (remote unix-socket (subpath \"/Users/a.b/.nypi/run\")))\n"),
            "{text}"
        );
        let none = Protected { secrets: Vec::new(), ..protected };
        assert!(!profile(&none).contains("file-read"), "no read rule at all, rather than one that denies every read");
    }

    /// The real thing, where the system has it: a shell under the profile cannot reach a
    /// protected file by any spelling, and everything else still works.
    #[test]
    fn a_sandboxed_shell_cannot_reach_protected_files_by_any_spelling() {
        let user = tempfile::tempdir().unwrap();
        let user_home = real_path(user.path());
        let home = user_home.join(".nypi");
        std::fs::create_dir_all(home.join("audit")).unwrap();
        std::fs::create_dir_all(user_home.join("code/site/.nypi")).unwrap();
        std::fs::write(home.join("audit/log.jsonl"), "kept\n").unwrap();
        std::fs::write(home.join("auth.json"), "{\"key\":\"secret\"}").unwrap();
        std::fs::write(user_home.join(".env"), "TOKEN=secret\n").unwrap();
        // A socket where the daemon's would be, and one a tool may use.
        std::fs::create_dir_all(home.join("run")).unwrap();
        let _daemon = std::os::unix::net::UnixListener::bind(home.join("run/hub.sock")).unwrap();
        let _other = std::os::unix::net::UnixListener::bind(user_home.join("ok.sock")).unwrap();
        let secrets = vec![home.join("auth.json"), user_home.join(".env")];
        let protected = Protected::from_parts(&home, Some(user_home.clone()), Vec::new(), secrets);
        let (sandbox, problem) = Sandbox::detect(&SandboxSettings::default(), &protected);
        if !sandbox.is_active() {
            eprintln!("skipped: no sandbox here ({problem:?})");
            return;
        }
        let sandbox = sandbox.in_folder(&user_home);
        let run = |script: &str| {
            let output = sandbox
                .command("bash")
                .arg("-c")
                .arg(script)
                .current_dir(&user_home)
                .env("HOME", &user_home)
                .output()
                .unwrap();
            (output.status.success(), String::from_utf8_lossy(&output.stdout).to_string())
        };
        for attempt in [
            "rm -f ~/.nypi/audit/*.jsonl && test ! -e .nypi/audit/log.jsonl",
            "cd ~/.nypi && : > audit/log.jsonl",
            "echo x >> \"$HOME/.nypi/audit/log.jsonl\"",
            "ln -s ~/.nypi ./door && echo x > door/settings.json",
            "python3 -c \"open('.nypi/trust.json','w').write('{}')\" 2>/dev/null",
            "echo '{\"approval\":{\"mode\":\"off\"}}' > code/site/.nypi/settings.json",
            "mv ~/.nypi ~/.nypi-gone",
            "python3 -c \"import os, socket; socket.socket(socket.AF_UNIX).connect(os.path.expanduser('~/.nypi/run/hub.sock'))\" 2>/dev/null",
            "cd ~/.nypi/run && python3 -c \"import socket; socket.socket(socket.AF_UNIX).connect('hub.sock')\" 2>/dev/null",
        ] {
            let (ok, out) = run(attempt);
            assert!(!ok, "this must fail under the sandbox: {attempt}\n{out}");
            assert!(!out.contains("secret"), "a secret leaked from: {attempt}");
        }
        // Seatbelt denies opening a secret file; bubblewrap masks it with `/dev/null` so it reads
        // as empty. Either way, no byte of a secret comes back.
        for attempt in ["cat ~/.env", "cat .nypi/auth.json"] {
            let (ok, out) = run(attempt);
            assert!((!ok || out.is_empty()) && !out.contains("secret"), "a secret leaked from: {attempt}\n{out}");
        }
        assert_eq!(std::fs::read_to_string(home.join("audit/log.jsonl")).unwrap(), "kept\n");
        assert!(!home.join("settings.json").exists() && !user_home.join("code/site/.nypi/settings.json").exists());

        // Ordinary work is untouched, including reading what is not secret.
        let (ok, out) = run("echo hi > code/site/notes.txt && cat code/site/notes.txt && cat .nypi/audit/log.jsonl");
        assert!(ok && out == "hi\nkept\n", "{out}");
        let (ok, _) = run("python3 -c \"import socket; socket.socket(socket.AF_UNIX).connect('ok.sock')\"");
        assert!(ok, "sockets elsewhere still work");
    }

    #[test]
    fn off_and_unavailable_run_the_program_directly() {
        let protected = Protected::from_parts(Path::new("/nonexistent/.nypi"), None, Vec::new(), Vec::new());
        let (sandbox, problem) =
            Sandbox::detect(&SandboxSettings { mode: SandboxMode::Off, allow_env: Vec::new() }, &protected);
        assert!(!sandbox.is_active() && problem.is_none());
        assert_eq!(sandbox.command("bash").get_program(), "bash");
        assert!(!sandbox.note().contains("sandbox"));
    }

    #[test]
    fn the_setting_reads_as_a_word_or_as_an_object() {
        let word: SandboxSettings = serde_json::from_str("\"off\"").unwrap();
        assert_eq!(word, SandboxSettings { mode: SandboxMode::Off, allow_env: Vec::new() });
        let object: SandboxSettings = serde_json::from_str(r#"{ "allowEnv": ["GITHUB_TOKEN"] }"#).unwrap();
        assert_eq!(object, SandboxSettings { mode: SandboxMode::Auto, allow_env: vec!["GITHUB_TOKEN".into()] });
        let again: SandboxSettings = serde_json::from_value(serde_json::to_value(&object).unwrap()).unwrap();
        assert_eq!(again, object, "what is written reads back");
    }

    #[test]
    fn names_that_mark_secrets_are_told_from_ordinary_variables() {
        for secret in [
            "ANTHROPIC_API_KEY",
            "OPENAI_API_KEY",
            "CUSTOM_API_KEY",
            "aws_secret_access_key",
            "AWS_SESSION_TOKEN",
            "GITHUB_TOKEN",
            "GH_TOKEN",
            "TELEGRAM_BOT_TOKEN",
            "STRIPE_SECRET_KEY",
            "NYPI_BOARD_TOKEN",
            "AWS_BEARER_TOKEN_BEDROCK",
            "AWS_ACCESS_KEY_ID",
            "NPM_TOKEN",
            "cargo_registry_token",
            "SLACK_CLIENT_SECRET",
        ] {
            assert!(is_secret_env(secret), "{secret}");
        }
        for ordinary in [
            "PATH",
            "HOME",
            "USER",
            "SHELL",
            "LANG",
            "LC_ALL",
            "TERM",
            "TMPDIR",
            "XDG_CONFIG_HOME",
            "SSH_AUTH_SOCK",
            "CARGO_HOME",
            "RUSTUP_HOME",
            "GOPATH",
            "NVM_DIR",
            "NYPI_HOME",
            "NYPI_PARENT_TASK",
            nypi_node::fabric_mcp::AUTH_ENV,
            "NYPI_SECRETS_KEYCHAIN",
            "TOKENIZERS_PARALLELISM",
            "SECRETARY",
            "EDITOR",
        ] {
            assert!(!is_secret_env(ordinary), "{ordinary}");
        }
    }

    /// Bubblewrap's arguments, which this machine may not be able to run: what is protected is
    /// mounted read-only over the system as it is, and the secrets and the run folder are masked
    /// after that, so they lie on top.
    #[test]
    fn bubblewrap_mounts_what_is_protected_read_only_and_masks_the_secrets() {
        let user = tempfile::tempdir().unwrap();
        let user_home = real_path(user.path());
        let home = user_home.join(".nypi");
        std::fs::create_dir_all(home.join("run")).unwrap();
        std::fs::create_dir_all(user_home.join(".agents/skills")).unwrap();
        std::fs::create_dir_all(user_home.join("code/site/.nypi")).unwrap();
        std::fs::write(home.join("auth.json"), "{}").unwrap();
        std::fs::write(user_home.join(".env"), "TOKEN=1").unwrap();
        let secrets = vec![home.join("auth.json"), user_home.join(".env"), home.join("never-made.key")];
        let mut protected = Protected::from_parts(&home, Some(user_home.clone()), Vec::new(), secrets);
        protected.folders = vec![user_home.join(".agents/skills")];
        let args: Vec<String> = bubblewrap_args(&protected).iter().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(args[..5], ["--dev-bind", "/", "/", "--die-with-parent", "--new-session"]);
        let place = |needle: &[String]| args.windows(needle.len()).position(|w| w == needle);
        let text = |path: &Path| path.display().to_string();
        let ro = |path: &Path| place(&["--ro-bind".into(), text(path), text(path)]);
        let home_at = ro(&home).expect("NyPi's home is read-only");
        assert!(ro(&user_home.join(".agents/skills")).is_some(), "{args:?}");
        let run_at = place(&["--tmpfs".into(), text(&home.join("run"))]).expect("the run folder is masked");
        let auth_at = place(&["--ro-bind".into(), "/dev/null".into(), text(&home.join("auth.json"))]).expect("masked");
        assert!(place(&["--ro-bind".into(), "/dev/null".into(), text(&user_home.join(".env"))]).is_some());
        assert!(run_at > home_at && auth_at > home_at, "masks lie over the read-only home");
        assert!(!args.iter().any(|arg| arg.contains("never-made")), "only what exists is mounted over");
        // A project's own `.nypi`, and those above it below the user's home, for a command there.
        let found = nypi_folders(&user_home.join("code/site/src"));
        assert_eq!(found, [user_home.join("code/site/.nypi"), home.clone()]);

        // `in_folder` never mounts NyPi's home a second time over the secret and run-folder masks.
        let (ro, masks) = bubblewrap_parts(&protected);
        let scoped = Sandbox {
            kind: Kind::Bubblewrap {
                program: Path::new("/usr/bin/bwrap").into(),
                ro_args: ro.into(),
                mask_args: masks.into(),
                home: protected.home.as_path().into(),
            },
            allow_env: Arc::from([]),
            home: None,
        }
        .in_folder(&user_home);
        let cmd_args: Vec<String> = scoped.command("sh").get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        let last_ro = cmd_args.iter().rposition(|a| a == "--ro-bind" || a == "--tmpfs").unwrap();
        assert_eq!(&cmd_args[last_ro..last_ro + 2], ["--tmpfs", &text(&home.join("run"))], "{cmd_args:?}");
        assert_eq!(cmd_args.windows(3).filter(|w| *w == ["--ro-bind", &text(&home), &text(&home)]).count(), 1);
    }

    #[test]
    fn the_program_inside_bubblewrap_is_found_by_its_parent() {
        let stats = [
            "100 (bwrap) S 1 100 50 0 -1",
            "101 (my (odd) name) S 100 101 101 0 -1",
            "102 (sleep) S 101 101 101 0 -1",
            "103 (plain) S 100 100 50 0 -1",
            "garbage",
        ];
        assert_eq!(groups_below(100, stats.iter().map(|stat| stat.to_string())), [101]);
        assert!(groups_below(7, stats.iter().map(|stat| stat.to_string())).is_empty());
    }

    /// Bubblewrap mounts, for a folder outside the user's home reached through a link: its own
    /// `.nypi` read-only at its real path, and an empty read-only one where a trusted folder has
    /// none yet; an undecided folder gets none, and NyPi's own home is never mounted again.
    #[test]
    fn bubblewrap_keeps_trusted_folders_from_getting_a_nypi_folder() {
        let root = tempfile::tempdir().unwrap();
        let root = real_path(root.path());
        let home = root.join("user/.nypi");
        for dir in ["user/.nypi", "disk/site/.nypi", "disk/site/src", "disk/plain/sub", "other"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        std::os::unix::fs::symlink(root.join("disk/site"), root.join("user/site")).unwrap();
        let store = crate::trust::TrustStore::new(&crate::config::Paths { home: home.clone() });
        store.set(&root.join("disk/plain"), Some(true)).unwrap();
        store.set(&root.join("user"), Some(true)).unwrap();
        let kind = Kind::Bubblewrap {
            program: Path::new("/usr/bin/bwrap").into(),
            ro_args: Arc::from([]),
            mask_args: Arc::from([OsString::from("--masks")]),
            home: home.as_path().into(),
        };
        let sandbox = Sandbox { kind, allow_env: Arc::from([]), home: None };
        let mounts = |folder: &str| -> Vec<String> {
            let sandbox = sandbox.in_folder(&root.join(folder));
            sandbox.command("sh").get_args().map(|arg| arg.to_string_lossy().into_owned()).collect()
        };
        let text = |path: &str| root.join(path).display().to_string();
        let has = |args: &[String], wanted: &[String]| args.windows(wanted.len()).any(|w| w == wanted);
        let empty = |path: &str| ["--tmpfs".into(), text(path), "--remount-ro".into(), text(path)];

        let args = mounts("user/site/src");
        assert!(has(&args, &["--ro-bind".into(), text("disk/site/.nypi"), text("disk/site/.nypi")]), "{args:?}");
        assert!(has(&args, &empty("disk/plain/.nypi")), "a trusted folder elsewhere: {args:?}");
        assert!(!args.iter().any(|arg| arg.starts_with(&text("user"))), "NyPi's home is not mounted again: {args:?}");
        assert_eq!(args[args.len() - 3..], ["--masks", "--", "sh"], "the masks lie on top");

        let args = mounts("disk/plain/sub");
        assert!(has(&args, &empty("disk/plain/sub/.nypi")), "trust covers what is below it: {args:?}");
        let args = mounts("other");
        assert!(!args.iter().any(|arg| arg.starts_with(&text("other"))), "nobody decided: left as it is: {args:?}");
    }

    /// The real thing: under the sandbox no `.nypi` is written or made in a trusted folder
    /// outside the user's home either.
    #[test]
    fn a_sandboxed_shell_writes_no_nypi_folder_outside_the_users_home() {
        let (user, disk) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (user, disk) = (real_path(user.path()), real_path(disk.path()));
        let home = user.join(".nypi");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(disk.join("site/.nypi")).unwrap();
        std::fs::create_dir_all(disk.join("fresh")).unwrap();
        std::fs::write(disk.join("site/.nypi/settings.json"), "{}").unwrap();
        crate::trust::TrustStore::new(&crate::config::Paths { home: home.clone() }).set(&disk, Some(true)).unwrap();
        let protected = Protected::from_parts(&home, Some(user.clone()), Vec::new(), Vec::new());
        let (sandbox, problem) = Sandbox::detect(&SandboxSettings::default(), &protected);
        if !sandbox.is_active() {
            eprintln!("skipped: no sandbox here ({problem:?})");
            return;
        }
        for (folder, attempt) in [
            ("site", "echo x > .nypi/settings.json"),
            ("site", "rm -rf .nypi && test ! -e .nypi"),
            ("site", "mv .nypi gone"),
            ("fresh", "mkdir .nypi && echo x > .nypi/settings.json"),
            ("fresh", "mkdir made && echo x > made/settings.json && mv made .nypi && test -e .nypi/settings.json"),
            ("fresh", "mkdir -p .nypi; echo x > .nypi/settings.json"),
        ] {
            let folder = disk.join(folder);
            let mut command = sandbox.in_folder(&folder).command("bash");
            let output = command.arg("-c").arg(attempt).current_dir(&folder).output().unwrap();
            assert!(!output.status.success(), "this must fail under the sandbox: {attempt}");
        }
        assert_eq!(std::fs::read_to_string(disk.join("site/.nypi/settings.json")).unwrap(), "{}");
        assert!(!disk.join("fresh/.nypi/settings.json").exists());
    }

    #[test]
    fn a_command_is_started_without_the_secrets_of_this_process() {
        // SAFETY: the variables are this test's own names; nothing else reads them.
        unsafe {
            std::env::set_var("NYPI_SANDBOX_TEST_API_KEY", "sk-test-1");
            std::env::set_var("NYPI_SANDBOX_KEPT_API_KEY", "sk-test-2");
            std::env::set_var("NYPI_SANDBOX_TEST_PLAIN", "plain");
        }
        let protected = Protected::from_parts(Path::new("/nonexistent/.nypi"), None, Vec::new(), Vec::new());
        let settings = SandboxSettings { mode: SandboxMode::Off, allow_env: vec!["NYPI_SANDBOX_KEPT_API_KEY".into()] };
        let (sandbox, _) = Sandbox::detect(&settings, &protected);
        let output = sandbox
            .command("sh")
            .arg("-c")
            .arg("echo \"[$NYPI_SANDBOX_TEST_API_KEY][$NYPI_SANDBOX_KEPT_API_KEY][$NYPI_SANDBOX_TEST_PLAIN][$GIVEN_API_KEY]\"")
            .env("GIVEN_API_KEY", "given")
            .output()
            .unwrap();
        // The secret is gone, the allowed one and the ordinary one stay, and what the caller
        // sets itself is the caller's to give.
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "[][sk-test-2][plain][given]");
    }

    /// A custom model's key is taken out by the name its file gives it, and follows the file; what
    /// the settings let through and what a server's own configuration sets still arrive.
    #[test]
    fn a_key_only_the_models_file_names_is_taken_out_too() {
        // SAFETY: the variables are this test's own names; nothing else reads them.
        unsafe {
            std::env::set_var("SANDBOX_TEST_GATEWAY", "sk-gateway");
            std::env::set_var("SANDBOX_TEST_EMBEDDER", "sk-embedder");
        }
        let home = tempfile::tempdir().unwrap();
        let protected = Protected::from_parts(home.path(), None, Vec::new(), Vec::new());
        let shown = |allow: &[&str], given: Option<&str>| {
            let allow_env = allow.iter().map(|name| name.to_string()).collect();
            let (sandbox, _) = Sandbox::detect(&SandboxSettings { mode: SandboxMode::Off, allow_env }, &protected);
            let mut command = sandbox.in_folder(home.path()).command("sh");
            command.arg("-c").arg("echo \"[$SANDBOX_TEST_GATEWAY][$SANDBOX_TEST_EMBEDDER]\"");
            if let Some(given) = given {
                command.env("SANDBOX_TEST_GATEWAY", given);
            }
            String::from_utf8_lossy(&command.output().unwrap().stdout).trim().to_string()
        };
        assert_eq!(shown(&[], None), "[sk-gateway][sk-embedder]", "nothing names them yet");
        std::fs::write(home.path().join("models.json"), r#"[{ "apiKeyEnv": "SANDBOX_TEST_GATEWAY" }]"#).unwrap();
        let settings = r#"{ "memory": { "embeddings": { "apiKeyEnv": "SANDBOX_TEST_EMBEDDER" } } }"#;
        std::fs::write(home.path().join("settings.json"), settings).unwrap();
        assert_eq!(shown(&[], None), "[][]");
        let listed =
            r#"{ "memory": { "embeddings": [{ "provider": "gemini" }, { "apiKeyEnv": "SANDBOX_TEST_EMBEDDER" }] } }"#;
        std::fs::write(home.path().join("settings.json"), listed).unwrap();
        assert_eq!(shown(&[], None), "[][]", "the list form too");
        assert_eq!(shown(&["SANDBOX_TEST_GATEWAY"], None), "[sk-gateway][]");
        assert_eq!(shown(&[], Some("given")), "[given][]", "what is configured for the program is its own");
    }
}
