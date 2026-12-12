// The board's golden contract fixture (crates/nypi-board-proto/contract/golden.json, decision D123)
// run through the page's own code: the live stream into the store, the trace index, the inbox's
// keys, the flights, and the words for steps and attachments. `cargo test -p nypi-board-proto`
// holds the fixture to the Rust types; `tsc` holds its mirror (./golden.ts) to ./generated.ts.
import { readFileSync } from "node:fs";
import { afterAll, beforeAll, describe, expect, it, vi } from "vitest";
import { useBoard } from "@/store";
import { chipIcon, chipLabel } from "@/lib/attachments";
import { workerRuns } from "@/lib/derive";
import { stepRefs } from "@/lib/refs";
import { applyTraces, emptyIndex, loadTraces } from "@/lib/traceIndex";
import { stepWords } from "@/lib/words";
import { golden } from "./golden";
import { EVENTS, takeLive } from "./live";
import type { Action, InboxItem, LiveEvent, Now, Step, StoryStep, TraceSummary, TurnAttachment } from "./types";

const fixture: unknown = JSON.parse(readFileSync(new URL("../../../nypi-board-proto/contract/golden.json", import.meta.url), "utf8"));

// Assignments, not casts: each list must be what the page's code takes.
const events: LiveEvent[] = golden.LiveEvent;
const nows: Now[] = golden.Now;
const inbox: InboxItem[] = golden.InboxItem;
const actions: Action[] = golden.Action;
const steps: Step[] = golden.Step;
const story: StoryStep[] = golden.StoryStep;
const traces: TraceSummary[] = golden.TraceSummary;
const attachments: TurnAttachment[] = golden.TurnAttachment;

/** True only when `EVENTS` names every event a `LiveEvent` can be. */
type Unheard = Exclude<LiveEvent["event"], (typeof EVENTS)[number]>;
const everyEventHeard: [Unheard] extends [never] ? true : false = true;

function one<E extends LiveEvent["event"]>(name: E): Extract<LiveEvent, { event: E }>[] {
  return events.filter((e): e is Extract<LiveEvent, { event: E }> => e.event === name);
}

describe("the golden contract fixture (decision D123)", () => {
  beforeAll(() => {
    // The store keeps a finished reply for a while on a timer of the window's.
    vi.stubGlobal("window", globalThis);
  });
  afterAll(() => {
    vi.unstubAllGlobals();
  });

  it("is what the generated TypeScript mirror says", () => {
    expect(fixture).toEqual(golden);
  });

  it("names every live event the page listens for, and no other", () => {
    expect(everyEventHeard).toBe(true);
    expect(new Set(events.map((e) => e.event))).toEqual(new Set(EVENTS));
  });

  it("goes through the store as the live stream brings it", () => {
    const [now] = one("now");
    takeLive(now);
    expect(useBoard.getState().now).toEqual(now.now);

    const [chat] = one("chat");
    takeLive(chat);
    expect(useBoard.getState().chat?.turns.map((t) => t.turnId)).toEqual(chat.chat.turns.map((t) => t.turnId));
    // Turns that changed since come one by one and are put in by id.
    const [turns] = one("chatTurns");
    takeLive(turns);
    const ids = new Set(chat.chat.turns.map((t) => t.turnId));
    for (const t of turns.turns) ids.add(t.turnId);
    expect(useBoard.getState().chat?.turns.map((t) => t.turnId)).toEqual([...ids]);
    for (const t of turns.turns) expect(useBoard.getState().chat?.turns.find((held) => held.turnId === t.turnId)).toBe(t);

    // A flight: whole, then a piece, a tool call, and its end.
    const planes = one("plane");
    const [plane] = planes;
    expect(plane.live).toMatchObject({ plane: "chat", originKind: "userSay", brief: false });
    expect(plane.live.turnId).toBeTruthy();
    takeLive(plane);
    expect(useBoard.getState().chatLive?.id).toBe(plane.live.id);
    const [delta] = one("planeDelta");
    takeLive(delta);
    expect(useBoard.getState().chatLive?.text).toBe(plane.live.text + delta.text);
    const [tool] = one("planeTool");
    takeLive(tool);
    expect(useBoard.getState().chatLive?.tools).toEqual([tool.tool]);
    const [end] = one("planeEnd");
    takeLive(end);
    expect(useBoard.getState().chatLive).toBeNull();
    // Its turn has no record yet: the reply stays as it stood, and goes when the record comes.
    expect(useBoard.getState().chatSettling.map((l) => l.text)).toEqual([plane.live.text + delta.text]);
    takeLive({ event: "chatTurns", removed: [], turns: [{ ...turns.turns[0], turnId: plane.live.turnId! }] });
    expect(useBoard.getState().chatSettling).toEqual([]);

    // Every kind of flight the fixture holds names what it answers by kind, never by its words.
    const kinds = new Set(planes.map((p) => p.live.originKind));
    for (const kind of ["userSay", "chatLookup", "principalStimulus", "activation", "task"] as const) expect(kinds.has(kind)).toBe(true);
    // A worker's flight goes in under its run, with its task.
    const worker = planes.find((p) => p.live.plane === "worker")!;
    takeLive(worker);
    expect(useBoard.getState().workers[worker.live.id]?.taskId).toBe(worker.live.taskId);
    // The Principal's, by its activation; a brief of the same flight leaves it as it is.
    const principal = planes.find((p) => p.live.plane === "principal" && !p.live.brief)!;
    takeLive(principal);
    const held = useBoard.getState().principalLive;
    expect(held?.activationId).toBe(principal.live.activationId);
    const named = planes.find((p) => p.live.brief)!;
    takeLive({ event: "plane", live: { ...named.live, id: principal.live.id } });
    expect(useBoard.getState().principalLive).toBe(held);

    // Changed traces go into the index by id and by turn; a resync asks for the list again.
    const [changed, resync] = one("traces");
    const sync = useBoard.getState().traceSync;
    takeLive(changed);
    const index = useBoard.getState().traceIndex;
    for (const trace of changed.traces) {
      expect(index.byId.get(trace.id)).toEqual(trace);
      for (const turn of trace.turnIds) expect(index.byTurn.get(turn)?.id).toBe(trace.id);
    }
    takeLive(resync);
    expect(useBoard.getState().traceSync).toBe(sync + 1);

    // The events only a page of its own takes leave the store as it was.
    const before = useBoard.getState();
    for (const e of [...one("task"), ...one("activation")]) takeLive(e);
    expect(useBoard.getState()).toBe(before);
  });

  it("gives every inbox item the key the board acknowledges it by", () => {
    for (const now of nows) {
      const keys = now.inbox.map((item) => item.key);
      expect(new Set(keys).size).toBe(keys.length);
      for (const item of now.inbox) expect(item.key.startsWith(`${item.kind}:`)).toBe(true);
    }
    expect(nows[0].inbox.map((item) => item.key)).toEqual(inbox.map((item) => item.key));
    const acknowledged = actions.flatMap((a) => (a.action === "acknowledge" ? [a.key] : []));
    expect(acknowledged.length).toBeGreaterThan(0);
    for (const key of acknowledged) expect(inbox.some((item) => item.key === key)).toBe(true);
  });

  it("is read by the page's helpers without a gap", () => {
    for (const step of steps) expect(stepWords(step)).toMatch(/\S/);
    for (const attachment of attachments) {
      expect(chipIcon(attachment)).toMatch(/\S/);
      expect(chipLabel(attachment)).toMatch(/\S/);
    }
    expect(stepRefs(story)).toHaveLength(story.length);
    expect(workerRuns(nows[0], {}).map((run) => run.process.id)).toEqual(
      nows[0].processes.filter((p) => p.task && p.step.kind !== "idle").map((p) => p.id),
    );
    const index = emptyIndex();
    expect(loadTraces(index, traces)).toBe(true);
    expect(applyTraces(index, [], ["tr-2"])).toBe(true);
    expect([...index.byId.keys()]).toEqual(traces.filter((t) => t.id !== "tr-2").map((t) => t.id));
  });
});
