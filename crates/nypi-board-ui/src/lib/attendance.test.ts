import { describe, expect, it } from "vitest";
import { liveAddress, watchAttendance, type Surroundings } from "./attendance";

/** A page whose visibility and clock the test moves by hand. */
function page(hidden = false) {
  let listener: (() => void) | null = null;
  let now = 0;
  let next = 1;
  const timers = new Map<number, { at: number; run: () => void }>();
  const around: Surroundings = {
    hidden: () => hidden,
    listen: (changed) => {
      listener = changed;
      return () => {
        listener = null;
      };
    },
    setTimer: (run, ms) => {
      timers.set(next, { at: now + ms, run });
      return next++;
    },
    clearTimer: (id) => void timers.delete(id),
  };
  return {
    around,
    set(nowHidden: boolean) {
      hidden = nowHidden;
      listener?.();
    },
    pass(ms: number) {
      now += ms;
      for (const [id, timer] of [...timers]) {
        if (timer.at <= now) {
          timers.delete(id);
          timer.run();
        }
      }
    },
    listening: () => listener !== null,
    pending: () => timers.size,
  };
}

describe("attendance", () => {
  it("goes passive only after the page stays hidden a while, and active as soon as it is seen", () => {
    const p = page();
    const told: boolean[] = [];
    const watch = watchAttendance((passive) => told.push(passive), p.around, 20_000);
    expect(watch.current()).toBe(false);
    p.set(true);
    p.pass(19_000);
    expect(told).toEqual([]);
    p.pass(1_000);
    expect(told).toEqual([true]);
    expect(watch.current()).toBe(true);
    p.set(true);
    p.pass(60_000);
    expect(told).toEqual([true]);
    p.set(false);
    expect(told).toEqual([true, false]);
    expect(watch.current()).toBe(false);
  });

  it("a quick look away changes nothing", () => {
    const p = page();
    const told: boolean[] = [];
    watchAttendance((passive) => told.push(passive), p.around, 20_000);
    p.set(true);
    p.pass(5_000);
    p.set(false);
    p.pass(60_000);
    expect(told).toEqual([]);
    expect(p.pending()).toBe(0);
  });

  it("a page that opens hidden starts passive, and stopping leaves nothing behind", () => {
    const p = page(true);
    const told: boolean[] = [];
    const watch = watchAttendance((passive) => told.push(passive), p.around, 20_000);
    expect(watch.current()).toBe(true);
    p.set(false);
    p.set(true);
    watch.stop();
    expect(p.listening()).toBe(false);
    expect(p.pending()).toBe(0);
    p.pass(60_000);
    expect(told).toEqual([false]);
  });

  it("a stream opened while the page is hidden opens passive at once, and turns active when seen", () => {
    const p = page();
    const told: boolean[] = [];
    const watch = watchAttendance((passive) => told.push(passive), p.around, 20_000);
    expect(watch.opening()).toBe(false);
    p.set(true);
    p.pass(1_000);
    // A retry after an error, a second into being hidden: no wait.
    expect(watch.opening()).toBe(true);
    expect(p.pending()).toBe(0);
    p.pass(60_000);
    expect(told).toEqual([]);
    p.set(false);
    expect(told).toEqual([false]);
    expect(watch.opening()).toBe(false);
  });

  it("a passive stream says so in its address", () => {
    expect(liveAddress("chat=1&watch=*&traces=1", false)).toBe("/api/live?chat=1&watch=*&traces=1");
    expect(liveAddress("chat=1&watch=*&traces=1", true)).toBe("/api/live?chat=1&watch=*&traces=1&passive=1");
  });
});
