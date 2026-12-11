// The top bar speaks only when there is something to see: what `pulseOf` shows and hides.
import { describe, expect, it } from "vitest";
import type { ActivationCard, Now, PlaneLive, Process } from "@/api/types";
import { pulseOf } from "./pulse";

function card(id: string): ActivationCard {
  return { id, priority: "P1 Event", kind: "taskSettled", topic: { kind: "said", text: "t" } } as ActivationCard;
}

function process(id: string, kind: string, task = true): Process {
  return { id, task: task ? { id: "t", goal: "g" } : null, step: { kind, since: "" } } as unknown as Process;
}

function now(over: { active?: ActivationCard | null; suspended?: ActivationCard[]; queued?: ActivationCard[]; processes?: Process[]; inbox?: number } = {}): Now {
  return {
    processes: over.processes ?? [],
    inbox: Array.from({ length: over.inbox ?? 0 }, (_, i) => ({ key: `k${i}` })),
    planes: {
      chat: { on: true, model: "m", live: null },
      principal: { on: true, model: "m", active: over.active ?? null, suspended: over.suspended ?? [], queued: over.queued ?? [], decisionsToday: 0, costToday: 0, live: null },
    },
  } as unknown as Now;
}

describe("the top bar's pulse", () => {
  it("shows nothing while every plane is idle and nothing waits", () => {
    for (const snapshot of [null, now(), now({ processes: [process("w1", "idle"), process("w2", "thinking", false)] })]) {
      const p = pulseOf(snapshot, null);
      expect(p.principal.shown).toBe(false);
      expect(p.workers.shown).toBe(false);
      expect(p.needs).toBe(0);
      expect(p.running).toBe(false);
    }
  });

  it("shows the Principal while it works, from its activation or its flight", () => {
    const active = pulseOf(now({ active: card("a") }), null);
    expect(active.principal).toMatchObject({ shown: true, busy: true, step: "进行中", priority: "P1" });
    expect(active.running).toBe(true);
    const at = (step: PlaneLive["step"]) => pulseOf(now(), { plane: "principal", id: "p", step, brief: true } as PlaneLive).principal;
    expect(at({ kind: "thinking", since: "" })).toMatchObject({ shown: true, busy: true, step: "思考中" });
    // A flight's step is the fact a worker's is (decision D148): said by the same words, never parsed.
    expect(at({ kind: "tool", since: "", name: "start_task", summary: "" }).step).toBe("调用 start_task");
    expect(at({ kind: "retrying", since: "", attempt: 2, maxAttempts: 3, delayMs: 4000, error: "overloaded" }).step).toBe("重试 2/3");
    // One that ended is no flight.
    expect(at({ kind: "idle" })).toMatchObject({ shown: false, busy: false, step: "" });
  });

  it("shows the Principal holding suspended or queued work, without calling it running", () => {
    const held = pulseOf(now({ suspended: [card("s")], queued: [card("q1"), card("q2")] }), null);
    expect(held.principal).toMatchObject({ shown: true, busy: false, step: "", suspended: 1, queued: 2 });
    expect(held.running).toBe(false);
  });

  it("counts running and retrying Workers, and shows them only then", () => {
    const p = pulseOf(now({ processes: [process("w1", "thinking"), process("w2", "retrying"), process("w3", "idle")] }), null);
    expect(p.workers).toEqual({ shown: true, active: 2, retrying: 1 });
    expect(p.running).toBe(true);
  });

  it("counts what waits for the user", () => {
    expect(pulseOf(now({ inbox: 3 }), null).needs).toBe(3);
  });

  it("leaves out at once what the page knows is settled (decision D146)", () => {
    // A decision answered or an item dismissed here, before the board's next snapshot.
    expect(pulseOf(now({ inbox: 3 }), null, new Set(["k1"])).needs).toBe(2);
    expect(pulseOf(now({ inbox: 1 }), null, new Set(["k0"])).needs).toBe(0);
    // A key the inbox does not hold takes nothing off.
    expect(pulseOf(now({ inbox: 2 }), null, new Set(["gone"])).needs).toBe(2);
  });
});
