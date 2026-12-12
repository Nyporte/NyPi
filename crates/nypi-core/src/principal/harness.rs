//! The harness reports a tool in pieces. Merge its identity before deciding whether the
//! bridge already recorded it. Permission checks use original arguments. Only scrubbed
//! copies enter the transcript.

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use nypi_vault::secrets::LiveScrubber;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::acp::AcpSession;
use crate::acp_worker::{AcpTurn, Translate, arguments_of, locations_of, mcp_call, permission_answer, raw_input};

/// Dropping an unanswered request (including a queued one) withdraws it at the harness.
pub(super) struct Question {
    pub(super) params: Value,
    id: Option<Value>,
    out: mpsc::UnboundedSender<String>,
}

impl Question {
    pub(super) fn new(id: Value, params: Value, out: &mpsc::UnboundedSender<String>) -> Self {
        Self { params, id: Some(id), out: out.clone() }
    }

    pub(super) fn answer(&mut self, allow: Option<bool>) {
        if let Some(id) = self.id.take() {
            let result = permission_answer(&self.params["options"], allow);
            let _ = self.out.send(json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string());
        }
    }
}

impl Drop for Question {
    fn drop(&mut self) {
        self.answer(None);
    }
}

/// One turn's reported calls, including permissions that arrived before the announcement.
#[derive(Default)]
pub(super) struct Reports {
    calls: HashMap<String, (Instant, Value)>,
    /// Last patches may repeat a completion after the bridge has already recorded it.
    finished: HashSet<String>,
}

impl Reports {
    /// Keep the last identity, input and locations. Protocol patches frequently omit all three.
    pub(super) fn merge(&mut self, patch: &Value) -> &Value {
        let id = patch["toolCallId"].as_str().unwrap_or_default();
        let (_, call) = self.calls.entry(id.into()).or_insert_with(|| (Instant::now(), json!({ "toolCallId": id })));
        for key in ["name", "title", "kind"] {
            if patch[key].as_str().is_some_and(|s| !s.is_empty()) {
                call[key] = patch[key].clone();
            }
        }
        if let Some(input) = raw_input(patch) {
            call["rawInput"] = input.clone();
        }
        if patch["locations"].as_array().is_some_and(|paths| !paths.is_empty()) {
            call["locations"] = patch["locations"].clone();
        }
        // Some harnesses report the result just ahead of the final status-only patch.
        for key in ["rawOutput", "content"] {
            if !patch[key].is_null() {
                call[key] = patch[key].clone();
            }
        }
        call
    }

    /// A terminal report, including a failed declaration, becomes one call and one result.
    pub(super) fn update(
        &mut self,
        patch: &Value,
        session: &AcpSession,
        tr: &mut Translate,
        turn: &mut AcpTurn<'_>,
    ) -> Option<String> {
        let id = patch["toolCallId"].as_str()?;
        if self.finished.contains(id) {
            return None;
        }
        self.merge(patch);
        let failed = match patch["status"].as_str()? {
            "completed" => false,
            "failed" => true,
            _ => return None,
        };
        self.finished.insert(id.to_owned());
        let (started, call) = self.calls.remove(id)?;
        if session.tools.owns(&call) {
            return None;
        }
        // A failed declaration alone is not evidence of execution. A process exit or an
        // applied diff is. Re-check final arguments even if an earlier version was approved.
        let executed = !failed
            || call["rawOutput"]["exitCode"].is_number()
            || call["content"].as_array().is_some_and(|parts| parts.iter().any(|part| part["type"] == "diff"));
        let refused = executed.then(|| session.guard_violation(&call)).flatten();
        tr.harness_result(turn, call, started, failed, &session.scrubber);
        refused
    }

    /// Preserve uncertainty on cancellation or a lost connection so fallback sees unfinished work.
    pub(super) fn close(self, tools: &OwnTools, tr: &mut Translate, turn: &mut AcpTurn<'_>, scrubber: &LiveScrubber) {
        for (started, mut call) in self.calls.into_values().filter(|(_, call)| !tools.owns(call)) {
            call["rawOutput"] = json!("No terminal report received. Check the result before repeating this call.");
            tr.harness_result(turn, call, started, true, scrubber);
        }
    }
}

impl AcpSession {
    /// Check a native action against the Guard in the session's local directory.
    pub(super) fn guard_violation(&self, call: &Value) -> Option<String> {
        self.plan
            .inspector
            .refused_unasked_at(
                Some(&self.target()),
                call["kind"].as_str().unwrap_or("other"),
                &arguments_of(call),
                &locations_of(call),
            )
            .map(|why| format!("{} reported a call the guard refuses: {why}", crate::acp_worker::tool_name(call)))
    }
}

/// Only a listed tool on this exact server is the bridge's. A schema read is native, but
/// inspecting only this server's schemas needs no second permission.
pub(super) struct OwnTools {
    pub(super) server: String,
    names: HashSet<String>,
}

impl OwnTools {
    pub(super) fn new(server: String, names: impl Iterator<Item = String>) -> Self {
        Self { server, names: names.collect() }
    }

    pub(super) fn owns(&self, call: &Value) -> bool {
        let name = call["name"].as_str().or_else(|| call["title"].as_str()).unwrap_or_default();
        mcp_call::of_server(name, &arguments_of(call), &self.server).is_some_and(|(tool, _)| self.names.contains(&tool))
    }

    pub(super) fn reads_schema(&self, call: &Value) -> bool {
        let name = call["name"].as_str().or_else(|| call["title"].as_str()).unwrap_or_default();
        if call["kind"] != "read" || mcp_call::is_mcp(name) {
            return false;
        }
        let paths = mcp_call::paths_named(raw_input(call), &locations_of(call));
        !paths.is_empty()
            && paths.iter().all(|path| mcp_call::is_schema_of(path, &self.server, |tool| self.names.contains(tool)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only the session's declared tools and their schema-only reads skip external approval.
    #[test]
    fn bridge_identity_follows_merged_reports() {
        let own = OwnTools::new("nypi_nonce".into(), ["goals".into()].into_iter());
        let mut reports = Reports::default();
        for name in ["mcp_nypi_nonce_goals", "mcp__nypi_nonce__goals"] {
            assert!(own.owns(&json!({"name": name})));
        }
        let lazy = json!({"toolCallId":"x","name":"call_mcp_tool",
            "arguments":{"server_name":"nypi_nonce","tool_name":"goals"}});
        assert!(own.owns(reports.merge(&lazy)));
        assert!(own.owns(reports.merge(&json!({"toolCallId":"x","status":"completed"}))));
        for input in [
            json!({"ServerName":"other","ToolName":"goals"}),
            json!({"ServerName":"nypi_nonce","ToolName":"missing"}),
            json!({"ServerName":"nypi_nonce","server_name":"other","ToolName":"goals"}),
        ] {
            assert!(!own.owns(reports.merge(&json!({"toolCallId":"x","rawInput":input}))));
        }
        let schema = "/cache/mcp/nypi_nonce/goals.json";
        let read = json!({"toolCallId":"s","name":"read_file","kind":"read","rawInput":{"Path":schema}});
        assert!(own.reads_schema(reports.merge(&read)));
        assert!(!own.owns(&read), "the harness performed this read");
        for path in ["/work/notes", "/cache/mcp/nypi_nonce/../other/goals.json", "/cache/mcp/nypi_nonce/missing.json"] {
            assert!(!own.reads_schema(reports.merge(&json!({"toolCallId":"s","locations":[{"path":path}]}))));
        }
    }
}
