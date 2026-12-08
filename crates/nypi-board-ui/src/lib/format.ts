// How numbers, times, and money read on the board: one place, so every view agrees.
import type { Usage } from "@/api/types";

/** Money: below a dollar, two significant digits with trailing zeros trimmed ($0.004, $0.05,
 * $0.36); from a dollar, cents ($1.20); from a thousand, whole dollars ($1,520). */
export function cost(dollars: number | null | undefined): string {
  const d = Math.max(0, dollars ?? 0);
  if (d === 0) return "$0";
  if (d < 0.0001) return "<$0.0001";
  if (d < 1) {
    const two = Number(d.toPrecision(2));
    // 0.996 rounds up to a dollar: then it reads in cents.
    if (two < 1) return `$${trimZeros(two.toFixed(1 - Math.floor(Math.log10(two))))}`;
  }
  if (d < 999.995) return `$${d.toFixed(2)}`;
  return `$${Math.round(d).toLocaleString("en-US")}`;
}

function trimZeros(fixed: string): string {
  return fixed.includes(".") ? fixed.replace(/0+$/, "").replace(/\.$/, "") : fixed;
}

/** An axis label in dollars, with as many decimals as the step between ticks needs, so every tick
 * of one axis shows the same number of them ($0.0025, $0.0050; $0.5, $1.0; $2, $4). */
export function moneyTick(value: number, step: number): string {
  if (value >= 1000 && step >= 1) return `$${Math.round(value).toLocaleString("en-US")}`;
  let decimals = 0;
  while (decimals < 6 && Math.abs(step * 10 ** decimals - Math.round(step * 10 ** decimals)) > 1e-6) decimals += 1;
  return `$${value.toFixed(decimals)}`;
}

/** A token count: 980, 7.7k, 12k, 161k, 1.3M, 12M; each unit rolls over into the next. */
export function tokens(n: number | null | undefined): string {
  const v = Math.max(0, n ?? 0);
  if (Math.round(v) < 1000) return String(Math.round(v));
  const k = v / 1000;
  if (k < 9.95) return `${trimZeros(k.toFixed(1))}k`;
  if (Math.round(k) < 1000) return `${Math.round(k)}k`;
  const m = v / 1_000_000;
  if (m < 9.95) return `${trimZeros(m.toFixed(1))}M`;
  return `${Math.round(m)}M`;
}

/** A cache hit percentage, or a dash when nothing was read in. */
export function pct(p: number | null | undefined, digits = 0): string {
  if (p === null || p === undefined || Number.isNaN(p)) return "—";
  return `${p.toFixed(digits)}%`;
}

/** `cache_read / (input + cache_read + cache_write)`: the share of every prompt token read from
 * the cache, as `Usage::cache_hit_pct` and NyPi's read model define it (decision D121). */
export function cacheHit(input: number, cacheRead: number, cacheWrite: number): number | null {
  const all = input + cacheRead + cacheWrite;
  return all > 0 ? (cacheRead * 100) / all : null;
}

/** A model call's or a task's spending in one line: every prompt token, however it was billed
 * (uncached, read from the cache, written to it; decision D121), the share read from the cache,
 * what came out, and the cost. "输入 4.2k (缓存 73%) · 输出 120 · $0.01". */
export function usageLine(u: Usage): string {
  const prompt = u.inputTokens + u.cacheReadTokens + u.cacheWriteTokens;
  const hit = cacheHit(u.inputTokens, u.cacheReadTokens, u.cacheWriteTokens);
  const cached = hit === null ? "" : ` (缓存 ${pct(hit)})`;
  return `输入 ${tokens(prompt)}${cached} · 输出 ${tokens(u.outputTokens)} · ${cost(u.cost)}`;
}

/** A duration, the one form everywhere: 18ms, 4.2s, 42s, 3m 20s, 1h 5m, 3d 4h. Each unit rolls
 * over into the next (never 60s, 60m, or 10.0s). */
export function duration(ms: number | null | undefined): string {
  if (ms === null || ms === undefined || Number.isNaN(ms)) return "—";
  const v = Math.max(0, ms);
  if (Math.round(v) < 1000) return `${Math.round(v)}ms`;
  const tenths = Math.round(v / 100);
  if (tenths < 100) return `${trimZeros((tenths / 10).toFixed(1))}s`;
  const s = Math.round(v / 1000);
  if (s < 60) return `${s}s`;
  if (s < 3600) {
    const m = Math.floor(s / 60);
    return s % 60 ? `${m}m ${s % 60}s` : `${m}m`;
  }
  const minutes = Math.round(s / 60);
  if (minutes < 24 * 60) {
    const h = Math.floor(minutes / 60);
    return minutes % 60 ? `${h}h ${minutes % 60}m` : `${h}h`;
  }
  const hours = Math.round(s / 3600);
  const d = Math.floor(hours / 24);
  return hours % 24 ? `${d}d ${hours % 24}h` : `${d}d`;
}

/** The same form as `duration`, for the places that used to have a shorter one. */
export function durationShort(ms: number): string {
  return duration(ms);
}

function toDate(at: string | Date): Date {
  return at instanceof Date ? at : new Date(at);
}

const WEEKDAY = ["日", "一", "二", "三", "四", "五", "六"];

/** 周二 (short) or 星期二 (long). */
function weekday(d: Date, long = false): string {
  return `${long ? "星期" : "周"}${WEEKDAY[d.getDay()]}`;
}

/** 12月1日, or 2027年1月5日 when it is not this year's. */
function monthDay(d: Date, now: number): string {
  const md = `${d.getMonth() + 1}月${d.getDate()}日`;
  return d.getFullYear() === new Date(now).getFullYear() ? md : `${d.getFullYear()}年${md}`;
}

/** How long ago: 刚刚, 4 分钟前, 3 小时前, 昨天, 周一 12日, 11月3日. */
export function ago(at: string | null | undefined, now: number = Date.now()): string {
  if (!at) return "—";
  const t = toDate(at).getTime();
  if (Number.isNaN(t)) return "—";
  const s = Math.round((now - t) / 1000);
  if (s < 0) return until(at, now);
  if (s < 45) return "刚刚";
  if (s < 3600) return `${Math.max(1, Math.round(s / 60))} 分钟前`;
  if (s < 86_400) return `${Math.round(s / 3600)} 小时前`;
  if (s < 172_800) return "昨天";
  return shortDate(at, now);
}

/** How long until: 4 分钟后, 3 小时后, 周二 17日 09:00. A time already gone reads as `ago` does
 * (4 分钟前): the caller says what passing means (overdue, expired) by `isPast`. */
export function until(at: string | null | undefined, now: number = Date.now()): string {
  if (!at) return "—";
  const t = toDate(at).getTime();
  if (Number.isNaN(t)) return "—";
  const s = Math.round((t - now) / 1000);
  if (s <= 0) return ago(at, now);
  if (s < 3600) return `${Math.max(1, Math.round(s / 60))} 分钟后`;
  if (s < 86_400) return `${Math.round(s / 3600)} 小时后`;
  return `${shortDate(at, now)} ${clock(at)}`;
}

/** The time has come and gone. */
export function isPast(at: string | null | undefined, now: number = Date.now()): boolean {
  if (!at) return false;
  const t = toDate(at).getTime();
  return !Number.isNaN(t) && t <= now;
}

const DATE_ONLY = /^(\d{4})-(\d{2})-(\d{2})$/;

/** A date with no time of day (`2026-12-01`) is that day where the user is, not UTC midnight. */
export function localDay(at: string): Date {
  const m = DATE_ONLY.exec(at.trim());
  return m ? new Date(Number(m[1]), Number(m[2]) - 1, Number(m[3])) : new Date(at);
}

/** A due date: 12月1日, or 2027年12月1日 when it is in another year. */
export function dueDay(at: string | null | undefined, now: number = Date.now()): string {
  if (!at) return "—";
  const d = localDay(at);
  if (Number.isNaN(d.getTime())) return "—";
  return monthDay(d, now);
}

/** A due date is behind us once its whole day has gone. */
export function dueOver(at: string | null | undefined, now: number = Date.now()): boolean {
  if (!at) return false;
  const d = localDay(at);
  if (Number.isNaN(d.getTime())) return false;
  const end = DATE_ONLY.test(at.trim()) ? new Date(d.getFullYear(), d.getMonth(), d.getDate() + 1).getTime() : d.getTime();
  return end <= now;
}

/** A nearby day by its weekday (周二 17日), a farther one by its date (12月31日). */
export function shortDate(at: string | Date, now: number = Date.now()): string {
  const d = toDate(at);
  const near = Math.abs(d.getTime() - now) < 6 * 86_400_000;
  return near ? `${weekday(d)} ${d.getDate()}日` : monthDay(d, now);
}

/** The time of day, 24-hour: 14:05. */
export function clock(at: string | null | undefined): string {
  if (!at) return "";
  const d = toDate(at);
  if (Number.isNaN(d.getTime())) return "";
  return `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
}

/** A date and time for a heading: 11月22日 周六 14:05. */
export function stamp(at: string | null | undefined, now: number = Date.now()): string {
  if (!at) return "—";
  const d = toDate(at);
  if (Number.isNaN(d.getTime())) return "—";
  return `${monthDay(d, now)} ${weekday(d)} ${clock(at)}`;
}

/** The day a conversation divider shows: 今天, 昨天, 11月20日 星期四. */
export function dayLabel(at: string, now: number = Date.now()): string {
  const d = toDate(at);
  const start = (x: Date) => new Date(x.getFullYear(), x.getMonth(), x.getDate()).getTime();
  const days = Math.round((start(new Date(now)) - start(d)) / 86_400_000);
  if (days === 0) return "今天";
  if (days === 1) return "昨天";
  return `${monthDay(d, now)} ${weekday(d, true)}`;
}

/** The model's own name without its provider: `anthropic/claude-x` reads `claude-x`. */
export function shortModel(model: string | null | undefined): string {
  if (!model) return "";
  const i = model.lastIndexOf("/");
  return i >= 0 ? model.slice(i + 1) : model;
}

/** A count with its measure word: `plural(3, "步")` reads 3 步. Chinese has no plural, so `many`
 * is only for a measure that changes past one. */
export function plural(n: number, one: string, many = one): string {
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

/** A Markdown note without its YAML front matter (`---` … `---` at its top): the vault's notes
 * carry one for their index, and it reads as a garbled paragraph when rendered. */
export function withoutFrontMatter(text: string): string {
  const match = /^\uFEFF?---[ \t]*\r?\n[\s\S]*?\r?\n---[ \t]*(\r?\n|$)/.exec(text);
  return match ? text.slice(match[0].length).replace(/^\s*\n/, "") : text;
}
