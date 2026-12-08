// How money, tokens, Cache Hit, durations, and dates read.
import { describe, expect, it } from "vitest";
import { ago, cacheHit, clock, cost, dayLabel, dueDay, dueOver, duration, durationShort, isPast, localDay, moneyTick, pct, plural, priorityCode, shortDate, shortModel, stamp, tokens, until, usageLine, withoutFrontMatter } from "./format";

describe("format", () => {
  it("cost: two significant digits below a dollar, cents above, whole dollars from a thousand", () => {
    expect(cost(0)).toBe("$0");
    expect(cost(-0)).toBe("$0");
    expect(cost(null)).toBe("$0");
    expect(cost(0.00004)).toBe("<$0.0001");
    expect(cost(0.0042)).toBe("$0.0042");
    expect(cost(0.004)).toBe("$0.004");
    expect(cost(0.05)).toBe("$0.05");
    expect(cost(0.357)).toBe("$0.36");
    expect(cost(0.996)).toBe("$1.00");
    expect(cost(1.2)).toBe("$1.20");
    expect(cost(12.5)).toBe("$12.50");
    expect(cost(999.999)).toBe("$1,000");
    expect(cost(1520)).toBe("$1,520");
  });
  it("money ticks take their decimals from the step", () => {
    expect(moneyTick(0, 0.0025)).toBe("$0.0000");
    expect(moneyTick(0.005, 0.0025)).toBe("$0.0050");
    expect(moneyTick(1, 0.5)).toBe("$1.0");
    expect(moneyTick(4, 2)).toBe("$4");
    expect(moneyTick(2000, 500)).toBe("$2,000");
  });
  it("tokens roll over", () => {
    expect(tokens(980)).toBe("980");
    expect(tokens(999.6)).toBe("1k");
    expect(tokens(1000)).toBe("1k");
    expect(tokens(7700)).toBe("7.7k");
    expect(tokens(9960)).toBe("10k");
    expect(tokens(161_400)).toBe("161k");
    expect(tokens(999_600)).toBe("1M");
    expect(tokens(1_250_000)).toBe("1.3M");
    expect(tokens(9_960_000)).toBe("10M");
  });
  it("cache hit is reads over every prompt token, writes too, and a dash when there were none", () => {
    expect(cacheHit(25, 75, 0)).toBe(75);
    expect(cacheHit(25, 75, 100)).toBe(37.5);
    expect(cacheHit(0, 0, 0)).toBeNull();
    // Cache writes are prompt tokens too: counted in "in" and against the hit rate.
    expect(usageLine({ inputTokens: 100, cacheReadTokens: 300, cacheWriteTokens: 100, outputTokens: 20, cost: 0.01 })).toBe("输入 500 (缓存 60%) · 输出 20 · $0.01");
    expect(usageLine({ inputTokens: 0, cacheReadTokens: 0, cacheWriteTokens: 0, outputTokens: 0, cost: 0 })).toBe("输入 0 · 输出 0 · $0");
    expect(pct(null)).toBe("—");
    expect(pct(71.7)).toBe("72%");
    expect(pct(71.75, 1)).toBe("71.8%");
  });
  it("durations have one tight form and roll over", () => {
    expect(duration(18)).toBe("18ms");
    expect(duration(999.7)).toBe("1s");
    expect(duration(4200)).toBe("4.2s");
    expect(duration(9960)).toBe("10s");
    expect(duration(42_000)).toBe("42s");
    expect(duration(59_700)).toBe("1m");
    expect(duration(200_000)).toBe("3m 20s");
    expect(duration(3_599_700)).toBe("1h");
    expect(duration(3_600_000)).toBe("1h");
    expect(duration(3_900_000)).toBe("1h 5m");
    expect(duration(86_380_000)).toBe("1d");
    expect(duration(95_791_900)).toBe("1d 3h");
    expect(duration(null)).toBe("—");
    expect(durationShort(410)).toBe("410ms");
    expect(durationShort(1900)).toBe("1.9s");
    expect(durationShort(1_202_100)).toBe(duration(1_202_100));
    expect(durationShort(1_202_100)).toBe("20m 2s");
  });
  it("ago", () => {
    const now = Date.parse("2026-11-22T12:00:00Z");
    expect(ago("2026-11-22T11:59:40Z", now)).toBe("刚刚");
    expect(ago("2026-11-22T11:56:00Z", now)).toBe("4 分钟前");
    expect(ago("2026-11-22T09:00:00Z", now)).toBe("3 小时前");
    expect(ago("2026-11-21T06:00:00Z", now)).toBe("昨天");
    expect(ago(null, now)).toBe("—");
  });
  it("until reads a past time as ago, and isPast says so", () => {
    const now = Date.parse("2026-11-22T12:00:00Z");
    expect(until("2026-11-22T12:04:00Z", now)).toBe("4 分钟后");
    expect(until("2026-11-22T15:00:00Z", now)).toBe("3 小时后");
    expect(until("2026-11-22T11:56:00Z", now)).toBe("4 分钟前");
    expect(isPast("2026-11-22T11:56:00Z", now)).toBe(true);
    expect(isPast("2026-11-22T12:04:00Z", now)).toBe(false);
    expect(isPast(null, now)).toBe(false);
  });
  it("a due date is a local day, with its year when it differs", () => {
    const now = new Date(2026, 10, 22, 12).getTime();
    expect(localDay("2026-12-01").getDate()).toBe(1);
    expect(dueDay("2026-12-01", now)).toBe("12月1日");
    expect(dueDay("2027-01-05", now)).toBe("2027年1月5日");
    expect(dueOver("2026-11-22", now)).toBe(false);
    expect(dueOver("2026-11-21", now)).toBe(true);
  });
  it("days and times read as Chinese dates on a 24-hour clock", () => {
    const now = new Date(2026, 10, 22, 12).getTime(); // 周日 2026年11月22日
    expect(clock(new Date(2026, 10, 22, 9, 5).toISOString())).toBe("09:05");
    expect(shortDate(new Date(2026, 10, 20, 9), now)).toBe("周五 20日");
    expect(shortDate(new Date(2026, 11, 31, 9), now)).toBe("12月31日");
    expect(shortDate(new Date(2025, 11, 31, 9), now)).toBe("2025年12月31日");
    expect(stamp(new Date(2026, 10, 21, 14, 5).toISOString(), now)).toBe("11月21日 周六 14:05");
    expect(dayLabel(new Date(2026, 10, 22, 8).toISOString(), now)).toBe("今天");
    expect(dayLabel(new Date(2026, 10, 21, 23).toISOString(), now)).toBe("昨天");
    expect(dayLabel(new Date(2026, 10, 19, 8).toISOString(), now)).toBe("11月19日 星期四");
    expect(until(new Date(2026, 10, 25, 9).toISOString(), now)).toBe("周三 25日 09:00");
    expect(plural(3, "步")).toBe("3 步");
  });
  it("names", () => {
    expect(shortModel("anthropic/claude-x")).toBe("claude-x");
    expect(shortModel("plain")).toBe("plain");
    expect(priorityCode("P1 Event")).toBe("P1");
  });
});

describe("withoutFrontMatter", () => {
  it("drops a note's front matter and keeps the rest", () => {
    expect(withoutFrontMatter("---\ntitle: Report\nstatus: done\n---\n\n# Result\nok")).toBe("# Result\nok");
    expect(withoutFrontMatter("# No front matter\n---\nrule")).toBe("# No front matter\n---\nrule");
  });
});
