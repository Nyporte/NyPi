// The note the Vault's wide reader opens when none is asked for (decision D147): the one changed
// last among the notes the view lists, found here from `/api/vault` and no longer sent with every
// home screen.
import { describe, expect, it } from "vitest";
import type { VaultFolder } from "@/api/types";
import { newestNote } from "./Vault";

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
