// Keeping what did not change as the same objects when a whole list is sent again (a task's story
// every second while it runs), so memoized rows draw again only where something moved.

/** `next`, with each item equal to the one at its place in `prev` replaced by that one; `prev`
 * itself when nothing changed. Items are compared by their JSON. */
export function shareByJson<T>(prev: readonly T[] | undefined, next: T[]): T[] {
  if (!prev?.length) return next;
  let same = prev.length === next.length;
  const out = next.map((item, i) => {
    const old = prev[i];
    if (old !== undefined && JSON.stringify(old) === JSON.stringify(item)) return old;
    same = false;
    return item;
  });
  return same ? (prev as T[]) : out;
}
