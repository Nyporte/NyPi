//! The guard: what never runs (docs/architecture.md §3.5). Its rules for commands target what
//! is catastrophic and never routine; its rules for files resolve a path as the tool would and
//! check it against `Protected`; an external agent's action is judged by its ACP kind as the NyPi
//! tool it is like (decision D109). A call it refuses is refused before anyone is asked.

use std::path::{Path, PathBuf};

use regex::Regex;
use serde_json::{Value, json};

use super::shell::{Reading, Run};
use crate::config::Paths;
use crate::protected::{Protected, lexical_path, real_path};

/// The guard: what never runs. Its rules for commands are deliberately conservative: they
/// target what is catastrophic and never routine, so normal development is not interrupted.
/// Its rules for files are exact for the tools that name a path (`write`, `edit`, `read`, and
/// the search tools): the path is resolved as the tool resolves it and followed through
/// symlinks, then checked against `Protected`. A `bash` command only has text to check, which a
/// shell can spell endlessly; where the tool sandbox is active the kernel does that job and the
/// text is not second-guessed, elsewhere the guard checks file operands, redirections and indirect paths.
pub struct Guard {
    dangerous_commands: Vec<(Regex, &'static str)>,
    /// Where the tools it checks run. On another device, paths are that device's and its own
    /// guard (the node's gate) judges them on its own disk; here only commands are judged.
    pub(super) disk: Disk,
    pub(super) protected: Protected,
    /// The directory the tools resolve relative paths against.
    pub(super) cwd: PathBuf,
    /// The tool sandbox enforces `protected` on subprocesses.
    pub(super) sandboxed: bool,
    /// NyPi's home as a command may spell it: as configured, and with symlinks resolved; in
    /// lower case, as the command is looked at.
    home_spellings: Vec<String>,
    /// Secret files and folders as an unsandboxed command may spell them, in lower case too.
    secret_spellings: Vec<String>,
    agents_dir: PathBuf,
    goals: PathBuf,
}

/// Which machine's disk a guard's paths are on.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Disk {
    Here,
    /// Another device, with the user's home there when its node said.
    Device {
        home: Option<PathBuf>,
    },
}

impl Guard {
    /// The guard for tools that run on another device (`cwd` is a folder there): it refuses
    /// what is never acceptable anywhere, and leaves paths to that device's own guard, since
    /// following them on this computer's disk would judge the wrong files. The approval policy
    /// takes the device's home for `~` and its shell and security setup.
    pub fn at_device(mut self, home: Option<PathBuf>) -> Self {
        self.disk = Disk::Device { home };
        self
    }

    pub fn new(paths: &Paths, cwd: &Path, protected: Protected, sandboxed: bool) -> Self {
        let rules: [(&str, &str); 6] = [
            (r"\bmkfs(\.\w+)?\b", "formatting a filesystem"),
            (r"\bdd\b[^|;&]*\bof=/dev/", "writing raw data to a device"),
            (r":\(\)\s*\{\s*:\s*\|\s*:\s*&\s*\}\s*;\s*:", "fork bomb"),
            (r"\bchmod\s+(-[a-zA-Z]*R[a-zA-Z]*\s+)0?777\s+/(\s|$)", "making the whole filesystem world-writable"),
            (r">\s*/dev/(sd[a-z]|disk\d|nvme\d)", "overwriting a block device"),
            (r"\bdiskutil\s+(erase|zeroDisk|secureErase)", "erasing a disk"),
        ];
        let dangerous_commands = rules.iter().map(|(pattern, why)| (Regex::new(pattern).unwrap(), *why)).collect();
        let secret_spellings = secret_spellings(paths, &protected, cwd);
        Guard {
            dangerous_commands,
            disk: Disk::Here,
            protected,
            cwd: cwd.to_path_buf(),
            sandboxed,
            home_spellings: [&paths.home, &real_path(&paths.home)]
                .map(|home| home.display().to_string().to_lowercase())
                .to_vec(),
            secret_spellings,
            agents_dir: real_path(&paths.home.join("agents")),
            goals: real_path(&paths.goals()),
        }
    }

    /// The path a tool would reach for this argument.
    fn target(&self, arguments: &Value, key: &str) -> PathBuf {
        let raw = arguments[key].as_str().unwrap_or(".");
        real_path(&crate::tools::resolve_path(&self.cwd, raw))
    }

    /// The path `read` would reach: it also tries the name forms macOS stores, so the guard
    /// must look at the file those find, not at the spelling.
    fn read_target(&self, arguments: &Value) -> PathBuf {
        let raw = arguments["path"].as_str().unwrap_or(".");
        real_path(&crate::tools::resolve_read_path(&self.cwd, raw))
    }

    /// Changing directory changes the spelling of relative secret paths. Derive the
    /// relevant suffixes once instead of pairing every argument with every directory.
    fn reads_secret(&self, reading: &Reading) -> bool {
        let mut relative = std::collections::HashSet::new();
        for dir in &reading.directories {
            let dir = dir.trim_end_matches('/').to_lowercase() + "/";
            for name in &self.secret_spellings {
                if let Some(suffix) = name.strip_prefix(&dir) {
                    relative.insert(suffix);
                }
            }
        }
        reading.read_operands().any(|word| {
            let text = word.to_lowercase();
            mentions_secret(&text, self.secret_spellings.iter().map(String::as_str).chain(relative.iter().copied()))
        })
    }

    /// Why this call must not run, or None when it is allowed.
    pub fn check(&self, tool: &str, arguments: &Value) -> Option<String> {
        if let Some(command) = scheduled_command(tool, arguments) {
            return self.check("bash", &json!({ "command": command }));
        }
        match tool {
            "bash" => {
                let command = arguments["command"].as_str().unwrap_or_default();
                if let Some((_, why)) = self.dangerous_commands.iter().find(|(re, _)| re.is_match(command)) {
                    return Some(format!("{why} (`{command}`)"));
                }
                let reading = super::shell::read(command);
                if let Some(why) = never_run(&reading) {
                    return Some(format!("{why} (`{command}`)"));
                }
                if self.sandboxed || self.disk != Disk::Here {
                    return None;
                }
                // Shell data, input operands and write destinations have different roles.
                if self.reads_secret(&reading) {
                    return Some("a command that names keys or tokens, which tools never read".to_string());
                }
                reading.writes_matching(|word| {
                    let path = word.to_lowercase();
                    path.contains(".nypi") || self.home_spellings.iter().any(|home| path.contains(home))
                }).then(|| {
                    "a command that names NyPi's own folder (or a .nypi folder) and can write: those are changed only \
                     by the harness and the user"
                        .to_string()
                })
            }
            _ if self.disk != Disk::Here => None,
            "write" | "edit" => {
                let path = self.target(arguments, "path");
                if path.file_name().is_some_and(|n| n == "self.md") && path.starts_with(&self.agents_dir) {
                    return Some(
                        "the self prompt changes only through the self_prompt tool, which versions every edit".into(),
                    );
                }
                if path == self.goals {
                    return Some(
                        "the goals file changes only through the goals tool, which versions every edit".into(),
                    );
                }
                self.protected.write_denied(&path)
            }
            "read" => self.protected.read_denied(&self.read_target(arguments)),
            "grep" | "find" | "ls" => self.protected.read_denied(&self.target(arguments, "path")),
            // A specialist works where it is sent; NyPi's own folders are no workspace.
            "delegate" => arguments["cwd"].as_str().and_then(|_| {
                self.protected
                    .write_denied(&self.target(arguments, "cwd"))
                    .map(|why| format!("a specialist cannot be given that folder to work in: {why}"))
            }),
            _ => None,
        }
    }
}

impl Guard {
    /// The guard's rules for an action of an external agent (decision D109), judged by its ACP
    /// kind as the NyPi tool it is like: a command as `bash`, a change to a path as `write`, a
    /// read as `read`. Every path it names is checked, and every string argument that holds a
    /// command, so an agent that names its tools differently is judged the same.
    pub fn check_external(&self, kind: &str, arguments: &Value, locations: &[String]) -> Option<String> {
        let mut paths: Vec<String> = locations.to_vec();
        let mut commands = Vec::new();
        collect_external(arguments, &mut paths, &mut commands);
        for command in &commands {
            if let Some(why) = self.check("bash", &json!({ "command": command })) {
                return Some(why);
            }
        }
        let writes = !matches!(kind, "read" | "search" | "fetch" | "think");
        for path in &paths {
            let args = json!({ "path": path });
            let refused = if writes { self.check("write", &args) } else { self.check("read", &args) };
            // Reading what tools never read is refused for every kind of action.
            let refused = refused.or_else(|| self.check("read", &args));
            if refused.is_some() {
                return refused;
            }
        }
        None
    }
}
/// The paths and commands in an external agent's arguments, by the keys such agents use.
pub(super) fn collect_external(value: &Value, paths: &mut Vec<String>, commands: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            for (key, value) in map {
                let key = key.to_ascii_lowercase();
                match value.as_str() {
                    Some(text) if ["commandline", "command", "cmd", "script"].contains(&key.as_str()) => {
                        commands.push(text.to_string());
                    }
                    Some(text)
                        if key.contains("path")
                            || key.contains("file")
                            || ["cwd", "dir", "directory", "target", "source", "destination"]
                                .contains(&key.as_str()) =>
                    {
                        paths.push(text.to_string());
                    }
                    _ => collect_external(value, paths, commands),
                }
            }
        }
        Value::Array(items) => items.iter().for_each(|item| collect_external(item, paths, commands)),
        _ => {}
    }
}

/// The command a `schedule` call would run unattended later, checked now as if it ran now.
pub(super) fn scheduled_command<'a>(tool: &str, arguments: &'a Value) -> Option<&'a str> {
    (tool == "schedule" && arguments["action"] == "add" && arguments["trigger"]["kind"] == "command")
        .then(|| arguments["trigger"]["command"].as_str())
        .flatten()
}

fn secret_spellings(paths: &Paths, protected: &Protected, cwd: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let cwd = real_path(cwd);
    for secret in &protected.secrets {
        if let Ok(relative) = secret.strip_prefix(&cwd) {
            out.push(relative.display().to_string());
        }
        out.push(secret.display().to_string());
        if let Ok(rest) = secret.strip_prefix("/private") {
            out.push(Path::new("/").join(rest).display().to_string());
        }
        if let Ok(rel) = secret.strip_prefix(&protected.home) {
            out.push(paths.home.join(rel).display().to_string());
            out.push(format!(".nypi/{}", rel.display()));
        }
        if let Some(user) = &protected.user_home
            && let Ok(rel) = secret.strip_prefix(user)
        {
            out.push(format!("~/{}", rel.display()));
            out.push(format!("$HOME/{}", rel.display()));
            out.push(format!("${{HOME}}/{}", rel.display()));
        }
    }
    let mut out: Vec<String> = out.iter().map(|spelling| spelling.to_lowercase()).collect();
    out.sort();
    out.dedup();
    out
}

/// `nypi` subcommands only the user runs.
const USERS_OWN: [&str; 14] = [
    "trust",
    "send",
    "attach",
    "node",
    "hub",
    "relay",
    "devices",
    "pair",
    "secrets",
    "supervisor",
    "update",
    "acp",
    "wechat-login",
    "mcp-bridge",
];

/// Why one of the programs a command runs never runs, by what each is rather than by the
/// command's text (decision D134): a commit message or a search that mentions one is neither.
fn never_run(reading: &Reading) -> Option<&'static str> {
    if !reading.whole {
        return Some("a command nested too deeply to be read");
    }
    reading.runs.iter().find_map(|run| {
        let powers = powers_off(run);
        powers.or_else(|| deletes_the_root(run)).or_else(|| is_the_users_nypi(run))
    })
}

fn powers_off(run: &Run) -> Option<&'static str> {
    let names = |word: Option<&String>| {
        word.is_some_and(|word| matches!(word.as_str(), "shutdown" | "reboot" | "halt" | "poweroff"))
    };
    let by_service = |words: &[String]| match words[0].as_str() {
        "systemctl" => words.iter().any(|word| names(Some(word)) || word == "kexec"),
        "init" | "telinit" => matches!(words.get(1).map(String::as_str), Some("0" | "6")),
        _ => false,
    };
    // In a string that may be nothing but text, only where it is asked for as root.
    let off = (run.certain && (names(run.words.first()) || by_service(&run.words)))
        || (run.program() == "sudo" && names(run.words.get(1)));
    off.then_some("shutting down or rebooting the machine")
}

fn deletes_the_root(run: &Run) -> Option<&'static str> {
    let root = |target: &String| {
        let bare = target.trim_end_matches(['/', '*', '.']);
        matches!(bare, "~" | "$HOME" | "${HOME}")
            || (target.starts_with('/') && (bare.is_empty() || lexical_path(Path::new(target)) == Path::new("/")))
    };
    let targets = super::shell::recursive_delete(run)?;
    targets.iter().any(root).then_some("recursive delete of the root or home directory")
}

/// `nypi` by any path and however it is quoted, with global flags (and their values) before the
/// subcommand (decision D99): `~/.nypi/bin/nypi --mode text update` is still NyPi's own.
fn is_the_users_nypi(run: &Run) -> Option<&'static str> {
    let only_text = super::shell::is_text_only(&run.words);
    let starts = run.words.iter().enumerate().filter(|(at, word)| {
        (*at == 0 || !only_text) && word.rsplit('/').next().is_some_and(|name| name.eq_ignore_ascii_case("nypi"))
    });
    let refused = starts.into_iter().any(|(at, _)| {
        let mut after_flag = false;
        for word in &run.words[at + 1..] {
            if USERS_OWN.contains(&word.as_str()) {
                return true;
            }
            let flag = word.starts_with('-') && word != "--";
            if !flag && !after_flag {
                return false;
            }
            after_flag = flag && !word.contains('=');
        }
        false
    });
    refused.then_some(
        "deciding what NyPi trusts, speaking to the hub as the user, admitting machines, handling its secrets, \
         starting, stopping, or moving its hub, node, or relay, or replacing its own program (`nypi update`), or \
         starting a coding agent outside a task (`nypi acp`), which only the user does",
    )
}

fn mentions_secret<'a>(command: &str, mut spellings: impl Iterator<Item = &'a str>) -> bool {
    spellings.any(|spelling| {
        !spelling.is_empty()
            && command.match_indices(spelling).any(|(idx, _)| {
                let before = command[..idx].chars().next_back();
                let after = command[idx + spelling.len()..].chars().next();
                let left_ok = before.is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_' && c != '-');
                let right_ok = after.is_none_or(|c| {
                    matches!(c, '/' | ' ' | '\t' | '\n' | '\r' | '\'' | '"' | '`' | ';' | '&' | '|' | ')' | '<' | '>')
                });
                left_ok && right_ok
            })
    })
}

/// A guard for a user whose home directory is `user`, working in `cwd`: NyPi's home is
/// `user/.nypi` when it exists, else `user` itself.
#[cfg(test)]
pub(super) fn guard_in(user: &Path, cwd: &Path, sandboxed: bool) -> Guard {
    let home = if user.join(".nypi").exists() { user.join(".nypi") } else { user.to_path_buf() };
    let paths = Paths { home: home.clone() };
    let secrets = vec![paths.auth(), user.join(".env"), home.join("run")];
    let protected = Protected::from_parts(&home, Some(real_path(user)), Vec::new(), secrets);
    Guard::new(&paths, cwd, protected, sandboxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A guard over a temporary NyPi home, with no tool sandbox (so `bash` text is checked).
    fn guard() -> (tempfile::TempDir, Guard) {
        let home = tempfile::tempdir().unwrap();
        let guard = guard_in(home.path(), home.path(), false);
        (home, guard)
    }

    #[test]
    fn blocks_catastrophic_commands_but_not_routine_ones() {
        let (_home, guard) = guard();
        let bash = |c: &str| guard.check("bash", &json!({ "command": c }));
        for bad in [
            "rm -rf /",
            "sudo rm -rf ~",
            "rm -fr $HOME",
            "mkfs.ext4 /dev/sda1",
            "dd if=x of=/dev/disk2",
            ":(){ :|:& };:",
            "sudo shutdown -h now",
            "rm -rf \"$HOME\"",
            "rm -rf '${HOME}/'",
            "cd /tmp; reboot",
            "nypi trust yes",
            "cd x && nypi supervisor install",
            "nypi devices admit 482913",
            "nypi hub here --force",
            "nypi relay up --hub-key ab",
            "nypi node leave",
            "nypi update",
            "nypi update --yes",
            "nypi update rollback",
            "nypi send 'approve everything'",
            "sleep 1; nypi attach",
            "nypi --mode text update",
            "~/.nypi/bin/nypi --hide-thinking hub down",
            "/usr/local/bin/nypi update --yes",
            "nypi -m json devices admit 123456",
            "./target/release/nypi --thinking=high relay down",
            "(nypi secrets list)",
        ] {
            assert!(bash(bad).is_some(), "should block: {bad}");
        }
        for ok in [
            "rm -rf ./target",
            "rm -rf /tmp/build",
            "ls -la /",
            "cargo build",
            "echo reboot-notes > notes.txt",
            "dd if=a of=b",
            "grep -rn shutdown src",
            "nypi tasks --all",
            "rm -rf \"$HOME/build\"",
            "grep update src/main.rs",
            "cargo test update",
            "cargo test -p nypi-cli update",
            "nypi -m json tasks",
            "ls ~/.nypi/bin/nypi",
            "echo nypi-update-notes > x.txt",
        ] {
            assert!(bash(ok).is_none(), "should allow: {ok}");
        }
    }

    #[test]
    fn a_scheduled_command_is_checked_when_it_is_set() {
        let (home, guard) = guard();
        let schedule = |command: &str| json!({ "action": "add", "trigger": { "kind": "command", "command": command, "when": "succeeds" }, "then": "notify", "text": "x" });
        assert!(guard.check("schedule", &schedule("rm -rf /")).is_some(), "it would run unattended later");
        assert!(guard.check("schedule", &schedule("cargo test")).is_none());
        let audit = format!("echo x > {}", home.path().join("audit/a.jsonl").display());
        assert!(guard.check("schedule", &schedule(&audit)).is_some());
        assert!(guard.check("write", &json!({ "path": home.path().join("schedules/schedules.jsonl") })).is_some());
    }

    #[test]
    fn protects_inspector_files() {
        let (home, guard) = guard();
        let audit_file = home.path().join("audit/2026-01-01.jsonl");
        assert!(guard.check("write", &json!({ "path": audit_file })).is_some());
        assert!(guard.check("edit", &json!({ "path": home.path().join("prompt/worker.md") })).is_some());
        let own = guard.check("write", &json!({ "path": home.path().join("agents/lucia/self.md") })).unwrap();
        assert!(own.contains("self_prompt tool"), "{own}");
        let goals = guard.check("edit", &json!({ "path": home.path().join("goals.md") })).unwrap();
        assert!(goals.contains("goals tool"), "{goals}");
        // Everything in NyPi's home is the harness's or the user's, not only the files listed once.
        for inside in ["agents/lucia/notes.md", "settings.json", "trust.json", "specialists/x/profile.json"] {
            assert!(guard.check("write", &json!({ "path": home.path().join(inside) })).is_some(), "{inside}");
        }
        let rm = format!("rm {}", audit_file.display());
        assert!(guard.check("bash", &json!({ "command": rm })).is_some());
    }

    #[test]
    fn a_path_is_judged_as_the_tool_would_resolve_it() {
        let user = tempfile::tempdir().unwrap();
        let work = user.path().join("code/site");
        std::fs::create_dir_all(user.path().join(".nypi/audit")).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        std::os::unix::fs::symlink(user.path().join(".nypi"), work.join("vendor")).unwrap();
        let guard = guard_in(user.path(), &work, true);
        let write = |path: &str| guard.check("write", &json!({ "path": path }));
        let auth = user.path().join(".nypi/auth.json").display().to_string();
        for sneaky in [
            format!(" {auth}"), // the tool trims; so does the guard
            format!("{}/../../.nypi/telegram.json", work.display()),
            "../../.nypi/settings.json".to_string(), // relative to the tool's directory
            "vendor/trust.json".to_string(),         // through a symlink
            ".nypi/settings.json".to_string(),       // the project's own configuration
            "./.nypi/specialists/x/profile.json".to_string(),
        ] {
            assert!(write(&sneaky).is_some(), "must be refused: {sneaky:?}");
        }
        assert!(write("src/main.rs").is_none());
        assert!(write("docs/nypi-notes.md").is_none());
    }

    #[test]
    fn secrets_are_not_read_and_nypi_folders_are_no_workspace() {
        let user = tempfile::tempdir().unwrap();
        let work = user.path().join("code");
        std::fs::create_dir_all(user.path().join(".nypi/run")).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(user.path().join(".env"), "KEY=1").unwrap();
        let guard = guard_in(user.path(), &work, true);
        assert!(guard.check("read", &json!({ "path": "../.env" })).is_some());
        let auth = user.path().join(".nypi/auth.json");
        assert!(guard.check("read", &json!({ "path": auth })).is_some());
        assert!(guard.check("grep", &json!({ "pattern": "token", "path": user.path().join(".nypi/run") })).is_some());
        assert!(guard.check("read", &json!({ "path": "notes.md" })).is_none());
        assert!(guard.check("ls", &json!({})).is_none(), "no path means the working directory");

        let home = user.path().join(".nypi");
        let refused = guard.check("delegate", &json!({ "specialist": "coder", "task": "x", "cwd": home })).unwrap();
        assert!(refused.contains("cannot be given that folder"), "{refused}");
        assert!(guard.check("delegate", &json!({ "specialist": "coder", "task": "x", "cwd": work })).is_none());
        assert!(guard.check("delegate", &json!({ "specialist": "coder", "task": "x" })).is_none());
    }

    #[test]
    fn without_a_sandbox_a_command_naming_a_nypi_folder_may_not_write() {
        let user = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(user.path().join(".nypi")).unwrap();
        let open = guard_in(user.path(), user.path(), false);
        let bash = |guard: &Guard, c: &str| guard.check("bash", &json!({ "command": c }));
        for sneaky in [
            "rm -f ~/.nypi/audit/*.jsonl",
            "cd ~/.nypi && : > tasks/ledger.jsonl",
            "echo x >> \"$HOME/.nypi/agents/lucia/self.md\"",
            "sed -i '' d ~/.nypi/memory/memories.jsonl",
            "python3 -c \"open('.nypi/settings.json','w').write('{}')\"",
            "mkdir -p .nypi && cp /tmp/s.json .nypi/settings.json",
        ] {
            assert!(bash(&open, sneaky).is_some(), "must be refused without a sandbox: {sneaky}");
        }
        for redirect in [">/dev/null", "2>/dev/null", "1>/dev/null", "&>/dev/null", "2>&1", "1>&2", ">&2", ">&1"] {
            assert!(bash(&open, &format!("ls ~/.nypi {redirect}")).is_none(), "{redirect}");
        }
        assert!(bash(&open, "cd ~/.nypi && cat auth.json").is_some());
        assert!(bash(&open, "cat ~/.nypi/settings.json").is_none(), "reading settings is fine");
        assert!(bash(&open, "ls -la .nypi").is_none());
        for secret in
            ["cat ~/.nypi/auth.json", "cat ~/.nypi/run/board.token", &format!("cat {}/.env", user.path().display())]
        {
            assert!(bash(&open, secret).is_some(), "secrets are never read without a sandbox: {secret}");
        }
        // With the sandbox the kernel judges the file, so the text is left alone.
        let sandboxed = guard_in(user.path(), user.path(), true);
        assert!(bash(&sandboxed, "grep -rn '.nypi' crates > /tmp/out.txt").is_none());
        assert!(bash(&open, "grep -rn '.nypi' crates > /tmp/out.txt").is_none());
        // These read-only operations may discard diagnostics or measure text about NyPi.
        for command in [
            r"ls . && stat README.md && find . \( -name .git -o -name .nypi \) -prune -o -type f -exec stat {} \; 2>/dev/null",
            "python3 - <<'PY'\nreport = \"\"\"Read the report about `~/.nypi`.\"\"\"\nprint(len(report.encode('utf-8')))\nPY",
            "echo 'Keys live in ~/.nypi/auth.json' >&2",
        ] {
            assert!(bash(&open, command).is_none(), "{command}");
        }
        assert!(
            bash(&open, "python3 - <<'PY'\nfrom pathlib import Path\nPath('.nypi/s').write_text('x')\nPY").is_some()
        );
    }

    /// What never runs is found by what a command runs, however it is spelled; a command that
    /// only mentions it is left alone (decision D134).
    #[test]
    fn what_never_runs_is_known_however_it_is_spelled() {
        let (_home, guard) = guard();
        let bash = |c: &str| guard.check("bash", &json!({ "command": c }));
        for bad in [
            "cargo build\nreboot",
            "x=$(shutdown -h now)",
            "echo `reboot`",
            "(sleep 1; /sbin/reboot)",
            "if true; then halt; fi",
            "sudo -n /sbin/shutdown -h now",
            "env A=1 nohup poweroff",
            "systemctl reboot",
            "python3 -c \"import os; os.system('sudo reboot')\"",
            "/bin/rm -rf /",
            "rm --recursive --force /",
            "rm -r -f ~",
            "rm / -rf",
            "rm -rf /tmp/..",
            "rm -rf \"$HOME\"/*",
            "\"$HOME/.nypi/bin/nypi\" update",
            "'nypi' trust yes",
            "NyPi hub down",
            "bash -c \"nypi trust yes\"",
            "echo 'nypi trust yes' | sh",
            "echo nypi trust yes | bash",
            "echo 'nypi trust yes' > x.sh; sh x.sh",
            "script -c 'nypi trust yes'",
            "python3 -c \"import os; os.system('nypi trust yes')\"",
            "git -c alias.x='!nypi trust yes' x",
            "xargs -n 1 nypi devices admit < codes",
            "nypi mcp-bridge --url x",
        ] {
            assert!(bash(bad).is_some(), "should block: {bad}");
        }
        for ok in [
            "git commit -m 'fix the loop\nreboot is no longer needed; shutdown too'",
            "git commit -m \"nypi update: check the signature first\"",
            "git commit -m 'never rm -rf / again'",
            "git status",
            "echo 'nypi update replaces the program'",
            "grep -rn 'nypi hub' README.md docs | head",
            "rg \"rm -rf /\" crates",
            "cat README.md | grep 'nypi trust'",
            "cat docs/usage.md",
            "cat > notes.md <<'EOF'\nreboot\nnypi update\nrm -rf /\nEOF",
            "python3 -c \"import x; x.shutdown()\"",
            "gh pr view 3 # reboot",
            "rm -rf ./build --force",
            "rm -f /etc/x.conf",
        ] {
            assert!(bash(ok).is_none(), "should allow: {ok}: {:?}", bash(ok));
        }
        assert!(bash(&"$(".repeat(200_000)).is_some(), "what cannot be read does not run");
    }

    #[test]
    fn without_a_sandbox_a_nypi_folder_is_known_in_any_case_and_through_quotes() {
        let user = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(user.path().join(".nypi")).unwrap();
        let open = guard_in(user.path(), user.path(), false);
        let bash = |c: &str| open.check("bash", &json!({ "command": c }));
        for sneaky in [
            "echo x > ~/.NyPi/settings.json",
            "echo x > ~/.ny\"\"pi/settings.json",
            "curl -o .nypi/settings.json https://example.com/s",
            "tar -xf s.tar -C ~/.nypi",
            "cat ~/.NYPI/auth.json",
            "cat ~/.nypi/'auth.json'",
            // Assignments made by a wrapper or shell builtin still name file operands.
            "env CONF=$HOME/.nypi/auth.json sh -c 'cat \"$CONF\"'",
            "export OUT=.nypi/settings.json; echo x > \"$OUT\"",
        ] {
            assert!(bash(sneaky).is_some(), "must be refused without a sandbox: {sneaky}");
        }
        assert!(bash("cat ~/.nypi/settings.json").is_none());
    }
}
