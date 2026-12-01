// Keeping what did not change as the same objects when a whole value is sent again (a task's story
// every second while it runs, the home screen's processes and inbox, the conversation after the
// stream reconnected), so memoized rows draw again only where something moved.
//
// Values are compared field by field (`same`), stopping at the first difference and building
// nothing: a serialized copy of each side, as before, cost two strings per item per message.

/** Whether two values read from the board's JSON say the same: equal scalars, arrays of the same
 * items in order, and objects with the same keys holding the same values. */
export function same(a: unknown, b: unknown): boolean {
  if (Object.is(a, b)) return true;
  if (typeof a !== "object" || typeof b !== "object" || a === null || b === null) return false;
  if (Array.isArray(a)) {
    if (!Array.isArray(b) || a.length !== b.length) return false;
    for (let i = 0; i < a.length; i += 1) if (!same(a[i], b[i])) return false;
    return true;
  }
  if (Array.isArray(b)) return false;
  const left = a as Record<string, unknown>;
  const right = b as Record<string, unknown>;
  let count = 0;
  for (const key in left) {
    if (!Object.prototype.hasOwnProperty.call(left, key)) continue;
    // A field the board leaves out (`skip_serializing_if`) reads the same as one it sends empty.
    if (left[key] === undefined) continue;
    count += 1;
    if (!same(left[key], right[key])) return false;
  }
  for (const key in right) {
    if (Object.prototype.hasOwnProperty.call(right, key) && right[key] !== undefined) count -= 1;
  }
  return count === 0;
}

/** `next`, with each item equal to the one at its place in `prev` replaced by that one; `prev`
 * itself when nothing changed. */
export function shareList<T>(prev: readonly T[] | undefined, next: T[]): T[] {
  if (!prev?.length) return next;
  let unchanged = prev.length === next.length;
  const out = next.map((item, i) => {
    const old = prev[i];
    if (old !== undefined && same(old, item)) return old;
    unchanged = false;
    return item;
  });
  return unchanged ? (prev as T[]) : out;
}

/** `next`, with each item equal to the one of the same id in `prev` replaced by that one; `prev`
 * itself when nothing changed. For lists whose items move (processes start and stop). */
export function shareById<T>(prev: readonly T[] | undefined, next: T[], id: (item: T) => string): T[] {
  if (!prev?.length) return next;
  const held = new Map<string, T>();
  for (const item of prev) held.set(id(item), item);
  let unchanged = prev.length === next.length;
  const out = next.map((item, i) => {
    const old = held.get(id(item));
    if (old !== undefined && same(old, item)) {
      if (prev[i] !== old) unchanged = false;
      return old;
    }
    unchanged = false;
    return item;
  });
  return unchanged ? (prev as T[]) : out;
}
