// A long list drawn only where it can be seen (PERF-9): its rows are of a few kinds, each kind one
// height (measured from a row drawn, until then an estimate), so where every row stands is known
// without drawing it. Only the rows near the visible part of the scroller are drawn, between two
// spacers that keep the list as tall as it is whole, so the scroll bar, a scroll position kept for
// the list (`keepScroll`), and a row led to by its index (`topToShow`) all stand where they would.
// No dependency: the scroller's scroll and size are watched here.
import { type RefObject, useCallback, useLayoutEffect, useMemo, useRef, useState } from "react";

/** The rows to draw, `start` up to (not including) `end`, and the room the rows before and after
 * them take, in pixels. */
export interface WindowSpan {
  start: number;
  end: number;
  before: number;
  after: number;
}

/** Where each row starts, from the list's top, and (last) the list's height. */
export function offsetsOf(heights: readonly number[]): number[] {
  const offsets = new Array<number>(heights.length + 1);
  offsets[0] = 0;
  for (let i = 0; i < heights.length; i++) offsets[i + 1] = offsets[i] + heights[i];
  return offsets;
}

/** The first row whose bottom is below `y`. */
function firstBelow(offsets: readonly number[], y: number): number {
  let lo = 0;
  let hi = offsets.length - 1;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (offsets[mid + 1] > y) hi = mid;
    else lo = mid + 1;
  }
  return lo;
}

/** The rows that meet the part of the list from `top` for `height` pixels, with `overscan` pixels
 * more above and below, so a quick scroll finds rows already drawn. */
export function windowOf(offsets: readonly number[], top: number, height: number, overscan: number): WindowSpan {
  const count = offsets.length - 1;
  const total = offsets[count] ?? 0;
  if (count <= 0) return { start: 0, end: 0, before: 0, after: 0 };
  const from = Math.max(0, top - overscan);
  const to = Math.max(from, top + height + overscan);
  const start = Math.min(count - 1, firstBelow(offsets, from));
  let end = start;
  while (end < count && offsets[end] < to) end += 1;
  end = Math.max(end, start + 1);
  return { start, end, before: offsets[start], after: total - offsets[end] };
}

/** Where the list's view must start for row `index` to be seen whole, its nearest edge to the view's,
 * or null when it is seen already (`scrollIntoView({ block: "nearest" })`, for a row not drawn). */
export function topToShow(offsets: readonly number[], index: number, top: number, height: number): number | null {
  if (index < 0 || index >= offsets.length - 1) return null;
  const rowTop = offsets[index];
  const rowBottom = offsets[index + 1];
  if (rowTop >= top && rowBottom <= top + height) return null;
  return rowTop < top || rowBottom - rowTop > height ? rowTop : rowBottom - height;
}

/** The kinds of row a list draws, each with its height before one is measured. */
export type Estimates<K extends string> = Record<K, number>;

/** What a page sets on a drawn row (`data-row-kind="<kind>"`) so its kind's height is measured
 * from it. A row's height is its whole box: rows keep no margins between them. */
const ROW_KIND = "data-row-kind";

/** The view of the scroller as the list sees it: from the list's own top. */
interface View {
  top: number;
  height: number;
}

/** The kinds drawn in rows `start` up to `end` whose height is not yet measured (`checked` holds
 * those that are), each once, in the order first drawn. Nothing is read of the page: a list whose
 * kinds are all measured asks for nothing more as it scrolls. */
export function kindsToMeasure<K extends string>(kinds: readonly K[], start: number, end: number, checked: ReadonlySet<K>): K[] {
  const out: K[] = [];
  for (let i = Math.max(0, start); i < Math.min(end, kinds.length); i++) {
    const kind = kinds[i];
    if (!checked.has(kind) && !out.includes(kind)) out.push(kind);
  }
  return out;
}

/** A list windowed in `scroller`: `list` is the element its rows (and the spacers) are drawn in,
 * `kinds` each row's kind. Off (`enabled` false, as while the scroller is not mounted), every row is
 * drawn and nothing is watched; on, the scroller is watched from the render that turns it on. The
 * first view, before the scroller is measured, is the top of the list as tall as `firstHeight`.
 * `sync` reads the view at once, for a page that has just set the scroller's `scrollTop` in a layout
 * effect, so the rows there are drawn before the browser paints. */
export function useWindow<K extends string>({
  scroller,
  list,
  kinds,
  estimates,
  enabled,
  overscan = 800,
  firstHeight = 1200,
}: {
  scroller: RefObject<HTMLElement>;
  list: RefObject<HTMLElement>;
  kinds: readonly K[];
  estimates: Estimates<K>;
  enabled: boolean;
  overscan?: number;
  firstHeight?: number;
}): { span: WindowSpan; offsets: number[]; listTop: () => number; sync: () => void } {
  const [measured, setMeasured] = useState<Partial<Record<K, number>>>({});
  const [view, setView] = useState<View>({ top: 0, height: firstHeight });
  // The kinds measured at the scroller's present width: a new width (or the list turned on again)
  // empties it, and each kind is measured again from its next row drawn, its last height standing
  // until then so nothing jumps.
  const checked = useRef(new Set<K>());
  const [widthChanges, setWidthChanges] = useState(0);
  const distinct = useMemo(() => [...new Set(kinds)], [kinds]);
  const offsets = useMemo(() => offsetsOf(kinds.map((kind) => measured[kind] ?? estimates[kind])), [kinds, measured, estimates]);
  const listTop = useRef<() => number>(() => 0);
  listTop.current = () => {
    const box = scroller.current;
    const el = list.current;
    if (!box || !el) return 0;
    return el.getBoundingClientRect().top - box.getBoundingClientRect().top + box.scrollTop;
  };
  const readNow = useRef<() => void>(() => {});

  // Where the list stands in the scroller and how much of it shows, read as it scrolls and as it
  // changes size, at most once a frame.
  useLayoutEffect(() => {
    const box = scroller.current;
    if (!enabled || !box) return;
    let width = box.clientWidth;
    checked.current.clear();
    let frame = 0;
    const read = () => {
      const next = { top: box.scrollTop - listTop.current(), height: box.clientHeight };
      setView((was) => (Math.abs(was.top - next.top) < 1 && was.height === next.height ? was : next));
    };
    const onFrame = () => {
      frame = 0;
      read();
    };
    const soon = () => {
      if (!frame) frame = requestAnimationFrame(onFrame);
    };
    const resized = (entries: ResizeObserverEntry[]) => {
      // The observer gives the new width without a read of the page's layout.
      const now = entries[entries.length - 1]?.contentRect.width ?? width;
      if (Math.abs(now - width) >= 0.5) {
        width = now;
        checked.current.clear();
        setWidthChanges((n) => n + 1);
      }
      soon();
    };
    read();
    readNow.current = read;
    box.addEventListener("scroll", soon, { passive: true });
    const observer = new ResizeObserver(resized);
    observer.observe(box);
    return () => {
      if (frame) cancelAnimationFrame(frame);
      readNow.current = () => {};
      box.removeEventListener("scroll", soon);
      observer.disconnect();
    };
  }, [enabled, scroller]);

  const span = useMemo(() => (enabled ? windowOf(offsets, view.top, view.height, overscan) : { start: 0, end: kinds.length, before: 0, after: 0 }), [enabled, offsets, view, overscan, kinds.length]);

  // Each kind's height, from a row of it drawn: an estimate (or the height at another width) stands
  // only until then. Once every kind is measured, scrolling reads nothing here.
  useLayoutEffect(() => {
    const el = list.current;
    if (!enabled || !el || checked.current.size >= distinct.length) return;
    let changed: Partial<Record<K, number>> | null = null;
    for (const kind of kindsToMeasure(kinds, span.start, span.end, checked.current)) {
      const row = el.querySelector<HTMLElement>(`[${ROW_KIND}="${kind}"]`);
      const height = row?.offsetHeight ?? 0;
      if (height <= 0) continue;
      checked.current.add(kind);
      if (Math.abs(height - (measured[kind] ?? -1)) >= 0.5) (changed ??= { ...measured })[kind] = height;
    }
    if (changed) setMeasured(changed);
  }, [enabled, list, kinds, distinct, span.start, span.end, measured, widthChanges]);

  const sync = useCallback(() => readNow.current(), []);
  return { span, offsets, listTop: () => listTop.current(), sync };
}
