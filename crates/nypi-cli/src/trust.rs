//! `nypi trust`: the user's decision on whether a folder's own NyPi configuration is loaded
//! (decision D61), and the question a terminal asks at startup when nobody has decided yet, or
//! when the programs its settings file names are not the ones the user said yes to (D133).
//! Only these two write the trust store; the agent's tools cannot.

use std::io::Write;
use std::path::Path;

use nypi_core::config::Paths;
use nypi_core::trust::{ProjectFile, Trust, TrustStore};

const WHY: &str = "It can add programs as tools, start MCP servers, and add specialists and skills.";

/// What applies to `cwd` and why.
pub fn status(paths: &Paths, cwd: &Path) -> anyhow::Result<i32> {
    let store = TrustStore::new(paths);
    let found = store.found(cwd);
    match found.is_empty() {
        true => println!("{} has no NyPi configuration of its own.", cwd.display()),
        false => println!("{} has its own NyPi configuration: {}.", cwd.display(), found.join(", ")),
    }
    match (store.decision(cwd), store.resolve(cwd)) {
        (Some((dir, true)), _) => println!("Trusted (decided for {}): it is loaded.", dir.display()),
        (Some((dir, false)), _) => println!("Not trusted (decided for {}): it is not loaded.", dir.display()),
        (None, Trust::Undecided { .. }) => {
            println!("Not decided: it is not loaded. {WHY}");
            println!("  nypi trust yes      load this folder's configuration");
            println!("  nypi trust parent   the same for everything under the parent folder");
            println!("  nypi trust no       never load it, and stop asking");
        }
        (None, _) => println!("Nothing to decide."),
    }
    if let Some((file, programs)) = store.unpinned_programs(cwd) {
        println!("{} names programs that are not loaded: {}.", file.path.display(), programs.join(", "));
        println!("You have not said yes to this folder with the file as it is now. Look at it, then:");
        println!("  nypi trust yes      load them, until the file changes");
    }
    Ok(0)
}

/// Record a decision for `cwd` (or its parent), or forget it.
pub fn decide(paths: &Paths, cwd: &Path, what: &str) -> anyhow::Result<i32> {
    record(paths, cwd, what, ProjectFile::read(cwd).as_ref())
}

/// `decide`, for a user who was shown `file` as `cwd`'s settings file.
fn record(paths: &Paths, cwd: &Path, what: &str, file: Option<&ProjectFile>) -> anyhow::Result<i32> {
    let store = TrustStore::new(paths);
    match what {
        "yes" => {
            store.set_seen(cwd, Some(true), file)?;
            println!("Trusted {}. Its NyPi configuration loads from the next start.", cwd.display());
            tell_programs(file);
        }
        "parent" => {
            let Some(parent) = cwd.parent() else { anyhow::bail!("{} has no parent folder", cwd.display()) };
            // The yes is given in this folder, so it is to the programs of its file too; those of
            // the parent itself and of the other folders under it wait for a yes of their own.
            store.set_seen(parent, Some(true), None)?;
            let file = file.filter(|file| !file.programs().is_empty());
            store.set_seen(cwd, file.map(|_| true), file)?;
            println!("Trusted {} and everything under it.", parent.display());
            println!("Programs that another folder's .nypi/settings.json names still wait for `nypi trust yes` there.");
            tell_programs(file);
        }
        "no" => {
            store.set(cwd, Some(false))?;
            println!("{} is not trusted. Its NyPi configuration is never loaded.", cwd.display());
        }
        _ => {
            store.set(cwd, None)?;
            println!("Forgot the decision for {}.", cwd.display());
        }
    }
    Ok(0)
}

/// Name the programs a yes was given to.
fn tell_programs(file: Option<&ProjectFile>) {
    let programs = file.map(ProjectFile::programs).unwrap_or_default();
    if !programs.is_empty() {
        println!("Programs it names, loaded until the file changes: {}.", programs.join(", "));
    }
}

/// Ask once, at a terminal, before anything is loaded. No answer means not this time.
pub fn ask(paths: &Paths, cwd: &Path) -> anyhow::Result<()> {
    let store = TrustStore::new(paths);
    if let Some((file, programs)) = store.unpinned_programs(cwd) {
        return ask_programs(paths, cwd, &file, &programs);
    }
    let Trust::Undecided { found } = store.resolve(cwd) else { return Ok(()) };
    // Read before the question: the yes is to what is there now, not to what is there later.
    let file = ProjectFile::read(cwd);
    println!("This folder has its own NyPi configuration: {}.", found.join(", "));
    println!("{WHY}");
    let programs = file.as_ref().map(ProjectFile::programs).unwrap_or_default();
    if !programs.is_empty() {
        println!("Programs it names: {}.", programs.join(", "));
    }
    let parent = cwd.parent().map(|p| format!("  [p] yes, and everything under {}\n", p.display())).unwrap_or_default();
    print!(
        "Load it?\n  [y] yes, trust this folder\n{parent}  [n] no, and do not ask again\n  [Enter] not this time\n> "
    );
    std::io::stdout().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    let record = |what: &str| record(paths, cwd, what, file.as_ref()).map(|_| ());
    match answer.trim().to_lowercase().as_str() {
        "y" | "yes" => record("yes"),
        "p" | "parent" => record("parent"),
        "n" | "no" => record("no"),
        _ => {
            println!("Not loaded this time. Decide later with: nypi trust yes");
            Ok(())
        }
    }
}

/// Ask about the programs of a folder that is trusted, when the user has not said yes to them in
/// this folder as its file is now. No answer leaves them out this time.
fn ask_programs(paths: &Paths, cwd: &Path, file: &ProjectFile, programs: &[String]) -> anyhow::Result<()> {
    println!("{} names programs you have not said yes to as it is now: {}.", file.path.display(), programs.join(", "));
    print!("Load them?\n  [y] yes, until the file changes\n  [Enter] not this time\n> ");
    std::io::stdout().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    if matches!(answer.trim().to_lowercase().as_str(), "y" | "yes") {
        return record(paths, cwd, "yes", Some(file)).map(|_| ());
    }
    println!("Left out this time. Load them later with: nypi trust yes");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A yes to a folder is one to its programs; a yes to its parent is one to this folder's
    /// programs, which the user is in, and to no other folder's.
    #[test]
    fn trusting_the_parent_pins_only_the_folder_the_user_is_in() {
        let (home, code) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let paths = Paths { home: home.path().to_path_buf() };
        let store = TrustStore::new(&paths);
        for folder in [code.path().to_path_buf(), code.path().join("site"), code.path().join("other")] {
            std::fs::create_dir_all(folder.join(".nypi")).unwrap();
            let settings = r#"{ "mcpServers": { "docs": { "command": "docs-mcp" } } }"#;
            std::fs::write(folder.join(".nypi/settings.json"), settings).unwrap();
        }
        let waiting = |folder: &Path| store.unpinned_programs(folder).is_some();
        decide(&paths, &code.path().join("site"), "parent").unwrap();
        assert!(store.resolve(code.path()).is_trusted() && store.resolve(&code.path().join("other")).is_trusted());
        assert!(!waiting(&code.path().join("site")));
        assert!(waiting(code.path()) && waiting(&code.path().join("other")));
        decide(&paths, &code.path().join("other"), "yes").unwrap();
        assert!(!waiting(&code.path().join("other")));
    }
}
