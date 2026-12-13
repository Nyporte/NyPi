// The board's live streams as the page opens and closes them: never two root streams at once,
// nothing opened or delivered after a page's stream is closed, a stream the browser gave up
// opened again, and no second read of the traces when the stream only turns passive.
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { AWAY_MS, type Surroundings } from "@/lib/attendance";
import { useBoard } from "@/store";
import type { LiveEvent, PlaneLive } from "./types";
import { flushPending, openPageStream, openRootStream, takeLiveBatch } from "./live";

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
  // What a frame's events wait on: a page in sight gets frames.
  vi.stubGlobal("document", { hidden: false });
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

describe("a frame's events (takeLiveBatch)", () => {
  const live = (over: Partial<PlaneLive>): PlaneLive => ({ plane: "chat", id: "c-40", step: { kind: "writing", since: "2026-12-10T10:00:00Z" }, tail: "", model: "m", startedAt: "2026-12-10T10:00:00Z", thinking: "", thinkingNow: false, text: "", tools: [], seq: 0, originKind: "userSay", brief: false, ...over });
  const delta = (seq: number, text: string): LiveEvent => ({ event: "planeDelta", plane: "chat", id: "c-40", seq, thinking: false, text });
  beforeEach(() => {
    useBoard.setState({ chat: null, chatLive: null, chatSettling: [], principalLive: null, workers: {}, onGap: () => {} });
  });

  it("takes each run of pieces as one change, in order with the events between them", () => {
    let changes = 0;
    const stop = useBoard.subscribe(() => {
      changes += 1;
    });
    // A piece before its flight's own event has nothing to join; the pieces after it do.
    takeLiveBatch([delta(1, "lost"), { event: "plane", live: live({}) }, delta(1, "He"), delta(2, "ll"), delta(3, "o")]);
    stop();
    expect(useBoard.getState().chatLive?.text).toBe("Hello");
    // The flight's own event, then the run after it: two changes, not one per piece.
    expect(changes).toBe(2);
    // An end between pieces ends the flight before the pieces after it, which then join nothing.
    takeLiveBatch([delta(4, "!"), { event: "planeEnd", plane: "chat", id: "c-40", cancelled: true }, delta(5, "?")]);
    expect(useBoard.getState().chatLive).toBeNull();
  });

  it("asks for the flight again when a frame's pieces skip one", () => {
    const asked: number[] = [];
    useBoard.setState({ onGap: (l) => asked.push(l.seq) });
    takeLiveBatch([{ event: "plane", live: live({ seq: 1, text: "a" }) }, delta(2, "b"), delta(4, "d"), delta(5, "e")]);
    expect(useBoard.getState().chatLive?.text).toBe("ab");
    expect(asked).toEqual([2]);
  });

  it("takes nothing in a frame after the root stream closed", () => {
    const close = openRootStream(surroundings());
    const source = FakeSource.all[0];
    source.open();
    source.emit({ event: "plane", live: live({}) });
    vi.advanceTimersByTime(200);
    expect(useBoard.getState().chatLive?.id).toBe("c-40");
    source.emit(delta(1, "late"));
    expect(flushPending()).toBe(true);
    close();
    expect(flushPending()).toBe(false);
    vi.advanceTimersByTime(1000);
    expect(useBoard.getState().chatLive?.text).toBe("");
  });

  it("drops what a closed connection queued when the stream opens again", () => {
    const around = surroundings();
    const close = openRootStream(around);
    FakeSource.all[0].open();
    FakeSource.all[0].emit({ event: "plane", live: live({}) });
    expect(flushPending()).toBe(true);
    // Opened again (the page went passive): the new stream sends every slot whole.
    around.hide(true);
    vi.advanceTimersByTime(AWAY_MS + 1);
    FakeSource.all[1].open();
    expect(flushPending()).toBe(false);
    close();
  });
});
