//! Scripted app-server peer for both planes. A tool succeeds only after a real
//! round trip through the session's loopback MCP endpoint and the permission router.
import { createInterface } from "node:readline";
import assert from "node:assert/strict";

const [role] = process.argv.slice(2);
const principal = role === "principal";
const pending = new Map();
let next = 100;
let server;
let endpoint;
let cwd;
function send(message) { process.stdout.write(JSON.stringify(message) + "\n"); }
function ask(method, params) {
  const id = ++next;
  send({ id, method, params });
  return new Promise(resolve => pending.set(id, resolve));
}
async function turn(id, params) {
  const sid = params.threadId;
  const turnId = String(id);
  const ids = { threadId: sid, turnId };
  const item = (method, value) => send({ method, params: { ...ids, item: value } });
  send({ id, result: { turn: { id: turnId } } });
  const command = { type: "commandExecution", id: "cmd", command: "pwd", cwd };
  item("item/started", command);
  const permission = await ask("item/commandExecution/requestApproval", { ...ids, itemId: "cmd", command: "pwd", cwd });
  assert.equal(permission.decision, "accept");
  item("item/completed", { ...command, status: "completed", exitCode: 0, aggregatedOutput: "checked" });

  const tool = principal ? "conclude_activation" : "nypi_devices";
  const args = principal ? { disposition: "noted_only", reason: "checked both tools" } : {};
  const mcp = { type: "mcpToolCall", id: "mcp", server, tool, arguments: args };
  item("item/started", mcp);
  const confirm = await ask("mcpServer/elicitation/request", {
    ...ids, turnId: null, serverName: server, mode: "form", requestedSchema: { type: "object", properties: {} },
    _meta: { codex_approval_kind: "mcp_tool_call", tool_name: tool, tool_params: args },
  });
  assert.equal(confirm.action, "accept");
  const response = await fetch(endpoint.url, {
    method: "POST", headers: { ...endpoint.http_headers, "Content-Type": "application/json" },
    body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tools/call", params: { name: tool, arguments: args } }),
  });
  const body = await response.json();
  assert.ok(body.result && !body.result.isError, JSON.stringify(body.error));
  item("item/completed", { ...mcp, status: "completed", result: body.result });
  item("item/completed", { id: "reply", type: "agentMessage", text: "Done: checked both tools" });
  send({ method: "turn/completed", params: { threadId: sid, turn: { id: turnId, status: "completed" } } });
}

for await (const line of createInterface({ input: process.stdin })) {
  const { id, method, params, result } = JSON.parse(line);
  if (pending.has(id) && !method) { pending.get(id)(result); pending.delete(id); continue; }
  switch (method) {
    case "initialize": send({ id, result: {} }); break;
    case "model/list": send({ id, result: { data: [{ model: "fixture", displayName: "Fixture" }] } }); break;
    case "config/read": send({ id, result: { config: {} } }); break;
    case "thread/start":
      cwd = params.cwd;
      [server, endpoint] = Object.entries(params.config.mcp_servers)[0];
      send({ id, result: { thread: { id: "fixture" }, model: "fixture", approvalPolicy: params.approvalPolicy,
        approvalsReviewer: "user", sandbox: { type: "readOnly" } } });
      break;
    case "turn/start": turn(id, params).catch(error => { console.error(error); process.exit(1); }); break;
    case "thread/unsubscribe": send({ id, result: {} }); break;
  }
}
