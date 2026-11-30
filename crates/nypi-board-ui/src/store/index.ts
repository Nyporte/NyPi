// The board's one store (spec §4.1): what the live stream and the reads bring in, the drawer, the
// inspector's target, and the toasts. Every view reads from here; nothing keeps a second copy.
import { create } from "zustand";
import type { ChatTurn, ChatView, Now, PlaneLive, ToolLive, TraceSpan, TraceSummary, TurnAttachment } from "@/api/types";
import { acceptSnapshot, isFlying, isFresher, isGap, takeDelta, takeTool } from "@/lib/flight";
import { applyTraces, emptyIndex, loadTraces, type TraceIndex } from "@/lib/traceIndex";
import { drawerReduce, initialDrawer, type DrawerEvent, type DrawerState } from "./drawer";

export type Conn = "connecting" | "live" | "down";

export type InspectorTarget =
  | { kind: "span"; traceId: string; span: TraceSpan }
  | { kind: "turn"; turn: ChatTurn }
  /** A `[tN]` a reply cites: the tool call of the task the reply came from. */
  | { kind: "cite"; ref: string; turn: ChatTurn }
  /** A chip beneath a reply (D114): a task's report or evidence, a vault note, a file, the lookups. */
  | { kind: "attachment"; turn: ChatTurn; attachment: TurnAttachment };

export interface Toast {
  id: number;
  ok: boolean;
  text: string;
}

interface BoardState {
  now: Now | null;
  chat: ChatView | null;
  chatLive: PlaneLive | null;
  /** Chat's replies that finished streaming and whose turn has not been read yet: shown as they
   * stood, so a reply never vanishes between its end and its record. */
  chatSettling: PlaneLive[];
  principalLive: PlaneLive | null;
  /** Each running task's flight, by the board's name for its process. */
  workers: Record<string, PlaneLive>;
  conn: Conn;
  locked: boolean;
  csrf: string;
  drawer: DrawerState;
  inspector: InspectorTarget | null;
  /** Counts what was inspected, so the inspector opens each new target at its top. */
  inspectSeq: number;
  toasts: Toast[];
  /** Whether a new run opens the drawer by itself: on a wide screen, not on a phone. */
  autoDrawer: boolean;
  /** The traces the page knows, by id and by turn (decision D122): changed in place, and
   * `traceRev` counts the changes, so what draws from it depends on `traceRev`. */
  traceIndex: TraceIndex;
  traceRev: number;
  /** Counts the times a list of traces must be read again: the stream (re)opened, or said it
   * missed some. */
  traceSync: number;

  setAutoDrawer(auto: boolean): void;
  /** The list `/api/traces` answered, put in whole. */
  loadTraces(traces: TraceSummary[]): void;
  /** The stream's changed traces, put in one by one; `resync` asks for the list again. */
  takeTraces(traces: TraceSummary[], removed: string[], resync: boolean): void;
  resyncTraces(): void;
  setNow(now: Now): void;
  setChat(chat: ChatView): void;
  takePlane(live: PlaneLive): void;
  takeDelta(plane: string, id: string, seq: number, thinking: boolean, text: string): void;
  takeTool(plane: string, id: string, seq: number, tool: ToolLive): void;
  endPlane(plane: string, id: string): void;
  /** A piece of a flight went missing: read the flights again (set by the stream). */
  onGap: () => void;
  setConn(conn: Conn): void;
  setLocked(locked: boolean): void;
  setCsrf(csrf: string): void;
  drawerSend(event: DrawerEvent): void;
  inspect(target: InspectorTarget): void;
  toast(ok: boolean, text: string): void;
  dropToast(id: number): void;
}

let toastSeq = 0;

/** When each plane's flight last heard from its own events, and when flights ended. A `now`
 * snapshot is built a moment before it arrives, so it may only start a flight the page has not
 * heard of, or end one that has been silent a while; it never brings back one that just ended. (A
 * flight's own `plane` event may: a retried reply or a resumed activation flies again by its id.) */
const heard: Record<string, number> = {};
const ended = new Map<string, number>();
const QUIET_MS = 4000;

function noteEnded(id: string) {
  ended.set(id, Date.now());
  if (ended.size > 50) ended.delete(ended.keys().next().value!);
}

/** What a `now` snapshot, or the chat view's flight, may do to the flight held in a slot. */
function fromNow(slot: string, current: PlaneLive | null, next: PlaneLive | null): PlaneLive | null {
  const endedAt = next ? ended.get(next.id) : undefined;
  if (next && isFlying(next) && endedAt !== undefined && Date.now() - endedAt < QUIET_MS) return current;
  if (!current) return next && isFlying(next) ? next : null;
  if (!next || !isFlying(next)) return Date.now() - (heard[slot] ?? 0) > QUIET_MS ? null : current;
  if (current.id !== next.id) return next;
  // `now` names its flights only, without their words (decision D120): a flight the page follows
  // changes by its own events, never by a brief. A whole flight (the chat view's) fills in a brief
  // the page holds, or one further on than the page's; an older state of it is passed over.
  return isFresher(next, current) ? next : current;
}

/** A conversation whose unchanged turns are the very objects held before, so what draws them
 * (memoized by object) is not drawn again when one new turn arrives. */
function shareTurns(before: ChatTurn[] | undefined, after: ChatTurn[]): ChatTurn[] {
  if (!before?.length) return after;
  const held = new Map<string, { turn: ChatTurn; json: string }>();
  for (const turn of before) held.set(turn.turnId, { turn, json: JSON.stringify(turn) });
  return after.map((turn) => {
    const old = held.get(turn.turnId);
    return old && old.json === JSON.stringify(turn) ? old.turn : turn;
  });
}

/** Something runs on the Principal or a worker: what opens the drawer by itself. */
export function anythingRunning(s: Pick<BoardState, "principalLive" | "workers" | "now">): boolean {
  if (isFlying(s.principalLive)) return true;
  // A worker's flight counts only while its process is on a task: the board can send the last
  // flight of a process that has since gone idle.
  if (!s.now) return Object.keys(s.workers).length > 0;
  return s.now.processes.some((p) => p.task && p.step.kind !== "idle");
}


function withActivity(state: BoardState, patch: Partial<BoardState>): Partial<BoardState> {
  const next = { ...state, ...patch };
  const drawer = drawerReduce(next.drawer, { type: "activity", running: anythingRunning(next), auto: next.autoDrawer });
  return drawer === state.drawer ? patch : { ...patch, drawer };
}

function slotOf(plane: string): "chatLive" | "principalLive" | null {
  return plane === "chat" ? "chatLive" : plane === "principal" ? "principalLive" : null;
}

export const useBoard = create<BoardState>((set, get) => ({
  now: null,
  chat: null,
  chatLive: null,
  chatSettling: [],
  principalLive: null,
  workers: {},
  conn: "connecting",
  locked: false,
  csrf: "",
  drawer: initialDrawer,
  inspector: null,
  inspectSeq: 0,
  toasts: [],
  autoDrawer: true,
  traceIndex: emptyIndex(),
  traceRev: 0,
  traceSync: 0,
  onGap: () => {},

  setAutoDrawer(auto) {
    if (get().autoDrawer !== auto) set({ autoDrawer: auto });
  },
  loadTraces(traces) {
    const index = get().traceIndex;
    if (loadTraces(index, traces)) set({ traceRev: index.rev });
  },
  takeTraces(traces, removed, resync) {
    if (resync) {
      set((state) => ({ traceSync: state.traceSync + 1 }));
      return;
    }
    const index = get().traceIndex;
    if (applyTraces(index, traces, removed)) set({ traceRev: index.rev });
  },
  resyncTraces() {
    set((state) => ({ traceSync: state.traceSync + 1 }));
  },
  setNow(now) {
    const s = get();
    const patch: Partial<BoardState> = { now };
    const chat = fromNow("chatLive", s.chatLive, now.planes?.chat.live ?? null);
    const principal = fromNow("principalLive", s.principalLive, now.planes?.principal.live ?? null);
    if (chat !== s.chatLive) patch.chatLive = chat;
    if (principal !== s.principalLive) patch.principalLive = principal;
    // A worker whose process is gone or idle has no flight any more.
    const busy = new Set(now.processes.filter((p) => p.task && p.step.kind !== "idle").map((p) => p.id));
    const workers = Object.fromEntries(Object.entries(s.workers).filter(([id]) => busy.has(id)));
    if (Object.keys(workers).length !== Object.keys(s.workers).length) patch.workers = workers;
    set((state) => withActivity(state, patch));
  },
  setChat(chat) {
    // Oldest first, by time: a record written out of order still reads in order.
    const sorted = [...chat.turns].sort((a, b) => (a.at < b.at ? -1 : a.at > b.at ? 1 : 0));
    const turns = shareTurns(get().chat?.turns, sorted);
    const patch: Partial<BoardState> = { chat: { ...chat, turns } };
    const settling = get().chatSettling.filter((live) => !recorded(live, turns));
    if (settling.length !== get().chatSettling.length) patch.chatSettling = settling;
    if (chat.live !== undefined) {
      const live = fromNow("chatLive", get().chatLive, chat.live);
      if (live !== get().chatLive) patch.chatLive = live;
    }
    set(patch);
  },
  takePlane(live) {
    const s = get();
    if (live.plane === "worker") {
      const workers = { ...s.workers };
      if (!isFlying(live)) delete workers[live.id];
      else if (acceptSnapshot(workers[live.id], live)) workers[live.id] = live;
      else return;
      set((state) => withActivity(state, { workers }));
      return;
    }
    const slot = slotOf(live.plane);
    if (!slot) return;
    heard[slot] = Date.now();
    ended.delete(live.id);
    set((state) => withActivity(state, { [slot]: snapshot(state[slot], live) }));
  },
  takeDelta(plane, id, seq, thinking, text) {
    set((state) => {
      if (plane === "worker") {
        const live = state.workers[id];
        if (!live) return {};
        const next = takeDelta(live, seq, thinking, text);
        return next === live ? {} : { workers: { ...state.workers, [id]: next } };
      }
      const slot = slotOf(plane);
      const live = slot && state[slot];
      if (!slot || !live || live.id !== id) return {};
      heard[slot] = Date.now();
      // A piece missing between: joining around it would garble the reply. Read the flight again.
      if (isGap(live, seq)) {
        state.onGap();
        return {};
      }
      const next = takeDelta(live, seq, thinking, text);
      return next === live ? {} : { [slot]: next };
    });
  },
  takeTool(plane, id, seq, tool) {
    set((state) => {
      if (plane === "worker") {
        const live = state.workers[id];
        if (!live) return {};
        const next = takeTool(live, seq, tool);
        return next === live ? {} : { workers: { ...state.workers, [id]: next } };
      }
      const slot = slotOf(plane);
      const live = slot && state[slot];
      if (!slot || !live || live.id !== id) return {};
      const next = takeTool(live, seq, tool);
      return next === live ? {} : { [slot]: next };
    });
  },
  endPlane(plane, id) {
    set((state) => {
      if (plane === "worker") {
        if (!state.workers[id]) return {};
        const workers = { ...state.workers };
        delete workers[id];
        return withActivity(state, { workers });
      }
      const slot = slotOf(plane);
      noteEnded(id);
      heard[slot ?? plane] = Date.now();
      if (!slot || state[slot]?.id !== id) return {};
      const live = state[slot];
      // Chat's reply stays as it stood until its turn is read (or a few seconds pass).
      if (slot === "chatLive" && live && (live.text.trim() || live.tools.length)) {
        const done = { ...live, step: "Done", thinkingNow: false };
        window.setTimeout(() => {
          set((s) => (s.chatSettling.includes(done) ? { chatSettling: s.chatSettling.filter((l) => l !== done) } : {}));
        }, SETTLE_MS);
        return withActivity(state, { chatLive: null, chatSettling: [...state.chatSettling, done] });
      }
      return withActivity(state, { [slot]: null });
    });
  },
  setConn(conn) {
    if (get().conn !== conn) set({ conn });
  },
  setLocked(locked) {
    if (get().locked !== locked) set({ locked });
  },
  setCsrf(csrf) {
    set({ csrf });
  },
  drawerSend(event) {
    set((state) => {
      const drawer = drawerReduce(state.drawer, event);
      return drawer === state.drawer ? {} : { drawer };
    });
  },
  inspect(target) {
    set((state) => ({ inspector: target, inspectSeq: state.inspectSeq + 1, drawer: drawerReduce(state.drawer, { type: "inspect" }) }));
  },
  toast(ok, text) {
    const id = ++toastSeq;
    set((state) => ({ toasts: [...state.toasts.slice(-2), { id, ok, text }] }));
    window.setTimeout(() => get().dropToast(id), ok ? 3800 : 6500);
  },
  dropToast(id) {
    set((state) => ({ toasts: state.toasts.filter((t) => t.id !== id) }));
  },
}));

/** How long a finished reply waits for its turn before it gives way anyway. */
const SETTLE_MS = 8000;

/** Whether a finished reply's turn is among `turns`: a turn of chat's that ended after it began. */
function recorded(live: PlaneLive, turns: ChatTurn[]): boolean {
  const began = Date.parse(live.startedAt || live.at);
  if (Number.isNaN(began)) return true;
  // A turn is logged when it ends: one logged after the reply began is its record.
  return turns.some((turn) => Date.parse(turn.at) >= began - 1000 && (turn.replyText || turn.skipped));
}

function snapshot(current: PlaneLive | null, next: PlaneLive | null): PlaneLive | null {
  if (!next || !isFlying(next)) return null;
  return acceptSnapshot(current, next) ? next : current;
}
