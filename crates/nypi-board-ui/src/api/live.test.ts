// The board's live streams as the page opens and closes them: never two root streams at once,
// nothing opened or delivered after a page's stream is closed, a stream the browser gave up
// opened again, and no second read of the traces when the stream only turns passive.
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { AWAY_MS, type Surroundings } from "@/lib/attendance";
import { useBoard } from "@/store";
import type { LiveEvent } from "./types";
import { openPageStream, openRootStream } from "./live";

class FakeSource {
  static readonly CONNECTING = 0;
  static readonly OPEN = 1;
  static readonly CLOSED = 2;
  static all: FakeSource[] = [];
  readyState = FakeSource.CONNECTING;
  onopen: (() => void) | null = null;
  onerror: (() => void) | null = null;
  private listeners = new Map<string, ((e: { data: string }) => void)[]>();
  constructor(public url: string) {
    FakeSource.all.push(this);
  }
  addEventListener(name: string, listener: (e: { data: string }) => void) {
    this.listeners.set(name, [...(this.listeners.get(name) ?? []), listener]);
  }
  close() {
    this.readyState = FakeSource.CLOSED;
  }
  open() {
    this.readyState = FakeSource.OPEN;
    this.onopen?.();
  }
  /** The browser gave the stream up (an answer that was not a stream). */
  fail() {
    this.readyState = FakeSource.CLOSED;
    this.onerror?.();
  }
  emit(event: LiveEvent) {
    for (const listener of this.listeners.get(event.event) ?? []) listener({ data: JSON.stringify(event) });
  }
}

function openSources(): FakeSource[] {
  return FakeSource.all.filter((s) => s.readyState !== FakeSource.CLOSED);
}

/** A page whose visibility the test sets. */
function surroundings(hidden = false) {
  let changed: () => void = () => {};
  const around: Surroundings & { hide(h: boolean): void } = {
    hidden: () => hidden,
    listen: (c) => {
      changed = c;
      return () => {
        changed = () => {};
      };
    },
    setTimer: (run, ms) => window.setTimeout(run, ms),
    clearTimer: (id) => window.clearTimeout(id),
    hide: (h) => {
      hidden = h;
      changed();
    },
  };
  return around;
}

const taskEvent = { event: "task", task: {} } as unknown as LiveEvent;

beforeAll(() => {
  vi.stubGlobal("window", globalThis);
  vi.stubGlobal("EventSource", FakeSource);
  vi.stubGlobal("fetch", async () => new Response(JSON.stringify({ csrf: "c" }), { status: 200 }));
  vi.stubGlobal("requestAnimationFrame", (run: () => void) => setTimeout(run, 0));
  vi.stubGlobal("cancelAnimationFrame", (id: number) => clearTimeout(id));
});
afterAll(() => {
  vi.unstubAllGlobals();
});
beforeEach(() => {
  vi.useFakeTimers();
  FakeSource.all = [];
});
afterEach(() => {
  vi.useRealTimers();
});

describe("a page's stream (openPageStream)", () => {
  it("opens nothing and delivers nothing once closed, even with a reopen pending", () => {
    const seen: LiveEvent[] = [];
    const around = surroundings();
    const close = openPageStream("task=t-1", (e) => seen.push(e), around);
    const first = FakeSource.all[0];
    first.open();
    first.emit(taskEvent);
    expect(seen).toHaveLength(1);
    first.fail();
    close();
    vi.advanceTimersByTime(60_000);
    first.emit(taskEvent);
    expect(FakeSource.all).toHaveLength(1);
    expect(seen).toHaveLength(1);
    // A turn of the page after it closed opens nothing either.
    around.hide(true);
    vi.advanceTimersByTime(AWAY_MS + 1);
    expect(openSources()).toHaveLength(0);
  });

  it("opens again, later each time, when the browser gave the stream up", () => {
    const close = openPageStream("task=t-2", () => {}, surroundings());
    FakeSource.all[0].fail();
    expect(openSources()).toHaveLength(0);
    vi.advanceTimersByTime(1000);
    expect(FakeSource.all).toHaveLength(2);
    FakeSource.all[1].fail();
    vi.advanceTimersByTime(1000);
    expect(FakeSource.all).toHaveLength(2);
    vi.advanceTimersByTime(1000);
    expect(FakeSource.all).toHaveLength(3);
    expect(openSources()).toHaveLength(1);
    close();
    expect(openSources()).toHaveLength(0);
  });

  it("keeps one stream open as the page turns passive and back", () => {
    const around = surroundings();
    const close = openPageStream("activation=a-1", () => {}, around);
    around.hide(true);
    vi.advanceTimersByTime(AWAY_MS + 1);
    around.hide(false);
    expect(FakeSource.all.map((s) => s.url)).toEqual([
      "/api/live?activation=a-1",
      "/api/live?activation=a-1&passive=1",
      "/api/live?activation=a-1",
    ]);
    expect(openSources()).toHaveLength(1);
    close();
  });
});

describe("the root stream (openRootStream)", () => {
  it("never holds two streams when the page turns while a retry waits", async () => {
    const around = surroundings();
    const close = openRootStream(around);
    FakeSource.all[0].fail();
    // A retry waits; the page goes out of sight and turns passive before it runs.
    around.hide(true);
    vi.advanceTimersByTime(AWAY_MS + 1);
    expect(openSources()).toHaveLength(1);
    await vi.advanceTimersByTimeAsync(20_000);
    expect(openSources()).toHaveLength(1);
    expect(FakeSource.all).toHaveLength(2);
    close();
    expect(openSources()).toHaveLength(0);
  });

  it("does not read the traces again when it opens again only to turn passive", () => {
    const around = surroundings();
    const close = openRootStream(around);
    const sync = () => useBoard.getState().traceSync;
    FakeSource.all[0].open();
    const opened = sync();
    around.hide(true);
    vi.advanceTimersByTime(AWAY_MS + 1);
    const passive = FakeSource.all[1];
    expect(passive.url).toContain("passive=1");
    passive.open();
    expect(sync()).toBe(opened);
    // Seen again: the active stream reads them once more.
    around.hide(false);
    FakeSource.all[2].open();
    expect(sync()).toBe(opened + 1);
    close();
  });
});
