// Talking to `nypi board`: JSON reads, actions with the CSRF value, and what a locked board means.
import { useBoard } from "@/store";
import type { Action, ActionResult } from "./types";

export class Locked extends Error {}

export async function get<T>(path: string, signal?: AbortSignal): Promise<T> {
  const response = await fetch(path, { credentials: "same-origin", signal, headers: { accept: "application/json" } });
  if (response.status === 401) {
    // One refused read is not yet a locked board (a restart mid-request): the greeting decides.
    if (path !== "/api/hello") void confirmLocked();
    else useBoard.getState().setLocked(true);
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

let confirming: Promise<void> | null = null;

/** Ask the board who we are: a 401 there too means the page really is locked out. */
function confirmLocked(): Promise<void> {
  confirming ??= hello().finally(() => {
    confirming = null;
  });
  return confirming;
}

/** How long an action may take before the page says the board did not answer. */
const ACTION_MS = 20_000;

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

/** Send an action. The result shows as a toast unless `quiet` (a failure still shows) or `silent`
 * (nothing shows: a signal, like typing, that the user did not ask for); the promise says whether
 * it worked. */
export async function act(action: Action, opts: { quiet?: boolean; silent?: boolean; done?: string } = {}): Promise<ActionResult> {
  const board = useBoard.getState();
  if (!board.csrf) await hello();
  let [result, status] = await post(action);
  // A stale CSRF value (the board started again): the board answers 403, whatever its words. Learn
  // the new value and send the action again, once.
  if (status === CSRF_REFUSED) {
    await hello();
    [result] = await post(action);
  }
  if (!opts.silent && (!opts.quiet || !result.ok)) board.toast(result.ok, result.ok && opts.done ? opts.done : result.message || (result.ok ? "Done" : "That did not work"));
  return result;
}

/** The status the board refuses an action with when its CSRF value is not the board's now. */
const CSRF_REFUSED = 403;

/** Send an action once: what the board said, and its HTTP status (0 when it did not answer). */
async function post(action: Action): Promise<[ActionResult, number]> {
  const abort = new AbortController();
  const timer = window.setTimeout(() => abort.abort(), ACTION_MS);
  try {
    const response = await fetch("/api/action", {
      method: "POST",
      credentials: "same-origin",
      signal: abort.signal,
      headers: { "content-type": "application/json", "x-board-csrf": useBoard.getState().csrf },
      body: JSON.stringify(action),
    });
    if (response.status === 401) void confirmLocked();
    const body = (await response.json().catch(() => null)) as Partial<ActionResult> | null;
    const result = { ...body, ok: !!body?.ok && response.ok, message: body?.message ?? (response.ok ? "" : `${response.status} ${response.statusText}`) } as ActionResult;
    return [result, response.status];
  } catch (error) {
    const why = abort.signal.aborted ? `no answer in ${ACTION_MS / 1000} s` : error instanceof Error ? error.message : String(error);
    return [{ ok: false, message: `The board did not answer: ${why}` }, 0];
  } finally {
    window.clearTimeout(timer);
  }
}

export const enc = encodeURIComponent;
