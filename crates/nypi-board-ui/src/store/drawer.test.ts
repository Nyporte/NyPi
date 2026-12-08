// The drawer is the user's alone: only their toggle, close, Esc, or a choice to inspect moves it.
import { describe, expect, it } from "vitest";
import { drawerReduce, initialDrawer, type DrawerEvent, type DrawerState } from "./drawer";

const run = (events: DrawerEvent[], from: DrawerState = initialDrawer) => events.reduce(drawerReduce, from);

describe("drawer", () => {
  it("starts shut, on Live Flight", () => {
    expect(initialDrawer).toEqual({ open: false, mode: "flight" });
  });
  it("has no event a plane could send: its state is only open and mode", () => {
    expect(Object.keys(initialDrawer).sort()).toEqual(["mode", "open"]);
  });
  it("⌘\\ opens and closes it, keeping what it showed", () => {
    let s = run([{ type: "toggle" }]);
    expect(s).toEqual({ open: true, mode: "flight" });
    s = run([{ type: "inspect" }, { type: "toggle" }]);
    expect(s).toEqual({ open: false, mode: "inspector" });
    expect(drawerReduce(s, { type: "toggle" })).toEqual({ open: true, mode: "inspector" });
  });
  it("a running plane's capsule opens Live Flight, from shut or from the Inspector", () => {
    expect(run([{ type: "showFlight" }])).toEqual({ open: true, mode: "flight" });
    expect(run([{ type: "inspect" }, { type: "showFlight" }])).toEqual({ open: true, mode: "flight" });
  });
  it("inspecting opens the Inspector", () => {
    expect(run([{ type: "inspect" }])).toEqual({ open: true, mode: "inspector" });
    expect(run([{ type: "showFlight" }, { type: "inspect" }])).toEqual({ open: true, mode: "inspector" });
  });
  it("close and Esc shut it, in either mode", () => {
    expect(run([{ type: "showFlight" }, { type: "close" }]).open).toBe(false);
    expect(run([{ type: "showFlight" }, { type: "escape" }]).open).toBe(false);
    expect(run([{ type: "inspect" }, { type: "escape" }])).toEqual({ open: false, mode: "inspector" });
  });
  it("returns the same state when nothing changes, so nothing draws again", () => {
    expect(drawerReduce(initialDrawer, { type: "close" })).toBe(initialDrawer);
    expect(drawerReduce(initialDrawer, { type: "escape" })).toBe(initialDrawer);
    const flight = run([{ type: "showFlight" }]);
    expect(drawerReduce(flight, { type: "showFlight" })).toBe(flight);
    const inspector = run([{ type: "inspect" }]);
    expect(drawerReduce(inspector, { type: "inspect" })).toBe(inspector);
  });
});
