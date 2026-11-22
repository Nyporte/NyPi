// Daily cost by plane as stacked bars (SVG): one axis, a 2px surface gap between segments, rounded
// tops, a legend with the three planes, and a tooltip per day.
import { useMemo, useState } from "react";
import { useWidth } from "@/lib/media";
import type { DailyBucket } from "@/api/types";
import { cost } from "@/lib/format";

const SERIES = [
  { key: "chatCost", label: "Chat", color: "rgb(var(--chat))" },
  { key: "principalCost", label: "Principal", color: "rgb(var(--principal))" },
  { key: "workerCost", label: "Worker", color: "rgb(var(--worker))" },
] as const;

function niceMax(v: number): number {
  if (v <= 0) return 0.01;
  const p = Math.pow(10, Math.floor(Math.log10(v)));
  for (const m of [1, 2, 2.5, 5, 10]) if (m * p >= v) return m * p;
  return 10 * p;
}

export function dayShort(day: string, many: boolean): string {
  const d = new Date(`${day}T12:00:00`);
  return many ? d.toLocaleDateString("en-GB", { day: "numeric", month: "short" }) : d.toLocaleDateString("en-GB", { weekday: "short", day: "numeric" });
}

export function CostBars({ daily, height = 220 }: { daily: DailyBucket[]; height?: number }) {
  const [hover, setHover] = useState<number | null>(null);
  const [box, W] = useWidth<HTMLDivElement>(720);
  const H = height;
  const pad = { l: 44, r: 8, t: 10, b: 26 };
  const max = useMemo(() => niceMax(Math.max(...daily.map((d) => d.chatCost + d.principalCost + d.workerCost), 0)), [daily]);
  const n = daily.length || 1;
  const slot = (W - pad.l - pad.r) / n;
  const bw = Math.min(36, slot * 0.58);
  const y = (v: number) => pad.t + (H - pad.t - pad.b) * (1 - v / max);
  const grid = [0, 0.25, 0.5, 0.75, 1].map((f) => f * max);
  const every = n > 14 ? Math.ceil(n / 8) : 1;
  return (
    <div className="relative" ref={box}>
      <div className="mb-3 flex flex-wrap gap-4 text-xs text-ink-2">
        {SERIES.map((s) => (
          <span key={s.key} className="inline-flex items-center gap-1.5">
            <span className="h-2 w-2 rounded-[2px]" style={{ background: s.color }} />
            {s.label}
          </span>
        ))}
      </div>
      <svg viewBox={`0 0 ${W} ${H}`} width={W} height={H} className="block" role="img" aria-label="Daily cost by plane" onMouseLeave={() => setHover(null)}>
        {grid.map((g) => (
          <g key={g}>
            <line x1={pad.l} x2={W - pad.r} y1={y(g)} y2={y(g)} stroke="rgb(var(--line) / 0.07)" />
            <text x={pad.l - 8} y={y(g) + 3.5} textAnchor="end" className="num fill-ink-3 text-[10.5px]">
              {cost(g)}
            </text>
          </g>
        ))}
        {daily.map((d, i) => {
          const cx = pad.l + slot * i + slot / 2;
          let acc = 0;
          const segs = SERIES.map((s) => {
            const v = d[s.key];
            const top = y(acc + v);
            const bottom = y(acc);
            acc += v;
            return { s, top, h: Math.max(0, bottom - top), v };
          }).filter((x) => x.v > 0);
          return (
            <g key={d.day} onMouseEnter={() => setHover(i)}>
              <rect x={pad.l + slot * i} y={pad.t} width={slot} height={H - pad.t - pad.b} fill={hover === i ? "rgb(var(--ink) / 0.035)" : "transparent"} rx={6} />
              {segs.map(({ s, top, h }, j) => {
                const last = j === segs.length - 1;
                // A 2px surface gap between segments; only the top one is rounded.
                const gap = j > 0 ? 2 : 0;
                return last ? (
                  <path
                    key={s.key}
                    d={`M ${cx - bw / 2} ${top + h - gap} V ${top + Math.min(4, h / 2)} Q ${cx - bw / 2} ${top} ${cx - bw / 2 + 4} ${top} H ${cx + bw / 2 - 4} Q ${cx + bw / 2} ${top} ${cx + bw / 2} ${top + Math.min(4, h / 2)} V ${top + h - gap} Z`}
                    fill={s.color}
                  />
                ) : (
                  <rect key={s.key} x={cx - bw / 2} y={top} width={bw} height={Math.max(0, h - gap)} fill={s.color} />
                );
              })}
              {i % every === 0 && (
                <text x={cx} y={H - 8} textAnchor="middle" className="num fill-ink-3 text-[10.5px]">
                  {dayShort(d.day, n > 10)}
                </text>
              )}
            </g>
          );
        })}
      </svg>
      {hover != null && daily[hover] && (
        <div
          className="pointer-events-none absolute top-8 z-10 w-[188px] rounded-[12px] border bg-raised p-3 text-xs shadow-float"
          style={{ left: Math.min(Math.max(0, pad.l + slot * (hover + 0.5) + 14), W - 188) }}
        >
          <p className="font-medium text-ink">{dayShort(daily[hover].day, false)}</p>
          <dl className="num mt-2 space-y-1">
            {SERIES.map((s) => (
              <div key={s.key} className="flex items-center gap-2">
                <span className="h-2 w-2 rounded-[2px]" style={{ background: s.color }} />
                <dt className="flex-1 text-ink-2">{s.label}</dt>
                <dd className="text-ink">{cost(daily[hover][s.key])}</dd>
              </div>
            ))}
            <div className="flex border-t pt-1">
              <dt className="flex-1 text-ink-2">Total</dt>
              <dd className="font-medium text-ink">{cost(daily[hover].chatCost + daily[hover].principalCost + daily[hover].workerCost)}</dd>
            </div>
          </dl>
        </div>
      )}
    </div>
  );
}
