// Talking to `nypi board`: JSON reads, actions and uploads with the CSRF value, and what a locked board means.
import { outcomeWords } from "@/lib/words";
import { useBoard } from "@/store";
import type { Action, ActionResult, Outcome, UserAttachment } from "./types";

export class Locked extends Error {}

export async function get<T>(path: string, signal?: AbortSignal): Promise<T> {
  // Model discovery opens local processes. Its custom header requires a same-origin script.
  const headers = new Headers({ accept: "application/json" });
  if (path === "/api/settings/runners") headers.set("x-nypi-probe", "models");
  const response = await fetch(path, { credentials: "same-origin", signal, headers });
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
  let posted = await post(action);
  // A stale CSRF value (the board started again): the board answers 403, whatever its outcome.
  // Learn the new value and send the action again, once.
  if (posted.status === CSRF_REFUSED) {
    await hello();
    posted = await post(action);
  }
  const { result, unheard } = posted;
  if (!opts.silent && (!opts.quiet || !result.ok)) {
    const text = result.ok && opts.done ? opts.done : (unheard ?? outcomeWords(result.outcome));
    board.toast(result.ok, text, result.detail);
  }
  return result;
}

/** An action as it was sent: what the board answered, its HTTP status (0 when it did not answer),
 * and, when no answer could be read, the page's own words for that. */
interface Posted {
  result: ActionResult;
  status: number;
  unheard?: string;
}

/** What an action came to when the board's answer could not be read. */
const UNREAD: Outcome = { code: "failed" };

/** The status the board refuses an action with when its CSRF value is not the board's now. */
const CSRF_REFUSED = 403;

/** Send an action once. */
async function post(action: Action): Promise<Posted> {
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
    if (!body?.outcome) {
      const result = { ok: false, outcome: UNREAD, detail: `${response.status} ${response.statusText}`.trim() };
      return { result, status: response.status, unheard: "看板的回答无法识别" };
    }
    const result = { ok: !!body.ok && response.ok, outcome: body.outcome, detail: body.detail ?? "" };
    return { result, status: response.status };
  } catch (error) {
    const why = abort.signal.aborted ? `no answer in ${ACTION_MS / 1000} s` : error instanceof Error ? error.message : String(error);
    return { result: { ok: false, outcome: UNREAD, detail: why }, status: 0, unheard: "看板无响应" };
  } finally {
    window.clearTimeout(timer);
  }
}

export const enc = encodeURIComponent;

/** How long one file's upload may take before the page gives up on it (20 MB on a slow link). */
const UPLOAD_MS = 120_000;

/** What became of an upload: the board's record of the file, or why not, in the page's words and
 * with what NyPi said beside them (`aborted` when the page itself stopped it, which needs no word
 * to the user). */
export type UploadResult = { ok: true; attachment: UserAttachment } | { ok: false; aborted: boolean; message: string; detail?: string };

/** Upload one file for a message (decision D141): its bytes as the body, with the CSRF value, as an
 * action is sent. The board answers what the bytes are; the name is only what the user calls it. */
export async function uploadAttachment(file: Blob, name: string, signal?: AbortSignal): Promise<UploadResult> {
  if (!useBoard.getState().csrf) await hello();
  let [result, status] = await upload(file, name, signal);
  // A stale CSRF value: learn the board's value now and send it again, once (as `act` does).
  if (status === CSRF_REFUSED && !signal?.aborted) {
    await hello();
    [result] = await upload(file, name, signal);
  }
  return result;
}

/** One upload: what came of it, and the board's status (0 when it did not answer). */
async function upload(file: Blob, name: string, signal?: AbortSignal): Promise<[UploadResult, number]> {
  const abort = new AbortController();
  let timedOut = false;
  const timer = window.setTimeout(() => {
    timedOut = true;
    abort.abort();
  }, UPLOAD_MS);
  const stop = () => abort.abort();
  if (signal?.aborted) abort.abort();
  signal?.addEventListener("abort", stop);
  try {
    const response = await fetch(`/api/attachments?name=${enc(name)}`, {
      method: "POST",
      credentials: "same-origin",
      signal: abort.signal,
      headers: { "x-board-csrf": useBoard.getState().csrf },
      body: file,
    });
    if (response.status === 401) void confirmLocked();
    const body = (await response.json().catch(() => null)) as (Partial<UserAttachment> & Partial<ActionResult>) | null;
    if (response.ok && body && typeof body.path === "string" && typeof body.name === "string" && typeof body.mimeType === "string" && typeof body.bytes === "number") {
      return [{ ok: true, attachment: { path: body.path, name: body.name, mimeType: body.mimeType, bytes: body.bytes } }, response.status];
    }
    const detail = body?.detail || undefined;
    return [{ ok: false, aborted: false, message: uploadRefusal(response.status, body?.outcome), detail }, response.status];
  } catch (error) {
    if (signal?.aborted) return [{ ok: false, aborted: true, message: "已取消" }, 0];
    const why = timedOut ? `${UPLOAD_MS / 1000} 秒内未传完` : error instanceof Error ? error.message : String(error);
    return [{ ok: false, aborted: false, message: `上传失败：${why}` }, 0];
  } finally {
    window.clearTimeout(timer);
    signal?.removeEventListener("abort", stop);
  }
}

/** The page's words for an upload the board refused: its outcome, or, where the board gave none
 * (a locked board, an answer that does not read, a proxy's error), its status. */
export function uploadRefusal(status: number, outcome?: Outcome): string {
  if (outcome) return outcomeWords(outcome);
  switch (status) {
    case 200:
      return "上传失败：看板的回答无法识别";
    case 401:
      return "看板已锁定，请重新登录后再附加";
    default:
      return `上传失败：HTTP ${status}`;
  }
}
