// The note the Vault's wide reader opens when none is asked for (decision D147): the one changed
// last among the notes the view lists, found here from `/api/vault` and no longer sent with every
// home screen.
import { describe, expect, it } from "vitest";
import type { VaultFolder } from "@/api/types";
import { bySubfolder, newestNote, vaultRows } from "./Vault";

const folder = (name: string, notes: [path: string, modified: string][]): VaultFolder => ({
  name,
  notes: notes.map(([path, modified]) => ({ path, modified })),
});

describe("newestNote", () => {
  it("is the note changed last, whichever folder holds it", () => {
    const folders = [
      folder("00-inbox", [["00-inbox/idea.md", "2026-11-30T08:55:00+00:00"]]),
      folder("10-projects", [
        ["10-projects/site/notes.md", "2026-11-29T22:00:00+00:00"],
        ["10-projects/site/plan.md", "2026-11-30T09:10:00.250+00:00"],
      ]),
      folder("20-tasks", [["20-tasks/261130-clean-the-build/report.md", "2026-11-30T09:10:00+00:00"]]),
    ];
    expect(newestNote(folders)).toBe("10-projects/site/plan.md");
  });

  it("goes by the instant, not by how the time is written", () => {
    const folders = [
      folder("00-inbox", [
        ["00-inbox/earlier.md", "2026-11-30T10:00:00+02:00"],
        ["00-inbox/later.md", "2026-11-30T09:00:00.000001+00:00"],
      ]),
    ];
    expect(newestNote(folders)).toBe("00-inbox/later.md");
  });

  it("takes a note with no time for the oldest, and says none where there is no note", () => {
    const untimed: [string, string] = ["00-inbox/untimed.md", ""];
    expect(newestNote([folder("00-inbox", [untimed, ["00-inbox/timed.md", "2026-11-30T08:00:00+00:00"]])])).toBe("00-inbox/timed.md");
    expect(newestNote([folder("00-inbox", [untimed])])).toBe("00-inbox/untimed.md");
    expect(newestNote([folder("00-inbox", []), folder("90-archive", [])])).toBeNull();
    expect(newestNote([])).toBeNull();
  });
});

describe("the list's rows", () => {
  it("groups notes by their workspace in the order first seen, each note once", () => {
    const notes = [
      { path: "20-tasks/261130-a/report.md" },
      { path: "20-tasks/root.md" },
      { path: "20-tasks/261129-b/notes.md" },
      { path: "20-tasks/261130-a/plan.md" },
      { path: "20-tasks/261130-a/deep/x.md" },
    ];
    const groups = bySubfolder(notes);
    expect(groups.map((g) => [g.rest, g.notes.map((n) => n.path)])).toEqual([
      ["261130-a", ["20-tasks/261130-a/report.md", "20-tasks/261130-a/plan.md"]],
      ["", ["20-tasks/root.md"]],
      ["261129-b", ["20-tasks/261129-b/notes.md"]],
      ["261130-a / deep", ["20-tasks/261130-a/deep/x.md"]],
    ]);
    expect(bySubfolder([])).toEqual([]);
  });

  it("groups thousands of notes without searching the groups for each", () => {
    const notes = Array.from({ length: 20_000 }, (_, i) => ({ path: `20-tasks/w${i % 5_000}/n${i}.md` }));
    const started = performance.now();
    const groups = bySubfolder(notes);
    expect(performance.now() - started).toBeLessThan(500);
    expect(groups).toHaveLength(5_000);
    expect(groups[0].notes).toHaveLength(4);
  });

  it("lays out each folder with notes: its heading, its workspaces' headings, and their notes", () => {
    const rows = vaultRows([
      folder("00-inbox", [["00-inbox/idea.md", ""]]),
      folder("10-projects", []),
      folder("20-tasks", [
        ["20-tasks/261130-clean-the-build/report.md", ""],
        ["20-tasks/261130-clean-the-build/plan.md", ""],
      ]),
    ]);
    expect(rows.map((r) => (r.kind === "note" ? `note:${r.path}:${r.nested}` : r.kind === "group" ? `group:${r.name}:${r.date}` : `${r.kind}:${r.name}`))).toEqual([
      "folderFirst:00-inbox",
      "note:00-inbox/idea.md:false",
      "folder:20-tasks",
      "group:clean the build:2026-11-30",
      "note:20-tasks/261130-clean-the-build/report.md:true",
      "note:20-tasks/261130-clean-the-build/plan.md:true",
    ]);
    // Every row has a key of its own.
    expect(new Set(rows.map((r) => r.key)).size).toBe(rows.length);
  });
});
