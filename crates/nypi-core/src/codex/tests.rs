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
        let open = to_server(bridge.server(json!({"id":read["id"],"result":{"config":{"mcp_servers":{"docs":{}}}}})));
        let policy = &open["params"];
        assert_eq!(policy["sandbox"], if mode == CodexMode::Skip { "danger-full-access" } else { "read-only" });
        assert_eq!(policy["approvalPolicy"], if mode == CodexMode::Skip { "never" } else { "untrusted" });
        assert!(policy.get("environments").is_none());
        assert_eq!(policy["config"]["mcp_servers"].get("docs").is_none(), mode == CodexMode::Principal);
        to_client(bridge.server(json!({"id":open["id"],"result":{"thread":{"id":"s"},"model":"default","approvalPolicy":policy["approvalPolicy"],"approvalsReviewer":"user","sandbox":{"type":if mode==CodexMode::Skip {"dangerFullAccess"} else {"readOnly"}}}})));
        to_client(bridge.client(ask(2, "session/set_model", json!({"sessionId":"s","modelId":"model"}))));
        to_client(bridge.client(ask(
            3,
            "session/set_config_option",
            json!({"sessionId":"s","configId":"effort","value":"xhigh"}),
        )));
        let input = json!({"sessionId":"s","prompt":[{"type":"text","text":"task"},{"type":"image","mimeType":"image/png","data":"AA=="}]});
        let turn = to_server(bridge.client(ask(4, "session/prompt", input.clone())));
        assert_eq!(turn["method"], "turn/start");
        assert_eq!(turn["params"]["input"][1], json!({"type":"image","url":"data:image/png;base64,AA=="}));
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
        assert_eq!(reply["result"]["decision"], "accept");
        // A failed process still ran. Preserve its exit status alongside its ordinary output.
        let failed = to_client(bridge.server(json!({"method":"item/completed","params":{"threadId":"s","turnId":"t",
            "item":{"type":"commandExecution","id":"cmd","command":"pwd","status":"failed","aggregatedOutput":"error","exitCode":1}}})));
        let update = &failed["params"]["update"];
        assert_eq!(update["status"], "failed");
        assert_eq!(update["rawOutput"], json!({"output":"error","exitCode":1}));
        let interrupt = to_server(bridge.client(json!({"method":"session/cancel","params":{"sessionId":"s"}})));
        assert_eq!(interrupt["method"], "turn/interrupt");
        assert_eq!(interrupt["params"]["turnId"], "t");
        let done = to_client(bridge.server(
            json!({"method":"turn/completed","params":{"threadId":"s","turn":{"id":"t","status":"interrupted"}}}),
        ));
        assert_eq!(done["result"]["stopReason"], "cancelled");
    }
}

/// App-server service codes select fallback. Model prose and mid-stream failures cannot do so.
#[test]
fn account_refusals_use_structured_turn_errors() {
    for (info, stop) in [
        (json!("usageLimitExceeded"), "quota_exceeded"),
        (json!("sessionBudgetExceeded"), "quota_exceeded"),
        (json!({"httpConnectionFailed":{"httpStatusCode":429}}), "rate_limited"),
        (json!("unauthorized"), "authentication_required"),
    ] {
        let frame = wire::failure(json!(7), &json!({"message":"request failed","codexErrorInfo":info}));
        assert_eq!(to_client(vec![frame])["result"]["stopReason"], stop);
    }
    for info in [json!("other"), json!({"responseStreamDisconnected":{"httpStatusCode":429}})] {
        let frame = wire::failure(json!(7), &json!({"message":"usageLimitExceeded","codexErrorInfo":info}));
        let response = to_client(vec![frame]);
        assert!(response["result"].is_null());
        assert_eq!(response["error"]["data"]["nypiDispatch"] == "outcomeUnknown", info.is_object());
    }
}

/// Discovering limits must neither conflate model-specific windows with the account nor interpret
/// a full window as a refusal. Only the server's conclusive reason can answer the latter.
#[test]
fn the_account_probe_keeps_only_the_general_codex_window_and_reported_refusal() {
    use nypi_node::proto::HarnessUnavailable::{Quota, RateLimited};
    let window = json!({"limitId":"codex","primary":{"usedPercent":100},"secondary":{"usedPercent":0}});
    let selected = wire::account_limits(&json!({"rateLimits":window}));
    assert!(selected.signed_in);
    assert_eq!(
        (selected.primary_used_percent, selected.secondary_used_percent, selected.unavailable),
        (Some(100), Some(0), None)
    );
    for (kind, why) in [("rate_limit_reached", RateLimited), ("workspace_member_credits_depleted", Quota)] {
        let mut general = window.clone();
        general["rateLimitReachedType"] = json!(kind);
        let answer = json!({"rateLimitsByLimitId":{"codex":general,"other":window}, "rateLimits":{"limitId":"other"}});
        assert_eq!(wire::account_limits(&answer).unavailable, Some(why));
    }
    let other = json!({"primary":{"usedPercent":100},"rateLimitReachedType":"rate_limit_reached"});
    let partial = wire::account_limits(&json!({"rateLimitsByLimitId":{"other":other},"rateLimits":other}));
    assert_eq!((partial.primary_used_percent, partial.unavailable), (None, None));
}

/// Local app-server queries retain only an account discriminator. Authentication and limits reads never start a turn.
#[test]
fn the_account_probe_requests_read_only_facts_and_discards_identity() {
    let mut bridge = Bridge::new(CodexMode::Inspect);
    for (reply, state) in [
        (
            json!({"result":{"account":{"type":"chatgpt","email":"probe@example.com","planType":"plus"}}}),
            json!("Subscription"),
        ),
        (json!({"result":{"account":{"type":"apiKey"}}}), json!("Other")),
        (json!({"result":{"account":null,"requiresOpenaiAuth":true}}), json!("SignedOut")),
        (json!({"error":{"code":401}}), json!("SignedOut")),
        (json!({"result":{"account":null,"requiresOpenaiAuth":false}}), Value::Null),
        (json!({"error":{"code":-32601}}), Value::Null),
    ] {
        let request = to_server(bridge.client(json!({"id":7,"method":PROBE_ACCOUNT,"params":{}})));
        assert_eq!(request["method"], "account/read");
        assert_eq!(request["params"], json!({"refreshToken":false}));
        let mut reply = reply;
        reply["id"] = request["id"].clone();
        let safe = to_client(bridge.server(reply));
        assert_eq!(safe["result"], state);
        assert!(!safe.to_string().contains("probe@example.com"));
    }
    let limits = to_server(bridge.client(json!({"id":8,"method":PROBE_LIMITS,"params":{}})));
    assert_eq!(limits["method"], "account/rateLimits/read");
    assert!(limits["params"].is_null());
}

/// The initial model list can report an account failure before either plane can open a thread.
#[test]
fn a_startup_refusal_keeps_its_rpc_code_across_the_adapter() {
    let mut bridge = Bridge::new(CodexMode::Principal);
    let init = to_server(bridge.client(json!({"id":4,"method":"initialize","params":{}})));
    let id = init["id"].clone();
    let reply = to_client(bridge.server(json!({"id":id,"error":{
        "code":-32603,"message":"authentication required","data":{"codexErrorInfo":"unauthorized"}
    }})));
    assert_eq!(reply["error"]["code"], -32000);
}
