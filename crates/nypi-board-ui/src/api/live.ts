// The live stream: one EventSource for the whole session at the app's root (spec §4.1), feeding the
// store, and short-lived extra streams for one activation's or one task's page. Out of sight for a
// while, each is opened again with `passive=1` (lib/attendance), so it does not keep the hub from
// sending its notices; in sight again, it is opened again as a viewer.
import { useEffect, useRef } from "react";
import { liveAddress, watchAttendance } from "@/lib/attendance";
import { useBoard } from "@/store";
import { enc, get, hello } from "./client";
import type { LiveEvent, Now, PlaneLive, TaskDetail } from "./types";

/** Every server-sent event name the board uses, one per `LiveEvent` (src/api/contract.test.ts
 * holds the two together). */
export const EVENTS = ["now", "task", "chat", "chatTurns", "activation", "plane", "planeDelta", "planeTool", "planeEnd", "traces"] as const satisfies readonly LiveEvent["event"][];

/** Events that arrived since the last frame, taken in together: React draws once per frame, not
 * once per piece of a reply. */
let queued: LiveEvent[] = [];
let waiting = false;

function enqueue(event: LiveEvent): void {
  queued.push(event);
  if (waiting) return;
  waiting = true;
  let frame = 0;
  let timer = 0;
  const flush = () => {
    if (!waiting) return;
    waiting = false;
    cancelAnimationFrame(frame);
    window.clearTimeout(timer);
    const events = queued;
    queued = [];
    for (const e of events) takeLive(e);
  };
  // The next frame, or a timer if frames do not come: a hidden tab gets none, and a window that
  // is covered may get them only now and then while the page still counts as visible.
  if (!document.hidden) frame = requestAnimationFrame(flush);
  timer = window.setTimeout(flush, document.hidden ? 250 : 100);
}

/** The reads under way that bring flights again whole, by what they read. */
const resyncing = new Set<string>();

/** Read `live` again whole after a piece of it went missing, one read at a time for each source.
 * The held flight stays as it stood meanwhile (true, only behind): the pieces after the gap are not
 * joined to it, and the whole flight read replaces it, as it is further on (`acceptSnapshot`).
 * - Chat and the Principal: `/api/now`, which (unlike the stream's `now`) carries their flights whole.
 * - A worker: its task's page, `/api/task/<taskId>`, whose `flight` is whole (`/api/now` carries
 *   no worker's). A worker's flight that names no task (a board before D127) cannot be read
 *   again: it is dropped, and the run's next whole `plane` event brings it back. */
export function recoverFlight(live: PlaneLive): void {
  const board = useBoard.getState();
  if (live.plane === "worker" && !live.taskId) {
    board.endPlane("worker", live.id);
    return;
  }
  const source = live.plane === "worker" ? `/api/task/${enc(live.taskId!)}` : "/api/now";
  if (resyncing.has(source)) return;
  resyncing.add(source);
  window.setTimeout(() => {
    const read: Promise<(PlaneLive | null | undefined)[]> =
      live.plane === "worker"
        ? get<TaskDetail>(source).then((task) => [task.flight])
        : get<Now>(source).then((now) => [now.planes?.chat.live, now.planes?.principal.live]);
    void read
      .then((flights) => {
        for (const flight of flights) if (flight) useBoard.getState().takePlane(flight);
      })
      .catch(() => {})
      .finally(() => {
        resyncing.delete(source);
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
      board.takeChatTurns(event.turns);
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
      board.endPlane(event.plane, event.id);
      break;
    case "traces":
      board.takeTraces(event.traces, event.removed ?? [], event.resync ?? false);
      break;
    default:
      break;
  }
}

/** The app's one stream. Returns how to close it (only when the page itself goes). */
export function openRootStream(): () => void {
  let source: EventSource | null = null;
  let retry: number | undefined;
  let closed = false;
  let backoff = 1000;

  // Still the one stream: the old one is closed before the new one opens, and the new one opens
  // with the home screen, the flights, and the conversation, and reads the traces again (onopen).
  const attendance = watchAttendance(() => {
    window.clearTimeout(retry);
    source?.close();
    source = null;
    connect();
  });

  const connect = () => {
    if (closed) return;
    // `traces=1`: the traces that changed, so no view reads the list again to follow them (D122).
    source = new EventSource(liveAddress("chat=1&watch=*&traces=1", attendance.opening()));
    for (const name of EVENTS) {
      source.addEventListener(name, (e) => {
        const event = parse((e as MessageEvent).data);
        if (event) enqueue(event);
      });
    }
    source.onopen = () => {
      backoff = 1000;
      useBoard.getState().setConn("live");
      // The stream sends the home screen, the flights, and the conversation as it opens: a
      // reconnect needs no second read racing it. The traces it does not send whole: what shows
      // them reads them once more, since changes may have gone by while it was away.
      useBoard.getState().resyncTraces();
    };
    source.onerror = () => {
      useBoard.getState().setConn("down");
      // The browser retries by itself unless the answer was not a stream (a 401 after a restart).
      // Its retry keeps the address it has: an active one, out of sight, is retried here, passive.
      const hiddenActive = source !== null && !attendance.current() && attendance.opening();
      if (source && (source.readyState === EventSource.CLOSED || hiddenActive)) {
        source.close();
        source = null;
        retry = window.setTimeout(async () => {
          await hello();
          connect();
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
  };
}

/** An extra stream for one page (`activation=<id>`, `task=<id>`), closed when the page goes. */
export function usePageStream(query: string | null, onEvent: (event: LiveEvent) => void): void {
  const handler = useRef(onEvent);
  handler.current = onEvent;
  useEffect(() => {
    if (!query) return;
    let source: EventSource | null = null;
    // Opened again, passive or not, as the page goes out of sight and comes back (lib/attendance).
    const open = () => {
      source?.close();
      const opened = new EventSource(liveAddress(query, attendance.opening()));
      source = opened;
      // The browser's own retry keeps the address: an active one, out of sight, opens passive.
      opened.onerror = () => {
        if (opened.readyState !== EventSource.CLOSED && !attendance.current() && attendance.opening()) {
          window.setTimeout(() => source === opened && open(), 1000);
        }
      };
      for (const name of EVENTS) {
        opened.addEventListener(name, (e) => {
          const event = parse((e as MessageEvent).data);
          // The root stream brings the home screen and every flight (a worker's too, decision
          // D127); this page wants only its own story.
          if (event && (event.event === "task" || event.event === "activation")) {
            handler.current(event);
          }
        });
      }
    };
    const attendance = watchAttendance(open);
    open();
    return () => {
      attendance.stop();
      source?.close();
    };
  }, [query]);
}
