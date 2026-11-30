import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { clockOf } from "./clock";

describe("the page's shared clocks (decision D119)", () => {
  beforeEach(() => {
    vi.useFakeTimers({ now: new Date("2026-11-30T10:00:00Z") });
    vi.stubGlobal("document", { hidden: false, addEventListener: vi.fn(), removeEventListener: vi.fn() });
  });
  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  it("runs only while something reads it", () => {
    const clock = clockOf(1000);
    expect(vi.getTimerCount()).toBe(0);
    const ticks: number[] = [];
    const stopA = clock.subscribe(() => ticks.push(clock.read()));
    const stopB = clock.subscribe(() => {});
    expect(vi.getTimerCount()).toBe(1);
    vi.advanceTimersByTime(3000);
    expect(ticks).toHaveLength(3);
    stopA();
    expect(vi.getTimerCount()).toBe(1);
    stopB();
    expect(vi.getTimerCount()).toBe(0);
    expect(document.removeEventListener).toHaveBeenCalledTimes(1);
  });

  it("gives a reader that comes after a rest the time as it is, the same within a render", () => {
    const clock = clockOf(2000);
    const stop = clock.subscribe(() => {});
    vi.advanceTimersByTime(2000);
    stop();
    vi.advanceTimersByTime(60_000);
    const first = clock.read();
    expect(first).toBe(Date.now());
    vi.advanceTimersByTime(5);
    expect(clock.read()).toBe(first);
  });

  it("keeps one subscribe function for its life, so React does not subscribe again each render", () => {
    expect(clockOf(5000).subscribe).toBe(clockOf(5000).subscribe);
    expect(clockOf(5000)).not.toBe(clockOf(6000));
  });

  it("does not tick out of sight", () => {
    const clock = clockOf(3000);
    const heard = vi.fn();
    const stop = clock.subscribe(heard);
    (document as { hidden: boolean }).hidden = true;
    vi.advanceTimersByTime(9000);
    expect(heard).not.toHaveBeenCalled();
    stop();
  });
});
