// Talking to `nypi board`: JSON reads, actions with the CSRF value, and what a locked board means.
import { useBoard } from "@/store";
import type { Action, ActionResult } from "./types";

export class Locked extends Error {}

export async function get<T>(path: string, signal?: AbortSignal): Promise<T> {
  const response = await fetch(path, { credentials: "same-origin", signal, headers: { accept: "application/json" } });
  if (response.status === 401) {
    useBoard.getState().setLocked(true);
    throw new Locked("locked");
  }
  if (!response.ok) {
    let detail = response.statusText;
    try {
      const body = (await response.json()) as { error?: string };
      if (body.error) detail = body.error;
    } catch {
      // Not JSON: the status says enough.
    }
    throw new Error(`${response.status} ${detail}`.trim());
  }
  return (await response.json()) as T;
}

/** Learn the CSRF value actions must carry. */
export async function hello(): Promise<void> {
  try {
    const { csrf } = await get<{ csrf: string }>("/api/hello");
    useBoard.getState().setCsrf(csrf ?? "");
    useBoard.getState().setLocked(false);
  } catch {
    // The stream's reconnect asks again.
  }
}

/** Send an action. The result shows as a toast unless `quiet`; the promise says whether it worked. */
export async function act(action: Action, opts: { quiet?: boolean; done?: string } = {}): Promise<ActionResult> {
  const board = useBoard.getState();
  if (!board.csrf) await hello();
  let result: ActionResult;
  try {
    const response = await fetch("/api/action", {
      method: "POST",
      credentials: "same-origin",
      headers: { "content-type": "application/json", "x-board-csrf": useBoard.getState().csrf },
      body: JSON.stringify(action),
    });
    if (response.status === 401) board.setLocked(true);
    result = (await response.json()) as ActionResult;
  } catch (error) {
    result = { ok: false, message: `The board did not answer: ${error instanceof Error ? error.message : error}` };
  }
  // A stale CSRF value (the board restarted) is fixed by asking again.
  if (!result.ok && result.message.startsWith("Reload")) void hello();
  if (!opts.quiet || !result.ok) board.toast(result.ok, result.ok && opts.done ? opts.done : result.message || (result.ok ? "Done" : "That did not work"));
  return result;
}

export const enc = encodeURIComponent;
