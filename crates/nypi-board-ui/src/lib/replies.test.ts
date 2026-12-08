import { describe, expect, it } from "vitest";
import { failureOf } from "./replies";

describe("a failed reply", () => {
  it("reads the provider's own message out of its JSON", () => {
    const reply = '(the chat model failed: HTTP 402: { "error": { "code": 402, "message": "Your prepayment credits are depleted.", "status": "RESOURCE_EXHAUSTED" } })';
    expect(failureOf(reply)).toEqual({ what: "Chat 模型调用失败", why: "402: Your prepayment credits are depleted." });
  });
  it("keeps a plain reason as it is, and names a lookup", () => {
    expect(failureOf("(the lookup failed: connection reset)")).toEqual({ what: "查询失败", why: "connection reset" });
  });
  it("leaves an ordinary reply alone", () => {
    expect(failureOf("All done (the tests pass).")).toBeNull();
  });
});
