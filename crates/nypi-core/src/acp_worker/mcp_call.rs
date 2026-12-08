//! How an ACP agent names a call of a tool on an MCP server it was given (decision D140), read in
//! one place for the Principal's lockdown, the task's fabric, and the Inspector. An agent writes
//! such a call in one of two ways:
//! - eagerly, by a name of its own that carries both: `mcp_<server>_<tool>`, `mcp__<server>__<tool>`;
//! - lazily, as agy 1.5.26 does: one wrapper tool, `call_mcp_tool`, whose input names the server,
//!   the tool, and the tool's own arguments (`{ "ServerName", "ToolName", "Arguments" }`), after a
//!   read of the tool's schema from a file of its own (`<...>/mcp/<server>/<tool>.json`).
//!
//! Only the shapes are read here; whose server is whose is the caller's to say.

use serde_json::{Map, Value, json};

/// The wrapper tool through which an agent that loads MCP tools lazily calls them.
pub(crate) const CALL_MCP_TOOL: &str = "call_mcp_tool";

/// The tool of `server` an eagerly written name means.
pub(crate) fn eager<'a>(name: &'a str, server: &str) -> Option<&'a str> {
    name.strip_prefix(&format!("mcp__{server}__"))
        .or_else(|| name.strip_prefix(&format!("mcp_{server}_")))
        .filter(|tool| !tool.is_empty())
}

/// What a `call_mcp_tool` call's input says it calls.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Wrapped {
    /// Its input names no server and no tool: an update that left out what it said before.
    Unsaid,
    /// A server, a tool, and the tool's own arguments (an empty object when none are given).
    Calls { server: String, tool: String, arguments: Value },
    /// It names them in a way that cannot be read as one call: one without the other, a name
    /// that is not text, or two spellings of a field that disagree.
    Unclear,
}

/// What a wrapper's `input` names, whatever case or separator its fields are spelled in
/// (`ServerName`, `serverName`, `server_name`).
pub(crate) fn wrapped(input: &Value) -> Wrapped {
    let Some(fields) = input.as_object() else { return Wrapped::Unsaid };
    let (server, tool) = (field(fields, &["servername"]), field(fields, &["toolname"]));
    let (server, tool) = match (server, tool) {
        (Field::Missing, Field::Missing) => return Wrapped::Unsaid,
        (Field::One(Value::String(server)), Field::One(Value::String(tool))) => (server.clone(), tool.clone()),
        _ => return Wrapped::Unclear,
    };
    if server.trim().is_empty() || tool.trim().is_empty() {
        return Wrapped::Unclear;
    }
    let arguments = match field(fields, &["arguments", "args"]) {
        Field::Missing | Field::One(Value::Null) => json!({}),
        Field::One(arguments @ Value::Object(_)) => arguments.clone(),
        // An agent may pass them as JSON text.
        Field::One(Value::String(text)) => match serde_json::from_str::<Value>(text) {
            Ok(arguments @ Value::Object(_)) => arguments,
            _ => return Wrapped::Unclear,
        },
        Field::One(_) | Field::Many => return Wrapped::Unclear,
    };
    Wrapped::Calls { server, tool, arguments }
}

/// A call's tool on `server` and that tool's own arguments, as the agent wrote it: `name` and
/// `input` are the call's name and input as last reported.
pub(crate) fn of_server(name: &str, input: &Value, server: &str) -> Option<(String, Value)> {
    if let Some(tool) = eager(name, server) {
        return Some((tool.to_string(), input.clone()));
    }
    if name != CALL_MCP_TOOL {
        return None;
    }
    match wrapped(input) {
        Wrapped::Calls { server: named, tool, arguments } if named == server => Some((tool, arguments)),
        _ => None,
    }
}

/// The names a call may be listed under in `approval.tools`: its own, and for a wrapper the tool
/// it calls, bare and as `mcp__<server>__<tool>` (how such lists name an MCP server's tools).
pub(crate) fn listed_names(name: &str, input: &Value) -> Vec<String> {
    let mut names = vec![name.to_string()];
    if name == CALL_MCP_TOOL
        && let Wrapped::Calls { server, tool, .. } = wrapped(input)
    {
        names.push(format!("mcp__{server}__{tool}"));
        names.push(tool);
    }
    names
}

/// Whether a call is of a tool on an MCP server, by either way of naming one.
pub(crate) fn is_mcp(name: &str) -> bool {
    name == CALL_MCP_TOOL || name.starts_with("mcp_")
}

/// Whether `path` is the file an agent reads a tool's schema from before it calls the tool
/// lazily: `.../mcp/<server>/<tool>.json`, `tool` among `tools`, with no step back (`..`).
pub(crate) fn is_schema_of(path: &str, server: &str, tools: impl Fn(&str) -> bool) -> bool {
    let steps: Vec<&str> = path.split(['/', '\\']).collect();
    if steps.contains(&"..") {
        return false;
    }
    match steps.as_slice() {
        [.., "mcp", named, file] => {
            *named == server && file.strip_suffix(".json").is_some_and(|tool| !tool.is_empty() && tools(tool))
        }
        _ => false,
    }
}

/// Every path a call names: its `locations`, and in its input each text under a key that names
/// a path, a file, or a folder, and each text that is written as a path (`/...`, `~...`, `C:\...`,
/// `file:...`) under any other key.
pub(crate) fn paths_named(input: Option<&Value>, locations: &[String]) -> Vec<String> {
    let mut paths = locations.to_vec();
    if let Some(input) = input {
        collect_paths(input, false, &mut paths);
    }
    paths
}

fn collect_paths(value: &Value, under_path_key: bool, paths: &mut Vec<String>) {
    match value {
        Value::String(text) if under_path_key || looks_like_path(text) => paths.push(text.clone()),
        Value::Array(items) => items.iter().for_each(|item| collect_paths(item, under_path_key, paths)),
        Value::Object(fields) => {
            for (key, value) in fields {
                collect_paths(value, under_path_key || names_a_path(key), paths);
            }
        }
        _ => {}
    }
}

fn names_a_path(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    ["path", "file", "uri", "url", "dir", "folder"].iter().any(|part| key.contains(part))
        || ["cwd", "target", "source", "destination"].contains(&key.as_str())
}

fn looks_like_path(text: &str) -> bool {
    let text = text.trim_start();
    let drive = text.as_bytes();
    text.starts_with(['/', '~', '\\'])
        || text.starts_with("file:")
        || (drive.len() > 2 && drive[0].is_ascii_alphabetic() && drive[1] == b':' && matches!(drive[2], b'\\' | b'/'))
}

/// What one field holds, by its name in any case or separator.
enum Field<'a> {
    Missing,
    One(&'a Value),
    /// Spelled more than once, with values that differ.
    Many,
}

fn field<'a>(fields: &'a Map<String, Value>, names: &[&str]) -> Field<'a> {
    let mut found: Option<&Value> = None;
    for (key, value) in fields {
        let key: String = key.chars().filter(|c| *c != '_' && *c != '-').collect::<String>().to_ascii_lowercase();
        if !names.contains(&key.as_str()) {
            continue;
        }
        match found {
            Some(seen) if seen != value => return Field::Many,
            _ => found = Some(value),
        }
    }
    found.map_or(Field::Missing, Field::One)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wrapper_is_read_in_every_spelling_and_refused_when_unclear() {
        for input in [
            json!({ "ServerName": "s", "ToolName": "t", "Arguments": { "a": 1 } }),
            json!({ "serverName": "s", "toolName": "t", "arguments": { "a": 1 } }),
            json!({ "server_name": "s", "tool_name": "t", "args": { "a": 1 } }),
            json!({ "ServerName": "s", "ToolName": "t", "Arguments": "{\"a\":1}" }),
        ] {
            let expected = Wrapped::Calls { server: "s".into(), tool: "t".into(), arguments: json!({ "a": 1 }) };
            assert_eq!(wrapped(&input), expected, "{input}");
        }
        let bare = wrapped(&json!({ "ServerName": "s", "ToolName": "t" }));
        assert_eq!(bare, Wrapped::Calls { server: "s".into(), tool: "t".into(), arguments: json!({}) });
        assert_eq!(wrapped(&json!({})), Wrapped::Unsaid);
        assert_eq!(wrapped(&json!({ "title": "MCP Tool t" })), Wrapped::Unsaid);
        assert_eq!(wrapped(&Value::Null), Wrapped::Unsaid);
        for unclear in [
            json!({ "ServerName": "s" }),
            json!({ "ToolName": "t" }),
            json!({ "ServerName": 1, "ToolName": "t" }),
            json!({ "ServerName": "", "ToolName": "t" }),
            json!({ "ServerName": "s", "server_name": "other", "ToolName": "t" }),
            json!({ "ServerName": "s", "ToolName": "t", "Arguments": [1] }),
            json!({ "ServerName": "s", "ToolName": "t", "Arguments": "not json" }),
        ] {
            assert_eq!(wrapped(&unclear), Wrapped::Unclear, "{unclear}");
        }
    }

    #[test]
    fn a_call_of_a_server_is_found_by_either_way_of_naming_it() {
        let args = json!({ "path": "/a" });
        assert_eq!(of_server("mcp_s_nypi_read", &args, "s"), Some(("nypi_read".into(), args.clone())));
        assert_eq!(of_server("mcp__s__nypi_read", &args, "s"), Some(("nypi_read".into(), args.clone())));
        let lazy = json!({ "ServerName": "s", "ToolName": "nypi_read", "Arguments": args });
        assert_eq!(of_server(CALL_MCP_TOOL, &lazy, "s"), Some(("nypi_read".into(), args.clone())));
        assert_eq!(of_server(CALL_MCP_TOOL, &lazy, "other"), None);
        assert_eq!(of_server("run_command", &lazy, "s"), None, "only the wrapper is read as one");
        assert_eq!(of_server(CALL_MCP_TOOL, &json!({}), "s"), None);
        assert_eq!(of_server("mcp_s_", &args, "s"), None);
    }

    #[test]
    fn only_a_schema_file_of_the_server_and_a_known_tool_is_one() {
        let known = |tool: &str| tool == "start_task";
        for path in [
            "/Users/u/.gemini/app/mcp/nypi_ab/start_task.json",
            "C:\\Users\\u\\.gemini\\app\\mcp\\nypi_ab\\start_task.json",
            "mcp/nypi_ab/start_task.json",
        ] {
            assert!(is_schema_of(path, "nypi_ab", known), "{path}");
        }
        for path in [
            "/Users/u/.gemini/app/mcp/other/start_task.json",
            "/Users/u/.gemini/app/mcp/nypi_ab/run_command.json",
            "/Users/u/.gemini/app/mcp/nypi_ab/start_task.txt",
            "/Users/u/.gemini/app/mcp/nypi_ab/.json",
            "/Users/u/.gemini/app/mcp/nypi_ab/../../../../.ssh/start_task.json",
            "/Users/u/../mcp/nypi_ab/start_task.json",
            "/Users/u/.gemini/app/other/nypi_ab/start_task.json",
            "/etc/passwd",
            "",
        ] {
            assert!(!is_schema_of(path, "nypi_ab", known), "{path}");
        }
    }

    #[test]
    fn the_paths_a_call_names_are_found_under_any_key_that_holds_one() {
        let input = json!({
            "Path": "a.txt",
            "Paths": ["b", "c"],
            "Query": "/etc/passwd",
            "toolSummary": "Reading the schema",
            "Nested": { "TargetFile": "d" },
            "StartLine": 3,
        });
        let mut paths = paths_named(Some(&input), &["e".to_string()]);
        paths.sort();
        assert_eq!(paths, ["/etc/passwd", "a.txt", "b", "c", "d", "e"]);
        assert!(paths_named(None, &[]).is_empty());
    }

    #[test]
    fn a_wrapper_is_listed_under_the_tool_it_calls_too() {
        let lazy = json!({ "ServerName": "gmail", "ToolName": "send", "Arguments": {} });
        assert_eq!(listed_names(CALL_MCP_TOOL, &lazy), ["call_mcp_tool", "mcp__gmail__send", "send"]);
        assert_eq!(listed_names("run_command", &lazy), ["run_command"]);
        assert!(is_mcp(CALL_MCP_TOOL) && is_mcp("mcp__gmail__send") && !is_mcp("run_command"));
    }
}
