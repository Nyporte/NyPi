// Where the composer speaks from, kept across restarts (decision D144). The draft (its words, its
// files, and the place) lives in the tab's `sessionStorage`, so a visit to another view or a reload
// keeps it; the place alone is also kept in `localStorage`, so NyPi.app or a tab opened afresh
// starts where the user last chose instead of at "不限位置". Inside a tab its own draft's place wins
// (two tabs may speak from two places); a tab with no draft yet takes the one last chosen anywhere.
import { parseDraft, serializeDraft, type Draft } from "./userAttachments";

/** What is used of a `Storage`, so tests can hand in a map. */
export type Store = Pick<Storage, "getItem" | "setItem" | "removeItem">;

export const DRAFT_KEY = "nypi.composer";
export const PLACE_KEY = "nypi.place";

export interface Place {
  device: string | null;
  folder: string;
}

/** A place as kept, or null when there is none (or it does not read). */
export function parsePlace(raw: string | null): Place | null {
  if (!raw) return null;
  try {
    const kept = JSON.parse(raw) as unknown;
    if (!kept || typeof kept !== "object") return null;
    const k = kept as Record<string, unknown>;
    const device = typeof k.device === "string" && k.device.trim() ? k.device : null;
    const folder = typeof k.folder === "string" ? k.folder : "";
    return device || folder.trim() ? { device, folder } : null;
  } catch {
    return null;
  }
}

/** Reads that a refusing store (private mode, a full disk) answers as nothing. */
function read(store: Store | null, key: string): string | null {
  try {
    return store?.getItem(key) ?? null;
  } catch {
    return null;
  }
}

/** The composer's draft as it opens: the tab's own when it has one, its place included; else empty,
 * at the place last chosen in any tab. */
export function loadDraft(session: Store | null, local: Store | null): Draft {
  const raw = read(session, DRAFT_KEY);
  const draft = parseDraft(raw);
  if (raw !== null) return draft;
  const place = parsePlace(read(local, PLACE_KEY));
  return place ? { ...draft, device: place.device, folder: place.folder } : draft;
}

/** Keeps the draft for the tab. A store that refuses is let be: the draft lives as long as the view. */
export function saveDraft(draft: Draft, session: Store | null): void {
  try {
    session?.setItem(DRAFT_KEY, serializeDraft(draft));
  } catch {
    // Storage refused (private mode).
  }
}

/** Keeps the place the user chose for the next tab or start; no place clears the one kept, so
 * "不限位置" is remembered too. Called when the user changes the place, never as a tab opens, so a
 * tab opening at its own place does not undo what was chosen in another. */
export function rememberPlace(place: Place, local: Store | null): void {
  try {
    const folder = place.folder.trim();
    if (place.device || folder) local?.setItem(PLACE_KEY, JSON.stringify({ device: place.device, folder }));
    else local?.removeItem(PLACE_KEY);
  } catch {
    // Storage refused: the place is kept for this tab only.
  }
}

/** The page's own stores, or null where the browser refuses them. */
export function pageStores(): { session: Store | null; local: Store | null } {
  const get = (which: "sessionStorage" | "localStorage"): Store | null => {
    try {
      return window[which];
    } catch {
      return null;
    }
  };
  return { session: get("sessionStorage"), local: get("localStorage") };
}
