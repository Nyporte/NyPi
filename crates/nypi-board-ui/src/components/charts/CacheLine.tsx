// Cache Hit by day as one line (SVG) on a 0–100% axis, with the 50% line below which it warns, and
// a crosshair with the day's numbers by pointing, tapping, or the arrow keys.
import { useState } from "react";
import { useWidth } from "@/lib/media";
import type { DailyBucket } from "@/api/types";
import { pct, tokens } from "@/lib/format";
import { dayKeys, dayShort } from "./CostBars";

export function CacheLine({ daily, height = 160 }: { daily: DailyBucket[]; height?: number }) {
  const [hover, setHover] = useState<number | null>(null);
  const [box, W] = useWidth<HTMLDivElement>(720);
  const H = height;
  const pad = { l: 44, r: 12, t: 10, b: 26 };
  const n = daily.length;
  const x = (i: number) => (n <= 1 ? (W + pad.l - pad.r) / 2 : pad.l + ((W - pad.l - pad.r) * i) / (n - 1));
  const y = (v: number) => pad.t + (H - pad.t - pad.b) * (1 - v / 100);
  const points = daily.map((d, i) => (d.cacheHitPct == null ? null : { x: x(i), y: y(d.cacheHitPct), d }));
  const path = points.reduce((acc, p, i) => (p ? `${acc}${acc && points[i - 1] ? " L" : " M"} ${p.x} ${p.y}` : acc), "");
  const every = n > 14 ? Math.ceil(n / 8) : 1;
  const pick = (svg: SVGSVGElement, clientX: number) => {
    const px = clientX - svg.getBoundingClientRect().left;
    const i = n <= 1 ? 0 : Math.round(((px - pad.l) / (W - pad.l - pad.r)) * (n - 1));
    setHover(Math.max(0, Math.min(n - 1, i)));
  };
  return (
    <div className="relative" ref={box}>
      <svg
        viewBox={`0 0 ${W} ${H}`}
        width={W}
        height={H}
        className="block rounded-md outline-none focus-visible:ring-2 focus-visible:ring-accent/30"
        role="group"
        aria-label="Cache Hit by day. Left and right arrows move between days."
        tabIndex={0}
        onMouseLeave={() => setHover(null)}
        onBlur={() => setHover(null)}
        onKeyDown={(e) => dayKeys(e, hover, n, setHover)}
        onMouseMove={(e) => pick(e.currentTarget, e.clientX)}
        onPointerDown={(e) => pick(e.currentTarget, e.clientX)}
      >
        {[0, 50, 100].map((g) => (
          <g key={g}>
            <line x1={pad.l} x2={W - pad.r} y1={y(g)} y2={y(g)} stroke={g === 50 ? "rgb(var(--warn) / 0.45)" : "rgb(var(--line) / 0.07)"} strokeDasharray={g === 50 ? "3 4" : undefined} />
            <text x={pad.l - 8} y={y(g) + 3.5} textAnchor="end" className="num fill-ink-3 text-2xs">
              {g}%
            </text>
          </g>
        ))}
        {hover != null && <line x1={x(hover)} x2={x(hover)} y1={pad.t} y2={H - pad.b} stroke="rgb(var(--ink) / 0.15)" />}
        <path d={path} fill="none" stroke="rgb(var(--accent))" strokeWidth={2} strokeLinejoin="round" strokeLinecap="round" />
        {points.map((p, i) =>
          p ? (
            <circle key={i} cx={p.x} cy={p.y} r={hover === i ? 4.5 : 3} fill={p.d.cacheHitPct! < 50 ? "rgb(var(--warn))" : "rgb(var(--accent))"} stroke="rgb(var(--raised))" strokeWidth={2} />
          ) : null,
        )}
        {daily.map((d, i) =>
          i % every === 0 ? (
            <text key={d.day} x={x(i)} y={H - 8} textAnchor="middle" className="num fill-ink-3 text-2xs">
              {dayShort(d.day, n > 10)}
            </text>
          ) : null,
        )}
      </svg>
      {hover != null && daily[hover] && (
        <div aria-live="polite" className="pointer-events-none absolute top-0 z-10 w-[170px] rounded-md border bg-raised p-3 text-xs shadow-float" style={{ left: Math.min(Math.max(0, x(hover) + 12), W - 170) }}>
          <p className="font-medium text-ink">{dayShort(daily[hover].day, false)}</p>
          <p className="num mt-1 text-xl font-medium text-ink">{pct(daily[hover].cacheHitPct)}</p>
          <p className="num text-ink-3">
            {tokens(daily[hover].cacheReadTokens)} cached · {tokens(daily[hover].inputTokens)} uncached
          </p>
        </div>
      )}
    </div>
  );
}
