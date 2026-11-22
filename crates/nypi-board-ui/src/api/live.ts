// The live stream: one EventSource for the whole session at the app's root (spec §4.1), feeding the
// store, and short-lived extra streams for one activation's or one task's page.
import { useEffect, useRef } from "react";
import { useBoard } from "@/store";
import { get, hello } from "./client";
import type { ChatView, LiveEvent, Now } from "./types";

const EVENTS = ["now", "task", "delta", "chat", "activation", "plane", "planeDelta", "planeTool", "planeEnd"] as const;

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
    default:
      break;
  }
}

export async function refresh(): Promise<void> {
  const board = useBoard.getState();
  const [now, chat] = await Promise.allSettled([get<Now>("/api/now"), get<ChatView>("/api/chat?limit=120")]);
  if (now.status === "fulfilled") board.setNow(now.value);
  if (chat.status === "fulfilled") board.setChat(chat.value);
}

/** The app's one stream. Returns how to close it (only when the page itself goes). */
export function openRootStream(): () => void {
  let source: EventSource | null = null;
  let retry: number | undefined;
  let closed = false;
  let opened = false;
  let backoff = 1000;

  const connect = () => {
    if (closed) return;
    source = new EventSource("/api/live?chat=1&watch=*");
    for (const name of EVENTS) {
      source.addEventListener(name, (e) => {
        const event = parse((e as MessageEvent).data);
        if (event) takeLive(event);
      });
    }
    source.onopen = () => {
      backoff = 1000;
      useBoard.getState().setConn("live");
      // A reconnect may have missed turns and steps: read them again.
      if (opened) void refresh();
      opened = true;
    };
    source.onerror = () => {
      useBoard.getState().setConn("down");
      // The browser retries by itself unless the answer was not a stream (a 401 after a restart).
      if (source && source.readyState === EventSource.CLOSED) {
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
    const source = new EventSource(`/api/live?${query}`);
    for (const name of EVENTS) {
      source.addEventListener(name, (e) => {
        const event = parse((e as MessageEvent).data);
        // The root stream already brings home-screen and plane events; this page wants its own.
        if (event && (event.event === "task" || event.event === "activation" || event.event === "delta")) {
          handler.current(event);
        }
      });
    }
    return () => source.close();
  }, [query]);
}
