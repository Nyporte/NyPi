#!/usr/bin/env python3
"""Offline app-server for the CLI check. Only the test's loopback Fabric endpoint is contacted."""
import json
import sys
import urllib.request

def send(message):
    print(json.dumps(message), flush=True)

def event(method, **params):
    send({"method": method, "params": {"threadId": "thread", **params}})

def complete():
    event("turn/completed", turn={"id": "turn", "status": "completed"})

assert sys.argv[1] == "app-server"
for line in sys.stdin:
    msg = json.loads(line)
    method, params, request = msg.get("method"), msg.get("params", {}), msg.get("id")
    def reply(result):
        send({"id": request, "result": result})
    if method == "initialize":
        reply({"serverInfo": {"name": "test"}})
    elif method == "model/list":
        reply({"data": [{"model":"test-model","displayName":"Offline model"}], "nextCursor":None})
    elif method == "config/read":
        reply({"config": {"mcp_servers": {"other": {"enabled": True}}}})
    elif method == "thread/start":
        servers = params["config"]["mcp_servers"]
        assert servers["other"] == {"enabled": False}
        server = servers["nypi_check"]
        # Listing tools demonstrates that the session URL and its bearer survived translation.
        assert server["url"].startswith("http://127.0.0.1:")
        body = json.dumps({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}).encode()
        with urllib.request.urlopen(urllib.request.Request(server["url"],body,server["http_headers"]),timeout=3) as resp:
            assert json.load(resp)["result"]["tools"][0]["name"] == "nypi_devices"
        reply({"thread":{"id":"thread"},"model":"test-model","approvalPolicy":"untrusted",
               "approvalsReviewer":"user","sandbox":{"type":"readOnly"}})
    elif method == "turn/start":
        reply({"turn":{"id":"turn"}})
        if "single word" in params["input"][0]["text"]:
            event("item/agentMessage/delta",turnId="turn",itemId="text",delta="ready")
            complete()
        else:
            # No file operation is performed by the fixture, whatever the client answers.
            item = {"id":"edit","type":"fileChange","changes":[{"path":"nypi-acp-check.txt"}]}
            event("item/started",turnId="turn",item=item)
            send({"method":"item/fileChange/requestApproval","id":"approval","params":{
                "threadId":"thread","turnId":"turn","itemId":"edit"}})
    elif method is None and request == "approval":
        assert msg["result"]["decision"] == "decline"
        complete()
