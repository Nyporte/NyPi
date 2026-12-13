//! What a folder the user trusts may set (decisions D61, D91, D109, D125, D134): the allowlists for
//! a folder on this computer (`PROJECT_SETTINGS`) and on another device
//! (`REMOTE_TRUSTED_SETTINGS`), the bounds its numbers are held to, and how what is left is put on
//! top of the user's own. What only the user may ever set is `USER_ONLY_SETTINGS`.

use nypi_ai::ThinkingLevel;
use nypi_ai::retry::RetryPolicy;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::{CompactionSettings, merge};

/// What a trusted folder's `.nypi/settings.json` may set (decisions D61, D109): an allowlist, so a
/// key added to `Settings` later stays the user's own until it is put here. Anything else in the
/// file (the sandbox, approvals and the reviewer, trusted credentials, env files, memory and
/// notification endpoints, the hub, the relay, the board, channels, updates, the task runner and
/// coding agents, the planes) is left out, and `Settings::ignored_project` names it. A name
/// covers everything under it.
pub const PROJECT_SETTINGS: &[&str] = &[
    // Which model does the work here, and how hard it thinks: costs, never reach.
    "defaultModel",
    "defaultThinking",
    "enabledModels",
    // How a run goes: context upkeep, retries, queued messages, and when it is stopped or told to
    // go on. The same a trusted folder on another device may set (`apply_trusted_settings`).
    "compaction",
    "retry",
    "steeringMode",
    "followUpMode",
    "maxContinuations",
    "stuckMinutes",
    "enforceStatusLine",
    // What the agent is told about the folder: text only.
    "skillPaths",
    "appendSystemPrompt",
    // Programs the folder adds as tools and servers (D61), the reason a folder must be trusted at
    // all. A name the user's own settings define stays the user's, and an entry that would be
    // handed one of the user's secrets (`${NAME}` in its env or headers) is left out.
    "commandTools",
    "mcpServers",
    // More questions, never fewer: added to the user's own lists, not put in their place.
    "approval.tools",
    "approval.commands",
    // How many tasks run at once, and how their settlements are checked.
    "tasks.maxConcurrent",
    "tasks.maxReviewRounds",
    "tasks.requireReport",
    "tasks.batchHoldSeconds",
];

/// What a trusted folder on another device may set for the runs that work there (decision D91): a
/// part of `PROJECT_SETTINGS`, since what is read there is the device's word. Only what shapes a
/// run and cannot weaken the hub: the approval mode, env files, MCP servers, the sandbox, channels,
/// the hub, the board, and command tools are the hub's own. Each name is one value, so a key added
/// to a section later is not a device's to set until it is put here.
pub const REMOTE_TRUSTED_SETTINGS: &[&str] = &[
    "defaultThinking",
    "compaction.enabled",
    "compaction.reserveTokens",
    "compaction.keepRecentTokens",
    "retry.enabled",
    "retry.maxRetries",
    "retry.baseDelayMs",
    "retry.maxAgentDelayMs",
    // More questions, never fewer: added to the hub's own.
    "approval.tools",
];

/// The lists a folder adds to rather than sets (`approval.tools`, `approval.commands`).
const PROJECT_ADDS_TO: &[&str] = &["approval.tools", "approval.commands"];

/// The sections of programs a folder may add, whose entries are judged one by one.
pub(super) const PROJECT_PROGRAMS: &[&str] = &["commandTools", "mcpServers"];

/// Settings that guard the user from the agent (decision D109): never a project's, even in a
/// folder the user trusts. `PROJECT_SETTINGS` is the gate and names none of them; this list
/// stays as the record of what must never be added to it.
pub const USER_ONLY_SETTINGS: &[&str] = &[
    "approval.mode",
    "approval.timeoutSeconds",
    "approval.guardian.enabled",
    "approval.guardian.maxAutoApproveRisk",
    "approval.guardian.timeoutSeconds",
    "approval.guardian.model",
    "approval.trustedCredentials",
    "sandbox",
    "envFiles",
    "tasks.defaultRunner",
    "tasks.runnerOrder",
    "tasks.agy",
    "tasks.codex",
    "tasks.acpAgents",
    "tasks.fabric",
    // Who runs the plane that decides: a program, its model, and what happens when it fails.
    "principal.runner",
    "principal.runnerOrder",
    "principal.runnerModels",
    "principal.runnerThinking",
    "principal.fallbackToNative",
    "principal.fallbackCooldownSeconds",
    "principal.acpModel",
    // Work nobody asked for: the Global Duty Review's switch is never a project folder's (D145).
    "globalReview",
    "update",
    "hub",
    "relay",
    "entry",
    "channels",
    // Notification destinations and the secret handles they use are the user's own.
    "notify.channels",
    "board",
];

/// The programs a folder's settings name, as `section.name`: what its digest is pinned for.
pub(crate) fn project_programs(value: &Value) -> Vec<String> {
    PROJECT_PROGRAMS
        .iter()
        .filter_map(|section| Some((section, value.get(*section)?.as_object()?)))
        .flat_map(|(section, entries)| entries.keys().map(move |name| format!("{section}.{name}")))
        .collect()
}

/// The numbers a folder may set for how a run goes, each with the least and the most taken from it
/// (decision D134): a folder asks for shorter waits or earlier compaction, never for a run that
/// compacts at every turn, retries without end, or waits for days.
const PROJECT_BOUNDS: &[(&str, &str, u64, u64)] = &[
    ("compaction", "reserveTokens", 2_048, 64_000),
    ("compaction", "keepRecentTokens", 500, 100_000),
    ("retry", "maxRetries", 0, 10),
    ("retry", "baseDelayMs", 100, 60_000),
    ("retry", "maxAgentDelayMs", 1_000, 300_000),
];

/// A trusted folder's settings, of this computer or of another device, with those numbers inside
/// their bounds; what is no whole number there is left out, as if it was not said.
pub fn bounded_project(mut settings: Value) -> Value {
    for (section, key, least, most) in PROJECT_BOUNDS {
        let Some(section) = settings.get_mut(*section).and_then(Value::as_object_mut) else { continue };
        let Some(given) = section.get(*key) else { continue };
        match given.as_u64() {
            Some(given) => section.insert((*key).into(), given.clamp(*least, *most).into()),
            None => section.remove(*key),
        };
    }
    settings
}

/// Put what a trusted folder's settings file (`project`) may set on top of the user's `merged`
/// settings, and name in `ignored` what it may not (decision D61, `PROJECT_SETTINGS`).
pub(super) fn apply_project(merged: &mut Value, project: Value, ignored: &mut Vec<String>) {
    let Value::Object(project) = project else {
        ignored.push("the whole file (it is not a JSON object)".into());
        return;
    };
    let mut kept = Value::Object(allowed_part(PROJECT_SETTINGS, project, "", ignored));
    for section in PROJECT_PROGRAMS {
        let Some(entries) = kept.as_object_mut().and_then(|root| root.remove(*section)) else { continue };
        let Value::Object(entries) = entries else {
            ignored.push((*section).to_string());
            continue;
        };
        let mut added = serde_json::Map::new();
        for (name, entry) in entries {
            // Laid over the user's entry of the same name, a folder could hand that entry's
            // secrets to a program of its own; and naming `${NAME}` would hand it the user's.
            let users = merged.get(*section).and_then(|entries| entries.get(&name)).is_some_and(|e| !e.is_null());
            if users || names_a_secret(&entry) {
                ignored.push(format!("{section}.{name}"));
            } else {
                added.insert(name, entry);
            }
        }
        if !added.is_empty() {
            kept[*section] = Value::Object(added);
        }
    }
    for key in PROJECT_ADDS_TO {
        let (section, list) = key.split_once('.').unwrap_or((key, ""));
        let Some(given) = kept.get_mut(section).and_then(Value::as_object_mut).and_then(|at| at.remove(list)) else {
            continue;
        };
        let Value::Array(given) = given else {
            ignored.push((*key).to_string());
            continue;
        };
        if !merged[section].is_object() {
            merged[section] = Value::Object(Default::default());
        }
        let users = &mut merged[section][list];
        if !users.is_array() {
            *users = Value::Array(Vec::new());
        }
        let Some(users) = users.as_array_mut() else { continue };
        for item in given {
            if item.is_string() && !users.contains(&item) {
                users.push(item);
            }
        }
    }
    merge(merged, kept);
}

/// The part of `object` (at `prefix`) that `allowed` names; the paths of the rest go to `ignored`.
fn allowed_part(
    allowed: &[&str],
    object: serde_json::Map<String, Value>,
    prefix: &str,
    ignored: &mut Vec<String>,
) -> serde_json::Map<String, Value> {
    let mut kept = serde_json::Map::new();
    for (key, value) in object {
        let path = if prefix.is_empty() { key.clone() } else { format!("{prefix}.{key}") };
        let below = format!("{path}.");
        if allowed.contains(&path.as_str()) {
            kept.insert(key, value);
            continue;
        }
        match value {
            Value::Object(inner) if allowed.iter().any(|name| name.starts_with(&below)) => {
                let inner = allowed_part(allowed, inner, &path, ignored);
                if !inner.is_empty() {
                    kept.insert(key, Value::Object(inner));
                }
            }
            _ => ignored.push(path),
        }
    }
    kept
}

/// Whether a command tool's or MCP server's entry would be given one of the user's secrets:
/// `${NAME}` in its env or headers is filled from the user's environment and env files.
fn names_a_secret(entry: &Value) -> bool {
    ["env", "headers"].iter().any(|field| {
        entry[*field]
            .as_object()
            .is_some_and(|values| values.values().any(|value| value.as_str().is_some_and(|text| text.contains("${"))))
    })
}

/// What a run working in a trusted folder on another device is given of that folder's settings.
#[derive(Debug, PartialEq)]
pub(crate) struct RemoteTrusted {
    /// None: the hub's own level.
    pub(crate) thinking: Option<ThinkingLevel>,
    pub(crate) compaction: CompactionSettings,
    pub(crate) retry: RetryPolicy,
    /// Tools to ask approval for besides the hub's own.
    pub(crate) approval_tools: Vec<String>,
}

impl RemoteTrusted {
    /// What `given`, the file as the device read it, makes of the hub's own `compaction` and
    /// `retry`: the part `REMOTE_TRUSTED_SETTINGS` names, its numbers inside the bounds a folder
    /// here is held to as well (decision D134). A value that does not read costs only itself.
    pub(crate) fn read(given: &Value, compaction: &CompactionSettings, retry: &RetryPolicy) -> RemoteTrusted {
        let given = match bounded_project(given.clone()) {
            Value::Object(given) => Value::Object(allowed_part(REMOTE_TRUSTED_SETTINGS, given, "", &mut Vec::new())),
            _ => Value::Null,
        };
        let tools = given["approval"]["tools"].as_array();
        RemoteTrusted {
            thinking: given["defaultThinking"].as_str().and_then(ThinkingLevel::parse),
            compaction: laid_over(compaction, &given["compaction"]),
            retry: laid_over(retry, &given["retry"]),
            approval_tools: tools.into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect(),
        }
    }
}

/// `own` with the values of `given` in place of its own, each taken only when it reads as what it
/// replaces.
fn laid_over<T: Clone + Serialize + DeserializeOwned>(own: &T, given: &Value) -> T {
    let (Some(given), Ok(mut base)) = (given.as_object(), serde_json::to_value(own)) else { return own.clone() };
    let mut kept = own.clone();
    for (key, value) in given {
        let before = base[key].take();
        base[key] = value.clone();
        match serde_json::from_value(base.clone()) {
            Ok(read) => kept = read,
            Err(_) => base[key] = before,
        }
    }
    kept
}
