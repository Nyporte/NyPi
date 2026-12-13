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

fn listed() -> Value {
    let efforts = |levels: &[&str]| -> Vec<Value> { levels.iter().map(|e| json!({"reasoningEffort":e})).collect() };
    json!([
        {"model":"gpt-a","displayName":"A","defaultReasoningEffort":"medium","supportedReasoningEfforts":efforts(&["low","medium","high"])},
        {"model":"gpt-b","displayName":"B","defaultReasoningEffort":"low","supportedReasoningEfforts":efforts(&["low"])},
    ])
}

/// A bridge whose app-server listed `models`, with the thread `s` open on `model` at `effort`.
fn opened(models: Value, model: &str, effort: Value) -> (Bridge, Value) {
    let mut bridge = Bridge::new(CodexMode::Inspect);
    let init = to_server(bridge.client(json!({"id":1,"method":"initialize","params":{}})));
    let list = match bridge.server(json!({"id":init["id"],"result":{}})).as_slice() {
        [Frame::Server(_), Frame::Server(list)] => list.clone(),
        other => panic!("initialized and model/list: {other:?}"),
    };
    to_client(bridge.server(json!({"id":list["id"],"result":{"data":models}})));
    let read = to_server(bridge.client(json!({"id":2,"method":"session/new","params":{"cwd":"/tmp","mcpServers":[]}})));
    let start = to_server(bridge.server(json!({"id":read["id"],"result":{"config":{}}})));
    let offer = to_client(bridge.server(json!({"id":start["id"],"result":{"thread":{"id":"s"},"model":model,
        "reasoningEffort":effort,"approvalPolicy":"untrusted","approvalsReviewer":"user","sandbox":{"type":"readOnly"}}})));
    (bridge, offer["result"].clone())
}

fn ask(bridge: &mut Bridge, id: u64, method: &str, params: Value) -> Value {
    let mut params = params;
    params["sessionId"] = json!("s");
    to_client(bridge.client(json!({"id":id,"method":method,"params":params})))
}

fn prompted(bridge: &mut Bridge) -> Value {
    let input = json!({"sessionId":"s","prompt":[{"type":"text","text":"task"}]});
    to_server(bridge.client(json!({"id":9,"method":"session/prompt","params":input})))["params"].clone()
}

/// Only a listed model is selected; only an effort the model lists is set. What is refused
/// changes nothing.
#[test]
fn a_model_or_an_effort_codex_does_not_offer_is_refused() {
    let (mut bridge, _) = opened(listed(), "gpt-a", Value::Null);
    for (params, why) in [
        (json!({"modelId":"gpt-z"}), "unknown Codex model"),
        (json!({"modelId":" "}), "missing Codex model id"),
        (json!({}), "missing Codex model id"),
    ] {
        let refused = ask(&mut bridge, 3, "session/set_model", params);
        assert_eq!(refused["error"]["message"], why);
    }
    for (value, why) in [
        (json!("xhigh"), "unsupported Codex reasoning effort"),
        (json!(""), "missing Codex reasoning effort"),
        (Value::Null, "missing Codex reasoning effort"),
    ] {
        let refused = ask(&mut bridge, 4, "session/set_config_option", json!({"configId":"effort","value":value}));
        assert_eq!(refused["error"]["message"], why);
    }
    let turn = prompted(&mut bridge);
    assert_eq!((turn["model"].as_str(), turn.get("effort")), (Some("gpt-a"), None), "nothing refused was kept");

    let (mut bridge, _) = opened(listed(), "gpt-a", Value::Null);
    assert!(ask(&mut bridge, 3, "session/set_model", json!({"modelId":"gpt-b"}))["error"].is_null());
    let set = ask(&mut bridge, 4, "session/set_config_option", json!({"configId":"effort","value":"low"}));
    assert_eq!(set["result"]["configOptions"][0]["currentValue"], "low");
    let turn = prompted(&mut bridge);
    assert_eq!((&turn["model"], &turn["effort"]), (&json!("gpt-b"), &json!("low")));

    // With nothing listed there is nothing to check against; an empty model is never sent.
    let (mut bridge, _) = opened(json!([]), "", Value::Null);
    assert!(
        ask(&mut bridge, 3, "session/set_config_option", json!({"configId":"effort","value":"xhigh"}))["error"]
            .is_null()
    );
    let turn = prompted(&mut bridge);
    assert_eq!((turn.get("model"), &turn["effort"]), (None, &json!("xhigh")));
}

/// The effort the offer shows is the one `turn/start` sends: after a model switch it is none, so
/// `session::configure` sets the level asked for instead of taking a default for it (D219).
#[test]
fn the_offered_effort_is_the_effort_a_turn_sends() {
    let (mut bridge, offer) = opened(listed(), "gpt-a", Value::Null);
    assert!(offer["configOptions"][0]["currentValue"].is_null(), "Codex chooses: none is shown");
    assert!(prompted(&mut bridge).get("effort").is_none());

    let (mut bridge, offer) = opened(listed(), "gpt-a", json!("high"));
    assert_eq!(offer["configOptions"][0]["currentValue"], "high");
    let switched = ask(&mut bridge, 3, "session/set_model", json!({"modelId":"gpt-b"}));
    let option = &switched["result"]["configOptions"][0];
    assert!(option["currentValue"].is_null(), "{option}");
    assert_eq!(option["options"], json!([{"value":"low","name":"low"}]));
    assert!(prompted(&mut bridge).get("effort").is_none(), "the old model's effort is not sent");
}

/// Paging ends at a blank cursor, at a cursor asked for before, and after a bounded number of pages.
#[test]
fn the_model_list_cannot_page_forever() {
    let page = |bridge: &mut Bridge, id: &Value, cursor: Value| -> Vec<Frame> {
        bridge.server(json!({"id":id,"result":{"data":[{"model":"m"}],"nextCursor":cursor}}))
    };
    let start = |bridge: &mut Bridge| -> Value {
        let init = to_server(bridge.client(json!({"id":1,"method":"initialize","params":{}})));
        match bridge.server(json!({"id":init["id"],"result":{}})).as_slice() {
            [_, Frame::Server(list)] => list["id"].clone(),
            other => panic!("{other:?}"),
        }
    };
    for ends in [json!(""), Value::Null] {
        let mut bridge = Bridge::new(CodexMode::Inspect);
        let id = start(&mut bridge);
        assert_eq!(to_client(page(&mut bridge, &id, ends))["result"]["agentInfo"]["name"], "codex");
    }
    let mut bridge = Bridge::new(CodexMode::Inspect);
    let id = start(&mut bridge);
    let next = to_server(page(&mut bridge, &id, json!("c1")));
    let again = to_server(page(&mut bridge, &next["id"], json!("c2")));
    assert_eq!(again["params"]["cursor"], "c2");
    let done = to_client(page(&mut bridge, &again["id"], json!("c1")));
    assert_eq!(done["result"]["protocolVersion"], 1, "a cursor asked for before ends the list");

    let mut bridge = Bridge::new(CodexMode::Inspect);
    let mut id = start(&mut bridge);
    let mut pages = 1;
    loop {
        match page(&mut bridge, &id, json!(format!("c{pages}"))).as_slice() {
            [Frame::Server(next)] => id = next["id"].clone(),
            [Frame::Client(done)] => {
                assert_eq!(done["result"]["protocolVersion"], 1);
                break;
            }
            other => panic!("{other:?}"),
        }
        pages += 1;
    }
    assert_eq!(pages, MODEL_PAGES);
    assert_eq!(bridge.models.len(), MODEL_PAGES);
    // A second initialize lists afresh.
    let id = start(&mut bridge);
    to_client(page(&mut bridge, &id, Value::Null));
    assert_eq!(bridge.models.len(), 1);
}

fn started(bridge: &mut Bridge) {
    let turn = to_server(bridge.client(
        json!({"id":9,"method":"session/prompt","params":{"sessionId":"s","prompt":[{"type":"text","text":"task"}]}}),
    ));
    to_client(bridge.server(json!({"id":turn["id"],"result":{"turn":{"id":"t"}}})));
}

/// A completed turn that carries an error failed: its error is classified as any turn failure's.
#[test]
fn a_completed_turn_with_an_error_is_not_an_end_turn() {
    for (error, check) in [
        (json!({"message":"stream broke","codexErrorInfo":"other"}), "error"),
        (json!({"message":"limit","codexErrorInfo":"usageLimitExceeded"}), "quota_exceeded"),
        (Value::Null, "end_turn"),
    ] {
        let (mut bridge, _) = opened(listed(), "gpt-a", Value::Null);
        started(&mut bridge);
        let done = to_client(bridge.server(json!({"method":"turn/completed","params":{"threadId":"s",
            "turn":{"id":"t","status":"completed","error":error}}})));
        match check {
            "error" => {
                assert_eq!((done["result"].is_null(), &done["error"]["message"]), (true, &json!("stream broke")))
            }
            stop => assert_eq!(done["result"]["stopReason"], stop),
        }
    }
}

/// With no turn under way nothing belongs to one, an update without a turn id included; and a
/// `turn/started` without an id never takes away the turn that is under way.
#[test]
fn updates_belong_only_to_the_turn_under_way() {
    let delta = |turn: Value| json!({"method":"item/agentMessage/delta","params":{"threadId":"s","turnId":turn,"itemId":"i","delta":"hi"}});
    let (mut bridge, _) = opened(listed(), "gpt-a", Value::Null);
    // Prompted, its turn not yet known.
    to_server(bridge.client(
        json!({"id":9,"method":"session/prompt","params":{"sessionId":"s","prompt":[{"type":"text","text":"task"}]}}),
    ));
    assert!(bridge.server(delta(Value::Null)).is_empty());
    assert!(bridge.server(json!({"method":"thread/tokenUsage/updated","params":{"threadId":"s","tokenUsage":{"last":{"inputTokens":5}}}})).is_empty());
    assert!(bridge.threads["s"].usage.is_null());

    let (mut bridge, _) = opened(listed(), "gpt-a", Value::Null);
    started(&mut bridge);
    for turn in [Value::Null, json!(""), json!(7)] {
        assert!(
            bridge.server(json!({"method":"turn/started","params":{"threadId":"s","turn":{"id":turn}}})).is_empty()
        );
        assert_eq!(bridge.threads["s"].turn.as_deref(), Some("t"));
    }
    assert!(bridge.server(delta(Value::Null)).is_empty());
    assert_eq!(to_client(bridge.server(delta(json!("t"))))["params"]["update"]["content"]["text"], "hi");
}

/// A turn whose start was answered with an empty id did not start.
#[test]
fn a_turn_started_with_an_empty_id_fails_its_prompt() {
    let (mut bridge, _) = opened(listed(), "gpt-a", Value::Null);
    let turn = to_server(bridge.client(
        json!({"id":9,"method":"session/prompt","params":{"sessionId":"s","prompt":[{"type":"text","text":"task"}]}}),
    ));
    let failed = to_client(bridge.server(json!({"id":turn["id"],"result":{"turn":{"id":""}}})));
    assert_eq!(failed["id"], 9);
    assert!(failed["result"].is_null());
    assert!(bridge.threads["s"].turn.is_none() && bridge.threads["s"].prompt.is_none());
}

/// Every request still waiting is answered when app-server can answer no more; a prompt's outcome
/// is unknown, so neither plane sends it again.
#[test]
fn a_failed_app_server_answers_every_waiting_request() {
    let (mut bridge, _) = opened(listed(), "gpt-a", Value::Null);
    started(&mut bridge);
    to_server(bridge.client(json!({"id":11,"method":PROBE_ACCOUNT,"params":{}})));
    // A steer already handed to app-server: what became of it is as unknown as the prompt's.
    let steer = json!({"sessionId":"s","prompt":[{"type":"text","text":"more"}]});
    assert_eq!(
        to_server(bridge.client(json!({"id":12,"method":"_nypi/steer","params":steer})))["method"],
        "turn/steer"
    );
    let mut frames: Vec<Value> = bridge.fail("pipe broke").into_iter().map(|frame| to_client(vec![frame])).collect();
    frames.sort_by_key(|frame| frame["id"].as_u64());
    assert_eq!(frames.len(), 3, "{frames:?}");
    assert_eq!((&frames[0]["id"], &frames[0]["error"]["message"]), (&json!(9), &json!("pipe broke")));
    assert_eq!(frames[0]["error"]["data"]["nypiDispatch"], "outcomeUnknown");
    assert_eq!((&frames[1]["id"], frames[1]["error"]["data"].is_null()), (&json!(11), true));
    assert_eq!((&frames[2]["id"], &frames[2]["error"]["message"]), (&json!(12), &json!("pipe broke")));
    assert_eq!(frames[2]["error"]["data"]["nypiDispatch"], "outcomeUnknown");
    assert!(bridge.fail("again").is_empty(), "each is answered once");
}

/// The first reason a pump stops for is the one kept: a clean end on the other pipe afterwards
/// does not take a failure's place.
#[test]
fn the_first_stop_reason_is_kept() {
    let stop = Stop::default();
    stop.stop(Some("pipe broke".into()));
    stop.stop(None);
    stop.stop(Some("later".into()));
    assert!(stop.token.is_cancelled());
    assert_eq!(stop.why().as_deref(), Some("pipe broke"));
}

/// A model listed with no efforts takes none: every effort is refused. Blank efforts in a list are
/// not offered, and a list with nothing readable leaves the judging to app-server.
#[test]
fn a_model_listed_without_efforts_refuses_every_effort() {
    let models = json!([
        {"model":"plain","displayName":"Plain","supportedReasoningEfforts":[]},
        {"model":"blanks","displayName":"Blanks","supportedReasoningEfforts":[{"reasoningEffort":" "},{"reasoningEffort":"low"}]},
        {"model":"odd","displayName":"Odd","supportedReasoningEfforts":[{"effort":"low"}]},
        {"model":"bare","displayName":"Bare"},
    ]);
    let models = models.as_array().unwrap();
    assert_eq!(wire::efforts(models, "plain"), Some(vec![]));
    assert_eq!(wire::efforts(models, "blanks"), Some(vec!["low"]));
    assert_eq!((wire::efforts(models, "odd"), wire::efforts(models, "bare")), (None, None));
    assert_eq!(wire::efforts(models, "unlisted"), None);

    let (mut bridge, offer) = opened(json!(models), "plain", Value::Null);
    assert_eq!(offer["configOptions"][0]["options"], json!([]));
    for effort in ["low", "xhigh"] {
        let refused = ask(&mut bridge, 4, "session/set_config_option", json!({"configId":"effort","value":effort}));
        assert_eq!(refused["error"]["message"], "unsupported Codex reasoning effort");
    }
    assert!(prompted(&mut bridge).get("effort").is_none());
}

/// A blank model or effort app-server opens a thread with is none: never sent back on a turn.
#[test]
fn blank_initial_thread_settings_are_none() {
    let (mut bridge, offer) = opened(listed(), " ", json!("  "));
    assert_eq!(offer["models"]["currentModelId"], "");
    assert!(offer["configOptions"][0]["currentValue"].is_null(), "{offer}");
    let turn = prompted(&mut bridge);
    assert_eq!((turn.get("model"), turn.get("effort")), (None, None), "{turn}");
}

mod pump {
    //! The adapter's pump over pipes: app-server played by the test.
    use super::*;
    use std::pin::Pin;
    use std::task::{Context, Poll};
    use std::time::Duration;
    use tokio::io::{AsyncWriteExt, DuplexStream, ReadBuf};
    use tokio::sync::{mpsc, oneshot};

    type Reader = Box<dyn tokio::io::AsyncRead + Send + Unpin>;
    type Writer = Box<dyn tokio::io::AsyncWrite + Send + Unpin>;
    /// The ACP side's lines, what is written to it, and what stops the harness.
    type Parts = (Lines<BufReader<Reader>>, Writer, Box<dyn FnOnce() + Send>);
    /// What app-server's output says, piece by piece or failing.
    type Says = mpsc::UnboundedSender<std::io::Result<Vec<u8>>>;

    /// The ACP side of an adapted harness, and what stops it.
    fn parts(mut adapted: HarnessProcess) -> Parts {
        let reader = std::mem::replace(&mut adapted.reader, Box::new(tokio::io::empty()));
        let writer = std::mem::replace(&mut adapted.writer, Box::new(tokio::io::sink()));
        let kill = adapted.killer.take().expect("a killer");
        (Lines::new(BufReader::new(reader), nypi_node::link::MAX_LINE), writer, kill)
    }

    /// App-server's output said piece by piece, or failing, as the test decides.
    struct Scripted(mpsc::UnboundedReceiver<std::io::Result<Vec<u8>>>, Vec<u8>);

    impl tokio::io::AsyncRead for Scripted {
        fn poll_read(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<std::io::Result<()>> {
            if self.1.is_empty() {
                match self.0.poll_recv(cx) {
                    Poll::Pending => return Poll::Pending,
                    Poll::Ready(None) => return Poll::Ready(Ok(())),
                    Poll::Ready(Some(Err(error))) => return Poll::Ready(Err(error)),
                    Poll::Ready(Some(Ok(bytes))) => self.1 = bytes,
                }
            }
            let n = buf.remaining().min(self.1.len());
            buf.put_slice(&self.1[..n]);
            self.1.drain(..n);
            Poll::Ready(Ok(()))
        }
    }

    /// An adapter whose app-server says what is sent on the returned channel, and whose input is
    /// read from the returned lines.
    fn scripted() -> (HarnessProcess, Says, Lines<BufReader<DuplexStream>>) {
        let (says, said) = mpsc::unbounded_channel();
        let (input, heard) = tokio::io::duplex(1 << 16);
        let process = HarnessProcess {
            reader: Box::new(Scripted(said, Vec::new())),
            writer: Box::new(input),
            stderr: None,
            killer: None,
        };
        (adapt(process, CodexMode::Inspect), says, Lines::new(BufReader::new(heard), 1 << 20))
    }

    async fn say(writer: &mut Writer, message: Value) {
        writer.write_all(format!("{message}\n").as_bytes()).await.unwrap();
    }

    async fn next(lines: &mut Lines<BufReader<impl tokio::io::AsyncRead + Unpin>>) -> Option<Value> {
        let line = tokio::time::timeout(Duration::from_secs(20), lines.next_line()).await.expect("in time").unwrap()?;
        Some(serde_json::from_str(&line).unwrap())
    }

    fn line(message: Value) -> std::io::Result<Vec<u8>> {
        Ok(format!("{message}\n").into_bytes())
    }

    /// Banners and blank lines app-server prints are passed over; the handshake goes on.
    #[tokio::test]
    async fn lines_that_are_not_json_are_passed_over() {
        let (adapted, says, mut heard) = scripted();
        let (mut acp, mut writer, _kill) = parts(adapted);
        says.send(Ok(b"Codex app-server 0.99 starting\n\n   \nnot json {\n".to_vec())).unwrap();
        say(&mut writer, json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}})).await;
        let init = next(&mut heard).await.unwrap();
        assert_eq!(init["method"], "initialize");
        says.send(line(json!({"id":init["id"],"result":{}}))).unwrap();
        assert_eq!(next(&mut heard).await.unwrap()["method"], "initialized");
        let list = next(&mut heard).await.unwrap();
        says.send(Ok(b"\n".to_vec())).unwrap();
        says.send(line(json!({"id":list["id"],"result":{"data":[]}}))).unwrap();
        let answer = next(&mut acp).await.unwrap();
        assert_eq!((&answer["id"], &answer["result"]["agentInfo"]["name"]), (&json!(1), &json!("codex")));
    }

    /// A read that fails is said to what still waits, and then the ACP side ends; an end of the
    /// output is a clean end.
    #[tokio::test]
    async fn an_error_reading_app_server_is_said_to_what_waits() {
        let (adapted, says, mut heard) = scripted();
        let (mut acp, mut writer, _kill) = parts(adapted);
        say(&mut writer, json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}})).await;
        next(&mut heard).await.unwrap();
        says.send(Err(std::io::Error::other("pipe broke"))).unwrap();
        let failed = next(&mut acp).await.unwrap();
        assert_eq!(failed["id"], 1);
        let why = failed["error"]["message"].as_str().unwrap();
        assert!(why.contains("Codex app-server's output could not be read") && why.contains("pipe broke"), "{why}");
        assert_eq!(next(&mut acp).await, None, "then the ACP side ends");

        let (adapted, says, mut heard) = scripted();
        let (mut acp, mut writer, _kill) = parts(adapted);
        say(&mut writer, json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}})).await;
        next(&mut heard).await.unwrap();
        drop(says);
        assert_eq!(next(&mut acp).await, None, "a clean end says nothing of its own");
    }

    /// A line longer than a node takes from a harness ends the session, saying so, before the
    /// node would refuse anything the adapter took.
    #[tokio::test]
    async fn a_line_longer_than_a_harness_line_ends_the_session_saying_so() {
        let (adapted, says, mut heard) = scripted();
        let (mut acp, mut writer, _kill) = parts(adapted);
        say(&mut writer, json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}})).await;
        next(&mut heard).await.unwrap();
        let mut long = vec![b'x'; CODEX_LINE + 1];
        long.push(b'\n');
        says.send(Ok(long)).unwrap();
        let failed = next(&mut acp).await.unwrap();
        let why = failed["error"]["message"].as_str().unwrap();
        assert!(why.contains(&format!("a line longer than {CODEX_LINE} bytes")), "{why}");
        assert_eq!(next(&mut acp).await, None);
    }

    /// Input app-server no longer reads ends the session at once, saying why.
    #[tokio::test]
    async fn input_that_cannot_be_written_ends_the_session() {
        let (adapted, _says, heard) = scripted();
        drop(heard);
        let (mut acp, mut writer, _kill) = parts(adapted);
        say(&mut writer, json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}})).await;
        let failed = next(&mut acp).await.unwrap();
        assert!(failed["error"]["message"].as_str().unwrap().contains("input could not be written"), "{failed}");
        assert_eq!(next(&mut acp).await, None);
    }

    /// Stopping the harness stops the pump and every task it started: both of app-server's pipes
    /// and the ACP side end.
    #[tokio::test]
    async fn the_killer_stops_every_task() {
        let (codex, ours) = tokio::io::duplex(1 << 10);
        let (reader, writer) = tokio::io::split(ours);
        let killed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = killed.clone();
        let process = HarnessProcess {
            reader: Box::new(reader),
            writer: Box::new(writer),
            stderr: None,
            killer: Some(Box::new(move || flag.store(true, std::sync::atomic::Ordering::SeqCst))),
        };
        let (mut acp, _writer, kill) = parts(adapt(process, CodexMode::Inspect));
        tokio::task::yield_now().await;
        kill();
        assert!(killed.load(std::sync::atomic::Ordering::SeqCst), "the process is stopped");
        let mut codex = Lines::new(BufReader::new(codex), 1 << 10);
        assert_eq!(tokio::time::timeout(Duration::from_secs(5), codex.next_line()).await.unwrap().unwrap(), None);
        assert_eq!(next(&mut acp).await, None);
    }

    /// App-server played as it works: one writer for its output, and an input loop that waits on
    /// that writer for each answer, over a pipe of a few KiB. It streams `deltas` messages of
    /// `chunk` bytes once a turn starts, while it answers each steer, and ends the turn once it
    /// has answered `steers`.
    async fn app_server(codex: DuplexStream, deltas: usize, steers: usize, chunk: usize) {
        let (input, mut output) = tokio::io::split(codex);
        let (out, mut said) = mpsc::channel::<Value>(1);
        let writing = tokio::spawn(async move {
            while let Some(message) = said.recv().await {
                if output.write_all(format!("{message}\n").as_bytes()).await.is_err() {
                    return;
                }
            }
        });
        let mut lines = Lines::new(BufReader::new(input), 1 << 20);
        let (mut steered, mut all_steered) = (0, None::<oneshot::Sender<()>>);
        while let Ok(Some(line)) = lines.next_line().await {
            let message: Value = serde_json::from_str(&line).unwrap();
            let id = message["id"].clone();
            let answer = match message["method"].as_str() {
                Some("initialize") => json!({}),
                Some("model/list") => json!({"data":[{"model":"m","displayName":"M"}]}),
                Some("config/read") => json!({"config":{}}),
                Some("thread/start") => json!({"thread":{"id":"s"},"model":"m","approvalPolicy":"untrusted",
                    "approvalsReviewer":"user","sandbox":{"type":"readOnly"}}),
                Some("turn/start") => {
                    out.send(json!({"id":id,"result":{"turn":{"id":"t"}}})).await.unwrap();
                    let (done, steered_all) = oneshot::channel();
                    all_steered = Some(done);
                    let out = out.clone();
                    tokio::spawn(async move {
                        for _ in 0..deltas {
                            let delta = json!({"method":"item/agentMessage/delta","params":{"threadId":"s","turnId":"t",
                                "itemId":"i","delta":"x".repeat(chunk)}});
                            out.send(delta).await.unwrap();
                        }
                        steered_all.await.unwrap();
                        out.send(json!({"method":"turn/completed","params":{"threadId":"s","turn":{"id":"t","status":"completed"}}}))
                            .await
                            .unwrap();
                    });
                    continue;
                }
                Some("turn/steer") => {
                    assert_eq!(message["params"]["input"][0]["text"].as_str().unwrap().len(), chunk);
                    steered += 1;
                    json!({"turnId":"t"})
                }
                _ => continue,
            };
            out.send(json!({"id":id,"result":answer})).await.unwrap();
            if steered == steers
                && let Some(done) = all_steered.take()
            {
                let _ = done.send(());
            }
        }
        drop(out);
        let _ = writing.await;
    }

    /// Large output and large input at once, each over a pipe of a few KiB: neither waits on the
    /// other, so the turn ends with every delta and every steer answered.
    #[tokio::test]
    async fn large_traffic_both_ways_at_once_never_deadlocks() {
        const CHUNK: usize = 8 << 10;
        const COUNT: usize = 32; // 256 KiB each way
        let (codex, ours) = tokio::io::duplex(4 << 10);
        let (reader, writer) = tokio::io::split(ours);
        let process = HarnessProcess { reader: Box::new(reader), writer: Box::new(writer), stderr: None, killer: None };
        let server = tokio::spawn(app_server(codex, COUNT, COUNT, CHUNK));
        let (mut acp, mut writer, _kill) = parts(adapt(process, CodexMode::Inspect));
        let exchange = async {
            say(&mut writer, json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}})).await;
            assert_eq!(next(&mut acp).await.unwrap()["id"], 1);
            say(
                &mut writer,
                json!({"jsonrpc":"2.0","id":2,"method":"session/new","params":{"cwd":"/tmp","mcpServers":[]}}),
            )
            .await;
            assert_eq!(next(&mut acp).await.unwrap()["result"]["sessionId"], "s");
            say(&mut writer, json!({"jsonrpc":"2.0","id":3,"method":"session/prompt","params":{"sessionId":"s","prompt":[{"type":"text","text":"go"}]}})).await;
            let started = next(&mut acp).await.unwrap();
            assert_eq!(started["params"]["update"]["sessionUpdate"], "_nypi_turn_started");
            // Steer while the deltas stream in, reading all the while.
            let steering = tokio::spawn(async move {
                for n in 0..COUNT {
                    let prompt = json!([{"type":"text","text":"y".repeat(CHUNK)}]);
                    say(&mut writer, json!({"jsonrpc":"2.0","id":100 + n,"method":"_nypi/steer","params":{"sessionId":"s","prompt":prompt}})).await;
                }
                writer
            });
            let (mut streamed, mut answered) = (0, 0);
            loop {
                let message = next(&mut acp).await.expect("open");
                match message["id"].as_u64() {
                    Some(3) => {
                        assert_eq!(message["result"]["stopReason"], "end_turn");
                        break;
                    }
                    Some(id) if id >= 100 => answered += 1,
                    _ => streamed += message["params"]["update"]["content"]["text"].as_str().unwrap().len(),
                }
            }
            (streamed, answered, steering.await.unwrap())
        };
        let (streamed, answered, _writer) =
            tokio::time::timeout(Duration::from_secs(30), exchange).await.expect("no deadlock");
        assert_eq!((streamed, answered), (COUNT * CHUNK, COUNT));
        server.abort();
    }
}
