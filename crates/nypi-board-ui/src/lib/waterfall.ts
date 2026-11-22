// The geometry of a trace's waterfall: where each span's bar sits on a shared time axis, and the
// ruler's ticks. Pure numbers, so it is tested apart from drawing.

export interface Bar {
  /** Percent of the axis from the left. */
  left: number;
  /** Percent of the axis wide, at least `minPct` so an instant still shows. */
  width: number;
  /** The span is shorter than the axis can draw: shown as a mark. */
  instant: boolean;
}

export function axisSpan(spans: { startMs: number; durationMs: number }[], total: number): number {
  let end = Math.max(1, total);
  for (const s of spans) end = Math.max(end, s.startMs + s.durationMs);
  return end;
}

export function barFor(startMs: number, durationMs: number, axisMs: number, minPct = 0.6): Bar {
  const axis = Math.max(1, axisMs);
  const left = Math.min(100, Math.max(0, (startMs / axis) * 100));
  const raw = (Math.max(0, durationMs) / axis) * 100;
  const instant = raw < minPct;
  const width = Math.min(100 - left, Math.max(raw, minPct));
  return { left, width: Math.max(0, width), instant };
}

const STEPS = [
  1, 2, 5, 10, 20, 50, 100, 200, 500, 1000, 2000, 5000, 10_000, 15_000, 30_000, 60_000, 120_000, 300_000, 600_000,
  900_000, 1_800_000, 3_600_000, 7_200_000, 10_800_000, 21_600_000, 43_200_000, 86_400_000, 172_800_000,
];

/** Ticks at a round step, about `count` of them, from 0 to the axis's end. */
export function ticks(axisMs: number, count = 5): number[] {
  const axis = Math.max(1, axisMs);
  const want = axis / Math.max(1, count);
  const step = STEPS.find((s) => s >= want) ?? Math.ceil(want / 86_400_000) * 86_400_000;
  const out: number[] = [];
  for (let t = 0; t <= axis + 1e-9; t += step) out.push(t);
  return out;
}

/**
 * The spans left showing when the ones in `folded` are folded, each with how many spans sit under
 * it (0 for a leaf). A span is hidden when any span above it is folded; spans whose parent is not
 * in the trace count as roots.
 */
export function visibleSpans<S extends { id: string; parentId: string | null }>(spans: S[], folded: ReadonlySet<string>): { span: S; under: number }[] {
  const ids = new Set(spans.map((s) => s.id));
  const parent = new Map(spans.map((s) => [s.id, s.parentId && ids.has(s.parentId) && s.parentId !== s.id ? s.parentId : null]));
  const under = new Map<string, number>();
  for (const s of spans) {
    const seen = new Set<string>();
    for (let p = parent.get(s.id) ?? null; p && !seen.has(p); p = parent.get(p) ?? null) {
      seen.add(p);
      under.set(p, (under.get(p) ?? 0) + 1);
    }
  }
  const hidden = (id: string) => {
    const seen = new Set<string>();
    for (let p = parent.get(id) ?? null; p && !seen.has(p); p = parent.get(p) ?? null) {
      if (folded.has(p)) return true;
      seen.add(p);
    }
    return false;
  };
  return spans.filter((s) => !hidden(s.id)).map((span) => ({ span, under: under.get(span.id) ?? 0 }));
}
