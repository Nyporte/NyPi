// Where the System Map draws each module: its groups as columns left to right, modules stacked in
// each, and every connection a curve from box to box. Pure, so the page only draws it.
import type { Topology } from "@/api/types";

export interface Box {
  id: string;
  x: number;
  y: number;
  w: number;
  h: number;
}

export interface Curve {
  /** The edge's place in the topology's list. */
  index: number;
  from: string;
  to: string;
  d: string;
}

export const COL_W = 164;
export const COL_GAP = 64;
export const ROW_H = 44;
export const ROW_GAP = 10;
export const HEAD = 56;

export function layoutTopology(topo: Topology): { boxes: Map<string, Box>; curves: Curve[]; width: number; height: number; columns: { id: string; title: string; x: number }[] } {
  const boxes = new Map<string, Box>();
  const columns = topo.groups.map((g, i) => ({ id: g.id, title: g.title, x: i * (COL_W + COL_GAP) }));
  let height = 0;
  for (const col of columns) {
    const nodes = topo.nodes.filter((n) => n.group === col.id);
    nodes.forEach((n, i) => {
      const y = HEAD + i * (ROW_H + ROW_GAP);
      boxes.set(n.id, { id: n.id, x: col.x, y, w: COL_W, h: ROW_H });
      height = Math.max(height, y + ROW_H);
    });
  }
  const curves: Curve[] = [];
  topo.edges.forEach((e, index) => {
    const a = boxes.get(e.from);
    const b = boxes.get(e.to);
    if (!a || !b) return;
    const ay = a.y + a.h / 2;
    const by = b.y + b.h / 2;
    let d: string;
    if (a.x === b.x) {
      // Within a column: out of the right edge and back in.
      const x = a.x + a.w;
      const bulge = 26 + Math.min(40, Math.abs(by - ay) / 6);
      d = `M ${x} ${ay} C ${x + bulge} ${ay}, ${x + bulge} ${by}, ${x} ${by}`;
    } else {
      const forward = b.x > a.x;
      const x1 = forward ? a.x + a.w : a.x;
      const x2 = forward ? b.x : b.x + b.w;
      const dx = Math.max(40, Math.abs(x2 - x1) * 0.45) * (forward ? 1 : -1);
      d = `M ${x1} ${ay} C ${x1 + dx} ${ay}, ${x2 - dx} ${by}, ${x2} ${by}`;
    }
    curves.push({ index, from: e.from, to: e.to, d });
  });
  const width = columns.length ? columns[columns.length - 1].x + COL_W : 0;
  return { boxes, curves, width, height: height + 12, columns };
}
