//! App-server v2 exchanges for role-dependent permissions, MCP, steering and cancellation.
use super::*;

/// Strict direction checks catch a response accidentally forwarded to the other peer.
fn to_server(frames: Vec<Frame>) -> Value {
    let [Frame::Server(value)] = frames.as_slice() else { panic!("expected one server frame: {frames:?}") };
    value.clone()
}

fn to_client(frames: Vec<Frame>) -> Value {
    let [Frame::Client(value)] = frames.as_slice() else { panic!("expected one client frame: {frames:?}") };
    value.clone()
}

#[test]
fn codex_sessions_select_model_and_effort_and_bind_live_input_to_one_turn() {
    for mode in [CodexMode::Principal, CodexMode::Inspect, CodexMode::Skip] {
        let mut bridge = Bridge::new(mode);
        let ask = |id, method: &str, params: Value| json!({"id":id,"method":method,"params":params});
        let read = to_server(bridge.client(ask(1, "session/new", json!({"cwd":"/tmp","mcpServers":[]}))));
        let open = to_server(bridge.server(json!({"id":read["id"],"result":{"config":{}}})));
        let policy = &open["params"];
        assert_eq!(policy["sandbox"], if mode == CodexMode::Skip { "danger-full-access" } else { "read-only" });
        assert_eq!(policy["approvalPolicy"], if mode == CodexMode::Skip { "never" } else { "untrusted" });
        assert_eq!(policy.get("environments"), (mode == CodexMode::Principal).then_some(&json!([])));
        to_client(bridge.server(json!({"id":open["id"],"result":{"thread":{"id":"s"},"model":"default","approvalPolicy":policy["approvalPolicy"],"approvalsReviewer":"user","sandbox":{"type":if mode==CodexMode::Skip {"dangerFullAccess"} else {"readOnly"}}}})));
        to_client(bridge.client(ask(2, "session/set_model", json!({"sessionId":"s","modelId":"model"}))));
        to_client(bridge.client(ask(
            3,
            "session/set_config_option",
            json!({"sessionId":"s","configId":"effort","value":"xhigh"}),
        )));
        let input = json!({"sessionId":"s","prompt":[{"type":"text","text":"task"}]});
        let turn = to_server(bridge.client(ask(4, "session/prompt", input.clone())));
        assert_eq!(turn["method"], "turn/start");
        assert_eq!((&turn["params"]["model"], &turn["params"]["effort"]), (&json!("model"), &json!("xhigh")));
        to_client(bridge.server(json!({"id":turn["id"],"result":{"turn":{"id":"t"}}})));
        let frame = to_server(bridge.client(ask(5, "_nypi/steer", input)));
        assert_eq!(frame["method"], "turn/steer");
        assert_eq!(frame["params"]["expectedTurnId"], "t");
        let call = to_client(bridge.server(json!({"method":"item/started","params":{"threadId":"s","turnId":"t",
            "item":{"type":"mcpToolCall","id":"item","server":"nypi_nonce","tool":"goals","arguments":{}}}})));
        assert_eq!(call["params"]["update"]["name"], "mcp__nypi_nonce__goals");
        let question = to_client(bridge.server(ask(
            22,
            "item/commandExecution/requestApproval",
            json!({"threadId":"s","turnId":"t","itemId":"cmd","command":"pwd","cwd":"/tmp"}),
        )));
        let reply = to_server(
            bridge.client(json!({"id":question["id"],"result":{"outcome":{"outcome":"selected","optionId":"allow"}}})),
        );
        assert_eq!(reply["result"]["decision"], if mode == CodexMode::Principal { "decline" } else { "accept" });
        let interrupt = to_server(bridge.client(json!({"method":"session/cancel","params":{"sessionId":"s"}})));
        assert_eq!(interrupt["method"], "turn/interrupt");
        assert_eq!(interrupt["params"]["turnId"], "t");
        let done = to_client(bridge.server(
            json!({"method":"turn/completed","params":{"threadId":"s","turn":{"id":"t","status":"interrupted"}}}),
        ));
        assert_eq!(done["result"]["stopReason"], "cancelled");
    }
}
