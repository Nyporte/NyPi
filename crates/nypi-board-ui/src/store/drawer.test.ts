// The drawer opens by itself on a new run, stays shut for the run once closed, and re-arms when all is idle.
import { describe, expect, it } from "vitest";
import { drawerReduce, initialDrawer, type DrawerEvent, type DrawerState } from "./drawer";

const run = (events: DrawerEvent[], from: DrawerState = initialDrawer) => events.reduce(drawerReduce, from);

describe("drawer", () => {
  it("opens on Live Flight when a run starts", () => {
    const s = run([{ type: "activity", running: true }]);
    expect(s.open).toBe(true);
    expect(s.mode).toBe("flight");
  });
  it("stays shut for the rest of a run the user closed it in", () => {
    const s = run([{ type: "activity", running: true }, { type: "close" }, { type: "activity", running: true }]);
    expect(s.open).toBe(false);
    expect(s.dismissedForRun).toBe(true);
  });
  it("opens again on the next run after everything went idle", () => {
    const s = run([{ type: "activity", running: true }, { type: "close" }, { type: "activity", running: false }, { type: "activity", running: true }]);
    expect(s.open).toBe(true);
  });
  it("counts a ⌘\\ toggle that closes it as a dismissal", () => {
    const s = run([{ type: "activity", running: true }, { type: "toggle" }]);
    expect(s.open).toBe(false);
    expect(s.dismissedForRun).toBe(true);
    expect(run([{ type: "toggle" }], s).open).toBe(true);
  });
  it("does not open by itself when auto is off", () => {
    const s = run([{ type: "activity", running: true, auto: false }]);
    expect(s.open).toBe(false);
    expect(s.running).toBe(true);
  });
  it("opens the Inspector on inspect, and Esc goes back to the flight while running", () => {
    let s = run([{ type: "activity", running: true }, { type: "inspect" }]);
    expect(s.mode).toBe("inspector");
    s = drawerReduce(s, { type: "escape" });
    expect(s).toMatchObject({ open: true, mode: "flight" });
  });
  it("Esc closes the Inspector when nothing runs", () => {
    const s = run([{ type: "inspect" }, { type: "escape" }]);
    expect(s.open).toBe(false);
  });
  it("Esc closes Live Flight, for the rest of the run", () => {
    const s = drawerReduce(run([{ type: "activity", running: true }]), { type: "escape" });
    expect(s).toMatchObject({ open: false, dismissedForRun: true });
  });
  it("closes by itself when the run that opened it is over, not when the user opened it", () => {
    const opened = run([{ type: "activity", running: true }]);
    expect(drawerReduce(opened, { type: "activity", running: false }).open).toBe(false);
    const mine = run([{ type: "showFlight" }, { type: "activity", running: true }, { type: "activity", running: false }]);
    expect(mine.open).toBe(true);
  });
  it("returns the same state for an unchanged activity", () => {
    const s = run([{ type: "activity", running: true }]);
    expect(drawerReduce(s, { type: "activity", running: true })).toBe(s);
  });
});
