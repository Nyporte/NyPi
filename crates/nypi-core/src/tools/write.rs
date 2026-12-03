//! `write`: create or overwrite a file, whole or not at all, creating parent directories.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Context as _;
use async_trait::async_trait;
use nypi_agent::{Tool, ToolContext, ToolOutput};
use nypi_ai::ToolDefinition;
use serde_json::{Value, json};

use super::files::write_whole;
use super::{file_lock, resolve_path, writable};
use crate::protected::Protected;

pub struct WriteTool {
    pub cwd: PathBuf,
    pub protected: Arc<Protected>,
}

#[async_trait]
impl Tool for WriteTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "write".into(),
            description: "Write content to a file. Creates the file if it doesn't exist, overwrites if it does. Automatically creates parent directories.".into(),
            parameters: json!({
                "type": "object",
                "required": ["path", "content"],
                "properties": {
                    "path": { "type": "string", "description": "Path to the file to write (relative or absolute)" },
                    "content": { "type": "string", "description": "Content to write to the file" }
                }
            }),
        }
    }

    async fn execute(&self, args: Value, _ctx: ToolContext) -> anyhow::Result<ToolOutput> {
        let path = resolve_path(&self.cwd, args["path"].as_str().unwrap_or_default());
        let content = args["content"].as_str().unwrap_or_default().to_string();
        let real = writable(&self.protected, &path)?;
        let lock = file_lock(&real);
        let guard = lock.lock_owned().await;
        tokio::task::spawn_blocking(move || {
            // Held until the write is over, also when this call is given up on.
            let _guard = guard;
            if let Some(parent) = real.parent() {
                std::fs::create_dir_all(parent).with_context(|| format!("Cannot create {}", parent.display()))?;
            }
            let created =
                write_whole(&real, content.as_bytes()).with_context(|| format!("Cannot write {}", path.display()))?;
            Ok(ToolOutput::text(format!("Successfully wrote {} bytes to {}", content.len(), path.display()))
                .with_details(json!({ "path": path, "created": created })))
        })
        .await?
    }
}
