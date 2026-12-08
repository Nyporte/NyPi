// Where a list was scrolled, kept for this browser tab's session (like a tab's address,
// `useRememberedTab`), so a phone coming back from a trace or a note finds its place again. One
// place per list: it comes back only to the list showing what it showed then (its `key`, the
// filters), never to another.
type Kept = Pick<Storage, "getItem" | "setItem">;

function session(): Kept | null {
  try {
    return window.sessionStorage;
  } catch {
    return null;
  }
}

const name = (list: string) => `nypi.scroll.${list}`;

/** Where `list` was left showing `key`, or null when it was left showing another (or never). */
export function recallScroll(list: string, key = "", kept: Kept | null = session()): number | null {
  try {
    const raw = kept?.getItem(name(list));
    if (!raw) return null;
    const at = JSON.parse(raw) as { key?: unknown; top?: unknown };
    return at.key === key && typeof at.top === "number" ? at.top : null;
  } catch {
    return null;
  }
}

/** `list`, showing `key`, is scrolled to `top`. */
export function keepScroll(list: string, top: number, key = "", kept: Kept | null = session()) {
  try {
    kept?.setItem(name(list), JSON.stringify({ key, top: Math.round(top) }));
  } catch {
    // Storage refused (a private window): the list simply opens at its top.
  }
}
