import { afterEach, describe, expect, it, vi } from "vitest";
import type { TraceList, TraceSummary } from "@/api/types";
import { takeLive } from "@/api/live";
import { useBoard } from "@/store";
import { CHANGES_KEPT, admits, applyToList, applyTraces, changesSince, emptyIndex, hoursBack, loadTraces, type ListFilter } from "./traceIndex";

function trace(id: string, over: Partial<TraceSummary> = {}): TraceSummary {
  return {
    id,
    title: { kind: "said", text: id },
    origin: "user",
    status: "ok",
    startedAt: "2026-11-30T10:00:00Z",
    endedAt: "2026-11-30T10:00:05Z",
    durationMs: 5000,
    planes: ["chat"],
    totalCost: 0,
    inputTokens: 0,
    cacheReadTokens: 0,
    cacheWriteTokens: 0,
    outputTokens: 0,
    cacheHitPct: null,
    hasError: false,
    hasRetry: false,
    uncheckedChange: false,
    slow: false,
    rounds: 1,
    spanCount: 1,
    rootTurnId: null,
    turnIds: [],
    tasksCount: 0,
    activationsCount: 0,
    ...over,
  };
}

const NOW = Date.parse("2026-11-30T12:00:00Z");
const ALL: ListFilter = { anomaly: "", origin: "", q: "", hours: 168 };

describe("the trace index (decision D122)", () => {
  it("puts a changed trace in by its id and its turns, and keeps what did not change", () => {
    const index = emptyIndex();
    const one = trace("tr-1", { turnIds: ["c-1"], status: "running" });
    const two = trace("tr-2", { turnIds: ["c-2", "c-2l"] });
    expect(loadTraces(index, [one, two])).toBe(true);
    expect(index.byTurn.get("c-2l")).toBe(two);
    const rev = index.rev;

    // The same summary again changes nothing, not even the count.
    expect(applyTraces(index, [{ ...two }])).toBe(false);
    expect(index.rev).toBe(rev);
    expect(index.byTurn.get("c-2")).toBe(two);

    // The running one settled: only it is another object.
    const settled = trace("tr-1", { turnIds: ["c-1"], status: "ok" });
    expect(applyTraces(index, [settled])).toBe(true);
    expect(index.byTurn.get("c-1")).toBe(settled);
    expect(index.byTurn.get("c-2")).toBe(two);
    expect(changesSince(index, rev)).toEqual(["tr-1"]);

    // A turn in flight's own trace gives way to its record.
    const live = trace("live-c3", { status: "running" });
    applyTraces(index, [live]);
    applyTraces(index, [trace("tr-3", { turnIds: ["c-3"] })], ["live-c3"]);
    expect(index.byId.has("live-c3")).toBe(false);
    expect(index.byTurn.get("c-3")?.id).toBe("tr-3");
  });

  it("tells a list read before when changes were forgotten or the whole list was read", () => {
    const index = emptyIndex();
    applyTraces(index, [trace("a")]);
    const since = index.rev;
    for (let i = 0; i < CHANGES_KEPT + 5; i++) applyTraces(index, [trace(`t-${i}`)]);
    expect(changesSince(index, since)).toBeNull();
    const later = index.rev;
    loadTraces(index, [trace("fresh")]);
    expect(changesSince(index, later)).toBeNull();
    expect(changesSince(index, index.rev)).toEqual([]);
  });

  it("reads back to the oldest turn shown", () => {
    expect(hoursBack(null, NOW)).toBe(24);
    expect(hoursBack("2026-11-30T09:30:00Z", NOW)).toBe(4);
    expect(hoursBack("2025-01-01T00:00:00Z", NOW)).toBe(720);
  });
});

describe("the Traces page's list follows the stream (decision D122)", () => {
  const listed = (traces: TraceSummary[], total = traces.length): TraceList => ({ traces, total });

  it("takes a shown trace's new summary in place and puts a new one in by time", () => {
    const index = emptyIndex();
    const older = trace("tr-1", { startedAt: "2026-11-30T09:00:00Z" });
    const list = listed([older]);
    const since = index.rev;
    const newer = trace("tr-2", { startedAt: "2026-11-30T11:00:00Z" });
    const settled: TraceSummary = { ...older, status: "error", hasError: true };
    applyTraces(index, [newer, settled]);
    const { list: next, refetch } = applyToList(list, index, since, ALL, NOW);
    expect(refetch).toBe(false);
    expect(next.traces.map((t) => t.id)).toEqual(["tr-2", "tr-1"]);
    expect(next.traces[1]).toBe(settled);
    expect(next.total).toBe(2);
    // Nothing new: the very same list.
    expect(applyToList(next, index, index.rev, ALL, NOW).list).toBe(next);
  });

  it("lets a trace go that no longer answers the filter, and reads again for words it cannot match", () => {
    const index = emptyIndex();
    const running = trace("tr-1", { status: "running" });
    const onlyRunning: ListFilter = { ...ALL, anomaly: "running" };
    const since = index.rev;
    applyTraces(index, [{ ...running, status: "ok" }]);
    const { list } = applyToList(listed([running]), index, since, onlyRunning, NOW);
    expect(list.traces).toEqual([]);
    expect(list.total).toBe(0);

    const searched: ListFilter = { ...ALL, q: "deploy" };
    const before = index.rev;
    applyTraces(index, [trace("tr-9")]);
    expect(applyToList(listed([]), index, before, searched, NOW).refetch).toBe(true);
    expect(admits(trace("tr-9", { origin: "schedule" }), { ...ALL, origin: "autonomous" }, NOW)).toBe(true);
    expect(admits(trace("tr-9"), { ...ALL, origin: "autonomous" }, NOW)).toBe(false);
  });
});

describe("the live stream's changed traces reach the store, with no list read again", () => {
  afterEach(() => vi.unstubAllGlobals());

  it("changes the one trace by its turn, keeping every other object, without fetching", () => {
    const fetch = vi.fn(() => Promise.reject(new Error("no read expected")));
    vi.stubGlobal("fetch", fetch);
    const board = useBoard.getState();
    const first = trace("tr-a", { turnIds: ["c-a"], status: "running" });
    const second = trace("tr-b", { turnIds: ["c-b"] });
    board.loadTraces([first, second]);
    const rev = useBoard.getState().traceRev;
    const byTurn = useBoard.getState().traceIndex.byTurn;

    const settled = trace("tr-a", { turnIds: ["c-a"], status: "ok", totalCost: 0.02 });
    takeLive({ event: "traces", traces: [settled], removed: [], resync: false });
    const state = useBoard.getState();
    expect(state.traceRev).toBe(rev + 1);
    expect(state.traceIndex.byTurn).toBe(byTurn);
    expect(byTurn.get("c-a")).toBe(settled);
    expect(byTurn.get("c-b")).toBe(second);

    // The stream missed some: the views are asked to read again, nothing more.
    const sync = state.traceSync;
    takeLive({ event: "traces", traces: [], removed: [], resync: true });
    expect(useBoard.getState().traceSync).toBe(sync + 1);
    expect(useBoard.getState().traceRev).toBe(rev + 1);
    expect(fetch).not.toHaveBeenCalled();
  });
});
