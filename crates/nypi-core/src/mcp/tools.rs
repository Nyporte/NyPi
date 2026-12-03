//! What a connected MCP server offers the agent: its tools, its resources as two tools of their
//! own, and the arguments of its prompt templates.

use std::collections::BTreeMap;
use std::sync::Arc;

use anyhow::bail;
use async_trait::async_trait;
use nypi_agent::{Tool, ToolContext, ToolOutput};
use nypi_ai::{ContentBlock, ToolDefinition};
use serde_json::{Value, json};

use super::{CALL_TIMEOUT, McpClient, McpPrompt, McpServerConfig, STARTUP_TIMEOUT};
use crate::sandbox::Sandbox;

/// Resource listings can be huge; the model gets the first pages and is told there are more.
const MAX_RESOURCE_PAGES: usize = 5;

/// An MCP server tool adapted to the agent's `Tool` trait.
pub struct McpTool {
    client: Arc<McpClient>,
    remote_name: String,
    definition: ToolDefinition,
}

#[async_trait]
impl Tool for McpTool {
    fn definition(&self) -> ToolDefinition {
        self.definition.clone()
    }

    async fn execute(&self, args: Value, ctx: ToolContext) -> anyhow::Result<ToolOutput> {
        let call =
            self.client.request("tools/call", json!({ "name": self.remote_name, "arguments": args }), CALL_TIMEOUT);
        let result = tokio::select! {
            result = call => result?,
            _ = ctx.cancel.cancelled() => bail!("Operation aborted"),
        };
        Ok(to_output(&result))
    }
}

#[derive(Clone, Copy)]
enum ResourceAction {
    List,
    Read,
}

/// `list_resources` and `read_resource` for a server that offers resources.
pub struct McpResourceTool {
    client: Arc<McpClient>,
    action: ResourceAction,
    definition: ToolDefinition,
}

#[async_trait]
impl Tool for McpResourceTool {
    fn definition(&self) -> ToolDefinition {
        self.definition.clone()
    }

    async fn execute(&self, args: Value, ctx: ToolContext) -> anyhow::Result<ToolOutput> {
        let work = async {
            match self.action {
                ResourceAction::List => {
                    let (resources, more) =
                        self.client.list_all("resources/list", "resources", MAX_RESOURCE_PAGES).await?;
                    let mut lines: Vec<String> = resources
                        .iter()
                        .map(|r| {
                            let mut line = format!(
                                "{} — {}",
                                r["uri"].as_str().unwrap_or_default(),
                                r["name"].as_str().unwrap_or_default()
                            );
                            if let Some(mime) = r["mimeType"].as_str() {
                                line.push_str(&format!(" ({mime})"));
                            }
                            if let Some(description) = r["description"].as_str() {
                                line.push_str(&format!(": {description}"));
                            }
                            line
                        })
                        .collect();
                    if lines.is_empty() {
                        lines.push("(no resources)".into());
                    }
                    if more {
                        lines.push(format!(
                            "[more resources exist; only the first {MAX_RESOURCE_PAGES} pages are shown]"
                        ));
                    }
                    anyhow::Ok(ToolOutput::text(lines.join("\n")))
                }
                ResourceAction::Read => {
                    let uri = args["uri"].as_str().unwrap_or_default();
                    let result = self.client.request("resources/read", json!({ "uri": uri }), CALL_TIMEOUT).await?;
                    Ok(resource_output(&result))
                }
            }
        };
        tokio::select! {
            output = work => output,
            _ = ctx.cancel.cancelled() => bail!("Operation aborted"),
        }
    }
}

fn resource_output(result: &Value) -> ToolOutput {
    let mut content = Vec::new();
    for item in result["contents"].as_array().into_iter().flatten() {
        let mime = item["mimeType"].as_str().unwrap_or_default();
        if let Some(text) = item["text"].as_str() {
            content.push(ContentBlock::text(text));
        } else if let Some(blob) = item["blob"].as_str() {
            if mime.starts_with("image/") {
                content.push(ContentBlock::Image { data: blob.into(), mime_type: mime.into() });
            } else {
                content.push(ContentBlock::text(format!(
                    "[binary resource {} ({mime}, {} bytes base64)]",
                    item["uri"].as_str().unwrap_or_default(),
                    blob.len()
                )));
            }
        }
    }
    if content.is_empty() {
        content.push(ContentBlock::text("(empty resource)"));
    }
    ToolOutput { content, ..Default::default() }
}

/// Convert an MCP `CallToolResult` to model content.
fn to_output(result: &Value) -> ToolOutput {
    let mut content = Vec::new();
    for block in result["content"].as_array().into_iter().flatten() {
        match block["type"].as_str() {
            Some("text") => content.push(ContentBlock::text(block["text"].as_str().unwrap_or_default())),
            Some("image") => content.push(ContentBlock::Image {
                data: block["data"].as_str().unwrap_or_default().into(),
                mime_type: block["mimeType"].as_str().unwrap_or("image/png").into(),
            }),
            Some("resource") => {
                let resource = &block["resource"];
                let text = resource["text"]
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("[binary resource {}]", resource["uri"].as_str().unwrap_or_default()));
                content.push(ContentBlock::text(text));
            }
            Some("resource_link") => content.push(ContentBlock::text(format!(
                "[resource link: {} {}]",
                block["name"].as_str().unwrap_or_default(),
                block["uri"].as_str().unwrap_or_default()
            ))),
            Some(other) => content.push(ContentBlock::text(format!("[{other} content omitted]"))),
            None => {}
        }
    }
    if content.is_empty() {
        let structured = result.get("structuredContent").filter(|v| !v.is_null());
        content.push(ContentBlock::text(structured.map_or("(no output)".into(), |v| v.to_string())));
    }
    ToolOutput {
        content,
        details: result.get("structuredContent").cloned(),
        is_error: result["isError"].as_bool().unwrap_or(false),
        terminate: false,
    }
}

/// A connected server and the agent tools it provides.
pub type McpServer = (Arc<McpClient>, Vec<Arc<dyn Tool>>);

/// Connected servers, and one message per server that failed.
pub struct McpConnections {
    pub servers: Vec<McpServer>,
    pub errors: Vec<String>,
}

/// Connect every enabled server, the stdio ones started inside `sandbox`.
pub async fn connect_all(servers: &BTreeMap<String, McpServerConfig>, sandbox: &Sandbox) -> McpConnections {
    let attempts = servers.iter().filter(|(_, c)| !c.disabled).map(|(name, config)| async move {
        let connected = async {
            let client = McpClient::connect(name, config, sandbox).await?;
            let tools = server_tools(&client).await?;
            anyhow::Ok((client, tools))
        };
        (name.clone(), tokio::time::timeout(STARTUP_TIMEOUT, connected).await)
    });
    let mut connections = McpConnections { servers: Vec::new(), errors: Vec::new() };
    for (name, outcome) in futures::future::join_all(attempts).await {
        match outcome {
            Ok(Ok(server)) => connections.servers.push(server),
            Ok(Err(error)) => connections.errors.push(format!("MCP server {name}: {error:#}")),
            Err(_) => {
                connections.errors.push(format!("MCP server {name}: no response within {}s", STARTUP_TIMEOUT.as_secs()))
            }
        }
    }
    connections
}

/// Every agent tool a server provides: its tools, plus resource tools when it has resources.
pub async fn server_tools(client: &Arc<McpClient>) -> anyhow::Result<Vec<Arc<dyn Tool>>> {
    let mut tools: Vec<Arc<dyn Tool>> = Vec::new();
    for tool in client.list_tools().await? {
        tools.push(Arc::new(adapt(client, &tool)));
    }
    if client.has_capability("resources") {
        let server = &client.name;
        tools.push(Arc::new(McpResourceTool {
            client: client.clone(),
            action: ResourceAction::List,
            definition: ToolDefinition {
                name: tool_name(server, "list_resources"),
                description: format!("List the resources (files, records, documents) MCP server {server} offers."),
                parameters: json!({ "type": "object", "properties": {} }),
            },
        }));
        tools.push(Arc::new(McpResourceTool {
            client: client.clone(),
            action: ResourceAction::Read,
            definition: ToolDefinition {
                name: tool_name(server, "read_resource"),
                description: format!("Read one resource from MCP server {server} by URI."),
                parameters: json!({
                    "type": "object",
                    "properties": { "uri": { "type": "string", "description": "Resource URI from list_resources" } },
                    "required": ["uri"]
                }),
            },
        }));
    }
    Ok(tools)
}

/// Arguments for a prompt from command text: `key=value` pairs (quotes allowed), or the whole
/// text when the prompt takes exactly one argument.
pub fn parse_prompt_arguments(prompt: &McpPrompt, raw: &str) -> Result<BTreeMap<String, String>, String> {
    let raw = raw.trim();
    let mut arguments = BTreeMap::new();
    if !raw.is_empty() {
        let tokens = split_words(raw);
        let pairs: Vec<(String, String)> = tokens
            .iter()
            .filter_map(|t| t.split_once('=').map(|(k, v)| (k.to_string(), v.to_string())))
            .filter(|(k, _)| prompt.arguments.iter().any(|a| &a.name == k))
            .collect();
        if pairs.len() == tokens.len() {
            arguments.extend(pairs);
        } else if prompt.arguments.len() == 1 {
            let whole = if tokens.len() == 1 { tokens[0].clone() } else { raw.to_string() };
            arguments.insert(prompt.arguments[0].name.clone(), whole);
        } else {
            return Err(format!("Give the arguments as key=value. {}", argument_help(prompt)));
        }
    }
    let missing: Vec<&str> = prompt
        .arguments
        .iter()
        .filter(|a| a.required && !arguments.contains_key(&a.name))
        .map(|a| a.name.as_str())
        .collect();
    if !missing.is_empty() {
        return Err(format!("Missing required argument(s): {}. {}", missing.join(", "), argument_help(prompt)));
    }
    Ok(arguments)
}

fn argument_help(prompt: &McpPrompt) -> String {
    if prompt.arguments.is_empty() {
        return format!("/mcp:{}:{} takes no arguments.", prompt.server, prompt.name);
    }
    let list: Vec<String> =
        prompt.arguments.iter().map(|a| format!("{}{}", a.name, if a.required { " (required)" } else { "" })).collect();
    format!("/mcp:{}:{} takes: {}", prompt.server, prompt.name, list.join(", "))
}

/// Split on whitespace, keeping quoted runs together (quotes removed).
fn split_words(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    for c in text.chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => current.push(c),
            (None, '"' | '\'') => quote = Some(c),
            (None, c) if c.is_whitespace() => {
                if !current.is_empty() {
                    words.push(std::mem::take(&mut current));
                }
            }
            (None, c) => current.push(c),
        }
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

fn adapt(client: &Arc<McpClient>, tool: &Value) -> McpTool {
    let remote_name = tool["name"].as_str().unwrap_or_default().to_string();
    let mut parameters = tool["inputSchema"].clone();
    if !parameters.is_object() {
        parameters = json!({ "type": "object", "properties": {} });
    }
    McpTool {
        client: client.clone(),
        definition: ToolDefinition {
            name: tool_name(&client.name, &remote_name),
            description: tool["description"].as_str().unwrap_or_default().to_string(),
            parameters,
        },
        remote_name,
    }
}

/// `mcp__<server>__<tool>`, restricted to the characters and length providers accept.
fn tool_name(server: &str, tool: &str) -> String {
    let clean = |s: &str| {
        s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).collect::<String>()
    };
    let name = format!("mcp__{}__{}", clean(server), clean(tool));
    name.chars().take(64).collect()
}
