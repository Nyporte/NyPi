// How money, tokens, Cache Hit, and durations read.
import { describe, expect, it } from "vitest";
import { ago, cacheHit, cost, duration, durationShort, pct, priorityCode, shortModel, tokens } from "./format";

describe("format", () => {
  it("cost keeps enough decimals for small sums", () => {
    expect(cost(0)).toBe("$0");
    expect(cost(-0)).toBe("$0");
    expect(cost(0.0042)).toBe("$0.0042");
    expect(cost(0.357)).toBe("$0.357");
    expect(cost(12.5)).toBe("$12.50");
    expect(cost(1520)).toBe("$1,520");
    expect(cost(null)).toBe("$0");
  });
  it("tokens", () => {
    expect(tokens(980)).toBe("980");
    expect(tokens(7700)).toBe("7.7k");
    expect(tokens(161_400)).toBe("161k");
    expect(tokens(1_250_000)).toBe("1.3M");
  });
  it("cache hit is reads over all input, and a dash when nothing was read in", () => {
    expect(cacheHit(25, 75)).toBe(75);
    expect(cacheHit(0, 0)).toBeNull();
    expect(pct(null)).toBe("—");
    expect(pct(71.7)).toBe("72%");
    expect(pct(71.75, 1)).toBe("71.8%");
  });
  it("durations", () => {
    expect(duration(18)).toBe("18 ms");
    expect(duration(4200)).toBe("4.2 s");
    expect(duration(42_000)).toBe("42 s");
    expect(duration(200_000)).toBe("3 m 20 s");
    expect(duration(3_600_000)).toBe("1 h");
    expect(duration(95_791_900)).toBe("1 d 2 h");
    expect(duration(null)).toBe("—");
    expect(durationShort(410)).toBe("410ms");
    expect(durationShort(1900)).toBe("1.9s");
    expect(durationShort(1_202_100)).toBe("20m");
  });
  it("ago", () => {
    const now = Date.parse("2026-11-22T12:00:00Z");
    expect(ago("2026-11-22T11:59:40Z", now)).toBe("just now");
    expect(ago("2026-11-22T11:56:00Z", now)).toBe("4 min ago");
    expect(ago("2026-11-22T09:00:00Z", now)).toBe("3 h ago");
    expect(ago("2026-11-21T06:00:00Z", now)).toBe("yesterday");
    expect(ago(null, now)).toBe("—");
  });
  it("names", () => {
    expect(shortModel("anthropic/claude-x")).toBe("claude-x");
    expect(shortModel("plain")).toBe("plain");
    expect(priorityCode("P1 Event")).toBe("P1");
  });
});
