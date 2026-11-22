// How numbers, times, and money read on the board: one place, so every view agrees.

/** Money, with as many decimals as a small sum needs to say something. */
export function cost(dollars: number | null | undefined): string {
  const d = Math.max(0, dollars ?? 0);
  if (d === 0) return "$0";
  if (d < 0.01) return `$${d.toFixed(4)}`;
  if (d < 1) return `$${d.toFixed(3)}`;
  if (d < 1000) return `$${d.toFixed(2)}`;
  return `$${Math.round(d).toLocaleString("en-US")}`;
}

/** A token count: 980, 12.4k, 1.2M. */
export function tokens(n: number | null | undefined): string {
  const v = Math.max(0, n ?? 0);
  if (v < 1000) return String(Math.round(v));
  if (v < 10_000) return `${(v / 1000).toFixed(1)}k`;
  if (v < 1_000_000) return `${Math.round(v / 1000)}k`;
  if (v < 10_000_000) return `${(v / 1_000_000).toFixed(1)}M`;
  return `${Math.round(v / 1_000_000)}M`;
}

/** A cache hit percentage, or a dash when nothing was read in. */
export function pct(p: number | null | undefined, digits = 0): string {
  if (p === null || p === undefined || Number.isNaN(p)) return "—";
  return `${p.toFixed(digits)}%`;
}

/** `cache_read / (input + cache_read)`, as Usage::cache_hit_pct does. */
export function cacheHit(input: number, cacheRead: number): number | null {
  const all = input + cacheRead;
  return all > 0 ? (cacheRead * 100) / all : null;
}

/** A duration: 18 ms, 4.2 s, 3 m 20 s, 2 h 5 m, 3 d 4 h. */
export function duration(ms: number | null | undefined): string {
  if (ms === null || ms === undefined) return "—";
  const v = Math.max(0, ms);
  if (v < 1000) return `${Math.round(v)} ms`;
  if (v < 10_000) return `${(v / 1000).toFixed(1)} s`;
  const s = Math.round(v / 1000);
  if (s < 60) return `${s} s`;
  const m = Math.floor(s / 60);
  if (m < 60) return s % 60 ? `${m} m ${s % 60} s` : `${m} m`;
  const h = Math.floor(m / 60);
  if (h < 24) return m % 60 ? `${h} h ${m % 60} m` : `${h} h`;
  const d = Math.floor(h / 24);
  return h % 24 ? `${d} d ${h % 24} h` : `${d} d`;
}

/** A short duration for tight places: 18ms, 4.2s, 3m, 2h. */
export function durationShort(ms: number): string {
  if (ms < 1000) return `${Math.round(ms)}ms`;
  if (ms < 60_000) return `${(ms / 1000).toFixed(ms < 10_000 ? 1 : 0)}s`;
  if (ms < 3_600_000) return `${Math.round(ms / 60_000)}m`;
  if (ms < 86_400_000) return `${(ms / 3_600_000).toFixed(ms < 36_000_000 ? 1 : 0)}h`;
  return `${Math.round(ms / 86_400_000)}d`;
}

function toDate(at: string | Date): Date {
  return at instanceof Date ? at : new Date(at);
}

/** How long ago: just now, 4 min ago, 3 h ago, yesterday, Mon 12, Nov 3. */
export function ago(at: string | null | undefined, now: number = Date.now()): string {
  if (!at) return "—";
  const t = toDate(at).getTime();
  if (Number.isNaN(t)) return "—";
  const s = Math.round((now - t) / 1000);
  if (s < 0) return until(at, now);
  if (s < 45) return "just now";
  if (s < 3600) return `${Math.max(1, Math.round(s / 60))} min ago`;
  if (s < 86_400) return `${Math.round(s / 3600)} h ago`;
  if (s < 172_800) return "yesterday";
  return shortDate(at, now);
}

/** How long until: in 4 min, in 3 h, tomorrow 09:00. */
export function until(at: string | null | undefined, now: number = Date.now()): string {
  if (!at) return "—";
  const t = toDate(at).getTime();
  const s = Math.round((t - now) / 1000);
  if (s <= 0) return "now";
  if (s < 3600) return `in ${Math.max(1, Math.round(s / 60))} min`;
  if (s < 86_400) return `in ${Math.round(s / 3600)} h`;
  return `${shortDate(at, now)}, ${clock(at)}`;
}

/** A nearby day by its weekday (Tue 17), a farther one by its date (31 Dec). */
export function shortDate(at: string | Date, now: number = Date.now()): string {
  const d = toDate(at);
  const near = Math.abs(d.getTime() - now) < 6 * 86_400_000;
  return near
    ? `${d.toLocaleDateString("en-GB", { weekday: "short" })} ${d.getDate()}`
    : d.toLocaleDateString("en-GB", { day: "numeric", month: "short", year: d.getFullYear() === new Date(now).getFullYear() ? undefined : "numeric" });
}

/** The time of day, 24-hour: 14:05. */
export function clock(at: string | null | undefined): string {
  if (!at) return "";
  const d = toDate(at);
  if (Number.isNaN(d.getTime())) return "";
  return d.toLocaleTimeString("en-GB", { hour: "2-digit", minute: "2-digit" });
}

/** A date and time for a heading: Sat 22 Nov, 14:05. */
export function stamp(at: string | null | undefined): string {
  if (!at) return "—";
  const d = toDate(at);
  if (Number.isNaN(d.getTime())) return "—";
  return `${d.toLocaleDateString("en-GB", { weekday: "short", day: "numeric", month: "short" })}, ${clock(at)}`;
}

/** The day a conversation divider shows: Today, Yesterday, Thursday 20 November. */
export function dayLabel(at: string, now: number = Date.now()): string {
  const d = toDate(at);
  const start = (x: Date) => new Date(x.getFullYear(), x.getMonth(), x.getDate()).getTime();
  const days = Math.round((start(new Date(now)) - start(d)) / 86_400_000);
  if (days === 0) return "Today";
  if (days === 1) return "Yesterday";
  return d.toLocaleDateString("en-GB", { weekday: "long", day: "numeric", month: "long" });
}

/** The model's own name without its provider: `anthropic/claude-x` reads `claude-x`. */
export function shortModel(model: string | null | undefined): string {
  if (!model) return "";
  const i = model.lastIndexOf("/");
  return i >= 0 ? model.slice(i + 1) : model;
}

export function plural(n: number, one: string, many = `${one}s`): string {
  return `${n} ${n === 1 ? one : many}`;
}

export function capitalize(text: string): string {
  return text ? text[0].toUpperCase() + text.slice(1) : text;
}

/** `P0 User` → `P0`; a bare `P1` stays. */
export function priorityCode(priority: string): string {
  const m = /^P\d/.exec(priority.trim());
  return m ? m[0] : priority;
}

/** A context window's fill, 0 to 1. */
export function fill(used: number, window: number): number {
  if (!window) return 0;
  return Math.min(1, Math.max(0, used / window));
}

/** The end of a long text, marked as cut when it is. */
export function tailOf(text: string, chars: number): string {
  return text.length > chars ? `…${text.slice(-chars).replace(/^\S*\s/, "")}` : text;
}
