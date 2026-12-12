import { describe, expect, it } from "vitest";
import { goalProjects, placeLabel, recentSpots, sayAction, spotOf } from "./places";

describe("goalProjects", () => {
  it("offers the open goals' folders, each once", () => {
    const projects = goalProjects([
      { text: "Done one", done: true, spot: { folder: "~/old", device: null } },
      { text: "Ship the site", done: false, spot: { folder: "~/code/site", device: null } },
      { text: "No folder", done: false },
      { text: "Site again", done: false, spot: { folder: "~/code/site", device: null } },
      { text: "Seed deck", done: false, spot: { folder: "~/deck", device: "mini" } },
    ]);
    expect(projects).toEqual([
      { goal: "Ship the site", spot: { device: null, folder: "~/code/site", label: "~/code/site" } },
      { goal: "Seed deck", spot: { device: "mini", folder: "~/deck", label: "mini:~/deck" } },
    ]);
  });
});

describe("sayAction", () => {
  it("carries the place only when one is set", () => {
    expect(sayAction("Merge it.", [], null, "")).toEqual({ action: "say", text: "Merge it." });
    expect(sayAction("Merge it.", [], "mini", "  ~/code/site ")).toEqual({ action: "say", text: "Merge it.", device: "mini", folder: "~/code/site" });
    const file = { path: "attachments/a.png", name: "a.png", mimeType: "image/png", bytes: 3 };
    expect(sayAction("", [file], null, "~/x")).toEqual({ action: "say", text: "", attachments: [file], folder: "~/x" });
  });
});

describe("spotOf and placeLabel", () => {
  it("read each other back", () => {
    const spot = spotOf({ folder: "~/deck", device: "mini" });
    expect(placeLabel(spot.device, spot.folder)).toBe("mini:~/deck");
    expect(spotOf({ folder: "/srv/a on b/c", device: null })).toEqual({ device: null, folder: "/srv/a on b/c", label: "/srv/a on b/c" });
  });
});

it("distinguishes a local path containing ' on ' from the remote place and sends the selected fields", () => {
  const local = { device: null, folder: "/tmp/notes on lab" };
  const remote = { device: "lab", folder: "/tmp/notes" };
  const [here, there] = recentSpots([{ focus: remote }, { focus: local }]);
  expect([here.label, there.label]).toEqual(["/tmp/notes on lab", "lab:/tmp/notes"]);
  expect(sayAction("yes", [], here.device, here.folder, "decision-a")).toEqual({
    action: "say", text: "yes", folder: local.folder, replyTo: "decision-a",
  });
  expect(sayAction("go", [], there.device, there.folder)).toMatchObject(remote);
});
