// Raw Events' rows as laid out once per answer: a key from what each row is, the same for a row
// however the list above it grows, distinct for rows recorded at the same moment, and the day's
// heading above each day's first row.
import { describe, expect, it } from "vitest";
import type { ActivityRow } from "@/api/types";
import { eventRows } from "./RawEvents";

const row = (at: string, over: Partial<ActivityRow> = {}): ActivityRow => ({ at, kind: "task", what: { kind: "task", goal: "Fix the build" }, detail: "", task: { id: "t-1" } as ActivityRow["task"], state: null, agent: "lucia", origin: "", ...over });
/** A moment of the local day, as the headings count days. */
const local = (day: number, hour: number) => new Date(2026, 11, day, hour, 0).toISOString();
const NOW = new Date(2026, 11, 10, 12, 0).getTime();

describe("Raw Events' rows (eventRows)", () => {
  it("keys each row by what it is, two at the same moment apart", () => {
    const rows = [row("2026-12-10T10:00:00Z"), row("2026-12-10T10:00:00Z"), row("2026-12-10T09:00:00Z", { kind: "alert", what: { kind: "alert", level: "warning" }, task: null })];
    const keys = eventRows(rows, NOW).map((r) => r.key);
    expect(new Set(keys).size).toBe(3);
    expect(keys.every((k) => !/^\d+$/.test(k))).toBe(true);
  });

  it("keeps every row's key when a newer row arrives on top, a twin of one below included", () => {
    const older = [row("2026-12-10T10:00:00Z"), row("2026-12-10T10:00:00Z"), row("2026-12-09T10:00:00Z")];
    const before = eventRows(older, NOW).map((r) => r.key);
    const after = eventRows([row("2026-12-10T11:00:00Z"), ...older], NOW).map((r) => r.key);
    expect(after.slice(1)).toEqual(before);
    const twin = eventRows([row("2026-12-10T10:00:00Z"), ...older], NOW).map((r) => r.key);
    expect(twin.slice(1)).toEqual(before);
    expect(new Set(twin).size).toBe(4);
  });

  it("puts the day's heading above each day's first row only", () => {
    const laid = eventRows([row(local(10, 11)), row(local(10, 8)), row(local(8, 10)), row(local(8, 9))], NOW);
    expect(laid.map((r) => r.head)).toEqual([true, false, true, false]);
    expect(laid[0].day).toBe(laid[1].day);
    expect(laid[2].day).not.toBe(laid[1].day);
    expect(eventRows([], NOW)).toEqual([]);
  });
});
