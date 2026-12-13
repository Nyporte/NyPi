// The store as the live stream drives it: brief and whole flights, the conversation's turns put in
// by id, replies settled by the turn they write, pieces that skip one, and snapshots that keep
// what did not change.
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { TAIL_CHARS, type ChatTurn, type ChatView, type InboxItem, type Now, type PlaneLive, type Process, type Step, type TaskDetail, type ToolLive } from "@/api/types";
import { recoverFlight } from "@/api/live";
import { upsertTurns, useBoard } from "./index";
import { initialDrawer } from "./drawer";
import { FlightTimes } from "./flightTimes";

const WRITING: Step = { kind: "writing", since: "2026-11-30T10:00:00Z" };
const THINKING: Step = { kind: "thinking", since: "2026-11-30T10:00:00Z" };

function flight(over: Partial<PlaneLive>): PlaneLive {
  return { plane: "chat", id: "f", step: WRITING, tail: "", model: "m", startedAt: "2026-11-30T10:00:00Z", thinking: "", thinkingNow: false, text: "", tools: [], seq: 0, originKind: "userSay", brief: false, ...over };
}

/** A flight as `now` names it (the board's `in_brief`): who and at what step, with no words,
 * tools, or sequence. */
function brief(id: string): PlaneLive {
  return flight({ id, step: THINKING, brief: true });
}

function turn(turnId: string, at: string, over: Partial<ChatTurn> = {}): ChatTurn {
  return { turnId, at, origin: "userSay", parentTurnId: null, ttftMs: 0, focus: null, userText: "hi", userAttachments: [], stimulus: null, recalledMemories: [], thinking: "", toolCalls: [], signals: [], replyText: "Hello.", skipped: false, tokens: 0, cost: 0, model: "", durationMs: 0, inputTokens: 0, cacheReadTokens: 0, cacheWriteTokens: 0, outputTokens: 0, traceId: null, attachments: [], ...over };
}

function process(id: string, over: Partial<Process> = {}): Process {
  return { id, pid: 1, frontEnd: "hub", agent: "a", model: "m", cwd: "/", connectedAt: "", task: { id: "t1", goal: "g" }, step: { kind: "thinking", since: "" }, contextTokens: 0, contextWindow: 0, runCost: 0, runStarted: null, dropped: 0, ...over } as Process;
}

function nowWith(chat: PlaneLive | null, over: Partial<Now> = {}): Now {
  return { processes: [], inbox: [], planes: { chat: { live: chat }, principal: { live: null } }, ...over } as unknown as Now;
}

function chatWith(live: PlaneLive | null, turns: ChatTurn[] = []): ChatView {
  return { model: "m", turns, live } as ChatView;
}

const gaps: PlaneLive[] = [];

beforeAll(() => {
  // The store keeps a finished reply for a while, and the stream reads again, on the window's timers.
  vi.stubGlobal("window", globalThis);
});
afterAll(() => {
  vi.unstubAllGlobals();
});
beforeEach(() => {
  gaps.length = 0;
  useBoard.setState({ now: null, chat: null, chatLive: null, chatSettling: [], principalLive: null, workers: {}, flightTimes: new FlightTimes(), settledNeeds: new Set(), needJump: null, onGap: (live) => gaps.push(live) });
});

describe("a brief flight and a whole one (decision D120)", () => {
  it("fills in a brief from the chat view's whole flight, and no brief overwrites a flight", () => {
    const board = useBoard.getState();
    // `now` names a new flight before its own `plane` event arrives: the page holds its brief.
    board.setNow(nowWith(brief("c-1")));
    expect(useBoard.getState().chatLive?.id).toBe("c-1");
    // The chat view's whole flight of the same id fills it in.
    const whole = flight({ id: "c-1", seq: 4, text: "Hello", tail: "Hello" });
    board.setChat(chatWith(whole));
    expect(useBoard.getState().chatLive).toEqual(whole);
    // The words go on by its own events.
    board.takeDelta("chat", "c-1", 5, false, " there");
    expect(useBoard.getState().chatLive?.text).toBe("Hello there");
    // A later brief, by `now` or by a `plane` event, or an older whole flight, changes nothing.
    const held = useBoard.getState().chatLive;
    board.setNow(nowWith(brief("c-1")));
    board.takePlane(brief("c-1"));
    board.setChat(chatWith(flight({ id: "c-1", seq: 3, text: "Hel" })));
    expect(useBoard.getState().chatLive).toBe(held);
    // One further on is taken.
    const further = flight({ id: "c-1", seq: 9, text: "Hello there, friend" });
    board.setChat(chatWith(further));
    expect(useBoard.getState().chatLive).toEqual(further);
  });

  it("starts a flight from its brief and takes the next piece onto it", () => {
    const board = useBoard.getState();
    board.setNow(nowWith(brief("c-2")));
    board.takeDelta("chat", "c-2", 1, false, "Hi");
    expect(useBoard.getState().chatLive).toMatchObject({ id: "c-2", text: "Hi", seq: 1 });
  });
});

describe("the conversation's turns, one by one (decision D127)", () => {
  it("puts each turn in by its id, keeping the others as they were, in time order", () => {
    const board = useBoard.getState();
    const [a, b, c] = [turn("t-a", "2026-11-30T10:00:00Z"), turn("t-b", "2026-11-30T10:01:00Z"), turn("t-c", "2026-11-30T10:02:00Z")];
    board.setChat(chatWith(null, [c, a, b]));
    const held = useBoard.getState().chat!.turns;
    expect(held.map((t) => t.turnId)).toEqual(["t-a", "t-b", "t-c"]);

    // A changed turn replaces its old self where it stood; a new one comes after; the rest stay.
    const changed = turn("t-b", "2026-11-30T10:01:00Z", { replyText: "Hello again." });
    const added = turn("t-d", "2026-11-30T10:03:00Z");
    board.takeChatTurns([changed, added]);
    const turns = useBoard.getState().chat!.turns;
    expect(turns.map((t) => t.turnId)).toEqual(["t-a", "t-b", "t-c", "t-d"]);
    expect(turns[0]).toBe(held[0]);
    expect(turns[1]).toBe(changed);
    expect(turns[2]).toBe(held[2]);
    expect(turns[3]).toBe(added);

    // A turn written out of order still reads in order.
    const late = turn("t-early", "2026-11-30T09:59:00Z");
    board.takeChatTurns([late]);
    expect(useBoard.getState().chat!.turns.map((t) => t.turnId)).toEqual(["t-early", "t-a", "t-b", "t-c", "t-d"]);
  });

  it("takes nothing before the whole conversation, and a whole one later replaces the list", () => {
    const board = useBoard.getState();
    board.takeChatTurns([turn("t-x", "2026-11-30T10:00:00Z")]);
    expect(useBoard.getState().chat).toBeNull();

    const a = turn("t-a", "2026-11-30T10:00:00Z");
    board.setChat(chatWith(null, [a, turn("t-b", "2026-11-30T10:01:00Z")]));
    const held = useBoard.getState().chat!.turns;
    // After the stream fell behind: the whole list again, one turn gone, one unchanged.
    board.setChat(chatWith(null, [turn("t-a", "2026-11-30T10:00:00Z"), turn("t-c", "2026-11-30T10:02:00Z")]));
    const turns = useBoard.getState().chat!.turns;
    expect(turns.map((t) => t.turnId)).toEqual(["t-a", "t-c"]);
    expect(turns[0]).toBe(held[0]);
  });

  it("keeps an older decision until the stream removes its own turn", () => {
    const asked = turn("question", "2026-11-30T09:00:00Z");
    const old = turn("old", "2026-11-30T10:00:00Z");
    const fresh = turn("new", "2026-12-01T00:00:00Z");
    const next = upsertTurns([asked, old], [fresh], ["old"]);
    expect(next).toEqual([asked, fresh]);
    expect(next[0]).toBe(asked);
    expect(upsertTurns(next, [], ["question"])).toEqual([fresh]);
    expect(upsertTurns(next, [])).toBe(next);
  });
});

describe("a reply and its record, by the turn it writes (decision D127)", () => {
  it("keeps a finished reply until the record of its own turn arrives", () => {
    const board = useBoard.getState();
    board.setChat(chatWith(null, [turn("turn-1", "2026-11-30T10:00:00Z")]));
    board.takePlane(flight({ id: "c-10", turnId: "turn-2", seq: 2, text: "On it" }));
    board.endPlane("chat", "c-10");
    expect(useBoard.getState().chatSettling.map((l) => l.turnId)).toEqual(["turn-2"]);
    // Another turn, even a newer one, is not its record.
    board.takeChatTurns([turn("turn-9", "2026-11-30T11:00:00Z")]);
    expect(useBoard.getState().chatSettling).toHaveLength(1);
    board.takeChatTurns([turn("turn-2", "2026-11-30T09:00:00Z")]);
    expect(useBoard.getState().chatSettling).toHaveLength(0);
  });

  it("lets the reply being written go when its record arrives first, and keeps it gone", () => {
    const board = useBoard.getState();
    board.setChat(chatWith(null, []));
    board.takePlane(flight({ id: "c-11", turnId: "turn-3", seq: 2, text: "Done" }));
    board.takeChatTurns([turn("turn-3", "2026-11-30T10:00:00Z")]);
    expect(useBoard.getState().chatLive).toBeNull();
    // Its end, a piece, its flight sent again, or a snapshot naming it bring nothing back.
    board.endPlane("chat", "c-11");
    board.takePlane(flight({ id: "c-11", turnId: "turn-3", seq: 3, text: "Done." }));
    board.setNow(nowWith(brief("c-11")));
    expect(useBoard.getState().chatLive).toBeNull();
    expect(useBoard.getState().chatSettling).toHaveLength(0);
  });
});

describe("when flights were heard and ended (FlightTimes)", () => {
  it("keeps a just-ended flight from a late snapshot, and only for a while", () => {
    const times = new FlightTimes();
    times.ended("c-1", 1000);
    expect(times.justEnded("c-1", 1000 + 3999)).toBe(true);
    expect(times.justEnded("c-1", 1000 + 4000)).toBe(false);
    times.resumed("c-1");
    expect(times.justEnded("c-1", 1001)).toBe(false);
    times.heard("chatLive", 1000);
    expect(times.quiet("chatLive", 1000 + 4000)).toBe(false);
    expect(times.quiet("chatLive", 1000 + 4001)).toBe(true);
    expect(times.quiet("principalLive", 10_000)).toBe(true);
  });

  it("remembers the newest fifty ends, an end noted again counting as new", () => {
    const times = new FlightTimes();
    for (let i = 0; i < 50; i++) times.ended(`f-${i}`, 0);
    times.ended("f-0", 0);
    times.ended("f-50", 0);
    expect(times.justEnded("f-0", 1)).toBe(true);
    expect(times.justEnded("f-1", 1)).toBe(false);
    expect(times.justEnded("f-50", 1)).toBe(true);
  });

  it("belongs to the store: a store set back forgets what an earlier one ended", () => {
    const board = useBoard.getState();
    board.takePlane(flight({ id: "c-60", seq: 1, text: "Hi" }));
    board.endPlane("chat", "c-60", true);
    board.setNow(nowWith(brief("c-60")));
    expect(useBoard.getState().chatLive).toBeNull();

    useBoard.setState({ chatLive: null, flightTimes: new FlightTimes() });
    useBoard.getState().setNow(nowWith(brief("c-60")));
    expect(useBoard.getState().chatLive?.id).toBe("c-60");
  });
});

describe("a piece that skips one (isGap)", () => {
  it("asks for every plane's flight again, for words and tool calls alike, and joins nothing around it", () => {
    const board = useBoard.getState();
    board.takePlane(flight({ id: "c-20", seq: 3, text: "Hi" }));
    board.takePlane(flight({ plane: "principal", id: "a-20", originKind: "activation", activationId: "a-20", seq: 3 }));
    board.takePlane(flight({ plane: "worker", id: "r-20", originKind: "task", taskId: "t-20", seq: 3 }));
    const tool: ToolLive = { callId: "k", name: "bash", summary: "ls", status: "running", durationMs: null, outputTail: "" };

    board.takeDelta("chat", "c-20", 5, false, " there");
    board.takeTool("principal", "a-20", 6, tool);
    board.takeDelta("worker", "r-20", 9, false, "x");
    board.takeTool("worker", "r-20", 7, tool);
    expect(gaps.map((l) => l.id)).toEqual(["c-20", "a-20", "r-20", "r-20"]);
    const s = useBoard.getState();
    expect(s.chatLive?.text).toBe("Hi");
    expect(s.principalLive?.tools).toEqual([]);
    expect(s.workers["r-20"].seq).toBe(3);

    // The next piece in order is taken as ever.
    board.takeTool("worker", "r-20", 4, tool);
    expect(useBoard.getState().workers["r-20"].tools).toEqual([tool]);
  });
});

describe("a burst of pieces in one frame (takePieces)", () => {
  /** How often the store told its subscribers of a change while `run` ran. */
  const notified = (run: () => void) => {
    let n = 0;
    const stop = useBoard.subscribe(() => {
      n += 1;
    });
    run();
    stop();
    return n;
  };
  const delta = (id: string, seq: number, text: string, plane: "chat" | "worker" = "chat") => ({ kind: "delta" as const, plane, id, seq, thinking: false, text });

  it("takes a burst of words as one change, its tail cut once to the last TAIL_CHARS characters", () => {
    useBoard.getState().takePlane(flight({ id: "c-30", seq: 0 }));
    const words = Array.from({ length: 400 }, (_, i) => delta("c-30", i + 1, `w${i % 10}é `));
    expect(notified(() => useBoard.getState().takePieces(words))).toBe(1);
    const live = useBoard.getState().chatLive!;
    const text = words.map((w) => w.text).join("");
    expect(live.seq).toBe(400);
    expect(live.text).toBe(text);
    expect(Array.from(live.tail)).toHaveLength(TAIL_CHARS);
    expect(text.endsWith(live.tail)).toBe(true);
    // The same as taking them one by one.
    useBoard.getState().takePlane(flight({ id: "c-31", seq: 0 }));
    for (const w of words) useBoard.getState().takeDelta("chat", "c-31", w.seq, false, w.text);
    expect(useBoard.getState().chatLive!.tail).toBe(live.tail);
  });

  it("takes pieces of several flights, words and tool calls, in one change", () => {
    useBoard.getState().takePlane(flight({ id: "c-32", seq: 0 }));
    useBoard.getState().takePlane(flight({ plane: "worker", id: "r-32", originKind: "task", taskId: "t-32", seq: 0 }));
    const tool: ToolLive = { callId: "k", name: "bash", summary: "ls", status: "running", durationMs: null, outputTail: "" };
    const n = notified(() => useBoard.getState().takePieces([delta("c-32", 1, "Hel"), { kind: "tool", plane: "worker", id: "r-32", seq: 1, tool }, delta("c-32", 2, "lo"), delta("r-32", 2, "out", "worker")]));
    expect(n).toBe(1);
    const s = useBoard.getState();
    expect(s.chatLive?.text).toBe("Hello");
    expect(s.workers["r-32"].tools).toEqual([tool]);
    expect(s.workers["r-32"].text).toBe("out");
  });

  it("joins nothing past a gap, asks once for the flight again, and passes over pieces it holds", () => {
    useBoard.getState().takePlane(flight({ id: "c-33", seq: 2, text: "ab" }));
    const n = notified(() => useBoard.getState().takePieces([delta("c-33", 1, "a"), delta("c-33", 2, "b"), delta("c-33", 3, "c"), delta("c-33", 5, "e"), delta("c-33", 6, "f")]));
    expect(n).toBe(1);
    expect(useBoard.getState().chatLive?.text).toBe("abc");
    expect(useBoard.getState().chatLive?.seq).toBe(3);
    expect(gaps.map((l) => [l.id, l.seq])).toEqual([["c-33", 3]]);
  });

  it("changes nothing, and tells nobody, for pieces of no flight held or already in", () => {
    useBoard.getState().takePlane(flight({ id: "c-34", seq: 4, text: "abcd" }));
    expect(notified(() => useBoard.getState().takePieces([delta("c-other", 1, "x"), delta("c-34", 3, "d"), delta("c-34", 4, "d")]))).toBe(0);
    expect(notified(() => useBoard.getState().takePieces([]))).toBe(0);
  });
});

describe("a home snapshot that changes nothing (setNow)", () => {
  it("tells no subscriber, however often it comes", () => {
    const snapshot = nowWith(null, { processes: [process("p1")], inbox: [] as InboxItem[] });
    useBoard.getState().setNow(snapshot);
    const held = useBoard.getState();
    let n = 0;
    const stop = useBoard.subscribe(() => {
      n += 1;
    });
    useBoard.getState().setNow(structuredClone(snapshot));
    useBoard.getState().setNow(structuredClone(snapshot));
    stop();
    expect(n).toBe(0);
    expect(useBoard.getState()).toBe(held);
    // One that does change something is taken.
    useBoard.getState().setNow(nowWith(null, { processes: [process("p1"), process("p2")], inbox: [] as InboxItem[] }));
    expect(useBoard.getState().now?.processes).toHaveLength(2);
  });
});

describe("reading a flight again after a gap (api/live.ts)", () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  it("reads a worker's flight again from its task, and the chat's from /api/now", async () => {
    vi.useFakeTimers();
    const asked: string[] = [];
    const whole = flight({ plane: "worker", id: "r-30", originKind: "task", taskId: "t-30", seq: 12, text: "all of it" });
    const chatWhole = flight({ id: "c-30", seq: 9, text: "Hello there" });
    vi.stubGlobal("fetch", async (path: string) => {
      asked.push(path);
      const body = path.startsWith("/api/task/") ? ({ flight: whole } as Partial<TaskDetail>) : nowWith(chatWhole);
      return { ok: true, status: 200, json: async () => body } as Response;
    });
    // The stream's own recovery, as api/live.ts sets it on the store.
    useBoard.setState({ onGap: recoverFlight });
    const board = useBoard.getState();
    board.takePlane(flight({ plane: "worker", id: "r-30", originKind: "task", taskId: "t-30", seq: 3, text: "all" }));
    board.takePlane(flight({ id: "c-30", seq: 3, text: "Hel" }));
    board.takeDelta("worker", "r-30", 8, false, "!");
    board.takeDelta("worker", "r-30", 9, false, "!");
    board.takeDelta("chat", "c-30", 7, false, "!");
    await vi.advanceTimersByTimeAsync(400);
    // One read for each source, however many pieces went missing meanwhile.
    expect(asked).toEqual(["/api/task/t-30", "/api/now"]);
    expect(useBoard.getState().workers["r-30"]).toEqual(whole);
    expect(useBoard.getState().chatLive).toEqual(chatWhole);
    vi.stubGlobal("fetch", undefined);
  });

  it("drops a worker's flight that names no task, which cannot be read again", () => {
    const board = useBoard.getState();
    board.takePlane(flight({ plane: "worker", id: "r-31", originKind: "other", seq: 3 }));
    recoverFlight(useBoard.getState().workers["r-31"]);
    expect(useBoard.getState().workers["r-31"]).toBeUndefined();
  });
});

describe("a home snapshot", () => {
  it("keeps the inbox and each unchanged process as the objects held before", () => {
    const board = useBoard.getState();
    const inbox = [{ kind: "approval", key: "approval:1", id: "1" }] as unknown as InboxItem[];
    board.setNow(nowWith(null, { inbox, processes: [process("p1"), process("p2")] }));
    const held = useBoard.getState().now!;
    board.setNow(nowWith(null, { inbox: structuredClone(inbox), processes: [process("p1"), process("p2", { runCost: 0.5 })] }));
    const now = useBoard.getState().now!;
    expect(now.inbox).toBe(held.inbox);
    expect(now.processes[0]).toBe(held.processes[0]);
    expect(now.processes[1]).not.toBe(held.processes[1]);
    expect(now.processes[1].runCost).toBe(0.5);
  });
});

describe("what waits on the user (decision D146)", () => {
  const items = (...keys: string[]) => keys.map((key) => ({ kind: "alert", key })) as unknown as InboxItem[];

  it("remembers what was settled here only while the inbox still holds it", () => {
    const board = useBoard.getState();
    board.setNow(nowWith(null, { inbox: items("decision:c-1", "alert:a", "approval:1") }));
    const settled = new Set(["decision:c-1", "alert:a"]);
    board.setSettledNeeds(settled);
    expect(useBoard.getState().settledNeeds).toBe(settled);
    // A snapshot that still holds them (made a moment before the answer) changes nothing.
    board.setNow(nowWith(null, { inbox: items("decision:c-1", "alert:a", "approval:1", "alert:b") }));
    expect(useBoard.getState().settledNeeds).toBe(settled);
    // The board caught up with one of them: it is let go, the other kept.
    board.setNow(nowWith(null, { inbox: items("alert:a", "approval:1") }));
    expect([...useBoard.getState().settledNeeds]).toEqual(["alert:a"]);
    board.setNow(nowWith(null, { inbox: items("approval:1") }));
    expect(useBoard.getState().settledNeeds.size).toBe(0);
  });

  it("asks once to be led to the next thing that waits, each press a request of its own", () => {
    const board = useBoard.getState();
    expect(useBoard.getState().needJump).toBeNull();
    board.jumpToNeed();
    const first = useBoard.getState().needJump;
    expect(first).not.toBeNull();
    board.jumpToNeed();
    expect(useBoard.getState().needJump).not.toBe(first);
    board.takeNeedJump();
    expect(useBoard.getState().needJump).toBeNull();
    // Taken already: nothing changes, and nothing is drawn again.
    const held = useBoard.getState();
    board.takeNeedJump();
    expect(useBoard.getState()).toBe(held);
  });
});

describe("a reply the user stopped (planeEnd's cancelled)", () => {
  it("lets chat's flight go at once, with no Done left standing", () => {
    const board = useBoard.getState();
    board.takePlane(flight({ id: "c-40", turnId: "turn-40", seq: 2, text: "Half a rep" }));
    board.endPlane("chat", "c-40", true);
    expect(useBoard.getState().chatLive).toBeNull();
    expect(useBoard.getState().chatSettling).toEqual([]);
  });

  it("keeps a reply that ended normally as it stood until its turn is read", () => {
    const board = useBoard.getState();
    board.takePlane(flight({ id: "c-41", turnId: "turn-41", seq: 2, text: "A whole reply." }));
    board.endPlane("chat", "c-41", false);
    expect(useBoard.getState().chatLive).toBeNull();
    // It stands with the board's own word for a flight that is over, and all it wrote.
    expect(useBoard.getState().chatSettling.map((l) => [l.id, l.step, l.text])).toEqual([["c-41", { kind: "idle" }, "A whole reply."]]);
  });

  it("carries the stream's cancelled through takeLive", async () => {
    const { takeLive } = await import("@/api/live");
    useBoard.getState().takePlane(flight({ id: "c-42", turnId: "turn-42", seq: 1, text: "Stopped" }));
    takeLive({ event: "planeEnd", plane: "chat", id: "c-42", cancelled: true });
    expect(useBoard.getState().chatLive).toBeNull();
    expect(useBoard.getState().chatSettling).toEqual([]);
  });
});

describe("a home snapshot's other parts", () => {
  it("keeps devices, campaigns, and planes as the objects held before, and the snapshot when nothing changed", async () => {
    const { shareNow } = await import("./index");
    const device = (name: string, running = 0) => ({ name, kind: "computer", system: "macOS", version: "1", connected: true, since: "", tools: [], paired: [], running });
    const group = (title: string) => ({ goal: { id: title, title }, tasks: [] });
    const planes = { chat: { live: null }, principal: { live: null } };
    const first = nowWith(null, { devices: [device("a"), device("b")], campaigns: [group("g1"), group("g2")], planes } as unknown as Partial<Now>);
    const same = shareNow(first, structuredClone(first));
    expect(same).toBe(first);
    const changed = structuredClone(first) as unknown as { devices: ReturnType<typeof device>[] };
    changed.devices[1].running = 2;
    const next = shareNow(first, changed as unknown as Now);
    expect(next).not.toBe(first);
    expect(next.devices[0]).toBe(first.devices[0]);
    expect(next.devices[1]).not.toBe(first.devices[1]);
    expect(next.campaigns).toBe(first.campaigns);
    expect(next.planes).toBe(first.planes);
  });
});

describe("the drawer is the user's alone", () => {
  beforeEach(() => {
    useBoard.setState({ drawer: initialDrawer, inspector: null });
  });

  it("stays shut while the Principal and workers start, run, and end", () => {
    const board = useBoard.getState();
    board.takePlane(flight({ plane: "principal", id: "p-1", step: THINKING }));
    board.setNow(nowWith(null, { processes: [process("w1")] }));
    board.takePlane(flight({ plane: "worker", id: "w1", step: THINKING }));
    expect(useBoard.getState().principalLive?.id).toBe("p-1");
    expect(useBoard.getState().drawer).toBe(initialDrawer);
    board.endPlane("principal", "p-1");
    board.endPlane("worker", "w1");
    board.setNow(nowWith(null));
    expect(useBoard.getState().drawer).toBe(initialDrawer);
  });

  it("stays open, on what the user chose, when everything goes idle", () => {
    const board = useBoard.getState();
    board.drawerSend({ type: "showFlight" });
    board.takePlane(flight({ plane: "principal", id: "p-2", step: THINKING }));
    board.endPlane("principal", "p-2");
    board.setNow(nowWith(null));
    expect(useBoard.getState().drawer).toEqual({ open: true, mode: "flight" });
  });

  it("opens the Inspector on a chosen turn, and closes on Esc", () => {
    const board = useBoard.getState();
    const t = turn("t-1", "2026-11-30T10:00:00Z");
    board.inspect({ kind: "turn", turn: t });
    expect(useBoard.getState().drawer).toEqual({ open: true, mode: "inspector" });
    expect(useBoard.getState().inspector).toEqual({ kind: "turn", turn: t });
    board.drawerSend({ type: "escape" });
    expect(useBoard.getState().drawer.open).toBe(false);
  });
});
