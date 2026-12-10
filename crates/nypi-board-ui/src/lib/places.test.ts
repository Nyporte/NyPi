import { describe, expect, it } from "vitest";
import { goalProjects, placeLabel, sayAction, spotOf } from "./places";

describe("goalProjects", () => {
  it("offers the open goals' folders, each once", () => {
    const projects = goalProjects([
      { text: "Done one", done: true, spot: "~/old" },
      { text: "Ship the site", done: false, spot: "~/code/site" },
      { text: "No folder", done: false },
      { text: "Site again", done: false, spot: "~/code/site" },
      { text: "Seed deck", done: false, spot: "~/deck on mini" },
    ]);
    expect(projects).toEqual([
      { goal: "Ship the site", spot: { device: null, folder: "~/code/site", label: "~/code/site" } },
      { goal: "Seed deck", spot: { device: "mini", folder: "~/deck", label: "~/deck on mini" } },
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
    const spot = spotOf("~/deck on mini");
    expect(placeLabel(spot.device, spot.folder)).toBe("~/deck on mini");
    expect(spotOf("/srv/a on b/c")).toEqual({ device: null, folder: "/srv/a on b/c", label: "/srv/a on b/c" });
  });
});
