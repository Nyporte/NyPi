// The live stream: one EventSource for the whole session at the app's root (spec §4.1), feeding the
// store, and short-lived extra streams for one activation's or one task's page. Out of sight for a
// while, each is opened again with `passive=1` (lib/attendance), so it does not keep the hub from
// sending its notices; in sight again, it is opened again as a viewer.
import { useEffect, useRef } from "react";
import { liveAddress, watchAttendance, type Surroundings } from "@/lib/attendance";
import { type Piece, useBoard } from "@/store";
import { enc, get, hello } from "./client";
import type { LiveEvent, Now, PlaneLive, TaskDetail } from "./types";

/** Every server-sent event name the board uses, one per `LiveEvent` (src/api/contract.test.ts
 * holds the two together). */
export const EVENTS = ["now", "task", "chat", "chatTurns", "activation", "plane", "planeDelta", "planeTool", "planeEnd", "traces"] as const satisfies readonly LiveEvent["event"][];

/** Events that arrived since the last frame, taken in together: React draws once per frame, not
 * once per piece of a reply, and a run of pieces in a frame is one change of the store. */
let queued: LiveEvent[] = [];
let frame = 0;
let timer = 0;
let waiting = false;

function enqueue(event: LiveEvent): void {
  queued.push(event);
  if (waiting) return;
  waiting = true;
  // The next frame, or a timer if frames do not come: a hidden tab gets none, and a window that
  // is covered may get them only now and then while the page still counts as visible.
  if (!document.hidden) frame = requestAnimationFrame(flush);
  timer = window.setTimeout(flush, document.hidden ? 250 : 100);
}

function flush(): void {
  if (!waiting) return;
  const events = queued;
  dropQueued();
  takeLiveBatch(events);
}

/** Forget what waits for the next frame, and the frame and timer it waits on: the stream it came on
 * is closed, or opened again (which sends every live slot whole). */
function dropQueued(): void {
  waiting = false;
  queued = [];
  if (frame) cancelAnimationFrame(frame);
  window.clearTimeout(timer);
  frame = 0;
  timer = 0;
}

/** Whether a frame's flush is waiting (for tests). */
export function flushPending(): boolean {
  return waiting;
}

/** A frame's events into the store, in the order they came: each run of pieces (`planeDelta`,
 * `planeTool`) as one change, every other event as itself between them. */
export function takeLiveBatch(events: readonly LiveEvent[]): void {
  let run: Piece[] = [];
  const takeRun = () => {
    if (!run.length) return;
    useBoard.getState().takePieces(run);
    run = [];
  };
  for (const event of events) {
    if (event.event === "planeDelta") run.push({ kind: "delta", plane: event.plane, id: event.id, seq: event.seq, thinking: event.thinking, text: event.text });
    else if (event.event === "planeTool") run.push({ kind: "tool", plane: event.plane, id: event.id, seq: event.seq, tool: event.tool });
    else {
      takeRun();
      takeLive(event);
    }
  }
  takeRun();
}

/** The reads under way that bring flights again whole, by what they read. */
const resyncing = new Set<string>();
// Delayed HTTP reads belong to the stream generation that requested them.
let generation = 0;

/** Read `live` again whole after a piece of it went missing, one read at a time for each source.
 * The held flight stays as it stood meanwhile (true, only behind): the pieces after the gap are not
 * joined to it, and the whole flight read replaces it, as it is further on (`acceptSnapshot`).
 * - Chat and the Principal: `/api/now`, which (unlike the stream's `now`) carries their flights whole.
 * - A worker: its task's page, `/api/task/<taskId>`, whose `flight` is whole (`/api/now` carries
 *   no worker's). A flight of a run that is no task's (a terminal's own session) names none and
 *   cannot be read again: it is dropped, and the run's next whole `plane` event brings it back. */
export function recoverFlight(live: PlaneLive): void {
  const board = useBoard.getState();
  if (live.plane === "worker" && !live.taskId) {
    board.endPlane("worker", live.id);
    return;
  }
  const source = live.plane === "worker" ? `/api/task/${enc(live.taskId!)}` : "/api/now";
  if (resyncing.has(source)) return;
  const started = generation;
  resyncing.add(source);
  window.setTimeout(() => {
    const read: Promise<(PlaneLive | null | undefined)[]> =
      live.plane === "worker"
        ? get<TaskDetail>(source).then((task) => [task.flight])
        : get<Now>(source).then((now) => [now.planes?.chat.live, now.planes?.principal.live]);
    void read
      .then((flights) => {
        if (started !== generation) return;
        for (const flight of flights) if (flight) useBoard.getState().takePlane(flight);
      })
      .catch(() => {})
      .finally(() => {
        if (started === generation) resyncing.delete(source);
      });
  }, 300);
}
useBoard.setState({ onGap: recoverFlight });

function parse(data: unknown): LiveEvent | null {
  if (typeof data !== "string") return null;
  try {
    return JSON.parse(data) as LiveEvent;
  } catch {
    return null;
  }
}

/** Into the store: what the home screen and the planes are doing. */
export function takeLive(event: LiveEvent): void {
  const board = useBoard.getState();
  switch (event.event) {
    case "now":
      board.setNow(event.now);
      break;
    case "chat":
      board.setChat(event.chat);
      break;
    case "chatTurns":
      board.takeChatTurns(event.turns, event.removed);
      break;
    case "plane":
      board.takePlane(event.live);
      break;
    case "planeDelta":
      board.takeDelta(event.plane, event.id, event.seq, event.thinking, event.text);
      break;
    case "planeTool":
      board.takeTool(event.plane, event.id, event.seq, event.tool);
      break;
    case "planeEnd":
      board.endPlane(event.plane, event.id, event.cancelled);
      break;
    case "traces":
      board.takeTraces(event.traces, event.removed ?? [], event.resync ?? false);
      break;
    default:
      break;
  }
}

/** The app's one stream. Returns how to close it (only when the page itself goes). `around` is
 * the page's visibility (lib/attendance), the document's unless a test gives its own. */
export function openRootStream(around?: Surroundings): () => void {
  let source: EventSource | null = null;
  let retry: number | undefined;
  let closed = false;
  let backoff = 1000;
  // Set while the stream is opened again only to go passive (out of sight a while): the traces
  // are not read again for that, since nothing draws them in a hidden page and the page reads
  // them once more when it is seen again (its stream then opens active, and reads them).
  let quietOpen = false;
  /** Counts the streams opened: a retry whose greeting comes back after another opened one in
   * the meantime (the page turned) opens none of its own. */
  let opens = 0;

  // Still the one stream: the old one is closed before the new one opens, and the new one opens
  // with the home screen, the flights, and the conversation, and reads the traces again (onopen).
  const attendance = watchAttendance((passive) => {
    quietOpen = passive;
    connect();
  }, around);

  const connect = () => {
    window.clearTimeout(retry);
    retry = undefined;
    // Never two at once: whatever opened this one (a retry, the page turning) closes the last.
    source?.close();
    source = null;
    if (closed) return;
    opens += 1;
    // `traces=1`: the traces that changed, so no view reads the list again to follow them (D122).
    const opened = new EventSource(liveAddress("chat=1&watch=*&traces=1", attendance.opening()));
    source = opened;
    for (const name of EVENTS) {
      opened.addEventListener(name, (e) => {
        if (source !== opened) return;
        const event = parse((e as MessageEvent).data);
        if (event) enqueue(event);
      });
    }
    opened.onopen = () => {
      if (source !== opened) return;
      backoff = 1000;
      // Events queued before sleep belong to the old connection. The server now sends every live slot.
      dropQueued();
      generation++;
      resyncing.clear();
      useBoard.getState().beginStream();
      // The stream sends the home screen, the flights, and the conversation as it opens: a
      // reconnect needs no second read racing it. The traces it does not send whole: what shows
      // them reads them once more, since changes may have gone by while it was away.
      if (!quietOpen) useBoard.getState().resyncTraces();
      quietOpen = false;
    };
    opened.onerror = () => {
      if (source !== opened) return;
      useBoard.getState().setConn("down");
      // A retry of its own the browser opens as a reconnect, which reads the traces again.
      quietOpen = false;
      // The browser retries by itself unless the answer was not a stream (a 401 after a restart).
      // Its retry keeps the address it has: an active one, out of sight, is retried here, passive.
      const hiddenActive = !attendance.current() && attendance.opening();
      if (opened.readyState === EventSource.CLOSED || hiddenActive) {
        opened.close();
        source = null;
        retry = window.setTimeout(async () => {
          retry = undefined;
          const before = opens;
          await hello();
          if (opens === before) connect();
        }, backoff);
        backoff = Math.min(backoff * 2, 15_000);
      }
    };
  };

  connect();
  return () => {
    closed = true;
    attendance.stop();
    window.clearTimeout(retry);
    source?.close();
    source = null;
    // Nothing of a closed stream is taken in a frame later.
    dropQueued();
  };
}

/** An extra stream for one page (`activation=<id>`, `task=<id>`): its own events go to
 * `onEvent`. Opened again passive or not as the page goes out of sight and comes back, and again
 * (later each time) when the browser gave it up. Returns how to close it, after which nothing
 * is opened or delivered. */
export function openPageStream(query: string, onEvent: (event: LiveEvent) => void, around?: Surroundings): () => void {
  let source: EventSource | null = null;
  let retry: number | undefined;
  let gone = false;
  let backoff = 1000;
  const later = (ms: number) => {
    window.clearTimeout(retry);
    retry = window.setTimeout(() => {
      retry = undefined;
      open();
    }, ms);
  };
  const open = () => {
    window.clearTimeout(retry);
    retry = undefined;
    source?.close();
    source = null;
    if (gone) return;
    const opened = new EventSource(liveAddress(query, attendance.opening()));
    source = opened;
    opened.onopen = () => {
      if (source === opened) backoff = 1000;
    };
    opened.onerror = () => {
      if (gone || source !== opened) return;
      if (opened.readyState === EventSource.CLOSED) {
        // The browser gave it up (an answer that was not a stream): it is opened again here.
        opened.close();
        source = null;
        later(backoff);
        backoff = Math.min(backoff * 2, 15_000);
      } else if (!attendance.current() && attendance.opening()) {
        // The browser's own retry keeps the address: an active one, out of sight, opens passive.
        later(1000);
      }
    };
    for (const name of EVENTS) {
      opened.addEventListener(name, (e) => {
        if (gone || source !== opened) return;
        const event = parse((e as MessageEvent).data);
        // The root stream brings the home screen and every flight (a worker's too, decision
        // D127); this page wants only its own story.
        if (event && (event.event === "task" || event.event === "activation")) onEvent(event);
      });
    }
  };
  const attendance = watchAttendance(open, around);
  open();
  return () => {
    gone = true;
    attendance.stop();
    window.clearTimeout(retry);
    retry = undefined;
    source?.close();
    source = null;
  };
}

/** `openPageStream` for as long as the page that calls it shows `query`. */
export function usePageStream(query: string | null, onEvent: (event: LiveEvent) => void): void {
  const handler = useRef(onEvent);
  handler.current = onEvent;
  useEffect(() => {
    if (!query) return;
    return openPageStream(query, (event) => handler.current(event));
  }, [query]);
}
