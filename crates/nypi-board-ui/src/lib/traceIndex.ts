// The traces the page knows, kept current by the live stream (decision D122). A page reads the list
// of traces once (`/api/traces`, as it opens and again after the stream reconnected or missed some)
// and the stream's `traces` events then name only the traces that changed, each whole: one is put
// in by its id and its turns, in time that does not grow with the list, and a summary that did not
// change keeps its object, so only what shows the changed trace draws again. The index is changed
// in place and counted by `rev`; what draws from it depends on the count.
import type { TraceList, TraceSummary } from "@/api/types";
import { same } from "./share";

/** How many changes are remembered for a list that applies them later (the Traces page). */
export const CHANGES_KEPT = 500;
/** A change that stands for every trace: the list was read whole. */
const EVERY = "*";

export interface TraceIndex {
  byId: Map<string, TraceSummary>;
  /** Each turn's trace, by the turn's id: what the conversation's trace cards read. */
  byTurn: Map<string, TraceSummary>;
  /** Counts the changes; it moves once for each read or event that changed anything. */
  rev: number;
  /** The traces changed at each count, oldest first, at most `CHANGES_KEPT`. */
  changes: { rev: number; id: string }[];
}

export function emptyIndex(): TraceIndex {
  return { byId: new Map(), byTurn: new Map(), rev: 0, changes: [] };
}

/** Whether two summaries of a trace say the same: one summary's fields, not the list's. */
export function sameTrace(a: TraceSummary, b: TraceSummary): boolean {
  return same(a, b);
}

function forget(index: TraceIndex, was: TraceSummary): void {
  for (const turn of was.turnIds) if (index.byTurn.get(turn) === was) index.byTurn.delete(turn);
}

function note(index: TraceIndex, id: string): void {
  index.changes.push({ rev: index.rev, id });
  if (index.changes.length > CHANGES_KEPT) index.changes.splice(0, index.changes.length - CHANGES_KEPT);
}

/** Put one summary in; false when the index already says the same. */
function put(index: TraceIndex, trace: TraceSummary): boolean {
  const was = index.byId.get(trace.id);
  if (was && sameTrace(was, trace)) return false;
  if (was) forget(index, was);
  index.byId.set(trace.id, trace);
  for (const turn of trace.turnIds) index.byTurn.set(turn, trace);
  return true;
}

/** Changed traces from the stream, and those removed; whether anything changed. */
export function applyTraces(index: TraceIndex, traces: TraceSummary[], removed: string[] = []): boolean {
  const next = index.rev + 1;
  const changed: string[] = [];
  for (const trace of traces) if (put(index, trace)) changed.push(trace.id);
  for (const id of removed) {
    const was = index.byId.get(id);
    if (!was) continue;
    forget(index, was);
    index.byId.delete(id);
    changed.push(id);
  }
  if (!changed.length) return false;
  index.rev = next;
  for (const id of changed) note(index, id);
  return true;
}

/** The list as `/api/traces` answered it, put in whole: what the page shows from now on. */
export function loadTraces(index: TraceIndex, traces: TraceSummary[]): boolean {
  let changed = false;
  for (const trace of traces) changed = put(index, trace) || changed;
  if (!changed) return false;
  index.rev += 1;
  note(index, EVERY);
  return true;
}

/** The traces changed after count `since`, each once; null when some of them are no longer
 * remembered, or the whole list was read since: then a list read before must be read again. */
export function changesSince(index: TraceIndex, since: number): string[] | null {
  if (since >= index.rev) return [];
  const first = index.changes[0];
  if (!first || first.rev > since + 1) return null;
  const ids = new Set<string>();
  for (const change of index.changes) {
    if (change.rev <= since) continue;
    if (change.id === EVERY) return null;
    ids.add(change.id);
  }
  return [...ids];
}

/** The window, in hours, that holds every turn back to the one at `oldestAt` (24 without one). */
export function hoursBack(oldestAt: string | null, now: number): number {
  if (!oldestAt) return 24;
  const at = Date.parse(oldestAt);
  if (Number.isNaN(at)) return 24;
  return Math.min(720, Math.max(1, Math.ceil((now - at) / 3_600_000) + 1));
}

/** What the Traces page asked for, as far as a summary can answer it. */
export interface ListFilter {
  /** `anomaly=`: `running`, `error`, `retry`, `slow`, `low_cache`, `unchecked`, or "". */
  anomaly: string;
  /** `origin=`: `user`, `autonomous`, or "". */
  origin: string;
  /** `q=`: words the board matches against every span's label, which a summary does not carry. */
  q: string;
  hours: number;
}

/** Whether `trace` answers the filter as the board's `TraceQuery::admits` does, except for the
 * words; `now` in ms. */
export function admits(trace: TraceSummary, filter: ListFilter, now: number): boolean {
  const origin = !filter.origin || (filter.origin === "autonomous" ? trace.origin !== "user" : trace.origin === filter.origin);
  const end = Date.parse(trace.startedAt) + trace.durationMs;
  const inWindow = Number.isNaN(end) || end >= now - filter.hours * 3_600_000;
  return origin && inWindow && anomalyOf(trace, filter.anomaly);
}

function anomalyOf(trace: TraceSummary, anomaly: string): boolean {
  switch (anomaly) {
    case "error":
      return trace.hasError || trace.status === "error";
    case "retry":
      return trace.hasRetry;
    case "slow":
      return trace.slow;
    case "low_cache":
    case "lowCache":
      return trace.cacheHitPct != null && trace.cacheHitPct < 50;
    case "unchecked":
      return trace.uncheckedChange;
    case "running":
      return trace.status === "running";
    default:
      return true;
  }
}

/** A list the board answered, with the index's changes after `since` laid over it: a trace it
 * shows takes its new summary or leaves when it no longer answers the filter, and a new one that
 * answers it is put in its place by time. `refetch` when the list must be read again instead
 * (changes forgotten, or a new trace the words may or may not match). The same list when nothing
 * in it changed. */
export function applyToList(list: TraceList, index: TraceIndex, since: number, filter: ListFilter, now: number): { list: TraceList; refetch: boolean } {
  const ids = changesSince(index, since);
  if (ids === null) return { list, refetch: true };
  if (!ids.length) return { list, refetch: false };
  let traces: TraceSummary[] | null = null;
  let total = list.total;
  let refetch = false;
  const edit = () => (traces ??= list.traces.slice());
  for (const id of ids) {
    const trace = index.byId.get(id);
    const current = traces ?? list.traces;
    const at = current.findIndex((t) => t.id === id);
    if (at >= 0) {
      if (trace && current[at] === trace) continue;
      if (trace && admits(trace, filter, now)) edit()[at] = trace;
      else {
        edit().splice(at, 1);
        total = Math.max(0, total - 1);
      }
      continue;
    }
    if (!trace || !admits(trace, filter, now)) continue;
    if (filter.q) {
      refetch = true;
      continue;
    }
    const editing = edit();
    const place = editing.findIndex((t) => t.startedAt < trace.startedAt);
    editing.splice(place < 0 ? editing.length : place, 0, trace);
    total += 1;
  }
  return { list: traces ? { traces, total } : list, refetch };
}
