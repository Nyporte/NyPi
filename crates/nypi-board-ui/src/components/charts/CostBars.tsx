// Daily cost by plane as stacked bars (SVG): one axis at round steps (its labels' decimals follow
// the step, its gutter as wide as they are), a 2px surface gap between segments, rounded tops, a
// legend for the three planes and auxiliary model calls, and a day's tooltip by pointing, tapping, or the arrow keys.
import { useMemo, useState, type KeyboardEvent } from "react";
import { useWidth } from "@/lib/media";
import type { DailyBucket } from "@/api/types";
import { cost, moneyTick } from "@/lib/format";

const SERIES = [
  { key: "chatCost", label: "Chat", color: "rgb(var(--chat))" },
  { key: "principalCost", label: "Principal", color: "rgb(var(--principal))" },
  { key: "workerCost", label: "Worker", color: "rgb(var(--worker))" },
  { key: "serviceCost", label: "辅助模型", color: "rgb(var(--warn))" },
] as const;

/** The legend, headline total, axis and tooltip share the same billable series. */
export function dailyCost(day: DailyBucket): number {
  return SERIES.reduce((sum, series) => sum + day[series.key], 0);
}

/** A round step (1, 2, 2.5, or 5 times a power of ten) that covers `v` in four. */
export function niceStep(v: number, count = 4): number {
  if (v <= 0) return 0.0025;
  const raw = v / count;
  const p = Math.pow(10, Math.floor(Math.log10(raw)));
  for (const m of [1, 2, 2.5, 5, 10]) if (m * p >= raw - 1e-12) return m * p;
  return 10 * p;
}

/** The keys that move a chart's chosen day: arrows, Home, End; Escape lets go. */
export function dayKeys(e: KeyboardEvent, at: number | null, n: number, set: (i: number | null) => void) {
  const from = at ?? n - 1;
  const to = e.key === "ArrowLeft" ? from - 1 : e.key === "ArrowRight" ? from + 1 : e.key === "Home" ? 0 : e.key === "End" ? n - 1 : null;
  if (e.key === "Escape") set(null);
  else if (to !== null) {
    e.preventDefault();
    set(Math.max(0, Math.min(n - 1, at === null ? from : to)));
  }
}

const WEEKDAY = ["日", "一", "二", "三", "四", "五", "六"];

/** A chart's day: 12月1日 on a long axis, 周二 1日 on a short one. */
export function dayShort(day: string, many: boolean): string {
  const d = new Date(`${day}T12:00:00`);
  if (Number.isNaN(d.getTime())) return day;
  return many ? `${d.getMonth() + 1}月${d.getDate()}日` : `周${WEEKDAY[d.getDay()]} ${d.getDate()}日`;
}

export function CostBars({ daily, height = 220 }: { daily: DailyBucket[]; height?: number }) {
  const [hover, setHover] = useState<number | null>(null);
  const [box, W] = useWidth<HTMLDivElement>(720);
  const H = height;
  const { step, max } = useMemo(() => {
    const top = Math.max(...daily.map(dailyCost), 0);
    const step = niceStep(top);
    return { step, max: step * Math.max(1, Math.ceil(top / step - 1e-9)) };
  }, [daily]);
  const grid = Array.from({ length: Math.round(max / step) + 1 }, (_, i) => i * step);
  const labels = grid.map((g) => moneyTick(g, step));
  // The gutter fits the longest label (about 6.3px a character at 10.5px) and its gap.
  const pad = { l: Math.max(34, Math.ceil(Math.max(...labels.map((l) => l.length)) * 6.3) + 14), r: 8, t: 10, b: 26 };
  const n = daily.length || 1;
  const slot = (W - pad.l - pad.r) / n;
  const bw = Math.min(36, slot * 0.58);
  const y = (v: number) => pad.t + (H - pad.t - pad.b) * (1 - v / max);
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
      <svg
        viewBox={`0 0 ${W} ${H}`}
        width={W}
        height={H}
        className="block rounded-md outline-none focus-visible:ring-2 focus-visible:ring-accent/30"
        role="group"
        aria-label="Chat、Principal、Worker 和辅助模型每日费用。左右方向键切换日期。"
        tabIndex={0}
        onMouseLeave={() => setHover(null)}
        onBlur={() => setHover(null)}
        onKeyDown={(e) => dayKeys(e, hover, daily.length, setHover)}
      >
        {grid.map((g, i) => (
          <g key={g}>
            <line x1={pad.l} x2={W - pad.r} y1={y(g)} y2={y(g)} stroke="rgb(var(--line) / 0.07)" />
            <text x={pad.l - 8} y={y(g) + 3.5} textAnchor="end" className="num fill-ink-3 text-2xs">
              {labels[i]}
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
            <g key={d.day} onMouseEnter={() => setHover(i)} onPointerDown={() => setHover(i)}>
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
                <text x={cx} y={H - 8} textAnchor="middle" className="num fill-ink-3 text-2xs">
                  {dayShort(d.day, n > 10)}
                </text>
              )}
            </g>
          );
        })}
      </svg>
      {hover != null && daily[hover] && (
        <div
          aria-live="polite"
          className="pointer-events-none absolute top-8 z-10 w-[188px] rounded-md border bg-raised p-3 text-xs shadow-float"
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
              <dt className="flex-1 text-ink-2">合计</dt>
              <dd className="font-medium text-ink">{cost(dailyCost(daily[hover]))}</dd>
            </div>
          </dl>
        </div>
      )}
    </div>
  );
}
