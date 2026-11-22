// The board's one store (spec §4.1): what the live stream and the reads bring in, the drawer, the
// inspector's target, and the toasts. Every view reads from here; nothing keeps a second copy.
import { create } from "zustand";
import type { ChatTurn, ChatView, Now, PlaneLive, ToolLive, TraceSpan } from "@/api/types";
import { acceptSnapshot, isFlying, takeDelta, takeTool } from "@/lib/flight";
import { drawerReduce, initialDrawer, type DrawerEvent, type DrawerState } from "./drawer";

export type Conn = "connecting" | "live" | "down";

export type InspectorTarget =
  | { kind: "span"; traceId: string; span: TraceSpan }
  | { kind: "turn"; turn: ChatTurn }
  /** A `[tN]` a reply cites: the tool call of the task the reply came from. */
  | { kind: "cite"; ref: string; turn: ChatTurn };

export interface Toast {
  id: number;
  ok: boolean;
  text: string;
}

interface BoardState {
  now: Now | null;
  chat: ChatView | null;
  chatLive: PlaneLive | null;
  principalLive: PlaneLive | null;
  /** Each running task's flight, by the board's name for its process. */
  workers: Record<string, PlaneLive>;
  conn: Conn;
  locked: boolean;
  csrf: string;
  drawer: DrawerState;
  inspector: InspectorTarget | null;
  toasts: Toast[];
  /** Whether a new run opens the drawer by itself: on a wide screen, not on a phone. */
  autoDrawer: boolean;

  setAutoDrawer(auto: boolean): void;
  setNow(now: Now): void;
  setChat(chat: ChatView): void;
  takePlane(live: PlaneLive): void;
  takeDelta(plane: string, id: string, seq: number, thinking: boolean, text: string): void;
  takeTool(plane: string, id: string, seq: number, tool: ToolLive): void;
  endPlane(plane: string, id: string): void;
  setConn(conn: Conn): void;
  setLocked(locked: boolean): void;
  setCsrf(csrf: string): void;
  drawerSend(event: DrawerEvent): void;
  inspect(target: InspectorTarget): void;
  toast(ok: boolean, text: string): void;
  dropToast(id: number): void;
}

let toastSeq = 0;

/** Something runs on the Principal or a worker: what opens the drawer by itself. */
export function anythingRunning(s: Pick<BoardState, "principalLive" | "workers" | "now">): boolean {
  if (isFlying(s.principalLive)) return true;
  if (Object.keys(s.workers).length > 0) return true;
  return !!s.now?.processes.some((p) => p.task && p.step.kind !== "idle");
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
  principalLive: null,
  workers: {},
  conn: "connecting",
  locked: false,
  csrf: "",
  drawer: initialDrawer,
  inspector: null,
  toasts: [],
  autoDrawer: true,

  setAutoDrawer(auto) {
    if (get().autoDrawer !== auto) set({ autoDrawer: auto });
  },
  setNow(now) {
    const s = get();
    const patch: Partial<BoardState> = { now };
    const chat = now.planes?.chat.live ?? null;
    const principal = now.planes?.principal.live ?? null;
    patch.chatLive = snapshot(s.chatLive, chat);
    patch.principalLive = snapshot(s.principalLive, principal);
    // A worker whose process is gone or idle has no flight any more.
    const busy = new Set(now.processes.filter((p) => p.task && p.step.kind !== "idle").map((p) => p.id));
    const workers = Object.fromEntries(Object.entries(s.workers).filter(([id]) => busy.has(id)));
    if (Object.keys(workers).length !== Object.keys(s.workers).length) patch.workers = workers;
    set((state) => withActivity(state, patch));
  },
  setChat(chat) {
    // Oldest first, by time: a record written out of order still reads in order.
    const turns = [...chat.turns].sort((a, b) => (a.at < b.at ? -1 : a.at > b.at ? 1 : 0));
    const patch: Partial<BoardState> = { chat: { ...chat, turns } };
    if (chat.live !== undefined) patch.chatLive = snapshot(get().chatLive, chat.live);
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
      if (!slot || state[slot]?.id !== id) return {};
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
    set((state) => ({ inspector: target, drawer: drawerReduce(state.drawer, { type: "inspect" }) }));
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

function snapshot(current: PlaneLive | null, next: PlaneLive | null): PlaneLive | null {
  if (!next || !isFlying(next)) return null;
  return acceptSnapshot(current, next) ? next : current;
}
