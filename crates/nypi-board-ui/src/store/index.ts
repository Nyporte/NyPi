// The board's one store (spec §4.1): what the live stream and the reads bring in, the drawer, the
// inspector's target, and the toasts. Every view reads from here; nothing keeps a second copy.
import { create } from "zustand";
import type { ChatTurn, ChatView, Now, PlaneLive, ToolLive, TraceSpan, TraceSummary, TurnAttachment } from "@/api/types";
import { acceptSnapshot, isFlying, isFresher, isGap, takeDelta, takeTool } from "@/lib/flight";
import { same, shareById, shareList } from "@/lib/share";
import { applyTraces, emptyIndex, loadTraces, type TraceIndex } from "@/lib/traceIndex";
import { drawerReduce, initialDrawer, type DrawerEvent, type DrawerState } from "./drawer";

export type Conn = "connecting" | "live" | "down";

/** The conversation's length as the stream sends it (`CHAT_TURNS` on the board): one length
 * everywhere, so a read and the stream never swap 120 turns for 200 and back, and the turns that
 * come one by one (`chatTurns`) never grow it past what a whole `chat` would hold. */
export const CHAT_TURNS = 200;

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
  /** The whole conversation (a `chat` event or read): it replaces the list. */
  setChat(chat: ChatView): void;
  /** Turns added or changed since (`chatTurns`, decision D127), each whole, put in by `turnId`. */
  takeChatTurns(turns: ChatTurn[]): void;
  takePlane(live: PlaneLive): void;
  takeDelta(plane: string, id: string, seq: number, thinking: boolean, text: string): void;
  takeTool(plane: string, id: string, seq: number, tool: ToolLive): void;
  /** A flight ended; `cancelled` (the user stopped it) lets chat's reply go at once, with no
   * "Done" left standing while its turn is awaited. */
  endPlane(plane: string, id: string, cancelled?: boolean): void;
  /** A piece of `live` went missing: read it again whole (set by the stream, api/live.ts). */
  onGap: (live: PlaneLive) => void;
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

function byTime(a: ChatTurn, b: ChatTurn): number {
  return a.at < b.at ? -1 : a.at > b.at ? 1 : 0;
}

/** The newest `CHAT_TURNS`, oldest first, by time: a record written out of order still reads in
 * order. (The sort is stable, so turns of the same second keep the order they came in.) */
function inOrder(turns: ChatTurn[], sorted: boolean): ChatTurn[] {
  const list = sorted ? turns : turns.sort(byTime);
  return list.length > CHAT_TURNS ? list.slice(list.length - CHAT_TURNS) : list;
}

/** The turns `held`, with each of `incoming` put in by its `turnId`: a changed one replaces its
 * old self where it stood, a new one is added. Turns not named keep their objects, so what draws
 * them (memoized by object) is not drawn again when one turn arrives. */
export function upsertTurns(held: ChatTurn[], incoming: ChatTurn[]): ChatTurn[] {
  if (!incoming.length) return held;
  const index = new Map<string, number>();
  held.forEach((turn, i) => index.set(turn.turnId, i));
  const next = held.slice();
  let sorted = true;
  for (const turn of incoming) {
    const at = index.get(turn.turnId);
    if (at === undefined) {
      if (next.length && byTime(next[next.length - 1], turn) > 0) sorted = false;
      index.set(turn.turnId, next.length);
      next.push(turn);
    } else {
      if (next[at].at !== turn.at) sorted = false;
      next[at] = turn;
    }
  }
  return inOrder(next, sorted);
}

/** A whole conversation whose unchanged turns are the very objects held before. It comes whole
 * only as a stream opens or after it fell behind, so comparing each turn here is rare. */
function shareTurns(before: ChatTurn[] | undefined, after: ChatTurn[]): ChatTurn[] {
  if (!before?.length) return after;
  const held = new Map<string, ChatTurn>();
  for (const turn of before) held.set(turn.turnId, turn);
  return after.map((turn) => {
    const old = held.get(turn.turnId);
    return old && same(old, turn) ? old : turn;
  });
}

/** A home snapshot whose inbox, processes, devices, campaigns, and planes are the very objects
 * held before where nothing in them changed: each snapshot is a new object, and what draws them
 * (the inbox's cards, a run's card, a device's, a goal's group, the pulse strip) compares by
 * object. The snapshot itself is the one held before when none of its parts changed. */
export function shareNow(before: Now | null, now: Now): Now {
  if (!before) return now;
  const inbox = same(before.inbox, now.inbox) ? before.inbox : now.inbox;
  const processes = shareById(before.processes, now.processes, (p) => p.id);
  // A board before these were sent leaves them out: kept out here too.
  const devices = now.devices && shareById(before.devices, now.devices, (d) => d.name);
  const campaigns = now.campaigns && shareList(before.campaigns, now.campaigns);
  const planes = same(before.planes, now.planes) ? before.planes : now.planes;
  const shared = { ...now, inbox, processes, devices, campaigns, planes };
  return same(before, shared) ? before : shared;
}

/** What the conversation's turns `turns` settle of chat's flights: a reply that finished and
 * waits for its record lets go once the record is here, and so does the flight being written
 * (its record arriving is its end; its `planeEnd` may come after). */
function settleChat(state: BoardState, turns: ChatTurn[], live: PlaneLive | null): Partial<BoardState> {
  const patch: Partial<BoardState> = {};
  const settling = state.chatSettling.filter((l) => !recorded(l, turns));
  if (settling.length !== state.chatSettling.length) patch.chatSettling = settling;
  if (live && live.turnId && recorded(live, turns)) {
    noteEnded(live.id);
    patch.chatLive = null;
  } else if (live !== state.chatLive) {
    patch.chatLive = live;
  }
  return patch;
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

/** The flight a piece names, held by the page: a worker's by its run, chat's or the Principal's
 * only while it is the one in its slot. */
function flightOf(state: BoardState, plane: string, id: string): { live: PlaneLive; slot: "chatLive" | "principalLive" | null } | null {
  if (plane === "worker") {
    const live = state.workers[id];
    return live ? { live, slot: null } : null;
  }
  const slot = slotOf(plane);
  const live = slot && state[slot];
  return slot && live && live.id === id ? { live, slot } : null;
}

/** The patch that puts `next` where `held` was, or none when the piece changed nothing. */
function withFlight(state: BoardState, plane: string, held: PlaneLive, next: PlaneLive): Partial<BoardState> {
  if (next === held) return {};
  if (plane === "worker") return { workers: { ...state.workers, [held.id]: next } };
  const slot = slotOf(plane);
  return slot ? { [slot]: next } : {};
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
  setNow(fresh) {
    const s = get();
    const now = shareNow(s.now, fresh);
    const patch: Partial<BoardState> = { now };
    // A brief keeps the turn it names: one whose record is here is over, however `now` saw it.
    const named = now.planes?.chat.live ?? null;
    const chat = fromNow("chatLive", s.chatLive, named?.turnId && recorded(named, s.chat?.turns ?? []) ? null : named);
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
    const s = get();
    const turns = shareTurns(s.chat?.turns, inOrder([...chat.turns], false));
    const live = chat.live !== undefined ? fromNow("chatLive", s.chatLive, chat.live) : s.chatLive;
    set((state) => ({ chat: { ...chat, turns }, ...settleChat(state, turns, live) }));
  },
  takeChatTurns(incoming) {
    const s = get();
    // Every stream sends the whole conversation first; turns before it have no list to go into,
    // and the whole one that follows holds them.
    if (!s.chat || !incoming.length) return;
    const turns = upsertTurns(s.chat.turns, incoming);
    set((state) => ({ chat: { ...s.chat!, turns }, ...settleChat(state, turns, state.chatLive) }));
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
    // A reply whose turn is already here is over, whatever its flight still says.
    if (slot === "chatLive" && live.turnId && recorded(live, s.chat?.turns ?? [])) return;
    heard[slot] = Date.now();
    ended.delete(live.id);
    set((state) => withActivity(state, { [slot]: snapshot(state[slot], live) }));
  },
  takeDelta(plane, id, seq, thinking, text) {
    set((state) => {
      const held = flightOf(state, plane, id);
      if (!held) return {};
      if (held.slot) heard[held.slot] = Date.now();
      // A piece missing between: joining around it would garble the reply. Read the flight again.
      if (isGap(held.live, seq)) {
        state.onGap(held.live);
        return {};
      }
      return withFlight(state, plane, held.live, takeDelta(held.live, seq, thinking, text));
    });
  },
  takeTool(plane, id, seq, tool) {
    set((state) => {
      const held = flightOf(state, plane, id);
      if (!held) return {};
      if (held.slot) heard[held.slot] = Date.now();
      // A tool call's change is a piece like a word: one missing means the calls shown are wrong.
      if (isGap(held.live, seq)) {
        state.onGap(held.live);
        return {};
      }
      return withFlight(state, plane, held.live, takeTool(held.live, seq, tool));
    });
  },
  endPlane(plane, id, cancelled = false) {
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
      // Chat's reply stays as it stood until its turn is read (or a few seconds pass), unless the
      // turn is here already.
      const turns = state.chat?.turns ?? [];
      // A cancelled reply writes no turn of its own to wait for, and is not done: it goes now.
      if (slot === "chatLive" && !cancelled && live && (live.text.trim() || live.tools.length) && !(live.turnId && recorded(live, turns))) {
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

/** Whether a reply's turn is among `turns`: the turn of the id the flight writes (decision D127). A
 * flight from a board before D127 names none; for it, a turn of chat's that ended after it began. */
function recorded(live: PlaneLive, turns: ChatTurn[]): boolean {
  if (live.turnId) return turns.some((turn) => turn.turnId === live.turnId);
  const began = Date.parse(live.startedAt || live.at);
  if (Number.isNaN(began)) return true;
  // A turn is logged when it ends: one logged after the reply began is its record.
  return turns.some((turn) => Date.parse(turn.at) >= began - 1000 && (turn.replyText || turn.skipped));
}

function snapshot(current: PlaneLive | null, next: PlaneLive | null): PlaneLive | null {
  if (!next || !isFlying(next)) return null;
  return acceptSnapshot(current, next) ? next : current;
}
