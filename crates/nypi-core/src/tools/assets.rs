//! `asset_manage` (decision D77): the registry of what Lucia looks after
//! (`nypi_vault::assets`), read and changed in the harness's process. The registry refuses any
//! field that looks like a raw secret; a failure is a result the model reads.

use std::sync::Arc;

use async_trait::async_trait;
use nypi_agent::{Tool, ToolContext, ToolOutput};
use nypi_ai::ToolDefinition;
use nypi_vault::assets::{AssetChange, AssetKind, AssetRegistry, AssetSteward, line};
use serde_json::{Value, json};

use super::vault::text_of;

/// `asset_manage`.
pub struct AssetTool {
    pub registry: Arc<AssetRegistry>,
}

#[async_trait]
impl Tool for AssetTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "asset_manage".into(),
            description: "The registry of what you look after for the user and for yourself: accounts, servers, \
                domains, subscriptions, identities, deliverables. list, get, upsert (add, or change the record `id` \
                names), remove, expiring_within_days. A record holds how the thing is named and when it renews, \
                never a secret: secrets are named by handle in secretRefs (cred://<scope>/<name>), and the user \
                stores their values with `nypi secrets set`."
                .into(),
            parameters: json!({
                "type": "object",
                "required": ["action"],
                "properties": {
                    "action": { "type": "string", "enum": ["list", "get", "upsert", "remove", "expiring_within_days"] },
                    "id": { "type": "string" },
                    "kind": { "type": "string", "enum": ["account", "server", "domain", "subscription", "identity", "deliverable"] },
                    "steward": { "type": "string", "enum": ["user", "agent"], "description": "Whose it is: the user's, which you look after, or your own (default user)" },
                    "name": { "type": "string" },
                    "identifier": { "type": "string", "description": "Non-secret handle: a domain, user name, host, URL" },
                    "secretRefs": { "type": "array", "items": { "type": "string" }, "description": "cred:// handles only" },
                    "renewsAt": { "type": "string", "description": "YYYY-MM-DD; empty clears it" },
                    "notes": { "type": "string" },
                    "days": { "type": "integer", "description": "For expiring_within_days (default 30)" }
                }
            }),
        }
    }

    async fn execute(&self, args: Value, _ctx: ToolContext) -> anyhow::Result<ToolOutput> {
        let registry = &self.registry;
        Ok(match args["action"].as_str().unwrap_or_default() {
            "list" => {
                let records = registry.list();
                if records.is_empty() {
                    ToolOutput::text("The registry is empty.")
                } else {
                    ToolOutput::text(records.iter().map(line).collect::<Vec<_>>().join("\n"))
                }
            }
            "get" => match text_of(&args, "id").and_then(|id| registry.get(&id)) {
                Some(record) => {
                    let notes = if record.notes.is_empty() { String::new() } else { format!("\n{}", record.notes) };
                    ToolOutput::text(format!("{}{notes}\nupdated {}", line(&record), record.updated_at))
                }
                None => ToolOutput::error("No such asset (list shows the ids)"),
            },
            "upsert" => {
                let kind = match args["kind"].as_str() {
                    Some(kind) => match AssetKind::parse(kind) {
                        Some(kind) => Some(kind),
                        None => return Ok(ToolOutput::error(format!("Unknown kind: {kind}"))),
                    },
                    None => None,
                };
                let steward = match args["steward"].as_str() {
                    Some("agent") => Some(AssetSteward::Agent),
                    // `owner` is the name records were written with before decision D89.
                    Some("user" | "owner") => Some(AssetSteward::User),
                    Some(other) => return Ok(ToolOutput::error(format!("Unknown steward: {other}"))),
                    None => None,
                };
                let change = AssetChange {
                    id: text_of(&args, "id"),
                    kind,
                    steward,
                    name: args["name"].as_str().map(str::to_string),
                    identifier: args["identifier"].as_str().map(str::to_string),
                    secret_refs: args["secretRefs"]
                        .as_array()
                        .map(|refs| refs.iter().filter_map(|r| r.as_str().map(str::to_string)).collect()),
                    renews_at: args["renewsAt"]
                        .as_str()
                        .map(|at| Some(at.to_string()).filter(|at| !at.trim().is_empty())),
                    notes: args["notes"].as_str().map(str::to_string),
                };
                match registry.upsert(change) {
                    Ok(record) => ToolOutput::text(format!("Saved: {}", line(&record))),
                    Err(error) => ToolOutput::error(error),
                }
            }
            "remove" => match text_of(&args, "id").map(|id| registry.remove(&id)) {
                Some(Ok(true)) => ToolOutput::text("Removed."),
                Some(Ok(false)) | None => ToolOutput::error("No such asset (list shows the ids)"),
                Some(Err(error)) => ToolOutput::error(error),
            },
            "expiring_within_days" => {
                let days = args["days"].as_i64().unwrap_or(30).clamp(0, 3650);
                let due = registry.expiring_within(days, chrono::Local::now().date_naive());
                if due.is_empty() {
                    ToolOutput::text(format!("Nothing renews or expires within {days} days."))
                } else {
                    let lines: Vec<String> = due
                        .iter()
                        .map(|(record, left)| match left {
                            left if *left < 0 => format!("{} · {} days past", line(record), -left),
                            left => format!("{} · in {left} days", line(record)),
                        })
                        .collect();
                    ToolOutput::text(lines.join("\n"))
                }
            }
            other => ToolOutput::error(format!("Unknown action: {other}")),
        })
    }
}
