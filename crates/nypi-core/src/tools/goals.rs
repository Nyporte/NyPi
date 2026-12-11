//! `goals`: the agent's versioned access to the user's goals file (nypi-core/src/goals.rs).
//! The guard blocks writing the file with other tools, so every change keeps its reason.

use std::path::PathBuf;

use async_trait::async_trait;
use nypi_agent::{ExecutionMode, Tool, ToolContext, ToolOutput};
use nypi_ai::ToolDefinition;
use serde_json::{Value, json};

use crate::goals::{Change, GoalsFile, Term};

pub struct GoalsTool {
    /// `~/.nypi/goals.md`
    pub path: PathBuf,
    /// Lucia's vault, where a goal's project folder is (`vault`).
    pub vault: Option<PathBuf>,
}

impl GoalsTool {
    /// The goal a call added or changed, as its result's `details` name it (decision D150):
    /// what whoever needs the id reads, never the reply's words.
    pub fn changed(output: &ToolOutput) -> Option<&str> {
        output.details.as_ref()?.get("goal")?.as_str()
    }
}

#[async_trait]
impl Tool for GoalsTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "goals".into(),
            description: "Read or change the user's goals (short, medium, long term), which you keep advancing. Record \
                progress as you make it: update a goal's next step after you move it, mark it done when it is done. Add \
                a goal only when the user states one; never invent the user's goals. Every change is versioned with \
                your reason."
                .into(),
            parameters: json!({
                "type": "object",
                "required": ["action"],
                "properties": {
                    "action": { "type": "string", "enum": ["list", "add", "update", "done", "reopen"] },
                    "id": { "type": "string", "description": "Goal id, for update, done, reopen" },
                    "term": { "type": "string", "enum": ["short", "medium", "long"], "description": "For add" },
                    "text": { "type": "string", "description": "The goal (add), or its new wording (update)" },
                    "next": { "type": "string", "description": "The next concrete step; empty clears it" },
                    "due": { "type": "string", "description": "YYYY-MM-DD; empty clears it" },
                    "dir": { "type": "string", "description": "Project folder the goal is about" },
                    "vault": { "type": "string", "description": "The goal's campaign in the vault, 10-projects/<name>, whose plan.md tasks for it see; empty clears it" },
                    "note": { "type": "string", "description": "Short status note, for example what blocks it" },
                    "reason": { "type": "string", "description": "Why this change, recorded with the version" }
                }
            }),
        }
    }

    fn execution_mode(&self) -> ExecutionMode {
        ExecutionMode::Sequential
    }

    async fn execute(&self, args: Value, _ctx: ToolContext) -> anyhow::Result<ToolOutput> {
        let file = GoalsFile::new(self.path.clone());
        let field = |k: &str| args[k].as_str().map(str::to_string);
        let vault = match (field("vault"), &self.vault) {
            (None, _) => None,
            (Some(value), Some(root)) => match crate::goals::check_project(root, &value) {
                Ok(value) => Some(value),
                Err(error) => return Ok(ToolOutput::error(error)),
            },
            (Some(_), None) => return Ok(ToolOutput::error("There is no vault here to hold a project folder.")),
        };
        let change = Change {
            text: field("text"),
            next: field("next"),
            due: field("due"),
            dir: field("dir"),
            vault,
            note: field("note"),
            done: None,
        };
        let reason = field("reason").unwrap_or_default();
        let id = field("id").unwrap_or_default();
        let written = [&change.text, &change.next, &change.note].into_iter().flatten().map(String::as_str);
        if let Some(refused) = super::raw_secret_refusal("The goal", written.chain([reason.as_str()])) {
            return Ok(refused);
        }
        let action = field("action").unwrap_or_default();
        // What an update sets `done` to; an add has no goal to update yet.
        let done = match action.as_str() {
            "list" => {
                let text = file.read();
                return Ok(ToolOutput::text(if text.trim().is_empty() { "(no goals yet)".into() } else { text }));
            }
            "add" | "update" => None,
            "done" => Some(true),
            "reopen" => Some(false),
            other => return Ok(ToolOutput::error(format!("Unknown action: {other}"))),
        };
        let term = field("term").and_then(|t| Term::parse(&t)).unwrap_or(Term::Short);
        // The change reads the file and writes it back, synced, under the file's write lock
        // (`GoalsFile::change`): a lock of threads, taken and let go off the async threads, so
        // none of them waits on it or on the disk and no guard of it is held across an await.
        let changed = tokio::task::spawn_blocking({
            let reason = reason.clone();
            move || -> anyhow::Result<(String, String)> {
                if action == "add" {
                    let text = change.text.clone().unwrap_or_default();
                    let id = file.add(term, &text, &Change { text: None, ..change }, &reason)?;
                    return Ok((format!("Added goal {id}."), id));
                }
                let goal = file.update(&id, &Change { done, ..change }, &reason)?;
                let said = match done {
                    None => format!("Updated goal {}: {}", goal.id, goal.text),
                    Some(true) => format!("Marked goal {} done: {}", goal.id, goal.text),
                    Some(false) => format!("Reopened goal {}: {}", goal.id, goal.text),
                };
                Ok((said, goal.id))
            }
        })
        .await?;
        Ok(match changed {
            Ok((text, goal)) => {
                ToolOutput::text(text).with_details(json!({ "path": self.path, "reason": reason, "goal": goal }))
            }
            Err(error) => ToolOutput::error(format!("{error:#}")),
        })
    }
}
