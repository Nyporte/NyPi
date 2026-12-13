//! The supervisor as this user's service (decisions D93, D103): the LaunchAgent on macOS or the
//! systemd user unit on Linux that starts `nypi supervisor`, the binary and links it runs by, and
//! installing, restarting, and removing it. What the supervisor then does is `supervisor.rs`'s.

use std::path::{Path, PathBuf};

use anyhow::Context as _;
use nypi_core::config::Paths;

pub const LABEL: &str = "dev.nypi.supervisor";
/// Keep the installer's search order, then supply directories a GUI login may omit.
fn service_path(home: &Path, inherited: Option<&std::ffi::OsStr>) -> anyhow::Result<String> {
    let mut dirs: Vec<_> =
        inherited.into_iter().flat_map(std::env::split_paths).filter(|dir| !dir.as_os_str().is_empty()).collect();
    for dir in nypi_vault::home::local_bin_dirs(Some(home))
        .chain(["/usr/bin", "/bin", "/usr/sbin", "/sbin"].map(PathBuf::from))
    {
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    std::env::join_paths(dirs)?.into_string().map_err(|_| anyhow::anyhow!("service PATH is not UTF-8"))
}

fn plist_path() -> anyhow::Result<PathBuf> {
    let home = dirs::home_dir().context("no home directory")?;
    Ok(home.join("Library").join("LaunchAgents").join(format!("{LABEL}.plist")))
}

/// The systemd user unit's file on Linux.
fn unit_path() -> anyhow::Result<PathBuf> {
    let home = dirs::home_dir().context("no home directory")?;
    Ok(home.join(".config").join("systemd").join("user").join("nypi-supervisor.service"))
}

/// Whether the supervisor's service is installed for this user.
pub fn installed() -> bool {
    let file = if cfg!(target_os = "macos") { plist_path() } else { unit_path() };
    file.is_ok_and(|path| path.exists())
}

/// The systemd user unit: started with the user's session, restarted whenever it exits. Only
/// `PATH` (and `NYPI_HOME` when it is not the default) go into its environment.
///
/// Every value is written so systemd reads it back exactly, or refused: a line break, a NUL, or
/// another control character would end the line and could add a directive of its own, so none
/// is taken. `Environment=` and `ExecStart=` get one double-quoted word each (`quoted`); the
/// working directory is a bare absolute path (systemd refuses a quoted one), with only its
/// specifiers escaped, and no trailing backslash, which would carry the line on to the next.
pub fn unit(binary: &Path, working_dir: &Path, path_env: &str, nypi_home: Option<&Path>) -> anyhow::Result<String> {
    let binary = quoted("ExecStart", utf8("the binary's path", binary)?)?.replace('$', "$$");
    let working_dir = bare_path("WorkingDirectory", utf8("the working directory", working_dir)?)?;
    let path_env = quoted("Environment", &format!("PATH={path_env}"))?;
    let nypi_home = match nypi_home {
        Some(home) => {
            format!("Environment={}\n", quoted("Environment", &format!("NYPI_HOME={}", utf8("NYPI_HOME", home)?))?)
        }
        None => String::new(),
    };
    Ok(format!(
        "[Unit]\nDescription=NyPi supervisor: keeps this machine's hub or node running\nAfter=network-online.target\n\n\
         [Service]\nExecStart={binary} supervisor\nWorkingDirectory={working_dir}\nEnvironment={path_env}\n\
         {nypi_home}Restart=always\nRestartSec=10\n\n[Install]\nWantedBy=default.target\n",
    ))
}

/// A path as text, which a unit file is.
fn utf8<'a>(what: &str, path: &'a Path) -> anyhow::Result<&'a str> {
    path.to_str().ok_or_else(|| anyhow::anyhow!("{what} is not UTF-8: {}", path.display()))
}

/// Refuse a value with a control character in it: a line break or a NUL ends the unit's line
/// where systemd reads it, and what follows would be read as a directive of its own.
fn single_line<'a>(key: &str, value: &'a str) -> anyhow::Result<&'a str> {
    match value.chars().find(|c| c.is_control()) {
        Some(c) => anyhow::bail!("{key} for the systemd unit holds a control character ({c:?}): {value:?}"),
        None => Ok(value),
    }
}

/// `value` as one double-quoted word of a systemd unit: a backslash and a quote escaped as C
/// does, and a percent sign doubled, since systemd expands specifiers inside quotes too.
fn quoted(key: &str, value: &str) -> anyhow::Result<String> {
    let value = single_line(key, value)?.replace('\\', "\\\\").replace('"', "\\\"").replace('%', "%%");
    Ok(format!("\"{value}\""))
}

/// `path` as a bare value of a path setting (`WorkingDirectory=`), which systemd takes as it is
/// written apart from specifiers: absolute, with its percent signs doubled, and nothing at its
/// ends that the line would lose (white space) or that would join the next line (a backslash).
fn bare_path(key: &str, path: &str) -> anyhow::Result<String> {
    let path = single_line(key, path)?;
    anyhow::ensure!(path.starts_with('/'), "{key} for the systemd unit must be an absolute path: {path:?}");
    anyhow::ensure!(
        !path.ends_with('\\') && path.trim() == path,
        "{key} for the systemd unit cannot end in a backslash or white space: {path:?}"
    );
    Ok(path.replace('%', "%%"))
}

fn xml(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// The LaunchAgent: start at login, restart when it exits, log to one file. Only `PATH` (and
/// `NYPI_HOME` when it is not the default) go into its environment; keys come from the env
/// files, as for every NyPi process. With `bundle`, the binary is NyPi.app's (decision D103) and
/// the agent names the app, so macOS lists it under NyPi, with its icon, in Login Items.
pub fn plist(
    binary: &Path,
    working_dir: &Path,
    log: &Path,
    path_env: &str,
    nypi_home: Option<&Path>,
    bundle: bool,
) -> String {
    let nypi_home = nypi_home
        .map(|home| format!("<key>NYPI_HOME</key><string>{}</string>", xml(&home.display().to_string())))
        .unwrap_or_default();
    let associated = if bundle {
        format!(
            "\n  <key>AssociatedBundleIdentifiers</key><array><string>{}</string></array>",
            nypi_core::protected::APP_BUNDLE_ID
        )
    } else {
        String::new()
    };
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{LABEL}</string>
  <key>ProgramArguments</key><array><string>{binary}</string><string>supervisor</string></array>
  <key>WorkingDirectory</key><string>{working_dir}</string>
  <key>EnvironmentVariables</key><dict><key>PATH</key><string>{path_env}</string>{nypi_home}</dict>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>ThrottleInterval</key><integer>10</integer>
  <key>ProcessType</key><string>Background</string>
  <key>StandardOutPath</key><string>{log}</string>
  <key>StandardErrorPath</key><string>{log}</string>{associated}
</dict>
</plist>
"#,
        binary = xml(&binary.display().to_string()),
        working_dir = xml(&working_dir.display().to_string()),
        path_env = xml(path_env),
        log = xml(&log.display().to_string()),
    )
}

fn launchctl(args: &[&str]) -> anyhow::Result<std::process::Output> {
    std::process::Command::new("launchctl").args(args).output().context("cannot run launchctl")
}

fn domain() -> String {
    // SAFETY: getuid has no preconditions and cannot fail.
    format!("gui/{}", unsafe { libc::getuid() })
}

/// Whether `up` may install a service: `NYPI_SERVICE=off` keeps it from doing so (tests, and
/// machines whose service manager runs `nypi supervisor` itself).
pub fn service_wanted() -> bool {
    std::env::var("NYPI_SERVICE").map(|value| value != "off").unwrap_or(true)
}

/// The NyPi.app bundle `current_exe` is the `nypi` of (decision D103): the supervisor then runs
/// that binary where it is. None for a binary outside a bundle (a `cargo build`), which is copied
/// to `~/.nypi/bin/nypi` as before even when an app is installed: running a rebuilt binary's `up`
/// is how a developer puts it in place.
pub fn macos_app_bundle(current_exe: &Path) -> Option<PathBuf> {
    nypi_core::protected::bundle_of(current_exe)
}

/// Point `link` at `program` as a symbolic link, in one rename: whoever runs `link` meanwhile
/// gets the old file or the new link, never neither.
pub fn link_to(program: &Path, link: &Path) -> std::io::Result<()> {
    if let Some(dir) = link.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let draft = link.with_extension("link");
    let _ = std::fs::remove_file(&draft);
    std::os::unix::fs::symlink(program, &draft)?;
    std::fs::rename(&draft, link)
}

/// The links an app bundle's `nypi` is run by (decision D103): `~/.nypi/bin/nypi`, and
/// `~/.local/bin/nypi` when that folder exists (the installer makes it).
pub fn link_binaries(paths: &Paths, program: &Path, user_bin: Option<&Path>) -> std::io::Result<()> {
    link_to(program, &crate::update::binary(paths))?;
    if let Some(dir) = user_bin.filter(|dir| dir.is_dir()) {
        link_to(program, &dir.join("nypi"))?;
    }
    Ok(())
}

/// `~/.local/bin`, where the installer links `nypi` from.
pub fn user_bin() -> Option<PathBuf> {
    dirs::home_dir().map(|home| home.join(".local").join("bin"))
}

/// Write the LaunchAgent for `program` without loading it (decision D103): after an update put
/// NyPi.app in place, the next login loads it naming the app, while the agent loaded now goes
/// on through `~/.nypi/bin/nypi`, which links to the app. Nothing on Linux, in tests, or when no
/// agent is installed.
pub fn refresh_plist(paths: &Paths, program: &Path, bundle: bool) -> anyhow::Result<()> {
    if !cfg!(target_os = "macos") || cfg!(test) || !service_wanted() || !installed() {
        return Ok(());
    }
    write_plist(paths, program, bundle).map(|_| ())
}

fn write_plist(paths: &Paths, program: &Path, bundle: bool) -> anyhow::Result<PathBuf> {
    let log = paths.home.join("logs").join("supervisor.log");
    let working_dir = dirs::home_dir().context("no home directory")?;
    let path_env = service_path(&working_dir, std::env::var_os("PATH").as_deref())?;
    let nypi_home = std::env::var_os("NYPI_HOME").map(|_| paths.home.clone());
    let plist_file = plist_path()?;
    if let Some(dir) = plist_file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&plist_file, plist(program, &working_dir, &log, &path_env, nypi_home.as_deref(), bundle))?;
    Ok(plist_file)
}

/// Start NyPi.app in the menu bar (decision D103), when it does not run yet: `up` was typed in a
/// terminal of this login session, whose service domain the agent was just loaded into.
fn open_app_quietly(paths: &Paths, app: &Path) {
    if cfg!(test) || nypi_hub::notify::app_running(&paths.home) {
        return;
    }
    let _ = std::process::Command::new("open")
        .args(["-g", "-a"])
        .arg(app)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

/// Copy this binary to `~/.nypi/bin/nypi` (a path that survives `cargo clean`) and install the
/// supervisor as this user's service: a LaunchAgent on macOS, a systemd user unit on Linux.
/// Installing again replaces it, which is how a rebuilt NyPi is put in place. A binary inside
/// NyPi.app is not copied (decision D103): the agent runs it in the bundle, and
/// `~/.nypi/bin/nypi` and `~/.local/bin/nypi` link to it.
pub fn install(paths: &Paths) -> anyhow::Result<()> {
    if !service_wanted() {
        return Ok(());
    }
    // Held while the binary and the service change, so no update is put in place half way.
    let _held = crate::update::changing_now(paths)?;
    let binary = paths.home.join("bin").join("nypi");
    let log = paths.home.join("logs").join("supervisor.log");
    let current = std::env::current_exe()?;
    for dir in [binary.parent(), log.parent()].into_iter().flatten() {
        std::fs::create_dir_all(dir)?;
    }
    let bundle = if cfg!(target_os = "macos") { macos_app_bundle(&current) } else { None };
    let program = match &bundle {
        Some(app) => {
            let program = app.join("Contents").join("MacOS").join("nypi");
            link_binaries(paths, &program, user_bin().as_deref())
                .with_context(|| format!("cannot link {} to {}", binary.display(), program.display()))?;
            program
        }
        None => {
            if current.canonicalize().ok() != binary.canonicalize().ok() {
                // Replace, never write into, a binary that may be running.
                let staged = binary.with_extension(format!("new-{}", uuid::Uuid::new_v4().simple()));
                let placed = std::fs::copy(&current, &staged)
                    .with_context(|| format!("cannot copy {}", current.display()))
                    .and_then(|_| Ok(std::fs::rename(&staged, &binary)?));
                if placed.is_err() {
                    let _ = std::fs::remove_file(&staged);
                }
                placed?;
            }
            binary.clone()
        }
    };
    let working_dir = dirs::home_dir().context("no home directory")?;
    if cfg!(target_os = "macos") {
        let plist_file = write_plist(paths, &program, bundle.is_some())?;
        let domain = domain();
        let service = format!("{domain}/{LABEL}");
        if launchctl(&["bootout", &service]).is_ok_and(|out| out.status.success()) {
            // launchd tears the old supervisor down asynchronously while it stops its children;
            // bootstrapping before the label leaves the domain fails with EIO.
            for _ in 0..60 {
                if !launchctl(&["print", &service]).is_ok_and(|out| out.status.success()) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
        let plist_arg = plist_file.display().to_string();
        let mut started = launchctl(&["bootstrap", &domain, &plist_arg])?;
        for _ in 0..6 {
            if started.status.success() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
            started = launchctl(&["bootstrap", &domain, &plist_arg])?;
        }
        if !started.status.success() {
            anyhow::bail!("launchctl bootstrap failed: {}", String::from_utf8_lossy(&started.stderr).trim());
        }
        if let Some(app) = &bundle {
            open_app_quietly(paths, app);
        }
    } else {
        let path_env = service_path(&working_dir, std::env::var_os("PATH").as_deref())?;
        let nypi_home = std::env::var_os("NYPI_HOME").map(|_| paths.home.clone());
        let unit_file = unit_path()?;
        if let Some(dir) = unit_file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let text = unit(&binary, &working_dir, &path_env, nypi_home.as_deref())?;
        std::fs::write(&unit_file, text)?;
        start_unit(systemctl)?;
        let user = std::env::var("USER").unwrap_or_else(|_| "<user>".into());
        println!("To keep it running while you are logged out: loginctl enable-linger {user}");
    }
    Ok(())
}

/// Load the unit just written, enable it, and start it: `restart` starts one that is not running,
/// and an active one runs on the binary just put in place, which `enable --now` would leave on
/// the old one (decision D133). `systemctl` is handed in so tests run none.
fn start_unit(mut systemctl: impl FnMut(&[&str]) -> anyhow::Result<std::process::Output>) -> anyhow::Result<()> {
    systemctl(&["daemon-reload"])?;
    for action in ["enable", "restart"] {
        let done = systemctl(&[action, "nypi-supervisor.service"])?;
        if !done.status.success() {
            anyhow::bail!("systemctl --user {action} failed: {}", String::from_utf8_lossy(&done.stderr).trim());
        }
    }
    Ok(())
}

fn systemctl(args: &[&str]) -> anyhow::Result<std::process::Output> {
    std::process::Command::new("systemctl").arg("--user").args(args).output().context("cannot run systemctl --user")
}

/// Start the supervisor's service again (after `nypi update` put a new binary in place): it
/// stops what it ran, and starts it again from the binary now installed. Nothing when no service
/// is installed.
pub fn restart() -> anyhow::Result<()> {
    if !service_wanted() || !installed() {
        return Ok(());
    }
    let done = if cfg!(target_os = "macos") {
        launchctl(&["kickstart", "-k", &format!("{}/{LABEL}", domain())])?
    } else {
        systemctl(&["restart", "nypi-supervisor.service"])?
    };
    anyhow::ensure!(
        done.status.success(),
        "the supervisor was not restarted: {}",
        String::from_utf8_lossy(&done.stderr).trim()
    );
    Ok(())
}

/// `restart`, after `nypi update rollback` put the old binary back. The supervisor then started
/// stops what still runs the version that went (`restart_on_new_binary`), except when the binary
/// put back is of before decision D133: those that ran before the restart are told to end here
/// too, and it starts them again.
pub fn restart_rolled_back(paths: &Paths) -> anyhow::Result<()> {
    let before = super::recorded(paths);
    restart()?;
    if service_wanted() && installed() {
        super::term(before);
    }
    Ok(())
}

/// Stop the supervisor's service and remove it; what it ran stops with it.
pub fn uninstall(paths: &Paths) -> anyhow::Result<()> {
    if !service_wanted() {
        return Ok(());
    }
    if cfg!(target_os = "macos") {
        let _ = launchctl(&["bootout", &format!("{}/{LABEL}", domain())]);
        let _ = std::fs::remove_file(plist_path()?);
    } else {
        let _ = systemctl(&["disable", "--now", "nypi-supervisor.service"]);
        let _ = std::fs::remove_file(unit_path()?);
        let _ = systemctl(&["daemon-reload"]);
    }
    // A service that outlived its supervisor (it was killed, not stopped) goes too.
    super::term_recorded(paths);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal login PATH keeps precedence and gets each missing install directory once.
    #[test]
    fn service_search_path_completes_a_gui_login() {
        let path = service_path(Path::new("/home/test"), Some("/bin:/usr/local/bin".as_ref())).unwrap();
        assert_eq!(path, "/bin:/usr/local/bin:/home/test/.local/bin:/opt/homebrew/bin:/usr/bin:/usr/sbin:/sbin");
    }

    /// The Linux service (decision D93): a systemd user unit that runs the supervisor and is
    /// started again whenever it exits.
    #[test]
    fn the_linux_service_restarts_the_supervisor() {
        let unit = unit(Path::new("/home/u/.nypi/bin/nypi"), Path::new("/home/u"), "/usr/bin:/bin", None).unwrap();
        assert!(unit.contains("ExecStart=\"/home/u/.nypi/bin/nypi\" supervisor\n"), "{unit}");
        assert!(unit.contains("WorkingDirectory=/home/u\n"), "{unit}");
        assert!(unit.contains("Environment=\"PATH=/usr/bin:/bin\"\n"), "{unit}");
        assert!(unit.contains("Restart=always") && unit.contains("WantedBy=default.target"));
        assert!(!unit.contains("NYPI_HOME"));
        let other = unit_for_home();
        assert!(other.contains("Environment=\"NYPI_HOME=/srv/nypi\"\n"), "{other}");
    }

    /// P2-7: spaces, percent signs, backslashes, quotes, and dollar signs reach systemd as they
    /// are, each value on its own line; a value that would break the line, or a working
    /// directory systemd could not read back, is refused rather than written.
    #[test]
    fn the_linux_service_writes_every_value_as_systemd_reads_it() {
        let text = unit(
            Path::new("/home/a b/50%/x\\y\"z/$HOME/nypi"),
            Path::new("/home/a b/100%"),
            "/opt/my tools:/a\\b:/c\"d:/e%f",
            Some(Path::new("/srv/ny pi/%h")),
        )
        .unwrap();
        assert!(text.contains("ExecStart=\"/home/a b/50%%/x\\\\y\\\"z/$$HOME/nypi\" supervisor\n"), "{text}");
        assert!(text.contains("WorkingDirectory=/home/a b/100%%\n"), "{text}");
        assert!(text.contains("Environment=\"PATH=/opt/my tools:/a\\\\b:/c\\\"d:/e%%f\"\n"), "{text}");
        assert!(text.contains("Environment=\"NYPI_HOME=/srv/ny pi/%%h\"\n"), "{text}");
        assert_eq!(text.lines().filter(|line| line.starts_with("Environment=")).count(), 2, "{text}");

        let home = Path::new("/home/u");
        let program = Path::new("/home/u/.nypi/bin/nypi");
        for path_env in ["/bin\nExecStartPre=/bin/sh -c evil", "/bin\r", "/bin\0"] {
            assert!(unit(program, home, path_env, None).is_err(), "{path_env:?}");
        }
        assert!(unit(Path::new("/x/nypi\nUser=root"), home, "/bin", None).is_err());
        assert!(unit(program, home, "/bin", Some(Path::new("/srv/x\nUser=root"))).is_err());
        for dir in ["/home/u\nUser=root", "/home/u\\", "relative/dir", "/home/u ", "/home/\tu"] {
            assert!(unit(program, Path::new(dir), "/bin", None).is_err(), "{dir:?}");
        }
    }

    /// Decision D103: with NyPi.app the LaunchAgent runs the bundle's `nypi` and names the app,
    /// so Login Items shows NyPi; a plain binary's agent names no app.
    #[test]
    fn the_launch_agent_of_an_app_names_the_app() {
        let program = Path::new("/Applications/NyPi.app/Contents/MacOS/nypi");
        let text =
            plist(program, Path::new("/Users/u"), Path::new("/Users/u/.nypi/logs/s.log"), "/usr/bin", None, true);
        assert!(
            text.contains(
                "<key>ProgramArguments</key><array><string>/Applications/NyPi.app/Contents/MacOS/nypi</string>\
                 <string>supervisor</string></array>"
            ),
            "{text}"
        );
        assert!(
            text.contains("<key>AssociatedBundleIdentifiers</key><array><string>dev.nypi.app</string></array>"),
            "{text}"
        );
        assert!(text.trim_end().ends_with("</dict>\n</plist>"), "{text}");
        let plain =
            plist(Path::new("/Users/u/.nypi/bin/nypi"), Path::new("/Users/u"), Path::new("/l"), "/bin", None, false);
        assert!(!plain.contains("AssociatedBundleIdentifiers") && plain.contains("/Users/u/.nypi/bin/nypi"), "{plain}");
    }

    /// The bundle is found from the binary inside it, through a link too; a binary outside one
    /// has none. The links to it are made in one rename each, over a file that was there.
    #[test]
    fn a_bundle_is_found_from_its_binary_and_linked_to() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let program = root.join("Applications/NyPi.app/Contents/MacOS/nypi");
        std::fs::create_dir_all(program.parent().unwrap()).unwrap();
        std::fs::write(&program, b"#!/bin/sh\n").unwrap();
        assert_eq!(macos_app_bundle(&program), Some(root.join("Applications/NyPi.app")));
        assert_eq!(macos_app_bundle(&root.join("Applications/NyPi.app/Contents/nypi")), None, "not in Contents/MacOS");
        let paths = Paths { home: root.join(".nypi") };
        std::fs::create_dir_all(paths.home.join("bin")).unwrap();
        std::fs::write(crate::update::binary(&paths), b"an old copy").unwrap();
        let user_bin = root.join(".local/bin");
        std::fs::create_dir_all(&user_bin).unwrap();
        link_binaries(&paths, &program, Some(&user_bin)).unwrap();
        for link in [crate::update::binary(&paths), user_bin.join("nypi")] {
            assert_eq!(std::fs::read_link(&link).unwrap(), program, "{}", link.display());
            assert_eq!(macos_app_bundle(&link), Some(root.join("Applications/NyPi.app")));
        }
        assert!(!root.join(".nypi/bin/nypi.link").exists(), "no draft is left");
        let missing = root.join("nowhere/bin");
        link_binaries(&paths, &program, Some(&missing)).unwrap();
        assert!(!missing.exists(), "a ~/.local/bin that is not there is not made");
    }

    /// Decision D133: installing again restarts a unit that is already active, so it runs the
    /// binary just put in place; a step that fails is said.
    #[test]
    fn installing_again_restarts_an_active_unit() {
        use std::os::unix::process::ExitStatusExt as _;
        let mut ran = Vec::new();
        let mut systemctl = |args: &[&str], code: i32| {
            ran.push(args.join(" "));
            let status = std::process::ExitStatus::from_raw(code << 8);
            Ok(std::process::Output { status, stdout: Vec::new(), stderr: b"no bus".to_vec() })
        };
        start_unit(|args| systemctl(args, 0)).unwrap();
        let failed = start_unit(|args| systemctl(args, (args[0] == "restart") as i32)).unwrap_err();
        assert!(failed.to_string().contains("restart failed: no bus"), "{failed}");
        assert_eq!(
            ran[..3],
            ["daemon-reload", "enable nypi-supervisor.service", "restart nypi-supervisor.service"].map(String::from)
        );
    }

    fn unit_for_home() -> String {
        unit(Path::new("/x/nypi"), Path::new("/x"), "/bin", Some(Path::new("/srv/nypi"))).unwrap()
    }
}
