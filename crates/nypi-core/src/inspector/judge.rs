//! Where a call is judged (decisions D79, D91): the guard and approval policy of the runtime's
//! own place, and, for a call carried out somewhere else, those of the folder and device it
//! goes to, made once per target. A trusted folder on another device may add tools to ask
//! about while a run works there, never take any away.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};

use serde_json::Value;

use super::guard::{Disk, Guard};
use super::policy::{ApprovalSettings, Policy, sensitive_files};
use crate::config::Paths;
use crate::place::{CallTarget, Focus, Judged};

/// Where a call of a tool with these arguments, made by a run at a focus, is carried out, when
/// not at the runtime's own place (`Place::judged`).
pub type CallRouter = Arc<dyn Fn(Option<&Focus>, &str, &Value) -> Option<Judged> + Send + Sync>;

/// The guard and the approval policy that judge calls at one place.
pub(super) type Judges = Arc<(Guard, Policy)>;

pub(super) struct Judge {
    /// The runtime's own place.
    home: Judges,
    /// What it was made from, for judging a call that is carried out somewhere else.
    paths: Paths,
    approval: ApprovalSettings,
    /// Says where a call goes when that is not the runtime's own place (decision D79).
    router: Mutex<Option<CallRouter>>,
    /// The guard and policy for each target a call was routed to so far.
    elsewhere: Mutex<HashMap<CallTarget, Judges>>,
    /// Tools a trusted folder on another device asks approval for while the run works there
    /// (decision D91): added to the hub's list, never taking anything from it.
    added_tools: RwLock<globset::GlobSet>,
}

/// The approval policy for the tools `guard` judges: their folder, and the home and disk of
/// the machine they run on.
fn policy_for(approval: &ApprovalSettings, guard: &Guard) -> (Policy, Vec<String>) {
    let (mut policy, invalid) = Policy::new(approval);
    policy.cwd = guard.cwd.clone();
    if let Disk::Device { home } = &guard.disk {
        // `~` is the device's home. Unknown, it is a name of its own rather than this
        // computer's home: `~/.ssh` and `$HOME/.bashrc` still ask, by their spelling.
        policy.home = home.clone().unwrap_or_else(|| PathBuf::from("/~device-home"));
        policy.sensitive_files = sensitive_files(&policy.home);
        policy.local = false;
    }
    (policy, invalid)
}

impl Judge {
    /// The judge of calls at `guard`'s place, and the user's approval rules that did not parse.
    pub(super) fn new(paths: &Paths, approval: &ApprovalSettings, guard: Guard) -> (Judge, Vec<String>) {
        let (policy, invalid) = policy_for(approval, &guard);
        let judge = Judge {
            home: Arc::new((guard, policy)),
            paths: paths.clone(),
            approval: approval.clone(),
            router: Mutex::new(None),
            elsewhere: Mutex::new(HashMap::new()),
            added_tools: RwLock::new(globset::GlobSet::empty()),
        };
        (judge, invalid)
    }

    /// The guard and policy of the runtime's own place.
    pub(super) fn home(&self) -> &Judges {
        &self.home
    }

    pub(super) fn set_router(&self, router: CallRouter) {
        *self.router.lock().unwrap() = Some(router);
    }

    /// Where the router says a call goes; None when it stays at the runtime's own place and is
    /// what it says it is.
    pub(super) fn route(&self, focus: Option<&Focus>, tool: &str, arguments: &Value) -> Option<Judged> {
        let router = self.router.lock().unwrap().clone();
        router.and_then(|router| router(focus, tool, arguments))
    }

    /// The guard and policy for calls carried out at `target`, or at the runtime's own place.
    pub(super) fn at(&self, target: Option<&CallTarget>) -> Judges {
        let Some(target) = target else { return self.home.clone() };
        let mut elsewhere = self.elsewhere.lock().unwrap();
        if let Some(judges) = elsewhere.get(target) {
            return judges.clone();
        }
        let home = &self.home.0;
        let mut guard = Guard::new(&self.paths, &target.folder, home.protected.clone(), home.sandboxed);
        if target.device.is_some() {
            guard = guard.at_device(target.home.clone());
        }
        let (policy, _) = policy_for(&self.approval, &guard);
        let made = Arc::new((guard, policy));
        elsewhere.insert(target.clone(), made.clone());
        made
    }

    /// The judges for an agent that runs at `target`: another device's, else the runtime's own.
    pub(super) fn at_device(&self, target: Option<&CallTarget>) -> Judges {
        self.at(target.filter(|target| target.device.is_some()))
    }

    /// Ask approval for these tool globs too, until the next call replaces them (an empty list
    /// takes them away). Globs that do not parse are left out.
    pub(super) fn set_added_tools(&self, globs: &[String]) {
        let mut set = globset::GlobSetBuilder::new();
        for glob in globs {
            if let Ok(glob) = globset::Glob::new(glob) {
                set.add(glob);
            }
        }
        *self.added_tools.write().unwrap() = set.build().unwrap_or_else(|_| globset::GlobSet::empty());
    }

    /// Why a tool needs approval because the folder the run works at asked for it.
    pub(super) fn added_reason(&self, tool: &str) -> Option<String> {
        self.added_tools
            .read()
            .unwrap()
            .is_match(tool)
            .then(|| format!("{tool} needs approval in this folder (its .nypi/settings.json asks for it)"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// At another device the paths are that device's: this computer's disk and home say
    /// nothing about them, the device's home decides what is its shell and security setup, and
    /// commands that are never acceptable are still refused here.
    #[test]
    fn at_another_device_paths_are_judged_by_that_devices_home() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let guard = super::super::guard::guard_in(home.path(), std::path::Path::new("/srv/site"), false)
            .at_device(Some("/home/ubuntu".into()));
        assert!(guard.check("bash", &json!({ "command": "mkfs.ext4 /dev/sda1" })).is_some());
        let here = home.path().join("settings.json").display().to_string();
        assert!(guard.check("write", &json!({ "path": here })).is_none(), "the device's own guard judges its paths");
        let (judge, _) = Judge::new(&paths, &ApprovalSettings::default(), guard);
        let policy = &judge.home().1;
        for path in ["~/.ssh/authorized_keys", "/home/ubuntu/.bashrc", "../../home/ubuntu/.profile"] {
            let why = policy.check("write", &json!({ "path": path }));
            assert!(why.is_some_and(|why| why.contains("/home/ubuntu/")), "{path} is the device's setup");
        }
        assert!(policy.check("write", &json!({ "path": "notes.md" })).is_none());
        assert!(policy.check("bash", &json!({ "command": "echo key >> ~/.ssh/authorized_keys" })).is_some());
    }

    /// A target is judged once, then the same judges serve every call that goes there; the
    /// runtime's own place needs no target, and an agent here is judged at home.
    #[test]
    fn each_target_is_judged_once_and_home_needs_none() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let (judge, _) = Judge::new(
            &paths,
            &ApprovalSettings::default(),
            super::super::guard::guard_in(home.path(), home.path(), false),
        );
        let target = CallTarget { device: Some("vps".into()), folder: "/srv/site".into(), home: None };
        let first = judge.at(Some(&target));
        assert!(Arc::ptr_eq(&first, &judge.at(Some(&target))));
        assert!(Arc::ptr_eq(&judge.at(None), judge.home()));
        let here = CallTarget { device: None, ..target };
        assert!(Arc::ptr_eq(&judge.at_device(Some(&here)), judge.home()), "a folder here is judged as home");
        assert!(judge.added_reason("mcp__mail__send").is_none());
        judge.set_added_tools(&["mcp__mail__*".into(), "[".into()]);
        assert!(judge.added_reason("mcp__mail__send").is_some());
        judge.set_added_tools(&[]);
        assert!(judge.added_reason("mcp__mail__send").is_none());
    }
}
